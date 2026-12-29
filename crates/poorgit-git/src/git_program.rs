use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use anyhow::{Result, ensure};

use crate::command_log::CommandLog;
use crate::{GitCommand, LockRecovery};

/// The git to run, and where what it is run for is logged. Each repository has its own, for the
/// sessions of a process to run different ones and keep their logs apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitProgram {
    path: Arc<OsStr>,
    log: CommandLog,
}

impl GitProgram {
    /// The git found on this machine. Finding it may run a command, so keep it rather than ask
    /// again.
    pub fn find() -> Self {
        Self::at(&poorgit_platform::git::find())
    }

    /// The git that `git.path` names, by a full path or a name on `PATH`, or the one found if it is
    /// empty.
    pub fn configured(git_path: &str) -> Result<Self> {
        if git_path.is_empty() {
            return Ok(Self::find());
        }
        let exists = if git_path.contains('/') {
            // git runs in the repository, which a relative path would be looked for in.
            Path::new(git_path).is_absolute() && Path::new(git_path).is_file()
        } else {
            poorgit_platform::on_path(git_path).is_some()
        };
        ensure!(
            exists,
            "`git.path` is '{git_path}', which isn't a program on PATH or the full path of one"
        );
        Ok(Self::at(git_path.as_ref()))
    }

    fn at(path: &OsStr) -> Self {
        Self {
            path: path.into(),
            log: CommandLog::default(),
        }
    }

    pub fn logging_to(self, log: CommandLog) -> Self {
        Self { log, ..self }
    }

    pub fn log(&self) -> &CommandLog {
        &self.log
    }

    pub(crate) fn path(&self) -> &OsStr {
        &self.path
    }

    /// git without arguments, to run with the standard library.
    pub fn command(&self) -> Command {
        poorgit_platform::command(&self.path)
    }

    /// A command that only reads, or changes nothing but an index of its own. It isn't logged: it
    /// says nothing about what poorgit did, and a refresh would bury the rest under such commands.
    pub(crate) fn reading(
        &self,
        workdir: &Path,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> GitCommand {
        GitCommand {
            logged: false,
            ..self.writing(workdir, args)
        }
    }

    /// A command that changes something, for the command log to show.
    pub(crate) fn writing(
        &self,
        workdir: &Path,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> GitCommand {
        GitCommand {
            git: self.clone(),
            workdir: workdir.to_owned(),
            args: args.into_iter().map(Into::into).collect(),
            env: Vec::new(),
            on_lock_error: LockRecovery::Retry,
            logged: true,
            streams_output: false,
        }
    }

    /// A command that only reads the repository checked out in `directory`, as `repository_in` has
    /// found it. That may be someone else's: git runs commands its config names, such as
    /// `core.fsmonitor`, and checks who owns it only if left to find it.
    pub(crate) fn reading_repository(
        &self,
        directory: &Path,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> GitCommand {
        let mut command = self.reading(directory, ["--no-optional-locks", "--work-tree=."]);
        command.args.extend(args.into_iter().map(Into::into));
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn takes_a_name_on_path_or_a_full_path() -> Result<()> {
        assert_eq!(GitProgram::configured("git")?.path(), "git");
        assert_eq!(GitProgram::configured("/bin/sh")?.path(), "/bin/sh");
        assert_eq!(GitProgram::configured("")?, GitProgram::find());
        Ok(())
    }

    #[test]
    fn refuses_a_git_that_isnt_there() {
        for program in ["no-such-git", "/no/such/git", "./git", "/"] {
            let error = GitProgram::configured(program)
                .expect_err(program)
                .to_string();
            assert!(
                error.contains(&format!("`git.path` is '{program}'")),
                "{error}"
            );
        }
    }
}
