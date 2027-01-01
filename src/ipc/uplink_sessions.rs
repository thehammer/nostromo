//! New sessions from devices on a **personal** satellite
//! (`docs/new-session-from-devices.md`): the gate, the choices a device is
//! offered, the start of the session it chose, and the small card that says
//! whether this Mac takes part.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tracing::warn;

use super::{Env, LocalDispatch, UplinkRelay};
use crate::data::authored_prs::{safe_read::read_small_file, working_copy::origin_url};
use crate::ipc::act::acceptances::Standing;
use crate::ipc::act::session::{SessionChoice, SessionDone, SessionPlan};
use crate::ipc::act::ActRefusal;
use crate::ipc::device_sessions::{
    build_choices, check_choice, clean_label, default_name, NewSessionChoices, OptionsInputs,
};
use crate::ipc::devices::Egress;
use crate::ipc::protocol::{NewSessionGate, ServerMsg};
use crate::ipc::uplink_wire::UplinkFrame;
use crate::mcp::tools::create_focus::{
    create_device_focus, device_tag, org_from_remote_url, DeviceFocusRequest,
};
use crate::model::hub::{probe_before_use, ModelHub, FIRST_PROBE_WAIT};
use crate::model::ModelTarget;

/// The card is sent this often with no change, so a primary or a filter that
/// missed one is made current again.
const REFRESH_EVERY: Duration = Duration::from_secs(300);

/// The part of [`device_sessions_gate`] that does not depend on the device.
fn host_sessions_gate(relay: &UplinkRelay) -> NewSessionGate {
    if !relay
        .uplink_facts()
        .is_some_and(|f| f.egress == Egress::Personal)
    {
        return NewSessionGate::NotPersonal;
    }
    if !relay.sessions_switch().enabled() {
        return NewSessionGate::SwitchedOff;
    }
    NewSessionGate::Open
}

/// Where `device_id` stands, in this order: a personal host → the "New sessions
/// from devices" switch on → the device accepted here now, as an iPhone or
/// iPad. The one gate the options read (on the request) and the signed create
/// use.
pub(crate) fn device_sessions_gate(relay: &UplinkRelay, device_id: &str) -> NewSessionGate {
    match host_sessions_gate(relay) {
        NewSessionGate::Open => {}
        closed => return closed,
    }
    match relay.standing(device_id) {
        Standing::Accepted { kind, .. } if kind.rules().may_start_sessions => NewSessionGate::Open,
        _ => NewSessionGate::NotAccepted,
    }
}

/// What the choices are read from.
#[derive(Clone)]
pub(super) struct SessionSources {
    dispatch: LocalDispatch,
    /// The protected repositories, after this Mac's exemptions.
    protected: Vec<String>,
    config_path: Option<PathBuf>,
}

impl SessionSources {
    pub(super) fn of(env: &Env) -> Self {
        Self {
            dispatch: env.dispatch.clone(),
            protected: env.setup.phi_repos.clone(),
            config_path: env.config_path.clone(),
        }
    }

    fn code_root(&self) -> PathBuf {
        self.config_path
            .as_deref()
            .and_then(|p| crate::config::Config::load(Some(p)).ok())
            .unwrap_or_default()
            .code_root_dir()
    }

    fn hub(&self) -> Arc<ModelHub> {
        self.dispatch
            .focus_host()
            .session_mgr
            .lock()
            .unwrap()
            .model_hub()
    }

    /// What is on offer now. Blocking (directory reads).
    fn choices(&self, code_root: &Path) -> NewSessionChoices {
        let hub = self.hub();
        let catalog = hub.catalog();
        let mut models = catalog.families_wire();
        models.extend(catalog.newer_wire());
        build_choices(&OptionsInputs {
            agents_dir: &crate::model::policy::agents_dir(),
            code_root,
            protected_repos: &self.protected,
            models,
            start_model: &|agent| {
                let (model, effort, _) =
                    crate::model::store::resolve_for_new_focus(&hub.paths.defaults, agent, None);
                (model, effort)
            },
        })
    }

    /// Check a device's choice against a freshly built list.
    pub(super) fn plan(&self, choice: &SessionChoice<'_>) -> Result<SessionPlan, ActRefusal> {
        let code_root = self.code_root();
        let choices = self.choices(&code_root);
        check_choice(
            &choices,
            choice.agent,
            choice.project,
            choice.model,
            choice.effort,
        )?;
        let target = match (choice.model, choice.effort) {
            (None, None) => None,
            (model, effort) => {
                // An effort alone goes with the model the agent starts on.
                let start = choices
                    .agents
                    .iter()
                    .find(|a| a.name == choice.agent)
                    .and_then(|a| a.model.as_deref());
                Some(ModelTarget {
                    model: model
                        .or(start)
                        .ok_or(ActRefusal::ChoicesChanged)?
                        .to_string(),
                    effort: effort.map(str::to_string),
                })
            }
        };
        Ok(SessionPlan {
            tag: device_tag(choice.agent),
            agent: choice.agent.to_string(),
            project: choice.project.map(|p| code_root.join(p)),
            target,
            label: clean_label(choice.label),
            started_from: choice.device_name.to_string(),
        })
    }

    /// Start `plan` off the caller's thread, and say how it ended.
    pub(super) fn start(&self, plan: SessionPlan, done: SessionDone) {
        let sources = self.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(move || {
                    let result = sources.start_now(plan, &done);
                    done.finish(result);
                });
            }
            Err(_) => done.finish(Err(ActRefusal::StartFailed)),
        }
    }

    fn start_now(&self, plan: SessionPlan, done: &SessionDone) -> Result<String, ActRefusal> {
        if plan.target.is_some() {
            self.vouch_for_catalogue()?;
        }
        let project_name = plan
            .project
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned());
        let (cwd, folder) = match &plan.project {
            Some(project) => (project.clone(), None),
            None => {
                let folder = self.space_folder()?;
                (folder.clone(), Some(folder))
            }
        };
        let org = plan.project.as_deref().and_then(project_org);
        let title = plan
            .label
            .clone()
            .unwrap_or_else(|| default_name(&plan.agent, project_name.as_deref()));
        let request = DeviceFocusRequest {
            tag: plan.tag,
            agent: plan.agent,
            title,
            label: plan.label,
            cwd,
            no_codebase: folder.is_some(),
            org,
            target: plan.target,
            started_from: plan.started_from,
        };
        let created = done.still_allowed().and_then(|()| {
            create_device_focus(&self.dispatch.focus_host(), request).map_err(|e| {
                warn!("a device's session could not be started: {}", e.code());
                ActRefusal::StartFailed
            })
        });
        if let (Err(_), Some(folder)) = (&created, folder) {
            // Only ever an empty folder made a moment ago.
            let _ = std::fs::remove_dir(folder);
        }
        created
    }

    /// A chosen model reaches `--model` only once the installed CLI has
    /// vouched for the catalogue: otherwise start nothing.
    fn vouch_for_catalogue(&self) -> Result<(), ActRefusal> {
        let hub = self.hub();
        if !hub.catalog().is_empty() && !hub.verified_this_run() {
            probe_before_use(&hub, FIRST_PROBE_WAIT);
            if !hub.verified_this_run() {
                warn!("a device's session was not started: its model could not be checked");
                return Err(ActRefusal::StartFailed);
            }
        }
        Ok(())
    }

    fn space_folder(&self) -> Result<PathBuf, ActRefusal> {
        let (Some(root), Some(home)) = (crate::conversations::spaces_root(), dirs_next::home_dir())
        else {
            return Err(ActRefusal::StartFailed);
        };
        crate::conversations::create_space_folder(&root, &home, &self.code_root()).map_err(|e| {
            warn!("no folder for a session with no codebase: {e}");
            ActRefusal::StartFailed
        })
    }
}

/// The owner of a project's origin remote, read from the git config itself: no
/// git process to wait for.
fn project_org(project: &Path) -> Option<String> {
    let config = read_small_file(&project.join(".git").join("config"))?;
    org_from_remote_url(&origin_url(&config)?)
}

/// The card this Mac publishes: whether it takes part, and nothing else.
fn card(relay: &UplinkRelay) -> ServerMsg {
    let gate = host_sessions_gate(relay);
    ServerMsg::DeviceSessionsCard {
        host: None,
        supported: gate != NewSessionGate::NotPersonal,
        gate,
    }
}

/// Publish the card at the start, on every change of the switch and every
/// [`REFRESH_EVERY`]. The uplink's filter retains the last one and sends it
/// again on (re)connect.
pub(super) async fn publisher_task(relay: Arc<UplinkRelay>, tx: broadcast::Sender<ServerMsg>) {
    let mut switch = relay.sessions_switch().subscribe();
    loop {
        let _ = tx.send(card(&relay));
        tokio::select! {
            r = switch.changed() => if r.is_err() { return },
            () = tokio::time::sleep(REFRESH_EVERY) => {}
        }
    }
}

/// Answer a device's `new_session_options_get`, routed by the primary under
/// `id` for `device_id`: the choices when the device's gate is open, else only
/// why not. The directories are read off the runtime's threads.
pub(super) fn answer_options(
    env: &Env,
    out: &mpsc::Sender<UplinkFrame>,
    id: String,
    request_id: &str,
    device_id: Option<&str>,
) {
    let gate = device_id.map_or(NewSessionGate::NotAccepted, |d| {
        device_sessions_gate(&env.relay, d)
    });
    if gate == NewSessionGate::NotPersonal {
        super::note_dropped("a new-session read on a host that is not personal");
        return;
    }
    let sources = SessionSources::of(env);
    let out = out.clone();
    let host = env.setup.host.clone();
    let request_id = request_id.to_string();
    tokio::task::spawn_blocking(move || {
        let choices = match gate {
            NewSessionGate::Open => sources.choices(&sources.code_root()),
            _ => NewSessionChoices::default(),
        };
        let msg = ServerMsg::NewSessionOptions {
            host: Some(host),
            request_id,
            gate,
            agents: choices.agents,
            default_agent: choices.default_agent,
            models: choices.models,
            projects: choices.projects,
            truncated: choices.truncated,
        };
        if out.try_send(UplinkFrame::Reply { id, msg }).is_err() {
            super::note_dropped("a new-session list (the uplink's queue is full)");
        }
    });
}
