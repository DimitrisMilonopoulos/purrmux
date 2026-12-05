//! kitty's remote control: a held socket for the commands that get polled, and
//! `kitten @` for everything else.
//!
//! The protocol is one escape-framed JSON message each way
//! (<https://sw.kovidgoyal.net/kitty/rc_protocol/>). Only `ls`, `get-text` and
//! a generic [`Kitty::rc`] are spoken natively. Everything that turns CLI
//! arguments into a payload (`launch`, `send-text`, `set-user-vars`, …) stays
//! on `kitten @`, as it does in agents.py, so the two can't disagree about
//! what a flag means.
//!
//! Addresses, in the order agents.py resolves them:
//! 1. one set with [`Kitty::use_address`] (`--to`), which also goes to every
//!    `kitten @` as `--to`;
//! 2. `KITTY_LISTEN_ON`, when it is not `fd:N`;
//! 3. `unix:@kitty-$KITTY_PID`, the instance-wide socket os-linux.conf names.
//!
//! A helper kitty launches with `--allow-remote-control` gets
//! `KITTY_LISTEN_ON=fd:N`. std's `Command` leaves inherited descriptors open
//! across exec (it only marks the ones it opens itself close-on-exec), so a
//! `kitten @` child reaches kitty on fd N exactly as Python's `pass_fds` did.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

use crate::py;

pub const CONTROL_PREFIX: &[u8] = b"\x1bP@kitty-cmd";
pub const CONTROL_SUFFIX: &[u8] = b"\x1b\\";
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// The `fd:N` a launched helper was handed, if any.
pub fn inherited_fd() -> Option<i32> {
    let listen_on = std::env::var("KITTY_LISTEN_ON").unwrap_or_default();
    let rest = &listen_on[listen_on.find("fd:")? + 3..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The socket os-${KITTY_OS}.conf gives an instance with this pid.
pub fn socket_for_pid(pid: u32) -> String {
    if cfg!(target_os = "macos") {
        format!("unix:/tmp/mykitty-{pid}")
    } else {
        format!("unix:@kitty-{pid}")
    }
}

/// An address grandchild processes can reach kitty on.
///
/// The `fd:N` a launched helper inherits can't be opened by anything further
/// down (fzf's preview command, say); the instance-wide socket can be rebuilt
/// from the pid, and works for anyone.
pub fn child_listen_on() -> String {
    let listen_on = std::env::var("KITTY_LISTEN_ON").unwrap_or_default();
    if !listen_on.is_empty() && !listen_on.starts_with("fd:") {
        return listen_on;
    }
    match std::env::var("KITTY_PID") {
        Ok(pid) if !pid.is_empty() => {
            if cfg!(target_os = "macos") {
                format!("unix:/tmp/mykitty-{pid}")
            } else {
                format!("unix:@kitty-{pid}")
            }
        }
        _ => listen_on,
    }
}

/// Pids of the running kitty instances, newest first.
pub fn kitty_pids() -> Vec<u32> {
    let Ok(out) = Command::new("pgrep")
        .args(["-x", "kitty"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let mut pids: Vec<u32> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .filter_map(|s| s.parse().ok())
        .collect();
    pids.sort_unstable_by(|a, b| b.cmp(a));
    pids
}

/// An address for a running kitty, found rather than inherited.
///
/// Prefers a non-fd `KITTY_LISTEN_ON`. Otherwise tries each running instance's
/// pid socket in turn, newest first, and returns the first that answers `ls`.
pub fn discover_control_address() -> String {
    let listen_on = std::env::var("KITTY_LISTEN_ON").unwrap_or_default();
    if !listen_on.is_empty() && !listen_on.starts_with("fd:") {
        return listen_on;
    }
    for pid in kitty_pids() {
        let address = socket_for_pid(pid);
        let probe = Command::new("kitten")
            .args(["@", "--to", &address, "ls"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match probe {
            Err(_) => return String::new(),
            Ok(status) if status.success() => return address,
            Ok(_) => {}
        }
    }
    String::new()
}

/// The version stamped on protocol messages.
///
/// kitty reads it for one check only (`handle_cmd` in kitty/remote_control.py):
/// it refuses a client whose major.minor is newer than itself. So any version
/// no newer than the running kitty works, and asking `kitten --version` for the
/// exact one cost ~40 ms of every invocation for nothing. 0.42.0 is what
/// agents.py already sends when kitten can't be found, and every payload here
/// is valid for kitty 0.42 and later.
pub const PROTOCOL_VERSION: [u64; 3] = [0, 42, 0];

/// Where a `unix:` address points.
enum Endpoint {
    Abstract(String),
    Path(String),
}

fn endpoint(address: &str) -> Option<Endpoint> {
    let path = address.strip_prefix("unix:")?;
    Some(match path.strip_prefix('@') {
        Some(name) => Endpoint::Abstract(name.to_string()),
        None => Endpoint::Path(path.to_string()),
    })
}

fn connect(address: &str) -> io::Result<UnixStream> {
    let stream = match endpoint(address) {
        None => return Err(io::Error::other("not a unix: address")),
        Some(Endpoint::Path(path)) => UnixStream::connect(path)?,
        Some(Endpoint::Abstract(name)) => {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                use std::os::linux::net::SocketAddrExt;
                use std::os::unix::net::SocketAddr;
                let addr = SocketAddr::from_abstract_name(name.as_bytes())?;
                UnixStream::connect_addr(&addr)?
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            {
                let _ = name;
                return Err(io::Error::other("abstract sockets need Linux"));
            }
        }
    };
    stream.set_read_timeout(Some(CONTROL_TIMEOUT))?;
    stream.set_write_timeout(Some(CONTROL_TIMEOUT))?;
    Ok(stream)
}

/// One framed message out, and the framed response's JSON back.
pub fn exchange(stream: &mut UnixStream, message: &Value) -> io::Result<Value> {
    let mut frame = CONTROL_PREFIX.to_vec();
    frame.extend_from_slice(message.to_string().as_bytes());
    frame.extend_from_slice(CONTROL_SUFFIX);
    stream.write_all(&frame)?;

    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 65536];
    while !contains(&buffer, CONTROL_SUFFIX) {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::other("kitty closed the control socket"));
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
    let body = unframe(&buffer).ok_or_else(|| io::Error::other("malformed response"))?;
    serde_json::from_slice(body).map_err(io::Error::other)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// What sits between the first `@kitty-cmd` and the last terminator.
fn unframe(buffer: &[u8]) -> Option<&[u8]> {
    let marker = b"@kitty-cmd";
    let start = buffer.windows(marker.len()).position(|w| w == marker)? + marker.len();
    let rest = &buffer[start..];
    let end = rest
        .windows(CONTROL_SUFFIX.len())
        .rposition(|w| w == CONTROL_SUFFIX)?;
    Some(&rest[..end])
}

/// A command message as kitten builds one.
///
/// `kitty_window_id` is what lets kitty mark the caller's own window
/// `is_self` in `ls`. kitten sends it from `KITTY_WINDOW_ID`; so does this,
/// so a picker reading `ls` over the held socket sees the same tree it would
/// through kitten.
pub fn message(cmd: &str, payload: Value) -> Value {
    let mut msg = json!({
        "cmd": cmd,
        "version": PROTOCOL_VERSION,
        "no_response": false,
    });
    if let Some(id) = std::env::var("KITTY_WINDOW_ID")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
    {
        msg["kitty_window_id"] = json!(id);
    }
    if !payload.is_null() {
        msg["payload"] = payload;
    }
    msg
}

/// A kitty instance to drive, and how to reach it.
pub struct Kitty {
    /// Set by `--to`; also handed to every `kitten @`.
    explicit: Mutex<String>,
    /// The held connection. Its lock also serialises calls: one connection
    /// can only have one message in flight.
    held: Mutex<Option<UnixStream>>,
    /// Prefix for diagnostics, the way each script names itself.
    prog: &'static str,
}

impl Kitty {
    pub fn new(prog: &'static str) -> Self {
        Kitty {
            explicit: Mutex::new(String::new()),
            held: Mutex::new(None),
            prog,
        }
    }

    pub fn with_address(prog: &'static str, address: &str) -> Self {
        let kitty = Kitty::new(prog);
        kitty.use_address(address);
        kitty
    }

    pub fn prog(&self) -> &'static str {
        self.prog
    }

    /// Send every later call to this instance rather than our own.
    pub fn use_address(&self, address: &str) {
        *self.explicit.lock().unwrap() = address.to_string();
        *self.held.lock().unwrap() = None;
    }

    /// The `--to` address, or "" when none was set.
    pub fn explicit_address(&self) -> String {
        self.explicit.lock().unwrap().clone()
    }

    /// The address the held socket uses.
    pub fn control_address(&self) -> String {
        let explicit = self.explicit_address();
        if explicit.is_empty() {
            child_listen_on()
        } else {
            explicit
        }
    }

    /// One command over the held socket: its `data`, or None to say "ask the
    /// CLI instead". Any failure drops the connection; the next call
    /// reconnects.
    pub fn rc(&self, cmd: &str, payload: Value) -> Option<Value> {
        let address = self.control_address();
        if !address.starts_with("unix:") {
            return None;
        }
        let mut held = self.held.lock().unwrap();
        if held.is_none() {
            *held = connect(&address).ok();
        }
        let stream = held.as_mut()?;
        match exchange(stream, &message(cmd, payload)) {
            Ok(response) => {
                if py::truthy(response.get("ok")) {
                    response.get("data").cloned()
                } else {
                    None
                }
            }
            Err(_) => {
                *held = None;
                None
            }
        }
    }

    /// [`Kitty::rc`] for a command whose data is text, such as `get-colors`.
    /// Socket only: no kitten fallback.
    pub fn rc_text(&self, cmd: &str, payload: Value) -> Option<String> {
        match self.rc(cmd, payload) {
            Some(Value::String(text)) => Some(text),
            _ => None,
        }
    }

    /// `ls` over the socket only: None rather than spawning kitten. For a
    /// caller that reads often and would rather skip a beat than fork.
    pub fn state_socket(&self) -> Option<Value> {
        serde_json::from_str(&self.rc_text("ls", json!({}))?).ok()
    }

    /// A window's text over the socket only (see [`Kitty::screen_text`]).
    /// Equal to kitten's output without its trailing newline.
    pub fn screen_text_socket(&self, window_id: i64, ansi: bool, extent: &str) -> Option<String> {
        let payload = json!({"match": format!("id:{window_id}"), "extent": extent, "ansi": ansi});
        self.rc_text("get-text", payload)
    }

    /// Drop the held connection.
    pub fn close(&self) {
        *self.held.lock().unwrap() = None;
    }

    /// `kitten @ [--to ADDR] ARGS…`, output captured. stdin is inherited
    /// unless some is given, as `subprocess.run(input=None)` does.
    pub fn kitten(&self, args: &[&str], stdin: Option<&str>) -> Option<Output> {
        let explicit = self.explicit_address();
        let mut command = Command::new("kitten");
        command.arg("@");
        if !explicit.is_empty() {
            command.args(["--to", &explicit]);
        }
        command.args(args);
        run_captured(command, stdin, self.prog)
    }

    /// The whole `ls` tree, over the socket if it answers, else through kitten.
    pub fn state(&self) -> Option<Value> {
        self.state_socket().or_else(|| self.state_via_kitten(&[]))
    }

    /// As [`Kitty::state`], but a failure is the caller's to report: Err
    /// carries kitten's stderr (possibly empty) or the parse error.
    pub fn try_state(&self, extra: &[&str]) -> Result<Value, String> {
        if extra.is_empty()
            && let Some(Value::String(text)) = self.rc("ls", json!({}))
            && let Ok(state) = serde_json::from_str(&text)
        {
            return Ok(state);
        }
        let mut args = vec!["ls"];
        args.extend_from_slice(extra);
        let Some(out) = self.kitten(&args, None) else {
            return Err(String::new());
        };
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        serde_json::from_slice(&out.stdout).map_err(|e| format!("parse: {e}"))
    }

    /// `kitten @ ls [ARGS…]`, with agents.py's diagnostics.
    pub fn state_via_kitten(&self, extra: &[&str]) -> Option<Value> {
        let mut args = vec!["ls"];
        args.extend_from_slice(extra);
        let out = self.kitten(&args, None)?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            if err.is_empty() {
                eprintln!("{}: failed to query kitty", self.prog);
            } else {
                eprintln!("{err}");
            }
            return None;
        }
        match serde_json::from_slice(&out.stdout) {
            Ok(state) => Some(state),
            Err(e) => {
                eprintln!("{}: failed to parse kitty state ({e})", self.prog);
                None
            }
        }
    }

    /// What one window is showing: `screen` is the visible rows, `all` adds
    /// the scrollback.
    pub fn screen_text(&self, window_id: i64, ansi: bool, extent: &str) -> Option<String> {
        if let Some(text) = self.screen_text_socket(window_id, ansi, extent) {
            return Some(text);
        }
        let matcher = format!("id:{window_id}");
        let mut args = vec!["get-text", "--match", &matcher, "--extent", extent];
        if ansi {
            args.push("--ansi");
        }
        let out = self.kitten(&args, None)?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// A kitten call reduced to an exit code, 1 if kitten couldn't run.
    pub fn kitten_code(&self, args: &[&str], stdin: Option<&str>) -> i32 {
        self.kitten(args, stdin).map_or(1, |out| exit_code(&out))
    }
}

/// Run a command with stdout and stderr captured; None (after saying so) if
/// it couldn't be started.
pub fn run_captured(mut command: Command, stdin: Option<&str>, prog: &str) -> Option<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let program = command.get_program().to_string_lossy().into_owned();
            eprintln!("{prog}: {program} command not found");
            return None;
        }
        Err(e) => {
            eprintln!("{prog}: {e}");
            return None;
        }
    };
    if let Some(text) = stdin
        && let Some(mut pipe) = child.stdin.take()
    {
        // Written from a thread so a large paste can't deadlock against a
        // child that fills its stdout pipe before reading all of its input.
        let text = text.to_string();
        std::thread::spawn(move || {
            let _ = pipe.write_all(text.as_bytes());
        });
    }
    child.wait_with_output().ok()
}

/// An exit status as Python's `returncode`: negative for a signal.
pub fn exit_code(out: &Output) -> i32 {
    status_code(out.status)
}

pub fn status_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames() {
        let framed = b"\x1bP@kitty-cmd{\"ok\": true}\x1b\\";
        assert_eq!(unframe(framed), Some(&b"{\"ok\": true}"[..]));
    }
}
