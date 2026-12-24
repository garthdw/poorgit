//! Running a program in a terminal of its own.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::time::Duration;

use anyhow::{Context as _, Result};
#[cfg(windows)]
use portable_pty::ChildKiller;
#[cfg(target_os = "macos")]
use portable_pty::SlavePty;
use portable_pty::{Child, ExitStatus, MasterPty, PtySize, native_pty_system};

pub use portable_pty::CommandBuilder;

/// As `crate::command`, to run in a pty.
pub fn command(program: impl AsRef<OsStr>) -> CommandBuilder {
    let mut command = CommandBuilder::new(program);
    for name in crate::INHERITED_REPOSITORY {
        command.env_remove(name);
    }
    command
}

/// A program running in a pty, whose output is read from this. Reading ends once the program has
/// exited, and it may not exit before it is all read.
pub struct Pty {
    reader: Box<dyn Read + Send>,
    master: Box<dyn MasterPty + Send>,
    /// Held because macOS drops what is still to be read when the last to hold this side closes
    /// it: at once for a program that exits before we have closed ours, and otherwise after half
    /// a second or so, as when a render waits to be scrolled. Reading still ends, as the program
    /// leads the pty's session, whose end closes this side for everyone.
    #[cfg(target_os = "macos")]
    slave: Box<dyn SlavePty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl Pty {
    pub fn spawn(command: CommandBuilder, rows: u16, columns: u16) -> Result<Self> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols: columns,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("opening a pty")?;
        let child = pair.slave.spawn_command(command)?;
        // Elsewhere only the program may hold this, or reading wouldn't end when it exits.
        #[cfg(not(target_os = "macos"))]
        drop(pair.slave);
        Ok(Self {
            reader: pair.master.try_clone_reader()?,
            master: pair.master,
            #[cfg(target_os = "macos")]
            slave: pair.slave,
            child,
        })
    }

    /// What types into the pty. It can be taken once.
    pub fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
        self.master.take_writer()
    }

    /// Waits up to `timeout` for a read not to block, there being output or an end to it. False if
    /// it can't tell.
    #[cfg(unix)]
    pub fn is_ready_within(&self, timeout: Duration) -> bool {
        let Some(descriptor) = self.master.as_raw_fd() else {
            return false;
        };
        let mut polled = libc::pollfd {
            fd: descriptor,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: `polled` is the one entry it is told of, and `master` keeps its descriptor open.
        unsafe { libc::poll(&raw mut polled, 1, timeout) > 0 }
    }

    /// Never, as Windows can't tell.
    #[cfg(windows)]
    pub fn is_ready_within(&self, _timeout: Duration) -> bool {
        false
    }

    /// The program and what it has started, to stop them while another thread reads.
    pub fn process_group(&self) -> ProcessGroup {
        // The program leads a session of its own, whose process group holds what it starts too.
        #[cfg(unix)]
        return ProcessGroup(self.child.process_id());
        #[cfg(windows)]
        return ProcessGroup(self.child.clone_killer());
    }

    /// Stops the program.
    pub fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill()
    }

    /// Waits for the program to exit, which it may not before its output is read to the end.
    pub fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.child.wait()
    }

    /// Closes the pty, which hangs up whatever is left in it, and waits for the program to exit.
    pub fn close(self) -> std::io::Result<ExitStatus> {
        let Self {
            reader,
            master,
            #[cfg(target_os = "macos")]
            slave,
            mut child,
        } = self;
        drop(reader);
        drop(master);
        let status = child.wait();
        // The program's exit closes this side for everyone, which must not come once macOS can
        // have given the same pty to another program.
        #[cfg(target_os = "macos")]
        drop(slave);
        status
    }
}

impl Read for Pty {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self.reader.read(buffer) {
            #[cfg(unix)]
            // The pty reports an error rather than the end once its other side has closed.
            Err(error) if error.raw_os_error() == Some(libc::EIO) => Ok(0),
            read => read,
        }
    }
}

/// A program running in a pty and what it has started.
#[cfg(unix)]
#[derive(Debug)]
pub struct ProcessGroup(Option<u32>);

/// A program running in a pty, without what it has started.
#[cfg(windows)]
#[derive(Debug)]
pub struct ProcessGroup(Box<dyn ChildKiller + Send + Sync>);

#[cfg(unix)]
impl ProcessGroup {
    /// Tells the processes that their terminal has gone, which stops those that don't ignore it.
    pub fn hang_up(&self) {
        if let Some(group) = self.0.and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: killpg only sends a signal; a group that has exited already is an error
            // there is nothing to do about.
            unsafe { libc::killpg(group, libc::SIGHUP) };
        }
    }
}

#[cfg(windows)]
impl ProcessGroup {
    /// Kills the program.
    pub fn hang_up(&self) {
        // The error is ignored because portable-pty gives one where it killed the program, and
        // none where it couldn't. One that has exited already needs nothing done.
        drop(self.0.clone_killer().kill());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn keeps_what_a_program_that_has_exited_printed() -> Result<()> {
        let mut command = CommandBuilder::new("printf");
        command.arg("printed");
        let mut pty = Pty::spawn(command, 24, 80)?;
        // Longer than macOS waits for a pty to be read before it drops what is in it.
        std::thread::sleep(Duration::from_secs(1));
        let mut output = String::new();
        pty.read_to_string(&mut output)?;
        assert_eq!(output, "printed");
        assert!(pty.close()?.success());
        Ok(())
    }

    #[test]
    fn is_ready_once_there_is_output_or_its_end() -> Result<()> {
        let mut command = CommandBuilder::new("sh");
        command.args(["-c", "read line; printf printed; read line"]);
        let mut pty = Pty::spawn(command, 24, 80)?;
        let mut writer = pty.take_writer()?;
        assert!(!pty.is_ready_within(Duration::from_millis(50)));
        writer.write_all(b"\n")?;
        let mut output = Vec::new();
        while !output.ends_with(b"printed") {
            assert!(pty.is_ready_within(Duration::from_secs(10)));
            let mut buffer = [0; 64];
            let read = pty.read(&mut buffer)?;
            output.extend_from_slice(buffer.get(..read).unwrap_or_default());
        }
        assert!(!pty.is_ready_within(Duration::from_millis(50)));
        writer.write_all(b"\n")?;
        while pty.read(&mut [0; 64])? > 0 {}
        assert!(pty.is_ready_within(Duration::from_secs(10)));
        Ok(())
    }

    #[test]
    fn closes_without_reading_what_was_printed() -> Result<()> {
        let mut command = CommandBuilder::new("printf");
        command.arg("printed");
        Pty::spawn(command, 24, 80)?.close()?;
        Ok(())
    }
}
