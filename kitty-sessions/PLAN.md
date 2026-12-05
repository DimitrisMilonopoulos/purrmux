# kitty-sessions: porting session-management/ to Rust

Written 2026-12-05 from a read of `session-management/*.py` (5,239 lines), their
callers, and the Ignis services that load them. The Python stays the
behavioural spec until each subcommand is switched over.

## Status (2026-12-05)

Steps 1–5 are done. `agent-tui.py` was deleted instead of ported (decision 2). Every ported subcommand
matches the Python on exit code, stdout, stderr and every `kitten`/`kitty`/
`fzf` call it makes. The parity harness logs mutating calls through a shim
instead of running them; reads go to the live instance.

| Subcommand | Parity cases | Notes |
|---|---|---|
| `agent` | 29/29 | Plus a live spawn → send → screen → close of a `cat` tab this work opened |
| `cycle` | 22/22 | |
| `tool-tab` | 11/11 | |
| `attention` | 10/10 | fzf argv, stdin and env compared |
| `tabs` | 11/11 | Including the `--toggle-transform` callback |
| `overview` | 17/17 | Also the ticker's POSTs to `fzf --listen` |
| `sessions` | 37/37 | Session files and the log compared byte for byte in a temp `XDG_DATA_HOME` |
| `mcp` | 76/76 replies | One piped session: every tool, the guards, bad arguments, unknown tool/method, parse errors, notifications, a wait in flight at EOF; with `--to ADDR`, `--to auto` and without `KITTY_WINDOW_ID` |

The only diffs that show up between runs are clocks: an agent's age or
`agent_status_at` ticking a second between the two processes' reads.
Release build: 1.3 MB, `serde_json` and `lexopt` only. `cargo clippy` clean.

**Switched on 2026-12-05.** `bin/kitty-run` maps the ported script names to
subcommands, so every binding in `keybinds.conf` runs Rust without changing;
`bin/kitty-agent` (CLI and the `kitty-agents` MCP server) and `bin/quake`'s
session picker run it too. All three fall back to the Python when
`~/.local/bin/kitty-sessions` is missing, or with `KITTY_SESSIONS_PY=1` set.
The trial entry `kitty-agents-rs` is gone, since `kitty-agents` is now Rust.

Still Python: `agents.py` and `kitty-zoxide-sessions.py` as libraries Ignis
imports (until the Rust shell), `tab_bar*` and `watchers/`.

## Agent roster file (kitty → shell push)

Agreed with the ignis-shell side on 2026-12-05, so the shell never polls `ls`.
Written by `watchers/agent-attention.py` inside kitty.

**Path:** `$XDG_RUNTIME_DIR/kitty-agents/<kitty pid>.json`, one per kitty
instance. The directory is created `0700`. Writes are atomic: `<pid>.json.tmp`
in the same directory, then a rename, so a watcher should ignore `*.tmp`. No
file when kitty's environment has no `XDG_RUNTIME_DIR`.

**Content:**

```json
{"version": 1, "pid": 12168, "listen_on": "unix:@kitty-12168", "updated_at": 1796498647.49,
 "agents": [{"window_id": 2, "session": "quoting", "agent": "claude", "status": "blocked",
             "has_attention": true, "title": "…", "cwd": "/home/dim/Dryft/quoting",
             "status_at": "1796480000", "is_focused": false}]}
```

- `agents` is exactly what `collect_agents` returns for a live `ls`, field
  for field and in its order (attention first, then `blocked`, `error`,
  `waiting`, `done`, `working`, `starting`, `running`, `idle`, then title).
  Verified against `ls` on the live instance.
- `title` is the **tab** title (`tab.name or tab.title`), as in `collect_agents`.
- `session` is `""` when there is none. `status_at` is the raw user var, a
  string, `""` when unset.
- `cwd` is read when the file is written (one readlink); no branch: the shell
  computes it.
- `listen_on` is kitty's own control address, `""` if it has none.
- `updated_at` is when the roster last **changed**: the file is rewritten only
  when `agents` differs. It is not a heartbeat, so an old value isn't stale.

**When it is written:** once when the watcher loads (the first window of the
instance), then ~50 ms (one kitty timer) after any burst of:
`on_set_user_var` for `agent_*` and `kitty_zoxide_session` (which covers
`launch --var` and `kitten @ set-user-vars`: both go through
`Window.set_user_var`), `on_close` of an agent window, `on_title_change`
in a tab holding an agent, `on_focus_change` of an agent window.

**Not covered** (kitty fires no watcher event): a tab renamed with
`set-tab-title`, and a cwd change on its own. Either shows up with the next
write.

**Removal:** registered with kitty's `boss.atexit.unlink`, which kitty's
`kitten __atexit__` worker runs when kitty's end of the pipe closes, so on a
crash too. The shell's pidfd check is a second line.

**Activation:** kitty loads a watcher module once and caches it, so this
arrives with the next kitty restart.

## Where this lives

- Branch `rust-sessions`, worktree `~/.config/kitty-rust`. `~/.config/kitty`
  is the live config and the published purrmux repo: nothing lands there, and
  nothing is pushed or merged.
- One crate, `kitty-sessions/`: a library (`kitty_sessions`) and one binary
  (`kitty-sessions`) with a subcommand for each script.

## What the scripts are

| Script | Lines | Shape | Callers today |
|---|---|---|---|
| `agents.py` | 923 | Shared library: rc protocol, `collect_agents`, git branch, spawn | Every agent script below, plus Ignis `services/agents` |
| `agentctl.py` | 505 | CLI: list/spawn/screen/send/focus/close/wait/worktrees | `bin/kitty-agent` |
| `agent_mcp.py` | 557 | MCP server over stdio (JSON-RPC lines, a thread per request) | `bin/kitty-agent mcp`, the **live** `kitty-agents` MCP server in `~/.claude.json` |
| `cycle-session.py` | 233 | Background job: goto next/prev session | `alt+[` `alt+]`, `ctrl+g [` `]` |
| `focus-or-launch-tool-tab.py` | 197 | Background job: focus a tab by title or launch it | Not bound in `keybinds.conf` today |
| `attention-picker.py` | 150 | fzf overlay | `ctrl+g a` |
| `tab-picker.py` | 453 | fzf overlay; fzf calls back into itself (`--toggle-transform`) | `pane-mode w` |
| `agent-overview.py` | 339 | fzf overlay; calls back into itself for `--list`/`--screen`/`--header`; posts reloads to `fzf --listen` | `ctrl+g o` |
| `kitty-zoxide-sessions.py` | 1115 | fzf overlay plus session-file read/write | `ctrl+g k`, `bin/quake sessions`, Ignis `services/sessions` |
| `agent-tui.py` | 767 | Textual app (run by `uv`), for a phone over ssh | Deleted 2026-12-05 |

Every picker draws its UI with **fzf**, not with a TUI library.

## What has to stay byte-compatible

These are read by Python that keeps running inside kitty (`tab_bar/`,
`watchers/agent-attention.py`) or by other tools:

- **Session files** `$XDG_DATA_HOME/kitty-sessions/<name>.kitty-session`:
  rendered from `default.kitty-session` (`@@open-directive@@`,
  `@@session-path@@`, `@@session@@`), `# managed-by: kitty-zoxide-sessions`
  marker, the refresh rule for managed files, and the legacy-template match.
  `tab_bar/session.py` reads the first `cd` line.
- **User vars** stamped by `spawn`: `kitty_zoxide_session`, `agent_spawned_by`,
  `agent_name`, `agent_status=starting`, `agent_status_at`. The hooks write
  the rest (`agent_status`, `agent_attention*`), and the watcher clears them.
- **`kitty-agent` JSON output and the MCP tool schemas.** Other agents parse
  them. A JSON reader only needs key sets and values to match, but the port
  matches `json.dumps` byte for byte anyway (key order, `\uXXXX` escaping,
  `", "`/`": "` separators, float repr). That needs `serde_json`'s
  `preserve_order` feature, and it makes the parity diffs exact.
- **`kitty-zoxide-sessions.log`** in the session dir (format
  `asctime LEVEL message`).

## Library layout

```
src/lib.rs        re-exports
src/rc.rs         protocol client: address discovery, held socket, kitten fallback
src/agents.rs     Agent, collect_agents, group_by_session, status_counts, elapsed,
                  find_window, is_agent_window
src/actions.rs    agent_argv, spawn (and its launch argv), send_prompt, send/focus/close,
                  clear_attention, worktree helpers from agentctl
src/git.rs        branch from HEAD (both the agents.py and the picker variant), worktrees
src/sessions.rs   session dir, list/normalise names, zoxide, template render,
                  ensure_session_file, open sessions from state, picker entries, goto/close
src/fzf.rs        the shared FZF_UI_ARGS and a runner
src/log.rs        Python-logging-format log file
src/py.rs         Python semantics the port leans on: truthiness, str(), splitlines, ljust
src/pyjson.rs     json.dumps byte for byte (ensure_ascii, separators, float repr)
src/main.rs       subcommand dispatch
src/cmd/*.rs      one file per script, plus `debug` (read-only probes)
```

`ls` JSON is handled as `serde_json::Value` with the same defensive checks the
Python does (`isinstance` at every level), not as typed structs. A kitty
release that adds or renames a field shouldn't stop the tab picker working.

### Protocol client: keep the Python's split

- **Native (held Unix socket):** `ls`, `get-text`, and a generic
  `call(cmd, payload)` that Ignis already uses for `get-colors`. These are the
  commands that get polled.
- **`kitten @` subprocess:** everything that turns CLI arguments into a payload
  (`launch`, `send-text`, `send-key`, `set-user-vars`, `focus-window`,
  `close-window`, `close-tab`, `focus-tab`, `action goto_session`). The
  Python does the same, so behaviour can't drift.
- **Address discovery, in the Python's order:** an explicit `--to` address,
  then a non-`fd:` `KITTY_LISTEN_ON`, then `unix:@kitty-$KITTY_PID`. `auto`
  tries `pgrep -x kitty` newest first with a probe. The picker's
  `--main-listen-on auto` uses its own `/proc/net/unix` scan, which skips its
  own pid.
- **`fd:N` inheritance:** a launched helper gets `KITTY_LISTEN_ON=fd:N`. Rust's
  `Command` doesn't close inherited descriptors (only ones std opens itself are
  `CLOEXEC`), so `kitten @` children see fd N as Python's `pass_fds` arranged.
  This gets an explicit check in step 2.

## Subcommands

| Subcommand | Replaces |
|---|---|
| `kitty-sessions agent …` (`list`, `spawn`, `screen`, `send`, `focus`, `close`, `wait`, `worktrees`) | `agentctl.py` |
| `kitty-sessions mcp [--to ADDR]` | `agent_mcp.py` |
| `kitty-sessions cycle [--prev]` | `cycle-session.py` |
| `kitty-sessions tool-tab TOOL [--title] [--global]` | `focus-or-launch-tool-tab.py` |
| `kitty-sessions attention [--ansi] [--attention-only]` | `attention-picker.py` |
| `kitty-sessions tabs [--ansi] [--auto-close] [--scope] [--toggle-transform]` | `tab-picker.py` |
| `kitty-sessions overview [--ansi] [--list\|--screen ID\|--header] …` | `agent-overview.py` |
| `kitty-sessions sessions [-e\|-D\|--delete-all] [--target] [--main-listen-on] …` | `kitty-zoxide-sessions.py` |

Flags keep the Python's names, so switching a binding means changing the
command, not its arguments. argparse's prefix abbreviations (`--auto` for
`--auto-close`) aren't kept; no binding uses them.

## Port order

1. **This plan.**
2. **Library and protocol client**, checked read-only against the live kitty:
   `ls` and `get-text` through the held socket, then through the `kitten`
   fallback and an inherited `fd:N`. `collect_agents` output diffed against
   `agents.collect_agents` on the same `ls` snapshot.
3. **Simple subcommands:** `agent` (read-only verbs first; `spawn`, `send` and
   `close` tried only on windows this work opens itself), `cycle`, `tool-tab`.
   Parity by diffing output against the Python on the same state.
4. **Pickers and sessions:** `attention`, `tabs`, `overview`, `sessions`. The
   fzf input each one builds gets diffed against the Python's (both can print
   it without opening fzf). Session files get rendered into a temp
   `XDG_DATA_HOME` and compared byte for byte.
5. **`mcp`.** `mcp` is checked by piping a recorded JSON-RPC
   session into both servers and diffing the replies, never by pointing the
   live `kitty-agents` entry at it.

Nothing is switched by this work. Each switch is a one-line change to a
binding, `bin/kitty-run`, `bin/kitty-agent` or `bin/quake`, made only after you
approve that one.

## Dependencies

- `serde_json` 1.0.154. Nothing derives, so `serde` itself isn't a direct
  dependency.
- `lexopt` 0.3.2 for flags: zero dependencies, about 1k lines. argparse-style
  subcommands are hand-written on top.
- No HTTP crate: the overview's POST to `fzf --listen` is a few lines over
  `TcpStream`.
- No TUI crate: every picker draws with fzf, and `agent-tui` was deleted.

## Decisions (answered 2026-12-05)

1. **Switching:** `bin/kitty-run` runs `kitty-sessions <sub>` in place of the
   script for a name, so `keybinds.conf` doesn't change. The binary lives in
   `~/.local/bin`. Each name is still switched only when you approve it.
2. **agent-tui:** deleted, not ported. With the Rust shell linking the
   library, nothing else will import `agents.py`.
3. **Mutating commands** keep going through `kitten @`. Native payloads would
   be a separate change.
4. **MCP:** a trial first. `kitty-agents-rs` (`~/.local/bin/kitty-sessions
   mcp`) is registered alongside `kitty-agents`; new Claude sessions see both.
   When the trial is clean: point `bin/kitty-agent mcp` at the binary, then
   `claude mcp remove kitty-agents-rs -s user`.
5. **Template:** stays at `session-management/default.kitty-session`.

## Known Python quirks, kept on purpose

These are the spec, so the port reproduces them. Each is noted where it lives:

- Two `git_branch` variants: `agents.py` walks up the parents and returns `""`;
  the picker looks only at `<path>/.git` and returns `None` (shown as no
  branch).
- Two `normalize_session_name` variants differ on a dotted name:
  `os.path.basename` + `rsplit('.', 1)` vs `Path.stem`. They agree except for a
  leading-dot name like `.config`, where `Path('.config').stem` is `.config`
  but `rsplit` gives `""`. `cycle-session` and `tab-picker` use the `rsplit`
  one, the zoxide picker the `Path` one.
- `tab-picker` and `kitty-zoxide-sessions` close the launcher window with
  `kitty @` (not `kitten @`) at exit.
- `agentctl` prints `kitty-agent:` as its error prefix, because that's the name
  it is run under.
- `spawn_agent`'s `target` accepts any string. Python only special-cases
  `window` and `tab`/`auto`; anything else (`"bogus"`) falls through to the
  OS-window branch, which still joins a sibling. `Target::Other` keeps that.
- `agent_mcp` reports a crashed tool as `"{type}: {message}"` text. The port
  reproduces the messages a model can provoke with bad arguments
  (`KeyError: 'window_id'`, `ValueError: invalid literal for int() …`,
  `AttributeError: 'list' object has no attribute 'get'`, Python 3.14's
  unhashable-key wording), so the replies match.
- argparse on Python 3.14 may colour `--help` on a tty; the port prints it
  plain. Piped output is identical.

## Known differences, not worth reproducing

- `--help` and usage text. Errors use argparse's wording (strays collected
  into one `unrecognized arguments:` line after the required check, `.py`
  prog names where argparse defaults to them), but `--help` prints only the
  usage line, usage lines don't re-wrap to `COLUMNS`, and `kitty-agent`'s
  subcommand errors show the top-level usage, not e.g. `kitty-agent screen`'s.
  Exact parity needs argparse's HelpFormatter ported. No binding reaches it.

- The protocol header's `version` is a constant `0.42.0`; the Python asks
  `kitten --version` on every run (~40 ms). kitty only uses the field to refuse
  clients newer than itself, so nothing visible changes. Most invocations now
  take ~32 ms against Python's ~180–215 ms.

- `kitty-sessions mcp --to` with no value prints a one-line error and exits 1.
  Python dies with an `IndexError` traceback (also exit 1).
- `wait_for_agent` with `timeout_seconds: "nan"` waits 600 s in the port and
  forever in Python (`min(nan, 600)` is `nan`).
- A line of invalid UTF-8 on the MCP's stdin ends the Rust server cleanly;
  Python dies with a `UnicodeDecodeError`.
