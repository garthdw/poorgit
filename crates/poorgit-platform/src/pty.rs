//! Running a program in a terminal of its own.

use std::io::{Read, Write};

use anyhow::{Context as _, Result};
use portable_pty::{Child, MasterPty, PtySize, native_pty_system};

pub use portable_pty::{CommandBuilder, ExitStatus};

/// A program running in a pty, whose output is read from this. Reading ends once nothing holds the
/// pty's other side any more.
pub struct Pty {
    reader: Box<dyn Read + Send>,
    master: Box<dyn MasterPty + Send>,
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
        // Only the program may hold the pty's other side, so that reading ends when it exits.
        drop(pair.slave);
        Ok(Self {
            reader: pair.master.try_clone_reader()?,
            master: pair.master,
            child,
        })
    }

    /// What types into the pty. It can be taken once.
    pub fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
        self.master.take_writer()
    }

    /// The program and what it has started, to stop them while another thread reads.
    pub fn process_group(&self) -> ProcessGroup {
        // The program leads a session of its own, whose process group holds what it starts too.
        ProcessGroup(self.child.process_id())
    }

    /// Stops the program.
    pub fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill()
    }

    /// Waits for the program to exit.
    pub fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.child.wait()
    }

    /// Closes the pty, which hangs up whatever is left in it, and waits for the program to exit.
    pub fn close(self) -> std::io::Result<ExitStatus> {
        let Self {
            reader,
            master,
            mut child,
        } = self;
        drop(reader);
        drop(master);
        child.wait()
    }
}

impl Read for Pty {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self.reader.read(buffer) {
            // The pty reports an error rather than the end once its other side has closed.
            Err(error) if error.raw_os_error() == Some(libc::EIO) => Ok(0),
            read => read,
        }
    }
}

/// A program running in a pty and what it has started.
#[derive(Debug, Clone, Copy)]
pub struct ProcessGroup(Option<u32>);

impl ProcessGroup {
    /// Tells the processes that their terminal has gone, which stops those that don't ignore it.
    pub fn hang_up(self) {
        if let Some(group) = self.0.and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: killpg only sends a signal; a group that has exited already is an error
            // there is nothing to do about.
            unsafe { libc::killpg(group, libc::SIGHUP) };
        }
    }
}
