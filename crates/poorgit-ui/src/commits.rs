//! The commits panel's lines, as lazygit's `presentation/commits.go` draws them.

use crate::emoji::emojize;
use crate::icons::Icons;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::list::Listed;
use crate::theme::{Palette, Theme};
use md5::{Digest as _, Md5};
use poorgit_config::Background;
use poorgit_core::{GraphedCommits, todo_count};
use poorgit_git::{Bisect, BisectMark, Commit, CommitStatus, TodoCommand};
use poorgit_graph::Graph;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Commits a panel lists, with what is known of them all.
#[derive(Debug, Default)]
pub struct CommitList {
    pub listed: Listed<Commit>,
    pub graph: Graph,
    /// How many were read at most, or `None` once they all are.
    pub limit: Option<usize>,
    /// Those whose line marks them as the head of a branch of the stack.
    pub stack_branch_heads: HashSet<String>,
}

impl CommitList {
    /// Whether it has commits that reading at most `limit` leaves out, as when that was asked for
    /// before all of them were.
    pub fn has_more_than(&self, limit: Option<usize>) -> bool {
        !self.listed.items.is_empty() && self.limit.is_none() && limit.is_some()
    }

    /// Lists those `read`, at most `limit`, in a view `height` rows tall.
    pub fn set(&mut self, read: GraphedCommits, limit: Option<usize>, height: usize) {
        self.listed.set(read.commits, height);
        self.graph = read.graph;
        self.limit = limit;
    }

    /// The row that going to the bottom selects, as lazygit's `indexForGotoBottomInCommits`: the
    /// last of the rebase's todos, of a branch of the stack, of the commits not merged yet or of
    /// those above `local_from`, whichever comes first, or of them all.
    pub fn section_end(&self, local_from: Option<usize>) -> usize {
        let commits = &self.listed.items;
        let head = todo_count(commits);
        let first_merged = commits
            .iter()
            .position(|commit| commit.status == CommitStatus::Merged);
        commits
            .windows(2)
            .enumerate()
            .skip(self.listed.list.selected + 1)
            .find(|(index, pair)| {
                let next = index + 1;
                next == head
                    || Some(next) == first_merged
                    || Some(next) == local_from
                    || (pair[1].is_update_ref() && !pair[0].is_update_ref())
                    || (!pair[1].is_todo() && self.stack_branch_heads.contains(&pair[1].hash))
            })
            .map_or(commits.len().saturating_sub(1), |(index, _)| index)
    }
}

/// How the commits panel draws its lines, whichever commits it shows.
#[derive(Clone, Copy)]
pub struct LineOptions<'a> {
    /// The commits copied to paste.
    pub copied: &'a [String],
    /// Which commit is marked as the base of the next rebase, if any.
    pub marked_base: Option<usize>,
    /// Where the local commits start, below the remote ones, if they are of two branches that
    /// diverged.
    pub local_from: Option<usize>,
    pub theme: &'a Theme,
    pub background: Background,
    /// Whether emoji codes in subjects show as their emoji, as `git.parseEmoji` has it.
    pub parse_emoji: bool,
    /// `gui.commitHashLength`: how much of each hash to show, `*` in its place at 0 or below.
    pub hash_length: i32,
    /// The Nerd Font icons to show, if any.
    pub icons: Option<Icons>,
    /// The bisect under way, whose marks to show.
    pub bisect: Option<&'a Bisect>,
    pub shows_graph: bool,
}

/// Each commit's line: an arrow for the side it is on if its branches diverged, its abbreviated
/// hash in the colour of its status, or as `copied` if it is, or of its mark while bisecting, that
/// mark, a rebase todo's action, its author's initials, the graph with `selected`'s lines
/// highlighted, a mark if the next rebase is from it or takes it along, another if it is one of
/// `branch_heads`, its tags and its subject. Todos come first.
pub fn lines<'a>(
    commits: &'a [Commit],
    graph: &Graph,
    from: usize,
    selected: Option<&str>,
    branch_heads: &HashSet<String>,
    options: &LineOptions,
) -> Vec<Line<'static>> {
    let LineOptions {
        copied,
        marked_base,
        local_from,
        theme,
        background,
        parse_emoji,
        hash_length,
        icons,
        bisect,
        shows_graph,
    } = *options;
    let author_styles = RefCell::new(HashMap::new());
    let author_style = |commit: &'a Commit| -> Style {
        *author_styles
            .borrow_mut()
            .entry(commit.author_name.as_str())
            .or_insert_with(|| Style::new().fg(author_color(&commit.author_name, background)))
    };
    let todos = todo_count(commits);
    let hash_width = hash_width(commits, options);
    let bisect_width = bisect_width(bisect);
    let action_width = action_width(commits);
    let highlight = Style::new()
        .fg(theme.palette.fg)
        .add_modifier(Modifier::BOLD);
    let graph = shows_graph.then(|| {
        graph.render(
            from.saturating_sub(todos)..commits.len() - todos,
            |row| {
                let commit = &commits[todos + row];
                (&commit.hash, author_style(commit))
            },
            selected,
            theme.default_text,
            highlight,
        )
    });
    let graph = std::iter::repeat_with(Vec::new)
        .take(todos.saturating_sub(from))
        .chain(graph.into_iter().flatten())
        .chain(std::iter::repeat_with(Vec::new));
    let palette = theme.palette;
    commits
        .iter()
        .enumerate()
        .skip(from)
        .zip(graph)
        .map(|((index, commit), graph)| {
            let remote = local_from.map(|local_from| index < local_from);
            let mark = bisect.and_then(|bisect| bisect.marks.get(&commit.hash));
            let hash_style = if bisect.is_some() {
                match mark {
                    Some(mark) => Style::new().fg(bisect_color(*mark, &palette)),
                    None => theme.default_text.add_modifier(Modifier::DIM),
                }
            } else if copied.contains(&commit.hash) {
                theme.cherry_picked_commit
            } else if remote == Some(true) && commit.status != CommitStatus::Merged {
                Style::new().fg(palette.blue)
            } else {
                Style::new().fg(match commit.status {
                    CommitStatus::Unpushed => palette.red,
                    CommitStatus::Pushed => palette.yellow,
                    CommitStatus::Merged => palette.green,
                    CommitStatus::Rebasing
                    | CommitStatus::CherryPickingOrReverting
                    | CommitStatus::Conflicted => palette.blue,
                })
            };
            let mut spans = Vec::new();
            // lazygit's divergence column, which has the commit's icon where it has no arrow.
            let side = remote.map(|remote| if remote { "↓" } else { "↑" });
            if let Some(mark) = side.or(icons.map(|icons| icons.commit(commit.is_merge()))) {
                spans.extend([Span::styled(mark, hash_style), Span::raw(" ")]);
            }
            if hash_width > 0 {
                let hash = hash_text(&commit.hash, hash_length, icons.is_some());
                spans.extend([
                    Span::styled(format!("{hash:<hash_width$}"), hash_style),
                    Span::raw(" "),
                ]);
            }
            if bisect_width > 0 {
                let text = bisect.zip(mark).map(|(it, mark)| bisect_text(*mark, it));
                spans.push(Span::styled(
                    format!("{:<bisect_width$} ", text.unwrap_or_default()),
                    hash_style,
                ));
            }
            if action_width > 0 {
                let text = action_text(commit).unwrap_or_default();
                spans.push(Span::styled(
                    format!("{text:<action_width$} "),
                    Style::new().fg(action_color(commit, &palette)),
                ));
            }
            let initials = author_initials(&commit.author_name);
            if !initials.is_empty() {
                spans.push(Span::styled(initials, author_style(commit)));
                spans.push(Span::raw(" "));
            }
            spans.extend(
                graph
                    .into_iter()
                    .map(|(text, style)| Span::styled(text, style)),
            );
            if commit.status == CommitStatus::Conflicted {
                spans.push(Span::styled(
                    "<-- CONFLICT --- ",
                    Style::new().fg(palette.red),
                ));
            } else if marked_base.is_some_and(|marked| index <= marked) {
                let mark = if marked_base == Some(index) {
                    "↑↑↑ Will rebase from here ↑↑↑ "
                } else {
                    "✓ "
                };
                spans.push(Span::styled(mark, Style::new().fg(palette.yellow)));
            }
            if branch_heads.contains(&commit.hash) {
                let mark = icons.map_or("*", Icons::branch);
                spans.push(Span::styled(
                    format!("{mark} "),
                    Style::new().fg(palette.cyan).add_modifier(Modifier::BOLD),
                ));
            }
            if !commit.tags.is_empty() {
                spans.push(Span::styled(
                    format!("{} ", commit.tags.join(" ")),
                    Style::new()
                        .fg(palette.magenta)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            let subject = match &commit.subject {
                reference if commit.is_update_ref() => {
                    reference.strip_prefix("refs/heads/").unwrap_or(reference)
                }
                subject => subject,
            };
            let subject = if parse_emoji {
                emojize(subject)
            } else {
                subject.to_owned()
            };
            spans.push(Span::styled(subject, theme.default_text));
            Line::from(spans)
        })
        .collect()
}

/// The commits the hash and action columns are as wide as. Only todos have actions or lack a
/// hash, so the first commit below them stands for the rest.
fn widest(commits: &[Commit]) -> &[Commit] {
    &commits[..commits.len().min(todo_count(commits) + 1)]
}

/// As lazygit's reserved width: the widest of the hashes, and none when all are empty.
fn hash_width(commits: &[Commit], options: &LineOptions) -> usize {
    widest(commits)
        .iter()
        .map(|commit| hash_text(&commit.hash, options.hash_length, options.icons.is_some()).len())
        .max()
        .unwrap_or(0)
}

fn action_width(commits: &[Commit]) -> usize {
    widest(commits)
        .iter()
        .filter_map(action_text)
        .map(|text| text.len())
        .max()
        .unwrap_or(0)
}

/// As wide as the widest of all marks, shown or not, for the column not to change as the commits
/// scroll.
fn bisect_width(bisect: Option<&Bisect>) -> usize {
    let Some(bisect) = bisect else {
        return 0;
    };
    // There can be one for each of many thousands of commits, but only a few kinds.
    let mut kinds = Vec::new();
    for mark in bisect.marks.values() {
        if !kinds.contains(mark) {
            kinds.push(*mark);
        }
    }
    (kinds.into_iter())
        .map(|mark| Span::raw(bisect_text(mark, bisect)).width())
        .max()
        .unwrap_or(0)
}

/// lazygit's `getBisectStatusText`.
fn bisect_text(mark: BisectMark, bisect: &Bisect) -> String {
    match mark {
        BisectMark::New => format!("<-- {}", bisect.terms.new),
        BisectMark::Old => format!("<-- {}", bisect.terms.old),
        BisectMark::Current => "<-- current".into(),
        BisectMark::Skipped => "<-- skipped".into(),
        BisectMark::Candidate => "?".into(),
    }
}

/// lazygit's `getBisectStatusColor`.
fn bisect_color(mark: BisectMark, palette: &Palette) -> Color {
    match mark {
        BisectMark::New => palette.red,
        BisectMark::Old => palette.green,
        BisectMark::Skipped => palette.yellow,
        BisectMark::Current => palette.magenta,
        BisectMark::Candidate => palette.blue,
    }
}

/// The column the graph starts at in the lines of the commits from `from` on, after the icon,
/// hash, bisect, action and author columns, which the lazygit fork lines up the rows that aren't
/// commits' with.
pub fn graph_column(commits: &[Commit], from: usize, options: &LineOptions) -> usize {
    let column = |width: usize| if width > 0 { width + 1 } else { 0 };
    let initials = commits
        .iter()
        .skip(from)
        .map(|commit| Span::raw(author_initials(&commit.author_name)).width())
        .max()
        .unwrap_or(0);
    column(usize::from(options.icons.is_some()))
        + column(hash_width(commits, options))
        + column(bisect_width(options.bisect))
        + column(action_width(commits))
        + column(initials)
}

/// lazygit's `getHashText`: `hash` cut to `length`, whole if it is no longer, and `*` at 0 or
/// below, or nothing with `icons`, whose commit icon stands in for it. A todo without a commit,
/// such as an update-ref, shows nothing at 0.
fn hash_text(hash: &str, length: i32, icons: bool) -> &str {
    match usize::try_from(length) {
        Ok(length) if length >= hash.len() => hash,
        Ok(length) if length > 0 => hash.get(..length).unwrap_or(hash),
        _ if icons => "",
        _ => "*",
    }
}

/// lazygit's `getActionText`: a todo's command, with a fixup's flag, which changes whose
/// message is kept.
fn action_text(commit: &Commit) -> Option<String> {
    let action = commit.action.as_ref()?;
    let name = action.command.name();
    Some(
        if action.command == TodoCommand::Fixup && !action.flag.is_empty() {
            format!("{name} {}", action.flag)
        } else {
            name.to_owned()
        },
    )
}

/// lazygit's `actionColorMap`.
fn action_color(commit: &Commit, palette: &Palette) -> Color {
    if commit.status == CommitStatus::Conflicted {
        return palette.red;
    }
    match commit.action.as_ref().map(|action| action.command) {
        Some(TodoCommand::Pick) => palette.cyan,
        Some(TodoCommand::Drop) => palette.red,
        Some(TodoCommand::Edit) => palette.green,
        Some(TodoCommand::Fixup) => palette.magenta,
        _ => palette.yellow,
    }
}

/// lazygit's `getInitials`: a wide first character alone, else the first letters of the first
/// two words, or the first two letters of a single word.
fn author_initials(name: &str) -> String {
    let Some(first) = name.chars().next() else {
        return String::new();
    };
    if Span::raw(first.to_string()).width() > 1 {
        return first.to_string();
    }
    let mut words = name.split(' ');
    match (words.next(), words.next()) {
        (Some(first), Some(second)) => first
            .chars()
            .take(1)
            .chain(second.chars().take(1))
            .collect(),
        _ => name.chars().take(2).collect(),
    }
}

/// lazygit's colour for an author: a hue, saturation and lightness picked by a hash of the
/// name, in HSLuv so that every author reads about as well against the background.
fn author_color(name: &str, background: Background) -> Color {
    let hash = Md5::digest(name.as_bytes());
    // lazygit's `randFloat`: the bytes summed modulo 100, as a fraction.
    let fraction = |bytes: &[u8]| {
        f64::from(
            bytes
                .iter()
                .fold(0u32, |sum, &byte| (sum + u32::from(byte)) % 100),
        ) / 100.0
    };
    let (hue, saturation, lightness) = (
        fraction(&hash[0..4]),
        fraction(&hash[4..8]),
        fraction(&hash[8..12]),
    );
    let min_lightness = match background {
        Background::Dark => 0.57,
        Background::Light => 0.31,
    };
    let (red, green, blue) = hsluv::hsluv_to_rgb(
        hue * 360.0,
        (0.8 + 0.2 * saturation) * 100.0,
        (min_lightness + 0.15 * lightness) * 100.0,
    );
    // Clamped to 0–1 first, each fits a byte.
    let byte = |channel: f64| (channel.clamp(0.0, 1.0) * 255.0) as u8;
    Color::Rgb(byte(red), byte(green), byte(blue))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    use poorgit_config::NerdFontsVersion;
    use poorgit_core::GraphedCommits;

    fn options(theme: &Theme) -> LineOptions<'_> {
        LineOptions {
            copied: &[],
            marked_base: None,
            local_from: None,
            theme,
            background: Background::Dark,
            parse_emoji: false,
            hash_length: 8,
            icons: None,
            bisect: None,
            shows_graph: true,
        }
    }

    fn graphed_lines(
        commits: &[Commit],
        branch_heads: &HashSet<String>,
        options: &LineOptions,
    ) -> Vec<Line<'static>> {
        let GraphedCommits { commits, graph, .. } = commits.to_vec().into();
        lines(&commits, &graph, 0, None, branch_heads, options)
    }

    fn commit(hash: &str, parents: &[&str], subject: &str) -> Commit {
        Commit {
            hash: hash.into(),
            parents: parents.iter().map(|&parent| parent.to_owned()).collect(),
            author_name: String::new(),
            author_email: String::new(),
            timestamp: 0,
            subject: subject.into(),
            tags: Vec::new(),
            status: CommitStatus::Pushed,
            action: None,
            off_head: false,
            renamed_paths: Vec::new(),
        }
    }

    fn todo(hash: &str, command: TodoCommand, flag: &str, subject: &str) -> Commit {
        Commit {
            status: CommitStatus::Rebasing,
            action: Some(poorgit_git::TodoAction {
                command,
                flag: flag.into(),
            }),
            ..commit(hash, &["parent"], subject)
        }
    }

    #[test]
    fn marks_what_a_bisect_knows_of_each_commit() {
        let marks = [
            ("c1", BisectMark::New),
            ("c2", BisectMark::Candidate),
            ("c3", BisectMark::Current),
            ("c4", BisectMark::Skipped),
            ("c5", BisectMark::Old),
        ];
        let bisect = Bisect {
            terms: poorgit_git::BisectTerms::default(),
            state: poorgit_git::BisectState::Started,
            marks: marks.map(|(hash, mark)| (hash.to_owned(), mark)).into(),
            log_from: None,
        };
        let theme = Theme::new(&Default::default(), Background::Dark);
        let options = LineOptions {
            bisect: Some(&bisect),
            shows_graph: false,
            ..options(&theme)
        };
        let commits: Vec<Commit> = (0..6)
            .map(|index| commit(&format!("c{index}"), &[], "subject"))
            .collect();
        let shown = graphed_lines(&commits, &HashSet::new(), &options);
        let shown: Vec<String> = shown.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            [
                "c0             subject",
                "c1 <-- bad     subject",
                "c2 ?           subject",
                "c3 <-- current subject",
                "c4 <-- skipped subject",
                "c5 <-- good    subject",
            ]
        );
    }

    /// Where `section_end` stops on its way down `commits`.
    fn stops(commits: &[Commit], branch_heads: &[&str]) -> Vec<usize> {
        let mut list = CommitList {
            listed: commits.to_vec().into(),
            stack_branch_heads: branch_heads.iter().map(|&head| head.to_owned()).collect(),
            ..CommitList::default()
        };
        let next = |&selected: &usize| {
            list.listed.list.selected = selected;
            Some(list.section_end(None)).filter(|&end| end != selected)
        };
        std::iter::successors(Some(0), next).skip(1).collect()
    }

    #[test]
    fn stops_at_the_end_of_each_section_as_lazygit() {
        let pick = |hash| todo(hash, TodoCommand::Pick, "", "");
        let update_ref = || todo("", TodoCommand::UpdateRef, "", "refs/heads/lower");
        let made = |hash| commit(hash, &[], "");
        let merged = |hash| Commit {
            status: CommitStatus::Merged,
            ..made(hash)
        };

        let branch = [
            made("c3"),
            made("c2"),
            made("c1"),
            merged("m2"),
            merged("m1"),
        ];
        assert_eq!(stops(&branch, &[]), [2, 4]);
        assert_eq!(stops(&branch, &["c1"]), [1, 2, 4], "a branch of the stack");
        assert_eq!(stops(&branch[..3], &[]), [2], "none are merged");
        assert_eq!(stops(&branch[3..], &[]), [1], "all are merged");
        assert_eq!(stops(&[], &[]), [] as [usize; 0]);

        let rebase = [
            pick("t4"),
            pick("t3"),
            update_ref(),
            update_ref(),
            pick("t2"),
            made("c1"),
            merged("m1"),
        ];
        assert_eq!(stops(&rebase, &[]), [1, 4, 5, 6]);
    }

    #[test]
    fn leaves_out_the_graph() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let options = LineOptions {
            shows_graph: false,
            ..options(&theme)
        };
        let commits = [
            todo("aaaaaaaaaa", TodoCommand::Pick, "", "todo"),
            commit("bbbbbbbbbb", &["c"], "newer"),
            commit("cccccccccc", &[], "older"),
        ];
        let lines = graphed_lines(&commits, &HashSet::new(), &options);
        let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(
            text,
            [
                "aaaaaaaa pick todo",
                "bbbbbbbb      newer",
                "cccccccc      older"
            ]
        );
    }

    #[test]
    fn lists_todos_with_their_actions_above_the_graph() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let commits = [
            todo("", TodoCommand::UpdateRef, "", "refs/heads/topic"),
            todo("aaaaaaaaaa", TodoCommand::Fixup, "-C", "fix"),
            Commit {
                status: CommitStatus::Conflicted,
                ..todo("bbbbbbbbbb", TodoCommand::Pick, "", "stopped")
            },
            commit("cccccccccc", &[], "base"),
        ];
        let text: Vec<String> = graphed_lines(&commits, &HashSet::new(), &options(&theme))
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            text,
            [
                "         update-ref topic",
                "aaaaaaaa fixup -C   fix",
                "bbbbbbbb pick       <-- CONFLICT --- stopped",
                "cccccccc            ○ base",
            ]
        );
    }

    #[test]
    fn shows_emoji_codes_in_subjects_once_set() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let commits = [commit("aaaaaaaaaa", &[], ":sparkles: new")];
        let subject = |parse_emoji| {
            let options = LineOptions {
                parse_emoji,
                ..options(&theme)
            };
            graphed_lines(&commits, &HashSet::new(), &options)[0].to_string()
        };
        assert_eq!(subject(false), "aaaaaaaa ○ :sparkles: new");
        assert_eq!(subject(true), "aaaaaaaa ○ ✨  new");
    }

    #[test]
    fn cuts_hashes_to_commit_hash_length() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let commits = [
            todo("", TodoCommand::UpdateRef, "", "refs/heads/topic"),
            todo("aaaaaaaaaa", TodoCommand::Pick, "", "picked"),
            commit("cccccccccc", &[], "base"),
        ];
        let text = |hash_length| -> Vec<String> {
            let options = LineOptions {
                hash_length,
                ..options(&theme)
            };
            graphed_lines(&commits, &HashSet::new(), &options)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(
            text(4),
            [
                "     update-ref topic",
                "aaaa pick       picked",
                "cccc            ○ base"
            ]
        );
        assert_eq!(
            text(40),
            [
                "           update-ref topic",
                "aaaaaaaaaa pick       picked",
                "cccccccccc            ○ base"
            ],
            "the whole hash, as long as it is"
        );
        assert_eq!(
            text(0),
            [
                "  update-ref topic",
                "* pick       picked",
                "*            ○ base"
            ]
        );
        assert_eq!(
            text(-1)[0],
            "* update-ref topic",
            "as lazygit has it, a todo without a commit gets a `*` below 0"
        );
    }

    #[test]
    fn shows_commit_and_branch_icons_once_set() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let commits = [
            commit("aaaaaaaaaa", &["bbbbbbbbbb", "cccccccccc"], "merge"),
            commit("bbbbbbbbbb", &[], "base"),
        ];
        let heads = HashSet::from(["bbbbbbbbbb".to_owned()]);
        let text = |hash_length| -> Vec<String> {
            let options = LineOptions {
                icons: Some(Icons(NerdFontsVersion::V3)),
                hash_length,
                ..options(&theme)
            };
            graphed_lines(&commits, &heads, &options)
                .iter()
                .map(|line| {
                    line.to_string()
                        .split_whitespace()
                        .take(3)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        };
        assert_eq!(
            text(8),
            ["\u{f062d} aaaaaaaa ◎─╮", "\u{f0718} bbbbbbbb ○"],
            "the merge's icon"
        );
        let at_zero = text(0);
        assert!(
            at_zero[0].starts_with("\u{f062d} ◎─╮"),
            "no hash column: {at_zero:?}"
        );
        let lines = graphed_lines(
            &commits,
            &heads,
            &LineOptions {
                icons: Some(Icons(NerdFontsVersion::V3)),
                ..options(&theme)
            },
        );
        assert!(
            lines[1].to_string().ends_with("\u{f062c} base"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn marks_what_the_next_rebase_is_from_and_takes_along() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let commits = ["new", "marked", "old"].map(|subject| commit(subject, &[], subject));
        let options = LineOptions {
            marked_base: Some(1),
            ..options(&theme)
        };
        let text: Vec<String> = graphed_lines(&commits, &HashSet::new(), &options)
            .iter()
            .map(|line| line.spans[line.spans.len() - 2].to_string())
            .collect();
        assert_eq!(text[..2], ["✓ ", "↑↑↑ Will rebase from here ↑↑↑ "]);
        assert!(!text[2].contains('✓'), "{text:?}");
    }

    #[test]
    fn marks_the_head_of_a_stacked_branch_before_its_tags() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let commits = [
            Commit {
                tags: vec!["v1".into()],
                ..commit("aaaaaaaaaa", &["bbbbbbbbbb"], "top")
            },
            commit("bbbbbbbbbb", &[], "base"),
        ];
        let heads = HashSet::from(["aaaaaaaaaa".to_owned()]);
        let lines = graphed_lines(&commits, &heads, &options(&theme));
        let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(text, ["aaaaaaaa ○ * v1 top", "bbbbbbbb ○ base"]);
        let mark = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "* ")
            .map(|span| span.style);
        assert_eq!(
            mark,
            Some(
                Style::new()
                    .fg(theme.palette.cyan)
                    .add_modifier(Modifier::BOLD)
            )
        );
    }

    #[test]
    fn lines_the_graph_column_up_with_the_rows_shown() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let by = |author: &str| Commit {
            author_name: author.into(),
            ..commit("aaaaaaaaaa", &[], "")
        };
        let commits = [by("Jesse Duffield"), by("J")];
        assert_eq!(graph_column(&commits, 0, &options(&theme)), 12);
        assert_eq!(graph_column(&commits, 1, &options(&theme)), 11);
    }

    #[test]
    fn takes_initials_as_lazygit_does() {
        for (name, initials) in [
            ("Jesse Duffield", "JD"),
            ("jesse", "je"),
            ("Jesse Duffield Jr", "JD"),
            ("界 Duffield", "界"),
            ("", ""),
        ] {
            assert_eq!(author_initials(name), initials, "{name}");
        }
    }

    #[test]
    fn gives_each_author_a_lasting_colour_of_their_own() {
        let colour = author_color("Jesse Duffield", Background::Dark);
        assert_eq!(colour, author_color("Jesse Duffield", Background::Dark));
        assert_ne!(colour, author_color("Stefan Haller", Background::Dark));
        assert_ne!(colour, author_color("Jesse Duffield", Background::Light));
    }
}
