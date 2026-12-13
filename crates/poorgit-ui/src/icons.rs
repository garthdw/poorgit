//! lazygit's Nerd Font icons (`pkg/gui/presentation/icons`), shown once `gui.nerdFontsVersion`
//! is set. Nerd Fonts 3 moved some of version 2's code points, so a few icons differ by version.

use poorgit_config::NerdFontsVersion;
use ratatui::style::{Color, Style};

use crate::file_icons;

/// A file's icon and the colour lazygit draws it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIcon {
    pub glyph: &'static str,
    color: u32,
}

impl FileIcon {
    pub const fn new(glyph: &'static str, color: u32) -> Self {
        Self { glyph, color }
    }

    pub fn style(self) -> Style {
        Style::new().fg(Color::from_u32(self.color))
    }
}

/// What a file's row is, for the icon it falls back on when neither its name nor its extension
/// has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    File,
    Directory,
    Submodule,
}

/// The remotes' hosts with icons of their own, by what their URLs contain.
const REMOTE_HOSTS: [(&str, &str); 14] = [
    ("github.com", "\u{e709}"),
    ("bitbucket.org", "\u{e703}"),
    ("gitlab.com", "\u{f296}"),
    ("dev.azure.com", "\u{f0805}"),
    ("codeberg.org", "\u{f330}"),
    ("git.FreeBSD.org", "\u{f30c}"),
    ("gitlab.archlinux.org", "\u{f303}"),
    ("gitlab.freedesktop.org", "\u{f360}"),
    ("gitlab.gnome.org", "\u{f361}"),
    ("gnu.org", "\u{e779}"),
    ("invent.kde.org", "\u{f373}"),
    ("kernel.org", "\u{f31a}"),
    ("salsa.debian.org", "\u{f306}"),
    ("sr.ht", "\u{f1db}"),
];

pub const TAG: &str = "\u{f02b}";
pub const STASH: &str = "\u{f01c}";

/// The icons of a Nerd Fonts version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Icons(pub NerdFontsVersion);

impl Icons {
    fn pick(self, v2: &'static str, v3: &'static str) -> &'static str {
        match self.0 {
            NerdFontsVersion::V2 => v2,
            NerdFontsVersion::V3 => v3,
        }
    }

    pub fn branch(self) -> &'static str {
        self.pick("\u{fb2b}", "\u{f062c}")
    }

    /// A commit's, or a merge's.
    pub fn commit(self, merge: bool) -> &'static str {
        if merge {
            self.pick("\u{fb2c}", "\u{f062d}")
        } else {
            self.pick("\u{fc16}", "\u{f0718}")
        }
    }

    /// A linked worktree's, or one whose directory is gone.
    pub fn linked_worktree(self, missing: bool) -> &'static str {
        if missing {
            self.pick("\u{f839}", "\u{f033a}")
        } else {
            self.pick("\u{f838}", "\u{f0339}")
        }
    }

    /// A remote's: its host's, by its URL, or git's.
    pub fn remote(self, url: &str) -> &'static str {
        match REMOTE_HOSTS.iter().find(|(host, _)| url.contains(host)) {
            Some(("dev.azure.com", _)) if self.0 == NerdFontsVersion::V2 => "\u{fd03}",
            Some((_, icon)) => icon,
            None => self.pick("\u{f7a1}", "\u{f02a2}"),
        }
    }

    /// The icon of the file or directory at `path`, as lazygit's `IconForFile`: by its name,
    /// then its extension, then what it is.
    pub fn file(self, path: &str, kind: FileKind) -> FileIcon {
        let name = path.rsplit('/').next().unwrap_or(path);
        if let Some(icon) = lookup(file_icons::NAMES, name) {
            return icon;
        }
        // As Go's `filepath.Ext`: from the last dot of the name, the dot included.
        if let Some(dot) = name.rfind('.') {
            let extension = name[dot..].to_lowercase();
            let v2 = (self.0 == NerdFontsVersion::V2)
                .then(|| lookup(file_icons::EXTENSIONS_V2, &extension))
                .flatten();
            if let Some(icon) = v2.or_else(|| lookup(file_icons::EXTENSIONS, &extension)) {
                return icon;
            }
        }
        match kind {
            FileKind::Submodule => file_icons::DEFAULT_SUBMODULE,
            FileKind::Directory => file_icons::DEFAULT_DIRECTORY,
            FileKind::File => file_icons::DEFAULT_FILE,
        }
    }
}

fn lookup(table: &[(&str, FileIcon)], key: &str) -> Option<FileIcon> {
    table
        .binary_search_by(|(entry, _)| (*entry).cmp(key))
        .ok()
        .map(|index| table[index].1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const V3: Icons = Icons(NerdFontsVersion::V3);
    const V2: Icons = Icons(NerdFontsVersion::V2);

    #[test]
    fn picks_a_files_icon_as_lazygit_does() {
        let glyph = |icons: Icons, path, kind| icons.file(path, kind).glyph;
        assert_eq!(glyph(V3, "src/main.rs", FileKind::File), "\u{e68b}");
        assert_eq!(
            glyph(V3, "docs/README.MD", FileKind::File),
            glyph(V3, "readme.md", FileKind::File),
            "an extension by its lowercase"
        );
        assert_eq!(
            glyph(V3, ".gitignore", FileKind::File),
            "\u{f02a2}",
            "by name first"
        );
        assert_eq!(
            glyph(V3, "unknown", FileKind::File),
            file_icons::DEFAULT_FILE.glyph
        );
        assert_eq!(
            glyph(V3, "src", FileKind::Directory),
            file_icons::DEFAULT_DIRECTORY.glyph
        );
        assert_eq!(
            glyph(V3, "vendor/thing", FileKind::Submodule),
            file_icons::DEFAULT_SUBMODULE.glyph
        );
        assert_eq!(glyph(V2, "app.vue", FileKind::File), "\u{fd42}");
        assert_eq!(glyph(V3, "app.vue", FileKind::File), "\u{e6a0}");
    }

    #[test]
    fn picks_git_icons_by_version() {
        assert_eq!(V3.commit(true), "\u{f062d}");
        assert_eq!(V2.commit(false), "\u{fc16}");
        assert_eq!(V3.remote("git@github.com:a/b.git"), "\u{e709}");
        assert_eq!(V3.remote("https://dev.azure.com/a"), "\u{f0805}");
        assert_eq!(V2.remote("https://dev.azure.com/a"), "\u{fd03}");
        assert_eq!(V3.remote("/srv/git/b.git"), "\u{f02a2}");
    }

    #[test]
    fn keeps_the_generated_tables_sorted_for_lookup() {
        for table in [
            file_icons::NAMES,
            file_icons::EXTENSIONS,
            file_icons::EXTENSIONS_V2,
        ] {
            assert!(table.windows(2).all(|pair| pair[0].0 < pair[1].0));
        }
    }
}
