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
- There is no config file, env switch or UI that turns a block into an allow. The guard's
  only inputs are the hook payload and what tmux and `ps` report.

Mother jobs, your own terminal `claude` sessions, and `claude` started in a TUI agent view
(through `PtySpawn`) are **not** covered. The TUI gap is tracked in
`.claude/bugs/open/2026-10-16-tui-agent-views-spawn-claude-via-ptyspawn-without-the-production-shell-guard.md`.

## What is blocked

| Rule id | Blocks |
|---|---|
| `tool_name` | A tool whose name contains `ecs_connect`, `ecs_shell`, `ecs_open_tmux_pane` or `ecs_run_task`, anywhere in the name: MCP tools (`mcp__x__ecs_connect`), `ecs_connect_session`, `my_ecs_shell`. |
| `command` | Any `command`, `cmd` or `script` field (Bash, Monitor, …) that contains `ecs_connect`, `ecs_shell`, `ecs_open_tmux_pane`, `ecs_run_task`, `ecs … execute-command`, `ecs … run-task`, `ssm … start-session` (with any global options in between, such as `aws ecs --profile p execute-command`) or `session-manager-plugin`. A name right after a `$` is a variable, not a command (`echo $ECS_CONNECT` is fine); anything else may come before a marker, so one glued to a flag (`git grep -Oecs_connect`, `-nO"ecs_connect"`) or to other text (`xecs_connect`) is found. Every scan reads the text with **line continuations removed** (and the command is also parsed as written, because a shell does not join a backslash-newline inside a `#` comment or a quoted here-doc body: `echo hi # \<newline>$'\x65cs_connect'` runs the second line, and the commands either reading finds count) (a backslash that is not itself escaped, then a newline, deleted as the shell does): `echo "$\<newline>(ecs_connect)"` is `$(ecs_connect)` and `ecs_\<newline>connect` is `ecs_connect`. Running the *output* of `ecs_build_command` is blocked too: inside `$( )`, backticks or `<( )` (so `eval`, `source <( )` and `bash -c "$( )"`), or piped into anything but `pbcopy`, `cat`, `less`, `more`, `head`, `tail`, `grep` or `wc`. The search runs on several texts. (1) The command with quotes and backslashes deleted, so `bash -c`, `eval`, here-docs, subshells and `e"c"s_connect` are caught. (2) Each command's words as the shell would see them, so `$'\x65cs_connect'` is caught too. (3) Both of those with the expansions that are empty deleted (`$VAR`, `${VAR}`, `$@`, `$*`, `$1`, `$()`, empty backticks, `${x:+y}`) and `${x:-lit}` replaced by `lit`, so `ecs_${U}connect`, `ecs_$@connect` and `ecs_c${x:-o}nnect` are caught. (5) A **parse-independent** decoding of the raw text and of the continuation-joined text, that never asks the tokenizer where it is: a `$` right before a quote is dropped, `\xHH`, `\NNN` (octal), `\uXXXX` and `\UXXXXXXXX` are written out as the character they name, adjacent quoted fragments are concatenated and empty quote pairs deleted (`$'\x65cs_connect'`, `aws ecs $'execute\x2dcommand'`, `'ec''s_connect'`, `"ecs_"connect`). The tokenizer can lose its place (a `case` arm `)`, a `${x:-$'\''}` or `${x:-$(echo })}`, a comment ending in a backslash, a quoted here-doc with a backslash-newline in it) and everything after that point is then missing from (2); this text is what catches a marker there. A text the tokenizer could not parse also counts as "can't tell" for the tmux rule (blocked while any pane is remote). The tokenizer itself now tracks `case … esac` (the `)` that ends a pattern doesn't abandon the parse) and reads `$'…'`, `$( )`, `$(( ))` and backticks inside `${…}`. (4) Both of those with brace alternatives written out, each alternative as a word of its own as bash does, so `ecs_{connect,}`, `aws ecs execute-comman{d,}`, `aws ec{s,} execute-command` and `aws {ecs,execute-command}` are caught. Brace expansion is bounded: a word with more than 4096 alternatives (`{a..z}{a..z}{a..z}`), a brace word over 8 KiB or more than 512 KiB of expanded text is **blocked**, because it can't be scanned. A numeric range (`{1..100000}`) counts as one alternative: a marker has no digits. Finally, a word with an expansion in it that could be one of the marker words is blocked: `"ecs_"$U"connect"`, `ecs_$(echo)connect`, `execute-${U}command`. That means its literal parts fit the marker in order, with at least 4 literal characters (6 when the word starts or ends with an expansion; any `ecs_…` prefix counts). An operation word (`execute-command`, `start-session`, `run-task`) after a word that could be the service (`aws $S execute-command`) is blocked as well. A command word (the first word of a simple command, after assignments and wrappers) that is built from expansions and nothing else useful (`$a$b`, `${a}ect`, `"$a""$b"`) is blocked too, because the guard doesn't track assigned values (`a=ecs_; b=connect; $a$b`): a lone `$EDITOR` or `${CC:-cc}` and a path (`$HOME/bin/tool`) are not. |
| `command` (typed) | Text that tmux `send-keys` or `paste-buffer` would type into a pane, when it spells one of the above. The guard rebuilds the typed text from the arguments: `send-keys` joins its arguments with nothing in between, `Space`, `Enter`, `Tab` and `C-*` are keys, `-l` makes every argument literal, `-H` takes hex bytes, `-N` repeats. **Control bytes in the typed text are keys**, however they got there (`-l $'a\x01b'`, `-H 01`, a pasted buffer, an argument that is not a key name): `\r` and `\n` are Enter, `\t` Tab, `\x08` and `\x7f` BSpace, `\x01` C-a, `\x02` C-b, `\x04` C-d, `\x05` C-e, `\x06` C-f, `\x0b` C-k, `\x15` C-u, `\x17` C-w go through the line editor like the key names do (`-l $'connect\x01ecs_\r'` types `ecs_connect`), `\x03`, `\x07`, `\x0c`, `\x1a`, `\x1c`, `\x00` leave the line alone, and every other control byte (`\x1b` ESC, so `ESC b` is M-b; `\x14` C-t; `\x19` C-y; `\x1f`; …) is a key the editor can't apply, which marks the line "can't tell" like `M-b` does. So `send-keys -t %0 ecs_c onnect Space ap Enter` types `ecs_connect ap`. A small line editor applies `BSpace`, `C-h`, `Left`, `Right`, `Home`, `End`, `Delete`, `C-a`, `C-e`, `C-b`, `C-f`, `C-u`, `C-k`, `C-w` (text typed out of order and fixed up). Keys that move or rearrange text in ways that depend on the shell's key bindings are **not** applied: `M-b`, `M-f`, `M-d`, `M-BSpace`, `M-t`, `C-Left`, `C-Right`, `C-y` (yank), `C-t` (transpose), `C-_` and `C-x C-u` (undo), `Up` / `Down` (history), `Escape` (`Escape b` is `M-b`), and any other `C-` / `M-` / `S-` key on a real key except `C-c`, `C-g`, `C-l`, `C-z`. Text killed with `C-u`, `C-k` or `C-w` goes to the shell's kill ring and a yank (typed later in the call, or in an earlier one) puts it back, so **text typed after a kill that removed something** is treated the same way (`send-keys -l $'connect\x15ecs_'`). A call that mixes typed text with one of them (`send-keys connect M-b ecs_ Enter`) has a line the guard can't tell, so it is blocked when (a) any pane on that tmux server is remote, or (b) the text typed could still be reordered into a marker: it holds the first four characters of a marker word (`ecs_`, `exec`, `sess`, `star`, `run-`) or every distinct letter of one (a yank can repeat text, so counts don't matter). A bare `M-b`, `Up Enter` or `C-c` with no text typed is not mixed. This errs toward blocking: `send-keys 'npm start' M-b` is blocked, and so is `send-keys 'vim x' Escape ':wq' Enter` while a pane is remote. A word that only looks like a key name (`m-ecs_`, `c-note`) is text. **Key names are read the way tmux reads them** (checked against tmux 3.5a on a private socket): `0xNN` is a key (`0x65 0x63 0x73` types `ecs`, `0x01` is `C-a`; `0x00` and `Any` type nothing); `KP-`, `KP+`, `KP*`, `KP/`, `KP.`, `KP0`–`KP9` type their character and `KPEnter` is Enter (the other `KP…` words are text); mouse, focus and paste-marker names (`MouseDown1Pane`, `FocusIn`, …) type nothing. `-H` reads each argument as `strtol(…, 16)` does: leading white space, a `+` and `0x` / `0X` are fine, a byte above `0xff` or anything after the number is not typed by tmux and is an **unknown key** here. `-N n` repeats **all** the keys of that call exactly `n` times, with no clamp (`send-keys -N 100 BSpace` deletes 100 characters); the guard follows at most 100 000 keys in all (the keys of every call times its `-N`), and past that the line can't be told. `-F` with a `#` in an argument (a tmux format can expand to any text) is an unknown key too. An **unknown key** (`0x` followed by something that is not a clean hex number, a bad `-H` value, `-F` format text, too many keys) marks the line "can't tell", like `M-b`: blocked while any pane on that server is remote, or when the text typed with it could spell a marker (the first four characters of a marker word, or all its distinct letters). A `Tab` after the first five or more characters of `ecs_connect` (the shell would complete it) is blocked. `set-buffer` (with `-a` and `-b`) fills buffers the same way and `paste-buffer` types them. Everything is joined across **all** tmux calls of one command string (`send-keys -l ecs_; send-keys -l connect`) and then scanned like any command text, so the expansion rules above apply to what the pane's shell would read (`send-keys -l 'ecs_${U}connect'`). This needs no probe and applies whatever the target pane is. Best effort for a call that is split across *separate tool calls*: when a `send-keys` goes to a local pane with a literal target, the guard reads the pane's last non-blank line (`capture-pane -p -J`, the prompt and what is typed after it) and blocks if the pending text plus the new keys spell a marker that neither part spells alone (`ecs_` already on the prompt, then `connect`). |
| `tmux_input` | tmux commands that put input into a pane (`send-keys`, `send-prefix`, `paste-buffer`, `pipe-pane`, and `respawn-pane -k`, which kills what runs in the pane) aimed at a remote pane. `tmux` matches in any case (`TMUX` runs tmux on macOS). Any prefix tmux would accept counts (`pi`, `pa`, `send-k`). An ambiguous prefix counts as the most dangerous command it could name. A **renamed tmux** is still tmux: a word counts as the tmux binary when it is followed by an input command whatever it is called (`/tmp/t send-keys …`, `xargs /tmp/t send-keys …`; the name must be exact, or a prefix of at least four characters, so `uv pip install` is not `pipe-pane`), when its name is a glob, brace expansion or expansion that can be `tmux` (`tm[u]x`, `t?ux`, `tm{u,u}x`, `tmu${U}x`), and when the file it names (symlinks and hard links followed, a relative path against the hook's `cwd` and any literal `cd`, a bare name on `PATH`, a glob expanded against the file system up to 64 matches) is the real tmux binary. A glob that matches too many files counts as tmux. Commands that fill a buffer (`load-buffer`, `set-buffer`) or run other tmux commands (`if-shell`, `run-shell`, `bind-key`, `set-hook`, `confirm-before`, `command-prompt`, `display-menu`, `display-popup`, `display-panes`, `choose-*`), a `$VAR` command name, and a name tmux doesn't define (it may be a `command-alias`) can't be aimed, so they count as "can't tell". `source-file` is **not** "can't tell" on its own: `tmux source-file ~/.tmux.conf` is allowed while a pane is remote when the call has no input command (a file that was written earlier, by another call or an editor tool, isn't read: see the residual risks). **A state-changing tmux command in the same call** (`select-pane`, `select-window`, `last-pane`, `kill-pane`, `swap-*`, `join-pane`, `break-pane`, `move-*`, `next-*`, `previous-*`, `new-window`, `split-window`, `new-session`, `rename-*`, `source-file`, any alias or prefix of these, a name tmux doesn't define, and the "can't tell" commands above) changes which pane `-t prod` or `-t 0` names, and the guard resolves those from the pane that is active *when the hook runs*. So once a call holds such a command, every target that is not a `%N` pane id (`prod`, `0`, `{last}`, `session:win.pane`, none) is "can't tell", whichever command comes first: `tmux select-pane -t %0; tmux send-keys -t prod x`, `tmux kill-pane -t %1; …`, `tmux select-pane -t %0 \; send-keys -t prod x`. Only commands that read (`list-*`, `show-*`, `display-message`, `capture-pane`, `has-session`, buffer save/delete, `clear-history`) or only type (`send-keys`, `paste-buffer`, …) leave targets alone. `%N` ids stay stable. An explicit `-S <the default socket>` is the default server. So does a relative target (`{next}`, `{previous}`, `{last}`, `{top}`, `!`, `~`, `^`, `:+1`): tmux resolves it from where the agent is, not from where the guard's probe is. A pane is remote if its title starts with `production:`, `prod:`, `demo:`, `canada:`, `can:`, `ca:`, `staging:`, `stg:` or `stage:` (the title `ecs_open_tmux_pane` sets), or if its process tree runs `session-manager-plugin`, `aws ecs execute-command`, `aws ssm start-session` or `ecs_connect`. If the target can't be told (no `-t`, a `$VAR` target, a relative target, a target that does not exist on that server (`send-keys -t work:0.1` with no session `work`), a target a state change in the call may have moved, a tmux call inside another program's string, or input the tokenizer can't parse), the call is blocked when **any** pane on that tmux server is remote. The audit entry says which: `tmux input aimed at \`work:0.1\`, which could not be resolved on this tmux server, while a remote pane is open (production:ap:portal)`. (The agent is always told the one contract message above.) A tmux config or socket path (`~/.tmux.conf`, `~/.tmux/…`, `~/.config/tmux/tmux.conf`, `/tmp/tmux-501/default`: only these shapes, with a `/` before them) is not counted as another mention of tmux. (A copy of the tmux binary named like one of them and called from an interpreter's string with a command that isn't an input command, say `run-shell`, would not count either: part of the same-command-copies residual below.) "Inside another program's string" includes `libtmux` and any text that names an input command (`send-keys`, `paste-buffer`, …) without being a tmux call, such as `os.system("t"+"mux send-keys …")`. If the server can't be told either (`-L "$S"`, `-S "$P"`, any mention of `TMUX`, `TMUX_TMPDIR` or `TMUX_PANE`, `env -i` / `env -u`, or tmux inside another program's string), every server is checked. That means the default one, every socket in `${TMUX_TMPDIR:-/tmp}/tmux-<uid>`, and the directory a literal assignment names. `respawn-pane` / `respawn-window` without `-k` refuse a live pane and are not input; with `-k` on a remote pane (or on a target that can't be told while a remote pane is open) they are blocked. |

`ecs_run_task` and `aws ecs run-task` are blocked behind `BLOCK_RUN_TASK` (user question
U-B, default yes).

**Not blocked:** `ecs_build_command`, `ecs_copy_command`, `ecs_info`, read-only
`aws ecs describe-*` and `list-*`, tmux input to a local pane, and files that only *mention*
these commands (a `Write` or `Edit` isn't a command field).

### Commands that merely mention a marker (the per-word exemption)

`git commit -m "fix ecs_connect"`, `grep -rn ecs_connect docs`, `command -v session-manager-plugin`,
`echo "tmux send-keys is how the guard works"` and a here-doc written to `notes.md` are data, not
remote shells. The guard decides by **what a command runs, not by the words it mentions**: a marker
that sits only in *data words* is blanked out, and every rule above then runs on what is left. A
false positive costs a rewritten command, a hole costs a production shell, so the exemption is
strict and it only ever *removes* text that cannot run. It never loosens a word that runs.

The analysis is in `src/approvals/inert.rs` (`data_word_spans`). When the scans find a marker, it
asks whether every word that holds one is a data word. If so, those words are replaced with `x`
and the whole guard (every text scan, and the tmux rules) runs again on the result. A marker split
across a data word and a word that is not data (`echo ecs_; connect`) is judged by the part that
runs. If a marker is still found in what is left, that is the verdict. If anything below does not
hold, there is no per-word exemption and the text is judged whole, as it always was.

**Data programs.** A word is data when it is a plain argument of one of these, called by bare name
(no path, no expansion, no assignment before it, not inside a `-c` / `eval` payload), and every
flag it has is on that program's list (any other flag, and every abbreviation of a long flag, is
rejected; `--` ends the flags):

| Program | Allowed flags (everything else makes the command not a data program) |
|---|---|
| `git` | Global: `--no-pager`, `-P`, `--no-optional-locks` only (never `-c`, `-C <dir>`, `--exec-path`). Subcommands `commit`, `log`, `add`, `status`, `diff`, `show`, `tag`, `notes` (`add`/`append`/`show`/`list`/`remove` only), `grep`, each with its own list in `src/approvals/inert.rs` (**never `git grep -O`**, never `--ext-diff` / `--textconv` / `--output`) |
| `grep`, `egrep`, `fgrep` | `-n -i -v -w -x -l -L -c -r -R -h -H -o -q -s -E -F -P -G -a -I -U -T -b -V -e -A -B -C -m -d -D`, `--include --exclude --exclude-dir` and the usual long flags, `-<digits>` |
| `rg` | `-n -N -i -l -L -w -F -S -s -c -v -H -I -u -U -o -q -a -P -x -e -g -t -T -A -B -C -m -r -d` and the usual long flags. **Never `-z`, `--pre`, `--pre-glob`, `--hostname-bin`, `--type-add`.** |
| `ag` | Only `-n -i -l -w -Q`. No long flag. |
| `sort`, `uniq` | `sort`: `-n -r -u -f -b -h -V -d -i -M -c -C -s -z -k -t` (never `-o`, `-T`, `--compress-program`); `uniq`: `-c -d -u -i -D -f -s -w` |
| `cut` | `-b -c -f -d -s -n --complement` |
| `tr` | `-d -s -c -C` (it takes no file argument) |
| `nl` | short flags only |
| `ls` | short flags only |
| `command` | **`-v` and `-V` only** (and `-p` beside one of them). Any other form runs its argument (`command ecs_connect ap`, and `command -p ecs_connect ap`), so it is not a data program |
| `type` | `-a -t -p -P -f` |
| `which` | `-a -s` |
| `echo`, `printf` (no leading option: `printf -v` assigns), `cat`, `tee`, `wc`, `head`, `tail`, `pwd`, `true`, `false`, `test`, `[` | with files, `> file` and here-docs |
| `cd` | a data program in the old all-or-nothing rule only. **Its argument is never a data word**: `PWD`, `OLDPWD`, `~-`, `~+` and `dirs` hand the directory back to later words (`cd /tmp/ecs_connect; find . -exec "${PWD##*/}" ap \;`), so a marker in a `cd` argument stays in the text that is judged |
| `gh` | `pr create`, `pr comment` |

**Data words.** An argument of a data program is a data word when it is plain: no `$` or backtick
anywhere in it (even inside single quotes), no unquoted brace, comment character or (for the
programs that take flags) glob character, and nothing the tokenizer marked as an expansion. A
here-doc body is a data word when it feeds a data program and its delimiter is quoted (`<<'EOF'`),
or it has no `$`, backtick or backslash. A here-string operand (`<<< word`) of a data program is
one when it is plain. For `test` and `[` a word with a `[` is not data (`test -v 'a[…]'` evaluates
its subscript).

**Where the data goes.** There is no per-word exemption (the text is judged whole) when any of
these holds:

- the text could not be parsed, has a brace expansion too large to scan, a line continuation, a
  command from a `-c` / `eval` / here-doc-to-shell payload, a bare `(` (a subshell or a function
  definition `f() { … }`), a compound command (`{ }`, `if`, `for`, `while`, `case`, `[[ ]]`), or
  `/dev/tcp`, `/dev/udp`, `/dev/fd`, `/proc/`;
- a command that holds a marker sits inside `$( )`, backticks, `<( )` or `>( )`;
- a command that holds a marker pipes (`|`, `|&`) into a stage that is not a data program, all
  the way to the end of the pipeline, or has a `<( )` / `>( )` argument;
- a command that holds a marker (or its pipeline) writes a file (`>`, `>>`, `&>`, `tee`, a second
  `uniq` operand; `/dev/null` and descriptor copies such as `2>&1` do not count) and a **later**
  command in the text is not a data program: a file written and run in the same call;
- the text has a function definition, `alias`, `trap`, `source`, `.`, `eval`, `exec`, `xargs`,
  `env`, `sudo`, `nohup`, `timeout`, `nice`, `time`, `watch`, `builtin`, a shell or an interpreter
  (`sh bash zsh dash ksh fish python* perl ruby node osascript awk sed` and kin) as a command word;
- **a command word that is not literal** (the structural rule, and the one that closes the whole
  class of "read it back" holes: a commit message, a tag, `.git/COMMIT_EDITMSG`, `.git/logs/HEAD`,
  a `gh pr view` title, a variable, `$_`, a nameref, a decoded file). A command word is the first
  word that is not an assignment, after the prefix words (`env`, `sudo`, `command`, `then`, `{`, …),
  in every command of the text, including those inside `$( )`, backticks and `<( )`. It is
  **literal** only if it has no `$` (parameter, command or arithmetic expansion, `$'…'`; counted
  even in single quotes), no backtick, no glob character (`* ? [`), no brace expansion, no `!`, no
  `~` other than `~` or `~/…` (`~user`, `~+`, `~-` are not), no leading `=` (zsh `=cmd`), and nothing
  the tokenizer could not classify. For a program that runs a command from its arguments (`find`
  `-exec`, `ssh`, `tmux`, `xargs`, `env`, `sudo`, `nice`, `timeout`, `flock`, `parallel`, `script`, …),
  every word must be literal. Also not literal: `declare` / `local` / `typeset` with an `n` flag (a
  nameref), and any assignment whose value is `_` or ends in `=_`. One such word anywhere gives
  every marker in the text its meaning back: `git commit -m ecs_connect; "$(head -1
  .git/COMMIT_EDITMSG)" ap` and `echo ecs_connect; * ap` are blocked whatever produced the text.
  The `$_` / history / `read` list below stays as defence in depth. **Still allowed:** a literal
  data program naming a marker beside other literal commands (`echo ecs_connect; ls`, `grep -rn
  ecs_connect docs`, `git commit -m "fix ecs_connect"`); an expansion in a data program's
  *argument* is fine. **Workarounds** for a blocked text: split it so the marker-naming command and
  the command with the expansion are separate calls, or write the text with an editor tool;
- a glob command word that can match a marker (`ecs_conne?t ap`, `ecs_conn*ct ap`) is blocked even
  when the text has no marker; and an `aws … ssm` / `ecs` call whose service or operation comes
  from an expansion, or whose flag value is an unquoted `$( )` / backtick (it splits into words),
  is blocked (`aws ssm --region $(cat r) --target i-0`). A quoted value, or a plain `$VAR` after a
  value flag, is fine;
- a command that holds a marker is `git` and another `git` command in the text prints back what git
  stores (`log`, `show`, `tag`, `notes`, `show-branch`, `cherry`, `format-patch`, `status`, …);
- the text reads state that an earlier command left behind, so a word blanked as data could come
  back as a command word: `$_` or `${_…}` (the last argument of the previous command: `echo
  ecs_connect; "$_" ap` runs `ecs_connect ap`), `$OLDPWD`, `$BASH_…` (`BASH_COMMAND`, `BASH_ARGV`),
  `$FUNCNAME`, `$REPLY`, `~-`, `~+`, a zsh `${(…)…}` flag, history expansion (`!$`, `!!`, `!:1`,
  `!word`, `${!x}`, a leading `^old^new`), or one of `fc`, `history`, `dirs`, `pushd`, `popd`,
  `read`, `mapfile`, `readarray` as a command word. These are looked for anywhere in the text,
  single quotes included (stricter than "outside single quotes": a false positive is only noise);
- the text has a character that reads as something else than the shell takes it for: any Unicode
  format character (zero-width, bidi), a line or paragraph separator or a space other than U+0020,
  and the fullwidth look-alikes of `;`, `|`, `&`, `<`, `>`, `(`, `)`, `$`, the backtick, `'`, `"` and
  the backslash.

**Callers.** The guard hook, terminal staging, offered commands and run-a-command use the per-word
exemption. Learning an approval rule from a command (`src/approvals/rules.rs`) and letting a paired
device approve one (`device_rules.rs`) use the **strict** path (`remote_shell_marker_strict`): only a
command made wholly of data programs is clear of a marker it mentions, as before this change.

The old all-or-nothing rule (every command a data program, no `$` anywhere) still applies first, as
the cheap path, with two additions: text with one of those look-alike characters is never exempt,
and neither is text that writes a file and runs `git` / `gh` (hooks, config and aliases load from
disk: `echo ecs_connect > .git/hooks/pre-commit; git commit -m x`).

**Decoded or decompressed files.** A decoder (`base64 -d`, `xxd -r`, `gunzip f.gz`, `perl
-MMIME::Base64 …`, …) that writes a file, followed in the same text by a command that is not a
data program, is blocked whether or not a marker shows; so is a `tr` or `rev` that writes a file
followed by a shell, interpreter, `source`, `git` or `gh`.

**Residual.** Helper scripts written by an earlier call or an editor tool are the G2w gap, not this
guard's. An `aws` / `gh` command whose arguments are all literal and clean is outside this guard's
concern. `$LINENO` and `$PIPESTATUS` carry only numbers and stay allowed. `gh`, `kubectl exec`,
`docker exec` and `ssh` have no marker here, so an expansion in their service position is not
checked beyond the command-word rule.

**Newly allowed.** A marker that is only a data word of a data program, beside other ordinary
commands, even ones that are not data programs, as long as nothing above sends it to a command:

- `command -v session-manager-plugin mysql`, `type -a …`, `which -a …`;
- `export P=x; aws ecs list-tasks --cluster $C | cut -c1-120; command -v session-manager-plugin 2>&1 | head -3; date`
  and `grep -n "ssm\|start-session" src/x.rs | head | cut -c1-200`;
- a quoted here-doc, or `echo`, `printf`, `cat`, `tee`, `cut`, `tr`, `nl`, `grep`, `rg` and `git`
  commit messages naming a marker, in a text that also runs `cd`, `ls`, `git push`, `cargo test`,
  `$(…)` or any command whose own words hold no marker;
- `echo ecs_connect | cat`, `echo ecs_connect > notes.txt; ls`, `grep ecs_connect <<< 'ecs_connect'`.

**Newly blocked** (before any exemption, whether or not a marker shows):

- **Decoded text that is run.** A pipeline stage that is a decoder (`base64 -d` / `-D` / `--decode`,
  `xxd -r`, `openssl enc|base64 -d`, `uudecode`, `gunzip`, `zcat`, `gzip|bzip2|xz -d`, `rev`, `tr`,
  `printf` with `%b` or a backslash) followed later in the pipeline by a shell or interpreter reading
  stdin, or by `source /dev/stdin` / `. /dev/stdin`; and a `$( )`, backtick or `<( )` that holds a
  decoder, used as an argument of `eval`, `source`, `.`, a shell or interpreter, or as the command word
  (`eval "$(base64 -d <<< …)"`, `bash -c "$(echo … | base64 -d)_connect"`). The rule id is `command`
  and the detail `decoded text is run`.
- **Decoded text written to a file and run in the same call.** A decoder (`base64 -d`, `xxd -r`,
  `openssl enc -d` (also with `-out`), `uudecode`, `gunzip`, `zcat`, `gzip|bzip2|xz -d`, `python -c` with a decoder in
  it; not `tr`, `rev` or `printf`) in a text where a redirect or `tee` writes a file at or after it,
  followed by any command that is not a data program (`base64 -d <<< … > x; sh x`,
  `… | base64 -d > x; . ./x`, `gunzip -c f.gz > x; sh x`). A noisy rule: `gunzip -c a.gz > a; make`
  is blocked too. Same detail, `decoded text is run`.
- **Decoded text held in a variable.** A decoder in a `$( )` or backtick that is an assignment value
  (`X=$(base64 -d <<< …); eval "$X"`, `…; $X`), whatever comes next.
- **An `aws ssm` / `aws ecs` operation from an expansion.** `aws ssm "$_" --target i-0`,
  `aws ssm "$(cat f)" …`, `aws ecs $A`: the operation (or a flag name) is not literal, and may be
  `start-session` / `execute-command`. The value of a known value-taking flag (`--cluster $C`,
  `--target $T`, `--region`, `--profile`, `--query`, …) is fine; the word after any other flag may be
  a positional, so `aws ssm --no-paginate $OP` is blocked.
- **A marker in an assigned value.** A standalone, prefix, `export`, `declare`, `local`, `readonly`,
  `typeset` or `env` assignment whose value holds a marker word (`X=ecs_connect; $X ap`,
  `export S=start-session`, `a=execute-command; aws ecs $a`).
- Text with a look-alike character (above) that the old exemption would have passed: `grep x f；ecs_connect`
  is one word to the shell and was never a command, but it is now blocked.

Two shapes the old rule blocked are allowed now: `git commit -m "ecs_connect" && git push` and
``echo `date` ecs_connect``. A marker in any word that is not data stays blocked (`cargo run -- ecs_connect`,
`vim docs/ecs_connect.md`, `awk '…ecs_connect…'`, `find -name ecs_connect -exec …`).

If a command that only mentions a marker is blocked anyway, write the text into a file with an
editor tool (`Write`, `Edit`) and not through Bash, or split the mention across calls
(`git commit -F msg.txt`).

**Mentions that are still blocked, on purpose:**

- `git commit -m "$(cat <<'EOF' … ecs_connect … EOF)"` and the same shape for `gh pr create --body "$(cat <<'EOF' …)"`:
  the here-doc is inside a command substitution. Write the message to a file with an editor tool and run
  `git commit -F msg.txt` / `gh pr create --body-file msg.txt`, or split the mention.
- A marker inside `sh -c`, `bash <<<`, `eval`, `xargs`, a script path, an interpreter string or a function body.
- A file named `ecs_connect.md` given to a program that is not a data program (`vim docs/ecs_connect.md`).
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
- A script file whose *contents* call `ecs_connect` (`bash ./x.sh`) isn't read.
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
