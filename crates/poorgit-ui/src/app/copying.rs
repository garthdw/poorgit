//! Copying what is selected to the clipboard.

use poorgit_core::pull_requests::commit_page;
use poorgit_core::{Command, DiffSelection, TextToCopy};
use poorgit_diff::{DiffLine, FileLines, Kind};
use poorgit_filetree::Node;
use poorgit_git::bstr::{BStr, ByteSlice};

use super::{App, Effect, STILL_READING, View};
use crate::popup::Chosen;
use crate::text::shorten;

const COPY_MENU: &str = "Copy to clipboard";

/// How much of what is copied to say.
const SHOWN_WIDTH: usize = 50;

/// What a key copies to the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyAction {
    /// Copies the name, path or hash of what is selected.
    Selected,
    CommitMenu,
    FileMenu,
    DiffLines,
}

impl CopyAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            CopyAction::Selected => "Copy name, path or hash to clipboard",
            CopyAction::CommitMenu => "Copy commit attribute to clipboard",
            CopyAction::FileMenu => "Copy to clipboard",
            CopyAction::DiffLines => "Copy selected diff lines to clipboard",
        }
    }
}

impl App {
    pub(super) fn copy(&mut self, action: CopyAction) -> Vec<Effect> {
        match action {
            CopyAction::Selected => return self.copy_selected(),
            CopyAction::CommitMenu => self.open_copy_commit_menu(),
            CopyAction::FileMenu => self.open_copy_file_menu(),
            CopyAction::DiffLines => return self.copy_diff_lines(),
        }
        vec![]
    }

    /// lazygit's `handleCopySelectedSideContextItemToClipboard`: the name, path or hash of what
    /// is selected in the focused panel.
    pub(super) fn copy_selected(&self) -> Vec<Effect> {
        let view = self.view(self.panels.focused());
        let text = match view {
            View::Files | View::CommitFiles | View::ReviewFiles => {
                self.focused_node().map(|node| node.path().to_string())
            }
            View::LocalBranches | View::RemoteBranches | View::Tags => {
                self.selected_ref().map(|(_, name)| name)
            }
            View::Submodules => {
                (self.panels.submodules().selected()).map(|submodule| submodule.name.clone())
            }
            _ => self.selected_hash(view).map(|hash| {
                let length = match self.config.git.truncate_copied_commit_hashes_to {
                    0 => hash.len(),
                    length => length,
                };
                hash.chars().take(length).collect()
            }),
        };
        let copied = text.filter(|text| !text.is_empty()).map(|text| {
            let what = format!("'{}'", shorten(&text, SHOWN_WIDTH));
            Effect::Copy {
                text,
                what: what.into(),
            }
        });
        copied.into_iter().collect()
    }

    /// lazygit's `copyCommitAttribute`.
    pub(super) fn open_copy_commit_menu(&mut self) {
        let hash = self.selected_hash(self.view(self.panels.focused()));
        // Some todo items of a rebase have no commit.
        let Some(hash) = hash.filter(|hash| !hash.is_empty()).map(str::to_owned) else {
            return;
        };
        let read = |text: fn(String) -> TextToCopy| Chosen::ReadToCopy(text(hash.clone()));
        let url = commit_page(&hash, &self.panels.remotes().items, &self.config.services);
        let items = [
            (
                "Commit hash (full)",
                None,
                Chosen::Copy {
                    text: hash.clone(),
                    what: "Commit hash",
                },
            ),
            ("Commit subject", Some('s'), read(TextToCopy::CommitSubject)),
            (
                "Commit message (subject and body)",
                Some('m'),
                read(TextToCopy::CommitMessage),
            ),
            (
                "Commit message body",
                Some('b'),
                read(TextToCopy::CommitBody),
            ),
            (
                "Commit URL",
                Some('u'),
                url.map_or_else(Chosen::Refused, |text| Chosen::Copy {
                    text,
                    what: "Commit URL",
                }),
            ),
            ("Commit diff", Some('d'), read(TextToCopy::CommitDiff)),
            ("Commit author", Some('a'), read(TextToCopy::CommitAuthor)),
            ("Commit tags", Some('t'), read(TextToCopy::CommitTags)),
        ];
        self.open_menu(COPY_MENU, items);
    }

    /// lazygit's `openCopyMenu` of the files, a commit's too.
    pub(super) fn open_copy_file_menu(&mut self) {
        let view = self.view(self.panels.focused());
        let Some((tree, list)) = self.tree(view) else {
            return;
        };
        let range = self.range_of(view);
        let all = match &range {
            Some(range) => TextToCopy::CommitFiles {
                range: range.clone(),
                paths: Vec::new(),
            },
            None => TextToCopy::Changes(Vec::new()),
        };
        let of_one = |chosen: &dyn Fn(&Node) -> Chosen| match self.focused_node() {
            Some(node) if !list.selects_several() => chosen(node),
            Some(_) => Chosen::Refused(super::keys::ONLY_ONE.into()),
            None => Chosen::Refused("Nothing to copy".into()),
        };
        let mut items = vec![
            (
                "File name",
                Some('n'),
                of_one(&|node| Chosen::Copy {
                    text: file_name(node.path()).to_string(),
                    what: "File name",
                }),
            ),
            (
                "Relative path",
                Some('p'),
                of_one(&|node| Chosen::Copy {
                    text: node.path().to_string(),
                    what: "File path",
                }),
            ),
            (
                "Absolute path",
                Some('P'),
                of_one(&|node| Chosen::CopyFullPath(node.path().to_string())),
            ),
            (
                "Diff of selected file",
                Some('s'),
                of_one(&|node| {
                    let paths = tree.diff_paths(node);
                    Chosen::ReadToCopy(match &range {
                        Some(range) => TextToCopy::CommitFiles {
                            range: range.clone(),
                            paths,
                        },
                        None => TextToCopy::Changes(paths),
                    })
                }),
            ),
            ("Diff of all files", Some('a'), Chosen::ReadToCopy(all)),
        ];
        if let Some((_, hash)) = &range {
            items.push((
                "Content of selected file",
                Some('c'),
                of_one(&|node| match &node.file {
                    Some(file) => Chosen::ReadToCopy(TextToCopy::FileContent {
                        hash: hash.clone(),
                        path: file.path.clone(),
                    }),
                    None => Chosen::Refused(
                        "Cannot copy content of directories: you can only copy content of \
                         individual files"
                            .into(),
                    ),
                }),
            ));
        }
        self.open_menu(COPY_MENU, items);
    }

    pub(super) fn copy_full_path(&self, path: String) -> Effect {
        let worktree = (self.other_worktree_of_diff()).map(|worktree| worktree.path.clone());
        Effect::CopyFullPath { path, worktree }
    }

    /// lazygit's `copySelection`: the lines selected in the focused pane, not as the renderer drew
    /// them but as git's diff has them. The rows above the first file, such as a commit's message,
    /// are of no file, so they are copied as they are shown.
    pub(super) fn copy_diff_lines(&mut self) -> Vec<Effect> {
        match self.diff_lines_to_copy() {
            Ok(effect) => vec![effect],
            Err(error) => self.refuse(error),
        }
    }

    fn diff_lines_to_copy(&self) -> Result<Effect, String> {
        const NOTHING: &str = "Nothing in the selection could be found in the diff";
        let pane = self.pane(self.current_pane());
        let (Some(selection), Some(shown)) = (pane.selection(), pane.shown()) else {
            return Err(NOTHING.into());
        };
        if pane.selects_unread() {
            return Err(STILL_READING.into());
        }
        let lines = shown.diff_lines();
        let is_of_file = |shown: &Vec<DiffLine>| shown.iter().any(|line| !line.path.is_empty());
        let first_of_file = lines.iter().position(is_of_file).unwrap_or(0);
        let above: String = (shown.selected_runs(selection).into_iter().flatten())
            .take_while(|&row| row < first_of_file)
            .filter_map(|row| shown.diff.rows().get(row))
            .map(|row| format!("{}\n", row.text.trim_end()))
            .collect();
        let selected: Vec<_> = shown.selected_lines(selection).collect();
        let files = FileLines::of(selected.iter().copied());
        if !files.iter().any(FileLines::has_lines) {
            return if above.is_empty() {
                Err(NOTHING.into())
            } else {
                Ok(Effect::Copy {
                    text: above,
                    what: "Selected diff lines".into(),
                })
            };
        }
        let as_patch = !above.is_empty()
            || (selected.iter())
                .any(|line| matches!(line.kind, Kind::FileHeader | Kind::HunkHeader { .. }));
        let selection = match self.patch_commit(&shown.diff.request.source) {
            Some(hash) => DiffSelection::Commit {
                hash: hash.to_owned(),
                files,
            },
            None => shown
                .diff
                .selection(files, self.panels.files().tree.files())?,
        };
        Ok(Effect::Core(Command::ReadText(TextToCopy::DiffLines {
            above,
            selection,
            as_patch,
        })))
    }
}

fn file_name(path: &BStr) -> &BStr {
    let start = path.rfind_byte(b'/').map_or(0, |slash| slash + 1);
    path[start..].as_bstr()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::app::tests::{
        FILE1_DIFF, app_with, app_with_branches, app_with_reflog_and_tags, commit_files_app,
        commits_panel, file, into_commit_file, key, labels_shown,
    };

    fn copied(text: &str, what: &str) -> Vec<Effect> {
        vec![Effect::Copy {
            text: text.into(),
            what: what.to_owned().into(),
        }]
    }

    fn read(text: TextToCopy) -> Vec<Effect> {
        vec![Effect::Core(Command::ReadText(text))]
    }

    #[test]
    fn copies_the_name_path_or_hash_of_what_is_selected() {
        let mut app = app_with_branches();
        assert_eq!(key(&mut app, "<ctrl+o>"), copied("main", "'main'"));

        let (mut app, _) = app_with(vec![file(b" M", "src/engine")]);
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<ctrl+o>"),
            copied("src/engine", "'src/engine'")
        );

        let mut app = commits_panel(2);
        app.panels.commits_mut().listed.items[0].hash = "0123456789abcdef".into();
        assert_eq!(
            key(&mut app, "<ctrl+o>"),
            copied("0123456789ab", "'0123456789ab'")
        );
        app.config.git.truncate_copied_commit_hashes_to = 0;
        assert_eq!(
            key(&mut app, "<ctrl+o>"),
            copied("0123456789abcdef", "'0123456789abcdef'")
        );
        key(&mut app, "v");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "<ctrl+o>"), []);
        assert_eq!(app.notice.as_deref(), Some(super::super::keys::ONLY_ONE));

        let mut app = app_with_reflog_and_tags();
        key(&mut app, "4");
        key(&mut app, "]");
        assert_eq!(key(&mut app, "<ctrl+o>"), copied("r0", "'r0'"));
    }

    #[test]
    fn copies_what_is_picked_of_a_commit() {
        let mut app = commits_panel(2);
        for (picked, text) in [
            ("s", TextToCopy::CommitSubject("c0".into())),
            ("m", TextToCopy::CommitMessage("c0".into())),
            ("b", TextToCopy::CommitBody("c0".into())),
            ("d", TextToCopy::CommitDiff("c0".into())),
            ("a", TextToCopy::CommitAuthor("c0".into())),
            ("t", TextToCopy::CommitTags("c0".into())),
        ] {
            assert_eq!(key(&mut app, "y"), []);
            assert_eq!(key(&mut app, picked), read(text));
        }
        key(&mut app, "y");
        assert_eq!(key(&mut app, "<enter>"), copied("c0", "Commit hash"));
        key(&mut app, "y");
        assert_eq!(key(&mut app, "u"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("A remote named 'origin' does not exist")
        );
    }

    #[test]
    fn copies_what_is_picked_of_a_file() {
        let (mut app, _) = app_with(vec![file(b" M", "src/engine"), file(b" M", "src/mill")]);
        key(&mut app, "j");
        for (picked, effects) in [
            ("n", copied("engine", "File name")),
            ("p", copied("src/engine", "File path")),
            (
                "P",
                vec![Effect::CopyFullPath {
                    path: "src/engine".into(),
                    worktree: None,
                }],
            ),
            ("s", read(TextToCopy::Changes(vec!["src/engine".into()]))),
            ("a", read(TextToCopy::Changes(Vec::new()))),
        ] {
            key(&mut app, "y");
            assert_eq!(labels_shown(&app).len(), 5, "no content to pick");
            assert_eq!(key(&mut app, picked), effects, "{picked}");
        }

        let mut app = commit_files_app();
        let range = (Some("c2".into()), "c1".into());
        for (picked, text) in [
            (
                "s",
                TextToCopy::CommitFiles {
                    range: range.clone(),
                    paths: vec!["file1".into()],
                },
            ),
            (
                "a",
                TextToCopy::CommitFiles {
                    range,
                    paths: Vec::new(),
                },
            ),
            (
                "c",
                TextToCopy::FileContent {
                    hash: "c1".into(),
                    path: "file1".into(),
                },
            ),
        ] {
            key(&mut app, "y");
            assert_eq!(key(&mut app, picked), read(text));
        }
        key(&mut app, "k");
        key(&mut app, "y");
        assert_eq!(key(&mut app, "c"), []);
        assert!(
            (app.notice.as_deref()).is_some_and(|notice| notice.starts_with("Cannot copy content"))
        );
    }

    #[test]
    fn copies_the_lines_selected_in_a_diff() {
        let mut app = commit_files_app();
        into_commit_file(&mut app, FILE1_DIFF);
        let effects = key(&mut app, "<ctrl+o>");
        let [
            Effect::Core(Command::ReadText(TextToCopy::DiffLines {
                above,
                selection: DiffSelection::Commit { hash, files },
                as_patch: false,
            })),
        ] = effects.as_slice()
        else {
            panic!("{effects:?}");
        };
        assert_eq!((above.as_str(), hash.as_str()), ("", "c1"));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].changes.len(), 2);
    }
}
