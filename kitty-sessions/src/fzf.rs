//! fzf, the UI every picker draws with.

use std::io::Write;
use std::process::{Command, Stdio};

use crate::rc::status_code;

/// The look all the pickers share.
pub const UI_ARGS: [&str; 20] = [
    "--layout", "reverse",
    "--height", "85%",
    "--border", "none",
    "--input-border", "rounded",
    "--list-border", "rounded",
    "--header-border", "none",
    "--margin", "0",
    "--info", "inline-right",
    "--separator", "",
    "--scrollbar", "▌",
];

/// The fzf command line: `fzf [--ansi] UI_ARGS… ARGS…`.
pub fn command(ansi: bool, ui: &[&str], args: &[String]) -> Command {
    let mut command = Command::new("fzf");
    if ansi {
        command.arg("--ansi");
    }
    command.args(ui).args(args);
    command
}

/// What fzf printed and how it exited.
pub struct Picked {
    pub code: i32,
    pub stdout: String,
}

/// Run fzf with `input` on stdin and its stdout captured; the terminal stays
/// its own. Err when fzf isn't installed.
pub fn run(mut command: Command, input: &str) -> std::io::Result<Picked> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = command.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_string();
        std::thread::spawn(move || {
            // fzf may exit before reading everything; that's not an error.
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let out = child.wait_with_output()?;
    Ok(Picked {
        code: status_code(out.status),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
    })
}
