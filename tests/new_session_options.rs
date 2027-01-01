//! "New sessions from devices" (`docs/new-session-from-devices.md`), the parts
//! with no daemon around them: what a Mac offers, what it accepts back, the
//! names and labels it makes, the no-codebase folder, the switch, the signed
//! body and how a device-started focus survives the Mac app's registry pushes.
//!
//! Everything lives in temp dirs. Names are invented.

use std::collections::HashMap;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use nostromo::config::Config;
use nostromo::conversations::create_space_folder;
use nostromo::ipc::act::session::{session_create_body, SessionCreateBody};
use nostromo::ipc::act::ActRefusal;
use nostromo::ipc::device_sessions::{
    build_choices, check_choice, clean_label, default_name, DeviceSessionsSwitch,
    NewSessionChoices, OptionsInputs,
};
use nostromo::ipc::protocol::{
    DeviceSessionsError, FocusMeta, ModelFamilyWire, NewSessionAgent, ServerMsg,
};
use nostromo::ipc::SessionManager;
use tempfile::TempDir;

// ── what a Mac offers ─────────────────────────────────────────────────────────

const PROTECTED: &str = "patient-vault";

fn family(alias: &str, efforts: &[&str]) -> ModelFamilyWire {
    ModelFamilyWire {
        alias: alias.into(),
        display_name: alias.to_uppercase(),
        resolved: None,
        efforts: efforts.iter().map(|e| e.to_string()).collect(),
        rank: 1,
    }
}

struct Mac {
    tmp: TempDir,
}

impl Mac {
    fn new() -> Mac {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("agents")).unwrap();
        std::fs::create_dir_all(tmp.path().join("code")).unwrap();
        Mac { tmp }
    }

    fn agents_dir(&self) -> PathBuf {
        self.tmp.path().join("agents")
    }

    fn code(&self) -> PathBuf {
        self.tmp.path().join("code")
    }

    fn agent(&self, name: &str) {
        std::fs::write(self.agents_dir().join(format!("{name}.md")), "---\n---\n").unwrap();
    }

    fn repo(&self, name: &str) -> PathBuf {
        let dir = self.code().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A clone in folder `name` whose origin is `url`.
    fn clone_of(&self, name: &str, url: &str) {
        let git = self.repo(name).join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(
            git.join("config"),
            format!("[core]\n\tbare = false\n[remote \"origin\"]\n\turl = {url}\n"),
        )
        .unwrap();
    }

    fn choices(&self) -> NewSessionChoices {
        let protected = vec![PROTECTED.to_string()];
        let start = |agent: &str| match agent {
            "cody" => (Some("opus".to_string()), Some("high".to_string())),
            _ => (None, None),
        };
        let (agents_dir, code_root) = (self.agents_dir(), self.code());
        build_choices(&OptionsInputs {
            agents_dir: &agents_dir,
            code_root: &code_root,
            protected_repos: &protected,
            models: vec![family("opus", &["low", "high"])],
            start_model: &start,
        })
    }
}

fn agent_names(c: &NewSessionChoices) -> Vec<&str> {
    c.agents.iter().map(|a| a.name.as_str()).collect()
}

#[test]
fn the_agents_are_the_definition_files_sorted_with_what_each_would_start_on() {
    let mac = Mac::new();
    for a in ["redd", "cody", "claudia"] {
        mac.agent(a);
    }
    std::fs::write(mac.agents_dir().join("notes.txt"), "not an agent").unwrap();
    let c = mac.choices();
    assert_eq!(agent_names(&c), ["claudia", "cody", "redd"]);
    assert_eq!(
        c.agents[1],
        NewSessionAgent {
            name: "cody".into(),
            model: Some("opus".into()),
            effort: Some("high".into()),
        }
    );
    assert_eq!(c.models, [family("opus", &["low", "high"])]);
    assert!(!c.truncated);
}

#[test]
fn built_in_agents_are_never_offered_even_plugin_qualified() {
    let mac = Mac::new();
    for a in ["fred", "mother", "Perri", "teri", "x:perri", "huey", "cody"] {
        mac.agent(a);
    }
    assert_eq!(agent_names(&mac.choices()), ["cody"]);
}

#[test]
fn claudia_is_the_default_agent_when_present_else_the_first() {
    let mac = Mac::new();
    assert_eq!(mac.choices().default_agent, None);
    mac.agent("redd");
    mac.agent("cody");
    assert_eq!(mac.choices().default_agent.as_deref(), Some("cody"));
    mac.agent("claudia");
    assert_eq!(mac.choices().default_agent.as_deref(), Some("claudia"));
}

#[test]
fn projects_are_the_visible_folders_of_the_code_root_by_name_only() {
    let mac = Mac::new();
    mac.repo("web-shop");
    mac.repo("blog"); // no git at all: still a folder to work in
    mac.clone_of("tools", "git@git.example.invalid:acme/tools.git");
    mac.repo(".hidden");
    mac.repo("blog/nested");
    std::fs::write(mac.code().join("README.md"), "a file").unwrap();
    assert_eq!(mac.choices().projects, ["blog", "tools", "web-shop"]);
}

#[test]
fn a_worktree_or_a_link_out_of_the_code_root_is_not_a_project() {
    let mac = Mac::new();
    mac.repo("blog");
    let worktree = mac.repo("blog-feature");
    std::fs::write(worktree.join(".git"), "gitdir: ../blog/.git/worktrees/x\n").unwrap();
    let outside = mac.tmp.path().join("private-notes");
    std::fs::create_dir_all(&outside).unwrap();
    symlink(&outside, mac.code().join("shortcut")).unwrap();
    assert_eq!(mac.choices().projects, ["blog"]);
}

#[test]
fn a_protected_repository_is_left_out_by_its_folder_name() {
    let mac = Mac::new();
    for n in [
        "patient-vault",
        "patient-vault-2",
        "patient-vault.old",
        "patient-vaulting",
    ] {
        mac.repo(n);
    }
    assert_eq!(mac.choices().projects, ["patient-vaulting"]);
}

#[test]
fn a_clone_of_a_protected_repository_under_another_name_is_left_out() {
    let mac = Mac::new();
    mac.clone_of("notes-a", "git@git.example.invalid:acme/patient-vault.git");
    mac.clone_of("notes-b", "https://git.example.invalid/acme/patient-vault");
    mac.clone_of("blog", "https://git.example.invalid/acme/blog.git");
    assert_eq!(mac.choices().projects, ["blog"]);
}

#[test]
fn a_repository_whose_git_config_cannot_be_read_is_left_out() {
    let mac = Mac::new();
    mac.repo("blog");
    // A directory where the file should be: unreadable for any user.
    std::fs::create_dir_all(mac.repo("mystery").join(".git/config")).unwrap();
    assert_eq!(mac.choices().projects, ["blog"]);
}

#[test]
fn long_lists_are_cut_and_say_so() {
    let mac = Mac::new();
    for n in 0..201 {
        mac.agent(&format!("agent-{n:03}"));
    }
    let c = mac.choices();
    assert_eq!((c.agents.len(), c.truncated), (200, true));

    let mac = Mac::new();
    for n in 0..501 {
        mac.repo(&format!("repo-{n:03}"));
    }
    let c = mac.choices();
    assert_eq!((c.projects.len(), c.truncated), (500, true));
}

// ── what a Mac accepts back ───────────────────────────────────────────────────

fn offered() -> NewSessionChoices {
    let agent = |name: &str, model: Option<&str>| NewSessionAgent {
        name: name.into(),
        model: model.map(str::to_string),
        effort: None,
    };
    NewSessionChoices {
        agents: vec![agent("cody", Some("opus")), agent("tiny", Some("haiku"))],
        default_agent: Some("cody".into()),
        models: vec![family("haiku", &[]), family("opus", &["low", "high"])],
        projects: vec!["blog".into()],
        truncated: false,
    }
}

#[test]
fn a_listed_agent_project_model_and_effort_are_accepted() {
    let c = offered();
    for (project, model, effort) in [
        (Some("blog"), None, None),
        (None, None, None),
        (Some("blog"), Some("opus"), Some("high")),
        (None, None, Some("low")), // cody's own model takes it
        (None, Some("haiku"), None),
    ] {
        assert_eq!(
            check_choice(&c, "cody", project, model, effort),
            Ok(()),
            "{project:?} {model:?} {effort:?}"
        );
    }
}

#[test]
fn anything_not_on_the_list_is_choices_changed() {
    let c = offered();
    type Case<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<&'a str>);
    let cases: [Case; 11] = [
        ("redd", None, None, None),
        ("perri", None, None, None),
        ("cody", Some("shop"), None, None),
        ("cody", Some("/srv/code/blog"), None, None),
        ("cody", Some(".."), None, None),
        ("cody", Some("blog/.."), None, None),
        ("cody", Some("./blog"), None, None),
        ("cody", None, Some("gpt-9"), None),
        ("cody", None, None, Some("ludicrous")),
        ("cody", None, Some("haiku"), Some("high")),
        ("tiny", None, None, Some("high")),
    ];
    for (agent, project, model, effort) in cases {
        assert_eq!(
            check_choice(&c, agent, project, model, effort),
            Err(ActRefusal::ChoicesChanged),
            "{agent} {project:?} {model:?} {effort:?}"
        );
    }
}

// ── labels and names ──────────────────────────────────────────────────────────

#[test]
fn a_label_is_made_one_clean_line() {
    assert_eq!(clean_label(None), None);
    assert_eq!(
        clean_label(Some("  fix the footer  ")).as_deref(),
        Some("fix the footer")
    );
    assert_eq!(clean_label(Some("a\nb\tc")).as_deref(), Some("a b c"));
    assert_eq!(
        clean_label(Some("safe\u{202E}txt\u{200B}\u{7}\u{2066}!")).as_deref(),
        Some("safetxt!")
    );
}

#[test]
fn a_label_with_nothing_left_in_it_is_no_label() {
    for empty in ["", "   ", "\n\t", "\u{200B}\u{202E}\u{1b}"] {
        assert_eq!(clean_label(Some(empty)), None, "{empty:?}");
    }
}

#[test]
fn a_label_is_capped_at_sixty_characters_not_bytes() {
    let long = "é".repeat(100);
    assert_eq!(clean_label(Some(&long)), Some("é".repeat(60)));
}

#[test]
fn the_default_name_says_the_agent_and_where_it_works() {
    assert_eq!(
        default_name("cody", Some("orbit-console")),
        "Cody in Orbit Console"
    );
    assert_eq!(default_name("cody", None), "Cody (no codebase)");
}

// ── the signed body ───────────────────────────────────────────────────────────

fn body<'a>(agent: &'a str, project: Option<&'a str>, label: Option<&'a str>) -> String {
    session_create_body(&SessionCreateBody {
        agent,
        project,
        model: None,
        effort: None,
        label,
        has_extra: false,
    })
}

#[test]
fn the_signed_body_length_prefixes_each_field_in_bytes_and_marks_absent_ones() {
    assert_eq!(
        body("cody", Some("blog"), Some("café")),
        "4:cody\n4:blog\n-\n-\n5:café\n"
    );
    assert_eq!(body("cody", None, None), "4:cody\n-\n-\n-\n-\n");
    assert_ne!(body("cody", Some(""), None), body("cody", None, None));
}

#[test]
fn a_newline_in_one_field_cannot_pass_for_the_next_field() {
    assert_ne!(
        body("cody", Some("blog\n-\n-\n1:x"), None),
        body("cody", Some("blog"), Some("x"))
    );
}

// ── the no-codebase folder ────────────────────────────────────────────────────

struct Home {
    tmp: TempDir,
}

impl Home {
    fn new() -> Home {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("home/Code")).unwrap();
        Home { tmp }
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn code(&self) -> PathBuf {
        self.home().join("Code")
    }

    fn spaces(&self) -> PathBuf {
        self.home().join(".nostromo-spaces")
    }

    fn make(&self, root: &Path) -> std::io::Result<PathBuf> {
        create_space_folder(root, &self.home(), &self.code())
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn each_space_is_a_new_empty_private_folder_under_the_root() {
    let h = Home::new();
    // The user's own settings do not make the home folder unfit.
    std::fs::create_dir_all(h.home().join(".claude")).unwrap();
    std::fs::write(h.home().join(".claude/settings.json"), "{}").unwrap();
    let a = h.make(&h.spaces()).unwrap();
    let b = h.make(&h.spaces()).unwrap();
    assert_ne!(a, b);
    for folder in [&a, &b] {
        assert_eq!(folder.parent(), Some(h.spaces().as_path()));
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
        assert_eq!(mode(folder), 0o700);
    }
    assert_eq!(mode(&h.spaces()), 0o700);
}

#[test]
fn a_root_that_is_a_link_the_home_folder_or_inside_the_code_root_is_refused() {
    let h = Home::new();
    let real = h.tmp.path().join("elsewhere");
    std::fs::create_dir_all(&real).unwrap();
    symlink(&real, h.spaces()).unwrap();
    assert!(h.make(&h.spaces()).is_err(), "a symlinked root");
    assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);

    assert!(h.make(&h.home()).is_err(), "the home folder");
    let inside = h.code().join("spaces");
    assert!(h.make(&inside).is_err(), "inside the code root");
    assert!(!inside.exists(), "nothing was left behind");
}

#[test]
fn a_root_under_a_repository_or_instructions_claude_would_read_is_refused() {
    for unfit in [".git", "CLAUDE.md", ".mcp.json", ".claude/settings.json"] {
        let h = Home::new();
        let parent = h.tmp.path().join("work");
        let marker = parent.join(unfit);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "x").unwrap();
        let root = parent.join("spaces");
        assert!(h.make(&root).is_err(), "{unfit}");
        assert!(!root.exists(), "{unfit}: nothing was left behind");
    }
}

// ── the switch ────────────────────────────────────────────────────────────────

fn saved_value(path: &Path) -> bool {
    Config::load(Some(path))
        .unwrap()
        .devices
        .sessions_from_devices
}

#[test]
fn the_switch_is_off_by_default_and_a_change_is_saved_and_announced() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("config.toml");
    let switch = DeviceSessionsSwitch::default();
    assert!(!switch.enabled());
    assert!(!Config::default().devices.sessions_from_devices);
    switch.configure(false, Some(config.clone()));
    let mut changes = switch.subscribe();
    changes.mark_unchanged();
    switch.set(true).unwrap();
    assert!(switch.enabled());
    assert!(changes.has_changed().unwrap());
    assert!(saved_value(&config));
    switch.set(false).unwrap();
    assert!(!switch.enabled());
    assert!(!saved_value(&config));
}

#[test]
fn a_change_that_cannot_be_saved_is_not_applied() {
    let dir = TempDir::new().unwrap();
    let not_a_file = dir.path().join("config.toml");
    std::fs::create_dir_all(&not_a_file).unwrap();
    let switch = DeviceSessionsSwitch::default();
    switch.configure(false, Some(not_a_file));
    assert_eq!(switch.set(true), Err(DeviceSessionsError::SaveFailed));
    assert!(!switch.enabled());
}

#[test]
fn a_caller_that_is_not_the_operator_app_is_not_told_the_value() {
    let switch = DeviceSessionsSwitch::default();
    switch.configure(true, None);
    let ServerMsg::DeviceSessionsState { enabled, error, .. } =
        switch.state(Some("r".into()), Some(DeviceSessionsError::NotOperatorApp))
    else {
        panic!("not a device_sessions_state");
    };
    assert_eq!(enabled, None);
    assert_eq!(error, Some(DeviceSessionsError::NotOperatorApp));
}

// ── a device-started focus against the Mac app's registry pushes ──────────────

fn focus(tag: &str) -> FocusMeta {
    serde_json::from_value(serde_json::json!({
        "tag": tag, "display_name": tag, "agent_name": "cody", "is_built_in": false,
    }))
    .unwrap()
}

struct Daemon {
    tmp: TempDir,
    mgr: SessionManager,
}

impl Daemon {
    fn new() -> Daemon {
        let tmp = TempDir::new().unwrap();
        let mgr = Self::manager(tmp.path());
        Daemon { tmp, mgr }
    }

    fn manager(dir: &Path) -> SessionManager {
        let mut mgr = SessionManager::with_store_path(dir.join("ids.json"));
        mgr.configure_device_focus_store(dir.join("device-focuses.json"));
        mgr
    }

    fn restart(self) -> Daemon {
        let Daemon { tmp, mgr } = self;
        drop(mgr);
        let mgr = Self::manager(tmp.path());
        Daemon { tmp, mgr }
    }

    fn push(&mut self, tags: &[&str]) {
        self.mgr
            .set_focus_registry(tags.iter().map(|t| focus(t)).collect());
    }

    fn registry(&self) -> HashMap<String, FocusMeta> {
        self.mgr
            .focus_registry()
            .into_iter()
            .map(|f| (f.tag.clone(), f))
            .collect()
    }

    fn unacknowledged(&self) -> Vec<String> {
        self.mgr
            .unacknowledged_device_focuses()
            .into_iter()
            .map(|f| f.tag)
            .collect()
    }
}

#[test]
fn a_device_started_focus_survives_pushes_that_have_not_heard_of_it() {
    let mut d = Daemon::new();
    d.mgr.add_device_focus(focus("new-1")).unwrap();
    assert!(d.registry().contains_key("new-1"));
    for _ in 0..3 {
        d.push(&["mac-1"]);
    }
    d.push(&[]);
    d.push(&["mac-1"]);
    assert!(d.registry().contains_key("new-1"));
    assert_eq!(d.unacknowledged(), ["new-1"]);
}

#[test]
fn once_the_mac_names_it_it_is_an_ordinary_focus_and_can_be_removed() {
    let mut d = Daemon::new();
    d.mgr.add_device_focus(focus("new-1")).unwrap();
    d.push(&["mac-1", "new-1"]);
    assert!(d.unacknowledged().is_empty());
    d.push(&["mac-1"]);
    assert!(!d.registry().contains_key("new-1"));

    // And a restart does not bring it back.
    let mut d = d.restart();
    d.push(&["mac-1"]);
    assert!(d.unacknowledged().is_empty());
    assert!(!d.registry().contains_key("new-1"));
}

#[test]
fn an_unacknowledged_device_focus_is_kept_over_a_restart_in_a_private_file() {
    let mut d = Daemon::new();
    let mut meta = focus("new-1");
    meta.started_from = Some("Rivera iPhone".into());
    d.mgr.add_device_focus(meta).unwrap();
    assert_eq!(mode(&d.tmp.path().join("device-focuses.json")), 0o600);
    let mut d = d.restart();
    assert_eq!(d.unacknowledged(), ["new-1"]);
    d.push(&["mac-1"]);
    assert_eq!(
        d.registry()["new-1"].started_from.as_deref(),
        Some("Rivera iPhone")
    );
}

#[test]
fn a_link_into_a_subfolder_of_a_protected_repository_or_a_worktree_is_left_out() {
    let mac = Mac::new();
    let records = mac.code().join("records");
    std::fs::create_dir_all(records.join(".git")).unwrap();
    std::fs::create_dir_all(records.join("tools")).unwrap();
    std::fs::write(
        records.join(".git").join("config"),
        format!("[remote \"origin\"]\n\turl = git@host:acme/{PROTECTED}.git\n"),
    )
    .unwrap();
    std::os::unix::fs::symlink(records.join("tools"), mac.code().join("tools")).unwrap();
    let branch = mac.code().join("branch");
    std::fs::create_dir_all(branch.join("docs")).unwrap();
    std::fs::write(branch.join(".git"), "gitdir: /elsewhere\n").unwrap();
    std::os::unix::fs::symlink(branch.join("docs"), mac.code().join("docs")).unwrap();

    let projects = mac.choices().projects;

    for name in ["records", "tools", "branch", "docs"] {
        assert!(!projects.iter().any(|p| p == name), "{name}: {projects:?}");
    }
}

/// The app is told neither the folder of a session with no codebase nor that it
/// has none, so its pushes leave both out.
#[test]
fn a_push_from_the_mac_does_not_lose_a_device_focuses_folder_or_origin() {
    let mut d = Daemon::new();
    let mut meta = focus("new-1");
    meta.cwd = Some("/spaces/one".into());
    meta.no_codebase = Some(true);
    meta.started_from = Some("Rivera iPhone".into());
    d.mgr.add_device_focus(meta).unwrap();

    for _ in 0..2 {
        d.push(&["mac-1", "new-1"]);
        let kept = d.registry().remove("new-1").unwrap();
        assert_eq!(kept.cwd.as_deref(), Some("/spaces/one"));
        assert_eq!(kept.no_codebase, Some(true));
        assert_eq!(kept.started_from.as_deref(), Some("Rivera iPhone"));
    }
    let mut d = d.restart();
    d.push(&["new-1"]);
    assert_eq!(d.registry()["new-1"].cwd.as_deref(), Some("/spaces/one"));
}

#[test]
fn a_device_focus_that_cannot_be_written_down_leaves_nothing_behind() {
    let mut d = Daemon::new();
    // A directory where the file belongs: the write fails.
    std::fs::create_dir_all(d.tmp.path().join("device-focuses.json")).unwrap();
    assert!(d.mgr.add_device_focus(focus("new-1")).is_err());
    assert!(!d.registry().contains_key("new-1"));
    assert!(d.unacknowledged().is_empty());
}
