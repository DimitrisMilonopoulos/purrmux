//! Which windows are agents, and what they are doing.
//!
//! Agents report into kitty user vars from the hooks in `hooks/`:
//! `agent_status` (working/blocked/done/idle/error), `agent_name`,
//! `agent_status_at`, and the `agent_attention*` trio. Session, title and cwd
//! come straight off `ls`; the branch is read from the repo's HEAD.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::git;
use crate::py::{self, clean_text, dicts, os_windows, truthy};

/// Statuses coloured to match the tab bar's dots, as SGR codes.
pub fn status_color(status: &str) -> &'static str {
    match status {
        "blocked" | "error" => "1;31",
        "waiting" | "working" => "1;33",
        "done" => "1;34",
        _ => "2;37",
    }
}

/// Where an agent lands once the ones waiting for you are out of the way.
pub const STATUS_ORDER: [&str; 8] = [
    "blocked", "error", "waiting", "done", "working", "starting", "running", "idle",
];

pub fn status_dot(status: &str) -> &'static str {
    if status == "idle" { "○" } else { "●" }
}

/// Stamped on every window spawn opens: the window that asked, or "cli".
pub const SPAWN_VAR: &str = "agent_spawned_by";
pub const SESSION_VAR: &str = "kitty_zoxide_session";
pub const ATTENTION_VARS: [&str; 3] =
    ["agent_attention", "agent_attention_source", "agent_attention_at"];

/// One agent window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub window_id: i64,
    pub session: String,
    pub agent: String,
    pub status: String,
    pub has_attention: bool,
    pub title: String,
    pub cwd: String,
    pub status_at: String,
    pub is_focused: bool,
}

impl Agent {
    pub fn branch(&self) -> String {
        git::branch_for_cwd(&self.cwd)
    }

    pub fn age(&self) -> String {
        elapsed(&self.status_at)
    }

    pub fn dot(&self) -> &'static str {
        status_dot(&self.status)
    }

    pub fn status_color(&self) -> &'static str {
        status_color(&self.status)
    }

    fn rank(&self) -> usize {
        STATUS_ORDER
            .iter()
            .position(|s| *s == self.status)
            .unwrap_or(STATUS_ORDER.len())
    }

    /// `(attention first, status rank, title)`.
    pub fn sort_key(&self) -> (u8, usize, &str) {
        (u8::from(!self.has_attention), self.rank(), &self.title)
    }
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Compact age of a unix timestamp: 42s, 14m, 3h, 2d. `""` if it isn't one.
pub fn elapsed(timestamp: &str) -> String {
    elapsed_at(timestamp, now_secs())
}

pub fn elapsed_at(timestamp: &str, now: i64) -> String {
    let Ok(then) = timestamp.trim().parse::<i64>() else {
        return String::new();
    };
    if then <= 0 {
        return String::new();
    }
    let seconds = (now - then).max(0);
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86400)
    }
}

/// `"\x1b[CODEm…\x1b[0m"`, or the text alone.
pub fn color(text: &str, code: &str, ansi: bool) -> String {
    if ansi {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Every agent window kitty knows about, the ones wanting you first.
///
/// An agent is a window that reported a status or a name, or that spawn
/// opened. `attention_only` keeps it to the windows actually waiting for you.
pub fn collect_agents(state: &Value, attention_only: bool) -> Vec<Agent> {
    let mut agents = Vec::new();

    for os_window in os_windows(state) {
        let os_focused = truthy(os_window.get("is_focused"));
        for tab in dicts(os_window, "tabs") {
            let tab_focused = truthy(tab.get("is_focused"));
            let mut tab_title = clean_text(tab.get("title"));
            if tab_title.is_empty() {
                let id = tab.get("id").map_or("?".to_string(), py::py_str);
                tab_title = format!("tab {id}");
            }

            for window in dicts(tab, "windows") {
                let Some(user_vars) = py::as_object(window.get("user_vars")) else {
                    continue;
                };

                let mut status = clean_text(user_vars.get("agent_status"));
                let agent = clean_text(user_vars.get("agent_name"));
                // A window spawn started has run no hook yet; it is still an
                // agent, and listing it is how its parent finds it again.
                let spawned = truthy(user_vars.get(SPAWN_VAR));
                let is_focused = os_focused && tab_focused && truthy(window.get("is_focused"));
                // Attention is never claimed by the window you are looking at.
                let has_attention = user_vars.get("agent_attention").and_then(Value::as_str)
                    == Some("1")
                    && !is_focused;

                if !has_attention
                    && (attention_only || !(!status.is_empty() || !agent.is_empty() || spawned))
                {
                    continue;
                }
                let Some(window_id) = py::as_int(window.get("id")) else {
                    continue;
                };

                if status.is_empty() {
                    status = if has_attention { "waiting" } else { "running" }.into();
                }

                let session = clean_text(py::or_chain(&[
                    user_vars.get(SESSION_VAR),
                    window.get("session_name"),
                    tab.get("session_name"),
                ]));
                let status_at = clean_text(py::or_chain(&[
                    user_vars.get("agent_status_at"),
                    user_vars.get("agent_attention_at"),
                ]));

                agents.push(Agent {
                    window_id,
                    session,
                    agent: if agent.is_empty() { "agent".into() } else { agent },
                    status,
                    has_attention,
                    title: tab_title.clone(),
                    cwd: clean_text(window.get("cwd")),
                    status_at,
                    is_focused,
                });
            }
        }
    }

    agents.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    agents
}

/// Agents bucketed per session, the session wanting you most first.
pub fn group_by_session(agents: &[Agent]) -> Vec<(String, Vec<Agent>)> {
    let mut groups: Vec<(String, Vec<Agent>)> = Vec::new();
    for agent in agents {
        match groups.iter_mut().find(|(name, _)| *name == agent.session) {
            Some((_, members)) => members.push(agent.clone()),
            None => groups.push((agent.session.clone(), vec![agent.clone()])),
        }
    }
    groups.sort_by(|(a_name, a), (b_name, b)| {
        let a_min = a.iter().map(Agent::sort_key).min();
        let b_min = b.iter().map(Agent::sort_key).min();
        (a_min, a_name).cmp(&(b_min, b_name))
    });
    groups
}

/// "1 blocked · 2 working", for a header line.
pub fn status_counts(agents: &[Agent]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for agent in agents {
        *counts.entry(agent.status.as_str()).or_default() += 1;
    }
    let mut order: Vec<&str> = STATUS_ORDER
        .iter()
        .copied()
        .filter(|s| counts.contains_key(s))
        .collect();
    // BTreeMap keys are already sorted, which is `sorted(...)` for the rest.
    order.extend(counts.keys().copied().filter(|s| !STATUS_ORDER.contains(s)));
    order
        .iter()
        .map(|s| format!("{} {s}", counts[s]))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Windows to drop attention on: the one you are looking at, if it carries
/// `agent_attention`. (The watcher does this on focus inside kitty; this is
/// for windows a reader finds that way regardless, e.g. from before the
/// watcher was loaded.)
pub fn attention_to_clear(state: &Value) -> Vec<i64> {
    let mut ids = Vec::new();
    for os_window in os_windows(state).filter(|o| truthy(o.get("is_focused"))) {
        for tab in dicts(os_window, "tabs").filter(|t| truthy(t.get("is_focused"))) {
            for window in dicts(tab, "windows").filter(|w| truthy(w.get("is_focused"))) {
                let flagged = py::as_object(window.get("user_vars"))
                    .and_then(|vars| vars.get("agent_attention"))
                    .and_then(Value::as_str)
                    == Some("1");
                if flagged && let Some(id) = py::as_int(window.get("id")) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Whether a window from `ls` is an agent's: the guard everything that acts
/// goes through.
pub fn is_agent_window(window: &Map<String, Value>) -> bool {
    let Some(user_vars) = py::as_object(window.get("user_vars")) else {
        return false;
    };
    truthy(user_vars.get("agent_name"))
        || truthy(user_vars.get("agent_status"))
        || truthy(user_vars.get(SPAWN_VAR))
}

/// One window out of an `ls` tree, by id.
pub fn find_window(state: &Value, window_id: i64) -> Option<&Map<String, Value>> {
    os_windows(state)
        .flat_map(|os_window| dicts(os_window, "tabs"))
        .flat_map(|tab| dicts(tab, "windows"))
        .find(|window| py::as_int(window.get("id")) == Some(window_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state() -> Value {
        json!([{
            "is_focused": true,
            "tabs": [{
                "id": 1, "title": "one", "is_focused": true,
                "windows": [
                    {"id": 10, "is_focused": true, "cwd": "/",
                     "user_vars": {"agent_status": "working", "agent_name": "claude",
                                   "kitty_zoxide_session": "a"}},
                    {"id": 11, "user_vars": {"agent_attention": "1"}},
                    {"id": 12, "user_vars": {}},
                ]
            }, {
                "id": 2, "title": "",
                "windows": [
                    {"id": 20, "session_name": "b",
                     "user_vars": {"agent_status": "blocked", "agent_spawned_by": "cli"}},
                ]
            }]
        }])
    }

    #[test]
    fn collects_and_sorts() {
        let agents = collect_agents(&state(), false);
        let ids: Vec<i64> = agents.iter().map(|a| a.window_id).collect();
        assert_eq!(ids, vec![11, 20, 10]);
        assert_eq!(agents[0].status, "waiting");
        assert_eq!(agents[0].agent, "agent");
        assert_eq!(agents[1].title, "tab 2");
        assert_eq!(agents[1].session, "b");
        assert_eq!(agents[2].session, "a");
    }

    #[test]
    fn attention_only() {
        let agents = collect_agents(&state(), true);
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].window_id, 11);
    }

    #[test]
    fn counts() {
        let agents = collect_agents(&state(), false);
        assert_eq!(status_counts(&agents), "1 blocked · 1 waiting · 1 working");
    }

    #[test]
    fn ages() {
        assert_eq!(elapsed_at("100", 142), "42s");
        assert_eq!(elapsed_at("0", 142), "");
        assert_eq!(elapsed_at("x", 142), "");
        assert_eq!(elapsed_at("0", 1), "");
        assert_eq!(elapsed_at("1", 1 + 3 * 86400), "3d");
    }
}
