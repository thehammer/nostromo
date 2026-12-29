//! Ready-to-merge notices, as the engine keeps them honest while they wait.
//!
//! A ready notice is one state of an item (`pull_request.ready`) in the lane
//! its PR is told in. Four rules, all kept here so that every path obeys them:
//!
//! * **Attention outranks it.** Anything that asks a focus to act takes back
//!   the ready notices still waiting for that focus, and none is accepted while
//!   such a thing waits. So one message never says both, and a ready notice
//!   never moves an attention notice's window.
//! * **Only while it is true.** A push, a failed check, a merge or a close the
//!   relay reports takes it back at once, whoever made the push; the
//!   authored-PR list takes back what its next read contradicts.
//! * **Only from a recent read.** Each waiting notice carries the time of the
//!   read behind it, and goes when that is older than
//!   [`READY_READ_MAX_AGE_MS`]. After a restart no read is known, so what
//!   waited is not restored.
//! * **On its own budget.** A turn that only says PRs are ready does not count
//!   toward the lane's hourly cap or the loop guard; ready notices have a cap
//!   of their own. If the agent queues a job in that turn, it counts after all.
//!
//! What was taken back is [`Outcome::Later`]: the list may hand it over again.
//! Everything else its item said stays.

use std::collections::BTreeMap;

use jonesy_core::{Author, EventItem, Host, LaneEffect, Level, Reason, Record, Status, Turn};
use jonesy_core::{Event, MAIN_LANE};

use super::super::detect::{JobEvent, PULL_READY};
use super::super::element::job_id_of;
use super::super::limits::{HOUR_MS, MAX_NOTICE_TURNS_PER_HOUR};
use super::super::pr_notice::{self, PR_ATTENTION_KIND, PR_LANE};
use super::super::store::{FocusRecord, JobRecord};
use super::super::{gen_of, NoticeStatus};
use super::{began_by, pr_subject_of, source, Jobs, State};
use crate::data::authored_prs::auto_tell::{Outcome, READY_READ_MAX_AGE_MS};
use crate::ipc::session_manager::{TurnAuthor, TurnEvent};

/// Turns an hour per focus that only say PRs are ready: as many as the lanes
/// allow, but counted apart.
const READY_TURNS_PER_HOUR: usize = MAX_NOTICE_TURNS_PER_HOUR;

/// The newest ready notice of one item. In memory only.
pub(super) struct ReadyNote {
    /// The focus it is for.
    tag: String,
    /// The PR's subject (the item's own, or the PR of the item's job).
    pr: String,
    /// When it was handed over.
    at_ms: i64,
    /// When the newest read that shows the PR ready was sent.
    read_ms: i64,
    fate: Outcome,
}

impl ReadyNote {
    /// The hub recorded `status` for an item that carries it.
    pub(super) fn settle(&mut self, status: Status) {
        if self.fate == Outcome::Waiting {
            match status {
                Status::Told => self.fate = Outcome::Told,
                Status::Dropped | Status::NotSent => self.fate = Outcome::NotTold,
                Status::Held | Status::None => {}
            }
        }
    }
}

/// A turn that only says PRs are ready, not counted by its lane.
pub(super) struct FreeTurn {
    lane: &'static str,
    gen: u64,
    started_ms: i64,
    ended_ms: Option<i64>,
    /// The agent queued a job in it: it counts when it ends.
    born: bool,
}

/// [`Jobs`] that records nothing for `subject`.
struct Unrecorded<'a, 'b> {
    jobs: &'b mut Jobs<'a>,
    subject: &'b str,
}

impl Host<EventItem> for Unrecorded<'_, '_> {
    fn status(&self, subject: &str) -> Option<(Status, Option<Reason>)> {
        self.jobs.status(subject)
    }
    fn record(&mut self, subject: &str, rec: Record<'_, String>) -> bool {
        subject != self.subject && self.jobs.record(subject, rec)
    }
    fn render(&self, items: &[EventItem]) -> String {
        self.jobs.render(items)
    }
}

/// Does `item` ask its focus to act on a pull request?
fn asks_attention(item: &EventItem) -> bool {
    item.states.iter().any(|s| s == PR_ATTENTION_KIND)
        || item.entries.iter().any(pr_notice::asks_for_action)
}

/// Does `item` hold anything that wakes its focus by itself, readiness apart?
fn wakes_without_ready(item: &EventItem) -> bool {
    item.states
        .iter()
        .filter(|s| *s != PULL_READY)
        .filter_map(|s| JobEvent::from_kind(s))
        .any(JobEvent::is_waking)
        || item.entries.iter().any(pr_notice::asks_for_action)
}

/// `item` with nothing left of its ready notice.
fn without_ready(mut item: EventItem) -> EventItem {
    // A job's reason is that of its newest state.
    if job_id_of(&item.subject).is_some() && item.states.last().is_some_and(|s| s == PULL_READY) {
        item.facts.remove("reason");
    }
    item.states.retain(|s| s != PULL_READY);
    item.states.dedup();
    item.entries.retain(|e| e.kind != PULL_READY);
    item
}

fn lane_of(subject: &str) -> &'static str {
    match job_id_of(subject) {
        Some(_) => MAIN_LANE,
        None => PR_LANE,
    }
}

/// The lane and generation of the notice that began the turn `event` starts.
fn message_of(event: &TurnEvent) -> Option<(&'static str, u64)> {
    match event {
        TurnEvent::Started {
            author: TurnAuthor::Injected { key, .. },
        } => Some((began_by(event)?, gen_of(key)?)),
        _ => None,
    }
}

/// Take every ready notice that waited through a restart out of `focuses`: the
/// read behind it is gone, and the list says it again from a new one.
pub(super) fn forget_restored(
    focuses: &mut BTreeMap<String, FocusRecord>,
    jobs: &mut BTreeMap<String, JobRecord>,
) {
    let has_ready = |item: &EventItem| item.states.iter().any(|s| s == PULL_READY);
    for bucket in focuses.values_mut().map(|focus| &mut focus.bucket) {
        let mut emptied = Vec::new();
        bucket.items.retain_mut(|p| {
            if has_ready(&p.item) {
                p.item = without_ready(p.item.clone());
                p.due &= wakes_without_ready(&p.item);
            }
            let keep = !p.item.states.is_empty();
            if !keep {
                emptied.push(p.item.subject.clone());
            }
            keep
        });
        bucket.inflight.retain_mut(|f| {
            if !f.told && has_ready(&f.item) {
                f.item = without_ready(f.item.clone());
                f.due &= wakes_without_ready(&f.item);
            }
            let keep = f.told || !f.item.states.is_empty();
            if !keep {
                emptied.push(f.item.subject.clone());
            }
            keep
        });
        if !bucket.has_due() {
            bucket.window = None;
            bucket.hold = None;
        }
        for subject in emptied {
            let Some(job) = job_id_of(&subject).and_then(|id| jobs.get_mut(id)) else {
                continue;
            };
            if job.notice.status == NoticeStatus::Held {
                job.notice.status = NoticeStatus::Dropped;
                job.notice.reason = None;
            }
        }
    }
}

// ── handing over, vouching for, and what became of it ───────────────────────

impl State {
    /// May a ready notice for `tag` go to its lane now? Not while something
    /// that asks it to act waits, nor past the ready notices' own cap.
    fn ready_may_go(&self, tag: &str, now: i64) -> bool {
        let waits = [MAIN_LANE, PR_LANE]
            .into_iter()
            .filter_map(|lane| self.hub.lane(lane)?.actors().get(tag))
            .any(|actor| {
                let bucket = &actor.bucket;
                bucket.items.iter().any(|p| asks_attention(&p.item))
                    || bucket.untold_inflight().any(|f| asks_attention(&f.item))
            });
        let turns = self.ready_turns.get(tag).map_or(0, |turns| {
            turns.iter().filter(|at| now - **at < HOUR_MS).count()
        });
        !waits && turns < READY_TURNS_PER_HOUR
    }

    /// A ready notice about the PR `pr` is handed over for `tag` as part of
    /// `subject`'s item. `false`: it may not go now (it is `Later`).
    pub(super) fn note_ready(&mut self, subject: &str, pr: String, tag: &str, now: i64) -> bool {
        let goes = self.ready_may_go(tag, now);
        self.ready.insert(
            subject.to_owned(),
            ReadyNote {
                tag: tag.to_owned(),
                pr,
                at_ms: now,
                read_ms: now,
                fate: if goes {
                    Outcome::Waiting
                } else {
                    Outcome::Later
                },
            },
        );
        goes
    }

    /// The item a ready notice about `repo#number` is part of.
    fn ready_subject(job_id: Option<&str>, repo: &str, number: u64) -> Option<String> {
        match job_id {
            Some(id) => Some(super::element::job_subject(id)),
            None => pr_subject_of(repo, number),
        }
    }

    /// See `Teller::confirm_ready`.
    pub(in super::super) fn confirm_ready(
        &mut self,
        job_id: Option<&str>,
        repo: &str,
        number: u64,
        read_ms: i64,
    ) {
        if let Some(note) =
            Self::ready_subject(job_id, repo, number).and_then(|s| self.ready.get_mut(&s))
        {
            note.read_ms = read_ms;
        }
    }

    /// See `Teller::retract_ready`.
    pub(in super::super) fn retract_ready(
        &mut self,
        job_id: Option<&str>,
        repo: &str,
        number: u64,
        now: i64,
    ) -> (bool, Vec<LaneEffect>) {
        let Some(subject) = Self::ready_subject(job_id, repo, number) else {
            return (true, Vec::new());
        };
        if self
            .ready
            .get(&subject)
            .is_some_and(|note| note.fate == Outcome::Told)
        {
            return (false, Vec::new());
        }
        (true, self.take_back_ready_about(&subject, now))
    }

    /// What became of the ready notice handed over at `since_ms`.
    pub(in super::super) fn ready_outcome(
        &self,
        job_id: Option<&str>,
        repo: &str,
        number: u64,
        since_ms: i64,
    ) -> Outcome {
        Self::ready_subject(job_id, repo, number)
            .and_then(|s| self.ready.get(&s))
            .filter(|note| note.at_ms >= since_ms)
            .map_or(Outcome::NotTold, |note| note.fate)
    }

    /// See `Teller::ready_read_after_ms`.
    pub(in super::super) fn ready_read_after_ms(
        &self,
        job_id: Option<&str>,
        repo: &str,
        number: u64,
    ) -> i64 {
        // A job whose end was not seen by this daemon ended before it started.
        let ended = job_id.map(|id| self.mother.ended_ms(id).unwrap_or(self.started_ms));
        let moved = pr_subject_of(repo, number).and_then(|s| self.pr_moved.get(&s).copied());
        ended.max(moved).unwrap_or(i64::MIN)
    }
}

// ── taking back ─────────────────────────────────────────────────────────────

impl State {
    /// Take back every waiting ready notice `which` picks (by its item's
    /// subject). It becomes `Later`.
    fn take_back_ready(
        &mut self,
        which: impl Fn(&str, &ReadyNote) -> bool,
        now: i64,
    ) -> Vec<LaneEffect> {
        let subjects: Vec<String> = self
            .ready
            .iter()
            .filter(|(subject, note)| note.fate == Outcome::Waiting && which(subject, note))
            .map(|(subject, _)| subject.clone())
            .collect();
        subjects
            .iter()
            .flat_map(|subject| self.take_back_one(subject, now))
            .collect()
    }

    /// The hub takes back whole items, so the item is taken back and what else
    /// it said is routed again.
    fn take_back_one(&mut self, subject: &str, now: i64) -> Vec<LaneEffect> {
        let Some(note) = self.ready.get_mut(subject) else {
            return Vec::new();
        };
        note.fate = Outcome::Later;
        let tag = note.tag.clone();
        let lane = lane_of(subject);
        let Some(rest) = self.waiting_item(&tag, lane, subject).map(without_ready) else {
            return Vec::new();
        };
        // Taking back the ready notice takes back nothing else that was told.
        let told = self.told.get(subject).cloned();
        let mut jobs = Jobs(
            &mut self.mother.jobs,
            &mut self.prs,
            &mut self.told,
            &mut self.ready,
        );
        let mut unrecorded = Unrecorded {
            jobs: &mut jobs,
            subject,
        };
        let effects = self.hub.retract(&mut unrecorded, &tag, subject, now);
        jobs.record(
            subject,
            Record {
                status: Status::Dropped,
                reason: None,
                states: &[PULL_READY.to_owned()],
                wake: false,
                history: true,
                at_ms: now,
            },
        );
        if let Some(told) = told {
            self.told.insert(subject.to_owned(), told);
        }
        self.route_again(&tag, lane, rest, now);
        effects
    }

    /// Everything `tag`'s `lane` holds about `subject` and has not told, as one
    /// item, oldest first.
    fn waiting_item(&self, tag: &str, lane: &str, subject: &str) -> Option<EventItem> {
        let bucket = &self.hub.lane(lane)?.actors().get(tag)?.bucket;
        let mut flying: Vec<_> = bucket
            .untold_inflight()
            .filter(|f| f.item.subject == subject)
            .collect();
        flying.sort_by_key(|f| f.gen);
        let waiting = bucket.items.iter().map(|p| &p.item);
        flying
            .into_iter()
            .map(|f| &f.item)
            .chain(waiting.filter(|item| item.subject == subject))
            .cloned()
            .reduce(|mut older, newer| {
                older.states.extend(newer.states);
                older.entries.extend(newer.entries);
                older.facts = newer.facts;
                older
            })
    }

    fn route_again(&mut self, tag: &str, lane: &str, mut item: EventItem, now: i64) {
        let level = job_id_of(&item.subject)
            .and_then(|id| self.mother.jobs.get(id)?.notify)
            .map(Level::from);
        let due = wakes_without_ready(&item);
        let subject = item.subject.clone();
        for state in std::mem::take(&mut item.states) {
            let Some(lane) = self.hub.lane_mut(lane) else {
                return;
            };
            lane.route(
                &mut Jobs(
                    &mut self.mother.jobs,
                    &mut self.prs,
                    &mut self.told,
                    &mut self.ready,
                ),
                &subject,
                tag,
                level,
                item.clone(),
                state,
                due,
                now,
            );
            // Its entries came with the first state.
            item.entries.clear();
            item.entries_omitted = 0;
        }
    }

    /// Something asks `tag` to act: no ready notice waits in front of it.
    pub(super) fn yield_ready(&mut self, tag: &str, now: i64) -> Vec<LaneEffect> {
        self.take_back_ready(|_, note| note.tag == tag, now)
    }

    /// Take back a ready notice of `subject`'s item.
    pub(super) fn take_back_ready_about(&mut self, subject: &str, now: i64) -> Vec<LaneEffect> {
        self.take_back_ready(|s, _| s == subject, now)
    }

    /// The PR `pr` changed so that what was read about it does not hold: a
    /// ready notice about it is taken back, and a read sent before `now` does
    /// not bring it back.
    pub(super) fn pr_moved(&mut self, pr: &str, now: i64) -> Vec<LaneEffect> {
        self.pr_moved.insert(pr.to_owned(), now);
        self.take_back_ready(|_, note| note.pr == pr, now)
    }

    /// Does this relay event make "ready to merge" untrue for a PR? Then
    /// [`Self::pr_moved`], for each PR it is about.
    pub(super) fn ready_after_relay(&mut self, event: &Event, now: i64) -> Vec<LaneEffect> {
        let subjects = match event.kind.as_str() {
            jonesy_github::PULL_SYNCHRONIZED => vec![event.subject.clone()],
            _ if event.stage.is_some() => vec![event.subject.clone()],
            jonesy_github::CI_COMPLETED
                if event.facts.get("ci_state").and_then(|v| v.as_str()) == Some("failure") =>
            {
                self.claimed_subjects(event)
            }
            _ => Vec::new(),
        };
        subjects
            .iter()
            .flat_map(|subject| self.pr_moved(subject, now))
            .collect()
    }

    /// Take back what waits on a read that is too old. A message whose turn is
    /// `starting` in `tag`'s session is past taking back.
    pub(super) fn expire_ready(
        &mut self,
        starting: Option<(&str, &TurnEvent)>,
        now: i64,
    ) -> Vec<LaneEffect> {
        let message = starting.and_then(|(tag, event)| Some((tag, message_of(event)?)));
        let written: Vec<String> = message
            .and_then(|(tag, (lane, gen))| {
                let actor = self.hub.lane(lane)?.actors().get(tag)?;
                let flying = actor.bucket.inflight.iter().filter(|f| f.gen == gen);
                Some(flying.map(|f| f.item.subject.clone()).collect())
            })
            .unwrap_or_default();
        self.take_back_ready(
            |subject, note| {
                now - note.read_ms > READY_READ_MAX_AGE_MS && !written.iter().any(|s| s == subject)
            },
            now,
        )
    }

    /// Forget what no longer matters.
    pub(super) fn prune_ready(&mut self, now: i64) {
        self.pr_moved
            .retain(|_, at| now - *at <= READY_READ_MAX_AGE_MS);
        self.ready
            .retain(|_, note| note.fate == Outcome::Waiting || now - note.at_ms <= HOUR_MS);
        self.ready_turns.retain(|_, turns| {
            turns.retain(|at| now - *at < HOUR_MS);
            !turns.is_empty()
        });
    }
}

// ── the budget ──────────────────────────────────────────────────────────────

impl State {
    /// Is `event` the start of a turn that would not have happened but for
    /// ready notices? Any older message still untold makes it an ordinary one:
    /// the lane must see that turn whole to find what was lost.
    pub(super) fn is_ready_alone(&self, tag: &str, event: &TurnEvent) -> bool {
        let Some((lane, gen)) = message_of(event).filter(|(lane, _)| lane_has_ready(lane)) else {
            return false;
        };
        let Some(actor) = self.hub.lane(lane).and_then(|l| l.actors().get(tag)) else {
            return false;
        };
        let bucket = &actor.bucket;
        let mut said = bucket.inflight.iter().filter(|f| f.gen == gen).peekable();
        said.peek().is_some()
            && !bucket.untold_inflight().any(|f| f.gen < gen)
            && said.all(|f| !wakes_without_ready(&f.item))
            && bucket
                .inflight
                .iter()
                .any(|f| f.gen == gen && f.item.states.iter().any(|s| s == PULL_READY))
    }

    /// The turn `event` just started in `tag`'s session (and the hub has seen
    /// it): its lane forgets it, and it counts as a ready turn.
    pub(super) fn free_turn(&mut self, tag: &str, event: &TurnEvent, now: i64) {
        let Some((lane, gen)) = message_of(event) else {
            return;
        };
        self.hub_turn(tag, None, Turn::Discarded, now);
        self.ready_turns
            .entry(tag.to_owned())
            .or_default()
            .push(now);
        self.free_turns.insert(
            tag.to_owned(),
            FreeTurn {
                lane,
                gen,
                started_ms: now,
                ended_ms: None,
                born: false,
            },
        );
    }

    /// `event` reaches `tag`'s session, and the hub has not seen it yet. A
    /// free turn that queued a job is given back to its lane, so that its end
    /// counts for the loop guard.
    pub(super) fn before_turn(
        &mut self,
        tag: &str,
        event: &TurnEvent,
        now: i64,
    ) -> Vec<LaneEffect> {
        match event {
            TurnEvent::Completed | TurnEvent::Exited => match self.free_turns.get_mut(tag) {
                Some(free) if free.born && free.ended_ms.is_none() => self.unfree_turn(tag, now),
                Some(free) => {
                    free.ended_ms.get_or_insert(now);
                    Vec::new()
                }
                None => Vec::new(),
            },
            TurnEvent::Discarded => {
                let running = |free: &FreeTurn| free.ended_ms.is_none();
                if self.free_turns.get(tag).is_some_and(running) {
                    self.free_turns.remove(tag);
                    if let Some(turns) = self.ready_turns.get_mut(tag) {
                        turns.pop();
                    }
                }
                Vec::new()
            }
            _ => {
                self.free_turns.remove(tag);
                Vec::new()
            }
        }
    }

    /// `tag` queued a job (created at `created_ms`, when known). In a free turn
    /// it is counted when the turn ends; one learned of after the end counts
    /// now, when it was created inside the turn.
    pub(super) fn caused_in_free_turn(
        &mut self,
        tag: &str,
        created_ms: Option<i64>,
        now: i64,
    ) -> Vec<LaneEffect> {
        let Some(free) = self.free_turns.get_mut(tag) else {
            return Vec::new();
        };
        let Some(ended) = free.ended_ms else {
            free.born = true;
            return Vec::new();
        };
        if !created_ms.is_some_and(|at| at >= free.started_ms && at <= ended) {
            return Vec::new();
        }
        let mut effects = self.unfree_turn(tag, now);
        effects.extend(self.hub_turn(tag, None, Turn::Completed, now));
        effects
    }

    /// `tag` queued a job just now: a free turn it is in counts when it ends.
    pub(super) fn caused_in_running_free_turn(&mut self, tag: &str) {
        if let Some(free) = self.free_turns.get_mut(tag) {
            free.born |= free.ended_ms.is_none();
        }
    }

    /// Give a free turn back to its lane, as one that caused work.
    fn unfree_turn(&mut self, tag: &str, now: i64) -> Vec<LaneEffect> {
        let Some(free) = self.free_turns.remove(tag) else {
            return Vec::new();
        };
        let author = Author::Event { gen: free.gen };
        let effects = self.hub_turn(tag, Some(free.lane), Turn::Started { author }, now);
        if let Some(lane) = self.hub.lane_mut(free.lane) {
            lane.note_origin(tag, None);
        }
        effects
    }

    /// Tell the hub about a turn of `tag`'s.
    pub(super) fn hub_turn(
        &mut self,
        tag: &str,
        began_by: Option<&str>,
        turn: Turn,
        now: i64,
    ) -> Vec<LaneEffect> {
        self.hub.on_turn(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            tag,
            began_by,
            turn,
            now,
        )
    }

    /// The PR a job reports on.
    pub(super) fn job_pr(&self, job_id: &str) -> Option<String> {
        let rec = self.mother.jobs.get(job_id)?;
        Some(source::pr_subject(job_id, rec))
    }
}

/// The lanes a ready notice is told in.
fn lane_has_ready(lane: &str) -> bool {
    lane == MAIN_LANE || lane == PR_LANE
}
