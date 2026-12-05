//! `kitty-sessions cycle [--prev]`: cycle-session.py. Go to the next (or
//! previous) open session that has a session file, in tab order.

use std::ffi::OsString;

use kitty_sessions::py::{dicts, os_windows, truthy};
use kitty_sessions::rc::exit_code;
use kitty_sessions::{Kitty, py, sessions};
use serde_json::Value as Json;

use super::*;

const PROG: &str = "cycle-session";
const USAGE: &str = "usage: cycle-session [-h] [--prev]";

fn emit(message: &str) {
    eprintln!("{message}");
}

/// Session name → its tabs, in the order `ls` lists them.
fn collect_sessions(state: &Json, known: &std::collections::HashSet<String>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for os_window in os_windows(state) {
        for tab in dicts(os_window, "tabs") {
            let name = sessions::tab_session_known(tab, known);
            if name.is_empty() || py::as_int(tab.get("id")).is_none() {
                continue;
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// The session of the first focused tab, "" if it has none.
fn current_session(state: &Json, known: &std::collections::HashSet<String>) -> String {
    os_windows(state)
        .flat_map(|os_window| dicts(os_window, "tabs"))
        .find(|tab| truthy(tab.get("is_focused")))
        .map(|tab| sessions::tab_session_known(tab, known))
        .unwrap_or_default()
}

pub fn main(args: Vec<OsString>) -> i32 {
    let mut prev = false;
    let mut extras = Extras::default();
    let mut p = parser(args);
    loop {
        match p.next() {
            Ok(Some(Long("prev"))) => prev = true,
            Ok(Some(Short('h') | Long("help"))) => {
                println!("{USAGE}");
                return 0;
            }
            Ok(Some(other)) => {
                let s = stray(&other);
                extras.add(&mut p, s);
            }
            Ok(None) => break,
            Err(e) => return usage_error(PROG, USAGE, e),
        }
    }
    if let Some(message) = extras.message() {
        return usage_error(PROG, USAGE, message);
    }

    let kitty = Kitty::new(PROG);
    let Ok(state) = kitty.try_state(&[]) else {
        emit("cycle-session: failed to query kitty state");
        return 1;
    };

    let dir = sessions::session_dir();
    let files = sessions::list_session_files(&dir);
    let paths = sessions::zoxide_paths(&sessions::zoxide_lenient());
    let known = sessions::known_names(&files, &paths);
    let open = collect_sessions(&state, &known);
    if open.is_empty() {
        emit("cycle-session: no sessions found");
        return 1;
    }

    let names: Vec<&String> = open
        .iter()
        .filter(|name| sessions::session_file(&dir, name).exists())
        .collect();
    if names.len() < 2 {
        return 0;
    }

    let current = current_session(&state, &known);
    let next = match names.iter().position(|n| **n == current) {
        Some(index) => {
            let len = names.len() as isize;
            let step: isize = if prev { -1 } else { 1 };
            names[(index as isize + step).rem_euclid(len) as usize]
        }
        None if prev => names[names.len() - 1],
        None => names[0],
    };

    let file = sessions::session_file(&dir, next);
    if !file.exists() {
        emit(&format!("cycle-session: no session file for '{next}'"));
        return 1;
    }
    let Some(out) = sessions::goto_session(&kitty, &file) else {
        return 1;
    };
    let code = exit_code(&out);
    if code != 0 {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let err = if err.is_empty() {
            format!("failed to go to session '{}'", sessions::stem(&file))
        } else {
            err
        };
        emit(&format!("cycle-session: {err}"));
    }
    code
}
