//! `kitty-sessions sessions`: kitty-zoxide-sessions.py. Open, edit, close or
//! delete a kitty session, picked from saved session files and zoxide.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use kitty_sessions::log::Log;
use kitty_sessions::rc::exit_code;
use kitty_sessions::sessions::{self, EntryType, Ensured, Labels, MAIN_LISTEN_ON_ENV};
use kitty_sessions::{Kitty, fzf, git, py};

use super::*;

const PROG: &str = "kitty-zoxide-sessions";
const HELP: &str = "usage: kitty-zoxide-sessions [-h] [-d] [-e] [-D] [--delete-all] [--ansi] [-c]
                             [-t TEMPLATE] [--target {window,tab}]
                             [--main-listen-on MAIN_LISTEN_ON]

Launch a kitty session from zoxide entries.

options:
  -h, --help            show this help message and exit
  -d, --debug           Enable debug logging
  -e, --edit            Edit session file
  -D, --delete          Delete a session file
  --delete-all          Delete all session files
  --ansi                Enable ANSI formatting in fzf
  -c, --auto-close      Close window on selection
  -t, --template TEMPLATE
                        Path to a custom kitty session template
  --target {window,tab}
                        Open the session in a new OS window or as a tab in the
                        current window (default: tab)
  --main-listen-on MAIN_LISTEN_ON
                        Remote-control socket of the main kitty instance to
                        drive (e.g. 'unix:@kitty-1234'), or 'auto' to discover
                        it. Use this when running the picker inside the quick-
                        access dropdown so sessions open in the main instance.
                        Overridable via KITTY_MAIN_LISTEN_ON.

For more information about kitty sessions visit: https://sw.kovidgoyal.net/kitty/sessions/
";
const USAGE: &str = "usage: kitty-zoxide-sessions [-h] [-d] [-e] [-D] [--delete-all] [--ansi] [-c]
                             [-t TEMPLATE] [--target {window,tab}]
                             [--main-listen-on MAIN_LISTEN_ON]";

struct Ctx {
    dir: PathBuf,
    log: Log,
    debug: bool,
    ansi: bool,
    template: Option<PathBuf>,
    target_window: bool,
    kitty: Kitty,
}

impl Ctx {
    /// Print and log, as the Python's `emit` does.
    fn emit(&self, message: &str) {
        println!("{message}");
        self.log.info(message);
    }

    fn emit_err(&self, message: &str) {
        eprintln!("{message}");
        self.log.error(message);
    }

    fn debug(&self, message: &str) {
        if self.debug {
            self.log.debug(message);
        }
    }

    fn no_selection(&self) -> i32 {
        self.emit_err("No session selected");
        self.emit_err(HELP);
        1
    }
}

/// `input(prompt)`: the prompt on stdout, a line from stdin, None at EOF.
fn input(prompt: &str) -> Option<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
    }
}

/// `shlex.split` in POSIX mode, for `$EDITOR`.
fn shlex_split(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    word.push(c);
                }
            }
            '"' => {
                in_word = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('"' | '\\' | '$' | '`' | '\n')) => {
                            word.push(chars.next().unwrap_or_default());
                        }
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(c) = chars.next() {
                    word.push(c);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '#' if !in_word => break,
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

fn fzf_select(ctx: &Ctx, input: &str, args: &[&str]) -> Result<String, i32> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    match fzf::run(fzf::command(ctx.ansi, &fzf::UI_ARGS, &args), input) {
        Err(_) => {
            ctx.emit_err("kitty-zoxide-sessions: fzf command not found");
            Err(1)
        }
        Ok(picked) if picked.code != 0 => Err(2),
        Ok(picked) => Ok(picked.stdout),
    }
}

// --- delete ------------------------------------------------------------------------

fn delete_all(ctx: &Ctx) -> i32 {
    let files = sessions::list_session_files(&ctx.dir);
    if files.is_empty() {
        ctx.emit_err("kitty-zoxide-sessions: no session files to delete");
        return 1;
    }
    ctx.emit("This will delete all kitty session files.");
    let yes = input("Type 'yes' to continue: ").is_some_and(|r| r.trim().to_lowercase() == "yes");
    if !yes {
        ctx.emit_err("Delete all cancelled");
        return 1;
    }
    let mut failed = false;
    for file in &files {
        if let Err(e) = std::fs::remove_file(file) {
            ctx.emit_err(&format!(
                "kitty-zoxide-sessions: failed to delete session file '{}' ({})",
                file.display(),
                sessions::py_os_error(&e, file)
            ));
            failed = true;
        }
    }
    if failed {
        return 1;
    }
    let msg = "Deleted all sessions files";
    ctx.emit(msg);
    ctx.debug(msg);
    0
}

fn delete_one(ctx: &Ctx) -> i32 {
    let files = sessions::list_session_files(&ctx.dir);
    if files.is_empty() {
        ctx.emit_err("kitty-zoxide-sessions: no session files to delete");
        return 1;
    }
    let candidates = files.iter().map(|f| sessions::stem(f)).collect::<Vec<_>>().join("\n");
    let name = match fzf_select(ctx, &candidates, &["--no-sort", "--prompt", "delete session > "]) {
        Ok(out) => out.trim().to_string(),
        Err(code) => return code,
    };
    if name.is_empty() {
        return ctx.no_selection();
    }
    let file = sessions::session_file(&ctx.dir, &name);
    if let Err(e) = std::fs::remove_file(&file) {
        ctx.emit_err(&format!(
            "kitty-zoxide-sessions: failed to delete session file '{}' ({})",
            file.display(),
            sessions::py_os_error(&e, &file)
        ));
        return 1;
    }
    ctx.emit(&format!("Deleted session: {name}"));
    ctx.debug(&format!("Deleted session file: {}", file.display()));
    0
}

// --- pick and open (or edit) --------------------------------------------------------

/// Write or refresh the session file, reporting as the Python does.
fn ensure_file(ctx: &Ctx, name: &str, path: &str) -> Result<PathBuf, i32> {
    let (template, errors) =
        sessions::read_template(ctx.template.as_deref(), &sessions::default_template_path());
    for e in errors {
        ctx.emit_err(&e);
    }
    let Some(template) = template else {
        return Err(1);
    };

    match sessions::ensure_session_file(&ctx.dir, name, path, ctx.target_window, &template) {
        Err(message) => {
            ctx.emit_err(&message);
            Err(1)
        }
        Ok((file, outcome)) => {
            match outcome {
                Ensured::Unchanged | Ensured::KeptUserFile => {}
                Ensured::Refreshed => {
                    ctx.debug(&format!("Refreshing managed session file: {}", file.display()));
                    ctx.debug(&format!("Creating session file: {}", file.display()));
                }
                Ensured::Created => {
                    ctx.debug(&format!("Creating session file: {}", file.display()));
                }
            }
            Ok(file)
        }
    }
}

fn confirm_close(name: &str, is_active: bool) -> bool {
    let prompt = if is_active {
        format!("Close active session '{name}'? [y/N]: ")
    } else {
        format!("Close session '{name}'? [y/N]: ")
    };
    input(&prompt).is_some_and(|r| matches!(r.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn launch_editor(ctx: &Ctx, file: &Path) -> i32 {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nvim".into());
    let mut parts = if editor.is_empty() {
        vec!["nvim".to_string()]
    } else {
        shlex_split(&editor)
    };
    parts.push(file.to_string_lossy().into_owned());
    match std::process::Command::new(&parts[0]).args(&parts[1..]).status() {
        Ok(status) => kitty_sessions::rc::status_code(status),
        Err(_) => {
            ctx.emit_err(&format!("kitty-zoxide-sessions: editor '{}' not found", parts[0]));
            1
        }
    }
}

fn pick(ctx: &Ctx, editing: bool) -> i32 {
    let output = match sessions::zoxide_query() {
        Ok(output) => output,
        Err(message) => {
            ctx.emit_err(&message);
            return 1;
        }
    };
    let paths = sessions::zoxide_paths(&output);
    let mut by_name: std::collections::HashMap<String, String> = Default::default();
    for path in &paths {
        by_name.entry(sessions::path_name(path)).or_insert_with(|| path.clone());
    }

    if let Err(e) = std::fs::create_dir_all(&ctx.dir) {
        ctx.emit_err(&format!(
            "kitty-zoxide-sessions: failed to create session directory ({})",
            sessions::py_os_error(&e, &ctx.dir)
        ));
        return 1;
    }

    let files = sessions::list_session_files(&ctx.dir);
    let mut known: std::collections::HashSet<String> =
        files.iter().map(|f| sessions::stem(f)).collect();
    known.extend(paths.iter().map(|p| sessions::path_name(p)));

    let open = match ctx.kitty.try_state(&[]) {
        Ok(state) => sessions::open_sessions_from_state(&state, &known),
        Err(e) => {
            if !e.is_empty() && ctx.debug {
                ctx.log.debug(&format!("Failed to query live kitty state: {e}"));
            }
            Vec::new()
        }
    };
    let entries = sessions::build_entries(Labels { ansi: ctx.ansi }, &ctx.dir, &files, &paths, &open);

    let candidates = entries
        .iter()
        .map(|e| format!("{}\t{}", e.display_label, e.selection_key))
        .collect::<Vec<_>>()
        .join("\n");
    if candidates.is_empty() {
        ctx.emit_err("kitty-zoxide-sessions: no sessions found");
        return 1;
    }

    let out = match fzf_select(
        ctx,
        &candidates,
        &[
            "--no-sort",
            "--expect",
            "enter,ctrl-x",
            "--delimiter",
            "\t",
            "--with-nth",
            "1",
            "--header",
            "Enter open  Ctrl-X close open session",
            "--prompt",
            "session > ",
        ],
    ) {
        Ok(out) => out,
        Err(code) => return code,
    };
    let lines = py::splitlines(&out);
    if lines.is_empty() {
        return ctx.no_selection();
    }
    let key = lines[0].trim();
    let selection = lines.get(1).map(|s| s.trim()).unwrap_or("");
    if selection.is_empty() {
        return ctx.no_selection();
    }

    let selection_key = selection.rsplit_once('\t').map_or(selection, |(_, k)| k);
    let Some(entry) = entries.iter().find(|e| e.selection_key == selection_key) else {
        ctx.emit_err("kitty-zoxide-sessions: selection could not be resolved");
        return 1;
    };

    if key == "ctrl-x" {
        let Some(open_session) = sessions::lookup(&open, &entry.session_name) else {
            ctx.emit_err("kitty-zoxide-sessions: only open sessions can be closed");
            return 1;
        };
        if !confirm_close(&entry.session_name, open_session.stats.is_active) {
            ctx.emit_err("Close cancelled");
            return 1;
        }
        return match sessions::close_open_session(&ctx.kitty, &entry.session_name, open_session) {
            Ok(()) => 0,
            Err((code, message)) => {
                if !message.is_empty() {
                    ctx.emit_err(&message);
                }
                code
            }
        };
    }

    let (name, path) = match entry.entry_type {
        EntryType::Session => {
            let name = sessions::stem(&entry.session_file);
            let path = by_name.get(&name).cloned();
            (name, path)
        }
        EntryType::Path => (entry.session_name.clone(), entry.session_path.clone()),
    };
    let mut file = Ok(entry.session_file.clone());
    if let Some(path) = &path {
        file = ensure_file(ctx, &name, path);
    }
    ctx.debug(&format!(
        "Variables set: session={name} path={}",
        path.as_deref().filter(|p| !p.is_empty()).unwrap_or("n/a")
    ));
    let file = match file {
        Ok(file) => file,
        Err(code) => return code,
    };
    ctx.debug(&format!(
        "Opening:{} editing={}",
        file.display(),
        if editing { "yes" } else { "" }
    ));

    if editing {
        return launch_editor(ctx, &file);
    }
    match sessions::goto_session(&ctx.kitty, &file) {
        None => 1,
        Some(out) => exit_code(&out),
    }
}

// --- wiring -------------------------------------------------------------------------

/// `--main-listen-on` (or `$KITTY_MAIN_LISTEN_ON`) as an address, `auto`
/// discovered from `/proc/net/unix`.
fn resolve_main_listen_on(value: Option<&str>, log: &Log) -> Option<String> {
    let env = std::env::var(MAIN_LISTEN_ON_ENV).ok();
    let value = value.filter(|v| !v.is_empty()).or(env.as_deref()).filter(|v| !v.is_empty())?;
    if value != "auto" {
        return Some(value.to_string());
    }
    let self_pid = std::env::var("KITTY_PID")
        .ok()
        .filter(|p| py::is_digits(p))
        .and_then(|p| p.parse().ok());
    let (address, warning) = sessions::discover_main_listen_on(self_pid);
    if let Some(warning) = warning {
        eprintln!("{warning}");
        log.error(&warning);
    }
    address
}

pub fn main(args: Vec<OsString>) -> i32 {
    let dir = sessions::session_dir();
    let log = Log::open(&dir, "kitty-zoxide-sessions.log");

    let (mut debug, mut edit, mut delete, mut delete_all_flag) = (false, false, false, false);
    let (mut ansi, mut auto_close) = (false, false);
    let mut template: Option<String> = None;
    let mut target = "tab".to_string();
    let mut main_listen_on: Option<String> = None;

    // argparse's SystemExit is caught and turned into 1, help included.
    let fail = |e: String| {
        eprintln!("{USAGE}\n{PROG}: error: {e}");
        1
    };
    let mut p = parser(args);
    loop {
        match p.next() {
            Ok(Some(Short('d') | Long("debug"))) => debug = true,
            Ok(Some(Short('e') | Long("edit"))) => edit = true,
            Ok(Some(Short('D') | Long("delete"))) => delete = true,
            Ok(Some(Long("delete-all"))) => delete_all_flag = true,
            Ok(Some(Long("ansi"))) => ansi = true,
            Ok(Some(Short('c') | Long("auto-close"))) => auto_close = true,
            Ok(Some(Short('t') | Long("template"))) => match string(&mut p) {
                Ok(v) => template = Some(v),
                Err(e) => return fail(e.to_string()),
            },
            Ok(Some(Long("target"))) => match string(&mut p) {
                Ok(v) if v == "window" || v == "tab" => target = v,
                Ok(v) => {
                    return fail(format!(
                        "argument --target: invalid choice: '{v}' (choose from window, tab)"
                    ));
                }
                Err(e) => return fail(e.to_string()),
            },
            Ok(Some(Long("main-listen-on"))) => match string(&mut p) {
                Ok(v) => main_listen_on = Some(v),
                Err(e) => return fail(e.to_string()),
            },
            Ok(Some(Short('h') | Long("help"))) => {
                print!("{HELP}");
                return 1;
            }
            Ok(Some(other)) => return fail(other.unexpected().to_string()),
            Ok(None) => break,
            Err(e) => return fail(e.to_string()),
        }
    }

    let remote_to = resolve_main_listen_on(main_listen_on.as_deref(), &log);
    let launcher = std::env::var("KITTY_WINDOW_ID").ok();

    let ctx = Ctx {
        kitty: match &remote_to {
            Some(address) => Kitty::with_address(PROG, address),
            None => Kitty::new(PROG),
        },
        dir,
        log,
        debug,
        ansi,
        template: template.filter(|t| !t.is_empty()).map(|t| git::expand_user(&t)),
        target_window: target == "window",
    };

    if edit && (delete || delete_all_flag) {
        ctx.emit_err("kitty-zoxide-sessions: cannot use --edit with delete options");
        return 1;
    }
    if delete && delete_all_flag {
        ctx.emit_err("kitty-zoxide-sessions: cannot use --delete with --delete-all");
        return 1;
    }

    let code = if delete_all_flag {
        delete_all(&ctx)
    } else if delete {
        delete_one(&ctx)
    } else {
        pick(&ctx, edit)
    };
    if auto_close {
        close_launcher_window(launcher.as_deref());
    }
    code
}

#[cfg(test)]
mod tests {
    use super::shlex_split;

    #[test]
    fn editor_words() {
        assert_eq!(shlex_split("nvim"), vec!["nvim"]);
        assert_eq!(shlex_split("code --wait"), vec!["code", "--wait"]);
        assert_eq!(shlex_split("'my editor' -x \"a b\""), vec!["my editor", "-x", "a b"]);
    }
}
