//! What differs between the systems poorgit runs on, behind one interface, so that the other crates
//! don't have to ask which one it is.

use std::ffi::OsStr;
use std::os::unix::fs::{DirEntryExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

pub mod desktop;
pub mod git;
pub mod pty;
pub mod shell;

/// Whether `path` is a file that can be run.
pub fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The path of the file that `parent` has as `name`, spelled as it is on disk: a file system may
/// ignore case, or how a letter's accents are encoded. A link isn't followed.
pub fn spelled_on_disk(parent: &Path, name: &OsStr) -> Option<PathBuf> {
    let found = parent.join(name).symlink_metadata().ok()?;
    let entries = std::fs::read_dir(parent).ok()?.filter_map(Result::ok);
    // Hard links are the same file too.
    let same = entries.filter(|entry| entry.ino() == found.ino());
    same.max_by_key(|entry| entry.file_name() == name)
        .map(|entry| entry.path())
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

fn xdg_home(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

fn poorgit_in(directory: PathBuf) -> PathBuf {
    directory.join("poorgit")
}
