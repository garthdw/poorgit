//! Sends a running Claude Code session a message. `claude agents --json` lists their PIDs.
//!
//! ```sh
//! cargo run -p poorgit-agents --example claude-send -- PID 'a message'
//! ```

use std::env;

use anyhow::{Context as _, Result, bail};
use poorgit_agents::LocalSocket;
use poorgit_claude::Registry;

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let [pid, text] = args.as_slice() else {
        bail!("usage: claude-send PID MESSAGE");
    };
    let pid = pid
        .parse()
        .context("the first argument is a session's PID")?;
    let registry = Registry::open()?;
    let sent = registry.send(&LocalSocket, &registry.session(pid)?, "poorgit", text)?;
    println!("sent {sent}");
    Ok(())
}
