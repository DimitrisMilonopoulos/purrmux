//! `kitty-sessions agent`: agentctl.py. Spawn and drive the agents running
//! in kitty from outside them.
//!
//! One rule: agent windows only. A window that never reported a status, never
//! named an agent and wasn't opened by spawn is somebody's shell or editor,
//! and every command that names a window refuses it.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use kitty_sessions::actions::{self, SpawnRequest, Target};
use kitty_sessions::agents::{Agent, find_window, is_agent_window};
use kitty_sessions::git::{self, worktrees};
use kitty_sessions::pyjson::{dumps, py_float};
use kitty_sessions::rc::discover_control_address;
use kitty_sessions::{Kitty, collect_agents, py};
use serde_json::{Value as Json, json};

use super::*;

pub const PROG: &str = "kitty-agent";
pub const DEFAULT_WAIT_SECONDS: f64 = 120.0;
pub const DEFAULT_POLL_SECONDS: f64 = 2.0;
pub const DEFAULT_WAIT_FOR: [&str; 3] = ["blocked", "done", "error"];

const USAGE: &str = "usage: kitty-agent [-h] [--to ADDRESS] [--json] {list,spawn,screen,send,focus,close,wait,worktrees} ...";

pub fn fail(message: &str) -> i32 {
    eprintln!("{PROG}: {message}");
    1
}

// --- shaping output ------------------------------------------------------------

pub fn as_dict(agent: &Agent) -> Json {
    json!({
        "window_id": agent.window_id,
        "agent": agent.agent,
        "session": agent.session,
        "status": agent.status,
        "attention": agent.has_attention,
        "title": agent.title,
        "cwd": agent.cwd,
        "branch": agent.branch(),
        "age": agent.age(),
    })
}

/// `{**as_dict(agent), key: value, …}`.
pub fn with(mut base: Json, extra: &[(&str, Json)]) -> Json {
    if let Some(map) = base.as_object_mut() {
        for (key, value) in extra {
            map.insert((*key).to_string(), value.clone());
        }
    }
    base
}

fn emit(payload: &Json, human: &str, as_json: bool) {
    if as_json {
        println!("{}", dumps(payload, Some(2)));
    } else {
        println!("{human}");
    }
}

/// One agent, in the overview's columns minus its colours.
pub fn agent_line(agent: &Agent) -> String {
    let marker = if agent.has_attention { "!" } else { " " };
    let branch = agent.branch();
    let where_: Vec<&str> = [agent.session.as_str(), branch.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    let mut line = format!(
        "{marker} {}  {} {} {} {}  {}",
        py::rjust(&agent.window_id.to_string(), 4),
        agent.dot(),
        py::ljust(&agent.status, 8),
        py::ljust(&agent.agent, 9),
        py::rjust(&agent.age(), 4),
        agent.title
    );
    if !where_.is_empty() {
        line.push_str(&format!("  ({})", where_.join(" · ")));
    }
    line
}

// --- the guard -------------------------------------------------------------------

/// Why a window can't be driven, or Ok when it can.
pub fn guard(kitty: &Kitty, window_id: i64, self_phrase: &str) -> Result<(), String> {
    let state = kitty.state().unwrap_or(Json::Null);
    let Some(window) = find_window(&state, window_id) else {
        return Err(format!("no window {window_id}"));
    };
    if !is_agent_window(window) {
        return Err(format!(
            "window {window_id} is not an agent window — this tool only drives windows running an agent"
        ));
    }
    // An agent typing into its own window is a loop, and closing it is worse.
    if Some(window_id) == self_window_id() {
        return Err(format!("window {window_id} is the {self_phrase}"));
    }
    Ok(())
}

pub fn agent_by_id(kitty: &Kitty, window_id: i64) -> Option<Agent> {
    let state = kitty.state().unwrap_or(Json::Null);
    collect_agents(&state, false)
        .into_iter()
        .find(|a| a.window_id == window_id)
}

// --- arguments -------------------------------------------------------------------

#[derive(Default)]
struct Opts {
    to: Option<String>,
    json: bool,
    // list
    session: Option<String>,
    status: Option<String>,
    attention: bool,
    mine: bool,
    // spawn
    agent: Option<String>,
    prompt: Option<String>,
    cwd: Option<String>,
    repo: Option<String>,
    worktree: Option<String>,
    branch: Option<String>,
    title: Option<String>,
    focus: bool,
    target: Option<String>,
    // screen
    lines: Option<i64>,
    screen_only: bool,
    ansi: bool,
    // send
    no_submit: bool,
    // wait
    until: Option<String>,
    timeout: Option<f64>,
    interval: Option<f64>,
    positional: Vec<String>,
}

const COMMANDS: [&str; 8] = [
    "list", "spawn", "screen", "send", "focus", "close", "wait", "worktrees",
];

/// The positionals a subcommand takes.
fn positionals(command: &str) -> &'static [&'static str] {
    match command {
        "screen" | "focus" | "close" | "wait" => &["window_id"],
        "send" => &["window_id", "text"],
        _ => &[],
    }
}

fn parse(args: Vec<OsString>) -> Result<(String, Opts), String> {
    let mut p = parser(args);
    let mut o = Opts::default();
    let mut command: Option<String> = None;
    let mut extras = Extras::default();
    loop {
        let arg = p.next().map_err(|e| e.to_string())?;
        let Some(arg) = arg else { break };
        let value = |p: &mut lexopt::Parser| string(p).map_err(|e| e.to_string());
        match (command.as_deref(), arg) {
            (_, Short('h') | Long("help")) => return Err("help".into()),
            // Global flags belong before the subcommand, as argparse has it.
            (None, Long("to")) => o.to = Some(value(&mut p)?),
            (None, Long("json")) => o.json = true,
            (None, Value(v)) => {
                let name = v.to_string_lossy().into_owned();
                if !COMMANDS.contains(&name.as_str()) {
                    return Err(format!(
                        "argument command: invalid choice: '{name}' (choose from {})",
                        COMMANDS.map(|c| format!("'{c}'")).join(", ")
                    ));
                }
                command = Some(name);
            }
            (Some("list"), Long("session")) => o.session = Some(value(&mut p)?),
            (Some("list"), Long("status")) => o.status = Some(value(&mut p)?),
            (Some("list"), Long("attention")) => o.attention = true,
            (Some("list"), Long("mine")) => o.mine = true,
            (Some("spawn"), Long("agent")) => o.agent = Some(value(&mut p)?),
            (Some("spawn"), Long("prompt")) => o.prompt = Some(value(&mut p)?),
            (Some("spawn"), Long("cwd")) => o.cwd = Some(value(&mut p)?),
            (Some("spawn"), Long("session")) => o.session = Some(value(&mut p)?),
            (Some("spawn"), Long("repo")) => o.repo = Some(value(&mut p)?),
            (Some("spawn"), Long("worktree")) => o.worktree = Some(value(&mut p)?),
            (Some("spawn"), Long("branch")) => o.branch = Some(value(&mut p)?),
            (Some("spawn"), Long("title")) => o.title = Some(value(&mut p)?),
            (Some("spawn"), Long("focus")) => o.focus = true,
            (Some("spawn"), Long("target")) => {
                let t = value(&mut p)?;
                if Target::parse(&t).is_none() {
                    return Err(format!(
                        "argument --target: invalid choice: '{t}' (choose from 'auto', 'tab', 'window')"
                    ));
                }
                o.target = Some(t);
            }
            (Some("screen"), Long("lines")) => {
                let v = value(&mut p)?;
                o.lines = Some(v.trim().parse().map_err(|_| {
                    format!("argument --lines: invalid int value: '{v}'")
                })?);
            }
            (Some("screen"), Long("screen-only")) => o.screen_only = true,
            (Some("screen"), Long("ansi")) => o.ansi = true,
            (Some("send"), Long("no-submit")) => o.no_submit = true,
            (Some("wait"), Long("until")) => o.until = Some(value(&mut p)?),
            (Some("wait"), Long(flag @ ("timeout" | "interval"))) => {
                let name = flag.to_string();
                let v = value(&mut p)?;
                let f: f64 = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("argument --{name}: invalid float value: '{v}'"))?;
                if name == "timeout" {
                    o.timeout = Some(f);
                } else {
                    o.interval = Some(f);
                }
            }
            (Some("worktrees"), Long("repo")) => o.repo = Some(value(&mut p)?),
            (Some(name), Value(v)) => {
                let v = v.to_string_lossy().into_owned();
                if o.positional.len() < positionals(name).len() {
                    o.positional.push(v);
                } else {
                    extras.push(v);
                }
            }
            (_, other) => {
                let s = stray(&other);
                extras.add(&mut p, s);
            }
        }
    }
    let command = command.ok_or("the following arguments are required: command")?;

    // argparse converts window_id as it reads it, so a bad one is reported
    // before anything missing, and strays come last.
    let wants = positionals(&command);
    if wants.first() == Some(&"window_id")
        && let Some(first) = o.positional.first()
        && first.trim().parse::<i64>().is_err()
    {
        return Err(format!("argument window_id: invalid int value: '{first}'"));
    }
    if o.positional.len() < wants.len() {
        let missing = wants[o.positional.len()..].join(", ");
        return Err(format!("the following arguments are required: {missing}"));
    }
    if let Some(message) = extras.message() {
        return Err(message);
    }
    Ok((command, o))
}

pub fn main(args: Vec<OsString>) -> i32 {
    let (command, o) = match parse(args) {
        Ok(parsed) => parsed,
        Err(e) if e == "help" => {
            println!("{USAGE}\n\nSpawn and drive the agents running in kitty.");
            return 0;
        }
        Err(e) => return usage_error(PROG, USAGE, e),
    };

    let kitty = Kitty::new("agents");
    if let Some(to) = o.to.as_deref().filter(|t| !t.is_empty()) {
        let address = if to == "auto" {
            discover_control_address()
        } else {
            to.to_string()
        };
        if address.is_empty() {
            return fail("could not find a running kitty");
        }
        kitty.use_address(&address);
        export_listen_on(&address);
    }

    let id = || o.positional[0].trim().parse::<i64>().unwrap_or(0);
    match command.as_str() {
        "list" => cmd_list(&kitty, &o),
        "spawn" => cmd_spawn(&kitty, &o),
        "screen" => cmd_screen(&kitty, &o, id()),
        "send" => cmd_send(&kitty, &o, id()),
        "focus" => guarded(&kitty, id(), || actions::focus_window(&kitty, id())),
        "close" => guarded(&kitty, id(), || actions::close_window(&kitty, id())),
        "wait" => cmd_wait(&kitty, &o, id()),
        "worktrees" => cmd_worktrees(&o),
        _ => 2,
    }
}

fn guarded(kitty: &Kitty, window_id: i64, then: impl FnOnce() -> i32) -> i32 {
    match guard(kitty, window_id, "one this is running in") {
        Ok(()) => then(),
        Err(e) => fail(&e),
    }
}

// --- commands ----------------------------------------------------------------------

fn cmd_list(kitty: &Kitty, o: &Opts) -> i32 {
    let state = kitty.state().unwrap_or(Json::Null);
    let mut found = collect_agents(&state, o.attention);
    if let Some(session) = o.session.as_deref().filter(|s| !s.is_empty()) {
        found.retain(|a| a.session == session);
    }
    if let Some(status) = o.status.as_deref().filter(|s| !s.is_empty()) {
        found.retain(|a| a.status == status);
    }
    if o.mine {
        let parent = std::env::var("KITTY_WINDOW_ID").unwrap_or_default();
        let mine = actions::spawned_by(&state, &parent);
        found.retain(|a| mine.contains(&a.window_id));
    }

    if o.json {
        let agents: Vec<Json> = found.iter().map(as_dict).collect();
        println!("{}", dumps(&json!({"agents": agents}), Some(2)));
        return 0;
    }
    if found.is_empty() {
        println!("No agents running");
        return 0;
    }
    let lines: Vec<String> = found.iter().map(agent_line).collect();
    println!("{}", lines.join("\n"));
    0
}

fn cmd_spawn(kitty: &Kitty, o: &Opts) -> i32 {
    let here = std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut cwd = actions::resolve(o.cwd.as_deref().filter(|c| !c.is_empty()).unwrap_or(&here));
    let mut branch = String::new();
    let mut created = false;

    if let Some(name) = o.worktree.as_deref().filter(|w| !w.is_empty()) {
        let from = o.repo.as_deref().filter(|r| !r.is_empty()).unwrap_or(&cwd).to_string();
        let repo = actions::repo_root(&git::expand_user(&from).to_string_lossy());
        if repo.is_empty() {
            return fail(&format!("{from} is not a git repository"));
        }
        let before = actions::worktree_names(&repo);
        match actions::ensure_worktree(&repo, name, o.branch.as_deref()) {
            Ok((path, b)) => {
                cwd = path;
                branch = b;
            }
            Err(e) => return fail(&e),
        }
        created = !before.contains(name);
    }

    let session = o
        .session
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| actions::path_name(&cwd));
    let program = o.agent.clone().unwrap_or_else(|| "claude".into());
    let target = Target::parse(o.target.as_deref().unwrap_or("auto")).unwrap_or(Target::Auto);
    let Some(window_id) = actions::spawn(
        kitty,
        &SpawnRequest {
            program: &program,
            cwd: &cwd,
            session: &session,
            title: o.title.as_deref(),
            prompt: o.prompt.as_deref(),
            target,
            parent_window_id: self_window_id(),
            focus: o.focus,
        },
    ) else {
        return fail(&format!("failed to start {program}"));
    };

    emit(
        &json!({
            "window_id": window_id,
            "agent": program,
            "session": session,
            "cwd": cwd,
            "branch": actions::reported_branch(&branch, &cwd),
            "created_worktree": created,
        }),
        &format!("started {program} in window {window_id} · {session} · {cwd}"),
        o.json,
    );
    0
}

/// `text.rstrip("\n").splitlines()`, then `lines[-n:]` when n is non-zero.
pub fn tail_lines(text: &str, n: i64) -> String {
    let lines = py::splitlines(text.trim_end_matches('\n'));
    let lines: &[&str] = match n {
        0 => &lines,
        n if n > 0 => &lines[lines.len().saturating_sub(n as usize)..],
        n => &lines[((-n) as usize).min(lines.len())..],
    };
    lines.join("\n")
}

fn cmd_screen(kitty: &Kitty, o: &Opts, window_id: i64) -> i32 {
    if let Err(e) = guard(kitty, window_id, "one this is running in") {
        return fail(&e);
    }
    let extent = if o.screen_only { "screen" } else { "all" };
    let Some(text) = kitty.screen_text(window_id, o.ansi, extent) else {
        return fail(&format!("could not read window {window_id}"));
    };
    let screen = tail_lines(&text, o.lines.unwrap_or(60));
    if o.json {
        println!(
            "{}",
            dumps(&json!({"window_id": window_id, "screen": screen}), Some(2))
        );
        return 0;
    }
    println!("{screen}");
    0
}

fn cmd_send(kitty: &Kitty, o: &Opts, window_id: i64) -> i32 {
    if let Err(e) = guard(kitty, window_id, "one this is running in") {
        return fail(&e);
    }
    let text = &o.positional[1];
    let mut code = actions::send_text(kitty, window_id, text);
    if code == 0 && !o.no_submit {
        code = actions::send_key(kitty, window_id, &["enter"]);
    }
    if code == 0 {
        emit(
            &json!({"window_id": window_id, "sent": text}),
            &format!("sent to window {window_id}"),
            o.json,
        );
    }
    code
}

fn cmd_wait(kitty: &Kitty, o: &Opts, window_id: i64) -> i32 {
    if let Err(e) = guard(kitty, window_id, "one this is running in") {
        return fail(&e);
    }
    let until = o.until.clone().unwrap_or_else(|| DEFAULT_WAIT_FOR.join(","));
    let wanted: Vec<&str> = until
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let timeout = o.timeout.unwrap_or(DEFAULT_WAIT_SECONDS);
    // argparse leaves a default as written (120) and converts what it parses
    // (120.0); the message shows whichever it got.
    let timeout_shown = match o.timeout {
        Some(t) => py_float(t),
        None => "120".to_string(),
    };
    let interval = o.interval.unwrap_or(DEFAULT_POLL_SECONDS);
    let deadline = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));

    loop {
        let Some(agent) = agent_by_id(kitty, window_id) else {
            emit(
                &json!({"window_id": window_id, "status": "gone", "timed_out": false}),
                &format!("window {window_id} is gone"),
                o.json,
            );
            return 3;
        };
        if wanted.contains(&agent.status.as_str()) {
            emit(
                &with(as_dict(&agent), &[("timed_out", json!(false))]),
                &agent_line(&agent),
                o.json,
            );
            return 0;
        }
        if Instant::now() >= deadline {
            emit(
                &with(as_dict(&agent), &[("timed_out", json!(true))]),
                &format!(
                    "still {} after {timeout_shown}s: {}",
                    agent.status,
                    agent_line(&agent)
                ),
                o.json,
            );
            return 2;
        }
        std::thread::sleep(Duration::from_secs_f64(interval.max(0.0)));
    }
}

fn cmd_worktrees(o: &Opts) -> i32 {
    let here = std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let directory = git::expand_user(o.repo.as_deref().filter(|r| !r.is_empty()).unwrap_or(&here))
        .to_string_lossy()
        .into_owned();
    let trees = worktrees(&directory);
    if trees.is_empty() {
        return fail(&format!("{directory} is not a git repository"));
    }
    if o.json {
        let list: Vec<Json> = trees
            .iter()
            .map(|(path, branch)| json!({"path": path, "branch": branch}))
            .collect();
        println!("{}", dumps(&json!({"worktrees": list}), Some(2)));
        return 0;
    }
    for (path, branch) in trees {
        println!("{path}\t{branch}");
    }
    0
}
