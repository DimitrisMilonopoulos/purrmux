//! `kitty-sessions tabs`: tab-picker.py. Focus an open kitty pane via fzf,
//! scoped to the current session or every pane, ctrl-w to switch.

use std::collections::HashSet;
use std::ffi::OsString;

use kitty_sessions::py::{dicts, os_windows, truthy};
use kitty_sessions::rc::exit_code;
use kitty_sessions::{Kitty, fzf, py, sessions};
use serde_json::{Map, Value as Json};

use super::*;

const PROG: &str = "tab-picker";
const USAGE: &str =
    "usage: tab-picker [-h] [--ansi] [--auto-close] [--scope {session,all}] [--toggle-transform]";
const PROMPT_SESSION: &str = "session panes > ";
const PROMPT_ALL: &str = "all panes > ";
const SESSION_ENV: &str = "KITTY_TAB_PICKER_SESSION";
const ALL_ENV: &str = "KITTY_TAB_PICKER_ALL";

fn emit_err(message: &str) {
    eprintln!("{message}");
}

struct Pane {
    window_id: i64,
    title: String,
    subtitle: String,
    session: String,
    is_focused: bool,
}

impl Pane {
    fn render(&self, show_session: bool, ansi: bool) -> String {
        let prefix = if self.is_focused { "* " } else { "  " };
        let base = format!("{prefix}{} - {}", self.title, self.subtitle);
        if !show_session {
            return base;
        }
        let label = if self.session.is_empty() { "no session" } else { &self.session };
        let label = if ansi {
            format!("\x1b[2;36m[{label}]\x1b[0m")
        } else {
            format!("[{label}]")
        };
        format!("{base}  {label}")
    }
}

/// `value.strip()` if it is a non-blank string, else "".
fn clean_title(value: Option<&Json>) -> String {
    value
        .and_then(Json::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn build_subtitle(tab: &Map<String, Json>, window: &Map<String, Json>) -> String {
    let mut parts = Vec::new();
    let title = clean_title(tab.get("title"));
    if !title.is_empty() {
        parts.push(title);
    }
    let cwd = clean_title(window.get("cwd"));
    if !cwd.is_empty() {
        parts.push(cwd);
    }
    if parts.is_empty() {
        let id = tab.get("id").map_or("?".to_string(), py::py_str);
        parts.push(format!("tab {id}"));
    }
    parts.join(" | ")
}

/// The windows sharing an overlay group with the picker itself: the pane it
/// was opened over, which is the one that counts as focused.
fn overlay_parent_ids(tab: &Map<String, Json>) -> HashSet<i64> {
    let Some(self_id) = dicts(tab, "windows")
        .find(|w| truthy(w.get("is_self")) && py::as_int(w.get("id")).is_some())
        .and_then(|w| py::as_int(w.get("id")))
    else {
        return HashSet::new();
    };
    for group in dicts(tab, "groups") {
        let Some(ids) = py::as_array(group.get("windows")) else {
            continue;
        };
        if !ids.iter().any(|v| v.as_i64() == Some(self_id)) {
            continue;
        }
        return ids
            .iter()
            .filter_map(Json::as_i64)
            .filter(|id| *id != self_id)
            .collect();
    }
    HashSet::new()
}

fn extract_panes(state: &Json, only: Option<&HashSet<i64>>) -> Vec<Pane> {
    let mut panes = Vec::new();
    for os_window in os_windows(state) {
        for tab in dicts(os_window, "tabs") {
            let tab_id = py::as_int(tab.get("id"));
            if let Some(only) = only
                && !tab_id.is_some_and(|id| only.contains(&id))
            {
                continue;
            }
            let session = sessions::tab_session_any(tab);
            if py::as_array(tab.get("windows")).is_none() {
                continue;
            }
            let parents = overlay_parent_ids(tab);
            for window in dicts(tab, "windows") {
                if truthy(window.get("is_self")) {
                    continue;
                }
                let Some(window_id) = py::as_int(window.get("id")) else {
                    continue;
                };
                let mut title = clean_title(window.get("title"));
                if title.is_empty() {
                    title = format!("pane {window_id}");
                }
                panes.push(Pane {
                    window_id,
                    subtitle: build_subtitle(tab, window),
                    title,
                    session: session.clone(),
                    is_focused: truthy(window.get("is_focused")) || parents.contains(&window_id),
                });
            }
        }
    }
    panes
}

fn tab_ids(state: &Json) -> HashSet<i64> {
    os_windows(state)
        .flat_map(|os_window| dicts(os_window, "tabs"))
        .filter_map(|tab| py::as_int(tab.get("id")))
        .collect()
}

fn candidates(panes: &[Pane], show_session: bool, ansi: bool) -> String {
    panes
        .iter()
        .map(|p| format!("{}\t{}", p.render(show_session, ansi), p.window_id))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `ls`, reporting failures as tab-picker does.
fn load_state(kitty: &Kitty, extra: &[&str]) -> Option<Json> {
    match kitty.try_state(extra) {
        Ok(state) => Some(state),
        Err(e) => {
            if let Some(parse) = e.strip_prefix("parse: ") {
                emit_err(&format!("tab-picker: failed to parse kitty state ({parse})"));
            } else if e.is_empty() {
                emit_err("tab-picker: failed to query kitty state");
            } else {
                emit_err(&format!("tab-picker: {e}"));
            }
            None
        }
    }
}

/// What fzf's ctrl-w runs: flip the prompt and reload the other list, which
/// the picker left in the environment.
fn toggle_transform() -> i32 {
    let current = std::env::var("FZF_PROMPT").unwrap_or_default();
    let (prompt, var) = if current == PROMPT_SESSION {
        (PROMPT_ALL, ALL_ENV)
    } else {
        (PROMPT_SESSION, SESSION_ENV)
    };
    print!("change-prompt({prompt})+reload(printf %s \"${var}\")");
    0
}

pub fn main(args: Vec<OsString>) -> i32 {
    let (mut ansi, mut auto_close, mut toggle) = (false, false, false);
    let mut scope = "session".to_string();
    let mut extras = Extras::default();
    let mut p = parser(args);
    loop {
        match p.next() {
            Ok(Some(Long("ansi"))) => ansi = true,
            Ok(Some(Long("auto-close"))) => auto_close = true,
            Ok(Some(Long("toggle-transform"))) => toggle = true,
            Ok(Some(Long("scope"))) => match string(&mut p) {
                Ok(v) if v == "session" || v == "all" => scope = v,
                Ok(v) => {
                    return usage_error(
                        PROG,
                        USAGE,
                        format!("argument --scope: invalid choice: '{v}' (choose from 'session', 'all')"),
                    );
                }
                Err(e) => return usage_error(PROG, USAGE, e),
            },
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

    if toggle {
        return toggle_transform();
    }

    let launcher = std::env::var("KITTY_WINDOW_ID").ok();
    let code = run(ansi, &scope);
    if auto_close {
        close_launcher_window(launcher.as_deref());
    }
    code
}

fn run(ansi: bool, scope: &str) -> i32 {
    let kitty = Kitty::new(PROG);
    let Some(state) = load_state(&kitty, &[]) else {
        return 1;
    };
    let session_ids = load_state(&kitty, &["--match-tab", "session:."])
        .map(|s| tab_ids(&s))
        .unwrap_or_default();

    let all = extract_panes(&state, None);
    let in_session = if session_ids.is_empty() {
        None
    } else {
        Some(extract_panes(&state, Some(&session_ids)))
    };
    if all.is_empty() {
        emit_err("tab-picker: no open panes found");
        return 1;
    }
    let session_panes = in_session.as_deref().unwrap_or(&all);
    let scope = if scope == "session" && session_panes.is_empty() { "all" } else { scope };

    let session_candidates = candidates(session_panes, false, ansi);
    let all_candidates = candidates(&all, true, ansi);

    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "kitty-sessions".into());
    let prompt = if scope == "session" { PROMPT_SESSION } else { PROMPT_ALL };
    let args: Vec<String> = vec![
        "--no-sort".into(),
        "--delimiter".into(),
        "\t".into(),
        "--with-nth".into(),
        "1".into(),
        "--prompt".into(),
        prompt.into(),
        "--bind".into(),
        format!("ctrl-w:transform:\"{exe}\" tabs --toggle-transform"),
        "--header".into(),
        "ctrl-w: toggle session/all".into(),
    ];
    let mut command = fzf::command(ansi, &fzf::UI_ARGS, &args);
    command.env(SESSION_ENV, &session_candidates);
    command.env(ALL_ENV, &all_candidates);

    let input = if scope == "session" { &session_candidates } else { &all_candidates };
    let picked = match fzf::run(command, input) {
        Ok(picked) => picked,
        Err(_) => {
            emit_err("tab-picker: fzf command not found");
            return 1;
        }
    };
    if picked.code != 0 {
        return 2;
    }
    let selection = picked.stdout.trim();
    if selection.is_empty() {
        emit_err("tab-picker: no pane selected");
        return 1;
    }
    let raw = selection.rsplit_once('\t').map_or(selection, |(_, id)| id);
    let Ok(window_id) = raw.trim().parse::<i64>() else {
        emit_err("tab-picker: selected pane could not be resolved");
        return 1;
    };

    let matcher = format!("id:{window_id}");
    let Some(out) = kitty.kitten(&["focus-window", "--match", &matcher], None) else {
        return 1;
    };
    let code = exit_code(&out);
    if code != 0 {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let err = if err.is_empty() { format!("failed to focus pane {window_id}") } else { err };
        emit_err(&format!("tab-picker: {err}"));
    }
    code
}
