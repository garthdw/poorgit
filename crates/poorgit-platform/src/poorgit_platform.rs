//! What differs between the systems poorgit runs on, behind one interface, so that the other crates
//! don't have to ask which one it is.

use std::ffi::OsStr;
use std::fs::DirEntry;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

pub mod desktop;
pub mod git;
pub mod pty;
pub mod shell;
pub mod socket;
pub mod terminal;

/// What git has commands it runs, such as an alias or a hook, take for the repository to use.
const INHERITED_REPOSITORY: [&str; 10] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

/// A command that runs `program`, for poorgit to start every other program with. It is without the
/// repository that git may have started poorgit for: poorgit finds its own by path, and runs git in
/// others too.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    for name in INHERITED_REPOSITORY {
        command.env_remove(name);
    }
    command
}

/// Puts `text` in the file at `path` at once, making its directory if there is none, so that neither
/// quitting meanwhile nor another poorgit that reads it finds half of it.
pub fn replace_file(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

/// Until it is dropped, `<ctrl+c>` in the terminal is only for what poorgit runs there. They are one
/// group to the terminal, which signals them all.
#[cfg(unix)]
pub struct LeavingInterrupts([(libc::c_int, libc::sigaction); 2]);

#[cfg(unix)]
impl LeavingInterrupts {
    pub fn start() -> std::io::Result<Self> {
        // A handler, as what is run would go on ignoring a signal that is ignored, but takes one
        // that is handled as usual.
        extern "C" fn leave(_: libc::c_int) {}
        let handle = |signal| {
            // SAFETY: zeroes are a valid `sigaction`, and `leave` does nothing that a handler can't.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = leave as extern "C" fn(libc::c_int) as libc::sighandler_t;
                action.sa_flags = libc::SA_RESTART;
                let mut before = std::mem::zeroed();
                if libc::sigaction(signal, &raw const action, &raw mut before) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok((signal, before))
            }
        };
        Ok(Self([handle(libc::SIGINT)?, handle(libc::SIGQUIT)?]))
    }
}

#[cfg(unix)]
impl Drop for LeavingInterrupts {
    fn drop(&mut self) {
        for (signal, before) in &self.0 {
            // SAFETY: `before` is what `sigaction` gave for the same signal, so it can't fail.
            unsafe { libc::sigaction(*signal, before, std::ptr::null_mut()) };
        }
    }
}

/// Until it is dropped, `<ctrl+c>` in the console is only for what poorgit runs there, though the
/// console tells both.
#[cfg(windows)]
pub struct LeavingInterrupts(());

#[cfg(windows)]
unsafe extern "system" fn leave(event: u32) -> windows_sys::core::BOOL {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    (event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT).into()
}

#[cfg(windows)]
impl LeavingInterrupts {
    pub fn start() -> std::io::Result<Self> {
        // SAFETY: `leave` is a function, there for as long as poorgit runs.
        match unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(leave), 1) }
        {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(Self(())),
        }
    }
}

#[cfg(windows)]
impl Drop for LeavingInterrupts {
    fn drop(&mut self) {
        // SAFETY: as in `start`, which added it, so it can't fail.
        unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(leave), 0) };
    }
}

/// Stops poorgit, and what was started with it, until the shell it was started from continues it.
#[cfg(unix)]
pub fn suspend() -> std::io::Result<()> {
    // SAFETY: `kill` only takes numbers; 0 is this process group.
    if unsafe { libc::kill(0, libc::SIGTSTP) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Another thread may be the one to take the signal, which stops this one a moment later. It
    // mustn't go on to use the terminal before that.
    std::thread::sleep(std::time::Duration::from_millis(100));
    Ok(())
}

#[cfg(windows)]
pub fn suspend() -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Windows can't suspend poorgit",
    ))
}

/// Whether `path` is a file that can be run.
#[cfg(unix)]
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// Whether `path` is a file, as Windows has no permission to run one.
#[cfg(windows)]
pub fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// The path of the file that `parent` has as `name`, spelled as it is on disk: a file system may
/// ignore case, or how a letter's accents are encoded. A link isn't followed.
pub fn spelled_on_disk(parent: &Path, name: &OsStr) -> Option<PathBuf> {
    let found = file_id(&parent.join(name))?;
    let entries = std::fs::read_dir(parent).ok()?.filter_map(Result::ok);
    // Hard links are the same file too.
    let same = entries.filter(|entry| entry_id(entry).as_ref() == Some(&found));
    same.max_by_key(|entry| entry.file_name() == name)
        .map(|entry| entry.path())
}

/// What tells the file at `path` from the others in its directory. A link isn't followed.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;

    Some(path.symlink_metadata().ok()?.ino())
}

#[cfg(unix)]
fn entry_id(entry: &DirEntry) -> Option<u64> {
    use std::os::unix::fs::DirEntryExt as _;

    Some(entry.ino())
}

/// What tells the file at `path` from others, while this is held. A link isn't followed.
#[cfg(windows)]
fn file_id(path: &Path) -> Option<same_file::Handle> {
    use std::os::windows::fs::OpenOptionsExt as _;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    /// Without it, a directory can't be opened.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    let file = std::fs::OpenOptions::new()
        // Enough to ask for the ID, and allowed on a file that can't be read.
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    same_file::Handle::from_file(file).ok()
}

#[cfg(windows)]
fn entry_id(entry: &DirEntry) -> Option<same_file::Handle> {
    file_id(&entry.path())
}

/// The first file called `program` in the directories of `PATH`.
pub fn on_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(program))
        .find(|path| path.is_file())
}

/// poorgit's directory under `$XDG_CONFIG_HOME` or the platform's config directory.
pub fn config_dir() -> Option<PathBuf> {
    xdg_home("XDG_CONFIG_HOME")
        .or_else(dirs::config_dir)
        .map(poorgit_in)
}

/// poorgit's directory under `$XDG_STATE_HOME` or the platform's state directory.
pub fn state_dir() -> Option<PathBuf> {
    xdg_home("XDG_STATE_HOME")
        .or_else(dirs::state_dir)
        // macOS and Windows have no state directory; lazygit's xdg library uses this one.
        .or_else(dirs::data_local_dir)
        .map(poorgit_in)
}

/// poorgit's directory under the platform's cache directory.
pub fn cache_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(poorgit_in)
}

/// `path` with the user's home directory as `~`.
pub fn with_tilde(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| Some(path.strip_prefix(home).ok()?.to_owned())) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

fn xdg_home(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

fn poorgit_in(directory: PathBuf) -> PathBuf {
    directory.join("poorgit")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn shortens_the_home_directory() {
        let home = dirs::home_dir().unwrap_or_default();
        assert_eq!(with_tilde(&home), "~");
        let inside = Path::new("~").join("code");
        assert_eq!(with_tilde(&home.join("code")), inside.display().to_string());
        assert_eq!(with_tilde(Path::new("elsewhere")), "elsewhere");
    }

    #[cfg(unix)]
    #[test]
    fn leaves_an_interrupt_to_what_it_runs() -> anyhow::Result<()> {
        use std::os::unix::process::ExitStatusExt as _;

        let leaving = LeavingInterrupts::start()?;
        // SAFETY: it only sends a signal, which would end the tests if it weren't handled.
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        let status = command("sh").args(["-c", "kill -INT $$"]).status()?;
        assert_eq!(status.signal(), Some(libc::SIGINT));
        drop(leaving);
        // SAFETY: with no action to set, it only reads the one there is.
        let action = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGINT, std::ptr::null(), &raw mut action);
            action
        };
        assert_eq!(action.sa_sigaction, libc::SIG_DFL);
        Ok(())
    }
}
