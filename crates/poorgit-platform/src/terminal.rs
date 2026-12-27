//! Asking the terminal that poorgit runs in about itself.

use std::io;
use std::time::Duration;

/// Writes `query` to the terminal and returns what it sends back, up to where `is_answered` says
/// that is all, or what there is of it after `timeout`. The terminal has to be in raw mode, and
/// nothing else may be reading stdin.
#[cfg(unix)]
pub fn ask(
    query: &str,
    timeout: Duration,
    is_answered: impl Fn(&[u8]) -> bool,
) -> io::Result<Vec<u8>> {
    use std::fs::File;
    use std::io::{Read as _, Write as _};
    use std::os::fd::{AsFd as _, AsRawFd as _};
    use std::time::Instant;

    // Around std's buffer, where what is read ahead would be lost to whoever reads stdin next.
    let mut input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut output = io::stdout().lock();
    output.write_all(query.as_bytes())?;
    output.flush()?;
    let deadline = Instant::now() + timeout;
    let mut answer = Vec::new();
    while !is_answered(&answer) {
        let left = deadline.saturating_duration_since(Instant::now());
        if !is_ready_within(input.as_raw_fd(), left) {
            break;
        }
        let mut buffer = [0; 256];
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        answer.extend_from_slice(buffer.get(..read).unwrap_or_default());
    }
    Ok(answer)
}

/// Nothing, as Windows can't tell whether reading would wait for a key.
#[cfg(windows)]
pub fn ask(
    _query: &str,
    _timeout: Duration,
    _is_answered: impl Fn(&[u8]) -> bool,
) -> io::Result<Vec<u8>> {
    Ok(Vec::new())
}

/// Waits up to `timeout` for a read of `descriptor` not to block, there being something to read or
/// an end to it. False if it can't tell.
#[cfg(unix)]
pub(crate) fn is_ready_within(descriptor: std::os::fd::RawFd, timeout: Duration) -> bool {
    let mut polled = libc::pollfd {
        fd: descriptor,
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: `polled` is the one entry it is told of, and lives until it returns.
    let ready = unsafe { libc::poll(&raw mut polled, 1, timeout) };
    // macOS answers at once, with this, for a device it can't poll, such as `/dev/tty`.
    ready > 0 && polled.revents & libc::POLLNVAL == 0
}
