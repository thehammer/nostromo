//! "New sessions from devices" (`docs/new-session-from-devices.md`), from
//! outside the daemons: a real primary, a real **personal** satellite `sat`, its
//! operator app, an accepted Act iPhone and a fake `claude`. Agents, the code
//! root and the no-codebase folder are all in temp dirs.
//!
//! The phone's signed bytes are written here from the contract, not taken from
//! the daemon's code.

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

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;

use nostromo::ipc::protocol::{FocusMeta, NewSessionGate};

const WORK: &str = "office";
const PROTECTED: &str = "patient-vault";

/// The satellite reads its agents and code root from the environment; put it
/// back when the test ends (the rig's exclusive lock is still held then).
struct EnvRestore(Vec<(&'static str, Option<OsString>)>);

impl EnvRestore {
    fn set(&mut self, name: &'static str, value: Option<&Path>) {
        self.0.push((name, std::env::var_os(name)));
        match value {
            Some(v) => std::env::set_var(name, v),
            None => std::env::remove_var(name),
        }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (name, was) in self.0.drain(..).rev() {
            match was {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
    }
}

struct Mac {
    // Field order is drop order: sessions and env end under the rig's lock.
    _sessions: SatelliteSessions,
    _env: EnvRestore,
    phone: Phone,
    key: DeviceKey,
    app: App,
    _admin: Conn,
    sat: Sat,
    primary: Rig,
    disk: TempDir,
}

/// `(state, reason, tag)`.
type Told = (ActState, Option<ActRefusal>, Option<String>);

#[derive(Default, Clone, Copy)]
struct Ask<'a> {
    agent: &'a str,
    project: Option<&'a str>,
    label: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
}

const CODY_IN_BLOG: Ask<'static> = Ask {
    model: None,
    effort: None,
    agent: "cody",
    project: Some("blog"),
    label: None,
};

impl Mac {
    async fn new() -> Mac {
        let primary = Rig::with_sessions().await;
        let disk = TempDir::new().unwrap();
        let agents = disk.path().join("agents");
        let code = disk.path().join("code");
        std::fs::create_dir_all(&agents).unwrap();
        for a in ["cody", "claudia", "perri"] {
            std::fs::write(agents.join(format!("{a}.md")), "---\n---\n").unwrap();
        }
        for p in ["blog", PROTECTED] {
            std::fs::create_dir_all(code.join(p)).unwrap();
        }
        let mut env = EnvRestore(Vec::new());
        env.set("NOSTROMO_AGENTS_DIR", Some(&agents));
        env.set("NOSTROMO_CODE_ROOT", Some(&code));
        env.set("NOSTROMO_SPACES_ROOT", None);
        env.set("NOSTROMO_QA_DAEMON", None);
        // Creating a focus writes the process-wide sent ledger.
        let teri = disk.path().join("teri");
        env.set("NOSTROMO_TERI_DIR", Some(&teri));
        nostromo::data::work::sent::install_ledger(Arc::new(
            nostromo::data::work::sent::SentLedger::new(teri.join("sent.json")),
        ));

        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let opts = Opts {
            phi_repos: Some(vec![PROTECTED.into()]),
            ..Opts::default()
        };
        let sat = join_with(&primary, HOST, Egress::Personal, true, &opts).await;
        let mut app = App::connect(&sat.socket).await;
        let mut phone = Phone::new(&primary, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        app.accept_and_check(&phone.id, &key, true).await;
        phone
            .state("the host accepting", |s| s.hosts == [HOST])
            .await;
        let guard = SatelliteSessions(Arc::clone(&sat.session_mgr));
        // Points CLAUDE_BIN at the fake; one session already open, one focus.
        spawn_fake_session(&sat, TAG);
        open_registry(&sat, &[(TAG, "/code/notes")]);
        Mac {
            _sessions: guard,
            _env: env,
            phone,
            key,
            app,
            _admin: admin,
            sat,
            primary,
            disk,
        }
    }

    async fn with_switch_on() -> Mac {
        let mut mac = Mac::new().await;
        mac.switch_on().await;
        mac
    }

    async fn switch_on(&mut self) {
        let rid = request_id();
        let nonce = self.app.nonce.clone();
        self.app
            .send(&ClientMsg::DeviceSessionsSet {
                request_id: rid.clone(),
                enabled: true,
                operator_nonce: Some(nonce),
            })
            .await;
        let reply = self
            .app
            .next_matching("the switch's new state", |m| state_of(m, &rid).is_some())
            .await;
        assert_eq!(state_of(&reply, &rid), Some((Some(true), false)));
    }

    /// A signed create for `host`.
    fn create(&self, host: &str, ask: Ask<'_>) -> (String, ClientMsg) {
        let field = |v: Option<&str>| match v {
            Some(v) => format!("{}:{v}\n", v.len()),
            None => "-\n".to_string(),
        };
        let body = [
            Some(ask.agent),
            ask.project,
            ask.model,
            ask.effort,
            ask.label,
        ]
        .map(field)
        .concat();
        let id = fresh_action_id();
        let proof = Signer::new(&self.key, &self.phone.id).proof(
            "session_create",
            host,
            "new_session",
            body.as_bytes(),
            &id,
            real_now_ms(),
        );
        let msg = ClientMsg::DeviceActSessionCreate {
            host: host.into(),
            agent: ask.agent.into(),
            project: ask.project.map(str::to_string),
            model: ask.model.map(str::to_string),
            effort: ask.effort.map(str::to_string),
            label: ask.label.map(str::to_string),
            proof,
            extra: Default::default(),
        };
        (id, msg)
    }

    /// Send a create and read what the phone is told, to the last word.
    async fn run(&mut self, (id, msg): &(String, ClientMsg)) -> Vec<Told> {
        self.phone.conn.send(msg).await;
        let mut told = Vec::new();
        loop {
            let m = self
                .phone
                .conn
                .next_matching("a result of the create", |m| result_of(m, id).is_some())
                .await;
            let ServerMsg::DeviceActResult {
                state, reason, tag, ..
            } = m
            else {
                unreachable!()
            };
            told.push((state, reason, tag));
            if matches!(
                state,
                ActState::SessionStarted | ActState::Refused | ActState::Lost
            ) {
                return told;
            }
        }
    }

    /// Ask what `host` offers; the reply.
    async fn options(&mut self, host: &str) -> ServerMsg {
        let rid = request_id();
        self.phone
            .conn
            .send(&ClientMsg::NewSessionOptionsGet {
                host: host.into(),
                request_id: rid.clone(),
            })
            .await;
        self.phone
            .conn
            .next_matching("the options", move |m| {
                matches!(m, ServerMsg::NewSessionOptions { request_id, .. } if *request_id == rid)
            })
            .await
    }

    /// What must not change when a create is refused: sessions, focuses and
    /// no-codebase folders.
    fn footprint(&self) -> (usize, usize, usize) {
        let mgr = self.sat.session_mgr.lock().unwrap();
        (
            mgr.list().len(),
            mgr.focus_registry().len(),
            self.spaces().len(),
        )
    }

    fn spaces(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.primary.tmp.path().join("home/.nostromo-spaces"))
            .map(|d| d.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    }

    fn focus(&self, tag: &str) -> FocusMeta {
        self.sat
            .session_mgr
            .lock()
            .unwrap()
            .focus_registry()
            .into_iter()
            .find(|f| f.tag == tag)
            .unwrap_or_else(|| panic!("no focus {tag}"))
    }
}

/// `(enabled, refused)` of the switch state answering `rid`.
fn state_of(m: &ServerMsg, rid: &str) -> Option<(Option<bool>, bool)> {
    match m {
        ServerMsg::DeviceSessionsState {
            request_id: Some(r),
            enabled,
            error,
        } if r == rid => Some((*enabled, error.is_some())),
        _ => None,
    }
}

/// The focus list a connection is given for `host`.
async fn focus_list(conn: &mut Conn, host: Option<&str>) -> Vec<FocusMeta> {
    conn.send(&ClientMsg::FocusList {
        host: host.map(str::to_string),
    })
    .await;
    match conn
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await
    {
        ServerMsg::FocusListResp { focuses, .. } => focuses,
        _ => unreachable!(),
    }
}

fn tag_of(told: &[Told]) -> String {
    match told {
        [(ActState::Received, None, None), (ActState::SessionStarted, None, Some(tag))] => {
            tag.clone()
        }
        other => panic!("not a started session: {other:?}"),
    }
}

fn gives_nothing(m: &ServerMsg) -> bool {
    match m {
        ServerMsg::NewSessionOptions {
            gate,
            agents,
            models,
            projects,
            default_agent,
            ..
        } => {
            *gate != NewSessionGate::Open
                && agents.is_empty()
                && models.is_empty()
                && projects.is_empty()
                && default_agent.is_none()
        }
        _ => true,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_switch_is_off_until_turned_on_and_a_signed_create_leaves_nothing() {
    let mut mac = Mac::new().await;
    let before = mac.footprint();

    let reply = mac.options(HOST).await;
    assert!(gives_nothing(&reply), "{reply:?}");
    assert!(matches!(
        reply,
        ServerMsg::NewSessionOptions {
            gate: NewSessionGate::SwitchedOff,
            ..
        }
    ));

    let create = mac.create(
        HOST,
        Ask {
            agent: "cody",
            ..Ask::default()
        },
    );
    assert_eq!(
        mac.run(&create).await,
        [(ActState::Refused, Some(ActRefusal::SessionsOff), None)]
    );
    assert_eq!(mac.footprint(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_operator_app_on_that_mac_reads_or_changes_the_switch() {
    let mut mac = Mac::new().await;

    // A local program that is not the app.
    let mut local = Rig::unix_at(&mac.sat.socket, vec![]).await;
    for set in [false, true] {
        let rid = request_id();
        let msg = if set {
            ClientMsg::DeviceSessionsSet {
                request_id: rid.clone(),
                enabled: true,
                operator_nonce: Some(mac.app.nonce.clone()),
            }
        } else {
            ClientMsg::DeviceSessionsGet {
                request_id: rid.clone(),
            }
        };
        local.send(&msg).await;
        let reply = local
            .next_matching("the refusal", |m| state_of(m, &rid).is_some())
            .await;
        assert_eq!(state_of(&reply, &rid), Some((None, true)), "{reply:?}");
    }

    // The app with a nonce that is not its own.
    let rid = request_id();
    mac.app
        .send(&ClientMsg::DeviceSessionsSet {
            request_id: rid.clone(),
            enabled: true,
            operator_nonce: Some("not-the-nonce".into()),
        })
        .await;
    let reply = mac
        .app
        .next_matching("the refusal", |m| state_of(m, &rid).is_some())
        .await;
    assert_eq!(state_of(&reply, &rid), Some((None, true)));

    // The phone itself.
    mac.phone
        .conn
        .send(&ClientMsg::DeviceSessionsSet {
            request_id: request_id(),
            enabled: true,
            operator_nonce: None,
        })
        .await;
    mac.phone.conn.sync().await;

    assert!(!mac.sat.server.device_sessions().enabled());
    assert!(!mac.primary.server.device_sessions().enabled());

    let rid = request_id();
    mac.app
        .send(&ClientMsg::DeviceSessionsGet {
            request_id: rid.clone(),
        })
        .await;
    let reply = mac
        .app
        .next_matching("the state", |m| state_of(m, &rid).is_some())
        .await;
    assert_eq!(state_of(&reply, &rid), Some((Some(false), false)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_choices_go_only_to_the_connection_that_asked_and_name_no_path() {
    let mut mac = Mac::with_switch_on().await;
    let mut other = mac.phone.second_connection(&mac.primary).await;

    let reply = mac.options(HOST).await;
    let ServerMsg::NewSessionOptions {
        host,
        gate,
        agents,
        default_agent,
        projects,
        ..
    } = &reply
    else {
        unreachable!()
    };
    assert_eq!(host.as_deref(), Some(HOST));
    assert_eq!(*gate, NewSessionGate::Open);
    let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["claudia", "cody"]);
    assert_eq!(default_agent.as_deref(), Some("claudia"));
    assert_eq!(projects, &["blog"]);

    let frame = mac
        .phone
        .conn
        .raw
        .iter()
        .rfind(|f| f.contains("\"new_session_options\""))
        .expect("the raw frame");
    for root in [mac.disk.path(), mac.primary.tmp.path()] {
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!frame.contains(&name), "a path in {frame}");
    }

    other.conn.sync().await;
    assert!(
        !other
            .conn
            .take_all()
            .iter()
            .any(|m| matches!(m, ServerMsg::NewSessionOptions { .. })),
        "another connection of the same phone was told"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_create_makes_one_attachable_session_however_often_it_is_sent() {
    let mut mac = Mac::with_switch_on().await;
    let mut watching = mac
        .primary
        .device(&mac.phone.token, &[], vec![Topic::Focuses])
        .await;
    let (sessions, focuses, _) = mac.footprint();
    let create = mac.create(HOST, CODY_IN_BLOG);

    let tag = tag_of(&mac.run(&create).await);

    assert_eq!(mac.footprint(), (sessions + 1, focuses + 1, 0));
    assert!(mac
        .sat
        .session_mgr
        .lock()
        .unwrap()
        .list()
        .iter()
        .any(|s| s.tag == tag && s.agent_name == "cody" && s.alive));
    assert_eq!(mac.focus(&tag).display_name, "Cody in Blog");

    // The phone finds it and attaches.
    let seen = {
        let start = Instant::now();
        loop {
            let list = focus_list(&mut mac.phone.conn, Some(HOST)).await;
            if let Some(f) = list.into_iter().find(|f| f.tag == tag) {
                break f;
            }
            assert!(start.elapsed() < READ_TIMEOUT, "the focus never appeared");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    assert_eq!(seen.started_from, None);
    mac.phone
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: tag.clone(),
            host: Some(HOST.into()),
            approval_cards: false,
        })
        .await;
    mac.phone
        .conn
        .next_matching("the transcript snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;

    // The Mac itself is told which device started it; no phone is.
    let mut on_the_mac = Rig::unix_at(&mac.sat.socket, vec![]).await;
    let local = focus_list(&mut on_the_mac, None).await;
    let here = local.iter().find(|f| f.tag == tag).expect("listed locally");
    assert_eq!(here.started_from.as_deref(), Some(PHONE));
    watching.sync().await;
    for raw in watching.raw.iter().chain(mac.phone.conn.raw.iter()) {
        assert!(!raw.contains("started_from"), "{raw}");
    }

    // The same signed frame again.
    assert_eq!(
        mac.run(&create).await,
        [(ActState::SessionStarted, None, Some(tag.clone()))]
    );
    assert_eq!(mac.footprint(), (sessions + 1, focuses + 1, 0));

    // The Mac's log names the agent and the session, and nothing else chosen.
    let raw = raw_log(&sat_log(&mac.sat));
    assert!(!raw.contains("blog"), "{raw}");
    assert!(entries_of(&sat_log(&mac.sat)).iter().any(|e| {
        e.result == Some(ActState::SessionStarted)
            && e.tag == tag
            && e.agent.as_deref() == Some("cody")
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_with_no_codebase_runs_in_a_new_private_folder_under_its_clean_label() {
    let mut mac = Mac::with_switch_on().await;
    let create = mac.create(
        HOST,
        Ask {
            agent: "cody",
            project: None,
            label: Some("  tidy\nnotes "),
            ..Ask::default()
        },
    );
    let tag = tag_of(&mac.run(&create).await);
    let spaces = mac.spaces();
    assert_eq!(spaces.len(), 1);
    let mode = std::fs::metadata(&spaces[0]).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    let focus = mac.focus(&tag);
    assert_eq!(focus.project_path, None);
    assert_eq!(focus.label.as_deref(), Some("tidy notes"));
    assert!(!raw_log(&sat_log(&mac.sat)).contains("tidy"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_cannot_start_leaves_no_session_focus_or_folder() {
    let mut mac = Mac::with_switch_on().await;
    let before = mac.footprint();
    std::env::set_var(CLAUDE_BIN_ENV, mac.disk.path().join("no-such-claude"));
    let create = mac.create(
        HOST,
        Ask {
            agent: "cody",
            ..Ask::default()
        },
    );
    let told = mac.run(&create).await;
    assert_eq!(
        told.last(),
        Some(&(ActState::Refused, Some(ActRefusal::StartFailed), None)),
        "{told:?}"
    );
    assert_eq!(mac.footprint(), before);
    assert!(mac
        .sat
        .session_mgr
        .lock()
        .unwrap()
        .unacknowledged_device_focuses()
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_protected_repository_a_path_or_a_built_in_agent_is_never_accepted() {
    let mut mac = Mac::with_switch_on().await;
    let before = mac.footprint();
    for (agent, project) in [
        ("cody", Some(PROTECTED)),
        ("cody", Some("../code/blog")),
        ("perri", Some("blog")),
    ] {
        let create = mac.create(
            HOST,
            Ask {
                agent,
                project,
                label: None,
                ..Ask::default()
            },
        );
        assert_eq!(
            mac.run(&create).await,
            [(ActState::Refused, Some(ActRefusal::ChoicesChanged), None)],
            "{agent} {project:?}"
        );
    }
    assert_eq!(mac.footprint(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mac_that_withdrew_its_acceptance_offers_nothing_and_starts_nothing() {
    let mut mac = Mac::with_switch_on().await;
    let before = mac.footprint();
    mac.app
        .accept_and_check(&mac.phone.id, &mac.key, false)
        .await;
    mac.phone
        .state("the host withdrawing", |s| s.hosts.is_empty())
        .await;

    let reply = mac.options(HOST).await;
    assert!(gives_nothing(&reply), "{reply:?}");

    let create = mac.create(HOST, CODY_IN_BLOG);
    assert_eq!(
        mac.run(&create).await,
        [(ActState::Refused, Some(ActRefusal::NotAccepted), None)]
    );
    assert_eq!(mac.footprint(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_primary_itself_and_a_work_mac_are_refused_and_asked_nothing() {
    let mut mac = Mac::with_switch_on().await;
    let own = match mac.phone.conn.welcome.clone() {
        Some(ServerMsg::Welcome { host: Some(h), .. }) => h,
        other => panic!("the primary's Welcome names no host: {other:?}"),
    };
    let mut work = raw_sat(&mac.primary, WORK, Egress::Work).await;

    for (host, reason) in [
        (own.as_str(), ActRefusal::HostUnreachable),
        (WORK, ActRefusal::EgressMetadata),
    ] {
        mac.phone
            .conn
            .send(&ClientMsg::NewSessionOptionsGet {
                host: host.into(),
                request_id: request_id(),
            })
            .await;
        let create = mac.create(host, CODY_IN_BLOG);
        assert_eq!(
            mac.run(&create).await,
            [(ActState::Refused, Some(reason), None)],
            "{host}"
        );
        mac.phone.conn.sync().await;
        for m in mac.phone.conn.take_all() {
            assert!(gives_nothing(&m), "{host}: {m:?}");
        }
    }

    assert!(mac.primary.session_mgr.lock().unwrap().list().is_empty());
    work.settle().await;
    assert!(!work.was_sent_an_act());
    assert!(
        !work
            .seen
            .iter()
            .any(|f| f.to_string().contains("new_session_options_get")),
        "a work Mac was asked for its choices: {:#?}",
        work.seen
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_change_of_the_switch_is_audited() {
    let mac = Mac::with_switch_on().await;
    let day = chrono::Duration::days(1);
    let now = chrono::Utc::now();
    let audit = mac
        .sat
        .broker
        .audit()
        .read(
            now - day..now + day,
            &nostromo::approvals::audit::AuditFilter::default(),
        )
        .unwrap();
    let switched = audit
        .iter()
        .filter(|e| {
            matches!(
                &e.event,
                nostromo::approvals::audit::Event::DeviceSessionsSwitched { enabled: true, by }
                    if by == "operator_app"
            )
        })
        .count();
    assert_eq!(switched, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chosen_model_is_the_new_focuses_own_and_an_untouched_choice_records_nothing() {
    let mut mac = Mac::with_switch_on().await;
    // A catalogue the installed CLI has vouched for, as a probe would leave it.
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_catalog_initialize.json");
    let reply = serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();
    let catalog = nostromo::model::catalog::ModelCatalog::from_initialize_response(
        &reply,
        chrono::Utc::now(),
    )
    .expect("the fixture has models");
    mac.sat
        .session_mgr
        .lock()
        .unwrap()
        .model_hub()
        .set_catalog(catalog);
    let offered = match mac.options(HOST).await {
        ServerMsg::NewSessionOptions { models, .. } => models,
        other => panic!("not a list: {other:?}"),
    };
    let row = offered
        .iter()
        .rfind(|row| !row.efforts.is_empty())
        .expect("the catalogue offers a model with efforts");
    let effort = row.efforts.last().map(String::as_str);
    let records = mac
        .sat
        .session_mgr
        .lock()
        .unwrap()
        .model_hub()
        .paths
        .focus_models
        .clone();

    let create = mac.create(
        HOST,
        Ask {
            model: Some(&row.alias),
            effort,
            ..CODY_IN_BLOG
        },
    );
    let chosen = tag_of(&mac.run(&create).await);
    let create = mac.create(HOST, CODY_IN_BLOG);
    let untouched = tag_of(&mac.run(&create).await);

    let recorded = nostromo::model::store::focus_record(&records, &chosen)
        .expect("the choice was recorded")
        .target();
    assert_eq!(recorded.model, row.alias);
    assert_eq!(recorded.effort.as_deref(), effort);
    // Nothing chosen is recorded for the other: at most the default that any
    // new focus starts on.
    let other = nostromo::model::store::focus_record(&records, &untouched);
    assert!(other.is_none_or(|r| r.source != nostromo::model::store::ModelSource::Focus));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_new_session_takes_a_message_at_once_and_is_announced_to_an_app_that_connects_later() {
    let mut mac = Mac::with_switch_on().await;
    let create = mac.create(HOST, CODY_IN_BLOG);
    let tag = tag_of(&mac.run(&create).await);

    let id = fresh_action_id();
    let proof = Signer::new(&mac.key, &mac.phone.id).proof(
        "send",
        HOST,
        &tag,
        b"hello",
        &id,
        real_now_ms(),
    );
    let send = ClientMsg::DeviceActSend {
        host: HOST.into(),
        tag: tag.clone(),
        text: "hello".into(),
        proof,
        images: vec![],
    };
    mac.phone.conn.send(&send).await;
    // `received` first; the word after it says whether the session took it.
    let outcome = loop {
        let m = mac
            .phone
            .conn
            .next_matching("a result of the send", |m| result_of(m, &id).is_some())
            .await;
        match m {
            ServerMsg::DeviceActResult {
                state: ActState::Received,
                ..
            } => continue,
            ServerMsg::DeviceActResult { state, reason, .. } => break (state, reason),
            _ => unreachable!(),
        }
    };
    assert_eq!(outcome.1, None, "{outcome:?}");
    assert!(
        !matches!(outcome.0, ActState::Refused | ActState::Lost),
        "{outcome:?}"
    );

    let mut later = App::connect(&mac.sat.socket).await;
    later
        .next_matching(
            "the session the app has not seen",
            |m| matches!(m, ServerMsg::FocusCreated { meta, .. } if meta.tag == tag),
        )
        .await;
}
