//! `kitty-sessions attention [--ansi] [--attention-only]`: attention-picker.py.
//! Jump to an agent window, the ones needing attention first.

use std::ffi::OsString;

use kitty_sessions::actions::{clear_attention, focus_window};
use kitty_sessions::agents::{Agent, color};
use kitty_sessions::{Kitty, collect_agents, fzf, py};

use super::*;

const PROG: &str = "attention-picker.py";
const USAGE: &str = "usage: attention-picker.py [-h] [--ansi] [--attention-only]";

/// One fzf row's display: marker, status, agent, title, then where it is.
pub fn label(agent: &Agent, ansi: bool) -> String {
    let context = [&agent.session, &agent.cwd, &agent.title]
        .into_iter()
        .find(|s| !s.is_empty())
        .map(String::as_str)
        .unwrap_or("");
    let marker = if agent.has_attention {
        color("!", "1;33", ansi)
    } else {
        " ".into()
    };
    let status = color(
        &format!("{} {}", agent.dot(), py::ljust(&agent.status, 8)),
        agent.status_color(),
        ansi,
    );
    let name = color(&agent.agent, "1;36", ansi);
    format!(
        "{marker} {status} {name}  {}  {}",
        agent.title,
        color(context, "2;37", ansi)
    )
}

/// `(key, window id)` from fzf's `--expect` output: the key on the first
/// line, the chosen row (id in its last field) on the second.
pub fn parse_expect(stdout: &str) -> Option<(String, Option<i64>)> {
    let lines = py::splitlines(stdout);
    if lines.len() < 2 {
        return None;
    }
    let key = lines[0].trim().to_string();
    let raw = lines[1].rsplit_once('\t').map_or(lines[1], |(_, id)| id);
    Some((key, raw.trim().parse().ok()))
}

pub fn main(args: Vec<OsString>) -> i32 {
    let (mut ansi, mut attention_only) = (false, false);
    let mut extras = Extras::default();
    let mut p = parser(args);
    loop {
        match p.next() {
            Ok(Some(Long("ansi"))) => ansi = true,
            Ok(Some(Long("attention-only"))) => attention_only = true,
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

    let kitty = Kitty::new("agents");
    let Some(state) = kitty.state() else {
        return 1;
    };
    let agents = collect_agents(&state, attention_only);
    if agents.is_empty() {
        println!(
            "{}",
            if attention_only { "No windows need attention" } else { "No agents running" }
        );
        return 0;
    }

    let candidates = agents
        .iter()
        .map(|a| format!("{}\t{}", label(a, ansi), a.window_id))
        .collect::<Vec<_>>()
        .join("\n");
    let args: Vec<String> = [
        "--no-sort",
        "--expect",
        "enter,ctrl-x",
        "--delimiter",
        "\t",
        "--with-nth",
        "1",
        "--header",
        "Enter focus  Ctrl-X clear attention",
        "--prompt",
        "agents > ",
    ]
    .map(String::from)
    .to_vec();

    let picked = match fzf::run(fzf::command(ansi, &fzf::UI_ARGS, &args), &candidates) {
        Ok(picked) => picked,
        Err(_) => {
            eprintln!("attention-picker: fzf command not found");
            return 0;
        }
    };
    if picked.code != 0 {
        return 0;
    }
    let Some((key, Some(window_id))) = parse_expect(&picked.stdout) else {
        return 0;
    };
    if !agents.iter().any(|a| a.window_id == window_id) {
        return 0;
    }

    if key == "ctrl-x" {
        return clear_attention(&kitty, window_id);
    }
    focus_window(&kitty, window_id)
}
