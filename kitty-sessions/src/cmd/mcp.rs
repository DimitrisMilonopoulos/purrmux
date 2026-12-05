//! `kitty-sessions mcp [--to ADDR]`: agent_mcp.py. The agent control surface
//! served to agents as MCP tools, over stdio.
//!
//! MCP's stdio transport is one JSON object per line. Each request runs on a
//! thread of its own (wait_for_agent blocks for minutes, and nothing should
//! queue behind it); replies are written whole, under a lock. Nothing else in
//! this process writes to stdout.

use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kitty_sessions::actions::{self, SpawnRequest, Target};
use kitty_sessions::git::{self, worktrees};
use kitty_sessions::pyjson::dumps;
use kitty_sessions::rc::discover_control_address;
use kitty_sessions::{Kitty, collect_agents, py};
use serde_json::{Map, Value as Json, json};

use super::agent::{DEFAULT_POLL_SECONDS, DEFAULT_WAIT_FOR, agent_by_id, as_dict, guard, tail_lines, with};
use super::self_window_id;

const PROTOCOL_VERSION: &str = "2025-06-18";
const SERVER_NAME: &str = "kitty-agents";
const SERVER_VERSION: &str = "1.0.0";
const MAX_WAIT_SECONDS: f64 = 600.0;
const DEFAULT_WAIT_SECONDS: i64 = 120;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

const GUARD_NOTE: &str = " Refuses any window that is not running an agent, and the window the caller itself is running in.";
const STATUS_NOTE: &str = "Statuses: working (busy), blocked (wants a human or a reply), done (finished its turn), error, idle, starting (launched, first hook not in yet), running (an agent with no hooks installed).";

fn tool(name: &str, description: String, properties: Json, required: &[&str]) -> Json {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
    })
}

fn window_arg() -> Json {
    json!({"window_id": {"type": "integer", "description": "Window id, from list_agents."}})
}

fn merge(mut a: Json, b: Json) -> Json {
    if let (Some(a), Json::Object(b)) = (a.as_object_mut(), b) {
        a.extend(b);
    }
    a
}

/// The tool table, worded exactly as agent_mcp.py words it.
pub fn tools() -> Json {
    json!([
        tool(
            "spawn_agent",
            "Start a coding agent in a new kitty tab or OS window and return its window id. Optionally creates a git worktree first, so a ticket gets its own tree and branch. The new agent is a peer, not a subprocess: it runs until closed, and the caller tracks it with list_agents, read_agent_screen and wait_for_agent. Does not steal focus.".into(),
            json!({
                "prompt": {"type": "string", "description": "What to give the new agent to do. Submitted on start."},
                "agent": {"type": "string", "enum": ["claude", "codex", "opencode"], "description": "Which agent to run. Default claude."},
                "cwd": {"type": "string", "description": "Where to run it. Default: the caller's directory."},
                "repo": {"type": "string", "description": "Repository to take a worktree from. Default: cwd."},
                "worktree": {"type": "string", "description": "Worktree to run in, created off the repo if it is not there yet. Its name also becomes the session name."},
                "branch": {"type": "string", "description": "Branch for a newly created worktree. Default: the repo's own branch-name prefix plus the worktree name."},
                "session": {"type": "string", "description": "Session to group the new tab under. Agents in one session share an OS window. Default: the directory's name."},
                "target": {"type": "string", "enum": ["auto", "tab", "window"], "description": "auto puts it beside its session if one is open, else in an OS window of its own."},
            }),
            &["prompt"],
        ),
        tool(
            "list_agents",
            format!("Every agent running in kitty, the ones waiting on a human first. {STATUS_NOTE}"),
            json!({
                "session": {"type": "string", "description": "Only this session."},
                "status": {"type": "string", "description": "Only this status."},
                "attention_only": {"type": "boolean", "description": "Only agents waiting on a human right now."},
                "mine_only": {"type": "boolean", "description": "Only agents this caller spawned."},
            }),
            &[],
        ),
        tool(
            "read_agent_screen",
            format!("The tail of what an agent's terminal has shown — its real progress, not a summary of it. Reads the scrollback as well as the visible screen, because an agent that has finished has already collapsed its transcript and the answer it gave has scrolled off.{GUARD_NOTE}"),
            merge(window_arg(), json!({
                "lines": {"type": "integer", "description": "Only the last N lines. Default 60."},
                "screen_only": {"type": "boolean", "description": "Just the visible rows, without the scrollback."},
            })),
            &["window_id"],
        ),
        tool(
            "send_to_agent",
            format!("Type into a running agent and press enter — a follow-up instruction, or an answer to a permission prompt it is blocked on (those are numbered, so the text is often just \"1\").{GUARD_NOTE}"),
            merge(window_arg(), json!({
                "text": {"type": "string", "description": "What to type."},
                "submit": {"type": "boolean", "description": "Press enter afterwards. Default true."},
            })),
            &["window_id", "text"],
        ),
        tool(
            "wait_for_agent",
            format!("Block until an agent stops working, then return its status and the tail of its screen. A timeout is a normal result carrying timed_out: true, not a failure — call again rather than treating it as an error.{GUARD_NOTE}"),
            merge(window_arg(), json!({
                "until": {"type": "array", "items": {"type": "string"}, "description": "Statuses to stop on. Default blocked, done, error."},
                "timeout_seconds": {"type": "number", "description": format!("Default {DEFAULT_WAIT_SECONDS}, capped at {}.", MAX_WAIT_SECONDS as i64)},
            })),
            &["window_id"],
        ),
        tool(
            "focus_agent",
            format!("Bring an agent's window to the front on the user's desktop. This moves what the user is looking at, so only do it when they asked.{GUARD_NOTE}"),
            window_arg(),
            &["window_id"],
        ),
        tool(
            "close_agent",
            format!("Close an agent's window, ending it.{GUARD_NOTE}"),
            window_arg(),
            &["window_id"],
        ),
        tool(
            "list_worktrees",
            "Every git worktree of a repository, with the branch each is on.".into(),
            json!({"repo": {"type": "string", "description": "Repository. Default: the caller's directory."}}),
            &[],
        ),
    ])
}

// --- Python's argument coercions, so a bad argument fails the same way ----------

/// A failed tool call, already worded for the model.
struct ToolError(String);

type ToolResult = Result<Json, ToolError>;

/// `repr(str)`.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(value)` for anything JSON can carry.
fn py_repr_value(v: &Json) -> String {
    match v {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::Number(n) if n.is_f64() => kitty_sessions::pyjson::py_float(n.as_f64().unwrap_or(0.0)),
        Json::Number(n) => n.to_string(),
        Json::String(s) => py_repr(s),
        Json::Array(items) => format!("[{}]", items.iter().map(py_repr_value).collect::<Vec<_>>().join(", ")),
        Json::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(k), py_repr_value(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn py_type(v: &Json) -> &'static str {
    match v {
        Json::Null => "NoneType",
        Json::Bool(_) => "bool",
        Json::Number(n) if n.is_f64() => "float",
        Json::Number(_) => "int",
        Json::String(_) => "str",
        Json::Array(_) => "list",
        Json::Object(_) => "dict",
    }
}

/// `int(value)`.
fn py_int(v: &Json) -> Result<i64, ToolError> {
    match v {
        Json::Bool(b) => Ok(i64::from(*b)),
        Json::Number(n) => Ok(n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or(0.0).trunc() as i64)),
        Json::String(s) => s.trim().parse().map_err(|_| {
            ToolError(format!("ValueError: invalid literal for int() with base 10: {}", py_repr(s)))
        }),
        other => Err(ToolError(format!(
            "TypeError: int() argument must be a string, a bytes-like object or a real number, not '{}'",
            py_type(other)
        ))),
    }
}

/// `float(value)`.
fn py_to_float(v: &Json) -> Result<f64, ToolError> {
    match v {
        Json::Bool(b) => Ok(f64::from(u8::from(*b))),
        Json::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
        Json::String(s) => s.trim().parse().map_err(|_| {
            ToolError(format!("ValueError: could not convert string to float: {}", py_repr(s)))
        }),
        other => Err(ToolError(format!(
            "TypeError: float() argument must be a string or a real number, not '{}'",
            py_type(other)
        ))),
    }
}

/// `arguments[key]`.
fn required<'a>(args: &'a Map<String, Json>, key: &str) -> Result<&'a Json, ToolError> {
    args.get(key)
        .ok_or_else(|| ToolError(format!("KeyError: {}", py_repr(key))))
}

/// `arguments.get(key) or default`, as a string.
fn str_or(args: &Map<String, Json>, key: &str, default: &str) -> String {
    match args.get(key) {
        v if py::truthy(v) => py::py_str(v.unwrap()),
        _ => default.to_string(),
    }
}

fn opt_str(args: &Map<String, Json>, key: &str) -> Option<String> {
    let v = args.get(key);
    py::truthy(v).then(|| py::py_str(v.unwrap()))
}

fn window_id(args: &Map<String, Json>) -> Result<i64, ToolError> {
    py_int(required(args, "window_id")?)
}

fn here() -> String {
    std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// --- the tools -------------------------------------------------------------------

fn check(kitty: &Kitty, window_id: i64) -> Result<(), ToolError> {
    guard(kitty, window_id, "one you are running in").map_err(ToolError)
}

/// The tail of what a window has shown, scrollback included by default.
fn screen(kitty: &Kitty, window_id: i64, lines: i64, screen_only: bool) -> String {
    let extent = if screen_only { "screen" } else { "all" };
    kitty
        .screen_text(window_id, false, extent)
        .map(|text| tail_lines(&text, lines))
        .unwrap_or_default()
}

fn spawn_agent(kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let mut cwd = str_or(args, "cwd", &here());
    let mut branch = String::new();
    let mut created = false;

    if py::truthy(args.get("worktree")) {
        let from = str_or(args, "repo", &cwd);
        let repo = actions::repo_root(&git::expand_user(&from).to_string_lossy());
        if repo.is_empty() {
            return Err(ToolError(format!("{from} is not a git repository")));
        }
        let name = py::py_str(required(args, "worktree")?);
        let before = actions::worktree_names(&repo);
        match actions::ensure_worktree(&repo, &name, opt_str(args, "branch").as_deref()) {
            Ok((path, b)) => {
                cwd = path;
                branch = b;
            }
            Err(e) => {
                eprintln!("kitty-agent: {e}");
                return Err(ToolError(format!("could not prepare worktree {name}")));
            }
        }
        created = !before.contains(&name);
    }

    let cwd = actions::resolve(&cwd);
    let session = opt_str(args, "session").unwrap_or_else(|| actions::path_name(&cwd));
    let program = str_or(args, "agent", "claude");
    let prompt = args.get("prompt").filter(|v| !v.is_null()).map(py::py_str);
    let Some(window_id) = actions::spawn(
        kitty,
        &SpawnRequest {
            program: &program,
            cwd: &cwd,
            session: &session,
            title: None,
            prompt: prompt.as_deref(),
            target: Target::from_any(&str_or(args, "target", "auto")),
            parent_window_id: self_window_id(),
            focus: false,
        },
    ) else {
        return Err(ToolError(format!("failed to start {program}")));
    };

    Ok(json!({
        "window_id": window_id,
        "agent": program,
        "session": session,
        "cwd": cwd,
        "branch": actions::reported_branch(&branch, &cwd),
        "created_worktree": created,
        "next": "Track it with list_agents, read_agent_screen or wait_for_agent. It keeps running until close_agent.",
    }))
}

fn list_agents(kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let state = kitty.state().unwrap_or(Json::Null);
    let mut found = collect_agents(&state, py::truthy(args.get("attention_only")));
    if py::truthy(args.get("session")) {
        let want = args.get("session").and_then(Json::as_str);
        found.retain(|a| Some(a.session.as_str()) == want);
    }
    if py::truthy(args.get("status")) {
        let want = args.get("status").and_then(Json::as_str);
        found.retain(|a| Some(a.status.as_str()) == want);
    }
    if py::truthy(args.get("mine_only")) {
        let parent = self_window_id().filter(|id| *id != 0).map(|id| id.to_string()).unwrap_or_default();
        let fresh = kitty.state().unwrap_or(Json::Null);
        let mine = actions::spawned_by(&fresh, &parent);
        found.retain(|a| mine.contains(&a.window_id));
    }
    Ok(json!({"agents": found.iter().map(as_dict).collect::<Vec<_>>()}))
}

fn read_agent_screen(kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let id = window_id(args)?;
    check(kitty, id)?;
    let lines = match args.get("lines") {
        v if py::truthy(v) => py_int(v.unwrap())?,
        _ => 60,
    };
    Ok(json!({
        "window_id": id,
        "screen": screen(kitty, id, lines, py::truthy(args.get("screen_only"))),
    }))
}

fn send_to_agent(kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let id = window_id(args)?;
    check(kitty, id)?;
    let text = required(args, "text")?;
    let Some(typed) = text.as_str() else {
        return Err(ToolError(format!(
            "TypeError: text must be a string, not '{}'",
            py_type(text)
        )));
    };
    if actions::send_text(kitty, id, typed) != 0 {
        return Err(ToolError(format!("could not type into window {id}")));
    }
    // `.get("submit", True)`: absent means yes, an explicit null means no.
    let submit = match args.get("submit") {
        None => true,
        v => py::truthy(v),
    };
    if submit {
        actions::send_key(kitty, id, &["enter"]);
    }
    Ok(json!({"window_id": id, "sent": text}))
}

fn wait_for_agent(kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let id = window_id(args)?;
    check(kitty, id)?;
    // `set(arguments.get("until") or DEFAULT)`; a bare string is a set of its
    // characters, which no status will match, as in Python.
    let wanted: Vec<String> = match args.get("until") {
        v if py::truthy(v) => match v.unwrap() {
            Json::Array(items) => items.iter().filter_map(|i| i.as_str().map(str::to_string)).collect(),
            Json::String(s) => s.chars().map(String::from).collect(),
            Json::Object(o) => o.keys().cloned().collect(),
            other => {
                return Err(ToolError(format!(
                    "TypeError: '{}' object is not iterable",
                    py_type(other)
                )));
            }
        },
        _ => DEFAULT_WAIT_FOR.iter().map(|s| s.to_string()).collect(),
    };
    let timeout = match args.get("timeout_seconds") {
        v if py::truthy(v) => py_to_float(v.unwrap())?,
        _ => DEFAULT_WAIT_SECONDS as f64,
    }
    .min(MAX_WAIT_SECONDS);
    let deadline = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));

    loop {
        let Some(agent) = agent_by_id(kitty, id) else {
            return Ok(json!({"window_id": id, "status": "gone", "timed_out": false}));
        };
        if wanted.contains(&agent.status) {
            return Ok(with(
                as_dict(&agent),
                &[("timed_out", json!(false)), ("screen", json!(screen(kitty, id, 60, false)))],
            ));
        }
        if Instant::now() >= deadline {
            return Ok(with(
                as_dict(&agent),
                &[
                    ("timed_out", json!(true)),
                    ("screen", json!(screen(kitty, id, 60, false))),
                    ("next", json!("Still going. Call wait_for_agent again to keep waiting.")),
                ],
            ));
        }
        std::thread::sleep(Duration::from_secs_f64(DEFAULT_POLL_SECONDS));
    }
}

fn focus_agent(kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let id = window_id(args)?;
    check(kitty, id)?;
    if actions::focus_window(kitty, id) != 0 {
        return Err(ToolError(format!("could not focus window {id}")));
    }
    Ok(json!({"window_id": id, "focused": true}))
}

fn close_agent(kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let id = window_id(args)?;
    check(kitty, id)?;
    if actions::close_window(kitty, id) != 0 {
        return Err(ToolError(format!("could not close window {id}")));
    }
    Ok(json!({"window_id": id, "closed": true}))
}

fn list_worktrees(_kitty: &Kitty, args: &Map<String, Json>) -> ToolResult {
    let directory = git::expand_user(&str_or(args, "repo", &here()))
        .to_string_lossy()
        .into_owned();
    let trees = worktrees(&directory);
    if trees.is_empty() {
        return Err(ToolError(format!("{directory} is not a git repository")));
    }
    Ok(json!({
        "worktrees": trees.iter().map(|(p, b)| json!({"path": p, "branch": b})).collect::<Vec<_>>()
    }))
}

// --- the protocol --------------------------------------------------------------------

fn error_result(message: &str) -> Json {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

/// One tool call, as a result the model can read either way: a failing tool
/// is `isError`, not a JSON-RPC error.
fn call_tool(kitty: &Kitty, name: &Json, args: &Json) -> Result<Json, String> {
    type Handler = fn(&Kitty, &Map<String, Json>) -> ToolResult;
    let handler: Option<Handler> = match name.as_str() {
        Some("spawn_agent") => Some(spawn_agent),
        Some("list_agents") => Some(list_agents),
        Some("read_agent_screen") => Some(read_agent_screen),
        Some("send_to_agent") => Some(send_to_agent),
        Some("wait_for_agent") => Some(wait_for_agent),
        Some("focus_agent") => Some(focus_agent),
        Some("close_agent") => Some(close_agent),
        Some("list_worktrees") => Some(list_worktrees),
        _ => None,
    };
    let Some(handler) = handler else {
        // `HANDLERS.get(name)` raises before the tool runs, into handle().
        if matches!(name, Json::Array(_) | Json::Object(_)) {
            return Err(format!("TypeError: cannot use '{0}' as a dict key (unhashable type: '{0}')", py_type(name)));
        }
        return Ok(error_result(&format!("no tool named {}", py_repr_value(name))));
    };
    let Json::Object(args) = args else {
        // The first thing every handler does to its arguments is `.get()` or
        // `["window_id"]`; on anything but a dict that fails like this.
        let subscripts = !matches!(name.as_str(), Some("spawn_agent" | "list_agents" | "list_worktrees"));
        let message = match (subscripts, args) {
            (false, other) => format!("AttributeError: '{}' object has no attribute 'get'", py_type(other)),
            (true, Json::Array(_)) => "TypeError: list indices must be integers or slices, not str".into(),
            (true, Json::String(_)) => "TypeError: string indices must be integers, not 'str'".into(),
            (true, other) => format!("TypeError: '{}' object is not subscriptable", py_type(other)),
        };
        return Ok(error_result(&message));
    };
    Ok(match handler(kitty, args) {
        Err(ToolError(message)) => error_result(&message),
        Ok(data) => json!({
            "content": [{"type": "text", "text": dumps(&data, Some(2))}],
            "structuredContent": data,
            "isError": false,
        }),
    })
}

fn handle(kitty: &Kitty, request: &Map<String, Json>) -> Json {
    let id = request.get("id").cloned().unwrap_or(Json::Null);
    let method = request.get("method");
    let empty = Json::Object(Map::new());
    let params = match request.get("params") {
        v if py::truthy(v) => v.unwrap(),
        _ => &empty,
    };
    // `params.get(...)`, which raises on anything but a dict.
    let get = |key: &str| -> Result<Option<&Json>, String> {
        match params {
            Json::Object(p) => Ok(p.get(key)),
            other => Err(format!("AttributeError: '{}' object has no attribute 'get'", py_type(other))),
        }
    };
    let truthy_or = |v: Option<&Json>, default: Json| match v {
        v if py::truthy(v) => v.unwrap().clone(),
        _ => default,
    };

    let result: Result<Json, String> = match method.and_then(Json::as_str) {
        Some("initialize") => get("protocolVersion").map(|version| {
            json!({
                "protocolVersion": version.cloned().unwrap_or(json!(PROTOCOL_VERSION)),
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
            })
        }),
        Some("tools/list") => Ok(json!({"tools": tools()})),
        Some("ping") => Ok(json!({})),
        Some("tools/call") => get("name").and_then(|name| {
            let name = truthy_or(name, json!(""));
            let args = truthy_or(get("arguments")?, json!({}));
            call_tool(kitty, &name, &args)
        }),
        _ => {
            let shown = method.map_or_else(|| "None".to_string(), py_repr_value);
            return json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("unknown method {shown}")},
            });
        }
    };
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(message) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32603, "message": message},
        }),
    }
}

fn serve(kitty: Arc<Kitty>) -> i32 {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let reply = {
        let out = Arc::clone(&out);
        move |message: &Json| {
            let line = dumps(message, None);
            let mut out = out.lock().unwrap();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    };

    let mut workers = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let request: Json = match serde_json::from_str(line) {
            Ok(request) => request,
            Err(_) => {
                reply(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}));
                continue;
            }
        };
        // A notification carries no id and is never answered.
        let Json::Object(request) = request else { continue };
        if !request.contains_key("id") {
            continue;
        }
        let kitty = Arc::clone(&kitty);
        let reply = reply.clone();
        workers.retain(|w: &std::thread::JoinHandle<()>| !w.is_finished());
        workers.push(std::thread::spawn(move || {
            reply(&handle(&kitty, &request));
        }));
    }

    // stdin closed; a request already in flight is still owed its answer.
    let deadline = Instant::now() + SHUTDOWN_GRACE;
    for worker in workers {
        while !worker.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
    }
    0
}

pub fn main(args: Vec<OsString>) -> i32 {
    let args: Vec<String> = args.into_iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let mut address = String::new();
    if let Some(index) = args.iter().position(|a| a == "--to") {
        let Some(value) = args.get(index + 1) else {
            eprintln!("kitty-sessions mcp: --to needs an address");
            return 1;
        };
        address = if value == "auto" { discover_control_address() } else { value.clone() };
    }
    let kitty = Kitty::new("agents");
    if !address.is_empty() {
        kitty.use_address(&address);
    }
    serve(Arc::new(kitty))
}
