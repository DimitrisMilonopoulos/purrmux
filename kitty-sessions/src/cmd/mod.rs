//! One module per Python script, plus the argument plumbing they share.

pub mod agent;
pub mod attention;
pub mod cycle;
pub mod debug;
pub mod mcp;
pub mod overview;
pub mod sessions;
pub mod tabs;
pub mod tool_tab;

use std::ffi::OsString;

pub use lexopt::prelude::*;

/// An argparse-shaped usage error: usage on stderr, exit 2.
pub fn usage_error(prog: &str, usage: &str, error: impl std::fmt::Display) -> i32 {
    eprintln!("{usage}\n{prog}: error: {}", argparse_wording(&error.to_string()));
    2
}

/// lexopt's words for a usage error, in argparse's.
fn argparse_wording(message: &str) -> String {
    if let Some(option) = message
        .strip_prefix("missing argument for option '")
        .and_then(|rest| rest.strip_suffix('\''))
    {
        return format!("argument {option}: expected one argument");
    }
    // `--flag=value` on a flag that takes none.
    if let Some((option, value)) = message
        .strip_prefix("unexpected argument for option '")
        .and_then(|rest| rest.split_once("': "))
    {
        let value = value.trim_matches('"');
        return format!("argument {option}: ignored explicit argument '{value}'");
    }
    message.to_string()
}

/// A flag or argument no parser arm matched, as argparse would print it.
pub struct Stray {
    text: String,
    long: bool,
}

/// Describe what a parser didn't recognise. Taken by reference and returned
/// owned, so the parser is free again for [`Extras::add`].
pub fn stray(arg: &lexopt::Arg) -> Stray {
    match arg {
        Short(c) => Stray { text: format!("-{c}"), long: false },
        Long(name) => Stray { text: format!("--{name}"), long: true },
        Value(v) => Stray { text: v.to_string_lossy().into_owned(), long: false },
    }
}

/// argparse collects everything it doesn't recognise and complains once,
/// after parsing and after its required-argument check, naming all of it:
/// `unrecognized arguments: --bogus x`.
#[derive(Default)]
pub struct Extras(Vec<String>);

impl Extras {
    pub fn add(&mut self, parser: &mut lexopt::Parser, stray: Stray) {
        let mut text = stray.text;
        // `--bogus=1` stays one word, as argparse shows it.
        if stray.long
            && let Some(value) = parser.optional_value()
        {
            text = format!("{text}={}", value.to_string_lossy());
        }
        self.0.push(text);
    }

    pub fn push(&mut self, text: String) {
        self.0.push(text);
    }

    /// The error to report, if anything was left over.
    pub fn message(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| format!("unrecognized arguments: {}", self.0.join(" ")))
    }
}

pub fn parser(args: Vec<OsString>) -> lexopt::Parser {
    lexopt::Parser::from_args(args)
}

/// A flag's value as a String.
pub fn string(parser: &mut lexopt::Parser) -> Result<String, lexopt::Error> {
    parser.value()?.string()
}

/// `KITTY_WINDOW_ID`, when it is a number.
pub fn self_window_id() -> Option<i64> {
    std::env::var("KITTY_WINDOW_ID")
        .ok()
        .filter(|v| kitty_sessions::py::is_digits(v))
        .and_then(|v| v.parse().ok())
}

/// Point every later child process at this kitty, as the Python's
/// `os.environ["KITTY_LISTEN_ON"] = address` does.
pub fn export_listen_on(address: &str) {
    // SAFETY: called from main before any thread is started.
    unsafe { std::env::set_var("KITTY_LISTEN_ON", address) };
}

/// Close the launcher window on the way out, as `atexit` did in the pickers.
/// Uses `kitty @`, not `kitten @`, as they did.
pub fn close_launcher_window(window_id: Option<&str>) {
    let Some(id) = window_id.filter(|id| !id.is_empty()) else {
        return;
    };
    let _ = std::process::Command::new("kitty")
        .args(["@", "close-window", "--match", &format!("id:{id}")])
        .status();
}
