//! The rows of the side panels.

use std::cell::LazyCell;

use poorgit_core::{Review, wording};
use poorgit_diff::FileInPatch;
use poorgit_filetree::{Node, Row};
use poorgit_git::{File, Head};
use poorgit_hosting::pull_request::{ListPlace, Rail, Reviewable, ViewedState, place_in_list};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{operation_after, operation_on};
use crate::app::{App, CommitRow, View, first_row_shown};
use crate::branches;
use crate::commits;
use crate::emoji::emojize;
use crate::icons::{self, FileKind};
use crate::layout::{Panel, inner};
use crate::list::{List, StashEntry};
use crate::panels::CommitFiles;
use crate::reviews;
use crate::status;
use crate::widgets::tree_row::TreeRow;

/// The rows of `panel` in view, however wide they are.
pub fn panel_lines<'a>(app: &'a App, panel: Panel, area: Rect) -> Vec<Line<'a>> {
    let height = usize::from(inner(area).height);
    match app.view(panel) {
        View::Status => vec![status_line(app)],
        View::Files => file_lines(app, height),
        View::Worktrees => worktree_lines(app, height),
        View::Submodules => app
            .panels
            .submodules()
            .visible(height)
            .map(|submodule| Line::styled(submodule.name.clone(), app.theme.default_text))
            .collect(),
        View::ReviewCommits if app.reviews.awaits_commits() => {
            vec![Line::styled("loading...", app.theme.default_text)]
        }
        View::Commits | View::BranchCommits | View::ReviewCommits => {
            commit_lines(app, panel, height)
        }
        View::CommitFiles => app
            .panels
            .commit_files()
            .map(|commit_files| commit_file_lines(app, commit_files, area))
            .unwrap_or_default(),
        View::Reflog => reflog_lines(app, height),
        View::LocalBranches
        | View::Remotes
        | View::RemoteBranches
        | View::Tags
        | View::PullRequests => branch_lines(app, height),
        View::ReviewFiles => app
            .reviews
            .files()
            .map(|files| review_file_lines(app, files, height))
            .unwrap_or_default(),
        View::Stash => stash_lines(app, height),
    }
}

/// The worktrees, as lazygit's `GetWorktreeDisplayString`: `*` by the one open, then each
/// one's name and branch, or the commit a detached one is at.
pub fn worktree_lines(app: &App, height: usize) -> Vec<Line<'static>> {
    let palette = app.theme.palette;
    app.panels
        .worktrees()
        .visible(height)
        .map(|worktree| {
            let mut spans = vec![
                Span::styled(
                    if worktree.current { "  *" } else { "   " },
                    Style::new().fg(palette.green),
                ),
                Span::raw(" "),
            ];
            spans.extend(icon_before(
                app.icons().map(|icons| icons.linked_worktree()),
                app.theme.default_text,
            ));
            spans.extend([
                Span::styled(worktree.name.clone(), app.theme.default_text),
                Span::raw(" "),
                match &worktree.branch {
                    Some(branch) => Span::styled(branch.clone(), Style::new().fg(palette.cyan)),
                    None => Span::styled(
                        format!("HEAD detached at {}", worktree.head),
                        Style::new().fg(palette.yellow),
                    ),
                },
            ]);
            if worktree.main {
                spans.push(Span::styled(" (main worktree)", app.theme.default_text));
            }
            let item = status::Item::Worktree(worktree.path.clone());
            spans.extend(operation_after(app, &item));
            Line::from(spans)
        })
        .collect()
}

/// `HEAD`'s reflog: each entry's commit in blue, and why `HEAD` moved there.
fn reflog_lines(app: &App, height: usize) -> Vec<Line<'static>> {
    app.panels
        .reflog()
        .visible(height)
        .map(|entry| {
            Line::from(vec![
                Span::styled(
                    entry.hash.chars().take(8).collect::<String>(),
                    if app.copied.shown().contains(&entry.hash) {
                        app.theme.cherry_picked_commit
                    } else {
                        Style::new().fg(app.theme.palette.blue)
                    },
                ),
                Span::raw(" "),
                Span::styled(
                    if app.config.git.parse_emoji {
                        emojize(&entry.message)
                    } else {
                        entry.message.clone()
                    },
                    app.theme.default_text,
                ),
            ])
        })
        .collect()
}

/// The stash's entries: how long ago each was made, and its message.
pub fn stash_lines(app: &App, height: usize) -> Vec<Line<'static>> {
    app.panels
        .stash()
        .visible(height)
        .map(|StashEntry(entry)| {
            let mut spans = vec![
                branches::recency(entry.timestamp, &app.theme),
                Span::raw(" "),
            ];
            spans.extend(icon_before(
                app.icons().map(|_| icons::STASH),
                app.theme.default_text,
            ));
            spans.push(Span::styled(entry.message.clone(), app.theme.default_text));
            Line::from(spans)
        })
        .collect()
}

/// An icon in `style` and a space after it, if there is one to show.
fn icon_before(icon: Option<&'static str>, style: Style) -> Vec<Span<'static>> {
    icon.map(|icon| vec![Span::styled(icon, style), Span::raw(" ")])
        .unwrap_or_default()
}

/// An open pull request: what joins it to its stack or the one it is based on, the branches' mark
/// for one, and its number in the colour of its state, whether it conflicts or merges by itself once
/// it is ready, its title and its author, then how many comments the user has yet to submit.
fn review_line(app: &App, review: &Reviewable) -> Line<'static> {
    let pull_request = &review.summary;
    let pending = (review.pending > 0).then(|| {
        Span::styled(
            format!(" {} pending", review.pending),
            Style::new().fg(app.theme.palette.yellow),
        )
    });
    let list = app.reviews.list();
    // A filter may hide those that it goes with.
    let place = match list.filter() {
        Some(_) => ListPlace::default(),
        None => place_in_list(&list.items, review),
    };
    let grey = app.theme.inactive_border;
    let rail = place.rail.map(|rail| match rail {
        Rail::Lowest => "┌",
        Rail::Middle => "│",
        Rail::Highest => "└",
    });
    let joined = [
        Some(Span::raw(" ".repeat(place.indent))),
        place.is_based.then(|| Span::styled("↳", grey)),
        rail.map(|rail| Span::styled(rail, grey)),
    ];
    let mark = [
        branches::pull_request_icon(pull_request, &app.theme, app.icons()),
        Span::styled(
            format!(" #{} ", pull_request.number),
            Style::new().fg(branches::state_color(pull_request.state)),
        ),
    ];
    let on = place
        .on
        .map(|number| Span::styled(format!("on #{number} "), grey));
    // Before the title, which often leaves no room in the panel for what is after it.
    let conflicts = (review.conflicts == Some(true))
        .then(|| Span::styled("conflicts ", Style::new().fg(app.theme.palette.red)));
    let auto_merge = (review.auto_merge)
        .then(|| Span::styled("auto-merge ", Style::new().fg(app.theme.palette.magenta)));
    let about = [
        Span::styled(pull_request.title.clone(), app.theme.default_text),
        Span::styled(
            format!(" {}", review.author),
            Style::new().fg(app.theme.palette.blue),
        ),
    ];
    joined
        .into_iter()
        .flatten()
        .chain(mark)
        .chain(on)
        .chain(conflicts)
        .chain(auto_merge)
        .chain(about)
        .chain(pending)
        .collect()
}

/// The files of a pull request, as those of a commit are drawn, after a mark for what the user has
/// viewed: `✓`, on a dimmed line, or `●` where it has changed since. Those that conflict say so, as
/// does a collapsed directory of any.
fn review_file_lines(app: &App, files: &reviews::Files, height: usize) -> Vec<Line<'static>> {
    if !app.reviews.is_listed() {
        return vec![Line::styled("loading...", app.theme.default_text)];
    }
    let grey = app.theme.inactive_border;
    files
        .tree
        .rows()
        .iter()
        .skip(files.list.offset)
        .take(height)
        .map(|row| {
            let review = app.reviews.review();
            let viewed = review.and_then(|review| review.viewed(row.node.files()));
            let default = if is_generated(row.node) {
                grey
            } else {
                app.theme.default_text
            };
            let (mark, style) = match viewed {
                Some(ViewedState::Viewed) => (Span::styled("✓ ", grey), grey),
                Some(ViewedState::ChangedSince) => {
                    let yellow = Style::new().fg(app.theme.palette.yellow);
                    (Span::styled("● ", yellow), default)
                }
                Some(ViewedState::Unviewed) | None => (Span::raw("  "), default),
            };
            let status = row.node.file.as_ref().map(|file| {
                let status = change_status(app, file);
                match viewed {
                    Some(ViewedState::Viewed) => status.style(grey),
                    _ => status,
                }
            });
            let mut line = TreeRow {
                tree: &files.tree,
                row,
                status: Vec::from_iter(status),
                icon: file_icon(app, row, false, Style::new()),
                style,
                generated: is_generated(row.node).then_some(grey),
            }
            .line();
            line.spans.insert(0, mark);
            let stands_for_files = row.node.file.is_some() || files.tree.is_collapsed(row.node);
            let conflicting = review.and_then(Review::conflicting_files);
            if stands_for_files
                && conflicting
                    .is_some_and(|paths| row.node.files().any(|file| paths.contains(&file.path)))
            {
                let red = Style::new().fg(app.theme.palette.red);
                line.spans.push(Span::styled(" conflicts", red));
            }
            line
        })
        .collect()
}

/// The branches panel's tab: the local branches, the remotes, a remote's branches, the tags or
/// the open pull requests.
pub fn branch_lines(app: &App, height: usize) -> Vec<Line<'static>> {
    match app.view(Panel::Branches) {
        View::PullRequests if app.reviews.awaits_list() => {
            vec![Line::styled("loading...", app.theme.default_text)]
        }
        View::PullRequests => app
            .reviews
            .list()
            .visible(height)
            .map(|review| review_line(app, review))
            .collect(),
        View::Tags => app
            .panels
            .tags()
            .visible(height)
            .map(|tag| {
                let mut spans =
                    icon_before(app.icons().map(|_| icons::TAG), app.theme.default_text);
                spans.push(Span::styled(tag.name.clone(), app.theme.default_text));
                // As lazygit's `getTagDisplayStrings`, before the message.
                spans.extend(operation_after(app, &status::Item::Tag(tag.name.clone())));
                spans.extend([
                    Span::raw(" "),
                    Span::styled(
                        tag.message.clone(),
                        Style::new().fg(app.theme.palette.yellow),
                    ),
                ]);
                Line::from(spans)
            })
            .collect(),
        View::LocalBranches => {
            let width = usize::from(inner(app.areas().panel(Panel::Branches)).width);
            let main_branches = &app.config.git.main_branches;
            app.panels
                .branches()
                .visible(height)
                .map(|branch| {
                    let pull_request = if app.repository.pull_requests().any() {
                        branches::PullRequestColumn::Of(
                            app.repository
                                .pull_requests()
                                .shown(&branch.name, main_branches),
                        )
                    } else {
                        branches::PullRequestColumn::Absent
                    };
                    branches::branch_line(
                        branch,
                        &app.panels.worktrees().items,
                        pull_request,
                        width,
                        operation_on(app, &status::Item::Branch(branch.name.clone())),
                        app.branch_look(),
                    )
                })
                .collect()
        }
        View::Remotes => app
            .panels
            .remotes()
            .visible(height)
            .map(|remote| {
                let icon = app.icons().map(|icons| icons.remote(&remote.url));
                let mut spans = icon_before(icon, app.theme.default_text);
                spans.extend([
                    Span::styled(remote.name.clone(), app.theme.default_text),
                    Span::raw(" "),
                    Span::styled(
                        format!("{} branches", remote.branches.len()),
                        Style::new().fg(app.theme.palette.blue),
                    ),
                ]);
                let item = status::Item::Remote(remote.name.clone());
                spans.extend(operation_after(app, &item));
                Line::from(spans)
            })
            .collect(),
        View::RemoteBranches => app
            .panels
            .remote_branches()
            .iter()
            .flat_map(|open| {
                open.branches.visible(height).map(|branch| {
                    (
                        status::Item::remote_branch(&open.remote, &branch.name),
                        branch,
                    )
                })
            })
            .map(|(item, branch)| {
                let mut line = branches::remote_branch_line(branch, app.branch_look());
                line.spans.extend(operation_after(app, &item));
                line
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn status_line(app: &App) -> Line<'static> {
    let head = match (app.repository.head(), app.repository.rebased_branch()) {
        // As lazygit, the branch being rebased rather than the commit it is detached at.
        (Some(Head::Detached(_)), Some(branch)) => branch.to_owned(),
        (Some(Head::Branch(branch)), _) => branch.clone(),
        (Some(Head::Detached(id)), None) => format!("(HEAD detached at {id})"),
        (None, _) => String::new(),
    };
    let mut spans = Vec::new();
    if let Some(operation) = app.operation() {
        spans.push(Span::styled(
            format!("({}) ", wording::operation_status(operation).to_lowercase()),
            Style::new().fg(app.theme.palette.yellow),
        ));
    }
    if app.repository.bisect().is_some() {
        spans.push(Span::styled(
            "(bisecting) ",
            Style::new().fg(app.theme.palette.green),
        ));
    }
    spans.extend([
        Span::raw(format!("{} → ", app.repo_name)),
        Span::styled(head, Style::new().fg(app.theme.palette.green)),
    ]);
    Line::from(spans)
}

/// The visible commits of those `panel` lists, the selected one's lines in the graph highlighted
/// while it has focus. While commits are dragged, the stack's branches are among them, as a line
/// across the hash column and their names in yellow, and a cyan marker where the commits go, lined
/// up with the subjects, as the lazygit fork draws them.
pub fn commit_lines(app: &App, panel: Panel, height: usize) -> Vec<Line<'static>> {
    let view = app.view(panel);
    let Some(list) = app.commits_in(view) else {
        return Vec::new();
    };
    let options = match view {
        View::Commits => app.commit_line_options(),
        _ => commits::LineOptions {
            marked_base: None,
            local_from: app.local_from(view),
            bisect: None,
            ..app.commit_line_options()
        },
    };
    let listed = &list.listed;
    let offset = listed.list.offset;
    let shown: Vec<CommitRow> = match app.commit_rows(panel) {
        Some(rows) => {
            let first = first_row_shown(&rows, offset);
            rows.into_iter().skip(first).take(height).collect()
        }
        None => (offset..listed.items.len())
            .take(height)
            .map(CommitRow::Commit)
            .collect(),
    };
    let count = shown
        .iter()
        .filter(|row| matches!(row, CommitRow::Commit(_)))
        .count();
    let commits = &listed.items[..(offset + count).min(listed.items.len())];
    let selected = listed
        .selected()
        .filter(|_| app.panels.focused() == panel)
        .map(|commit| commit.hash.as_str());
    let mut lines = commits::lines(
        commits,
        &list.graph,
        offset,
        selected,
        &list.stack_branch_heads,
        &options,
    )
    .into_iter();
    let stack = LazyCell::new(|| app.update_ref_branches());
    let indent = LazyCell::new(|| commits::graph_column(commits, offset, &options));
    shown
        .iter()
        .map(|row| match *row {
            CommitRow::Commit(_) => lines.next().unwrap_or_default(),
            CommitRow::Branch { index, row } => {
                let name = stack
                    .get(index)
                    .and_then(|branches| branches.get(row))
                    .map_or("", String::as_str);
                let icon_column = if options.icons.is_some() { "  " } else { "" };
                let branch_icon = options
                    .icons
                    .map(|icons| format!("{} ", icons.branch()))
                    .unwrap_or_default();
                let rule = "─".repeat(
                    usize::try_from(options.hash_length)
                        .ok()
                        .filter(|&length| length > 0)
                        .unwrap_or(4),
                );
                Line::from(vec![
                    Span::raw(format!("{icon_column}{rule} ")),
                    Span::styled(
                        format!("{branch_icon}{name}"),
                        Style::new().fg(app.theme.palette.yellow),
                    ),
                ])
            }
            CommitRow::Heading { name, .. } => {
                Line::styled(format!("─── {name}"), app.theme.default_text)
            }
            CommitRow::Drop(_) => Line::from(vec![
                Span::raw(" ".repeat(*indent)),
                Span::styled(
                    "━━━━━━ drop here ━━━━━━",
                    Style::new()
                        .fg(app.theme.palette.cyan)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
        })
        .collect()
}

/// As lazygit's `getCommitFileLine`: each file's status in its colour, then its name, or with
/// the custom patch built from the commit, whether all of it (green ●) or some (yellow ◐) is in
/// the patch.
fn commit_file_lines(app: &App, commit_files: &CommitFiles, area: Rect) -> Vec<Line<'static>> {
    let palette = app.theme.palette;
    let tree = &commit_files.files;
    let patch = app
        .patch
        .as_ref()
        .filter(|patch| patch.commit == commit_files.hash);
    tree.rows()
        .iter()
        .skip(commit_files.list.offset)
        .take(usize::from(inner(area).height))
        .map(|row| {
            let in_patch = patch.map_or(FileInPatch::None, |patch| {
                patch.files_status(row.node.files().map(|file| file.path.to_string()))
            });
            let name_style = match in_patch {
                FileInPatch::Whole => Style::new().fg(palette.green),
                FileInPatch::Part => Style::new().fg(palette.yellow),
                FileInPatch::None if is_generated(row.node) => app.theme.inactive_border,
                FileInPatch::None => app.theme.default_text,
            };
            let status = row.node.file.as_ref().map(|file| match in_patch {
                FileInPatch::Whole => Span::styled("● ", name_style),
                FileInPatch::Part => Span::styled("◐ ", name_style),
                FileInPatch::None => change_status(app, file),
            });
            TreeRow {
                tree,
                row,
                status: Vec::from_iter(status),
                icon: file_icon(app, row, false, Style::new()),
                style: name_style,
                generated: is_generated(row.node).then_some(app.theme.inactive_border),
            }
            .line()
        })
        .collect()
}

fn is_generated(node: &Node) -> bool {
    node.file.as_ref().is_some_and(|file| file.is_generated)
}

/// How a commit or a pull request changes `file`, in its colour.
fn change_status(app: &App, file: &File) -> Span<'static> {
    let palette = app.theme.palette;
    let status = file.short_status[0];
    let style = match status {
        b'A' => Style::new().fg(palette.green),
        b'M' | b'R' => Style::new().fg(palette.yellow),
        b'D' => app.theme.unstaged_changes,
        b'C' => Style::new().fg(palette.cyan),
        b'T' => Style::new().fg(palette.magenta),
        _ => app.theme.default_text,
    };
    Span::styled(format!("{} ", char::from(status)), style)
}

pub fn file_lines(app: &App, height: usize) -> Vec<Line<'static>> {
    app.panels
        .files()
        .tree
        .rows()
        .iter()
        .skip(app.panels.files_list().offset)
        .take(height)
        .map(|row| file_line(app, row))
        .collect()
}

/// As lazygit's `getFileLine`: green once all of it is staged, yellow while only some is.
fn file_line(app: &App, row: &Row) -> Line<'static> {
    let staged = row.node.files().any(File::has_staged_changes);
    let unstaged = row.node.files().any(File::has_unstaged_changes);
    let palette = app.theme.palette;
    let name_style = match (staged, unstaged) {
        (true, false) => Style::new().fg(palette.green),
        (true, true) => Style::new().fg(palette.yellow),
        _ => app.theme.default_text,
    };
    let status = row.node.file.as_ref().map(|file| {
        let [index, worktree] = file.short_status;
        let index_style = match index {
            b'?' => app.theme.unstaged_changes,
            b' ' => name_style,
            _ => Style::new().fg(palette.green),
        };
        let worktree_style = if worktree == b' ' {
            name_style
        } else {
            app.theme.unstaged_changes
        };
        [
            Span::styled(char::from(index).to_string(), index_style),
            Span::styled(char::from(worktree).to_string(), worktree_style),
            Span::styled(" ", name_style),
        ]
    });
    let submodule = app
        .panels
        .submodules()
        .items
        .iter()
        .any(|submodule| *submodule.path.as_os_str().as_encoded_bytes() == row.node.path()[..]);
    TreeRow {
        tree: &app.panels.files().tree,
        row,
        status: status.into_iter().flatten().collect(),
        icon: file_icon(app, row, submodule, name_style),
        style: name_style,
        generated: None,
    }
    .line()
}

/// A file row's Nerd Font icon in its colour and a space after it, as lazygit draws one before
/// a file's name, unless icons or file icons are off.
fn file_icon(app: &App, row: &Row, submodule: bool, name_style: Style) -> Vec<Span<'static>> {
    let Some(icons) = app.file_icons() else {
        return Vec::new();
    };
    let kind = match &row.node.file {
        None => FileKind::Directory,
        Some(_) if submodule => FileKind::Submodule,
        Some(_) => FileKind::File,
    };
    let icon = icons.file(&row.name().to_string(), kind);
    vec![
        Span::styled(icon.glyph, icon.style()),
        Span::styled(" ", name_style),
    ]
}
