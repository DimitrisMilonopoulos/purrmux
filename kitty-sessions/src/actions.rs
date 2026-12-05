//! Driving agents, not just watching them: open their windows, type into
//! them, close them. A person pressing `n` in a picker and an agent calling an
//! MCP tool go down this one path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::agents::{self, ATTENTION_VARS, SESSION_VAR, SPAWN_VAR, collect_agents, find_window};
use crate::git::{self, read_lines, worktrees};
use crate::py::clean_text;
use crate::rc::{Kitty, exit_code, run_captured};

/// What spawn reports until the agent's own hook says otherwise.
pub const STATUS_STARTING: &str = "starting";

/// How long a freshly launched agent gets to draw before a prompt is typed.
pub const PROMPT_READY: Duration = Duration::from_secs(8);
pub const PROMPT_POLL: Duration = Duration::from_millis(250);

/// Variables that say "you are inside this agent's session". A spawned agent
/// that inherits them isn't a peer of its parent (Claude Code reads the child
/// marker and stops saving the new session's transcript), so they are
/// stripped from the copied environment.
pub const INHERITED_SESSION_ENV: [&str; 10] = [
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
];

/// Drop a window's attention, keeping what the agent is and is doing.
pub fn clear_attention(kitty: &Kitty, window_id: i64) -> i32 {
    let matcher = format!("id:{window_id}");
    let mut args = vec!["set-user-vars", "--match", &matcher];
    args.extend(ATTENTION_VARS);
    kitty.kitten_code(&args, None)
}

/// Type into a window exactly as given. `--stdin` keeps a backslash a
/// backslash; bracketed paste stops a TUI submitting a multi-line prompt one
/// line at a time.
pub fn send_text(kitty: &Kitty, window_id: i64, text: &str) -> i32 {
    let matcher = format!("id:{window_id}");
    kitty.kitten_code(
        &["send-text", "--match", &matcher, "--stdin", "--bracketed-paste=enable"],
        Some(text),
    )
}

pub fn send_key(kitty: &Kitty, window_id: i64, keys: &[&str]) -> i32 {
    let matcher = format!("id:{window_id}");
    let mut args = vec!["send-key", "--match", &matcher];
    args.extend_from_slice(keys);
    kitty.kitten_code(&args, None)
}

pub fn focus_window(kitty: &Kitty, window_id: i64) -> i32 {
    let matcher = format!("id:{window_id}");
    kitty.kitten_code(&["focus-window", "--match", &matcher], None)
}

pub fn close_window(kitty: &Kitty, window_id: i64) -> i32 {
    let matcher = format!("id:{window_id}");
    kitty.kitten_code(&["close-window", "--match", &matcher], None)
}

/// Type a prompt into an agent that couldn't take one as an argument, once
/// its screen has stopped changing.
pub fn send_prompt(kitty: &Kitty, window_id: i64, prompt: &str) -> i32 {
    let deadline = Instant::now() + PROMPT_READY;
    let mut previous: Option<String> = None;
    while Instant::now() < deadline {
        let drawn = kitty.screen_text(window_id, false, "screen").unwrap_or_default();
        if !drawn.trim().is_empty() && previous.as_deref() == Some(drawn.as_str()) {
            break;
        }
        previous = Some(drawn);
        std::thread::sleep(PROMPT_POLL);
    }

    let code = send_text(kitty, window_id, prompt);
    if code == 0 {
        // A pasted prompt sits in the input until something submits it.
        std::thread::sleep(PROMPT_POLL);
        return send_key(kitty, window_id, &["enter"]);
    }
    code
}

/// `shutil.which`: the first executable `name` on PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &Path| {
        path.is_file()
            && path
                .metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        let path = PathBuf::from(name);
        return executable(&path).then_some(path);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| executable(candidate))
}

/// How to start an agent from a process that isn't a login shell: its
/// resolved path, or through `$SHELL -l -c` when it isn't on PATH here.
pub fn agent_program(name: &str) -> Vec<String> {
    if let Some(found) = which(name) {
        return vec![found.to_string_lossy().into_owned()];
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    vec![shell, "-l".into(), "-c".into(), name.into()]
}

/// What to exec, and whatever prompt the argv couldn't carry.
pub fn agent_argv(name: &str, prompt: Option<&str>) -> (Vec<String>, Option<String>) {
    let program = agent_program(name);
    let prompt = prompt.filter(|p| !p.is_empty());
    let carry: Option<fn(&str) -> Vec<String>> = match name {
        "claude" | "codex" => Some(|p| vec![p.to_string()]),
        "opencode" => Some(|p| vec!["--prompt".into(), p.to_string()]),
        _ => None,
    };
    match (prompt, carry) {
        (Some(prompt), Some(carry)) if program.len() == 1 => {
            let mut argv = program;
            argv.extend(carry(prompt));
            (argv, None)
        }
        (prompt, _) => (program, prompt.map(str::to_string)),
    }
}

/// A window already running for this session, to open a tab beside.
pub fn session_window_id(state: &Value, session: &str) -> Option<i64> {
    if session.is_empty() {
        return None;
    }
    collect_agents(state, false)
        .into_iter()
        .find(|agent| agent.session == session)
        .map(|agent| agent.window_id)
}

/// The session kitty itself has a window in (its own membership, not the
/// picker's user var).
pub fn kitty_session_name(state: &Value, window_id: Option<i64>) -> String {
    window_id
        .and_then(|id| find_window(state, id))
        .map(|window| clean_text(window.get("session_name")))
        .unwrap_or_default()
}

/// Where to put a new agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Auto,
    Tab,
    Window,
    /// Anything else. agents.py accepts it: an OS window of its own, but
    /// joining the session an existing sibling has.
    Other,
}

impl Target {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Target::Auto),
            "tab" => Some(Target::Tab),
            "window" => Some(Target::Window),
            _ => None,
        }
    }

    /// As agents.spawn takes its `target`: any string, unknown ones included.
    pub fn from_any(s: &str) -> Self {
        Target::parse(s).unwrap_or(Target::Other)
    }
}

pub struct SpawnRequest<'a> {
    pub program: &'a str,
    pub cwd: &'a str,
    pub session: &'a str,
    pub title: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub target: Target,
    pub parent_window_id: Option<i64>,
    pub focus: bool,
}

/// The `kitten @ launch` arguments spawn would use, given the state it read.
pub fn spawn_args(state: &Value, req: &SpawnRequest, argv: &[String], now: i64) -> Vec<String> {
    let sibling = if req.target == Target::Window {
        None
    } else {
        session_window_id(state, req.session)
    };
    let kind = if req.target == Target::Tab || (req.target == Target::Auto && sibling.is_some()) {
        "tab"
    } else {
        "os-window"
    };

    // kitty adds a window to its source window's session only when the cwd
    // comes from that window too, and ours never does; a session-less tab
    // shows in every OS window's sidebar. Join by name, preferring what kitty
    // already calls the session.
    let mut joining = kitty_session_name(state, sibling);
    if joining.is_empty() {
        joining = req.session.to_string();
    }

    let mut args: Vec<String> = vec![
        "launch".into(),
        "--type".into(),
        kind.into(),
        "--cwd".into(),
        req.cwd.into(),
        "--var".into(),
        format!("{SESSION_VAR}={}", req.session),
        "--add-to-session".into(),
        joining,
        "--var".into(),
        format!(
            "{SPAWN_VAR}={}",
            req.parent_window_id
                .filter(|id| *id != 0)
                .map_or("cli".to_string(), |id| id.to_string())
        ),
        "--var".into(),
        format!("agent_name={}", req.program),
        "--var".into(),
        format!("agent_status={STATUS_STARTING}"),
        "--var".into(),
        format!("agent_status_at={now}"),
    ];

    // No --tab-title unless asked: Claude Code writes what it is doing into
    // the title, and pinning it would trade that for the word "claude".
    if let Some(title) = req.title.filter(|t| !t.is_empty()) {
        args.extend(["--tab-title".into(), title.into()]);
    }

    // The parent's environment, for its PATH, minus its session identity.
    if let Some(parent) = req.parent_window_id.filter(|id| *id != 0)
        && find_window(state, parent).is_some()
    {
        args.extend([
            "--source-window".into(),
            format!("id:{parent}"),
            "--copy-env".into(),
        ]);
        for name in INHERITED_SESSION_ENV {
            args.extend(["--env".into(), name.into()]);
        }
    }

    // launch matches tabs, where id: is a tab id; window_id: means what we mean.
    if kind == "tab"
        && let Some(sibling) = sibling
    {
        args.extend(["--match".into(), format!("window_id:{sibling}")]);
    }

    if !req.focus {
        args.push("--dont-take-focus".into());
    }

    // --hold keeps the tab, and its last screen, after the agent exits.
    args.push("--hold".into());
    args.extend(argv.iter().cloned());
    args
}

/// Start an agent and hand back the window id it got.
pub fn spawn(kitty: &Kitty, req: &SpawnRequest) -> Option<i64> {
    let state = kitty.state().unwrap_or(Value::Null);
    let (argv, leftover) = agent_argv(req.program, req.prompt);
    let args = spawn_args(&state, req, &argv, agents::now_secs());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();

    let out = kitty.kitten(&refs, None)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        eprintln!(
            "{}",
            if err.is_empty() { "agents: failed to launch" } else { err }
        );
        return None;
    }
    let window_id: i64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;

    if let Some(prompt) = leftover {
        send_prompt(kitty, window_id, &prompt);
    }
    Some(window_id)
}

/// Window ids of agents stamped with this parent, for `list --mine`.
pub fn spawned_by(state: &Value, parent: &str) -> HashSet<i64> {
    if parent.is_empty() {
        return HashSet::new();
    }
    collect_agents(state, false)
        .into_iter()
        .filter(|agent| {
            find_window(state, agent.window_id)
                .and_then(|w| crate::py::as_object(w.get("user_vars")))
                .and_then(|vars| vars.get(SPAWN_VAR))
                .is_some_and(|v| crate::py::py_str(v) == parent)
        })
        .map(|agent| agent.window_id)
        .collect()
}

// --- worktrees ---------------------------------------------------------------

/// The main worktree of the repo `directory` is in, or "".
pub fn repo_root(directory: &str) -> String {
    worktrees(directory)
        .into_iter()
        .next()
        .map(|(path, _)| path)
        .unwrap_or_default()
}

/// Where this repo's worktrees already live, or `<repo>-worktrees` beside it.
/// Worktrees inside the repo (Claude Code's `.claude/worktrees`) don't count.
pub fn worktree_home(repo: &str) -> PathBuf {
    let root = PathBuf::from(repo);
    // Counter.most_common keeps first-seen order among ties.
    let mut parents: Vec<(PathBuf, usize)> = Vec::new();
    for (path, _) in worktrees(repo).into_iter().skip(1) {
        let path = PathBuf::from(path);
        if path.starts_with(&root) {
            continue;
        }
        let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
        match parents.iter_mut().find(|(p, _)| *p == parent) {
            Some((_, n)) => *n += 1,
            None => parents.push((parent, 1)),
        }
    }
    if let Some(max) = parents.iter().map(|(_, n)| *n).max() {
        return parents.into_iter().find(|(_, n)| *n == max).unwrap().0;
    }
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    root.parent()
        .unwrap_or(Path::new(""))
        .join(format!("{name}-worktrees"))
}

/// The `feature/` in `feature/dark-mode`, if the repo's HEAD has one.
pub fn branch_prefix(repo: &str) -> String {
    let head = read_lines("git", &["-C", repo, "rev-parse", "--abbrev-ref", "HEAD"]);
    let current = head.first().map(String::as_str).unwrap_or("");
    match current.split_once('/') {
        Some((prefix, _)) => format!("{prefix}/"),
        None => String::new(),
    }
}

pub fn branch_exists(repo: &str, branch: &str) -> bool {
    !read_lines(
        "git",
        &["-C", repo, "rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")],
    )
    .is_empty()
}

/// `(path, branch)` for a worktree called `name`, made if it isn't there.
/// Err carries the message to report.
pub fn ensure_worktree(
    repo: &str,
    name: &str,
    branch: Option<&str>,
) -> Result<(String, String), String> {
    for (path, existing) in worktrees(repo) {
        if Path::new(&path).file_name().is_some_and(|n| n == name) {
            return Ok((path, existing));
        }
    }

    let path = worktree_home(repo).join(name);
    if path.exists() {
        return Err(format!(
            "{} already exists and is not a worktree of {repo}",
            path.display()
        ));
    }

    let branch = match branch.filter(|b| !b.is_empty()) {
        Some(b) => b.to_string(),
        None => format!("{}{name}", branch_prefix(repo)),
    };
    let path_str = path.to_string_lossy().into_owned();
    let mut command = Command::new("git");
    command.args(["-C", repo, "worktree", "add", &path_str]);
    if branch_exists(repo, &branch) {
        command.arg(&branch);
    } else {
        command.args(["-b", &branch]);
    }
    let out = run_captured(command, Some(""), "kitty-agent")
        .ok_or_else(|| format!("failed to create worktree {path_str}"))?;
    if exit_code(&out) != 0 {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("failed to create worktree {path_str}")
        } else {
            err
        });
    }
    Ok((path_str, branch))
}

/// Names of a repo's worktrees, to tell afterwards whether one was created.
pub fn worktree_names(repo: &str) -> HashSet<String> {
    worktrees(repo)
        .into_iter()
        .filter_map(|(path, _)| {
            Path::new(&path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .collect()
}

/// The branch to report for a spawn: the worktree's, else HEAD's.
pub fn reported_branch(branch: &str, cwd: &str) -> String {
    if branch.is_empty() {
        git::branch_for_cwd(cwd)
    } else {
        branch.to_string()
    }
}

/// `os.path.realpath` of an expanded path, which `Path.resolve()` is when the
/// path may not exist.
pub fn resolve(path: &str) -> String {
    let expanded = git::expand_user(path);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir().unwrap_or_default().join(expanded)
    };
    if let Ok(real) = std::fs::canonicalize(&absolute) {
        return real.to_string_lossy().into_owned();
    }
    // Lexical normalisation for a path that doesn't exist yet.
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out.to_string_lossy().into_owned()
}

/// The basename `Path(p).name` gives.
pub fn path_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

