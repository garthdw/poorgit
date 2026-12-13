use std::path::{Path, PathBuf};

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
}

impl AppState {
    /// `state.yml` in `config_dir`, or without one in poorgit's directory under `$XDG_STATE_HOME`
    /// or the platform's state directory, as lazygit finds its own.
    pub fn path(config_dir: Option<&Path>) -> Option<PathBuf> {
        if let Some(dir) = config_dir {
            return Some(dir.join("state.yml"));
        }
        let state_home = std::env::var_os("XDG_STATE_HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::state_dir)
            // macOS and Windows have no state directory; lazygit's xdg library uses this one.
            .or_else(dirs::data_local_dir)?;
        Some(state_home.join("poorgit").join("state.yml"))
    }

    /// Reads `path`, falling back to the defaults where it is missing or says nothing.
    pub fn load(path: &Path) -> Result<Self> {
        let yaml = match std::fs::read_to_string(path) {
            Ok(yaml) => yaml,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        if yaml.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_saphyr::from_str(&yaml).with_context(|| format!("reading {}", path.display()))
    }

    /// Reads `path`, changes what it found with `update` and writes it back, so that what another
    /// poorgit changed in the meantime stays.
    pub fn update(path: &Path, update: impl FnOnce(&mut Self)) -> Result<()> {
        // What can't be read is replaced, as it would never be read otherwise.
        let mut state = Self::load(path).unwrap_or_default();
        update(&mut state);
        let yaml = serde_saphyr::to_string(&state)?;
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(path, yaml));
        match written {
            // As lazygit, which users with a read-only state directory asked to fail quietly.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
            written => written.with_context(|| format!("writing {}", path.display())),
        }
    }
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
            "lastupdatecheck: 0\nrecentrepos:\n- /tmp/repo\nhidecommandlog: true\n",
        )?;
        assert!(AppState::load(&path)?.hide_command_log);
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
