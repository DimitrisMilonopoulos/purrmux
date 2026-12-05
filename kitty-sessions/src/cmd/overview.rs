//! `kitty-sessions overview`: agent-overview.py. Every agent, grouped by
//! session, with that agent's actual screen as the preview.
//!
//! The list refreshes itself: fzf listens on a local port and a ticker posts
//! reload actions to it. fzf's reload, preview and header commands call back
//! into this binary (`--list`, `--screen ID`, `--header`).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Duration;

use kitty_sessions::actions::{clear_attention, focus_window};
use kitty_sessions::agents::{Agent, color};
use kitty_sessions::rc::{child_listen_on, discover_control_address};
use kitty_sessions::{Kitty, collect_agents, fzf, group_by_session, py, status_counts};
use serde_json::Value as Json;

use super::*;

const PROG: &str = "agent-overview.py";
const USAGE: &str = "usage: agent-overview.py [-h] [--ansi] [--list] [--screen WINDOW_ID] [--header] [--main-listen-on MAIN_LISTEN_ON] [--hold-on-empty]";
const REFRESH: Duration = Duration::from_secs(2);
/// fzf reads NUL-separated records, which lets one hold a newline.
const RECORD_SEPARATOR: &str = "\0";

const UI_ARGS: [&str; 23] = [
    "--layout", "reverse",
    "--height", "100%",
    "--border", "none",
    "--input-border", "rounded",
    "--list-border", "rounded",
    "--preview-border", "rounded",
    "--header-border", "none",
    "--margin", "0",
    "--info", "inline-right",
    "--separator", "",
    "--highlight-line",
    "--scrollbar", "▌",
];

/// The fixed-width columns an agent's first line opens with.
fn status_columns(agent: &Agent, ansi: bool) -> String {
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
    let name = color(&py::ljust(&agent.agent, 9), "1;36", ansi);
    let age = color(&py::rjust(&agent.age(), 4), "2;37", ansi);
    format!("  {marker} {status} {name} {age}  ")
}

/// `display \t session \t window id`; the display is two lines when there
/// is a branch to show under the title.
fn row(agent: &Agent, ansi: bool) -> String {
    let mut display = format!("{}{}", status_columns(agent, ansi), agent.title);
    let branch = agent.branch();
    if !branch.is_empty() {
        let indent = " ".repeat(py::char_len(&status_columns(agent, false)));
        display.push_str(&format!("\n{indent}{}", color(&branch, "2;35", ansi)));
    }
    format!("{display}\t{}\t{}", agent.session, agent.window_id)
}

fn header_row(session: &str, agents: &[Agent], ansi: bool) -> String {
    let label = color(if session.is_empty() { "no session" } else { session }, "1;37", ansi);
    let count = color(&agents.len().to_string(), "2;37", ansi);
    format!("{label} {count}\t{session}\t{}", agents[0].window_id)
}

fn header_line(kitty: &Kitty) -> String {
    let agents = collect_agents(&kitty.state().unwrap_or(Json::Null), false);
    let mut counts = status_counts(&agents);
    if counts.is_empty() {
        counts = "none".into();
    }
    let plural = if agents.len() == 1 { "" } else { "s" };
    format!(
        "{} agent{plural} · {counts}    Enter focus  Ctrl-X clear attention  Ctrl-R refresh",
        agents.len()
    )
}

fn list_lines(kitty: &Kitty, ansi: bool) -> Vec<String> {
    let agents = collect_agents(&kitty.state().unwrap_or(Json::Null), false);
    let mut lines = Vec::new();
    for (index, (session, group)) in group_by_session(&agents).iter().enumerate() {
        if index > 0 {
            lines.push(format!(" \t{session}\t{}", group[0].window_id));
        }
        lines.push(header_row(session, group, ansi));
        lines.extend(group.iter().map(|a| row(a, ansi)));
    }
    lines
}

/// One agent's screen, headed by what and where it is.
fn screen_of(kitty: &Kitty, window_id: &str, ansi: bool) -> i32 {
    let state = kitty.state().unwrap_or(Json::Null);
    if let Some(agent) = collect_agents(&state, false)
        .into_iter()
        .find(|a| a.window_id.to_string() == window_id)
    {
        let branch = agent.branch();
        let where_: Vec<&str> = [agent.agent.as_str(), agent.session.as_str(), branch.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        let age = agent.age();
        let age = if age.is_empty() { String::new() } else { format!(" · {age}") };
        print!(
            "{} ",
            color(&format!("{} {}", agent.dot(), agent.status), agent.status_color(), ansi)
        );
        println!("{}", color(&format!("{}{age}", where_.join(" · ")), "2;37", ansi));
        println!("{}", color(&"─".repeat(60), "2;37", ansi));
    }

    // A window id that isn't a number reads as nothing, as get-text on
    // "id:abc" does.
    let text = window_id
        .parse::<i64>()
        .ok()
        .and_then(|id| kitty.screen_text(id, ansi, "screen"));
    match text {
        None => println!("(could not read this window)"),
        Some(text) => println!(
            "{}",
            py::splitlines(text.trim_end_matches('\n')).join("\n")
        ),
    }
    0
}

/// `shlex.quote`.
fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_or(0, |a| a.port())
}

/// POST an action to fzf's `--listen` port, ignoring every failure.
fn post_action(port: u16, action: &str) {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else {
        return;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let request = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{action}",
        action.len()
    );
    if stream.write_all(request.as_bytes()).is_ok() {
        let mut sink = [0u8; 512];
        let _ = stream.read(&mut sink);
    }
}

fn run_picker(kitty: &Kitty, ansi: bool, hold_on_empty: bool) -> i32 {
    let lines = list_lines(kitty, ansi);
    if lines.is_empty() {
        println!("No agents running");
        // In the quake the overview is the window; returning would flash it.
        if hold_on_empty {
            print!("\nPress enter to close.");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
        }
        return 0;
    }

    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "kitty-sessions".into());
    let me = format!("{} overview", shell_quote(&exe));
    let flag = if ansi { " --ansi" } else { "" };
    let list_command = format!("{me} --list{flag}");
    let preview_command = format!("{me} --screen {{3}}{flag}");
    let port = free_port();

    let args: Vec<String> = vec![
        "--read0".into(),
        "--no-sort".into(),
        "--expect".into(),
        "enter,ctrl-x".into(),
        "--delimiter".into(),
        "\t".into(),
        "--with-nth".into(),
        "1".into(),
        "--nth".into(),
        "1,2".into(),
        "--listen".into(),
        format!("127.0.0.1:{port}"),
        "--preview".into(),
        preview_command,
        "--preview-window".into(),
        "right,55%,border-rounded".into(),
        "--bind".into(),
        format!("ctrl-r:reload({list_command})+refresh-preview"),
        // Counts and ages go stale as fast as the list; rebuild the header
        // whenever the results change, which the ticker's reloads do.
        "--bind".into(),
        format!("result:transform-header({me} --header)"),
        "--header".into(),
        header_line(kitty),
        "--prompt".into(),
        "agents > ".into(),
    ];
    let mut command = fzf::command(ansi, &UI_ARGS, &args);
    // fzf's preview and reload commands are grandchildren; hand them an
    // address they can open themselves.
    let address = child_listen_on();
    if !address.is_empty() {
        command.env("KITTY_LISTEN_ON", &address);
    }

    let (stop, ticks) = mpsc::channel::<()>();
    let action = format!("reload({list_command})+refresh-preview");
    let ticker = std::thread::spawn(move || {
        while let Err(mpsc::RecvTimeoutError::Timeout) = ticks.recv_timeout(REFRESH) {
            post_action(port, &action);
        }
    });

    let picked = fzf::run(command, &lines.join(RECORD_SEPARATOR));
    drop(stop);
    let _ = ticker.join();
    let picked = match picked {
        Ok(picked) => picked,
        Err(_) => {
            eprintln!("agent-overview: fzf command not found");
            return 1;
        }
    };
    if picked.code != 0 {
        return 0;
    }

    let output = py::splitlines(&picked.stdout);
    if output.len() < 2 {
        return 0;
    }
    // The selection can be two lines long; its fields sit on the last.
    let key = output[0].trim();
    let last = output[output.len() - 1];
    let raw = last.rsplit_once('\t').map_or(last, |(_, id)| id);
    let Ok(window_id) = raw.trim().parse::<i64>() else {
        return 0;
    };
    if key == "ctrl-x" {
        return clear_attention(kitty, window_id);
    }
    focus_window(kitty, window_id)
}

pub fn main(args: Vec<OsString>) -> i32 {
    let (mut ansi, mut list, mut header, mut hold) = (false, false, false, false);
    let mut screen: Option<String> = None;
    let mut main_listen_on: Option<String> = None;
    let mut extras = Extras::default();
    let mut p = parser(args);
    loop {
        match p.next() {
            Ok(Some(Long("ansi"))) => ansi = true,
            Ok(Some(Long("list"))) => list = true,
            Ok(Some(Long("header"))) => header = true,
            Ok(Some(Long("hold-on-empty"))) => hold = true,
            Ok(Some(Long("screen"))) => match string(&mut p) {
                Ok(v) => screen = Some(v),
                Err(e) => return usage_error(PROG, USAGE, e),
            },
            Ok(Some(Long("main-listen-on"))) => match string(&mut p) {
                Ok(v) => main_listen_on = Some(v),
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

    let kitty = Kitty::new("agents");
    let address = match main_listen_on.as_deref() {
        None | Some("") => String::new(),
        Some("auto") => discover_control_address(),
        Some(value) => value.to_string(),
    };
    if !address.is_empty() {
        kitty.use_address(&address);
        // fzf's callbacks parse no arguments; the environment is how they
        // inherit the instance settled on here.
        export_listen_on(&address);
    }

    if header {
        println!("{}", header_line(&kitty));
        return 0;
    }
    if let Some(id) = screen.filter(|s| !s.is_empty()) {
        return screen_of(&kitty, &id, ansi);
    }
    if list {
        print!("{}", list_lines(&kitty, ansi).join(RECORD_SEPARATOR));
        return 0;
    }
    run_picker(&kitty, ansi, hold)
}
