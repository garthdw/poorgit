//! Serves one repository to a frontend that isn't written in Rust, such as the VS Code extension:
//! JSON-RPC 2.0, with a message on each line, over stdin and stdout.

mod protocol;
mod server;

use std::io::{BufRead as _, Write as _};
use std::sync::mpsc::{Sender, channel};

use anyhow::Result;
use poorgit_core::Event;
use serde_json::{Value, json};

use protocol::{Call, Method};
use server::{Reply, Server};

enum Message {
    Line(String),
    Core(Box<Event>),
    /// The frontend has gone.
    Closed,
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()?;
    let _entered = runtime.enter();
    let (sender, messages) = channel();
    std::thread::spawn({
        let sender = sender.clone();
        move || read_lines(&sender)
    });
    let mut server = None;
    for message in messages {
        let replies = match message {
            Message::Line(line) => answer(&line, &mut server, &sender).into_iter().collect(),
            Message::Core(event) => server
                .as_mut()
                .map(|server| server.event(*event))
                .unwrap_or_default(),
            Message::Closed => break,
        };
        for reply in replies {
            write(reply)?;
        }
    }
    // It only reads the repository, so what is still running can be left.
    std::process::exit(0);
}

fn read_lines(sender: &Sender<Message>) {
    for line in std::io::stdin().lock().lines() {
        let message = match line {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => Message::Line(line),
            Err(error) => {
                eprintln!("reading stdin: {error}");
                break;
            }
        };
        if sender.send(message).is_err() {
            return;
        }
    }
    if sender.send(Message::Closed).is_err() {
        // It is already on its way out.
    }
}

fn answer(line: &str, server: &mut Option<Server>, sender: &Sender<Message>) -> Option<Reply> {
    let failed = |id, error: String| Some(Reply::new(id, Err::<(), _>(error)));
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => return failed(Value::Null, format!("not JSON: {error}")),
    };
    let id = message.get("id").cloned().unwrap_or_default();
    let Call { id, method } = match serde_json::from_value(message) {
        Ok(call) => call,
        Err(error) => return failed(id, format!("not a request: {error}")),
    };
    match (server.as_mut(), method) {
        (Some(server), method) => server.call(id, method),
        (None, Method::Initialize(options)) => {
            let sender = sender.clone();
            let opened = Server::open(&options, move |event| {
                if sender.send(Message::Core(Box::new(event))).is_err() {
                    // It is on its way out.
                }
            });
            let result = opened.map(|opened| {
                let initialized = opened.initialized();
                *server = Some(opened);
                initialized
            });
            Some(Reply::new(id, result.map_err(|error| format!("{error:#}"))))
        }
        (None, _) => failed(id, "Send `initialize` first".into()),
    }
}

fn write(Reply { id, result }: Reply) -> Result<()> {
    let mut message = json!({ "jsonrpc": "2.0", "id": id });
    match result {
        Ok(result) => message["result"] = result,
        // JSON-RPC leaves the codes from -32000 to -32099 to servers.
        Err(error) => message["error"] = json!({ "code": -32000, "message": error }),
    }
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &message)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}
