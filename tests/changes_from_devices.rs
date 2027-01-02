//! "Changes on a paired iPhone or iPad", from outside the daemons: a real
//! primary, a real personal satellite `sat`, a real work satellite `office`,
//! each with its own authored-PR engine against its own fake GitHub, and real
//! device connections. Satellites the test drives by hand stand in where a
//! satellite has to misbehave.
//!
//! Every repository, host and person here is invented.

#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments,
    clippy::large_enum_variant
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

include!("support/act_world.rs");

#[path = "support/authored_prs_rig.rs"]
mod gh;

use chrono::{DateTime, Utc};
use gh::{t0, Fake, FakePr, Forced, ME, TOKEN};
use nostromo::config::resolve_phi_repos;
use nostromo::data::authored_prs::exclude::ExcludedOrgs;
use nostromo::data::authored_prs::ownership::PrKey;
use nostromo::data::authored_prs::{
    AuthoredPrsHandle, AuthoredPrsSource, Deps, FocusInfo, TokioClock,
};
use nostromo::data::github_client::GithubClient;
use nostromo::data::relay_client::RelayStatus;
use nostromo::ipc::changes_device::ChangesSource;
use nostromo::ipc::protocol::FEATURE_CHANGES_DEVICE;
use nostromo::mother::MotherJob;
use tokio::net::TcpListener;
use tokio::sync::watch;
use wiremock::MockServer;

const WORK: &str = "office";
const CHANGES: &str = "changes_device_state";

// ── one Mac's authored-PR engine ─────────────────────────────────────────────

struct Prs {
    fake: Fake,
    handle: AuthoredPrsHandle,
    _jobs: watch::Sender<Vec<MotherJob>>,
    _server: MockServer,
    _dir: TempDir,
}

impl Drop for Prs {
    fn drop(&mut self) {
        self.handle.task.abort();
    }
}

fn fake_pr(repo: &str, number: u64, title: &str) -> FakePr {
    FakePr::new(repo, number).title(title).passing("build")
}

fn focus(tag: &str, name: &str) -> FocusInfo {
    FocusInfo {
        tag: tag.into(),
        name: name.into(),
        agent_name: "cody".into(),
        session_id: None,
        spawn_cwd: None,
        project_path: None,
        built_in: false,
    }
}

async fn engine(
    prs: Vec<FakePr>,
    focuses: Vec<FocusInfo>,
    exclude: &[&str],
    with_token: bool,
) -> Prs {
    std::env::remove_var("GITHUB_TOKEN");
    let fake = Fake::new();
    for pr in prs {
        fake.put(pr);
    }
    let server = MockServer::start().await;
    fake.mount_on(&server, None).await;

    let dir = TempDir::new().unwrap();
    let hosts = dir.path().join("hosts.yml");
    std::fs::write(
        &hosts,
        format!("github.com:\n  oauth_token: {TOKEN}\n  user: {ME}\n  git_protocol: https\n"),
    )
    .unwrap();
    let projects = dir.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let (jobs, jobs_rx) = watch::channel(Vec::new());

    let handle = AuthoredPrsSource::spawn(Deps {
        api_base: server.uri(),
        github: with_token.then(|| GithubClient::new(Some(&hosts)).expect("a client")),
        token_resolver: None,
        relay_status: Arc::new(RelayStatus::new()),
        relay_configured: false,
        relay_rx: None,
        jobs_rx,
        focuses: Arc::new(move || focuses.clone()),
        projects_root: projects,
        clock: Arc::new(TokioClock::new(t0())),
        state_root: None,
        exclude_orgs: ExcludedOrgs::new(exclude.iter().copied()),
        ready_notice: false,
    });
    Prs {
        fake,
        handle,
        _jobs: jobs,
        _server: server,
        _dir: dir,
    }
}

/// Hand a daemon its engine, as `nostromd` does once its listener is bound.
fn configure(server: &Server, mgr: &Arc<Mutex<SessionManager>>, prs: &Prs, primary_is_work: bool) {
    mgr.lock()
        .unwrap()
        .configure_authored_prs(Arc::clone(&prs.handle.demand));
    server.configure_changes(Some(ChangesSource::of(&prs.handle)), primary_is_work);
}

// ── three Macs and a phone ───────────────────────────────────────────────────

/// The personal satellite also exempts one built-in protected repository and
/// protects one of its own.
fn sat_opts() -> Opts {
    let phi = resolve_phi_repos(&["patient-vault".into()], &["referral-monitor".into()])
        .unwrap()
        .repos;
    Opts {
        phi_repos: Some(phi),
        ..Opts::default()
    }
}

fn sat_prs() -> Vec<FakePr> {
    vec![
        fake_pr("example-org/sat-app", 21, "Add the satellite thing"),
        fake_pr("example-org/admin-portal", 98765, "ADMIN-CANARY export"),
        fake_pr("example-org/patient-vault", 98766, "VAULT-CANARY index"),
        fake_pr("example-org/referral-monitor", 23, "Tidy the monitor"),
        fake_pr("elsewhere-org/thing", 31, "ELSEWHERE-CANARY"),
    ]
}

struct Fleet {
    // Field order is drop order: the primary holds the environment lock.
    phone: Phone,
    sat: Sat,
    office: Sat,
    prim_prs: Prs,
    sat_prs: Prs,
    office_prs: Prs,
    primary: Rig,
}

async fn fleet() -> Fleet {
    fleet_with(
        vec![fake_pr("example-org/prim-app", 11, "Add the primary thing")],
        true,
    )
    .await
}

async fn fleet_with(primary_prs: Vec<FakePr>, primary_token: bool) -> Fleet {
    let primary = Rig::with_sessions().await;
    let sat = join_with(&primary, HOST, Egress::Personal, true, &sat_opts()).await;
    let office = join(&primary, WORK, Egress::Work, true).await;

    let prim_prs = engine(
        primary_prs,
        vec![focus("shop-1", "Shop focus")],
        &[],
        primary_token,
    )
    .await;
    let sat_prs = engine(
        sat_prs(),
        vec![focus("blog-1", "Blog focus")],
        &["elsewhere-org"],
        true,
    )
    .await;
    let office_prs = engine(
        vec![fake_pr("work-co/secret-service", 777, "OFFICE-CANARY")],
        vec![],
        &[],
        true,
    )
    .await;

    configure(&primary.server, &primary.session_mgr, &prim_prs, false);
    configure(&sat.server, &sat.session_mgr, &sat_prs, false);
    configure(&office.server, &office.session_mgr, &office_prs, false);

    let phone = Phone::new(&primary, PHONE).await;
    Fleet {
        phone,
        sat,
        office,
        prim_prs,
        sat_prs,
        office_prs,
        primary,
    }
}

// ── what a device is sent ────────────────────────────────────────────────────

fn watching(visible: bool, refresh: bool) -> ClientMsg {
    ClientMsg::ChangesWatch { visible, refresh }
}

fn is_changes(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::ChangesDeviceState { .. })
}

fn wire(m: &ServerMsg) -> Value {
    serde_json::to_value(m).unwrap()
}

/// The first unread changes frame `pred` accepts.
async fn changes(conn: &mut Conn, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
    let m = conn
        .next_matching(what, |m| is_changes(m) && pred(&wire(m)))
        .await;
    wire(&m)
}

/// Every changes frame the connection has read, as the daemon's bytes had it.
fn sent(conn: &Conn) -> Vec<Value> {
    conn.raw
        .iter()
        .map(|t| serde_json::from_str::<Value>(t).unwrap())
        .filter(|v| v["type"] == CHANGES)
        .collect()
}

fn from_host(f: &Value, host: &str) -> bool {
    f["host"] == host
}

fn from_primary(f: &Value) -> bool {
    f["host"] != HOST && f["host"] != WORK
}

fn has_rows(f: &Value) -> bool {
    f["rows"].as_array().is_some_and(|r| !r.is_empty())
}

fn numbers(f: &Value) -> Vec<u64> {
    let mut n: Vec<u64> = f["rows"]
        .as_array()
        .map(|rows| rows.iter().map(|r| r["number"].as_u64().unwrap()).collect())
        .unwrap_or_default();
    n.sort_unstable();
    n
}

fn row(f: &Value, number: u64) -> Value {
    f["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["number"] == number))
        .cloned()
        .unwrap_or(Value::Null)
}

fn time(v: &Value) -> Option<DateTime<Utc>> {
    v.as_str().and_then(|s| s.parse().ok())
}

/// Look, and wait for both personal Macs' rows.
async fn look_and_see(phone: &mut Conn) -> (Value, Value) {
    phone.send(&watching(true, false)).await;
    let prim = changes(phone, "the primary's rows", |f| {
        from_primary(f) && has_rows(f)
    })
    .await;
    let sat = changes(phone, "the satellite's rows", |f| {
        from_host(f, HOST) && has_rows(f)
    })
    .await;
    (prim, sat)
}

/// Let `secs` real seconds pass, keeping `conn` alive and reading.
async fn pass_reading(conn: &mut Conn, secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        conn.sync().await;
    }
}

// ── who hears of it, and what ────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_nobody_looking_a_phone_has_each_macs_frame_and_nothing_was_asked() {
    let mut f = fleet().await;
    assert!(f
        .phone
        .conn
        .features()
        .contains(&FEATURE_CHANGES_DEVICE.to_string()));

    let conn = &mut f.phone.conn;
    let prim = changes(conn, "the primary's frame", from_primary).await;
    let sat = changes(conn, "the satellite's frame", |v| from_host(v, HOST)).await;
    for frame in [&prim, &sat] {
        assert_eq!(frame["gate"], "open", "{frame}");
        assert_eq!(frame["poll"]["state"], "never_checked", "{frame}");
        assert!(frame.get("rows").is_none(), "{frame}");
        assert!(frame.get("checked_at").is_none(), "{frame}");
    }
    let office = changes(conn, "the work host's frame", |v| from_host(v, WORK)).await;
    assert_eq!(
        office,
        json!({"type": CHANGES, "host": WORK, "gate": "stays_on_host"})
    );

    for prs in [&f.prim_prs, &f.sat_prs, &f.office_prs] {
        assert_eq!(prs.fake.log_len(), 0, "a request with nobody looking");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_look_brings_each_personal_macs_rows_and_never_anything_of_a_work_macs() {
    let mut f = fleet().await;
    let (prim, sat) = look_and_see(&mut f.phone.conn).await;
    assert_eq!(numbers(&prim), [11]);
    assert_eq!(numbers(&sat), [21, 23]);
    assert_eq!(prim["gate"], "open");
    assert_eq!(sat["gate"], "open");
    assert_eq!(sat["token"], "ok");
    assert_eq!(sat["poll"]["state"], "ok");
    assert!(time(&sat["checked_at"]).is_some(), "{sat}");

    pass_reading(&mut f.phone.conn, 2).await;
    assert_eq!(
        f.office_prs.fake.log_len(),
        0,
        "a device's look reached a work host"
    );
    for frame in sent(&f.phone.conn) {
        if from_host(&frame, WORK) {
            assert_eq!(
                frame,
                json!({"type": CHANGES, "host": WORK, "gate": "stays_on_host"})
            );
        }
    }
    for raw in &f.phone.conn.raw {
        for canary in ["OFFICE-CANARY", "secret-service", "work-co"] {
            assert!(!raw.contains(canary), "{canary} reached the phone: {raw}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_protected_pr_is_counted_and_an_excluded_one_is_not_even_that() {
    let mut f = fleet().await;
    let (_, sat) = look_and_see(&mut f.phone.conn).await;
    assert_eq!(numbers(&sat), [21, 23], "the exempted repository is listed");
    assert_eq!(sat["withheld_count"], 2, "{sat}");

    pass_reading(&mut f.phone.conn, 2).await;
    for raw in &f.phone.conn.raw {
        for canary in [
            "admin-portal",
            "patient-vault",
            "ADMIN-CANARY",
            "VAULT-CANARY",
            "pull/98765",
            "pull/98766",
            "\"number\":98765",
            "\"number\":98766",
            "elsewhere-org",
            "ELSEWHERE-CANARY",
        ] {
            assert!(!raw.contains(canary), "{canary} reached the phone: {raw}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_message_of_a_devices_look_changes_anything_on_github() {
    let mut f = fleet().await;
    f.phone
        .conn
        .send_text(
            json!({"type": "changes_watch", "visible": true, "refresh": true,
                   "merge": 21, "tell": 21, "acknowledge": 21})
            .to_string(),
        )
        .await;
    changes(&mut f.phone.conn, "the satellite's rows", |v| {
        from_host(v, HOST) && has_rows(v)
    })
    .await;
    pass_reading(&mut f.phone.conn, 2).await;

    for prs in [&f.prim_prs, &f.sat_prs, &f.office_prs] {
        for req in prs.fake.log() {
            let read_only = req.method == "GET"
                || (req.method == "POST"
                    && req.path == "/graphql"
                    && !req.body.contains("mutation"));
            assert!(read_only, "{} {} {}", req.method, req.path, req.body);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_paired_iphones_and_ipads_are_sent_changes_frames() {
    let mut f = fleet().await;
    let mut admin = f.primary.unix(vec![Topic::Devices], false).await;

    let ipad = f
        .primary
        .registry
        .redeem("Chen iPad", DeviceKind::Ipad, None, None)
        .unwrap();
    let mut ipad = f.primary.device(&ipad.token, &[], vec![]).await;
    let mut act_phone = Phone::new(&f.primary, "Okafor iPhone").await;
    grant_act(&mut admin, &mut act_phone, &DeviceKey::new()).await;

    let mut tcp = f.primary.tcp_raw().await;
    tcp.handshake(&[], vec![Topic::Devices], false).await;
    let mut local = f.primary.unix(vec![Topic::Devices], false).await;
    let mut mac_app = f.primary.unix(vec![Topic::Devices], true).await;
    let mut sat_local = Rig::unix_at(&f.sat.socket, vec![Topic::Devices]).await;
    let mut sat_app = App::connect(&f.sat.socket).await;
    let mut other_sat = raw_sat(&f.primary, "lab", Egress::Personal).await;

    look_and_see(&mut f.phone.conn).await;
    for (who, conn) in [
        ("the iPad", &mut ipad),
        ("the Act iPhone", &mut act_phone.conn),
    ] {
        changes(conn, &format!("{who}'s rows"), |v| {
            from_host(v, HOST) && has_rows(v)
        })
        .await;
    }
    pass_reading(&mut f.phone.conn, 2).await;

    for (who, conn) in [
        ("a TCP peer", &mut tcp),
        ("a local process", &mut local),
        ("the Mac app", &mut mac_app),
        ("the admin", &mut admin),
        ("a process on the satellite", &mut sat_local),
    ] {
        conn.sync().await;
        assert!(sent(conn).is_empty(), "{who} was sent {:?}", sent(conn));
    }
    sat_app.send(&ClientMsg::Ping).await;
    sat_app
        .next_matching("the Pong", |m| matches!(m, ServerMsg::Pong))
        .await;
    assert!(
        !sat_app.inbox.iter().any(is_changes),
        "the satellite's Mac app was sent {:?}",
        sat_app.inbox
    );
    other_sat.settle().await;
    assert!(
        !other_sat
            .seen
            .iter()
            .any(|v| v.to_string().contains(CHANGES)),
        "a satellite was sent {:#?}",
        other_sat.seen
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_paired_iphone_or_ipad_can_start_a_check() {
    let mut f = fleet().await;
    let mut tcp = f.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut local = f.primary.unix(vec![], false).await;
    let mut mac_app = f.primary.unix(vec![], true).await;
    let mut sat_local = Rig::unix_at(&f.sat.socket, vec![]).await;
    let mut sat_app = App::connect(&f.sat.socket).await;
    let mut other_sat = raw_sat(&f.primary, "lab", Egress::Personal).await;

    for conn in [&mut tcp, &mut local, &mut mac_app, &mut sat_local] {
        conn.send(&watching(true, true)).await;
    }
    sat_app.send(&watching(true, true)).await;
    other_sat
        .send(&UplinkFrame::Client {
            msg: watching(true, true),
        })
        .await;

    pass_reading(&mut f.phone.conn, 2).await;
    for (who, prs) in [("the primary", &f.prim_prs), ("the satellite", &f.sat_prs)] {
        assert_eq!(prs.fake.log_len(), 0, "{who} asked GitHub");
    }

    // The same words from the phone do ask.
    look_and_see(&mut f.phone.conn).await;
    assert!(f.prim_prs.fake.log_len() > 0);
    assert!(f.sat_prs.fake.log_len() > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_a_session_to_devices_takes_its_name_off_the_published_rows() {
    let mut f = fleet().await;
    open_registry(&f.sat, &[("blog-1", "/work/blog")]);
    f.primary
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus_json("shop-1", "/work/shop")]);
    for (prs, repo, number, tag) in [
        (&f.sat_prs, "example-org/sat-app", 21, "blog-1"),
        (&f.prim_prs, "example-org/prim-app", 11, "shop-1"),
    ] {
        prs.handle
            .store
            .link(&format!("{repo}#{number}"), tag, t0());
        prs.handle.demand.pr_changed(PrKey {
            repo: repo.into(),
            number,
        });
    }

    f.phone.conn.send(&watching(true, false)).await;
    let sat = changes(&mut f.phone.conn, "the satellite's owner", |v| {
        from_host(v, HOST) && row(v, 21)["owner"]["tag"] == "blog-1"
    })
    .await;
    assert_eq!(row(&sat, 21)["owner"]["name"], "Blog focus");
    changes(&mut f.phone.conn, "the primary's owner", |v| {
        from_primary(v) && row(v, 11)["owner"]["tag"] == "shop-1"
    })
    .await;

    f.phone.conn.sync().await;
    f.phone.conn.take_all();
    f.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .keep_session("blog-1")
        .unwrap();
    let sat = changes(&mut f.phone.conn, "the satellite's closed owner", |v| {
        from_host(v, HOST) && row(v, 21)["owner"] == json!({"kind": "owned"})
    })
    .await;
    let text = sat.to_string();
    assert!(
        !text.contains("blog-1") && !text.contains("Blog focus"),
        "{text}"
    );

    f.primary
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .keep_session("shop-1")
        .unwrap();
    let prim = changes(&mut f.phone.conn, "the primary's closed owner", |v| {
        from_primary(v) && row(v, 11)["owner"] == json!({"kind": "owned"})
    })
    .await;
    let text = prim.to_string();
    assert!(
        !text.contains("shop-1") && !text.contains("Shop focus"),
        "{text}"
    );
}

// ── what the frame says about the check ──────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_that_changes_no_row_still_moves_checked_at() {
    let mut f = fleet().await;
    let (_, first) = look_and_see(&mut f.phone.conn).await;
    let first_at = time(&first["checked_at"]).expect("checked");

    pass_reading(&mut f.phone.conn, 16).await;
    f.phone.conn.take_all();
    f.phone.conn.send(&watching(true, true)).await;
    let second = changes(&mut f.phone.conn, "a later check", |v| {
        from_host(v, HOST) && time(&v["checked_at"]).is_some_and(|t| t > first_at)
    })
    .await;
    assert_eq!(numbers(&second), numbers(&first));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_built_in_session_on_the_primary_is_owned_and_not_named() {
    let mut f = fleet().await;
    f.primary
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus_json("mother", "/work/shop")]);
    f.prim_prs
        .handle
        .store
        .link("example-org/prim-app#11", "mother", t0());
    f.prim_prs.handle.demand.pr_changed(PrKey {
        repo: "example-org/prim-app".into(),
        number: 11,
    });

    f.phone.conn.send(&watching(true, false)).await;
    let frame = changes(&mut f.phone.conn, "the built-in owner", |v| {
        from_primary(v) && has_rows(v) && row(v, 11)["owner"]["kind"] != "unknown"
    })
    .await;
    assert_eq!(row(&frame, 11)["owner"], json!({"kind": "owned"}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_frame_says_when_github_is_limiting_or_failing() {
    let mut f = fleet().await;
    f.sat_prs.fake.force(
        "search",
        Some(Forced {
            status: 429,
            retry_after: Some(3600),
        }),
    );
    f.prim_prs.fake.force(
        "search",
        Some(Forced {
            status: 500,
            retry_after: None,
        }),
    );
    f.phone.conn.send(&watching(true, false)).await;

    let sat = changes(&mut f.phone.conn, "the limit", |v| {
        from_host(v, HOST) && v["poll"]["state"] == "rate_limited"
    })
    .await;
    let until = time(&sat["poll"]["until"]).expect("when the limit ends");
    assert!(until > t0() + chrono::Duration::minutes(50), "{until}");

    let prim = changes(&mut f.phone.conn, "the failure", |v| {
        from_primary(v) && v["poll"]["state"] == "failing"
    })
    .await;
    assert!(prim["poll"].get("until").is_none(), "{prim}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mac_with_no_token_says_so_and_asks_nothing() {
    let mut f = fleet_with(vec![fake_pr("example-org/prim-app", 11, "x")], false).await;
    f.phone.conn.send(&watching(true, false)).await;
    changes(&mut f.phone.conn, "the missing token", |v| {
        from_primary(v) && v["token"] == "missing"
    })
    .await;
    pass_reading(&mut f.phone.conn, 2).await;
    assert_eq!(f.prim_prs.fake.log_len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_cut_short_says_it_is_truncated() {
    let many = (1..=101)
        .map(|n| fake_pr("example-org/prim-app", n, "One of many"))
        .collect();
    let mut f = fleet_with(many, true).await;
    f.phone.conn.send(&watching(true, false)).await;
    let prim = changes(&mut f.phone.conn, "the long list", |v| {
        from_primary(v) && has_rows(v)
    })
    .await;
    assert_eq!(prim["truncated"], true);
    assert_eq!(prim["rows"].as_array().unwrap().len(), 100);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engine_tells_devices_of_a_limit_and_of_a_failure() {
    std::env::remove_var("GITHUB_TOKEN");
    for status in [429_u16, 500] {
        let prs = engine(vec![fake_pr("example-org/app", 1, "x")], vec![], &[], true).await;
        {
            let now = prs.handle.device_status.borrow();
            assert!(now.limited_until.is_none() && !now.failing);
        }
        prs.fake.force(
            "search",
            Some(Forced {
                status,
                retry_after: (status == 429).then_some(3600),
            }),
        );
        prs.handle.demand.set_device(true);
        prs.handle.demand.look();
        let seen = prs.handle.device_status.clone();
        Rig::wait_until("the status to reach devices", || {
            let s = seen.borrow();
            if status == 429 {
                s.limited_until.is_some()
            } else {
                s.failing
            }
        })
        .await;
    }
}

// ── before, and without, an engine ───────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_published_until_configured_and_a_mac_with_the_list_off_says_off() {
    let primary = Rig::with_sessions().await;
    let mut phone = Phone::new(&primary, PHONE).await;
    pass_reading(&mut phone.conn, 2).await;
    assert!(sent(&phone.conn).is_empty(), "{:?}", sent(&phone.conn));

    primary.server.configure_changes(None, false);
    let off = changes(&mut phone.conn, "the off frame", |v| v["gate"] == "off").await;
    assert!(off.get("rows").is_none(), "{off}");
    assert!(off.get("checked_at").is_none(), "{off}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_work_primary_says_only_that_its_prs_stay_there() {
    let primary = Rig::with_sessions().await;
    let prs = engine(
        vec![fake_pr("work-co/secret-service", 777, "PRIMARY-CANARY")],
        vec![],
        &[],
        true,
    )
    .await;
    configure(&primary.server, &primary.session_mgr, &prs, true);
    let mut phone = Phone::new(&primary, PHONE).await;
    let frame = changes(&mut phone.conn, "the work frame", |_| true).await;
    assert_eq!(frame["gate"], "stays_on_host");

    phone.conn.send(&watching(true, true)).await;
    pass_reading(&mut phone.conn, 2).await;
    assert_eq!(prs.fake.log_len(), 0, "a device's look reached a work host");
    for frame in sent(&phone.conn) {
        let keys: Vec<&str> = frame
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert!(
            keys.iter().all(|k| ["type", "host", "gate"].contains(k)),
            "{frame}"
        );
        assert_eq!(frame["gate"], "stays_on_host");
    }
    assert!(!phone.conn.raw.iter().any(|r| r.contains("PRIMARY-CANARY")));
}

// ── CH1-10: once nobody is looking, nothing is asked ─────────────────────────

/// A current-thread runtime, so the hour can be paused time.
#[tokio::test]
async fn however_a_device_stops_looking_github_is_left_alone_for_the_next_hour() {
    let f = fleet().await;
    let mut admin = f.primary.unix(vec![Topic::Devices], false).await;
    let mut leaves = f.phone;
    let mut disconnects = Phone::new(&f.primary, "Chen iPhone").await;
    let mut unpaired = Phone::new(&f.primary, "Okafor iPhone").await;
    for conn in [&mut leaves.conn, &mut disconnects.conn, &mut unpaired.conn] {
        look_and_see(conn).await;
    }

    // The satellite's uplink drops while all three are still looking.
    let reply = admin.revoke(HOST).await;
    assert!(
        matches!(reply, ServerMsg::DeviceRevoked { .. }),
        "{reply:?}"
    );
    Rig::wait_until("the uplink to drop", || {
        !f.primary.hub.router().is_connected(HOST)
    })
    .await;

    leaves.conn.send(&watching(false, false)).await;
    leaves.conn.sync().await;
    drop(disconnects);
    let reply = admin.revoke(&unpaired.id).await;
    assert!(
        matches!(reply, ServerMsg::DeviceRevoked { .. }),
        "{reply:?}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;

    let before = (f.prim_prs.fake.log_len(), f.sat_prs.fake.log_len());
    tokio::time::pause();
    for _ in 0..360 {
        tokio::time::advance(Duration::from_secs(10)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(f.prim_prs.fake.log_len(), before.0, "the primary asked");
    assert_eq!(f.sat_prs.fake.log_len(), before.1, "the satellite asked");
}

// ── satellites driven by hand ────────────────────────────────────────────────

/// A frame as a personal satellite publishes it, with one row.
fn open_frame(host: &str) -> ServerMsg {
    let rows: Value = serde_json::from_str(include_str!(
        "fixtures/authored_prs/changes-device-rows.json"
    ))
    .unwrap();
    serde_json::from_value(json!({
        "type": CHANGES,
        "host": host,
        "gate": "open",
        "rows": [rows[0]],
        "withheld_count": 1,
        "checked_at": "2026-11-14T12:00:00Z",
        "poll": {"state": "ok"},
        "token": "ok",
        "updated_at": "2026-11-14T12:00:01Z",
    }))
    .expect("a changes frame")
}

fn bare_frame(host: &str) -> ServerMsg {
    serde_json::from_value(json!({"type": CHANGES, "host": host, "gate": "stays_on_host"}))
        .expect("a changes frame")
}

async fn publish(sat: &mut RawSat, msg: ServerMsg) {
    sat.send(&UplinkFrame::Publish { msg }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_look_is_forwarded_only_to_a_personal_satellite_that_has_published() {
    let primary = Rig::with_sessions().await;
    let mut quiet = raw_sat(&primary, "quiet", Egress::Personal).await;
    let mut office = raw_sat(&primary, WORK, Egress::Work).await;
    let mut sat = raw_sat(&primary, HOST, Egress::Personal).await;
    publish(&mut office, bare_frame(WORK)).await;
    publish(&mut sat, open_frame(HOST)).await;

    let mut phone = Phone::new(&primary, PHONE).await;
    changes(&mut phone.conn, "the satellite's frame", |v| {
        from_host(v, HOST)
    })
    .await;
    changes(&mut phone.conn, "the work frame", |v| from_host(v, WORK)).await;
    phone.conn.send(&watching(true, false)).await;

    let asks = |v: &Value| v.to_string().contains("\"changes_watch\"");
    let forwarded = sat.next("the forwarded look", asks).await;
    assert!(
        forwarded.to_string().contains("\"visible\":true"),
        "{forwarded}"
    );
    for (who, other) in [
        ("a silent satellite", &mut quiet),
        ("a work host", &mut office),
    ] {
        other.settle().await;
        assert!(
            !other.seen.iter().any(asks),
            "{who} was sent {:#?}",
            other.seen
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whatever_a_work_satellite_publishes_a_phone_sees_only_that_its_prs_stay_there() {
    let primary = Rig::with_sessions().await;
    let mut office = raw_sat(&primary, WORK, Egress::Work).await;
    let mut phone = Phone::new(&primary, PHONE).await;

    publish(&mut office, open_frame(WORK)).await;
    let mut counted = bare_frame(WORK);
    if let ServerMsg::ChangesDeviceState { withheld_count, .. } = &mut counted {
        *withheld_count = Some(4);
    }
    publish(&mut office, counted).await;
    office.settle().await;
    publish(&mut office, bare_frame(WORK)).await;

    let bare = json!({"type": CHANGES, "host": WORK, "gate": "stays_on_host"});
    changes(&mut phone.conn, "the work frame", |v| *v == bare).await;
    pass_reading(&mut phone.conn, 2).await;
    for frame in sent(&phone.conn) {
        if from_host(&frame, WORK) {
            assert_eq!(frame, bare);
        }
    }
}

/// A primary that only welcomes, and keeps every frame a satellite sends.
async fn fake_primary() -> (u16, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&frames);
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let welcome = json!({"uplink": "server", "msg": {
                "type": "welcome", "protocol_version": PROTOCOL_VERSION,
                "daemon_pid": 1, "features": ["uplink"],
            }});
            let mut welcomed = false;
            while let Some(Ok(frame)) = ws.next().await {
                if let Message::Text(t) = frame {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let hello = v["msg"]["type"] == "hello";
                    seen.lock().unwrap().push(v);
                    if hello && !welcomed {
                        welcomed = true;
                        ws.send(Message::Text(welcome.to_string())).await.unwrap();
                    }
                }
            }
        }
    });
    (port, frames)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_work_satellite_never_puts_a_pr_on_the_uplink() {
    // Only for its private HOME.
    let _home = Rig::with_sessions().await;
    let (port, frames) = fake_primary().await;
    let office = start(
        format!("ws://127.0.0.1:{port}"),
        "a-token",
        WORK,
        Egress::Work,
        true,
    );
    let prs = engine(
        vec![fake_pr("work-co/secret-service", 777, "OFFICE-CANARY")],
        vec![],
        &[],
        true,
    )
    .await;
    configure(&office.server, &office.session_mgr, &prs, false);
    // Its engine holds the PR, so there is something to leak.
    prs.handle.demand.set_device(true);
    prs.handle.demand.look();
    Rig::wait_until("the engine's check", || prs.fake.log_len() > 0).await;

    let published = || -> Vec<Value> {
        frames
            .lock()
            .unwrap()
            .iter()
            .filter(|f| f["msg"]["type"] == CHANGES)
            .map(|f| f["msg"].clone())
            .collect()
    };
    Rig::wait_until("the work host's frame", || !published().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;

    for frame in published() {
        let object = frame.as_object().unwrap();
        assert!(
            object
                .keys()
                .all(|k| ["type", "host", "gate"].contains(&k.as_str())),
            "{frame}"
        );
        assert_eq!(frame["gate"], "stays_on_host", "{frame}");
    }
    for frame in frames.lock().unwrap().iter() {
        let text = frame.to_string();
        for canary in ["OFFICE-CANARY", "secret-service", "work-co"] {
            assert!(!text.contains(canary), "{canary} left the Mac: {text}");
        }
    }
}

// ── CH1-12: what is kept of a satellite that is away ─────────────────────────

/// A primary with its own engine (so a fresh connection has something to wait
/// for), and `sat`'s frame already seen by a phone before `sat` went away.
async fn away_satellite() -> (Phone, Prs, Rig, Value) {
    let primary = Rig::with_sessions().await;
    let prs = engine(vec![], vec![], &[], true).await;
    configure(&primary.server, &primary.session_mgr, &prs, false);
    let mut sat = raw_sat(&primary, HOST, Egress::Personal).await;
    publish(&mut sat, open_frame(HOST)).await;
    let mut phone = Phone::new(&primary, PHONE).await;
    let first = changes(&mut phone.conn, "the satellite's frame", |v| {
        from_host(v, HOST)
    })
    .await;
    drop(sat);
    Rig::wait_until("the uplink to drop", || {
        !primary.hub.router().is_connected(HOST)
    })
    .await;
    (phone, prs, primary, first)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_away_satellites_frame_is_replayed_with_its_own_times_until_it_is_removed() {
    let (phone, _prs, primary, first) = away_satellite().await;

    let mut again = phone.second_connection(&primary).await;
    let replayed = changes(&mut again.conn, "the replayed frame", |v| {
        from_host(v, HOST)
    })
    .await;
    assert_eq!(replayed, first);
    assert_eq!(replayed["checked_at"], "2026-11-14T12:00:00Z");
    assert_eq!(replayed["updated_at"], "2026-11-14T12:00:01Z");

    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let reply = admin.revoke(HOST).await;
    assert!(
        matches!(reply, ServerMsg::DeviceRevoked { .. }),
        "{reply:?}"
    );
    let mut later = phone.second_connection(&primary).await;
    changes(&mut later.conn, "the primary's frame", from_primary).await;
    later.conn.sync().await;
    assert!(
        !sent(&later.conn).iter().any(|v| from_host(v, HOST)),
        "a removed host is still listed: {:?}",
        sent(&later.conn)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_satellite_that_becomes_a_work_mac_keeps_no_rows_on_the_primary() {
    let (phone, _prs, primary, first) = away_satellite().await;
    assert!(has_rows(&first));

    // A Mac's egress is fixed when it enrolls: becoming work is removing it and
    // enrolling again under the same name.
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let reply = admin.revoke(HOST).await;
    assert!(
        matches!(reply, ServerMsg::DeviceRevoked { .. }),
        "{reply:?}"
    );
    let r = primary
        .registry
        .redeem_with_egress(
            HOST,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            Some(Egress::Work),
            Some(HOST),
        )
        .expect("the same Mac, enrolled again as work");
    let mut work = RawSat::connect(&primary, &r.token, HOST, Egress::Work).await;
    publish(&mut work, bare_frame(HOST)).await;
    work.settle().await;

    let mut again = phone.second_connection(&primary).await;
    changes(&mut again.conn, "the work frame", |v| {
        from_host(v, HOST) && v["gate"] == "stays_on_host"
    })
    .await;
    again.conn.sync().await;
    for frame in sent(&again.conn) {
        if from_host(&frame, HOST) {
            assert_eq!(
                frame,
                json!({"type": CHANGES, "host": HOST, "gate": "stays_on_host"})
            );
        }
    }
}

// ── what a narrow subscription is sent ───────────────────────────────────────

/// A changes frame with `rows` rows: far more than a notification extension
/// will read.
fn long_frame(host: &str, rows: u64, withheld: u32) -> ServerMsg {
    let mut frame = wire(&open_frame(host));
    let one = frame["rows"][0].clone();
    frame["rows"] = (1..=rows)
        .map(|n| {
            let mut row = one.clone();
            row["number"] = json!(n);
            row["url"] = json!(format!("https://github.com/example-org/app/pull/{n}"));
            row
        })
        .collect();
    frame["withheld_count"] = json!(withheld);
    serde_json::from_value(frame).expect("a long changes frame")
}

fn perri_frame(host: &str, queue_count: u32) -> ServerMsg {
    serde_json::from_value(json!({
        "type": PERRI,
        "host": host,
        "gate": "open",
        "queue_count": queue_count,
        "run": null,
        "decisions": [],
        "updated_at_ms": 1_800_000_000_000_i64,
    }))
    .expect("a perri device frame")
}

const PERRI: &str = "perri_device_state";

/// Every frame of `kind` the connection has read.
fn read_of(conn: &Conn, kind: &str) -> Vec<Value> {
    conn.raw
        .iter()
        .map(|t| serde_json::from_str::<Value>(t).unwrap())
        .filter(|v| v["type"] == kind)
        .collect()
}

async fn paired_with(primary: &Rig, name: &str, topics: Vec<Topic>) -> Conn {
    let token = primary.mint_device(name).token;
    primary.device(&token, &[], topics).await
}

/// Wait until `conn` has both kinds of frame marked `n`.
async fn both_marked(conn: &mut Conn, n: u32) {
    changes(conn, "the changes frame", |v| {
        from_host(v, HOST) && v["withheld_count"] == n
    })
    .await;
    conn.next_matching("the perri device frame", |m| {
        let v = wire(m);
        v["type"] == PERRI && v["queue_count"] == n
    })
    .await;
}

/// `push_detail` is answered only by a primary that runs the push engine.
fn start_push(primary: &Rig) {
    let mut cfg = nostromo::config::PushConfig {
        state_dir: Some(primary.tmp.path().join("push")),
        ..Default::default()
    };
    cfg.hosts
        .insert(HOST.into(), nostromo::push::wire::HostClass::Personal);
    let source: nostromo::push::ConfigSource = Arc::new(move || cfg.clone());
    assert!(primary.server.start_push_with_sender(
        source,
        "tokyo".into(),
        Arc::new(nostromo::push::transport::RecordingTransport::new())
    ));
}

/// The notification extension reads at most this much of one message, and of
/// all of them, before it gives up.
const EXTENSION_MESSAGE_BYTES: usize = 16 * 1024;
const EXTENSION_TOTAL_BYTES: usize = 128 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_terminal_only_phone_gets_its_push_detail_without_any_changes_or_perri_frame() {
    let primary = Rig::with_sessions().await;
    start_push(&primary);
    let mut sat = raw_sat(&primary, HOST, Egress::Personal).await;
    publish(&mut sat, long_frame(HOST, 150, 1)).await;
    publish(&mut sat, perri_frame(HOST, 1)).await;

    let mut app = paired_with(&primary, PHONE, vec![]).await;
    both_marked(&mut app, 1).await;
    assert!(
        app.raw
            .iter()
            .any(|t| t.len() > 2 * EXTENSION_MESSAGE_BYTES),
        "the changes frame is not long enough to matter"
    );

    let mut extension = paired_with(&primary, "Chen iPhone", vec![Topic::Terminal]).await;
    extension
        .send(&ClientMsg::PushDetail {
            item_ref: "no-such-item".into(),
        })
        .await;
    extension
        .next_matching("the push_detail reply", |m| {
            matches!(m, ServerMsg::PushDetail { .. })
        })
        .await;

    publish(&mut sat, long_frame(HOST, 150, 2)).await;
    publish(&mut sat, perri_frame(HOST, 2)).await;
    both_marked(&mut app, 2).await;
    extension.sync().await;

    for kind in [CHANGES, PERRI] {
        let got = read_of(&extension, kind).len();
        assert_eq!(got, 0, "a terminal-only phone was sent {got} {kind} frames");
    }
    let longest = extension.raw.iter().map(String::len).max().unwrap();
    assert!(
        longest <= EXTENSION_MESSAGE_BYTES,
        "a {longest} byte message"
    );
    let total: usize = extension.raw.iter().map(String::len).sum();
    assert!(total < EXTENSION_TOTAL_BYTES, "{total} bytes in all");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_naming_authored_prs_is_sent_changes_frames_and_never_the_macs_own_list() {
    let primary = Rig::with_sessions().await;
    let mac_list: ServerMsg = serde_json::from_str(include_str!(
        "fixtures/authored_prs/frame-authored-prs.json"
    ))
    .expect("the Mac's authored_prs frame");
    let mut sat = raw_sat(&primary, HOST, Egress::Personal).await;
    publish(&mut sat, open_frame(HOST)).await;
    primary.server.broadcast(mac_list.clone());

    let mut phone = paired_with(&primary, PHONE, vec![Topic::Terminal, Topic::AuthoredPrs]).await;
    changes(&mut phone, "the replayed frame", |v| {
        from_host(v, HOST) && v["withheld_count"] == 1
    })
    .await;

    primary.server.broadcast(mac_list);
    publish(&mut sat, long_frame(HOST, 2, 2)).await;
    changes(&mut phone, "the live frame", |v| {
        from_host(v, HOST) && v["withheld_count"] == 2
    })
    .await;
    phone.sync().await;
    assert_eq!(read_of(&phone, "authored_prs"), Vec::<Value>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_naming_only_perri_is_sent_perri_frames_and_no_changes_frame() {
    let primary = Rig::with_sessions().await;
    let mut sat = raw_sat(&primary, HOST, Egress::Personal).await;
    publish(&mut sat, open_frame(HOST)).await;
    publish(&mut sat, perri_frame(HOST, 1)).await;
    let mut app = paired_with(&primary, PHONE, vec![]).await;
    both_marked(&mut app, 1).await;

    let mut perri = paired_with(&primary, "Chen iPhone", vec![Topic::Perri]).await;
    perri
        .next_matching("the replayed perri frame", |m| wire(m)["type"] == PERRI)
        .await;

    publish(&mut sat, long_frame(HOST, 2, 2)).await;
    publish(&mut sat, perri_frame(HOST, 2)).await;
    both_marked(&mut app, 2).await;
    perri
        .next_matching("the live perri frame", |m| wire(m)["queue_count"] == 2)
        .await;
    perri.sync().await;
    assert_eq!(read_of(&perri, CHANGES), Vec::<Value>::new());
}
