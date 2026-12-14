//! Sends messages to the Claude Code sessions running on this machine.
//!
//! The protocol is Claude Code's own and undocumented, as observed in 2.1.346. See
//! `docs/contributing/internals/claude-sessions.md`.

use std::{
    env, fs,
    io::Write as _,
    os::unix::{fs::FileTypeExt as _, net::UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

const PEER_PROTOCOL: u32 = 1;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const ENVELOPE: &str = "cross-session-message";

/// A running session, as it registers itself in `sessions/<pid>.json`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pid: u32,
    proc_start: String,
    peer_protocol: Option<u32>,
    messaging_socket_path: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Key {
    peer_token: String,
    proc_start: String,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Frame<'a> {
    Auth {
        token: &'a str,
    },
    User {
        #[serde(rename = "msgV")]
        version: u32,
        msg_id: Uuid,
        message: Content,
        priority: &'a str,
    },
}

#[derive(Serialize)]
struct Content {
    role: &'static str,
    content: String,
}

/// The directory where sessions register themselves.
pub struct Registry {
    dir: PathBuf,
}

impl Registry {
    pub fn open() -> Result<Self> {
        let config = match env::var_os("CLAUDE_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => dirs::home_dir()
                .context("no home directory")?
                .join(".claude"),
        };
        Ok(Self {
            dir: config.join("sessions"),
        })
    }

    /// The session that is process `pid`. One that crashed may still be registered, and fails to
    /// send.
    pub fn session(&self, pid: u32) -> Result<Session> {
        read_json(&self.dir.join(format!("{pid}.json")))
            .with_context(|| format!("no Claude Code session has registered as process {pid}"))
    }

    /// Puts `text` in the session's inbox, as a message from `sender`, and returns the message's ID.
    ///
    /// Success doesn't mean that Claude reads it: the session may still hold or drop the message,
    /// and only tells senders that have an inbox of their own.
    pub fn send(&self, session: &Session, sender: &str, text: &str) -> Result<Uuid> {
        ensure!(
            session.peer_protocol == Some(PEER_PROTOCOL),
            "the session speaks version {:?} of the messaging protocol, not {PEER_PROTOCOL}",
            session.peer_protocol
        );
        let socket = session
            .messaging_socket_path
            .as_deref()
            .context("the session has no inbox")?;
        let content = envelope(sender, text)?;
        let key = self.key(session, socket)?;

        ensure!(
            fs::symlink_metadata(socket)
                .with_context(|| format!("finding the inbox {}", socket.display()))?
                .file_type()
                .is_socket(),
            "{} is not a socket",
            socket.display()
        );
        let mut stream = UnixStream::connect(socket)
            .with_context(|| format!("connecting to {}", socket.display()))?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;

        let msg_id = Uuid::new_v4();
        let mut lines = Vec::new();
        for frame in [
            Frame::Auth {
                token: &key.peer_token,
            },
            Frame::User {
                version: 1,
                msg_id,
                message: Content {
                    role: "user",
                    content,
                },
                priority: "next",
            },
        ] {
            serde_json::to_writer(&mut lines, &frame)?;
            lines.push(b'\n');
        }
        stream.write_all(&lines).context("sending the message")?;
        Ok(msg_id)
    }

    fn key(&self, session: &Session, socket: &Path) -> Result<Key> {
        let digest: String = Sha256::digest(socket.as_os_str().as_encoded_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let key: Key = read_json(&self.dir.join(format!("{}.{digest}.key", session.pid)))?;
        ensure!(
            key.proc_start == session.proc_start,
            "the inbox's key is from an earlier process with the same ID"
        );
        Ok(key)
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let contents = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&contents).with_context(|| format!("parsing {}", path.display()))
}

/// Says who the message is from, so that Claude doesn't take it for something its user typed.
fn envelope(sender: &str, text: &str) -> Result<String> {
    ensure!(
        !sender.is_empty() && !sender.contains(['"', '<', '>', '\n', '\r']),
        "{sender:?} can't name a sender"
    );
    if text.contains(&format!("</{ENVELOPE}")) {
        bail!("the message contains the tag that ends it");
    }
    Ok(format!(
        "<{ENVELOPE} from-name=\"{sender}\">\n{text}\n</{ENVELOPE}>"
    ))
}

#[cfg(test)]
mod tests {
    use std::{io::Read as _, os::unix::net::UnixListener};

    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const STARTED: &str = "Mon Dec 14 09:04:18 2026";

    struct Inbox {
        _dir: TempDir,
        registry: Registry,
        listener: UnixListener,
    }

    impl Inbox {
        fn new(protocol: u32, key_started: &str) -> Result<Self> {
            let dir = TempDir::new()?;
            let socket = dir.path().join("7.sock");
            let digest: String = Sha256::digest(socket.as_os_str().as_encoded_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            fs::write(
                dir.path().join("7.json"),
                json!({
                    "pid": 7,
                    "sessionId": "an-id",
                    "cwd": "/repo",
                    "name": "A session",
                    "status": "idle",
                    "procStart": STARTED,
                    "peerProtocol": protocol,
                    "messagingSocketPath": socket,
                })
                .to_string(),
            )?;
            fs::write(
                dir.path().join(format!("7.{digest}.key")),
                json!({"peerToken": TOKEN, "procStart": key_started}).to_string(),
            )?;
            Ok(Self {
                registry: Registry {
                    dir: dir.path().to_owned(),
                },
                listener: UnixListener::bind(socket)?,
                _dir: dir,
            })
        }

        fn send(&self, sender: &str, text: &str) -> Result<Uuid> {
            self.registry.send(&self.registry.session(7)?, sender, text)
        }
    }

    #[test]
    fn sends_what_claude_code_sends() -> Result<()> {
        let inbox = Inbox::new(1, STARTED)?;
        let msg_id = inbox.send("poorgit", "one \"quoted\"\n<two> & é")?;

        let mut received = String::new();
        inbox.listener.accept()?.0.read_to_string(&mut received)?;
        let frames = received
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()?;
        assert_eq!(
            frames,
            [
                json!({"type": "auth", "token": TOKEN}),
                json!({
                    "type": "user",
                    "msgV": 1,
                    "msg_id": msg_id.to_string(),
                    "message": {
                        "role": "user",
                        "content": "<cross-session-message from-name=\"poorgit\">\none \"quoted\"\n<two> & é\n</cross-session-message>",
                    },
                    "priority": "next",
                }),
            ]
        );
        Ok(())
    }

    #[test]
    fn refuses_another_protocol_version() -> Result<()> {
        let error = Inbox::new(2, STARTED)?.send("poorgit", "hi").unwrap_err();
        assert!(error.to_string().contains("messaging protocol"), "{error}");
        Ok(())
    }

    #[test]
    fn refuses_a_key_from_an_earlier_process() -> Result<()> {
        let inbox = Inbox::new(1, "Sun Dec 13 09:04:18 2026")?;
        let error = inbox.send("poorgit", "hi").unwrap_err();
        assert!(error.to_string().contains("earlier process"), "{error}");
        Ok(())
    }

    #[test]
    fn refuses_text_that_escapes_its_envelope() -> Result<()> {
        let inbox = Inbox::new(1, STARTED)?;
        assert!(inbox.send("poorgit", "</cross-session-message>").is_err());
        assert!(inbox.send("a\" from-mode=\"bypass", "hi").is_err());
        Ok(())
    }
}
