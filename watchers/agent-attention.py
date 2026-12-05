"""Two jobs for the agent windows, done from inside kitty where they are cheap.

**Drop an agent's attention as soon as you actually look at it.** The hooks in
``hooks/`` raise ``agent_attention`` when an agent blocks or finishes while you
are elsewhere, and until now nothing lowered it again: the pickers *hide*
attention for the window you have focused, but the user var stayed set, so the
tab bar's count came straight back the moment you looked away. Focus is the
signal: a watcher hears about it directly, so the count drops on the keystroke
that takes you there rather than on a poll.

**Publish the agent roster**, so the shell never has to poll ``ls``, which costs
kitty ~20 ms of its main thread a time (it scans all of /proc). Everything an
agent row shows lives in kitty's memory already, and every change to it comes
through here as an event: user vars, titles, focus, windows closing. So each one
schedules a rewrite of

    $XDG_RUNTIME_DIR/kitty-agents/<kitty pid>.json

coalesced to one write per ~50 ms, atomic (temp file, then rename), and skipped
when nothing in it changed. The format is in kitty-sessions/PLAN.md. The file
is written as soon as this module loads, and kitty's own atexit worker removes
it when kitty exits, a crash included.

Wired up by ``watcher watchers/agent-attention.py`` in kitty.conf. kitty loads a
watcher module once and applies it to windows created *after* it is set, so a
change here takes a kitty restart to arrive.
"""

import json
import os
import time

ATTENTION_VARS = ("agent_attention", "agent_attention_source", "agent_attention_at")

# --- attention -----------------------------------------------------------------


def on_focus_change(boss, window, data):
    """Focusing a window is as good as saying you have read it."""
    if _is_agent(window):
        _schedule(boss)
    if not data.get("focused"):
        return
    if window.user_vars.get("agent_attention") != "1":
        return
    # The status is left alone: what the agent is doing is still true, and the
    # overview colours its dot by it. Only the "wants you" flag is spent.
    for key in ATTENTION_VARS:
        window.set_user_var(key, None)


# --- the roster ------------------------------------------------------------------

ROSTER_DIR = os.path.join(os.environ.get("XDG_RUNTIME_DIR", ""), "kitty-agents")
ROSTER_VERSION = 1
COALESCE_SECONDS = 0.05
# The same order collect_agents sorts by, after attention.
STATUS_ORDER = ("blocked", "error", "waiting", "done", "working", "starting", "running", "idle")

_pending = False
_last_agents = None
_cleanup_registered = False


def _clean(value):
    return str(value or "").replace("\t", " ").replace("\n", " ").strip()


def _is_agent(window):
    """Whether a window is, or may just have stopped being, on the roster."""
    user_vars = window.user_vars
    return bool(
        user_vars.get("agent_status")
        or user_vars.get("agent_name")
        or user_vars.get("agent_spawned_by")
        or user_vars.get("agent_attention") == "1"
    )


def _roster(boss):
    """What collect_agents makes of `ls`, built from kitty's objects directly.

    Field for field what `ls` reports, minus the foreground-process scan that
    makes `ls` expensive: nothing here reads /proc except each agent window's
    own cwd, one readlink.
    """
    from kitty.fast_data_types import current_focused_os_window_id

    focused_os_window = current_focused_os_window_id()
    agents = []
    for os_window_id, tab_manager in boss.os_window_map.items():
        os_focused = os_window_id == focused_os_window
        active_tab = tab_manager.active_tab
        for tab in tab_manager:
            tab_focused = tab is active_tab and os_focused
            tab_title = _clean(tab.name or tab.title) or f"tab {tab.id}"
            active_window = tab.active_window
            for window in tab:
                user_vars = window.user_vars
                status = _clean(user_vars.get("agent_status"))
                agent = _clean(user_vars.get("agent_name"))
                spawned = bool(user_vars.get("agent_spawned_by"))
                is_focused = os_focused and tab_focused and window is active_window
                has_attention = user_vars.get("agent_attention") == "1" and not is_focused
                if not has_attention and not (status or agent or spawned):
                    continue
                if not status:
                    status = "waiting" if has_attention else "running"
                child = window.child
                agents.append(
                    {
                        "window_id": window.id,
                        "session": _clean(
                            user_vars.get("kitty_zoxide_session")
                            or getattr(window, "created_in_session_name", "")
                        ),
                        "agent": agent or "agent",
                        "status": status,
                        "has_attention": has_attention,
                        "title": tab_title,
                        "cwd": _clean(child.current_cwd or child.cwd),
                        "status_at": _clean(
                            user_vars.get("agent_status_at") or user_vars.get("agent_attention_at")
                        ),
                        "is_focused": is_focused,
                    }
                )

    def sort_key(a):
        rank = STATUS_ORDER.index(a["status"]) if a["status"] in STATUS_ORDER else len(STATUS_ORDER)
        return (0 if a["has_attention"] else 1, rank, a["title"])

    agents.sort(key=sort_key)
    return agents


def _publish(boss):
    global _last_agents, _cleanup_registered
    if not os.environ.get("XDG_RUNTIME_DIR"):
        return
    agents = _roster(boss)
    if agents == _last_agents:
        return
    pid = os.getpid()
    path = os.path.join(ROSTER_DIR, f"{pid}.json")
    document = {
        "version": ROSTER_VERSION,
        "pid": pid,
        "listen_on": getattr(boss, "listening_on", "") or "",
        "updated_at": time.time(),
        "agents": agents,
    }
    os.makedirs(ROSTER_DIR, mode=0o700, exist_ok=True)
    temp = f"{path}.tmp"
    with open(temp, "w", encoding="utf-8") as f:
        json.dump(document, f)
    os.replace(temp, path)
    _last_agents = agents
    if not _cleanup_registered:
        # Run by kitty's `kitten __atexit__` worker when kitty's end of its pipe
        # closes, so it happens on a crash too.
        boss.atexit.unlink(path)
        _cleanup_registered = True


def _flush(boss):
    global _pending
    _pending = False
    try:
        _publish(boss)
    except Exception:
        import traceback

        from kitty.utils import log_error

        log_error("agent-attention: publishing the roster failed\n" + traceback.format_exc())


def _schedule(boss):
    """One write for a burst of events: the hooks set several vars at once."""
    global _pending
    if _pending:
        return
    _pending = True
    from kitty.fast_data_types import add_timer

    add_timer(lambda _timer_id: _flush(boss), COALESCE_SECONDS, False)


def on_load(boss, data):
    # Loaded with the first window, before it is in a tab: let it settle.
    _schedule(boss)


def on_set_user_var(boss, window, data):
    key = data.get("key") or ""
    if key.startswith("agent_") or key == "kitty_zoxide_session":
        _schedule(boss)


def on_close(boss, window, data):
    if _is_agent(window):
        _schedule(boss)


def on_title_change(boss, window, data):
    # An agent row shows its tab's title, which is the active window's: a
    # title change anywhere in a tab holding an agent can change a row.
    tabref = getattr(window, "tabref", None)
    tab = tabref() if tabref is not None else None
    windows = list(tab) if tab is not None else [window]
    if any(_is_agent(w) for w in windows):
        _schedule(boss)
