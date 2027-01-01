//! New sessions from devices, on this Mac (`docs/new-session-from-devices.md`):
//! the switch, what a new session may be started with, and the checks a
//! device's choice goes through.
//!
//! **The switch** is off by default and changed live only by the verified
//! operator app (a person's click, with the connection's nonce).
//! `[devices] sessions_from_devices` in `config.toml` is where it lives; a hand
//! edit applies on the next start. [`DeviceSessionsSwitch::set`] writes the file
//! **first** and applies the change only if the write worked. (The same shape as
//! `device_perri`.)
//!
//! **The choices** ([`build_choices`]) are read fresh from disk each time: the
//! agents and project folders the Mac's own dialog lists, less built-in agents
//! and protected repositories. Names only, never a path. Anything that cannot be
//! decided is left out, and nothing says how much was.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use super::act::session::is_agent_name;
use super::act::ActRefusal;
use super::protocol::{DeviceSessionsError, ModelFamilyWire, NewSessionAgent, ServerMsg};
use super::uplink::PhiScope;
use crate::data::authored_prs::safe_read::read_small_file;

/// The most agents one list carries.
pub const MAX_AGENTS: usize = 200;
/// The most projects one list carries.
pub const MAX_PROJECTS: usize = 500;
/// The longest folder name offered, in characters.
const MAX_NAME_CHARS: usize = 128;
/// The longest label, as the Mac's own dialog cuts it.
const MAX_LABEL_CHARS: usize = 60;
/// The agent the Mac's dialog starts on, when it is there.
const PREFERRED_AGENT: &str = "claudia";

/// Where the switch's state is sent: a local operator-app connection.
type FollowerTx = UnboundedSender<ServerMsg>;

pub struct DeviceSessionsSwitch {
    on: watch::Sender<bool>,
    /// The `config.toml` the switch is written to; `None` (tests): applied in
    /// memory only.
    config_path: Mutex<Option<PathBuf>>,
    followers: Mutex<HashMap<String, FollowerTx>>,
}

impl Default for DeviceSessionsSwitch {
    fn default() -> Self {
        Self {
            on: watch::Sender::new(false),
            config_path: Mutex::default(),
            followers: Mutex::default(),
        }
    }
}

impl DeviceSessionsSwitch {
    /// Is the switch on?
    pub fn enabled(&self) -> bool {
        *self.on.borrow()
    }

    /// Start-up: the value `config.toml` holds, and the file a live change is
    /// written to.
    pub fn configure(&self, enabled: bool, config_path: Option<PathBuf>) {
        self.on.send_replace(enabled);
        *self.config_path.lock().unwrap() = config_path;
    }

    /// Switch it, from the verified operator app: the file is written, then the
    /// change is applied. A failed save applies nothing.
    pub fn set(&self, enabled: bool) -> Result<(), DeviceSessionsError> {
        let path = self.config_path.lock().unwrap().clone();
        if let Some(path) = path {
            crate::config::edit::set_sessions_from_devices(&path, enabled)
                .map_err(|_| DeviceSessionsError::SaveFailed)?;
        }
        self.on.send_replace(enabled);
        Ok(())
    }

    /// A receiver that sees every change of the switch.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.on.subscribe()
    }

    /// An operator-app connection follows the switch from now on.
    pub fn follow(&self, conn_key: &str, tx: &FollowerTx) {
        self.followers
            .lock()
            .unwrap()
            .insert(conn_key.to_string(), tx.clone());
    }

    /// The state frame, in reply to `request_id`.
    pub fn state(
        &self,
        request_id: Option<String>,
        error: Option<DeviceSessionsError>,
    ) -> ServerMsg {
        ServerMsg::DeviceSessionsState {
            request_id,
            // A refused peer is never told the value.
            enabled: (error != Some(DeviceSessionsError::NotOperatorApp)).then(|| self.enabled()),
            error,
        }
    }

    /// Tell every following operator-app connection the state now.
    pub fn announce(&self) {
        let frame = self.state(None, None);
        self.followers
            .lock()
            .unwrap()
            .retain(|_, tx| tx.send(frame.clone()).is_ok());
    }
}

/// The model and effort a new focus of the named agent would start on.
pub type StartModel<'a> = dyn Fn(&str) -> (Option<String>, Option<String>) + 'a;

/// What the choices are built from.
pub struct OptionsInputs<'a> {
    /// Where agent definitions live (`model::policy::agents_dir`).
    pub agents_dir: &'a Path,
    /// The folder whose subfolders are the projects.
    pub code_root: &'a Path,
    /// The protected repositories, after this Mac's exemptions.
    pub protected_repos: &'a [String],
    /// This Mac's model catalogue.
    pub models: Vec<ModelFamilyWire>,
    /// The model and effort a new focus of an agent would start on.
    pub start_model: &'a StartModel<'a>,
}

/// What a new session may be started with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewSessionChoices {
    pub agents: Vec<NewSessionAgent>,
    pub default_agent: Option<String>,
    pub models: Vec<ModelFamilyWire>,
    /// Folder names under the code root.
    pub projects: Vec<String>,
    /// A list was cut short.
    pub truncated: bool,
}

/// Read what is on offer now. Blocking (directory reads).
pub fn build_choices(inputs: &OptionsInputs<'_>) -> NewSessionChoices {
    let mut agent_names = discover_agents(inputs.agents_dir);
    let mut projects = discover_projects(inputs.code_root, inputs.protected_repos.to_vec());
    let truncated = agent_names.len() > MAX_AGENTS || projects.len() > MAX_PROJECTS;
    agent_names.truncate(MAX_AGENTS);
    projects.truncate(MAX_PROJECTS);
    let default_agent = agent_names
        .iter()
        .find(|a| *a == PREFERRED_AGENT)
        .or_else(|| agent_names.first())
        .cloned();
    let agents = agent_names
        .into_iter()
        .map(|name| {
            let (model, effort) = (inputs.start_model)(&name);
            NewSessionAgent {
                name,
                model,
                effort,
            }
        })
        .collect();
    NewSessionChoices {
        agents,
        default_agent,
        models: inputs.models.clone(),
        projects,
        truncated,
    }
}

/// The `*.md` names in `dir`, sorted, less built-in agents and names a session
/// cannot be started with.
fn discover_agents(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md") && p.is_file())
        .filter_map(|p| p.file_stem()?.to_str().map(str::to_owned))
        .filter(|n| is_agent_name(n) && !super::peer::is_builtin_focus(n, n))
        .collect();
    names.sort();
    names
}

/// The project folders the Mac's dialog lists (direct, not hidden, not a
/// worktree), sorted, less protected repositories.
fn discover_projects(code_root: &Path, phi_repos: Vec<String>) -> Vec<String> {
    let Ok(real_root) = code_root.canonicalize() else {
        return Vec::new();
    };
    let scope = PhiScope::new(phi_repos);
    let mut names: Vec<String> = std::fs::read_dir(code_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.') && is_plain_name(name))
        .filter(|name| project_is_offered(&code_root.join(name), &real_root, &scope))
        .collect();
    names.sort();
    names
}

/// A name that reads the same once the device-facing text filter has run.
fn is_plain_name(name: &str) -> bool {
    super::peer::disclosable_text(name, MAX_NAME_CHARS).as_deref() == Some(name)
}

/// May `dir` be offered? A folder inside the code root that is not a worktree
/// and is not, by its path or its git remotes, a protected repository.
/// Anything that cannot be decided is `false`.
fn project_is_offered(dir: &Path, real_root: &Path, scope: &PhiScope) -> bool {
    let Ok(real) = dir.canonicalize() else {
        return false;
    };
    // A symlink out of the code root is not one of its projects.
    if !real.is_dir() || !real.starts_with(real_root) || real == real_root {
        return false;
    }
    if scope.path_is_phi(&dir.to_string_lossy()) || scope.path_is_phi(&real.to_string_lossy()) {
        return false;
    }
    // A link into a subfolder is still that repository: every folder from
    // the target up to the code root is judged by its own `.git`.
    real.ancestors()
        .take_while(|folder| *folder != real_root)
        .all(|folder| git_allows(folder, scope))
}

/// Does `folder`'s own `.git`, if it has one, leave it free to be offered?
fn git_allows(folder: &Path, scope: &PhiScope) -> bool {
    let dot_git = folder.join(".git");
    match std::fs::metadata(&dot_git) {
        // A folder without git is a project too.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        // A `.git` file is a worktree.
        Ok(meta) if meta.is_dir() => read_small_file(&dot_git.join("config"))
            .and_then(|config| remote_repo_names(&config))
            .is_some_and(|names| !names.iter().any(|n| scope.name_is_phi(n))),
        _ => false,
    }
}

/// Every path component of every remote URL in a git config's text; `None`
/// when the remotes cannot be known for certain. This reads only the plain
/// form git itself writes: anything it would need git's full grammar for (a
/// continued line, a quote or escape in a URL, a variable beside a section
/// header) or that changes where a URL points (`include`, `url` rewrites) is
/// `None`, so the project is not offered.
fn remote_repo_names(config: &str) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for line in config.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if line.starts_with('[') {
            let section = lone_section_name(line)?.to_ascii_lowercase();
            if section.starts_with("include") || section == "url" || section.starts_with("url.") {
                return None;
            }
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key.trim(), Some(value.trim())),
            None => (line, None),
        };
        if !key.eq_ignore_ascii_case("url") && !key.eq_ignore_ascii_case("pushurl") {
            continue;
        }
        let value = value?;
        let url = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if url.is_empty() || url.contains(['"', '\\', '#', ';']) {
            return None;
        }
        names.extend(
            url.split(['/', ':'])
                .map(|part| part.strip_suffix(".git").unwrap_or(part))
                .filter(|part| !part.is_empty())
                .map(str::to_string),
        );
    }
    Some(names)
}

/// The section name of a line that is a section header and nothing else
/// (`[core]`, `[remote "origin"]`), a trailing comment aside.
fn lone_section_name(line: &str) -> Option<&str> {
    let inside = line.strip_prefix('[')?;
    let end = inside.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))?;
    let (name, mut rest) = inside.split_at(end);
    if let Some(quoted) = rest.trim_start().strip_prefix('"') {
        let mut chars = quoted.char_indices();
        let close = loop {
            match chars.next()? {
                (_, '\\') => {
                    chars.next()?;
                }
                (i, '"') => break i,
                _ => {}
            }
        };
        rest = &quoted[close + 1..];
    }
    let after = rest.strip_prefix(']')?.trim_start();
    (after.is_empty() || after.starts_with(['#', ';'])).then_some(name)
}

/// Is what a device asked for on offer? Never substitutes a near match.
pub fn check_choice(
    choices: &NewSessionChoices,
    agent: &str,
    project: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), ActRefusal> {
    let no = ActRefusal::ChoicesChanged;
    let agent = choices.agents.iter().find(|a| a.name == agent).ok_or(no)?;
    if project.is_some_and(|p| !choices.projects.iter().any(|offered| offered == p)) {
        return Err(no);
    }
    if model.is_some_and(|m| !choices.models.iter().any(|row| row.alias == m)) {
        return Err(no);
    }
    if let Some(effort) = effort {
        // An effort alone is for the model the agent starts on.
        let wanted = model.or(agent.model.as_deref()).ok_or(no)?;
        let row = choices
            .models
            .iter()
            .find(|row| row.alias == wanted || row.resolved.as_deref() == Some(wanted))
            .ok_or(no)?;
        if !row.efforts.iter().any(|e| e == effort) {
            return Err(no);
        }
    }
    Ok(())
}

/// A label as the Mac's dialog keeps it: line breaks become spaces, control,
/// bidi and zero-width characters go, trimmed, at most 60 characters.
pub fn clean_label(raw: Option<&str>) -> Option<String> {
    let cleaned: String = raw?
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' => ' ',
            c => c,
        })
        .filter(|&c| {
            !(c.is_control()
                || matches!(
                    c,
                    '\u{061C}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{206F}'
                        | '\u{FEFF}'
                ))
        })
        .collect();
    let cut: String = cleaned.trim().chars().take(MAX_LABEL_CHARS).collect();
    Some(cut.trim().to_string()).filter(|l| !l.is_empty())
}

/// The Mac's own name for a focus with no label: "Cody in Admin Portal", or
/// "Cody (no codebase)".
pub fn default_name(agent: &str, project: Option<&str>) -> String {
    let agent = capitalized(agent);
    match project {
        Some(project) => {
            let repo: Vec<String> = project
                .split('-')
                .filter(|w| !w.is_empty())
                .map(capitalized)
                .collect();
            format!("{agent} in {}", repo.join(" "))
        }
        None => format!("{agent} (no codebase)"),
    }
}

/// Each run of letters and digits with its first character upper case.
fn capitalized(word: &str) -> String {
    let mut start = true;
    word.chars()
        .flat_map(|c| {
            let out: Vec<char> = if start {
                c.to_uppercase().collect()
            } else {
                c.to_lowercase().collect()
            };
            start = !c.is_alphanumeric() && c != '\'';
            out
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::remote_repo_names;

    fn names(config: &str) -> Vec<String> {
        remote_repo_names(config).expect("a plain config")
    }

    #[test]
    fn a_plain_config_gives_every_component_of_every_remote_url() {
        let config = "[core]\n\tbare = false\n# url = https://h/ignored\n\
                      [remote \"origin\"] # the usual\n\turl = git@host:acme/vault.git\n\
                      \tpushurl = \"/srv/vault/.git\"\n[branch \"a]b\"]\n\tmerge = refs/heads/x\n";
        let got = names(config);
        assert_eq!(got.iter().filter(|n| *n == "vault").count(), 2, "{got:?}");
        assert!(!got.iter().any(|n| n == "ignored"));
    }

    #[test]
    fn anything_needing_more_of_gits_grammar_is_undecided() {
        for config in [
            "[remote \"origin\"] url = git@host:acme/vault.git",
            "[remote \"origin\"]\nurl = git@host:acme/vault.git # mirror",
            "[remote \"origin\"]\nurl = git@host:acme/va\"ul\"t",
            "[remote \"origin\"]\nurl = git@host:acme/va\\\nult",
            "[remote \"origin\"]\nurl",
            "[url \"git@host:acme/vault\"]\ninsteadOf = x:",
            "[include]\npath = other",
            "[includeIf \"gitdir:~/\"]\npath = other",
            "[remote \"origin\"",
        ] {
            assert_eq!(remote_repo_names(config), None, "{config:?}");
        }
    }
}
