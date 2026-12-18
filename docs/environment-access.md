# Environment access: daemon-owned database tunnels

Agent sessions may **read production databases** (read-only, a person's click each time,
time-limited, audited, never the `production-admin` role) and **read and write staging**.
Production interactive shells stay hard-blocked by the
[production-shell guard](production-shell-guard.md).

Only the daemon (`nostromd`) opens a tunnel. It opens one when a **launcher script pinned in a
root-owned policy file** asks, through `nostromo tunnel open <id>`. Which environment a tunnel
reaches, with which AWS identity, for how long and through which database user is fixed by that
file, never by a profile name, `AWS_PROFILE`, `~/.aws/config` or anything else an agent can write.

Code: `src/env_access/`. Wire: `env_tunnel_*` and `env_policy_*` in `src/ipc/protocol.rs`.

A tunnel an agent starts **outside** the daemon (a sourced shell function or a script running
`aws ssm start-session`, which the guard never sees) is killed by the daemon's
[tunnel watcher](#the-tunnel-watcher) once a policy is loaded (with none it is only reported).

## The policy file

| Platform | Path |
|---|---|
| macOS | `/Library/Application Support/Nostromo/environments.toml` |
| Linux | `/etc/nostromo/environments.toml` |

The daemon trusts the file only when all of these hold. Anything else is **rejected**, and then no
tunnel of any class can open:

- it is opened without following a symlink (`symlink`) and is a regular file (`not_regular_file`);
- it is owned by root (`owner_not_root`) and not group- or other-writable (`writable_by_others`);
- it is at most 64 KiB (`too_large`);
- every directory above it, up to `/`, is owned by root and not group- or other-writable
  (`parent_insecure`; a root-owned sticky directory such as `/tmp` is accepted);
- it parses as TOML (`parse_error`) and matches the schema below (`schema_error`), with no tunnel
  that uses a forbidden role (`forbidden_role`) and no production tunnel that could write
  (`production_write`).

A missing file is **absent**: no tunnel opens. Any other failure to open it is `not_found`.

The file is read at daemon start, and after that only when the operator confirms a reload in the
Nostromo app (see "Reloading"). Editing it needs `sudo`: that is the person in the loop. A running
daemon picks up an edit only after a click; a daemon that restarts (which any same-user process can
cause) loads whatever root-owned file is there, so an edit made with `sudo` is in force from the next
restart whether or not it was confirmed.

`NOSTROMO_ENV_POLICY_PATH` and `NOSTROMO_ENV_POLICY_UID` (a uid, or `self`) move the file and its
expected owner, for tests only. Both conditions must hold:

- the build carries them: only test builds do (`cargo test`, or the `test-support` feature).
  `make daemon`, `make install-daemon` and the QA harness build without it, so a daemon you
  install refuses them whatever its environment says;
- the daemon is an isolated QA instance: `NOSTROMO_QA_DAEMON=1`, **and** a `HOME` that is not your
  account's home directory (read from the user database, which a same-user process cannot change),
  **and** a socket that is not the default `~/.nostromo/nostromd.sock` under that home.

The flag alone counts for nothing, because it comes from the daemon's launchd plist, which you
own and so can an agent. A daemon on the default `HOME` or socket refuses both overrides, logs a
warning and reads the root-owned file. The same rule applies to the flag's other effect: such a
daemon does not accept the QA app as the operator app either.

### Schema

Unknown keys are a schema error. Every value below is a **placeholder**.

```toml
version = 1
forbidden_roles = ["example-admin-role"]   # a tunnel naming one is rejected (production-admin always is)
watcher = "enforce"                        # the tunnel watcher: "enforce" | "observe" | "none" (absent: enforce)

[[tunnel]]
id = "staging-portal-read"                 # [a-z0-9-]{3,40}
class = "staging"                          # staging | production
access = "read"                            # read | write; production + write is rejected
host_class = "portal database"             # shown in prompts and audit; ≤ 40 of [A-Za-z0-9 -]
read_only_db_user = true                   # you attest the launcher's DB user can only SELECT
sso_start_url = "https://example.awsapps.com/start"
sso_region = "us-east-2"
sso_session = "example"                    # must match the session you `aws sso login` with
account_id = "000000000000"
role_name = "example-readonly"
region = "us-east-2"
target = "i-00000000000000000"             # the bastion instance
remote_host = "db.example.internal"
remote_port = 3306
ttl_secs = 3600                            # staging ≤ 14400 (default 3600); production ≤ 3600 (default 900)

[[launcher]]
name = "staging-db"                        # shown in prompts and audit
path = "/Users/example/.claude/lib/launchers/staging-db.sh"
sha256 = "<64 lowercase hex>"              # from `nostromo policy hash <path>`
tunnels = ["staging-portal-read"]

[ports]
first = 33100                              # local ports for tunnels: ≥ 1024, at most 200
last = 33199
```

Every production tunnel needs `access = "read"` and `read_only_db_user = true`.

## Launchers

A launcher is a script you own that asks the daemon for a tunnel and then connects through it with
its database user. To enrol one:

1. Write the script, then pin it: `nostromo policy hash /path/to/launcher.sh`.
2. Add a `[[launcher]]` entry with its absolute path, that hash and the tunnel ids it may ask for.
3. `sudo` to write the policy, then load it (daemon restart, or reload in the app).

Any change to the script changes its hash, and the daemon refuses it (`launcher_hash_mismatch`)
until you pin it again.

When `nostromo tunnel open` asks, the daemon reads one `ps` snapshot and walks up from the asking
process through at most 8 parents. A launcher matches when one of them runs the launcher's path as
`argv[0]`, or as the first non-option argument of `bash`, `sh` or `zsh` (how both `bash <path>` and
a shebang script show up). It then hashes the file **now** and compares it with the pin.

## The command line

| Command | What it does |
|---|---|
| `nostromo tunnel open <id>` | Asks the daemon and waits (up to the prompt's 120 s plus the start). Prints one line: `{"ok":true,"tunnel":"<id>","port":33100,"expires_at":"2026-01-01T00:00:00Z"}` and exits 0, or `{"ok":false,"error":"<code>"}` and exits 3. |
| `nostromo tunnel close <id>` | Closes it now. |
| `nostromo tunnel list` | The open tunnels (id, class, access, label, port, expiry). |
| `nostromo policy hash <path>` | The SHA-256 of that file. Reads only it; needs no daemon. |
| `nostromo policy check` | Judges the file the daemon would read and prints `{"state":"loaded"}`, `{"state":"absent"}` or `{"state":"rejected","reason":"<code>"}`. Changes nothing; exit 0 only when it would load. |

The tunnel listens on `127.0.0.1:<port>`; connect to it with the launcher's database user.

## Approval

| Tunnel | Approval |
|---|---|
| production (always `read`) | A person clicks Open in the Nostromo app, every time. |
| staging `read` with `read_only_db_user = true` | Auto-allowed (audited, no prompt). |
| staging `write`, or `read` without a read-only user | A person clicks Open. |

The prompt (`env_tunnel_confirm_request`) goes only to verified operator-app connections that
declared the `env_tunnel_confirm` capability. It shows the tunnel id, class, access, the
`host_class` label, the launcher's name, the TTL and the agent session the daemon found in the
asker's ancestry (`focus_tag`; never something the asker says). Only an answer from such a
connection counts. The Mac app declares the capability (a daemon that never sees it ends every prompt
`no_operator`).

### What the Mac app shows

The Mac app has two sheets and a banner. Every string below is pinned by a test
(`EnvAccessWordingTests`); `<...>` is a daemon field (or a focus name), shown as plain text on one line:
control, format, default-ignorable and blank-looking characters (U+2800, U+3164, U+115F, U+1160, U+FFA0) are
removed, every run of whitespace becomes one space, and the text is cut, with an ellipsis, at 60 characters
or 120 Unicode scalars, whichever comes first.

**The confirm sheet.** The title is "Open a production database connection?" or "Open a staging
database connection?". The rows, in order:

- "Environment: Production" or "Environment: Staging"
- "Access: Read-only" or "Access: Read and write"
- "Database: <host_class>"
- "Launcher: <launcher>"
- "Asked by: <the app's name for the focus>", or "Asked by: not a Nostromo session" when `focus_tag` is null.
  An agent can choose its session's name, so the name sits in a bordered box of its own.
- "Closes after: <N> minutes" (the TTL, rounded up to whole minutes)

The footer reads "Nothing else is shown here on purpose: no command or query text." The buttons are
"Open for <N> minutes" and "Deny". Deny is the default button and the Escape action; closing the sheet is
a Deny. Every row's value is a single line that truncates and never wraps into the rows below. Open is
off for the first second the sheet is on screen (and for a second after each time its window becomes
key) and while its window is not the key window. Open is mouse-only: it never takes the keyboard focus and
a key press never counts, so an agent that brings the app forward while you type elsewhere cannot turn
your Tab and Space into an Open. A synthesized click does nothing, in the user's app and in a QA build
started with `NOSTROMO_QA_ALLOW_SYNTHETIC_INPUT=1` alike. An Accessibility press with no event counts
only while VoiceOver is on: VoiceOver's own press (VO-Space) arrives that way. Production rows and the title use the app's warning
tint. There is one sheet at a time: a second request while one is on screen is answered Deny, and so is
any request the sheet cannot show truthfully (an unknown `class` or `access`, a missing field, a TTL of
zero, no window to show it in). The sheet shows only the closed fields of `env_tunnel_confirm_request`;
the wire has no command, query, path, host, account id or SSO URL, and the Swift types have no field for one.

When the daemon resolves the request, the sheet closes and a one-line banner says how it ended:
"Production database connection approved for <N> minutes", "Production database connection denied" or
"Production database connection timed out (no answer in 2 minutes)" ("Staging" for a staging tunnel).

**Environment Policy… (app menu).** A sheet with the state line, a preview and the recent notices.

- State line: "Environment policy loaded: 3 tunnels, 2 launchers", or "Environment policy not loaded:
  <reason in words>" (one wording for `absent` and for each rejection code). The daemon does not push
  its policy state, so the line reads "Environment policy status unknown. Choose Check for Changes…"
  until the app has asked.
- "Check for Changes…" sends `env_policy_reload_preview`. The preview shows what loading the file
  changes against the policy the daemon holds. Each tunnel line is "<id> · <Environment> · <Access> ·
  <label> · <N minutes> · opens without asking" (a staging read through a read-only user) or "… · asks each
  time"; each launcher line is "<name> · can open: <id>, <id>". Under it a change line: "Added", "Removed"
  or "Changed: <aspects>", the aspects in words ("environment", "access", "read-only user", "where it
  connects", "time limit", "which launchers can open it", "label"; for a launcher "script" and "tunnels it
  can open"). Never what it connects to: no host, account or role. Added and changed entries come first
  (with changed settings: "Changed: watcher", "Changed: forbidden roles", "Changed: local port range"), then
  "Removed", then "Unchanged: <N> entries", collapsed. "Watcher: stops AWS sessions an agent starts outside
  Nostromo" or "Watcher: only reports AWS sessions started outside Nostromo, never stops them".
- Changes that move or loosen a tunnel carry a warning in plain words: "This changes where a production
  tunnel connects." (or "staging write tunnel", "staging tunnel"), "This makes a tunnel production.",
  "This changes a production tunnel to staging.", "This lets a staging tunnel write.", "This lets a staging
  tunnel open without asking.", "This changes the read-only user of a production tunnel." (or "staging write
  tunnel"), "This lets AWS sessions an agent starts outside Nostromo keep running.", "This changes which
  roles no tunnel may use."
- With no policy loaded the preview says "No policy is loaded now, so everything below is new." A label
  with anything outside printable ASCII is marked " (unusual characters)" (the daemon's schema allows
  only ASCII letters, digits, spaces and hyphens in labels, so any change to a label, lookalike or not,
  is shown as "Changed: label"). A daemon too old to send change marks gets "This daemon can't say what
  changed. Below is everything in the file, not just the changes." above the whole file.
- The lists scroll; "Load" and "Keep Current" stay below them, always on screen. "Load" sends
  `env_policy_reload_confirm` (a person's click only, never synthetic input, even in a QA build). "Keep
  Current" is the default button and drops the preview.
  The result is a line under the state; a `preview_stale` refusal reads "The file changed since this
  preview. Check again."
- "Recent" lists the watcher's last 20 notices (kept in memory).

**Watcher notice.** When the process watcher (G2w) stops an AWS session an agent started outside Nostromo, the
app shows a banner, "Stopped an AWS session an agent started outside Nostromo (<focus name>)"; one the watcher
only saw reads "An AWS session started outside Nostromo" (never a focus). Each is added to "Recent". The app
decodes `env_tunnel_unsanctioned` (`kind`, `focus_tag`, `action`); an `action` other than `killed` is worded as
"seen", so a banner never says a session was stopped unless the daemon said so.

## Limits and TTLs

- At most one production and two staging tunnels at once; the same id never twice.
- One prompt waits at a time (per daemon).
- After a denial, the same tunnel id is refused for 60 s; the same after the asker went away while
  its prompt was up. After a prompt nobody answered within 120 s, it is refused for 5 min, so an
  agent cannot put a production prompt up every two minutes to wear you down.
- A tunnel closes at its TTL. Nothing extends it; ask again for a new one (and a new click).
- On close (TTL, `tunnel close`, daemon shutdown, a policy change that alters or removes its entry,
  or the CLI exiting) the daemon sends SIGTERM to the tunnel's process group and SIGKILL 5 s later.
- Tunnels are ledgered in `~/.nostromo/env-access/tunnel-processes.json`; a daemon that died
  without closing them has them swept at its next start.

## How the daemon runs the AWS CLI

Before every spawn the daemon rewrites `~/.nostromo/env-access/aws-config` (directory 0700, file
0600) with one `[profile nostromo-<id>]` and its `[sso-session …]` from the policy entry, and keeps
an empty `aws-credentials` (0600) beside it. It runs, by argv and without a shell:

```
aws ssm start-session --target <target> --document-name AWS-StartPortForwardingSessionToRemoteHost \
  --parameters host=<remote_host>,portNumber=<remote_port>,localPortNumber=<port> \
  --profile nostromo-<id> --region <region>
```

with an allowlisted environment (`HOME`, `USER`, `LANG`, `TMPDIR`, a fixed `PATH`) plus
`AWS_CONFIG_FILE` and `AWS_SHARED_CREDENTIALS_FILE` pointing at those two files. No `AWS_PROFILE`,
no `NOSTROMO_*`. One tunnel starts at a time. The tunnel is ready within 15 s when the plugin
has said it opened the port, the port accepts and the CLI is still running; the two files must
then still hold exactly what the daemon wrote, or the tunnel is refused (`tunnel_failed`). The daemon never runs
`aws sso login`: an expired session is reported (`aws_session_expired`) and you log in yourself.

## Reloading

The operator app asks for a preview (`env_policy_reload_preview`): the daemon validates the file as
at start and answers with closed facts only (tunnel ids, classes, access, labels, TTLs, whether the
database user is read-only, launcher names, the tunnel ids each launcher may open and whether each
launcher's pin changed), never account ids, roles, hosts, paths or URLs. It also says what loading the
file changes against the policy it holds (`policy::diff`), additively on the same frame:

- `current`: the state the daemon holds now (`loaded`, `absent`, `rejected`), the baseline. A daemon
  that sends change marks always sends it.
- Per tunnel and launcher, `change`: `added`, `changed` or `unchanged` (entries are matched by tunnel
  id and launcher name, so reordering, whitespace and comments change nothing); for `changed`,
  `changed` lists the aspects: for a tunnel `class`, `access`, `read_only_db_user`, `target` (any of the
  SSO start URL, region and session, account, role, region, bastion, database host or port), `ttl` (the
  effective TTL), `launcher_set` (which launchers may ask for it), `label`; for a launcher `script` (its
  path or pin) and `tunnels` (the set it may ask for).
- `removed_tunnels` and `removed_launchers`: the loaded entries the file no longer has (`change:
  removed`). With no file that can be loaded, every loaded entry is removed.
- `watcher` (the file's setting) and `settings_changed` (`watcher`, `forbidden_roles`, `ports`).

With no policy loaded every entry is `added`. Confirming
(`env_policy_reload_confirm`) works only from the same connection, within 120 s, with the file
unchanged since the preview (else `preview_unknown`, `preview_expired` or `preview_stale`). Open
tunnels keep running to their own expiry unless their entry changed or vanished; those close with
reason `policy_changed`.

## The tunnel watcher

The guard reads the text of each tool call, so a sourced shell function or a script whose body runs
`aws ssm start-session` opens a tunnel it never sees. The daemon closes that by behaviour: it reads
the process table every second and looks at every process that is

- `session-manager-plugin` (the executable's basename), or
- the AWS CLI (`aws`, `aws2`, or `python*` running `-m awscli`, a script named `aws`, or `-c` code
  that names `awscli`) whose
  arguments hold `ssm` … `start-session`, `ecs` … `execute-command` or `ecs` … `run-task`.

Reading every process's full command line is what made `ps -axo …,args=` expensive, so each poll
reads only the cheap facts of every process (parent, process group, the kernel's short name of the
executable, whether it has a controlling terminal, start time: macOS `proc_pidinfo`, Linux
`/proc/<pid>/stat`) and reads the arguments only of the processes whose executable name could match
above (`session-manager-plugin`, `aws`, `aws2`, `python*`). A poll that cannot read the table is
logged and retried, never fatal.

### Its mode

| Policy file | Mode | What it does |
|---|---|---|
| None (absent, unreadable or rejected) | `observe` | Reports what it **would** kill; never kills. |
| Valid, `watcher` absent or `"enforce"` | `enforce` | Kills what it can tie to an agent session (below). |
| Valid, `watcher = "observe"` | `observe` | Reports only. |
| Valid, `watcher = "none"` | `none` | Off: reads no process table, reports nothing. |

So installing the daemon never starts killing: nothing is killed until you have written a policy
(and with it the broker's sanctioned tunnels exist). The daemon log says which mode it starts in
(`env access watcher: started mode=observe source=no_policy`) and when a reloaded policy changes it
(`mode changed`). `nostromo.get_daemon_diagnostics` reports it as
`"env_access_watcher": {"mode": "observe", "source": "no_policy"}` (`source`: `policy`,
`no_policy`, or `not_running` when the daemon could not open its audit log and runs no watcher), and
the `env_policy_state` reply to a reload carries the same object as `watcher`.

### What it does with each process

1. **Sanctioned**, and left alone, when it or one of its ancestors is a tunnel in the broker's live
   ledger (a daemon-opened tunnel and the plugin it starts), or it is in such a tunnel's process
   group and nothing ties it to an agent session (step 2): the plugin a tunnel's CLI left behind. A
   process an agent moved into a tunnel's group with `setpgid` is still attributed and killed, alone.
2. **Attributed** to an agent session: `ancestry` when one of its ancestors is a live agent session's
   `claude`; else `env_marker` when its environment holds `NOSTROMO_AGENT_SESSION` equal to a live
   session's focus tag (every agent session's `claude` is spawned with it, so everything it starts
   inherits it; user terminals scrub it). Only that one variable is read (macOS `KERN_PROCARGS2`,
   Linux `/proc/<pid>/environ`, processes of the daemon's own uid only), and nothing else of the
   environment is kept. Else `none`.
3. **Acted on**, once per process:

| Attribution | `enforce` | `observe` (and no policy) |
|---|---|---|
| `ancestry` | SIGKILL to its process group | audited `seen` |
| `env_marker`, no controlling terminal | SIGKILL to its process group | audited `seen` |
| `env_marker`, with a controlling terminal | audited `seen`, never killed | audited `seen` |
| `none` | audited `seen`, never killed (the operator's own terminal) | the same |

**A controlling terminal means a person's terminal.** An agent session's `claude` runs on pipes,
not a terminal, so nothing it starts has one. A terminal that carries the marker anyway inherited
it: a tmux server first started from inside an agent session copies the marker into its global
environment, so every pane you later open in that server carries it, and so does an editor or
anything long-lived an agent launched. Those processes are only reported, never killed on the
marker alone. Attribution by ancestry is unchanged: a process whose parent chain reaches a live
session's `claude` is killed whether or not it has a terminal. (If you run `nostromd` itself in a
terminal instead of under launchd, its sessions inherit that terminal, and `env_marker` tunnels are
then only reported.)

**The kill.** The group is killed, not only the process, so the AWS CLI and its plugin go together.
The process alone is killed instead when its group is the daemon's own, pid 0 or 1, a broker
tunnel's, or holds a live agent session's `claude` (killing that group would end the session, not
the tunnel); the rest of a tunnel's processes are then caught by the same poll or the next. Right
before the signal the watcher reads the process's group, executable name and start time again; if
the process is gone or any of them changed (the pid now belongs to someone else), nothing is
signalled and the line is `env_tunnel_unsanctioned_vanished`. The line is
`env_tunnel_unsanctioned_killed` only when the signal was delivered; a failed signal is
`env_tunnel_unsanctioned_kill_failed` with `error`: `no_such_process`, `not_permitted` (another
user's process), `refused` (a target the daemon never signals) or `other`. Each process is acted on
once (a pid that comes back as a new process is judged afresh).

**The notice.** Each action also sends `env_tunnel_unsanctioned` (`kind`, `focus_tag` or `null`,
`action`: `killed`, `kill_failed`, `vanished` or `seen`) to the operator-app connections that
declared `env_tunnel_confirm`; the Mac app renders it (G3). An agent retrying in a loop would raise
one a second, so notices are coalesced: at most one per focus (the unattributed ones count as one
focus) per 30 s. What happens in between is held back and sent as one notice when the 30 s are up,
with `count` (how many events it stands for; absent means 1) and the latest event's `kind` and
`action`. Every event is still audited and every kill still happens.

The window is about one poll interval (1 s, plus the read): a tunnel can carry traffic for that
long before it is killed.

### What the watcher cannot see

It matches **what a process says it is**, from outside, once a second. A same-user process that
wants to hide can. The limits:

- **A renamed or disguised plugin or CLI.** Matching is on the executable's short name (to choose
  whose arguments to read) and on `argv[0]`. A copy of `session-manager-plugin` or of the AWS CLI
  under another name, or one started with `exec -a fakename`, is not matched. Nor is the CLI run
  under another interpreter name.
- **One-shot calls.** `aws ecs run-task` is an API call that usually finishes before the next 1 s
  poll, so it is rarely seen (the task it starts runs in AWS, out of reach). boto3, or any program
  that calls the AWS APIs itself, never shows an `ssm`/`ecs` command line; `python -Im awscli`
  (options bundled with `-m`) is not read as the CLI either.
- **A process that drops the marker and leaves the tree.** `env -u NOSTROMO_AGENT_SESSION` plus a
  double fork (or `nohup … &` after the shell exits, or `launchctl`) leaves no ancestry and no
  marker: it is `none`, only reported. Keeping the marker but giving itself a terminal (`script`,
  a pty library) after leaving the tree has the same effect, since a marker-only process with a
  terminal is only reported; it is no easier than dropping the marker.
- **SDK data-channel clients.** A tunnel built on the SSM data channel without the plugin or the
  AWS CLI (an SDK, a reimplementation) is not seen at all.
- **Processes nobody tagged.** Mother jobs and TUI agent views are not spawned by the daemon, carry
  no marker and have no agent-session ancestor: their tunnels are `none` (seen, not killed). So is
  a tunnel the operator starts from a Nostromo terminal, a remote shell the operator confirmed in
  the app, or a tunnel the broker is starting in the instant before it is ledgered.
- **No policy, or `observe`.** Nothing is killed until a valid policy says `enforce` (or leaves
  `watcher` out).

The backstops are not the watcher's: the **root-owned policy** (no agent can write it, and only it
defines a sanctioned tunnel), the **AWS-side limits** you set by hand (a short maximum session
duration on the roles, Session Manager idle and maximum session timeouts; see below), and the
**production-shell guard**, which blocks a typed `aws ssm start-session`, `aws ecs
execute-command` or `run-task` in an agent session whatever the watcher sees.

## Refusal codes

| Code | Meaning |
|---|---|
| `policy_absent` | No policy file (or no broker: the daemon could not open its audit log). |
| `policy_rejected` | The policy failed a check (`nostromo policy check` says which). |
| `unknown_tunnel` | No such tunnel id (or its entry changed while the prompt waited). |
| `launcher_not_sanctioned` | No launcher pinned for this tunnel is in the asker's ancestry. |
| `launcher_hash_mismatch` | It is, but its file no longer hashes to the pin. |
| `limit_reached` | Too many tunnels of that class open, or this one is open already. |
| `request_pending` | Another prompt is waiting. |
| `request_cooldown` | This tunnel was denied (or its asker left the prompt) less than 60 s ago, or its last prompt went unanswered less than 5 min ago. |
| `no_operator` | No app that can show the prompt is connected (or it went away). |
| `denied` | The person said no (or dismissed the prompt). |
| `timed_out` | Nobody answered within 120 s. |
| `requester_gone` | The asker disconnected while the prompt waited. |
| `tunnel_failed` | The AWS CLI was missing, failed, or the port did not open within 15 s. |
| `aws_session_expired` | Your SSO session has expired: log in and ask again. |
| `not_open` | `tunnel close` for a tunnel that is not open. |

## Audit

Every step is a line in the approvals audit log (`~/.nostromo/approvals/audit-YYYY-MM-DD.jsonl`,
the same files and permissions as `guard_blocked`):

| Event | Fields besides `v`, `id`, `ts`, `event` |
|---|---|
| `env_policy_loaded` | none |
| `env_policy_rejected` | `reason` |
| `env_policy_reload_previewed` | `approver` |
| `env_policy_reload_confirmed` | `approver`, `reason` (when what loaded is rejected) |
| `env_tunnel_requested`, `env_tunnel_auto_allowed`, `env_tunnel_timed_out`, `env_tunnel_opened` | the tunnel facts |
| `env_tunnel_approved`, `env_tunnel_denied` | the tunnel facts, `approver` |
| `env_tunnel_refused` | the tunnel facts, `code` |
| `env_tunnel_closed` | the tunnel facts, `reason` (`ttl`, `closed`, `shutdown`, `exited`, `policy_changed`) |
| `env_tunnel_unsanctioned_killed` | `kind`, `focus_tag`, `attribution` (`ancestry`, `env_marker`) |
| `env_tunnel_unsanctioned_kill_failed` | `kind`, `focus_tag`, `attribution`, `error` (`no_such_process`, `not_permitted`, `refused`, `other`) |
| `env_tunnel_unsanctioned_vanished` | `kind`, `focus_tag`, `attribution` |
| `env_tunnel_unsanctioned_seen` | `kind`, `attribution` (`none`; also `ancestry` or `env_marker`, then with `focus_tag`, under `observe`, with no policy, or for a marker-only process with a controlling terminal) |

The tunnel facts are `tunnel_id`, `class`, `access`, `host_class`, `ttl_secs`, `launcher` and
`focus_tag`, as far as they are known when the line is written. The watcher's `kind` is
`session_manager_plugin`, `ssm_start_session`, `ecs_execute_command` or `ecs_run_task`; its lines never
hold a pid, an argv, a path or a host. `approver` is
`operator_app:<connection id>`. The log never holds a query, a row, a command, a credential, an
account id, a host, a remote port or a path; the daemon log holds the same closed facts.

## The operator's by-hand steps

These are yours; nothing in Nostromo does them:

1. Create a database user per environment that can only `SELECT` (production, and staging where
   you set `read_only_db_user = true`), and give its credentials to the launcher only.
2. Make sure sessions can't reach write credentials: no write DB user in files an agent can read,
   and an IAM role for the tunnel that can only start port-forwarding sessions to the bastion.
3. Write the launchers, pin them (`nostromo policy hash`), write the policy with `sudo`
   (`chown root`, mode 0644, in a root-owned directory), check it (`nostromo policy check`), and
   restart the daemon or reload in the app.
4. Keep `production-admin` (and any other admin role) out of every tunnel.

## Residual risks

- **The launcher hash is client identity, not a boundary.** A same-user process can name any argv
  (and `BASH_ENV` or `PATH` can change what a pinned script runs). The person's click (production)
  and the database user's grants are what the access rests on.
- **"Read-only" relies on the database user** and on write credentials being unreachable to
  sessions: your IAM and network steps above.
- **Any local process can use an open port** during its TTL, not only the launcher that asked.
- **The daemon's AWS config is in a same-user directory** (`~/.nostromo/env-access`, 0700). The
  daemon refuses a tunnel whose files changed by the time the CLI is up, but a process that swaps
  them and puts them back in between is not caught. Such a process can run the AWS CLI itself anyway.
- **A same-user process could take a tunnel's local port** between the daemon's free-port check and
  the plugin's bind. The plugin then fails and the daemon refuses the tunnel, because it waits for
  the plugin's own "port opened" line, not only for the port to accept.
- **Metabase and VPN-direct helpers are outside this gate.**
- **The CLI's own surroundings are the user's.** The daemon runs the CLI with the user's `HOME`
  (it needs the SSO token cache in `~/.aws/sso`), so the CLI's per-user files (for example its
  alias file) apply; the CLI itself can be named in `~/.config/nostromo/config.toml`, and the
  session-manager plugin is found on a `PATH` that includes `/opt/homebrew/bin`. None of this
  gives an agent more than running the AWS CLI itself would, but the audit's "opened" line records
  what the daemon asked for, not what such a file made the CLI do.
- **The daemon and its launchd plist are the user's files.** An installed daemon refuses the QA
  overrides (see "The policy file"), so editing the plist no longer points it at a policy an agent
  wrote. But a same-user process can still replace the daemon binary in `~/.local/bin`, or write a
  launchd job of its own that runs the AWS CLI. The root-owned policy binds the daemon you
  installed; it is not a boundary against code that replaces that daemon. What stays out of
  reach is what AWS enforces: your SSO session and the IAM role's permissions.
- **The TTL is enforced by the daemon alone.** Once a production tunnel is approved, its process
  group lives until the daemon stops it. A same-user process that stops the daemon
  (`kill -STOP`), or kills it and unloads its launchd job, keeps the tunnel open past its TTL until
  a daemon starts again and sweeps the ledger. The sweep is skipped while the pid the ledger names
  for the old daemon is alive, and the ledger is a same-user file. The tunnel's own process is not
  bounded: an in-group watchdog or a timeout wrapper would be one more same-user process that the
  same agent can stop or kill, macOS ships no `timeout`, and an `alarm` in the CLI does not reach
  the session-manager plugin it starts. The backstop is on the AWS side, and it is yours to set
  by hand: a short maximum session duration on the production role, and Session Manager
  preferences with a short idle timeout and maximum session duration. Whether those end a
  port-forwarding session that is already open is **unverified**. Check with a staging tunnel
  before you rely on it.
- **A same-user process can start its own port-forward** with the user's own AWS config. The guard
  blocks typed `aws ssm start-session` in agent sessions; once a policy is loaded the tunnel
  watcher kills unsanctioned tunnels it can attribute to agents, within about a second, and only
  reports the rest (see "What the watcher cannot see").
