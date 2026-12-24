use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

/// What poorgit remembers between runs, under lazygit's `state.yml` key names.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct AppState {
    /// Whether the command log was hidden through the extras menu, which outlasts
    /// `gui.showCommandLog`.
    #[serde(rename = "hidecommandlog")]
    pub hide_command_log: bool,
    /// The working trees opened, the latest first.
    #[serde(rename = "recentrepos")]
    pub recent_repositories: Vec<PathBuf>,
    /// The commands run from the shell prompt, the latest first.
    #[serde(rename = "shellcommandshistory")]
    pub shell_commands: Vec<String>,
}

/// Puts `command` first of the shell commands in `history`, unless it starts with a space, as
/// shells can be told to.
pub fn add_shell_command(history: &mut Vec<String>, command: &str) {
    /// lazygit's limit.
    const MOST: usize = 1000;
    if command.starts_with(' ') {
        return;
    }
    history.retain(|earlier| earlier != command);
    history.insert(0, command.to_owned());
    history.truncate(MOST);
}

impl AppState {
    /// `state.yml` in `config_dir`, or without one in poorgit's directory under `$XDG_STATE_HOME`
    /// or the platform's state directory, as lazygit finds its own.
    pub fn path(config_dir: Option<&Path>) -> Option<PathBuf> {
        let dir = config_dir
            .map(Path::to_path_buf)
            .or_else(poorgit_platform::state_dir)?;
        Some(dir.join("state.yml"))
    }

    /// Reads `path`, falling back to the defaults where it is missing or says nothing.
    pub fn load(path: &Path) -> Result<Self> {
        let yaml = crate::read_if_present(path)?;
        if yaml.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_saphyr::from_str(&yaml).with_context(|| format!("reading {}", path.display()))
    }

    /// Puts the repository at `workdir` first of the recent ones, leaving out those that are gone.
    pub fn repository_opened(&mut self, workdir: &Path) {
        // YAML has no way to write a path that isn't text.
        if workdir.to_str().is_none() {
            return;
        }
        self.recent_repositories
            .retain(|recent| recent != workdir && recent.join(".git").exists());
        self.recent_repositories.insert(0, workdir.to_owned());
    }

    /// Reads `path`, changes what it found with `update` and writes it back, so that what another
    /// poorgit changed in the meantime stays.
    pub fn update(path: &Path, update: impl FnOnce(&mut Self)) -> Result<()> {
        static UPDATING: Mutex<()> = Mutex::new(());
        let _updating = UPDATING.lock().unwrap_or_else(PoisonError::into_inner);
        // What can't be read is replaced, as it would never be read otherwise.
        let mut state = Self::load(path).unwrap_or_default();
        update(&mut state);
        let yaml = serde_saphyr::to_string(&state)?;
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| replace(path, &yaml));
        match written {
            // As lazygit, which users with a read-only state directory asked to fail quietly.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
            written => written.with_context(|| format!("writing {}", path.display())),
        }
    }
}

/// Puts `text` in the file at `path` at once, as another poorgit that read half of it would write
/// that back.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(text.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn keeps_the_state_in_the_config_directory_given() {
        assert_eq!(
            AppState::path(Some(Path::new("/config"))),
            Some(PathBuf::from("/config/state.yml"))
        );
    }

    #[test]
    fn reads_a_missing_file_as_the_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(
            AppState::load(&dir.path().join("state.yml"))?,
            AppState::default()
        );
        Ok(())
    }

    #[test]
    fn reads_lazygit_state() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.yml");
        std::fs::write(
            &path,
            "lastupdatecheck: 0\nrecentrepos:\n- /tmp/repo\nhidecommandlog: true\n\
             shellcommandshistory:\n- make\n",
        )?;
        let state = AppState::load(&path)?;
        assert!(state.hide_command_log);
        assert_eq!(state.recent_repositories, [PathBuf::from("/tmp/repo")]);
        assert_eq!(state.shell_commands, ["make"]);
        Ok(())
    }

    #[test]
    fn keeps_each_shell_command_once_unless_it_starts_with_a_space() {
        let mut history = Vec::new();
        for command in ["make", "ls", " secret", "make"] {
            add_shell_command(&mut history, command);
        }
        assert_eq!(history, ["make", "ls"]);
        for index in 0..2000 {
            add_shell_command(&mut history, &index.to_string());
        }
        assert_eq!(history.len(), 1000);
        assert_eq!(history[0], "1999");
    }

    #[test]
    fn puts_the_repository_opened_first_and_drops_those_gone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let [older, newer, gone] = ["older", "newer", "gone"].map(|name| dir.path().join(name));
        for repository in [&older, &newer] {
            std::fs::create_dir_all(repository.join(".git"))?;
        }
        std::fs::create_dir(&gone)?;
        let mut state = AppState {
            recent_repositories: vec![newer.clone(), gone, older.clone()],
            ..AppState::default()
        };
        state.repository_opened(&older);
        assert_eq!(state.recent_repositories, [older, newer]);
        Ok(())
    }

    #[test]
    fn keeps_every_update_made_at_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.yml");
        let repositories: Vec<_> = (0..20).map(|n| dir.path().join(n.to_string())).collect();
        for repository in &repositories {
            std::fs::create_dir_all(repository.join(".git"))?;
        }
        std::thread::scope(|scope| {
            let updates: Vec<_> = (repositories.iter())
                .map(|repository| {
                    let path = &path;
                    scope.spawn(move || {
                        AppState::update(path, |state| state.repository_opened(repository))
                    })
                })
                .collect();
            for update in updates {
                update
                    .join()
                    .map_err(|_| anyhow::anyhow!("an update panicked"))??;
            }
            anyhow::Ok(())
        })?;
        let mut remembered = AppState::load(&path)?.recent_repositories;
        remembered.sort();
        let mut expected = repositories;
        expected.sort();
        assert_eq!(remembered, expected);
        Ok(())
    }

    #[test]
    fn remembers_a_hidden_command_log() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("poorgit").join("state.yml");
        AppState::update(&path, |state| state.hide_command_log = true)?;
        assert!(AppState::load(&path)?.hide_command_log);
        AppState::update(&path, |state| state.hide_command_log = false)?;
        assert!(!AppState::load(&path)?.hide_command_log);
        Ok(())
    }

    #[test]
    fn replaces_a_state_it_cannot_read() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.yml");
        std::fs::write(&path, "\0\0\0")?;
        assert!(AppState::load(&path).is_err());
        AppState::update(&path, |state| state.hide_command_log = true)?;
        assert!(AppState::load(&path)?.hide_command_log);
        Ok(())
    }
}
