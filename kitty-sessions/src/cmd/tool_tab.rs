//! `kitty-sessions tool-tab TOOL [--title T] [--global]`:
//! focus-or-launch-tool-tab.py. Focus the tab titled T in the current OS
//! window, or open TOOL in a new one.

use std::ffi::OsString;

use kitty_sessions::py::{dicts, os_windows};
use kitty_sessions::rc::exit_code;
use kitty_sessions::{Kitty, py};
use serde_json::Value as Json;

use super::*;

const PROG: &str = "focus-or-launch-tool-tab";
const USAGE: &str = "usage: focus-or-launch-tool-tab [-h] [--title TITLE] [--global] tool";

fn emit(message: &str) {
    eprintln!("{message}");
}

/// `int(os.environ["KITTY_WINDOW_ID"])`, which tolerates surrounding spaces
/// and a sign.
fn source_window_id() -> Option<i64> {
    std::env::var("KITTY_WINDOW_ID")
        .ok()
        .filter(|v| !v.is_empty())
        .and_then(|v| v.trim().parse().ok())
}

/// The tab titled `title` in the OS window that holds `window_id`.
fn find_tab(state: &Json, title: &str, window_id: i64) -> Option<i64> {
    for os_window in os_windows(state) {
        let here = dicts(os_window, "tabs").any(|tab| {
            dicts(tab, "windows").any(|w| py::as_int(w.get("id")) == Some(window_id))
        });
        if !here {
            continue;
        }
        return dicts(os_window, "tabs").find_map(|tab| {
            let id = py::as_int(tab.get("id"))?;
            (tab.get("title").and_then(Json::as_str) == Some(title)).then_some(id)
        });
    }
    None
}

fn focus_existing(kitty: &Kitty, title: &str) -> i32 {
    let Some(window_id) = source_window_id() else {
        emit("focus-or-launch-tool-tab: KITTY_WINDOW_ID not available");
        return 1;
    };
    let Ok(state) = kitty.try_state(&[]) else {
        return 1;
    };
    let Some(tab_id) = find_tab(&state, title, window_id) else {
        return 1;
    };
    let matcher = format!("id:{tab_id}");
    kitty.kitten_code(&["focus-tab", "--match", &matcher], None)
}

fn launch_tool(kitty: &Kitty, tool: &str, title: &str, global: bool) -> i32 {
    let Some(window_id) = source_window_id() else {
        emit("focus-or-launch-tool-tab: KITTY_WINDOW_ID not available");
        return 1;
    };
    let source = format!("--source-window=id:{window_id}");
    let session = if global { "--add-to-session=!" } else { "--add-to-session=." };
    let tab_title = format!("--tab-title={title}");
    let window_title = format!("--title={title}");
    let mut args = vec![
        "launch",
        &source,
        "--type=tab",
        "--cwd=current",
        session,
        &tab_title,
        &window_title,
    ];
    if matches!(tool, "lazygit" | "lazydocker") {
        args.extend(["--color=color4=#524f67", "--color=color8=#403d52"]);
    }
    args.push(tool);

    let Some(out) = kitty.kitten(&args, None) else {
        return 1;
    };
    let code = exit_code(&out);
    if code != 0 {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let err = if err.is_empty() { format!("failed to launch {tool}") } else { err };
        emit(&format!("focus-or-launch-tool-tab: {err}"));
    }
    code
}

pub fn main(args: Vec<OsString>) -> i32 {
    let (mut tool, mut title, mut global) = (None::<String>, None::<String>, false);
    let mut extras = Extras::default();
    let mut p = parser(args);
    loop {
        match p.next() {
            Ok(Some(Long("title"))) => match string(&mut p) {
                Ok(v) => title = Some(v),
                Err(e) => return usage_error(PROG, USAGE, e),
            },
            Ok(Some(Long("global"))) => global = true,
            Ok(Some(Short('h') | Long("help"))) => {
                println!("{USAGE}");
                return 0;
            }
            Ok(Some(Value(v))) if tool.is_none() => tool = Some(v.to_string_lossy().into_owned()),
            Ok(Some(other)) => {
                let s = stray(&other);
                extras.add(&mut p, s);
            }
            Ok(None) => break,
            Err(e) => return usage_error(PROG, USAGE, e),
        }
    }
    let Some(tool) = tool else {
        return usage_error(PROG, USAGE, "the following arguments are required: tool");
    };
    if let Some(message) = extras.message() {
        return usage_error(PROG, USAGE, message);
    }
    let title = title.filter(|t| !t.is_empty()).unwrap_or_else(|| tool.clone());

    let kitty = Kitty::new(PROG);
    if focus_existing(&kitty, &title) == 0 {
        return 0;
    }
    launch_tool(&kitty, &tool, &title, global)
}
