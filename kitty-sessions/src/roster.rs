//! The agent roster kitty pushes: `$XDG_RUNTIME_DIR/kitty-agents/<pid>.json`,
//! written by `watchers/agent-attention.py` whenever an agent row changes, so
//! a reader never has to poll `ls`. The format is in PLAN.md.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agents::Agent;
use crate::py::{as_int, truthy};

/// The `version` this reads. A file with another is skipped.
pub const ROSTER_VERSION: u64 = 1;

/// One kitty instance's roster.
#[derive(Debug, Clone, PartialEq)]
pub struct Roster {
    pub pid: i32,
    /// That instance's control address, `unix:@kitty-<pid>`; `""` if none.
    pub listen_on: String,
    /// When the roster last changed (not a heartbeat).
    pub updated_at: f64,
    /// In `collect_agents` order.
    pub agents: Vec<Agent>,
}

/// Where the roster files live: `$XDG_RUNTIME_DIR/kitty-agents`. None
/// without `XDG_RUNTIME_DIR`, as the watcher then writes nothing.
pub fn roster_dir() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(runtime).join("kitty-agents"))
}

/// The pid a roster file is named for; None for anything else in the
/// directory, the watcher's `<pid>.json.tmp` included.
pub fn file_pid(path: &Path) -> Option<i32> {
    let name = path.file_name()?.to_str()?;
    let pid = name.strip_suffix(".json")?;
    crate::py::is_digits(pid).then(|| pid.parse().ok()).flatten()
}

fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// A roster file's content, or None when it isn't one this understands: not
/// JSON, another `version`, or a `pid` other than the one in its name
/// (`file_pid`). Agents without a window id are skipped.
pub fn parse_roster(content: &str, file_pid: i32) -> Option<Roster> {
    let doc: Value = serde_json::from_str(content).ok()?;
    if doc.get("version").and_then(Value::as_u64) != Some(ROSTER_VERSION) {
        return None;
    }
    if doc.get("pid").and_then(Value::as_i64)? != i64::from(file_pid) {
        return None;
    }
    let agents = doc
        .get("agents")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|a| {
            Some(Agent {
                window_id: as_int(a.get("window_id"))?,
                session: text(a, "session"),
                agent: text(a, "agent"),
                status: text(a, "status"),
                has_attention: truthy(a.get("has_attention")),
                title: text(a, "title"),
                cwd: text(a, "cwd"),
                status_at: text(a, "status_at"),
                is_focused: truthy(a.get("is_focused")),
            })
        })
        .collect();
    Some(Roster {
        pid: file_pid,
        listen_on: text(&doc, "listen_on"),
        updated_at: doc.get("updated_at").and_then(Value::as_f64).unwrap_or(0.0),
        agents,
    })
}

/// Read and parse one roster file.
pub fn read_roster(path: &Path) -> Option<Roster> {
    parse_roster(&std::fs::read_to_string(path).ok()?, file_pid(path)?)
}

/// Every roster in [`roster_dir`], in no particular order. Files whose kitty
/// has died aren't filtered out here; a reader with a pidfd knows better.
pub fn read_rosters() -> Vec<Roster> {
    let Some(dir) = roster_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter_map(|e| read_roster(&e.path())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{"version": 1, "pid": 42, "listen_on": "unix:@kitty-42", "updated_at": 17.5,
        "agents": [{"window_id": 7, "session": "s", "agent": "claude", "status": "blocked",
                    "has_attention": true, "title": "t", "cwd": "/x", "status_at": "100",
                    "is_focused": false},
                   {"session": "no id"}]}"#;

    #[test]
    fn parses_a_roster() {
        let r = parse_roster(FILE, 42).unwrap();
        assert_eq!((r.pid, r.listen_on.as_str(), r.updated_at), (42, "unix:@kitty-42", 17.5));
        assert_eq!(r.agents.len(), 1);
        let a = &r.agents[0];
        assert_eq!((a.window_id, a.status.as_str(), a.has_attention), (7, "blocked", true));
        assert_eq!(a.status_at, "100");
    }

    #[test]
    fn refuses_a_mismatch() {
        assert!(parse_roster(FILE, 43).is_none());
        assert!(parse_roster(&FILE.replace("\"version\": 1", "\"version\": 2"), 42).is_none());
        assert!(parse_roster("not json", 42).is_none());
    }

    #[test]
    fn names() {
        assert_eq!(file_pid(Path::new("/r/123.json")), Some(123));
        assert_eq!(file_pid(Path::new("/r/123.json.tmp")), None);
        assert_eq!(file_pid(Path::new("/r/x.json")), None);
    }
}
