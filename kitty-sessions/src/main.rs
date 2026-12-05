//! `kitty-sessions <subcommand>`: one binary for the purrmux helpers.

mod cmd;

use std::ffi::OsString;

const USAGE: &str = "usage: kitty-sessions <command> [args…]

commands:
  agent       spawn and drive the agents running in kitty (agentctl.py)
  mcp         the same verbs as MCP tools over stdio (agent_mcp.py)
  cycle       go to the next or previous session (cycle-session.py)
  tool-tab    focus a tool's tab, or open it (focus-or-launch-tool-tab.py)
  attention   pick an agent, the ones wanting you first (attention-picker.py)
  tabs        pick a pane (tab-picker.py)
  overview    agents grouped by session, with their screens (agent-overview.py)
  sessions    open a session from zoxide (kitty-zoxide-sessions.py)";

fn main() {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let name = args.remove(0);
    let code = match name.to_string_lossy().as_ref() {
        "agent" => cmd::agent::main(args),
        "mcp" => cmd::mcp::main(args),
        "cycle" => cmd::cycle::main(args),
        "tool-tab" => cmd::tool_tab::main(args),
        "attention" => cmd::attention::main(args),
        "tabs" => cmd::tabs::main(args),
        "overview" => cmd::overview::main(args),
        "sessions" => cmd::sessions::main(args),
        "debug" => cmd::debug::main(args),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            0
        }
        other => {
            eprintln!("kitty-sessions: unknown command '{other}'\n\n{USAGE}");
            2
        }
    };
    std::process::exit(code);
}
