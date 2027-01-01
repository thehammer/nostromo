# nostromo

The Nostromo macOS/iOS app and its companion daemon, `nostromd`, for working
with AI agents (fred, perri, claudia, cody, mother). The app is built with
`make mac` and installed with `make mac-install`; the daemon, MCP bridge and
hooks are the Rust crate in this repo.

The Rust TUI was removed in October 2026; see git history before this commit.

See [`docs/PLAN.md`](docs/PLAN.md) for the original design and phased build plan.

## Design philosophy

Nostromo is built around the idea that good tooling should embody discipline structurally — that staying aware of what your AI agents are doing, reviewing their output, and maintaining sustained focus shouldn't depend on individual willpower. The cockpit should make the right practice the easy practice.

This is one concrete expression of **[The AIghtfold Path](https://github.com/thehammer/aightfold-path)** — a framework for skillful AI-assisted development. Nostromo addresses the orchestration and awareness layer: Right Mindfulness (all agent state visible in one place), Right Action (review built into the workflow via approval modals and PR queue), and Right Concentration (persistent sessions, layout memory, low context-switching cost).

The knowledge layer — pre-indexed understanding of your corpora — is handled by **[Callimachus](https://github.com/thehammer/callimachus)**, a companion project from the same work.

## Build

```bash
cargo build --release
# or
make install   # installs nostromd, nostromo-mcp-bridge, nostromo-activity-hook, nostromo-guard
```

## Configuration

### Code root

Nostromo looks for your repos (Repo docs, the new-Focus project picker, the
Send to agent sheet) in the folder whose children are the repos. It defaults to
`~/Code`. To change it, set `code_root` in `config.toml`:

```toml
code_root = "~/Software Development"
```

On macOS that file is `~/Library/Application Support/nostromo/config.toml`
(the path the daemon actually reads, via the `directories` crate). The
`NOSTROMO_CODE_ROOT` environment variable overrides it for the daemon. The app
reads the same env var and file, so launch it from a shell with the variable
set, or use `config.toml`. Restart `nostromd` and relaunch the app after
changing it.

The folders there are also the projects a paired iPhone or iPad is offered when
it starts a session, on a personal Mac with `[devices] sessions_from_devices =
true` (off by default; see
[docs/new-session-from-devices.md](docs/new-session-from-devices.md)).

### Agents

[Huey](docs/huey.md) writes a short morning report of the news that affects the projects you have in flight (setup, interests, sources, budget modes and privacy are in that doc).

Every built-in agent (Fred, Huey, Perri, Teri) is on by default, and Mother cannot be
turned off. To switch one off, give it a table in `config.toml`:

```toml
[agents.fred]
enabled = false

[agents.perri]
enabled = false
```

A disabled agent uses no resources and takes no space: `nostromd` does not
start its pollers, the MCP server does not register its tools, views or pane
sources, and the macOS app hides its sidebar entry. With Perri off,
`nostromo.show` cannot show PR views (`review_queue`, `pr_diff`,
`pr_conversation`); files and tickets still work.

Unknown agent names, and `mother`, are ignored with a warning in the daemon log.
Extra keys inside an agent's table are ignored too. That table is where each
agent's future per-agent settings will go.

A malformed `[agents]` never stops the daemon: a non-table `agents`, a
non-table entry, or an `enabled` that is not `true`/`false` is ignored with a
warning (key names only, never values), and whatever was not clearly switched
off stays on. If two keys differ only by case (`[agents.Fred]` and
`[agents.fred]`), the daemon warns once and the key that sorts last in byte
order wins (regardless of the order they are written in), so the lowercase key
beats a capitalised one. A test pins this; it holds while the `toml` crate is
built without `preserve_order`.

Refused while an agent is off: its MCP tools, its pane sources (including
bindings saved before it was disabled, which are neither fetched nor replayed on
attach), and, for Perri, the app's `PerriAction` requests.

On the wire, the welcome's `enabled_agents` lists what is *running* (always
including `mother`; Huey appears as `huey`). A client infers "disabled" as its own switchable agents
minus that list.

The file is `~/Library/Application Support/nostromo/config.toml` on macOS and
`~/.config/nostromo/config.toml` elsewhere. Restart `nostromd` after changing
it; the app picks the change up on its next connection.

### Google accounts (Fred)

Fred can read Gmail and Google Calendar from one or more personal Google
accounts, read-only, alongside or instead of Microsoft 365. Mail from every
account is merged into one inbox, and events into one Today list. Each account
is a `[[fred_accounts]]` table in `config.toml`, signed in once on the Mac
running `nostromd`. The one-time Google Cloud setup, the config keys and the
sign-in steps are in [`docs/google-setup.md`](docs/google-setup.md). With no
`[[fred_accounts]]`, Fred behaves exactly as before (Microsoft only).

## Daemon

`nostromd` is a daemon that runs in the background and serves the macOS and iOS
apps over a Unix socket at `~/.nostromo/nostromd.sock`. It provides shared live
state (agent activity events, the Mother job queue) and owns the PTY child
processes, so sessions survive the app closing and reopening. Stopping
`nostromd` (SIGTERM) cleanly kills all child processes.

### Scrollback ring

`nostromd` keeps up to **2 MiB** of raw terminal output per PTY (or 10 000
newline boundaries, whichever is reached first).  On reattach the ring is
replayed in full before live output begins.

### WebSocket endpoint and device pairing

Besides the Unix socket, `nostromd` serves a **WebSocket** listener for paired
phones, iPads and satellite Macs. It carries the same JSON messages, one per
text frame, and every connection presents a per-device bearer token
(`Authorization: Bearer <token>`) at the upgrade. The token is the device's
identity: it can be revoked on its own.

| Setting | Meaning |
| --- | --- |
| `ws_addr` in `config.toml` / `NOSTROMD_WS_ADDR` | Where to listen. Default `127.0.0.1:47101` (loopback). The primary opts in with `0.0.0.0:47101` or its VPN/LAN address; `off` disables the listener. |
| `pair_host` | The host devices are told to use (it goes in the pairing QR). Default: the bound address if specific, otherwise this host's first non-loopback IPv4 address (the default route, usually Wi-Fi/LAN). Logged at start; a startup warning fires when the listener is non-loopback and `pair_host` is unset. |
| `[devices.tv] names_hosts` | Satellites an Apple TV wall shows by focus name (the primary's own always are); every other host shows counts only until a TV's profile says more. Default empty. See `docs/device-tv.md`. |

**WireGuard only.** The transport is plaintext `ws://` carrying long-lived bearer tokens. Bind it to a loopback or WireGuard address and set `pair_host` to the WireGuard address; never expose it on Wi-Fi or the open LAN. An unparseable `ws_addr` logs a warning and falls back to loopback.

Pair and manage devices with the `nostromo` command (installed with the daemon;
it talks to the local daemon over the Unix socket):

```bash
nostromo device pair "Kitchen iPad"   # shows the server, a code like 123 456 and a QR; waits
nostromo device list                  # paired devices, last seen; revoked ones in their own group
nostromo device rename "Kitchen iPad" "Hall iPad" # by name or id; on the primary; stays paired
nostromo device revoke "Kitchen iPad" # by name or id; closes its connection at once
nostromo device pair --satellite Tokyo --admin revoke-only   # enrol a satellite Mac
nostromo device list --all            # include satellite Macs and their device-admin level
nostromo device admin Tokyo full      # change a satellite's device-admin level
```

`device rename` changes only the name, at once: the device keeps its pairing, level, TV
profile and notifications, and past log entries keep the old name. The new name is cleaned like
a pairing name, and one another device holds is refused. Satellite Macs can't be renamed:
a satellite's name is its host name.

Walkthrough: run `nostromo device pair`; on the phone choose "Add a server" and
scan the QR (or type the code). The command stays running and prints
`Paired: <name>.` when the phone redeems the code. A code lasts five minutes
and works once; it is cancelled if you press Ctrl-C or the command's connection
drops, and five wrong attempts lock it out. The daemon stores only a hash of
each device token, in `~/.nostromo/devices.json` (mode 0600); the token itself
appears only in the phone's pairing reply. Mail, calendar and todos aren't
shared from your Macs in this version.

#### Act tier: letting a phone send to sessions (grant only)

A paired phone or iPad is **View** (read-only) by default. **Act** is a
three-step human grant; nothing can be done with it yet (no action verb ships in
this slice), but the trust is built:

1. **Raise** on the primary: `nostromo device act "iPhone"` (or a full-admin Mac
   app). This alone changes nothing: the device stays on View.
2. **Confirm on the device** with Face ID within 10 minutes, or the raise lapses.
   The phone creates a key in its Secure Enclave and proves it holds it; a second
   device answering the same raise with a different key voids it ("Two devices
   answered: raise again"). A phone that connects after the raise still gets the
   open offer (the same grant), so raising first and unlocking the phone after
   works, and the offer is still sent until the 10 minutes are up even after
   someone confirmed it, so a phone that finds another key already confirmed
   can still void the grant by confirming with its own. A raise is held in
   memory only: if the daemon restarts, the raise lapses and the device stays
   on View. It ends when either the monotonic clock or the wall clock says
   its 10 minutes are up, so a raise that spans a Mac's sleep ends on time and
   a clock change can cut it short but never stretch it.
3. **Accept per satellite**, in that satellite's Mac app only ("Let iPhone send
   to sessions on kobe"). There is no command-line accept. Until a satellite
   accepts, it refuses the device whatever the primary says. Only `personal`
   satellites are asked; a `work` satellite never is.

`nostromo device view "iPhone"` withdraws Act at once; revoking the device does
too. A satellite unaccepts within one roster round trip, and also whenever its
uplink is down, the device is re-keyed or it has not yet heard a roster. Each
satellite pins the key it accepted and records who accepted it (`user@host`).
`nostromo device list` shows a TIER column (`view`, `pending`,
`act 4F2A 91C3 7B10 E5D2`: the key's fingerprint, never the key).

**Approving tool prompts from a phone** is a separate, per-Mac switch ("Approvals
from devices", off by default): an accepted Act phone sees a held tool-permission
prompt in full and answers it with a signed **Allow once** or **Deny**. See
[docs/device-approvals.md](docs/device-approvals.md).

**Compare the fingerprint.** On the satellite's accept screen the human compares
the fingerprint with the one the phone shows (16 hex digits, 64 bits of the key's
SHA-256). It is the only defence against a hostile network, a compromised
primary or an agent on the primary that pairs and confirms its own fake device:
matching a 64-bit fingerprint takes about 2^64 key generations. Never accept
one you did not compare.

**Roster freshness, and what it does not cover.** Each roster the primary sends
a satellite carries a boot id, fresh for every uplink connection the primary
accepts, and a sequence number that only goes up. On a new connection a
satellite applies a roster whose boot id it has never seen, whatever its
sequence (so a primary whose clock stepped back across a restart is still
heard), and refuses one from a boot id it has seen unless its sequence is
above the last it applied from that boot (a replay). Inside one connection the
boot id must not change and the sequence must rise. A forged roster with a huge
sequence can therefore wedge a satellite for one connection at most. This stops
a replayed old roster from bringing back an acceptance after a revoke. It is
not authentication: the uplink is plain `ws://` until TLS lands, so an attacker
on that link can still hold a newer roster back (a revoke on the primary then
reaches the satellite late, and the satellite's acceptance outlives the revoke
meanwhile) or forge frames. **Withdrawing the device on the satellite itself is
the reliable kill switch**: it takes effect at once, does not depend on the
link, and a satellite refuses every signed action from a device whose own
acceptance record is absent or withdrawn, whatever the primary says.

The raw TCP listener (`tcp_addr`, port 47100, plus Bonjour) is **deprecated**:
it has no authentication and is read-only. New clients use the WebSocket
endpoint.

### QA switches (`[qa]`)

Capabilities that exist for QA only, never for daily use. All are off by default
and are read from `config.toml` at daemon start: no MCP tool, environment variable
or network peer can set one. (A session that can edit that file and wait for a
restart is outside this rule.)

```toml
[qa]
allow_cross_focus_pane_writes = false   # true: the pane tools may target another focus
```

Agents change panes in their **own focus only** (`not_your_focus` otherwise). With
`allow_cross_focus_pane_writes = true` the daemon logs a warning at startup naming
the key and the config path, and an INFO line per cross-focus write; what a network
peer receives is still judged by the stricter of the target and the author's
focus. See `docs/mcp/panes.md`.

### Satellite mode

A satellite is a `nostromd` on a Mac that owns agent sessions and Mother
queues but should not be reachable: it binds loopback only, advertises nothing
on mDNS, and dials out to a primary (the always-on host devices pair with).
Its own Unix-socket clients keep working with the VPN down.

```toml
# ~/.config/nostromo/config.toml on the satellite (Kobe)
mode = "satellite"
host_name = "kobe"            # required for a work satellite: ^[a-z][a-z0-9-]{0,15}$

[uplink]
url = "wss://10.0.0.5:47101"  # the primary's WireGuard/LAN address (ws:// = not encrypted)
pin = "sha256/…"              # the primary's key, from `nostromo tls show` there (written by the commands below)
egress = "work"               # work (default): metadata only; personal: what a paired phone may see
device_admin = "full"         # only ever narrows what the primary grants
# phi_repos = ["billing"]     # added to admin-portal and referral-monitor
# share_transcripts = false   # personal only: refuse every routed transcript read (default true)
# phi_repos_exempt = ["admin-portal", "referral-monitor"]   # see below; off by default
```

Enrol it once. On the primary: `nostromo device pair --satellite kobe --egress work
--admin revoke-only` (an unset `--admin` is `revoke-only`), then on the satellite
the `New satellite:` line it prints, `nostromo uplink pair --url wss://10.0.0.5:47101
--pin sha256/… <code>`, which pairs over TLS pinned to the primary's key, saves the
token at `~/.nostromo/uplink-token` (0600), writes `url` and `pin` into `[uplink]`
and prints only `Enrolled kobe with ...`. A satellite enrolled before TLS secures
its link with the `Already enrolled:` line instead (`nostromo uplink secure --pin
sha256/… <code>`, then restart nostromd); `nostromo uplink status` checks the key.
See [device-tls.md](docs/device-tls.md#satellites). If the primary stored another
name (`kobe 2`, because "kobe" was taken) the command says so: revoke the old
record and enrol again.

A `work` satellite publishes fixed-vocabulary metadata only (job states, short
references, counts, the host name). A `personal` satellite publishes what a
paired phone could see anyway, minus PHI-repo work; mail, calendar and todos stay
home on every host, and approvals and decisions are answered only at the Mac
they belong to. Routed attach replies (a phone reading a focus's conversation) are chat-safe:
redacted with the Mac's secret redactor, tool input and output capped at 16 KiB each and the snapshot at 20 turns
and 512 KiB, and they carry `host`; a refused attach (PHI, sensitive, unknown focus, or
`share_transcripts = false`) is answered with `session_attach_refused`, never a transcript.
A `work` satellite is never asked for one. Device administration from a satellite's Mac app goes up the
same outbound socket; with the uplink down it answers `server_unreachable` at
once. On a managed laptop use a split-tunnel WireGuard profile (`AllowedIPs` =
the home subnet) so corporate traffic stays on its own VPN.

**Exempting built-in PHI repositories.** `admin-portal` and `referral-monitor` are
always withheld, and `phi_repos` can only add to them. An operator whose
repositories contain no PHI can remove them explicitly with
`phi_repos_exempt = ["admin-portal"]` under `[uplink]` (the satellite's filter)
and under `[push]` on the primary (the phone's detail check). It takes exact
repository names (case ignored; no wildcards, no empty entries: the config does
not load), removes only those built-in names, and never overrides a name also in
`phi_repos`. It is off unless set, and the daemon logs one INFO line at startup
naming the exempted repositories and the config file; `nostromo push status` lists
them too. Each layer reads its own config file, so set it where each applies
(see [`docs/push-enrichment.md`](docs/push-enrichment.md#exempting-built-in-phi-repositories)).

### Push notifications

A primary with a `[push.apns]` table (your APNs key, team and the app's bundle id; plus `hosts`, `work_owners`,
`phi_repos`, and the explicit, logged `phi_repos_exempt` for operators whose repositories hold no PHI under `[push]`)
sends the paired phone fixed-vocabulary notifications straight to Apple's push service. There is no relay and no
cloud account: setup, `nostromo push status` / `nostromo push test` and troubleshooting are in
[`docs/push.md`](docs/push.md). Classifying a host `personal`
(`nostromo push host sendai personal`) also lets the phone show the first line of its items; what that needs,
what it can expose and how to turn it off: [`docs/push-enrichment.md`](docs/push-enrichment.md).

### Install

```bash
make install-daemon
```

This builds `nostromd` and the `nostromo` CLI in release mode, copies them to
`~/.local/bin`, writes a launchd plist to
`~/Library/LaunchAgents/dev.nostromo.nostromd.plist`, and bootstraps it so it
starts at login.

### Keep Keychain trust across rebuilds

By default every binary is signed ad hoc, so each rebuild is a new code identity and macOS asks
for your login password again for Keychain items `nostromd` created (for example the Fred Slack
sign-in). A stable signing identity stops that.

1. Create `local.mk` in the repo root (it is git-ignored) with the name of a code-signing
   certificate in your login Keychain, from `security find-identity -v -p codesigning`:

   ```make
   SIGN_IDENTITY := Example Developer
   ```

2. Run `make install-daemon` and `make mac-install`. `make install` signs the daemon the same way.
3. Expect one prompt to let `codesign` use the certificate's key and one Keychain prompt for the
   existing item. Choose **Always Allow** on both. Re-grant any app permissions (Accessibility,
   Screen Recording and the like) once; they stick from then on.

Without `local.mk` nothing changes: `SIGN_IDENTITY` defaults to `-` (ad hoc), which is what CI and
machines without a certificate use. `make mac-verify-install` prints the signing authority and team.
Signing out of Slack in Fred revokes its tokens, so don't use that to re-create the Keychain item.

### Install (Linux)

A Linux host can be the always-on **primary** `nostromd` (a `systemd --user` service).
A Linux primary hosts no agent sessions: operator-app verification is macOS-only, so
decisions and approvals cannot be answered there, and the daemon logs one INFO line
saying so at startup. It needs neither Mother nor Bishop locally.

```bash
make install-daemon-linux     # `make install-daemon` does the same on Linux
loginctl enable-linger $USER  # one time, so it survives logout (the target tells you if needed)
```

This builds and installs `nostromd`, `nostromo-guard`, `nostromo-mcp-bridge` and `nostromo-visual-encode` to
`~/.local/bin` (same order and restart guard as macOS), renders
`dist/systemd/nostromd.service` to `~/.config/systemd/user/nostromd.service`, then
enables and **restarts** the service, so installing restarts a running daemon. The unit
has `Restart=always`. Logs are at the same paths as macOS; status:
`systemctl --user status nostromd`. Remove with `make uninstall-daemon-linux`.

If `mother` is not on `PATH` the daemon logs one WARN and polls every 60 s instead of 2 s.

A primary needs none of the per-user integrations, so put this in
`~/.config/nostromo/config.toml`:

```toml
authored_prs_enabled = false

[agents.fred]
enabled = false
[agents.teri]
enabled = false
[agents.huey]
enabled = false
[agents.perri]
enabled = false
```

### Inspect logs

```bash
# Structured JSON log (rotated daily)
tail -f ~/.cache/nostromd/log/nostromd.log*

# launchd stdout / stderr
tail -f ~/.cache/nostromd/log/stdout.log
tail -f ~/.cache/nostromd/log/stderr.log

# launchctl status (macOS)
launchctl print gui/$(id -u)/dev.nostromo.nostromd

# systemd status (Linux)
systemctl --user status nostromd
```

### Uninstall

```bash
make uninstall-daemon
```

This unloads the agent, removes the plist, and deletes the binary.

## PR checks

Every pull request against `main` runs the Rust build/lint/test, the Python
tooling tests, the Swift tests for the Mac app (`make mac-test`) and for
NostromoKit (`make kit-test`), and an iOS simulator build plus the hosted iOS
unit tests (`make ios-test`, L5: only what needs an iOS process; see
[`docs/ios-verification.md`](docs/ios-verification.md)) on GitHub. Those Make
targets remain the local commands. The Swift and iOS checks run on `main` after
merge, not on the pull request, unless it is labelled `run-macos`. See [`docs/ci.md`](docs/ci.md)
for the job list, runtimes and how to make a check required.

## Health check

```bash
bin/nostromo-doctor
```

A one-shot, no-build health check across the daemon, GUI, IPC channel, and
known agent sessions — one OK/WARN/FAIL/INCONCLUSIVE line per check, a
next-step for anything not OK, and a non-zero exit iff something FAILed.
See [`docs/nostromo-doctor.md`](docs/nostromo-doctor.md) for what it checks
and how to add a check.

## Phases

- **Phase 1**: Fred + Perri parity via bash `--json` mode
- **Phase 2**: Embedded PTY + syntax-highlighted diffs
- **Phase 3**: Mother queue + inline `await` approval modals
- **Phase 4**: Native Microsoft Graph + GitHub clients
- **Phase 5a**: `nostromd` daemon + Unix socket IPC
- **Phase 5b**: Daemon-owned PTYs with detach/attach + scrollback
- **Phase 5c** *(current)*: Split panes, command palette, sweater status colours
