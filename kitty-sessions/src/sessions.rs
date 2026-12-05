//! Session files and the sessions open in kitty.
//!
//! The picker writes one `<name>.kitty-session` per session under
//! `$XDG_DATA_HOME/kitty-sessions`, rendered from `default.kitty-session`.
//! `tab_bar/session.py` (still Python, inside kitty) reads them back, so what
//! is written here must stay byte for byte what the Python wrote.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::agents::{SESSION_VAR, color};
use crate::git::{self, home};
use crate::py::{self, dicts, os_windows, truthy};
use crate::rc::{Kitty, exit_code};

pub const SESSION_SUFFIXES: [&str; 3] = [".kitty-session", ".kitty_session", ".session"];
pub const GENERATED_TEMPLATE_MARKER: &str = "# managed-by: kitty-zoxide-sessions\n";
pub const LEGACY_DEFAULT_TEMPLATE: &str = "new_tab @@session@@\ncd @@session-path@@ \nlaunch --title \"@@session@@\"\n\nnew_tab @@session@@\ncd @@session-path@@ \nlaunch --title \"@@session@@\"\n";
pub const MAIN_LISTEN_ON_ENV: &str = "KITTY_MAIN_LISTEN_ON";

/// `$XDG_DATA_HOME/kitty-sessions`, or `~/.local/share/kitty-sessions`.
pub fn session_dir() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(data_home) => PathBuf::from(data_home),
        None => home().join(".local").join("share"),
    }
    .join("kitty-sessions")
}

pub fn session_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.kitty-session"))
}

/// Every `*.kitty-session` in the directory, dotfiles included, sorted by
/// name as pathlib sorts them.
pub fn list_session_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".kitty-session"))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

/// `Path.stem`.
pub fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn strip_suffixes(name: &str) -> Option<&str> {
    SESSION_SUFFIXES
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
}

/// cycle-session.py and tab-picker.py's `normalize_session_name`:
/// `os.path.basename`, then a known suffix, else everything before the last dot.
pub fn normalize_name_basename(value: Option<&Value>) -> String {
    let Some(Value::String(text)) = value else {
        return String::new();
    };
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let name = text.rsplit('/').next().unwrap_or(text);
    if let Some(stripped) = strip_suffixes(name) {
        return stripped.to_string();
    }
    match name.rsplit_once('.') {
        Some((before, _)) => before.to_string(),
        None => name.to_string(),
    }
}

/// kitty-zoxide-sessions.py's `normalize_session_name`: `Path.name`, then a
/// known suffix, else `Path.stem`. Differs from the other on `.config`.
pub fn normalize_name_path(value: Option<&Value>) -> String {
    let Some(Value::String(text)) = value else {
        return String::new();
    };
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let name = Path::new(text)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(stripped) = strip_suffixes(&name) {
        return stripped.to_string();
    }
    if name.contains('.') {
        stem(Path::new(&name))
    } else {
        name
    }
}

// --- zoxide ------------------------------------------------------------------

/// `zoxide query -l`, or "" if it can't be run or fails (cycle-session's way).
pub fn zoxide_lenient() -> String {
    std::process::Command::new("zoxide")
        .args(["query", "-l"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// `zoxide query -l` the picker's way: stderr passes through, and failure is
/// a message to show.
pub fn zoxide_query() -> Result<String, String> {
    let out = std::process::Command::new("zoxide")
        .args(["query", "-l"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output();
    match out {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("kitty-zoxide-sessions: zoxide command not found".into())
        }
        Err(e) => Err(format!("kitty-zoxide-sessions: {e}")),
        Ok(out) if !out.status.success() => Err(format!(
            "kitty-zoxide-sessions: failed to query zoxide (exit code {})",
            exit_code(&out)
        )),
        Ok(out) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
    }
}

/// The non-empty lines of zoxide's output.
pub fn zoxide_paths(output: &str) -> Vec<String> {
    py::splitlines(output)
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn path_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Session-file stems plus the basename of every zoxide entry.
pub fn known_names(files: &[PathBuf], zoxide_paths: &[String]) -> HashSet<String> {
    let mut names: HashSet<String> = files.iter().map(|f| stem(f)).collect();
    names.extend(
        zoxide_paths
            .iter()
            .map(|p| path_name(p))
            .filter(|n| !n.is_empty()),
    );
    names
}

// --- which tab is in which session --------------------------------------------

fn window_session_var<'a>(
    tab: &'a Map<String, Value>,
) -> impl Iterator<Item = Option<&'a Value>> + 'a {
    dicts(tab, "windows").filter_map(|window| {
        py::as_object(window.get("user_vars")).map(|vars| vars.get(SESSION_VAR))
    })
}

/// cycle-session.py's `tab_session_name`: every source must be a known name.
pub fn tab_session_known(tab: &Map<String, Value>, known: &HashSet<String>) -> String {
    let name = normalize_name_basename(tab.get("session_name"));
    if !name.is_empty() && known.contains(&name) {
        return name;
    }
    for var in window_session_var(tab) {
        let name = normalize_name_basename(var);
        if !name.is_empty() && known.contains(&name) {
            return name;
        }
    }
    let name = normalize_name_basename(tab.get("title"));
    if known.contains(&name) {
        return name;
    }
    String::new()
}

/// tab-picker.py's `tab_session_name`: kitty's session, else the user var.
pub fn tab_session_any(tab: &Map<String, Value>) -> String {
    let name = normalize_name_basename(tab.get("session_name"));
    if !name.is_empty() {
        return name;
    }
    for var in window_session_var(tab) {
        let name = normalize_name_basename(var);
        if !name.is_empty() {
            return name;
        }
    }
    String::new()
}

/// kitty-zoxide-sessions.py's `infer_tab_session_name`: kitty's session or
/// the user var as they are; the tab title only when it is a known name.
pub fn infer_tab_session_name(tab: &Map<String, Value>, known: &HashSet<String>) -> String {
    let name = normalize_name_path(tab.get("session_name"));
    if !name.is_empty() {
        return name;
    }
    for var in window_session_var(tab) {
        let name = normalize_name_path(var);
        if !name.is_empty() {
            return name;
        }
    }
    let name = normalize_name_path(tab.get("title"));
    if known.contains(&name) {
        return name;
    }
    String::new()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionStats {
    pub is_open: bool,
    pub is_active: bool,
    pub tab_count: usize,
    pub pane_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSession {
    pub stats: SessionStats,
    pub tab_ids: Vec<i64>,
    pub active_tab_ids: Vec<i64>,
}

/// Which sessions an `ls` shows open, and their tabs, in first-seen order.
pub fn open_sessions_from_state(
    state: &Value,
    known: &HashSet<String>,
) -> Vec<(String, OpenSession)> {
    let mut sessions: Vec<(String, OpenSession)> = Vec::new();
    for os_window in os_windows(state) {
        for tab in dicts(os_window, "tabs") {
            let name = infer_tab_session_name(tab, known);
            if name.is_empty() {
                continue;
            }
            let Some(tab_id) = py::as_int(tab.get("id")) else {
                continue;
            };
            let panes = dicts(tab, "windows")
                .filter(|w| !truthy(w.get("is_self")))
                .count();

            let index = match sessions.iter().position(|(n, _)| *n == name) {
                Some(i) => i,
                None => {
                    sessions.push((
                        name,
                        OpenSession {
                            stats: SessionStats {
                                is_open: true,
                                is_active: false,
                                tab_count: 0,
                                pane_count: 0,
                            },
                            tab_ids: Vec::new(),
                            active_tab_ids: Vec::new(),
                        },
                    ));
                    sessions.len() - 1
                }
            };
            let open = &mut sessions[index].1;
            open.stats.tab_count += 1;
            open.stats.pane_count += panes;
            open.tab_ids.push(tab_id);
            if truthy(tab.get("is_focused")) || truthy(tab.get("is_active")) {
                open.stats.is_active = true;
                open.active_tab_ids.push(tab_id);
            }
        }
    }
    sessions
}

pub fn lookup<'a>(open: &'a [(String, OpenSession)], name: &str) -> Option<&'a OpenSession> {
    open.iter().find(|(n, _)| n == name).map(|(_, s)| s)
}

// --- picker entries ------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryType {
    Session,
    Path,
}

impl EntryType {
    pub fn key(self) -> &'static str {
        match self {
            EntryType::Session => "session",
            EntryType::Path => "path",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerEntry {
    pub entry_type: EntryType,
    pub session_name: String,
    pub session_file: PathBuf,
    pub session_path: Option<String>,
    pub stats: Option<SessionStats>,
    pub branch: Option<String>,
    pub display_label: String,
    pub selection_key: String,
}

/// How labels are drawn.
#[derive(Debug, Clone, Copy)]
pub struct Labels {
    pub ansi: bool,
}

impl Labels {
    fn color(&self, text: &str, code: &str) -> String {
        color(text, code, self.ansi)
    }

    pub fn format_counts(&self, stats: &SessionStats) -> String {
        let tabs = self.color("󰇘", "2;36");
        let panes = self.color("󰖯", "2;36");
        let counts = format!("{tabs} {}  {panes} {}", stats.tab_count, stats.pane_count);
        if self.ansi {
            self.color(&counts, "2")
        } else {
            counts
        }
    }

    pub fn format_branch(&self, branch: Option<&str>) -> String {
        match branch.filter(|b| !b.is_empty()) {
            None => String::new(),
            Some(branch) => {
                let text = format!(" {branch}");
                format!(
                    "  {}",
                    if self.ansi {
                        self.color(&text, "2;35")
                    } else {
                        text
                    }
                )
            }
        }
    }

    pub fn format_entry_label(
        &self,
        entry_type: EntryType,
        name: &str,
        path: Option<&str>,
        stats: Option<&SessionStats>,
        branch: Option<&str>,
    ) -> String {
        let suffix = self.format_branch(branch);
        if let Some(stats) = stats.filter(|s| s.is_active) {
            let icon = self.color("󰆍", "1;32");
            return format!("{icon} {name}  {}{suffix}", self.format_counts(stats));
        }
        if let Some(stats) = stats.filter(|s| s.is_open) {
            let icon = self.color("󰖲", "1;34");
            return format!("{icon} {name}  {}{suffix}", self.format_counts(stats));
        }
        if entry_type == EntryType::Session {
            let icon = self.color("󰆓", "1;33");
            return format!("{icon} {name}{suffix}");
        }
        let icon = self.color("󰉋", "1;35");
        let context = self.color(&shorten_path(path.unwrap_or(name)), "2;37");
        format!("{icon} {name}  {context}{suffix}")
    }
}

/// `~/a/b` for a path under home, else the root plus the last two parts.
pub fn shorten_path(value: &str) -> String {
    let path = git::expand_user(value);
    let home = home();
    let (prefix, parts): (String, Vec<String>) = match path.strip_prefix(&home) {
        Ok(relative) => ("~".into(), components(relative)),
        Err(_) => {
            let mut parts = components(&path);
            if parts.is_empty() {
                (path.to_string_lossy().into_owned(), parts)
            } else {
                let first = parts.remove(0);
                (first, parts)
            }
        }
    };
    if parts.is_empty() {
        return prefix;
    }
    let keep = if parts.len() <= 2 { &parts[..] } else { &parts[parts.len() - 2..] };
    let mut out = PathBuf::from(prefix);
    for part in keep {
        out.push(part);
    }
    out.to_string_lossy().into_owned()
}

/// `PurePath.parts`.
fn components(path: &Path) -> Vec<String> {
    path.components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

fn entry_rank(entry: &PickerEntry) -> u8 {
    match entry.stats {
        Some(s) if s.is_active => 0,
        Some(s) if s.is_open => 1,
        _ if entry.entry_type == EntryType::Session => 2,
        _ => 3,
    }
}

/// Saved sessions, then every zoxide directory without one; active first,
/// then open, then saved, then directories, each by name.
pub fn build_entries(
    labels: Labels,
    dir: &Path,
    files: &[PathBuf],
    zoxide_paths: &[String],
    open: &[(String, OpenSession)],
) -> Vec<PickerEntry> {
    let mut entries = Vec::new();
    let saved: HashSet<String> = files.iter().map(|f| stem(f)).collect();
    let mut by_name: HashMap<String, &str> = HashMap::new();
    for path in zoxide_paths {
        by_name.entry(path_name(path)).or_insert(path);
    }

    for file in files {
        let name = stem(file);
        let stats = lookup(open, &name).map(|o| o.stats);
        let branch = git::branch_at(by_name.get(&name).copied());
        entries.push(PickerEntry {
            entry_type: EntryType::Session,
            display_label: labels.format_entry_label(
                EntryType::Session,
                &name,
                None,
                stats.as_ref(),
                branch.as_deref(),
            ),
            selection_key: format!("session:{}", file.display()),
            session_name: name,
            session_file: file.clone(),
            session_path: None,
            stats,
            branch,
        });
    }

    for path in zoxide_paths {
        let name = path_name(path);
        if saved.contains(&name) {
            continue;
        }
        let stats = lookup(open, &name).map(|o| o.stats);
        let branch = git::branch_at(Some(path));
        entries.push(PickerEntry {
            entry_type: EntryType::Path,
            display_label: labels.format_entry_label(
                EntryType::Path,
                &name,
                Some(path),
                stats.as_ref(),
                branch.as_deref(),
            ),
            selection_key: format!("path:{path}"),
            session_file: session_file(dir, &name),
            session_name: name,
            session_path: Some(path.clone()),
            stats,
            branch,
        });
    }

    entries.sort_by(|a, b| {
        (entry_rank(a), &a.session_name).cmp(&(entry_rank(b), &b.session_name))
    });
    entries
}

// --- writing session files -------------------------------------------------------

/// `new_os_window` or `new_tab`, for the template's `@@open-directive@@`.
pub fn open_directive(target_window: bool) -> &'static str {
    if target_window { "new_os_window" } else { "new_tab" }
}

pub fn render_template(template: &str, target_window: bool, path: &str, name: &str) -> String {
    template
        .replace("@@open-directive@@", open_directive(target_window))
        .replace("@@session-path@@", path)
        .replace("@@session@@", name)
}

/// Whether a file on disk is one the picker wrote, and may refresh.
pub fn is_managed(existing: &str, target_window: bool, path: &str, name: &str) -> bool {
    existing.starts_with(GENERATED_TEMPLATE_MARKER)
        || existing == render_template(LEGACY_DEFAULT_TEMPLATE, target_window, path, name)
}

/// The default template shipped beside the scripts.
pub fn default_template_path() -> PathBuf {
    home()
        .join(".config")
        .join("kitty")
        .join("session-management")
        .join("default.kitty-session")
}

/// The first template that can be read, and a message for every candidate
/// that couldn't be, in the order they were tried (a custom template that
/// fails is reported even when the default then works).
pub fn read_template(custom: Option<&Path>, default: &Path) -> (Option<String>, Vec<String>) {
    let mut errors = Vec::new();
    for candidate in custom.into_iter().chain(std::iter::once(default)) {
        match std::fs::read_to_string(candidate) {
            Ok(text) => return (Some(text), errors),
            Err(e) => errors.push(format!(
                "kitty-zoxide-sessions: failed to read template file '{}' ({})",
                candidate.display(),
                py_os_error(&e, candidate)
            )),
        }
    }
    (None, errors)
}

/// What `ensure_session_file` did, for the debug log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ensured {
    Unchanged,
    KeptUserFile,
    Refreshed,
    Created,
}

/// Write the session file for `name` if it is missing, or refresh it if the
/// picker wrote it and the template has changed. A file someone edited by
/// hand is left alone. Err carries messages to report.
pub fn ensure_session_file(
    dir: &Path,
    name: &str,
    path: &str,
    target_window: bool,
    template: &str,
) -> Result<(PathBuf, Ensured), String> {
    let file = session_file(dir, name);
    let data = render_template(template, target_window, path, name);
    let mut outcome = Ensured::Created;

    if file.exists() {
        let existing = std::fs::read_to_string(&file).map_err(|e| {
            format!(
                "kitty-zoxide-sessions: failed to read session file '{}' ({})",
                file.display(),
                py_os_error(&e, &file)
            )
        })?;
        if existing == data {
            return Ok((file, Ensured::Unchanged));
        }
        if !is_managed(&existing, target_window, path, name) {
            return Ok((file, Ensured::KeptUserFile));
        }
        outcome = Ensured::Refreshed;
    }

    std::fs::write(&file, &data).map_err(|e| {
        format!(
            "kitty-zoxide-sessions: failed to write session file ({})",
            py_os_error(&e, &file)
        )
    })?;
    Ok((file, outcome))
}

/// An OSError as Python prints it: `[Errno 2] No such file or directory: 'x'`.
pub fn py_os_error(e: &std::io::Error, path: &Path) -> String {
    let message = e.to_string();
    // std appends " (os error N)" to the strerror text.
    let text = message
        .rsplit_once(" (os error")
        .map_or(message.as_str(), |(text, _)| text);
    match e.raw_os_error() {
        Some(code) => format!("[Errno {code}] {text}: '{}'", path.display()),
        None => message,
    }
}

/// Where you are among the open sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFocus {
    /// The session you were last in: the active tab of the OS window kitty
    /// says had focus last. `""` if that tab is in no session.
    pub current: String,
    /// For each open session, the window to show or raise: the active window
    /// of its active tab, else of the first tab found.
    pub windows: HashMap<String, i64>,
}

/// kitty's "active" flag can't say which session is current on its own: with
/// each session in an OS window of its own, every open session's tab is
/// active. kitty does remember which OS window had focus last, the one you
/// left to open a picker. `known` is [`known_names`].
pub fn session_focus(state: &Value, known: &HashSet<String>) -> SessionFocus {
    let mut focus = SessionFocus::default();
    for os_window in os_windows(state) {
        for tab in dicts(os_window, "tabs") {
            let name = infer_tab_session_name(tab, known);
            if name.is_empty() {
                continue;
            }
            let active = truthy(tab.get("is_active"));
            if active && truthy(os_window.get("last_focused")) {
                focus.current = name.clone();
            }
            // The active tab's window wins over whatever tab came first.
            if focus.windows.contains_key(&name) && !active {
                continue;
            }
            let windows: Vec<_> = dicts(tab, "windows").collect();
            let window = windows.iter().find(|w| truthy(w.get("is_active"))).or(windows.first());
            if let Some(id) = window.and_then(|w| py::as_int(w.get("id"))) {
                focus.windows.insert(name, id);
            }
        }
    }
    focus
}

// --- acting on sessions ----------------------------------------------------------

/// Open (or switch to) the session in `file`.
pub fn goto_session(kitty: &Kitty, file: &Path) -> Option<std::process::Output> {
    let file = file.to_string_lossy();
    kitty.kitten(&["action", "goto_session", &file], None)
}

/// The name a picker entry opens under, and the directory its session file is
/// written from: a session file's own name, with the directory zoxide knows by
/// that name if any (the first one, as the picker's lookup takes it); a zoxide
/// path's name and path.
pub fn entry_target(entry: &PickerEntry, zoxide_paths: &[String]) -> (String, Option<String>) {
    match entry.entry_type {
        EntryType::Session => {
            let name = stem(&entry.session_file);
            let path = zoxide_paths.iter().find(|p| path_name(p) == name).cloned();
            (name, path)
        }
        EntryType::Path => (entry.session_name.clone(), entry.session_path.clone()),
    }
}

/// A session file ready to open.
pub struct Prepared {
    pub file: PathBuf,
    /// What happened to the file; None when there was no directory to write
    /// it from and the entry's own file is used as it is.
    pub ensured: Option<Ensured>,
    /// Template candidates that couldn't be read, though one later could.
    pub warnings: Vec<String>,
}

/// Write or refresh the session file for `name` from the template when there
/// is a directory (`path`) to write it from; otherwise use `fallback`, the
/// file already on disk. Err holds every message to report, in order.
pub fn prepare_session_file(
    dir: &Path,
    name: &str,
    path: Option<&str>,
    fallback: &Path,
    target_window: bool,
    template: Option<&Path>,
) -> Result<Prepared, Vec<String>> {
    let Some(path) = path else {
        return Ok(Prepared {
            file: fallback.to_path_buf(),
            ensured: None,
            warnings: Vec::new(),
        });
    };
    let (text, mut messages) = read_template(template, &default_template_path());
    let Some(text) = text else {
        return Err(messages);
    };
    match ensure_session_file(dir, name, path, target_window, &text) {
        Ok((file, ensured)) => Ok(Prepared {
            file,
            ensured: Some(ensured),
            warnings: messages,
        }),
        Err(message) => {
            messages.push(message);
            Err(messages)
        }
    }
}

/// What a session picker's Enter does: write or refresh the session file in
/// [`session_dir`] from the default template when `path` (the directory) is
/// known, then `goto_session` in `kitty`, the main instance. With `kitty`
/// None, no kitty is running, so one is started on the file instead
/// (`kitty --session`, detached). Returns the session file opened.
///
/// `session_file` is the entry's own file, used as it is when there's no
/// `path`; `name` and `path` are [`entry_target`]'s. Raising the window is
/// the caller's business.
pub fn open_session(
    kitty: Option<&Kitty>,
    name: &str,
    path: Option<&str>,
    session_file: &Path,
    target_window: bool,
) -> Result<PathBuf, String> {
    let path = path.filter(|p| !p.is_empty());
    let dir = session_dir();
    if path.is_some() {
        std::fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "kitty-zoxide-sessions: failed to create session directory ({})",
                py_os_error(&e, &dir)
            )
        })?;
    }
    let file = prepare_session_file(&dir, name, path, session_file, target_window, None)
        .map_err(|messages| messages.join("\n"))?
        .file;

    let Some(kitty) = kitty else {
        use std::os::unix::process::CommandExt;
        std::process::Command::new("kitty")
            .arg("--session")
            .arg(&file)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("kitty --session {}: {e}", file.display()))?;
        return Ok(file);
    };
    match goto_session(kitty, &file) {
        None => Err("kitty-zoxide-sessions: could not run kitten for goto_session".into()),
        Some(out) if out.status.success() => Ok(file),
        Some(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() {
                format!("kitty-zoxide-sessions: goto_session failed ({})", out.status)
            } else {
                err
            })
        }
    }
}

/// Close every tab of an open session, the active ones last.
pub fn close_open_session(kitty: &Kitty, name: &str, open: &OpenSession) -> Result<(), (i32, String)> {
    if open.tab_ids.is_empty() {
        return Err((
            1,
            format!("kitty-zoxide-sessions: no open tabs found for session '{name}'"),
        ));
    }
    let active: HashSet<i64> = open.active_tab_ids.iter().copied().collect();
    let ordered = open
        .tab_ids
        .iter()
        .filter(|id| !active.contains(id))
        .chain(open.tab_ids.iter().filter(|id| active.contains(id)));
    for tab_id in ordered {
        let matcher = format!("id:{tab_id}");
        let Some(out) = kitty.kitten(&["close-tab", "--match", &matcher], None) else {
            return Err((1, String::new()));
        };
        let code = exit_code(&out);
        if code != 0 {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let err = if err.is_empty() {
                format!("failed to close tab {tab_id}")
            } else {
                err
            };
            return Err((code, format!("kitty-zoxide-sessions: {err}")));
        }
    }
    Ok(())
}

/// The main instance's socket, found in `/proc/net/unix` (or `/tmp/mykitty-*`
/// on macOS), skipping our own pid. Returns the address and, when more than
/// one instance was found, the warning to print.
pub fn discover_main_listen_on(self_pid: Option<u32>) -> (Option<String>, Option<String>) {
    // Keyed by pid: a socket has one line per connected client as well as
    // the listener, all with the same name.
    let mut candidates: Vec<(u32, String)> = Vec::new();
    fn add(candidates: &mut Vec<(u32, String)>, pid: u32, address: String) {
        match candidates.iter_mut().find(|(p, _)| *p == pid) {
            Some(slot) => slot.1 = address,
            None => candidates.push((pid, address)),
        }
    }

    if let Ok(text) = std::fs::read_to_string("/proc/net/unix") {
        for line in text.lines() {
            let name = line.rsplit(' ').next().unwrap_or("");
            if let Some(pid) = name.strip_prefix("@kitty-")
                && py::is_digits(pid)
                && let Ok(pid) = pid.parse()
            {
                add(&mut candidates, pid, format!("unix:{name}"));
            }
        }
    }

    if candidates.is_empty()
        && let Ok(entries) = std::fs::read_dir("/tmp")
    {
        let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if let Some(pid) = name.strip_prefix("mykitty-")
                && py::is_digits(pid)
                && let Ok(pid) = pid.parse()
            {
                add(&mut candidates, pid, format!("unix:{}", path.display()));
            }
        }
    }

    let others: Vec<String> = candidates
        .iter()
        .filter(|(pid, _)| Some(*pid) != self_pid)
        .map(|(_, a)| a.clone())
        .collect();
    let pool = if others.is_empty() {
        candidates.into_iter().map(|(_, a)| a).collect()
    } else {
        others
    };
    let first = pool.first().cloned();
    let warning = (pool.len() > 1).then(|| {
        format!(
            "kitty-zoxide-sessions: multiple kitty instances found; using {}. Set {MAIN_LISTEN_ON_ENV} to disambiguate.",
            pool[0]
        )
    });
    (first, warning)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names() {
        assert_eq!(normalize_name_basename(Some(&json!(".config"))), "");
        assert_eq!(normalize_name_path(Some(&json!(".config"))), ".config");
        assert_eq!(normalize_name_basename(Some(&json!("/x/a.kitty-session"))), "a");
        assert_eq!(normalize_name_path(Some(&json!("a.b"))), "a");
        assert_eq!(normalize_name_path(Some(&json!(" foo/ "))), "foo");
        assert_eq!(normalize_name_basename(Some(&json!("foo/"))), "");
        assert_eq!(normalize_name_path(Some(&json!(3))), "");
    }

    #[test]
    fn templates() {
        let t = "# managed-by: kitty-zoxide-sessions\n@@open-directive@@\ncd @@session-path@@\nlaunch --var kitty_zoxide_session=@@session@@\n";
        assert_eq!(
            render_template(t, true, "/p/x", "x"),
            "# managed-by: kitty-zoxide-sessions\nnew_os_window\ncd /p/x\nlaunch --var kitty_zoxide_session=x\n"
        );
    }

    #[test]
    fn short_paths() {
        let home = home().to_string_lossy().into_owned();
        assert_eq!(shorten_path(&home), "~");
        assert_eq!(shorten_path(&format!("{home}/a/b/c")), "~/b/c");
        assert_eq!(shorten_path("/usr/share/x/y"), "/x/y");
        assert_eq!(shorten_path("/usr"), "/usr");
    }
}
