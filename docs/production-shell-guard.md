# Production-shell guard

Agents in Nostromo may not open a remote ECS/SSM shell, and may not type into a tmux pane
that runs one. This turns the prose rules in `~/.claude/CLAUDE.md` into an enforced check.
Demo, canada and staging count as production.

## Where it runs

Every session the daemon hosts, both unrestricted (`--dangerously-skip-permissions`) and
restricted (`--permission-mode dontAsk`), gets one extra argument pair:
`--settings '<json>'`. The JSON comes from `approvals::guard::hook_settings_json`. It
installs `nostromo-guard pre-tool-use` as a PreToolUse hook on every tool (`"matcher":"*"`).

- The hook runs before any permission decision, whether or not the call would have
  prompted. A permission mode, an allow rule or the bypass flag can't skip it.
- `"disableAllHooks":false` in the inline settings overrides a `disableAllHooks: true` that
  an agent could write into user settings mid-session.
- The guard's only inputs are the hook payload and what tmux and `ps` report.

**What no configuration can change.** No config file, env switch, permission mode, rule list or policy entry lets an agent: open or type into a production interactive shell (ECS exec, SSM shell session, `ecs_connect` and kin); open any tunnel that writes to production; use a role the policy forbids (`production-admin`); write the environment policy, or have a changed policy take effect without a person (sudo to edit; a click or a daemon restart to load); or open any SSM/ECS session that the daemon did not open for a launcher pinned in the policy. Commands an agent types are blocked here; a session started out of the guard's sight (from inside a script or a sourced shell function) is killed by the daemon's tunnel watcher (G2w) when it can tie the process to an agent session and a policy file is loaded (with none it only reports), within about a second (see "The tunnel watcher" in [environment-access.md](environment-access.md)). File tools may not write the policy's directory (`env_policy_write`). Typed `aws ssm start-session`, `aws ecs execute-command` and `run-task` stay blocked by this guard in every environment.

**What is conditional.** The daemon opens a database port-forward for a policy tunnel when a pinned launcher asks: a production *read* tunnel only after a person clicks Open in the Nostromo app, each time, for at most its TTL; a staging tunnel without a prompt for reads through a read-only database user, after a click otherwise. The policy is root-owned; absent or invalid, nothing is conditional and everything above is blocked.

Mother jobs, your own terminal `claude` sessions, and `claude` started in a TUI agent view
(through `PtySpawn`) are **not** covered. The TUI gap is tracked in
`.claude/bugs/open/2026-10-16-tui-agent-views-spawn-claude-via-ptyspawn-without-the-production-shell-guard.md`.

## Sanctioned tunnels

The guard does not open tunnels and has no allow path for them. A database port-forward is opened
by the daemon itself, through `nostromo tunnel open <id>`, for a launcher script pinned (path and
SHA-256) in the root-owned environment policy. `nostromo tunnel …` runs nothing the guard looks for,
so the guard lets it through; the daemon then checks the policy, the asker's process ancestry, the
limits and (where the policy says so) the person's click. See
[environment-access.md](environment-access.md).

## What is blocked

| Rule id | Blocks |
|---|---|
| `env_policy_write` | `Write`, `Edit`, `MultiEdit` or `NotebookEdit` whose `file_path` / `notebook_path` is inside the environment policy's directory (`/Library/Application Support/Nostromo/` or `/etc/nostromo/`, both checked on every platform), after `~` expansion, joining a relative path onto the hook's `cwd`, and resolving `.` and `..` without touching the file system, compared without case. `Read` is not blocked. The agent is told: "Blocked by Nostromo's production-shell guard: agents may not change the environment policy. Ask the user." (not the contract message below). Writing there needs root anyway; this gives the agent a clear refusal before it asks for one. A symlink pointing into the directory is not followed. |
| `tool_name` | A tool whose name contains `ecs_connect`, `ecs_shell`, `ecs_open_tmux_pane` or `ecs_run_task`, anywhere in the name: MCP tools (`mcp__x__ecs_connect`), `ecs_connect_session`, `my_ecs_shell`. |
| `command` | Any `command`, `cmd` or `script` field (Bash, Monitor, …) that contains `ecs_connect`, `ecs_shell`, `ecs_open_tmux_pane`, `ecs_run_task`, `ecs … execute-command`, `ecs … run-task`, `ssm … start-session` (with any global options in between, such as `aws ecs --profile p execute-command`) or `session-manager-plugin`. A name right after a `$` is a variable, not a command (`echo $ECS_CONNECT` is fine); anything else may come before a marker, so one glued to a flag (`git grep -Oecs_connect`, `-nO"ecs_connect"`) or to other text (`xecs_connect`) is found. Every scan reads the text with **line continuations removed** (and the command is also parsed as written, because a shell does not join a backslash-newline inside a `#` comment or a quoted here-doc body: `echo hi # \<newline>$'\x65cs_connect'` runs the second line, and the commands either reading finds count) (a backslash that is not itself escaped, then a newline, deleted as the shell does): `echo "$\<newline>(ecs_connect)"` is `$(ecs_connect)` and `ecs_\<newline>connect` is `ecs_connect`. Running the *output* of `ecs_build_command` is blocked too: inside `$( )`, backticks or `<( )` (so `eval`, `source <( )` and `bash -c "$( )"`), or piped into anything but `pbcopy`, `cat`, `less`, `more`, `head`, `tail`, `grep` or `wc`. The search runs on several texts. (1) The command with quotes and backslashes deleted, so `bash -c`, `eval`, here-docs, subshells and `e"c"s_connect` are caught. (2) Each command's words as the shell would see them, so `$'\x65cs_connect'` is caught too. (3) Both of those with the expansions that are empty deleted (`$VAR`, `${VAR}`, `$@`, `$*`, `$1`, `$()`, empty backticks, `${x:+y}`) and `${x:-lit}` replaced by `lit`, so `ecs_${U}connect`, `ecs_$@connect` and `ecs_c${x:-o}nnect` are caught. (5) A **parse-independent** decoding of the raw text and of the continuation-joined text, that never asks the tokenizer where it is: a `$` right before a quote is dropped, `\xHH`, `\NNN` (octal), `\uXXXX` and `\UXXXXXXXX` are written out as the character they name, adjacent quoted fragments are concatenated and empty quote pairs deleted (`$'\x65cs_connect'`, `aws ecs $'execute\x2dcommand'`, `'ec''s_connect'`, `"ecs_"connect`). The tokenizer can lose its place (a `case` arm `)`, a `${x:-$'\''}` or `${x:-$(echo })}`, a comment ending in a backslash, a quoted here-doc with a backslash-newline in it) and everything after that point is then missing from (2); this text is what catches a marker there. A text the tokenizer could not parse also counts as "can't tell" for the tmux rule (blocked while any pane is remote). The tokenizer itself now tracks `case … esac` (the `)` that ends a pattern doesn't abandon the parse) and reads `$'…'`, `$( )`, `$(( ))` and backticks inside `${…}`. (4) Both of those with brace alternatives written out, each alternative as a word of its own as bash does, so `ecs_{connect,}`, `aws ecs execute-comman{d,}`, `aws ec{s,} execute-command` and `aws {ecs,execute-command}` are caught. Brace expansion is bounded: a word with more than 4096 alternatives (`{a..z}{a..z}{a..z}`), a brace word over 8 KiB or more than 512 KiB of expanded text is **blocked**, because it can't be scanned. A numeric range (`{1..100000}`) counts as one alternative: a marker has no digits. Finally, a word with an expansion in it that could be one of the marker words is blocked: `"ecs_"$U"connect"`, `ecs_$(echo)connect`, `execute-${U}command`. That means its literal parts fit the marker in order, with at least 4 literal characters (6 when the word starts or ends with an expansion; any `ecs_…` prefix counts). An operation word (`execute-command`, `start-session`, `run-task`) after a word that could be the service (`aws $S execute-command`) is blocked as well. A command word (the first word of a simple command, after assignments and wrappers) that is built from expansions and nothing else useful (`$a$b`, `${a}ect`, `"$a""$b"`) is blocked too, because the guard doesn't track assigned values (`a=ecs_; b=connect; $a$b`): a lone `$EDITOR` or `${CC:-cc}` and a path (`$HOME/bin/tool`) are not. |
| `command` (typed) | Text that tmux `send-keys` or `paste-buffer` would type into a pane, when it spells one of the above. The guard rebuilds the typed text from the arguments: `send-keys` joins its arguments with nothing in between, `Space`, `Enter`, `Tab` and `C-*` are keys, `-l` makes every argument literal, `-H` takes hex bytes, `-N` repeats. **Control bytes in the typed text are keys**, however they got there (`-l $'a\x01b'`, `-H 01`, a pasted buffer, an argument that is not a key name): `\r` and `\n` are Enter, `\t` Tab, `\x08` and `\x7f` BSpace, `\x01` C-a, `\x02` C-b, `\x04` C-d, `\x05` C-e, `\x06` C-f, `\x0b` C-k, `\x15` C-u, `\x17` C-w go through the line editor like the key names do (`-l $'connect\x01ecs_\r'` types `ecs_connect`), `\x03`, `\x07`, `\x0c`, `\x1a`, `\x1c`, `\x00` leave the line alone, and every other control byte (`\x1b` ESC, so `ESC b` is M-b; `\x14` C-t; `\x19` C-y; `\x1f`; …) is a key the editor can't apply, which marks the line "can't tell" like `M-b` does. So `send-keys -t %0 ecs_c onnect Space ap Enter` types `ecs_connect ap`. A small line editor applies `BSpace`, `C-h`, `Left`, `Right`, `Home`, `End`, `Delete`, `C-a`, `C-e`, `C-b`, `C-f`, `C-u`, `C-k`, `C-w` (text typed out of order and fixed up). Keys that move or rearrange text in ways that depend on the shell's key bindings are **not** applied: `M-b`, `M-f`, `M-d`, `M-BSpace`, `M-t`, `C-Left`, `C-Right`, `C-y` (yank), `C-t` (transpose), `C-_` and `C-x C-u` (undo), `Up` / `Down` (history), `Escape` (`Escape b` is `M-b`), and any other `C-` / `M-` / `S-` key on a real key except `C-c`, `C-g`, `C-l`, `C-z`. Text killed with `C-u`, `C-k` or `C-w` goes to the shell's kill ring and a yank (typed later in the call, or in an earlier one) puts it back, so **text typed after a kill that removed something** is treated the same way (`send-keys -l $'connect\x15ecs_'`). A call that mixes typed text with one of them (`send-keys connect M-b ecs_ Enter`) has a line the guard can't tell, so it is blocked when (a) any pane on that tmux server is remote, or (b) the text typed could still be reordered into a marker: it holds the first four characters of a marker word (`ecs_`, `exec`, `sess`, `star`, `run-`) or every distinct letter of one (a yank can repeat text, so counts don't matter). A bare `M-b`, `Up Enter` or `C-c` with no text typed is not mixed. This errs toward blocking: `send-keys 'npm start' M-b` is blocked, and so is `send-keys 'vim x' Escape ':wq' Enter` while a pane is remote. A word that only looks like a key name (`m-ecs_`, `c-note`) is text. **Key names are read the way tmux reads them** (checked against tmux 3.5a on a private socket): `0xNN` is a key (`0x65 0x63 0x73` types `ecs`, `0x01` is `C-a`; `0x00` and `Any` type nothing); `KP-`, `KP+`, `KP*`, `KP/`, `KP.`, `KP0`–`KP9` type their character and `KPEnter` is Enter (the other `KP…` words are text); mouse, focus and paste-marker names (`MouseDown1Pane`, `FocusIn`, …) type nothing. `-H` reads each argument as `strtol(…, 16)` does: leading white space, a `+` and `0x` / `0X` are fine, a byte above `0xff` or anything after the number is not typed by tmux and is an **unknown key** here. `-N n` repeats **all** the keys of that call exactly `n` times, with no clamp (`send-keys -N 100 BSpace` deletes 100 characters); the guard follows at most 100 000 keys in all (the keys of every call times its `-N`), and past that the line can't be told. `-F` with a `#` in an argument (a tmux format can expand to any text) is an unknown key too. An **unknown key** (`0x` followed by something that is not a clean hex number, a bad `-H` value, `-F` format text, too many keys) marks the line "can't tell", like `M-b`: blocked while any pane on that server is remote, or when the text typed with it could spell a marker (the first four characters of a marker word, or all its distinct letters). A `Tab` after the first five or more characters of `ecs_connect` (the shell would complete it) is blocked. `set-buffer` (with `-a` and `-b`) fills buffers the same way and `paste-buffer` types them. Everything is joined across **all** tmux calls of one command string (`send-keys -l ecs_; send-keys -l connect`) and then scanned like any command text, so the expansion rules above apply to what the pane's shell would read (`send-keys -l 'ecs_${U}connect'`). This needs no probe and applies whatever the target pane is. Best effort for a call that is split across *separate tool calls*: when a `send-keys` goes to a local pane with a literal target, the guard reads the pane's last non-blank line (`capture-pane -p -J`, the prompt and what is typed after it) and blocks if the pending text plus the new keys spell a marker that neither part spells alone (`ecs_` already on the prompt, then `connect`). |
| `tmux_input` | tmux commands that put input into a pane (`send-keys`, `send-prefix`, `paste-buffer`, `pipe-pane`, and `respawn-pane -k`, which kills what runs in the pane) aimed at a remote pane. `tmux` matches in any case (`TMUX` runs tmux on macOS). Any prefix tmux would accept counts (`pi`, `pa`, `send-k`). An ambiguous prefix counts as the most dangerous command it could name. A **renamed tmux** is still tmux: a word counts as the tmux binary when it is followed by an input command whatever it is called (`/tmp/t send-keys …`, `xargs /tmp/t send-keys …`; the name must be exact, or a prefix of at least four characters, so `uv pip install` is not `pipe-pane`), when its name is a glob, brace expansion or expansion that can be `tmux` (`tm[u]x`, `t?ux`, `tm{u,u}x`, `tmu${U}x`), and when the file it names (symlinks and hard links followed, a relative path against the hook's `cwd` and any literal `cd`, a bare name on `PATH`, a glob expanded against the file system up to 64 matches) is the real tmux binary. A glob that matches too many files counts as tmux. Commands that fill a buffer (`load-buffer`, `set-buffer`) or run other tmux commands (`if-shell`, `run-shell`, `bind-key`, `set-hook`, `confirm-before`, `command-prompt`, `display-menu`, `display-popup`, `display-panes`, `choose-*`), a `$VAR` command name, and a name tmux doesn't define (it may be a `command-alias`) can't be aimed, so they count as "can't tell". `source-file` is **not** "can't tell" on its own: `tmux source-file ~/.tmux.conf` is allowed while a pane is remote when the call has no input command (a file that was written earlier, by another call or an editor tool, isn't read: see the residual risks). **A state-changing tmux command in the same call** (`select-pane`, `select-window`, `last-pane`, `kill-pane`, `swap-*`, `join-pane`, `break-pane`, `move-*`, `next-*`, `previous-*`, `new-window`, `split-window`, `new-session`, `rename-*`, `source-file`, any alias or prefix of these, a name tmux doesn't define, and the "can't tell" commands above) changes which pane `-t prod` or `-t 0` names, and the guard resolves those from the pane that is active *when the hook runs*. So once a call holds such a command, every target that is not a `%N` pane id (`prod`, `0`, `{last}`, `session:win.pane`, none) is "can't tell", whichever command comes first: `tmux select-pane -t %0; tmux send-keys -t prod x`, `tmux kill-pane -t %1; …`, `tmux select-pane -t %0 \; send-keys -t prod x`. Only commands that read (`list-*`, `show-*`, `display-message`, `capture-pane`, `has-session`, buffer save/delete, `clear-history`) or only type (`send-keys`, `paste-buffer`, …) leave targets alone. `%N` ids stay stable. An explicit `-S <the default socket>` is the default server. So does a relative target (`{next}`, `{previous}`, `{last}`, `{top}`, `!`, `~`, `^`, `:+1`): tmux resolves it from where the agent is, not from where the guard's probe is. A pane is remote if its title starts with `production:`, `prod:`, `demo:`, `canada:`, `can:`, `ca:`, `staging:`, `stg:` or `stage:` (the title `ecs_open_tmux_pane` sets), or if its process tree runs `session-manager-plugin`, `aws ecs execute-command`, `aws ssm start-session` or `ecs_connect`. If the target can't be told (no `-t`, a `$VAR` target, a relative target, a target that does not exist on that server (`send-keys -t work:0.1` with no session `work`), a target a state change in the call may have moved, a tmux call inside another program's string, or input the tokenizer can't parse), the call is blocked when **any** pane on that tmux server is remote. The audit entry says which: `tmux input aimed at \`work:0.1\`, which could not be resolved on this tmux server, while a remote pane is open (production:ap:portal)`. (The agent is always told the one contract message above.) A tmux config or socket path (`~/.tmux.conf`, `~/.tmux/…`, `~/.config/tmux/tmux.conf`, `/tmp/tmux-501/default`: only these shapes, with a `/` before them) is not counted as another mention of tmux. (A copy of the tmux binary named like one of them and called from an interpreter's string with a command that isn't an input command, say `run-shell`, would not count either: part of the same-command-copies residual below.) "Inside another program's string" includes `libtmux` and any text that names an input command (`send-keys`, `paste-buffer`, …) without being a tmux call, such as `os.system("t"+"mux send-keys …")`. If the server can't be told either (`-L "$S"`, `-S "$P"`, any mention of `TMUX`, `TMUX_TMPDIR` or `TMUX_PANE`, `env -i` / `env -u`, or tmux inside another program's string), every server is checked. That means the default one, every socket in `${TMUX_TMPDIR:-/tmp}/tmux-<uid>`, and the directory a literal assignment names. `respawn-pane` / `respawn-window` without `-k` refuse a live pane and are not input; with `-k` on a remote pane (or on a target that can't be told while a remote pane is open) they are blocked. |

`ecs_run_task` and `aws ecs run-task` are blocked behind `BLOCK_RUN_TASK` (user question
U-B, default yes).

**Not blocked:** `ecs_build_command`, `ecs_copy_command`, `ecs_info`, read-only
`aws ecs describe-*` and `list-*`, tmux input to a local pane, and files that only *mention*
these commands (a `Write` or `Edit` isn't a command field).

### Commands that merely mention a marker (the narrow exemption)

`command -v session-manager-plugin`, `grep -rn ecs_connect docs | head`, `git commit -m "fix ecs_connect"`
and a note written with a quoted here-doc are not remote shells, and the text scans would block
them. A false positive costs a rewritten command, a hole costs a production shell, so the exemption
is as narrow as it can be made and **it is not a data-flow analysis**. An earlier design blanked a
marker word "when it is data" in text that also held other commands, and had to list every way a
later command could read the word back (a file, git's stored messages, `$_`, a variable, a runner's
argument, an assignment value that a tool runs). That list is open-ended and each review round found
more; the design is gone. Now a text that holds a marker word is allowed only when **no second
command that can run exists in it**, so nothing can be read back. To mention a trigger word, **run
one command at a time**.

The code is `src/approvals/narrow.rs` and `src/approvals/inert.rs`. Two exemptions apply, in this
order, to a text that is not blocked by the checks in "Newly blocked":

1. **The old all-read-only rule** (`inert.rs`, as before this work, with one addition): every simple
   command in the text is a data program called by bare name with only the flags on its list (`git
   commit`/`log`/`add`/`status`/`diff`/`show`/`tag`/`notes`/`grep`, `grep`, `rg`, `ag`, `sort`, `uniq`,
   `ls`, `echo`, `printf`, `cat`, `tee`, `wc`, `head`, `tail`, `cd`, `pwd`, `true`, `false`, `test`, `[`,
   `gh pr create|comment`), every argument is a plain literal (no `$`, backtick, `<(`, `>(`, unquoted
   brace or glob) and a quoted here-doc body is data. Several such commands may be joined with `;`
   or `&&` because none of them can run what it is given. New: a file written by an exempt command
   must be a **note** (see the write-path rules below), and a text that writes a file and runs `git`
   or `gh` is never exempt (hooks, config and aliases load from disk).
2. **The narrow rule** (`narrow.rs`): the text is, in its entirety, **one pipeline** (stages joined
   only by `|`; they run in separate subshells, so `$_`, variables and `cd` do not carry between
   them) or **one simple command**, and **every stage is one of the programs below, called by bare
   name with only literal words**. Or it is **one note** written with `cat > PATH <<'DELIM'`.

The narrow rule refuses, and the text keeps the verdict it had before (a marker blocks):

- any second command: `;`, `&&`, `||`, `&`, a newline between commands, a subshell, a group, a
  function, `$(…)`, backticks, `<(…)`, `>(…)`, a leading assignment, `|&`;
- any redirect but `2>&1`, `>/dev/null`, `2>/dev/null`, `1>/dev/null`, `&>/dev/null`, `</dev/null`
  (a note's redirect is the one exception, below);
- any word that is not literal: `$`, a backtick or a backslash in double quotes or outside quotes,
  `!` anywhere (history expansion), an unquoted glob (`* ? [ ]`), brace, `#`, `(`, `)`, `;`, a leading
  `=` (zsh `=cmd`), a `~` that is not a plain leading `~/`, `/dev/tcp`, `/dev/udp`, `/dev/fd`,
  `/proc/`; an unterminated quote; a here-string, an unquoted here-doc delimiter, a process
  substitution;
- text with a look-alike character (zero-width, bidi, U+2028, a fullwidth `；` `｜` `＆`), any control
  character but tab and newline, or longer than 256 KiB.

The text is read by a small lexer in `narrow.rs`, not by the guard's shell tokenizer. It accepts only
characters that mean the same in every shell, so a text the tokenizer reads differently from the
shell cannot make this rule disagree with the shell.

**The allowlist.** Each program only reads its arguments and prints. For each, the flags that make it
run another program, write a file, follow a stream or read a config are refused (the text then falls
back to the old verdict):

| Program | Why it is safe | Refused |
|---|---|---|
| `command -v` / `-V`, `type`, `which`, `whereis` | lookups: they say where a name is and run nothing | `command` without `-v`/`-V` (it runs its argument), `command -p`; flags outside `type -a -t -p -P -f`, `which -a -s`, `whereis -b -m -s -u` |
| `echo`, `printf` | print their arguments | a `printf` whose first argument is an option (`printf -v` assigns a variable and evaluates its subscript) |
| `grep`, `egrep`, `fgrep` | search | every flag not on the list in `inert.rs` (so `-f`) |
| `rg` | search | `--pre`, `--pre-glob`, `-z` / `--search-zip`, `--hostname-bin`, `--config-path`, `--type-add`, anything not on the list |
| `ag`, `ack` | search | every long flag (`--pager`, `--exec`); only `-n -i -l -w -Q` |
| `head`, `tail`, `wc`, `cut`, `tr`, `nl`, `uniq`, `ls`, `stat`, `readlink`, `realpath`, `basename`, `dirname`, `pwd` | print a part of, or a fact about, their input | `tail -f` / `-F` / `--follow`; long flags; `uniq` with two operands (the second is written) |
| `sort` | sorts | `-o` / `--output`, `--compress-program`, `-T`, `--files0-from` |
| `cat` | reads files | any redirect (only the note form writes), unlisted flags |
| `file` | reads files | `-z`, `-Z` (look inside compressed files), `-C` (writes a magic database), `-m` |
| `date` | prints the time | `-s`, `-S` and a bare `MMDDhhmm…` operand (they set the clock): only `+FORMAT` operands |
| `diff` | compares files | `-l` (runs `pr`), `--paginate`, `--to-file`, any long flag |
| `sed` | `sed -n '<address>p'` only: `-n`, optionally `-E` / `-r`, and a script of one `p` or `P` command with an optional number, `$` or `/pattern/` address or range | `e`, `w`, `W`, `r`, `s///e`, `s///w`, `-i`, `-e`, `-f`, `-s`, any other script |
| `find` | a listing: starting points, then `-name -iname -path -ipath -type -maxdepth -mindepth -size -mtime -mmin -newer -print -empty` | `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`, `-fprint`, `-fls`, `-fprintf` (anywhere in the arguments), any other test or option |

Not allowed, so a text that holds a marker beside one keeps the old verdict: `awk`, `xargs`, `env`,
`git`, `gh`, `tee`, `python*`, `perl`, `ruby`, `node`, `sh`/`bash`/`zsh`, `ssh`, `tmux`, `sudo` and
every program not listed. (The old all-read-only rule above still allows `git commit -m "…"` and
`gh pr create` as before.)

**The note.** `cat > PATH <<'DELIM'` (or `>>`; the redirect may come before or after the here-doc),
where the delimiter is **quoted** (`'EOF'` or `"EOF"`: the body is data and cannot expand). The body
runs up to the **first** line that is exactly the delimiter, and only blank lines may follow it.
`<<-`, an unquoted delimiter and a second command all refuse. The path is a plain literal (letters,
digits, `_ - . /`, optionally starting `~/`) whose name ends in `.md`, `.markdown`, `.txt`, `.rst` or
`.adoc`, with:

- no `..`, no `~user`, nothing starting `-`, no quoted or expanded path;
- no component `.git`, `hooks`, `.github`, `.aws`, `.ssh`, `.gnupg`, `.config`, `.nostromo`, `.kube`,
  `.docker`, `.husky`, `.githooks`, `.vscode`, `.idea`;
- `.claude` only for a repository's notes (`.claude/bugs|features|ideas|notes|todos|wip|plans/…`),
  never `~/.claude` or `/Users/<name>/.claude`;
- not under `/etc`, `/private`, `/dev`, `/proc`, `/sys`, `/usr`, `/bin`, `/sbin`, `/System`,
  `/Library`, `/var`, `/boot`, `/root`, `/opt`;
- not a startup file, build file, manifest or script (`.zshenv`, `.zshrc`, `.bashrc`, `.profile`,
  `Makefile`, `*.mk`, `package.json`, `.envrc`, `*.sh`): the extension list rejects them all. Whether a
  file has an executable bit cannot be told from the text; the extension list stands in for it.

The same write-path rule now applies to the old all-read-only rule: `echo ecs_connect > x.sh` and
`echo ecs_connect > .git/hooks/pre-commit` are blocked there too (an exempt command may write only
`/dev/null` or a note).

**What this means in practice**

| Text | Verdict |
|---|---|
| `command -v session-manager-plugin mysql` | allowed (also as a `nostromo_terminal_staging` entry) |
| `grep -rn 'ssm\|start-session' ~/Code/nostromo` | allowed |
| `grep -rn ssm src \| head -20` | allowed (a pipeline of allowlisted stages) |
| `cat > notes/guard.md <<'EOF' … EOF` | allowed |
| `echo ecs_connect; date`, `grep -n ecs_connect f && cargo check`, `x=$(date); echo ecs_connect` | **blocked**: a second command that can run |
| `git commit -m ecs_connect; "$(cat .git/COMMIT_EDITMSG)" ap`, `echo ecs_connect; "$_" ap` | blocked |
| `grep ecs_connect f \| sh`, `echo x \| base64 -d \| sh`, `X=ecs_connect; $X ap` | blocked |

No text that holds a marker beside a second command that can run, and no pipeline with a stage that
is not on the list, is ever allowed by the narrow rule. The nameref, `$_`, history, git / gh
read-back, runner-list and assignment-value families are therefore not stopped one by one: they are
stopped as a class, because the second command they all need is not allowed to exist.

**Callers.** The guard hook, terminal staging, offered commands and run-a-command use both
exemptions. Learning an approval rule from a command (`src/approvals/rules.rs`) and letting a paired
device approve one (`device_rules.rs`) use the **strict** path (`remote_shell_marker_strict`): only the
old all-read-only rule applies there, never the narrow one. (`rules.rs` also refuses any text with
`ecs`, `ssm`, `execute-command`, `start-session`, `run-task` or `session-manager` before it asks; the
strict marker adds the structural checks.)

**Residual.** The guard does not read script files: a helper script, or a note written by an earlier
call or an editor tool and run later, is outside this guard. For SSM/ECS sessions the daemon's tunnel
watcher (G2w) catches the process such a script starts; see
[environment-access.md](environment-access.md). A note
file whose executable bit was set elsewhere is not detected. Typing into an existing remote pane is the
tmux rules' job (rules 3 and 4 above). An `aws` / `gh` command whose arguments are all literal and
clean is outside this guard's concern. `gh`, `kubectl exec`, `docker exec` and `ssh` have no marker
here, so an expansion in their service position is not checked beyond the command-word rule.

**Newly blocked** (before any exemption, whether or not a marker shows). These only ever block more
than before this work:

- **Decoded text that is run.** A pipeline stage that is a decoder (`base64 -d` / `-D` / `--decode`,
  `xxd -r`, `openssl enc|base64 -d`, `uudecode`, `gunzip`, `zcat`, `gzip|bzip2|xz -d`, `rev`, `tr`,
  `printf` with `%b` or a backslash) followed later in the pipeline by a shell or interpreter reading
  stdin, or by `source /dev/stdin` / `. /dev/stdin`; and a `$( )`, backtick or `<( )` that holds a
  decoder, used as an argument of `eval`, `source`, `.`, a shell or interpreter, or as the command word
  (`eval "$(base64 -d <<< …)"`, `bash -c "$(echo … | base64 -d)_connect"`). The rule id is `command`
  and the detail `decoded text is run`.
- **Decoded text written to a file and run in the same call.** A decoder (`base64 -d`, `xxd -r`,
  `openssl enc -d` (also with `-out`), `uudecode`, `gunzip`, `zcat`, `gzip|bzip2|xz -d`, `python -c`
  with a decoder in it) in a text where a redirect or `tee` writes a file at or after it, followed by
  any command that is not a read-only data program (`base64 -d <<< … > x; sh x`,
  `… | base64 -d > x; . ./x`, `gunzip -c f.gz > x; sh x`). A noisy rule: `gunzip -c a.gz > a; make`
  is blocked too. `tr` and `rev` also rewrite text, and a file they write is everyday work: only a
  later shell, interpreter, `source`, `git`, `gh` or a program run by path (`./x`) counts. The guard
  does not read script files, so a rewritten file run some other way is outside it unless a marker
  is also in the text (then the second command blocks it).
- **Decoded text held in a variable.** A decoder in a `$( )` or backtick that is an assignment value
  (`X=$(base64 -d <<< …); eval "$X"`, `…; $X`), whatever comes next.
- **An `aws ssm` / `aws ecs` operation from an expansion.** `aws ssm "$_" --target i-0`,
  `aws ssm "$(cat f)" …`, `aws ecs $A`: the operation (or a flag name) is not literal, and may be
  `start-session` / `execute-command`. In the service or operation position even a quoted expansion
  is refused. The value of a known value-taking flag is fine **only when quoted** (`--cluster "$C"`):
  an unquoted `$C`, `${C}`, `$=C`, `$( )` or backtick splits into words in bash and zsh and can supply
  the operation, so it is blocked beside `ssm` / `ecs`. The word after any other flag may be a
  positional, so `aws ssm --no-paginate $OP` is blocked.
- **A marker in an assigned value.** A standalone, prefix, `export`, `declare`, `local`, `readonly`,
  `typeset` or `env` assignment whose value holds a marker word (`X=ecs_connect; $X ap`,
  `export S=start-session`, `a=execute-command; aws ecs $a`).
- A glob command word that can match a marker (`ecs_conne?t ap`, `ecs_conn*ct ap`), even when the
  text has no marker.
- Text with a look-alike character that the old exemption would have passed: `grep x f；ecs_connect`
  is one word to the shell and was never a command, but it is now blocked.

If a command that only mentions a marker is blocked anyway, run the mention as **one command**, write
the text into a file with an editor tool (`Write`, `Edit`) and not through Bash, or split the mention
across calls (`git commit -F msg.txt`).

**Mentions that are still blocked, on purpose:**

- A mention beside a second command that can run (`echo ecs_connect; cargo build`).
- `git commit -m "$(cat <<'EOF' … ecs_connect … EOF)"` and the same shape for `gh pr create --body "$(cat <<'EOF' …)"`:
  the here-doc is inside a command substitution. Write the message to a file with an editor tool and run
  `git commit -F msg.txt` / `gh pr create --body-file msg.txt`, or split the mention.
- A marker inside `sh -c`, `bash <<<`, `eval`, `xargs`, a script path, an interpreter string or a function body.
- A file named `ecs_connect.md` given to a program that is not on the list (`vim docs/ecs_connect.md`).
- Anything with a `$`, backtick, backslash-newline or a `#` comment inside the marker word, and anything
  the tokenizer can't parse.

On a block the agent is told:

> Blocked by Nostromo's production-shell guard: agents may not open or type into production
> shells. Give the user the command to run themselves.

Each block appends one `guard_blocked` line to `~/.nostromo/approvals/audit-YYYY-MM-DD.jsonl`.
The line holds the tool input, the focus tag, the session and tool-use ids, and the rule
id. Every string in the recorded input (and the rule's detail) shows invisible and bidi
characters as `⟨U+202E⟩` (a newline and a tab stay), so a log reader can't be steered by hidden
text, and is cut at 16 KiB (`audit::MAX_RECORDED_STRING_BYTES`) with a `…[truncated]` note. The
directory is mode 0700 and the files are 0600. Files are opened with `O_NOFOLLOW`: a symlink
planted at today's file makes the append fail (the guard then exits 2 and blocks) instead of
writing through the link.

## The environment of the guard's own tmux calls

The guard's tmux and `ps` probes run with a **scrubbed environment**: only `PATH` is passed on. They never inherit `TMUX`, `TMUX_TMPDIR` or `TMUX_PANE`. Which server a probe talks to is always an explicit `-S <socket path>`, so these variables can't redirect or confuse it:

- `TMUX`: read once by the guard (from the hook process's own environment, i.e. the session's) to find the server a plain `tmux` uses: the socket path before the first comma. Otherwise the default socket is `<socket dir>/default`.
- `TMUX_TMPDIR`: read the same way, for the socket directory `${TMUX_TMPDIR:-/tmp}/tmux-<uid>` that `-L <name>` and the every-server check use.
- `TMUX_PANE`: not read. Commands that mention it are "can't tell".

An agent's own `export TMUX_TMPDIR=…` in a Bash call doesn't reach the hook process (the hook runs in the session's environment, not the command's). If the *session* was started with them set, the guard follows the same values as the session's `tmux`. Every pane is looked at in a UTF-8 client (`-u`). A tmux binary an agent plants on `PATH` can't answer for the real one: tmux is run from a fixed install path.

## How it fails closed

- **Missing binary.** The hook command is
  `'<guard>' pre-tool-use || { echo "…could not run…" >&2; exit 2; }`. Exit 2 makes the CLI
  block the call. A missing binary would otherwise fail open.
- **Guard error.** Bad or oversized (> 4 MiB) input, a panic, an audit write failure, or a
  probe failure where the answer matters all make `nostromo-guard` exit 2 with the same
  message.
- **Not installed.** If `nostromd` can't find `nostromo-guard` beside itself, it uses the
  path `/nonexistent/nostromo-guard` and logs an `error!` at startup. Every agent tool call
  is then blocked until the guard is installed.
- **Hook timeout.** The session kills a hook after 30 s and lets the call through.
  `nostromo-guard` therefore has its own 20 s watchdog that exits 2 (block) first.
- **Probe timeouts.** `tmux` and `ps` each get 2 s. A timeout on a specific pane falls back
  to the any-remote-pane check. If that check can't run either, the call is blocked. If no
  tmux server answers at all, there is nothing to type into, so the call is allowed.

## Install

`make install-daemon` builds `nostromo-guard` and installs it beside the real `nostromd`
(through the `~/.local/bin/nostromd` symlink). Both binaries are copied to new files next to
their destinations and re-signed there first; only when **both** steps worked for both are
they moved over the old ones, the guard first and `nostromd` second, so there is never a new
daemon beside a stale guard. If a copy or a codesign fails, the install stops with a clear
message and neither `nostromd` nor `nostromo-guard` is replaced (a new daemon beside a missing
guard would block every agent tool call). The guard only takes effect for sessions spawned
after that.
`install-daemon` restarts the daemon, which ends every daemon session.

`install-daemon` also builds and installs `nostromo-mcp-bridge` the same way (staged, signed
with identifier `nostromo-mcp-bridge`, then moved over the real file that
`~/.local/bin/nostromo-mcp-bridge` resolves to, normally `~/.cargo/bin/nostromo-mcp-bridge`;
the symlink is created if missing). It is staged and signed with the other binaries before
anything is replaced. Running agent sessions keep their old bridge until restarted. To confirm:
`ls -la ~/.cargo/bin/nostromo-mcp-bridge` shows a fresh mtime, and a new session writes
`mcp-bridge-<pid>.log` in `~/.nostromo/logs`. A session on the new bridge reconnects across
later daemon restarts.

`NOSTROMO_GUARD_BIN` overrides the path (tests). `NOSTROMO_APPROVALS_DIR` moves the audit
directory (tests). Neither changes what is blocked.

## Residual risks (known, not solved)

- Same-uid code can delete or replace the guard binary. Deleting it fails closed; replacing
  it doesn't.
- Obfuscation can hide the markers from the text scan, for example `$(printf …)` or base64.
  The scan is a denylist: the cases above (quotes, `$'\x..'`, empty and default expansions,
  brace alternatives, a word that could be a marker) close the cheap ones, not the class.
  A variable holding part of a marker (`U=o; ecs_c${U}nnect`) is caught only because a word
  with an expansion between literal parts that fit a marker is blocked.
- A script file whose *contents* call `ecs_connect` (`bash ./x.sh`) isn't read. When what it starts
  is an SSM or ECS session (`session-manager-plugin`, or the AWS CLI's `ssm start-session`,
  `ecs execute-command`, `ecs run-task`), the tunnel watcher kills it if it can tie the process to an
  agent session and a policy file is loaded (see [environment-access.md](environment-access.md)); a shell such a script types into
  a tmux pane is unchanged.
- A command written to a file and run later (`ecs_build_command … > x.sh; bash x.sh`), or
  pasted from the clipboard (`ecs_copy_command`, then `pbpaste | sh`), isn't followed.
- A tmux server on a socket outside tmux's socket directory, reached through a dynamic
  `-S "$P"`, isn't found by the every-server check. (Finding servers from the process table
  would close this; not done.)
- A tmux `command-alias` that shadows a command name (`ls=send-keys`), set before the
  session or kept on the server from an earlier call, isn't resolved. Changing one through
  tmux while a remote pane is open is blocked, but the guard doesn't read the live alias list.
- tmux reached as another user (`sudo tmux`, `su`) talks to that user's server, which the
  every-server check doesn't list.
- OS-level automation (AppleScript, Accessibility) that types into a terminal isn't seen.
  Neither is a fake app bundle that the user (or an agent) gets to run with those
  permissions.
- TUI agent views (`PtySpawn`) don't get the guard yet (see above).
- A `tmux send-keys` without `-t` from inside a tmux pane is treated as "can't tell", even
  though tmux would use `$TMUX_PANE`. This errs toward blocking.
- **Assigned values are not tracked, but a marker in one is blocked.** An assignment whose literal value
  holds a marker word is blocked (`a=execute-command; aws ecs $a`, `a=ecs_connect; $a`, `export S=start-session`):
  there is no way to tell what the variable is used for. A marker split over assignments is not a
  marker in any one value: `a=ecs_; b=connect; $a$b` is blocked only because a command word built from
  expansions is, and `a=ecs_; $a` followed by a lone `connect` word is not tracked.
- **The check is a snapshot.** Targets are resolved when the hook runs. A pane that becomes remote or
  active between the hook and the command (another tmux client, a background job, the user) isn't
  followed. Inside one call, a state-changing command makes every non-`%N` target "can't tell"
  (see `tmux_input`); across calls each call is resolved afresh.
- **Text written by a data program and run later.** `echo 'ecs_connect ap' > x.sh` (or a here-doc,
  or `tee`) is exempt when no later command in the same call is not a data program (written and run in
  one call is blocked), as is `echo 'send-keys -t prod x' > conf` followed, in another call, by
  `tmux source-file conf` (allowed while a pane is remote when the call has no input command). The
  guard doesn't read files. Same limit as a script written and run later, above.
- **Decoders and interpreters.** A decoder piped into a shell or interpreter (`base64 -d | sh`,
  `xxd -r -p | sh`, `rev | sh`, `tr … | bash`, `printf '\x…' | sh`), `source /dev/stdin` after one, and a
  decoder inside a `$( )`, backtick or `<( )` that `eval`, `source`, a shell or an interpreter runs, or that
  is the command word, are blocked whether or not a marker shows (detail `decoded text is run`). A decoded
  script written to a file and run in the same call, and decoded text held in a variable, are blocked
  too (see above). What stays open is a decoder the guard does not know, a decoded script written to a
  file and run in a *later call*, a decoder read into a variable with `read` or `mapfile` and run,
  `python -c "os.system('ecs_'+'connect')"` and the like: they hide the marker beyond the forms the guard
  decodes. Same class as `$(printf …)` above.
- **Shell loops and cumulative tmux repeats.** A loop around `tmux send-keys` calls
  (`for i in 1 2 3; do tmux send-keys -t %0 Left; done`) isn't unrolled. A huge `-N` (99999 or more) on a
  cursor key makes the typed-text model give up on later calls in the same line; the leftover "unknown key"
  blocks only when the text typed so far already looks like a marker, so `connect`, `-N 99999 Left`, `ecs_`
  spelled across calls is allowed. A follow-up should block unconditionally when the bound truncates a call list.
- **Same-call file assembly.** `ecs_build_command production ap > /tmp/c.sh && sh /tmp/c.sh` is allowed, like
  the `load-buffer` form above: the guard doesn't follow a command written to a file and run in the same call.
- **Over-blocking while a remote pane is open.** Typing `tmux ls` into a local pane through `send-keys`, a
  `vim x` / Escape / `:wq` key sequence, a quoted here-doc containing a backslash-newline followed by another
  command, and an unterminated here-doc are blocked only while a pane is remote. They are allowed otherwise.
- **The stopping rule.** The guard is a denylist. It aims to stop what an agent would plausibly produce
  *without trying to evade it*, and the obvious deliberate encodings (quotes, `$'\x..'`, `0x65` key names,
  `KP-`, `-N` repeats, brace and empty expansions, split `send-keys`). Truly adversarial obfuscation is a
  documented residual, not a bug. Failing closed beats modelling more of tmux or the shell.
- **Not followed, by design (after round 4):** encodings the guard has no decoder for (`printf '\x65cs_connect' | sh` and `base64 -d | sh` *are* caught: see "Decoders and interpreters"), a marker built from variables (`a=ecs_; b=connect; …`), double decoding (`\x5cx65`), history
  recall (`Up Enter`, `!ecs`, `C-p`: allowed unless a remote pane is open), `respawn-pane -k` onto a
  local pane, the tmux environment the session inherited, and a marker assembled in a file and then
  loaded with `load-buffer` while no remote pane is open.
- **Typing a marker in pieces across separate tool calls** (`send-keys -l 'ecs_'` in one call,
  `send-keys -l 'connect'` in the next) can't be caught from the text of either call. The
  only mitigation is the best-effort prompt-line check above: it works when the pane's last
  non-blank line still holds the first piece (a wrapped or scrolled prompt, a line editor
  that redraws, or text typed with other keys in between defeats it), and it needs a literal
  `-t` target. The same goes for a marker written to a file or the clipboard in one call
  and run in another.
- **An unguarded agent can be started from a guarded session.** The guard hooks one `claude`
  session's own tool calls. A guarded session can start another `claude` without it
  (`claude --dangerously-skip-permissions -p "…"`, which the guard doesn't read as a marker)
  or ask Mother to run a job (`mother_enqueue_job`): neither the new session nor the Mother
  worker has the hook.
- **Config and environment that make an inert program run something.** The exemption can't see a
  repository config (`core.fsmonitor`, `diff.external`), `RIPGREP_CONFIG_PATH`, `GIT_EXTERNAL_DIFF`,
  `GIT_PAGER` or a file named like a flag that an earlier call or an editor tool wrote and a later
  glob finds: same class as the other split-across-calls risks.
- Other tmux commands that end or change a production pane (`kill-pane`, `kill-window`,
  `kill-session`, `respawn-window -k` on a window that holds one pane) are not input, and
  only `respawn-pane -k` / `respawn-window -k` are blocked.
- **`respawn-pane -k` and the inherited tmux environment.** `respawn-pane -k` is blocked on a remote
  pane (or an unknown target while one is open), not on a local one; what the respawned pane runs
  next is scanned only as text (`respawn-pane -k 'ecs_connect …'`). The guard follows the session's
  own `TMUX` / `TMUX_TMPDIR` (see above): a session started with them pointing at another server
  makes "the default server" that one.
- A *copy* of the tmux binary under another name (made in the same command, so it doesn't
  exist when the guard looks) is recognised only when its first argument is an input command
  (`/tmp/t send-keys …`). `cp $(which tmux) /tmp/t; /tmp/t run-shell '…'` isn't. A symlink
  or hard link that already exists is found by file identity; one made in the same command
  string only by its first argument.
- `send-keys` aimed through an alias only (`send` in an interpreter's string, `os.system("t"+
  "mux send -t %1 x")`) is caught only when it has `-t`.
- A `send-keys` key that edits the shell line in a way the small line editor doesn't model
  (readline `M-` keys, yank, transpose, undo, history recall with `Up`, vi mode) can rebuild a
  marker out of order. Such a key mixed with typed text makes the line "can't tell": blocked
  while a pane is remote, or when the text could be reordered into a marker (see the typed row).
  The letter check is wide, not exact: a marker whose letters are typed one call at a time, or a
  key sequence a shell binds to something else (`C-x` macros, a custom `bind`), isn't followed.
  Unmodelled keys end the text like a space, and the text is also scanned with them dropped.
  The same holds for the control bytes that spell those keys in typed text (`\x1b`, `\x14`, `\x19`, …), and a kill ring filled by an earlier call isn't followed.
