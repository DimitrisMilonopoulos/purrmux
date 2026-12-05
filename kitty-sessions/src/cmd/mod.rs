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
    eprintln!("{usage}\n{prog}: error: {error}");
    2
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
