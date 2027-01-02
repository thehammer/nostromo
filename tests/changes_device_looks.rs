//! When a phone looking at Changes makes the daemon ask GitHub, and when it
//! does not: the device leases (`changes_device::ChangesWatch`) and what the
//! engine does with them, against a fake GitHub on **paused time** (see
//! `support/authored_prs_rig.rs`). No Mac app is connected unless a test says so.
//!
//! "A check" is one search request, counted where the fake saw it.

#[path = "support/authored_prs_rig.rs"]
mod rig;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use nostromo::data::authored_prs::Demand;
use nostromo::ipc::changes_device::{ChangesWatch, DemandSink, LEASE_TTL};
use rig::*;

// ── the leases alone ─────────────────────────────────────────────────────────

/// Everything the leases told the engine: `(live, look)`.
#[derive(Default)]
struct Calls(Mutex<Vec<(bool, bool)>>);

impl DemandSink for Calls {
    fn demand(&self, live: bool, look: bool) {
        self.0.lock().unwrap().push((live, look));
    }
}

impl Calls {
    fn take(&self) -> Vec<(bool, bool)> {
        std::mem::take(&mut self.0.lock().unwrap())
    }

    fn looks(&self) -> usize {
        self.take().iter().filter(|(_, look)| *look).count()
    }
}

fn leases() -> (Arc<ChangesWatch>, Arc<Calls>) {
    let calls = Arc::new(Calls::default());
    (ChangesWatch::new(calls.clone()), calls)
}

/// Let `d` of paused time pass, timers included.
async fn pass(d: Duration) {
    tokio::time::sleep(d).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

fn start(w: &ChangesWatch, holder: &str, device: &str) {
    w.watch(holder, Some(device), true, false);
}

fn leave(w: &ChangesWatch, holder: &str, device: &str) {
    w.watch(holder, Some(device), false, false);
}

#[test]
fn a_lease_lasts_ninety_seconds() {
    assert_eq!(LEASE_TTL, secs(90));
}

#[tokio::test(start_paused = true)]
async fn a_new_lease_is_a_look() {
    let (w, calls) = leases();
    assert!(!w.live());
    start(&w, "c1", "d1");
    assert!(w.live());
    assert_eq!(calls.take(), [(true, true)]);
}

#[tokio::test(start_paused = true)]
async fn a_renewal_keeps_the_lease_and_is_not_a_look() {
    let (w, calls) = leases();
    start(&w, "c1", "d1");
    calls.take();
    for _ in 0..5 {
        pass(secs(60)).await;
        start(&w, "c1", "d1");
        assert!(w.live());
    }
    let seen = calls.take();
    assert!(
        seen.iter().all(|(live, look)| *live && !*look),
        "a renewal was passed on as something else: {seen:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn asking_for_a_refresh_is_a_look() {
    let (w, calls) = leases();
    start(&w, "c1", "d1");
    calls.take();
    pass(secs(20)).await;
    w.watch("c1", Some("d1"), true, true);
    assert_eq!(calls.take(), [(true, true)]);
}

#[tokio::test(start_paused = true)]
async fn a_lease_not_renewed_lapses_and_says_so() {
    let (w, calls) = leases();
    let mut live = w.subscribe();
    start(&w, "c1", "d1");
    assert!(*live.borrow_and_update());
    calls.take();

    pass(secs(89)).await;
    assert!(w.live(), "lapsed early");
    pass(secs(2)).await;
    assert!(!w.live(), "did not lapse");
    assert!(!*live.borrow_and_update());
    assert_eq!(calls.take(), [(false, false)]);

    // Coming back after a lapse is looking again.
    start(&w, "c1", "d1");
    assert_eq!(calls.take(), [(true, true)]);
}

#[tokio::test(start_paused = true)]
async fn leaving_closing_the_connection_and_unpairing_each_end_the_lease() {
    for how in ["leaves", "disconnects", "is unpaired"] {
        let (w, calls) = leases();
        start(&w, "c1", "d1");
        calls.take();
        match how {
            "leaves" => leave(&w, "c1", "d1"),
            "disconnects" => w.drop_holder("c1"),
            _ => w.drop_device("d1"),
        }
        assert!(!w.live(), "a device that {how} is still live");
        assert_eq!(calls.take(), [(false, false)], "a device that {how}");
    }
}

#[tokio::test(start_paused = true)]
async fn one_device_leaving_does_not_stop_another_from_looking() {
    let (w, calls) = leases();
    start(&w, "phone", "d1");
    start(&w, "ipad-a", "d2");
    start(&w, "ipad-b", "d2");

    w.drop_holder("phone");
    assert!(w.live());
    // Unpairing a device ends every connection it holds.
    w.drop_device("d2");
    assert!(!w.live());
    assert_eq!(calls.take().last(), Some(&(false, false)));
}

#[tokio::test(start_paused = true)]
async fn a_connection_that_never_looked_changes_nothing_when_it_closes() {
    let (w, _) = leases();
    start(&w, "c1", "d1");
    w.drop_holder("somebody-else");
    w.drop_device("d9");
    assert!(w.live());
}

#[tokio::test(start_paused = true)]
async fn one_device_cannot_look_without_limit_but_can_always_leave() {
    let (w, calls) = leases();
    for _ in 0..50 {
        w.watch("c1", Some("d1"), true, true);
    }
    let looks = calls.looks();
    assert!(
        (1..=12).contains(&looks),
        "{looks} looks got through at once from one device"
    );
    leave(&w, "c1", "d1");
    assert!(!w.live(), "leaving was rate limited");
}

// ── the leases and the engine ────────────────────────────────────────────────

/// One open PR with a pending check, and nobody looking.
async fn world() -> (Rig, Fake) {
    let fake = Fake::new();
    fake.put(FakePr::new("example-org/app", 1).pending("ci"));
    let rig = Rig::start(fake.clone(), RigOpts::default()).await;
    assert_eq!(rig.fake.log_len(), 0, "a request with nobody looking");
    (rig, fake)
}

fn check_times(rig: &Rig) -> Vec<Duration> {
    rig.of_kind(Kind::Search)
        .into_iter()
        .map(|(t, _)| t)
        .collect()
}

fn checks(rig: &Rig) -> usize {
    check_times(rig).len()
}

/// A device starts looking (or asks again), then `d` passes.
async fn look(rig: &mut Rig, d: Duration) {
    rig.demand.set_device(true);
    rig.demand.look();
    rig.settle().await;
    rig.run(d, secs(1)).await;
}

async fn leave_the_tab(rig: &mut Rig, d: Duration) {
    rig.demand.set_device(false);
    rig.settle().await;
    rig.run(d, secs(1)).await;
}

#[tokio::test]
async fn a_look_with_every_mac_app_closed_makes_one_check_and_moves_checked_at() {
    let (mut rig, _) = world().await;
    look(&mut rig, secs(10)).await;
    assert_eq!(checks(&rig), 1);
    let first = rig.snapshot().unwrap();
    let first_at = first.poll.checked_at.expect("checked");
    assert_eq!(first.prs.len(), 1);

    rig.run(secs(10), secs(1)).await;
    look(&mut rig, secs(10)).await;
    assert_eq!(checks(&rig), 2);
    let second = rig.snapshot().unwrap();
    assert!(
        second.poll.checked_at.unwrap() > first_at,
        "nothing changed, but the check still happened and must be published"
    );
}

#[tokio::test]
async fn a_look_at_a_list_checked_under_15_seconds_ago_makes_no_check() {
    let (mut rig, _) = world().await;
    look(&mut rig, secs(10)).await;
    look(&mut rig, secs(30)).await;
    assert_eq!(checks(&rig), 1);
}

#[tokio::test]
async fn reopening_20_seconds_after_the_last_look_checks_again() {
    let (mut rig, _) = world().await;
    look(&mut rig, secs(2)).await;
    leave_the_tab(&mut rig, secs(18)).await;
    assert_eq!(checks(&rig), 1);
    look(&mut rig, secs(5)).await;
    assert_eq!(checks(&rig), 2);
}

#[tokio::test]
async fn reopening_within_15_seconds_checks_nothing() {
    let (mut rig, _) = world().await;
    look(&mut rig, secs(3)).await;
    leave_the_tab(&mut rig, secs(5)).await;
    look(&mut rig, secs(30)).await;
    assert_eq!(checks(&rig), 1);
}

#[tokio::test]
async fn a_list_the_mac_app_just_checked_is_not_checked_again_for_15_seconds() {
    let (mut rig, _) = world().await;
    rig.set_demand("visible").await;
    rig.run(secs(3), secs(1)).await;
    rig.set_demand("idle").await;
    rig.run(secs(7), secs(1)).await;
    assert_eq!(checks(&rig), 1);

    look(&mut rig, secs(2)).await;
    assert_eq!(checks(&rig), 1, "the Mac checked 12 seconds ago");
    rig.run(secs(8), secs(1)).await;
    look(&mut rig, secs(2)).await;
    assert_eq!(checks(&rig), 2);
}

#[tokio::test]
async fn the_mac_apps_own_60_second_search_gap_is_unchanged() {
    let (mut rig, _) = world().await;
    rig.set_demand("visible").await;
    rig.run(secs(3), secs(1)).await;
    rig.set_demand("idle").await;
    rig.run(secs(20), secs(1)).await;
    rig.set_demand("visible").await;
    rig.run(secs(20), secs(1)).await;
    assert_eq!(checks(&rig), 1, "searched inside the 60 s gap");
    rig.run(secs(30), secs(1)).await;
    assert_eq!(checks(&rig), 2);
}

#[tokio::test]
async fn renewing_is_not_a_look_and_refresh_looks_again_under_the_same_bound() {
    let (mut rig, _) = world().await;
    let w = ChangesWatch::new(rig.demand.clone());
    start(&w, "c1", "d1");
    rig.settle().await;
    rig.run(secs(20), secs(1)).await;
    assert_eq!(checks(&rig), 1);

    for _ in 0..2 {
        start(&w, "c1", "d1");
        rig.settle().await;
        rig.run(secs(17), secs(1)).await;
    }
    assert_eq!(checks(&rig), 1, "a renewal made a check");

    // 54 s in: a refresh checks, and another one 5 s later does not.
    w.watch("c1", Some("d1"), true, true);
    rig.settle().await;
    rig.run(secs(5), secs(1)).await;
    assert_eq!(checks(&rig), 2);
    w.watch("c1", Some("d1"), true, true);
    rig.settle().await;
    rig.run(secs(5), secs(1)).await;
    assert_eq!(checks(&rig), 2, "a refresh inside 15 s made a check");
}

#[tokio::test]
async fn while_github_is_limiting_a_look_makes_no_request() {
    let (mut rig, fake) = world().await;
    fake.force(
        "search",
        Some(Forced {
            status: 429,
            retry_after: Some(3600),
        }),
    );
    look(&mut rig, secs(5)).await;
    assert_eq!(checks(&rig), 1);
    fake.force("search", None);

    let mark = rig.fake.log_len();
    for _ in 0..5 {
        leave_the_tab(&mut rig, secs(60)).await;
        look(&mut rig, secs(30)).await;
    }
    assert_eq!(rig.fake.log_len(), mark);
}

#[tokio::test]
async fn a_look_makes_no_request_when_almost_none_of_githubs_limit_is_left() {
    let (mut rig, fake) = world().await;
    fake.set_rate(Some(Rate {
        remaining: 4,
        limit: 100,
        reset: t0() + chrono::Duration::hours(2),
    }));
    look(&mut rig, secs(5)).await;
    let mark = rig.fake.log_len();
    leave_the_tab(&mut rig, secs(60)).await;
    look(&mut rig, secs(30)).await;
    assert_eq!(rig.fake.log_len(), mark);
}

/// How many checks came sooner after the one before than the list's ordinary
/// 60 seconds: the ones only a look can make.
fn quick(times: &[Duration]) -> usize {
    times.windows(2).filter(|p| p[1] - p[0] < secs(60)).count()
}

#[tokio::test]
async fn looks_make_at_most_twenty_checks_in_an_hour() {
    let (mut rig, _) = world().await;
    for _ in 0..20 {
        look(&mut rig, secs(20)).await;
    }
    assert_eq!(checks(&rig), 20);

    // Past the bound a look adds nothing. The device is still watching, so the
    // ordinary check, 60 s apart, goes on.
    for _ in 0..20 {
        look(&mut rig, secs(20)).await;
    }
    let after = check_times(&rig)[19..].to_vec();
    assert!(after.len() >= 4, "{after:?}");
    assert_eq!(quick(&after), 0, "{after:?}");

    // The bound is the devices'. The Mac app looking is not held back by it.
    leave_the_tab(&mut rig, secs(61)).await;
    let before = checks(&rig);
    rig.set_demand("visible").await;
    rig.run(secs(5), secs(1)).await;
    assert_eq!(checks(&rig), before + 1);
    rig.set_demand("idle").await;

    // An hour after the first ones, there is room again.
    rig.run(mins(50), secs(30)).await;
    let before = checks(&rig);
    look(&mut rig, secs(20)).await;
    look(&mut rig, secs(5)).await;
    assert_eq!(checks(&rig), before + 2);
}

#[tokio::test]
async fn several_devices_toggling_fast_stay_inside_the_caps() {
    let (mut rig, _) = world().await;
    let w = ChangesWatch::new(rig.demand.clone());
    let toggle = |w: &ChangesWatch| {
        for d in 0..5 {
            let (holder, device) = (format!("c{d}"), format!("d{d}"));
            leave(w, &holder, &device);
            w.watch(&holder, Some(&device), true, true);
        }
    };
    for _ in 0..60 {
        toggle(&w);
        rig.settle().await;
        rig.run(secs(1), secs(1)).await;
    }
    let times = check_times(&rig);
    assert!((1..=5).contains(&times.len()), "{times:?}");
    for pair in times.windows(2) {
        assert!(pair[1] - pair[0] >= secs(15), "{times:?}");
    }

    for _ in 0..58 {
        toggle(&w);
        rig.settle().await;
        rig.run(secs(60), secs(5)).await;
    }
    // Every minute's check is the watched list's own; looks add at most 20,
    // and all of it stays inside the hourly cap.
    let times = check_times(&rig);
    assert!(quick(&times) <= 20, "{times:?}");
    assert!(times.len() <= 80, "{} checks in an hour", times.len());
    assert!(rig.charged() <= 120, "{} requests", rig.charged());
}

/// After `stop`, and `settle_for`, an hour goes by with no request at all.
async fn silent_after(stop: impl FnOnce(&ChangesWatch), settle_for: Duration) {
    let (mut rig, _) = world().await;
    let w = ChangesWatch::new(rig.demand.clone());
    start(&w, "c1", "d1");
    rig.settle().await;
    rig.run(secs(5), secs(1)).await;
    assert_eq!(checks(&rig), 1);

    stop(&w);
    rig.settle().await;
    rig.run(settle_for, secs(1)).await;
    let mark = rig.fake.log_len();
    rig.run(mins(60), secs(30)).await;
    assert_eq!(rig.fake.log_len(), mark, "{:?}", rig.since(mark));
}

#[tokio::test]
async fn nothing_is_asked_after_the_device_leaves_the_tab() {
    silent_after(|w| leave(w, "c1", "d1"), secs(0)).await;
}

#[tokio::test]
async fn nothing_is_asked_after_the_device_disconnects() {
    silent_after(|w| w.drop_holder("c1"), secs(0)).await;
}

#[tokio::test]
async fn nothing_is_asked_after_the_device_is_unpaired() {
    silent_after(|w| w.drop_device("d1"), secs(0)).await;
}

#[tokio::test]
async fn nothing_is_asked_after_a_renewal_is_missed() {
    silent_after(|_| {}, secs(91)).await;
}

// ── the Mac app is untouched ─────────────────────────────────────────────────

/// The seconds between successive checks while the Mac app asks for `level`
/// and devices come and go without looking.
async fn gaps_with_devices_coming_and_going(level: &str, total: Duration) -> Vec<u64> {
    let (mut rig, _) = world().await;
    rig.set_demand(level).await;
    let end = rig.elapsed + total;
    let mut live = false;
    while rig.elapsed < end {
        live = !live;
        rig.demand.set_device(live);
        rig.settle().await;
        rig.run(secs(45), secs(1)).await;
    }
    check_times(&rig)
        .windows(2)
        .map(|p| (p[1] - p[0]).as_secs())
        .collect()
}

#[tokio::test]
async fn device_leases_do_not_move_a_visible_mac_apps_checks() {
    let gaps = gaps_with_devices_coming_and_going("visible", mins(9)).await;
    assert!(gaps.len() >= 7, "{gaps:?}");
    assert!(gaps.iter().all(|g| (60..=61).contains(g)), "{gaps:?}");
}

#[tokio::test]
async fn a_device_that_has_left_leaves_a_hidden_mac_apps_checks_as_they_were() {
    let (mut rig, _) = world().await;
    rig.set_demand("hidden").await;
    rig.run(secs(10), secs(1)).await;
    rig.demand.set_device(true);
    rig.settle().await;
    rig.run(secs(200), secs(1)).await;
    let watched = check_times(&rig).len();
    assert!(watched >= 4, "a watched list is kept fresh: {watched}");

    rig.demand.set_device(false);
    rig.settle().await;
    rig.run(mins(20), secs(1)).await;
    let gaps: Vec<u64> = check_times(&rig)[watched - 1..]
        .windows(2)
        .map(|p| (p[1] - p[0]).as_secs())
        .collect();
    assert!(gaps.len() >= 3, "{gaps:?}");
    assert!(gaps.iter().all(|g| (300..=302).contains(g)), "{gaps:?}");
}

#[tokio::test]
async fn the_demand_reported_is_the_mac_apps_alone() {
    let (mut rig, _) = world().await;
    rig.demand.set_device(true);
    rig.demand.look();
    assert_eq!(rig.demand.current(), Demand::Idle);
    rig.set_demand("visible").await;
    rig.demand.set_device(false);
    rig.settle().await;
    assert_eq!(rig.demand.current(), Demand::Visible);
}
