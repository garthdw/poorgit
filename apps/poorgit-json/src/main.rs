//! Serves one repository to a frontend that isn't written in Rust, such as the VS Code extension:
//! the bridge's commands and events as JSON-RPC 2.0, with a message on each line, over stdin and
//! stdout.

mod protocol;

use std::io::{BufRead as _, Write as _};
use std::path::Path;
use std::sync::mpsc::{Sender, channel};

use anyhow::{Context as _, Result, ensure};
use poorgit_bridge::{Bridge, BridgeEvent, Options};
use serde_json::{Value, json};

use protocol::{Command, Event, Initialize, Initialized, VERSION};

enum Received {
    Line(String),
    Event(Box<BridgeEvent>),
    /// The frontend has gone.
    Closed,
}

fn main() -> Result<()> {
    let (sender, received) = channel();
    std::thread::spawn({
        let sender = sender.clone();
        move || read_lines(&sender)
    });
    let mut bridge = None;
    for received in received {
        let message = match received {
            Received::Line(line) => receive(&line, &mut bridge, &sender),
            Received::Event(event) => Event::from_bridge(*event).map(|event| json!(event)),
            Received::Closed => break,
        };
        if let Some(message) = message {
            write(message)?;
        }
    }
    if let Some(bridge) = bridge {
        bridge.finish_viewed_marks();
    }
    // The rest only reads the repository, so what is still running can be left.
    std::process::exit(0);
}

fn read_lines(sender: &Sender<Received>) {
    for line in std::io::stdin().lock().lines() {
        let received = match line {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => Received::Line(line),
            Err(error) => {
                eprintln!("reading stdin: {error}");
                break;
            }
        };
        if sender.send(received).is_err() {
            return;
        }
    }
    if sender.send(Received::Closed).is_err() {
        // It is already on its way out.
    }
}

/// Does what `line` says, and gives the answer if it is to have one.
fn receive(line: &str, bridge: &mut Option<Bridge>, sender: &Sender<Received>) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => return Some(refusal(Some(Value::Null), format!("not JSON: {error}"))),
    };
    let id = message.get("id").cloned();
    let answered = if message["method"] == "initialize" {
        initialize(message, bridge, sender).map(Some)
    } else {
        command(message, bridge.as_ref()).map(|()| None)
    };
    match answered {
        Ok(result) => result.map(|result| json!({ "id": id, "result": result })),
        Err(error) => Some(refusal(id, format!("{error:#}"))),
    }
}

fn initialize(
    mut message: Value,
    bridge: &mut Option<Bridge>,
    sender: &Sender<Received>,
) -> Result<Initialized> {
    ensure!(bridge.is_none(), "It is already initialized");
    let options = serde_json::from_value(message["params"].take())?;
    let opened = bridge.insert(open(&options, sender.clone())?);
    Ok(Initialized {
        protocol_version: VERSION,
        renderers: opened.renderers().to_vec(),
        can_order_files: opened.can_order_files(),
    })
}

fn command(message: Value, bridge: Option<&Bridge>) -> Result<()> {
    let command: Command = serde_json::from_value(message)?;
    let bridge = bridge.context("Send `initialize` first")?;
    bridge.send(command.into());
    Ok(())
}

fn open(options: &Initialize, sender: Sender<Received>) -> Result<Bridge> {
    ensure!(
        options.protocol_version == VERSION,
        "this poorgit-json speaks version {VERSION} of the protocol, not {}",
        options.protocol_version
    );
    let bridge_options = Options {
        sequence_editor: None,
        is_dark: options.is_dark,
        // Nothing shows the state of the repository.
        follows_repository: false,
        asks_for_credentials: true,
    };
    Bridge::open(
        Path::new(&options.repository),
        bridge_options,
        move |event| {
            if sender.send(Received::Event(Box::new(event))).is_err() {
                // It is on its way out.
            }
        },
    )
}

/// The answer to a message that had `id`, or an event if it had none, as JSON-RPC answers only
/// those that do.
fn refusal(id: Option<Value>, message: String) -> Value {
    match id {
        // JSON-RPC leaves the codes from -32000 to -32099 to servers.
        Some(id) => json!({ "id": id, "error": { "code": -32000, "message": message } }),
        None => json!(Event::Failed { of: None, message }),
    }
}

fn write(mut message: Value) -> Result<()> {
    message["jsonrpc"] = "2.0".into();
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &message)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}
