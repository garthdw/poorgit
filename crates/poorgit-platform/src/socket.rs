//! Sending to a socket that another program on this machine listens on.

use std::path::Path;

use anyhow::Result;

/// Writes `message` to the socket at `path`, and closes it.
#[cfg(unix)]
pub fn send(path: &Path, message: &[u8]) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::{fs::FileTypeExt as _, net::UnixStream};
    use std::time::Duration;

    use anyhow::{Context as _, ensure};

    const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

    ensure!(
        path.symlink_metadata()
            .with_context(|| format!("finding the socket {}", path.display()))?
            .file_type()
            .is_socket(),
        "{} is not a socket",
        path.display()
    );
    let mut stream =
        UnixStream::connect(path).with_context(|| format!("connecting to {}", path.display()))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream
        .write_all(message)
        .with_context(|| format!("writing to {}", path.display()))
}

#[cfg(windows)]
pub fn send(path: &Path, _message: &[u8]) -> Result<()> {
    anyhow::bail!(
        "sending to {} isn't supported on Windows yet",
        path.display()
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Read as _;
    use std::os::unix::net::UnixListener;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn sends_all_of_a_message() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("socket");
        let listener = UnixListener::bind(&path)?;
        send(&path, b"one\ntwo\n")?;
        let mut received = String::new();
        listener.accept()?.0.read_to_string(&mut received)?;
        assert_eq!(received, "one\ntwo\n");
        Ok(())
    }

    #[test]
    fn refuses_what_is_not_a_socket() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let error = send(file.path(), b"message").unwrap_err();
        assert!(error.to_string().contains("is not a socket"), "{error}");
        Ok(())
    }
}
