//! `kitty-sessions debug …`: read-only probes used to check parity against
//! the Python. Not a replacement for any script.
//!
//!   debug state [--kitten] [--to ADDR]   the `ls` tree, native or via kitten
//!   debug agents [--to ADDR]             collect_agents as JSON
//!   debug screen ID [--to ADDR] [--ansi] [--all]
//!   debug rc CMD [JSON] [--to ADDR]      one native call, its data printed
//!   debug sessions [--ansi]              the session picker's entries

use std::ffi::OsString;

use kitty_sessions::{Kitty, collect_agents, sessions};
use serde_json::json;

use super::*;

pub fn main(args: Vec<OsString>) -> i32 {
    let mut p = parser(args);
    let mut positional: Vec<String> = Vec::new();
    let mut to = String::new();
    let mut state_file = String::new();
    let (mut kitten, mut ansi, mut all) = (false, false, false);
    loop {
        match p.next() {
            Ok(Some(Long("to"))) => match string(&mut p) {
                Ok(v) => to = v,
                Err(e) => return usage_error("debug", "", e),
            },
            Ok(Some(Long("state"))) => match string(&mut p) {
                Ok(v) => state_file = v,
                Err(e) => return usage_error("debug", "", e),
            },
            Ok(Some(Long("kitten"))) => kitten = true,
            Ok(Some(Long("ansi"))) => ansi = true,
            Ok(Some(Long("all"))) => all = true,
            Ok(Some(Value(v))) => positional.push(v.to_string_lossy().into_owned()),
            Ok(Some(other)) => return usage_error("debug", "", other.unexpected()),
            Ok(None) => break,
            Err(e) => return usage_error("debug", "", e),
        }
    }
    let kitty = if to.is_empty() {
        Kitty::new("debug")
    } else {
        Kitty::with_address("debug", &to)
    };
    // A saved `ls` snapshot instead of asking kitty, so two implementations
    // can be compared on exactly the same tree.
    let snapshot = |kitty: &Kitty| -> serde_json::Value {
        if state_file.is_empty() {
            kitty.state().unwrap_or(serde_json::Value::Null)
        } else {
            std::fs::read_to_string(&state_file)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(serde_json::Value::Null)
        }
    };
    let what = positional.first().map(String::as_str).unwrap_or("");
    match what {
        "state" => {
            let state = if kitten {
                kitty.state_via_kitten(&[])
            } else {
                match kitty.rc("ls", json!({})) {
                    Some(serde_json::Value::String(text)) => serde_json::from_str(&text).ok(),
                    _ => {
                        eprintln!("debug: native ls did not answer");
                        None
                    }
                }
            };
            match state {
                Some(state) => {
                    println!("{}", serde_json::to_string_pretty(&state).unwrap());
                    0
                }
                None => 1,
            }
        }
        "agents" => {
            let state = snapshot(&kitty);
            let agents: Vec<serde_json::Value> = collect_agents(&state, false)
                .iter()
                .map(|a| {
                    json!({
                        "window_id": a.window_id, "session": a.session, "agent": a.agent,
                        "status": a.status, "has_attention": a.has_attention, "title": a.title,
                        "cwd": a.cwd, "status_at": a.status_at, "is_focused": a.is_focused,
                        "branch": a.branch(), "age": a.age(),
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&agents).unwrap());
            0
        }
        "groups" => {
            let state = snapshot(&kitty);
            let all = collect_agents(&state, false);
            println!("counts: {}", kitty_sessions::status_counts(&all));
            let groups: Vec<(String, Vec<i64>)> = kitty_sessions::group_by_session(&all)
                .into_iter()
                .map(|(s, g)| (s, g.iter().map(|a| a.window_id).collect()))
                .collect();
            println!("groups: {groups:?}");
            let attention: Vec<i64> =
                collect_agents(&state, true).iter().map(|a| a.window_id).collect();
            println!("attention-only: {attention:?}");
            0
        }
        "spawn-args" => {
            // The `kitten @ launch` argv spawn would run, from a snapshot and
            // a JSON request: {program, cwd, session, title, prompt, target,
            // parent, focus, now}.
            let state = snapshot(&kitty);
            let req: serde_json::Value = positional
                .get(1)
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(json!({}));
            let s = |k: &str| req.get(k).and_then(|v| v.as_str()).map(str::to_string);
            let program = s("program").unwrap_or_else(|| "claude".into());
            let (cwd, session) = (s("cwd").unwrap_or_default(), s("session").unwrap_or_default());
            let (title, prompt) = (s("title"), s("prompt"));
            let target = kitty_sessions::actions::Target::from_any(&s("target").unwrap_or("auto".into()));
            let request = kitty_sessions::actions::SpawnRequest {
                program: &program,
                cwd: &cwd,
                session: &session,
                title: title.as_deref(),
                prompt: prompt.as_deref(),
                target,
                parent_window_id: req.get("parent").and_then(|v| v.as_i64()),
                focus: req.get("focus").and_then(|v| v.as_bool()).unwrap_or(false),
            };
            let (argv, leftover) = kitty_sessions::actions::agent_argv(&program, prompt.as_deref());
            let now = req.get("now").and_then(|v| v.as_i64()).unwrap_or(0);
            let args = kitty_sessions::actions::spawn_args(&state, &request, &argv, now);
            println!("{}", json!({"args": args, "leftover": leftover}));
            0
        }
        "screen" => {
            let Some(id) = positional.get(1).and_then(|s| s.parse().ok()) else {
                return usage_error("debug", "debug screen ID", "missing window id");
            };
            match kitty.screen_text(id, ansi, if all { "all" } else { "screen" }) {
                Some(text) => {
                    print!("{text}");
                    0
                }
                None => 1,
            }
        }
        "rc" => {
            let Some(cmd) = positional.get(1) else {
                return usage_error("debug", "debug rc CMD [JSON]", "missing command");
            };
            let payload: serde_json::Value = positional
                .get(2)
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(json!({}));
            match kitty.rc(cmd, payload) {
                Some(serde_json::Value::String(s)) => {
                    print!("{s}");
                    0
                }
                Some(other) => {
                    println!("{other}");
                    0
                }
                None => 1,
            }
        }
        "sessions" => {
            let dir = sessions::session_dir();
            let paths = sessions::zoxide_paths(&sessions::zoxide_lenient());
            let files = sessions::list_session_files(&dir);
            let known = sessions::known_names(&files, &paths);
            let state = snapshot(&kitty);
            let open = sessions::open_sessions_from_state(&state, &known);
            let entries = sessions::build_entries(
                sessions::Labels { ansi },
                &dir,
                &files,
                &paths,
                &open,
            );
            for entry in entries {
                println!("{}\t{}", entry.display_label, entry.selection_key);
            }
            0
        }
        _ => usage_error(
            "debug",
            "usage: kitty-sessions debug state|agents|screen|rc|sessions",
            "unknown probe",
        ),
    }
}
