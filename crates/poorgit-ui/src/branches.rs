//! The branches panel's lines, as lazygit's `presentation/branches.go` draws them.

use std::time::{SystemTime, UNIX_EPOCH};

use poorgit_config::ColorPatterns;
use poorgit_hosting::forge::Forges;
use poorgit_hosting::pull_request::{Checks, PullRequest, State};

use crate::icons::Icons;
use crate::theme::{self, Palette, Theme};
use poorgit_git::{Branch, RemoteBranch, UpstreamStatus, Worktree};
use ratatui::backend::IntoCrossterm;
use ratatui::crossterm::style::Stylize;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// lazygit's `branchColorPatterns`, compiled: a pattern that isn't a valid regex matches nothing,
/// as in lazygit.
#[derive(Debug, Default)]
pub struct BranchColors(Vec<(regex::Regex, Style)>);

impl BranchColors {
    pub fn new(patterns: &ColorPatterns) -> Self {
        Self(
            patterns
                .0
                .iter()
                .filter_map(|(pattern, value)| {
                    let style =
                        theme::color(value).map_or_else(Style::new, |color| Style::new().fg(color));
                    Some((regex::Regex::new(pattern).ok()?, style))
                })
                .collect(),
        )
    }

    /// The style of the branch called `name`: the first matching pattern's, else `default`.
    pub fn style(&self, name: &str, default: Style) -> Style {
        self.0
            .iter()
            .find(|(pattern, _)| pattern.is_match(name))
            .map_or(default, |(_, style)| *style)
    }
}

/// How branch lines are drawn: in the theme, `gui.branchColorPatterns`, and with icons if any.
#[derive(Debug, Clone, Copy)]
pub struct BranchLook<'a> {
    pub theme: &'a Theme,
    pub colors: &'a BranchColors,
    pub icons: Option<Icons>,
}

/// Whether the branches' lines have a column for their pull requests, and the line's if so.
#[derive(Debug, Clone, Copy)]
pub enum PullRequestColumn<'a> {
    Absent,
    Of(Option<&'a PullRequest>),
}

/// A local branch: how recently its tip was committed, or `*` if it is checked out, its pull
/// request, its name, shortened for the line to fit `width` columns, the other worktree it is
/// checked out in, and the `operation` under way on it, or else where it stands against its
/// upstream, as lazygit's `BranchStatus`.
pub fn branch_line(
    branch: &Branch,
    worktrees: &[Worktree],
    pull_request: PullRequestColumn,
    width: usize,
    operation: Option<Span<'static>>,
    look: BranchLook,
) -> Line<'static> {
    let BranchLook {
        theme,
        colors,
        icons,
    } = look;
    let palette = theme.palette;
    let recency = if branch.head {
        Span::styled("  *", Style::new().fg(palette.green))
    } else {
        recency(branch.timestamp, theme)
    };
    let pull_request = match pull_request {
        PullRequestColumn::Absent => None,
        PullRequestColumn::Of(None) => Some(Span::raw(" ")),
        PullRequestColumn::Of(Some(pull_request)) => {
            Some(pull_request_icon(pull_request, theme, icons))
        }
    };
    let status = operation.or_else(|| upstream_status(branch, theme));
    let room = width.saturating_sub(
        recency.width()
            + 1
            + pull_request.as_ref().map_or(0, |icon| icon.width() + 1)
            + status.as_ref().map_or(0, |status| status.width() + 1),
    );
    let label = branch
        .other_worktree(worktrees)
        .map(|worktree| worktree_label(branch, worktree, room, icons))
        .map(|label| Span::styled(label, theme.default_text));
    let mut spans = vec![recency, Span::raw(" ")];
    if let Some(icon) = pull_request {
        spans.extend([icon, Span::raw(" ")]);
    }
    spans.push(Span::styled(
        shorten(
            &branch.name,
            room.saturating_sub(label.as_ref().map_or(0, |label| label.width() + 1)),
        ),
        colors.style(&branch.name, theme.default_text),
    ));
    for span in label.into_iter().chain(status) {
        spans.extend([Span::raw(" "), span]);
    }
    Line::from(spans)
}

/// A pull request's icon in its state's colour, or for an open one with checks, their state's.
pub fn pull_request_icon(
    pull_request: &PullRequest,
    theme: &Theme,
    icons: Option<Icons>,
) -> Span<'static> {
    match pull_request.checks {
        Some(checks) if pull_request.state == State::Open => {
            let (icon, _, color) = checks_presentation(checks, &theme.palette);
            Span::styled(icon, Style::new().fg(color))
        }
        _ => Span::styled(
            icons.map_or("●", |icons| icons.remote(&pull_request.url)),
            Style::new().fg(state_color(pull_request.state)),
        ),
    }
}

/// The colour GitHub gives a pull request's state, as lazygit's `WithPrColor` has it.
pub fn state_color(state: State) -> Color {
    Color::from_u32(match state {
        State::Open => 0x438440,
        State::Closed => 0xc9453c,
        State::Merged => 0x8259dd,
        State::Draft => 0x676c75,
    })
}

/// The icon, words and colour of the state of a pull request's checks, as lazygit's
/// `checksStatePresentation` has them, where expected checks are in the default colour.
pub fn checks_presentation(
    checks: Checks,
    palette: &Palette,
) -> (&'static str, &'static str, Color) {
    match checks {
        Checks::Success => ("✓", "Passing", palette.green),
        Checks::Pending => ("●", "Pending", palette.yellow),
        Checks::Failure => ("✗", "Failing", palette.red),
        Checks::Error => ("!", "Error", palette.red),
        Checks::Expected => ("○", "Expected", Color::Reset),
    }
}

/// The line lazygit's `FormatPullRequestHeader` writes above a branch's log: the pull request's
/// state, its checks' and its title and number, as terminal output. Each is a link to the pull
/// request, the checks' to its checks.
pub fn pull_request_header(
    pull_request: &PullRequest,
    forges: &Forges,
    palette: &Palette,
    icons: Option<Icons>,
) -> String {
    let state = state_color(pull_request.state).into_crossterm();
    let (glyph, label) = match pull_request.state {
        State::Open => ("\u{f407}", "Open"),
        State::Closed => ("\u{ebda}", "Closed"),
        State::Merged => ("\u{f4c9}", "Merged"),
        State::Draft => ("\u{ebdb}", "Draft"),
    };
    let state_text = match icons {
        Some(icons) => format!(
            "{}  {}{}{}",
            icons.remote(&pull_request.url),
            "\u{e0b6}".with(state),
            format!("{glyph} {label}")
                .with(Color::from_u32(0xffffff).into_crossterm())
                .on(state),
            "\u{e0b4}".with(state),
        ),
        None => label.with(state).to_string(),
    };
    let mut parts = vec![hyperlink(&state_text, &pull_request.url)];
    if let Some(checks) = pull_request.checks {
        let (icon, words, color) = checks_presentation(checks, palette);
        let text = format!("{icon} {words}").with(color.into_crossterm());
        parts.push(match forges.get(pull_request.provider) {
            Some(forge) => hyperlink(&text.to_string(), &forge.checks_url(pull_request)),
            None => text.to_string(),
        });
    }
    let number = format!("#{}", pull_request.number).with(palette.cyan.into_crossterm());
    parts.push(hyperlink(
        &format!("{}  {number}", pull_request.title),
        &pull_request.url,
    ));
    parts.join("  ")
}

/// `text` as an OSC 8 link to `url`.
fn hyperlink(text: &str, url: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
}

/// Says `branch` is checked out in `worktree`, naming it if its name isn't the branch's and fits
/// in `room` columns beside the whole of the branch's.
fn worktree_label(
    branch: &Branch,
    worktree: &Worktree,
    room: usize,
    icons: Option<Icons>,
) -> String {
    let marker = icons.map_or("worktree", |icons| icons.linked_worktree());
    let named = format!("({marker} {})", worktree.name);
    if worktree.name != branch.name
        && Span::raw(&branch.name).width() + 1 + Span::raw(&named).width() <= room
    {
        named
    } else if icons.is_some() {
        marker.to_owned()
    } else {
        format!("({marker})")
    }
}

/// `name` cut to `width` columns with an ellipsis, though never to fewer than four, as lazygit
/// cuts a branch's.
pub fn shorten(name: &str, width: usize) -> String {
    let width = width.max(4);
    if Span::raw(name).width() <= width {
        return name.to_owned();
    }
    let mut kept = name.to_owned();
    while Span::raw(&kept).width() >= width {
        kept.pop();
    }
    kept + "…"
}

/// Where a branch stands against its upstream, if it has one.
fn upstream_status(branch: &Branch, theme: &Theme) -> Option<Span<'static>> {
    let palette = theme.palette;
    Some(match branch.upstream.as_ref()?.status {
        UpstreamStatus::Gone => Span::styled("(upstream gone)", Style::new().fg(palette.red)),
        UpstreamStatus::NotStored => Span::styled("?", Style::new().fg(palette.magenta)),
        UpstreamStatus::Tracking {
            ahead: 0,
            behind: 0,
        } => Span::styled("✓", Style::new().fg(palette.green)),
        UpstreamStatus::Tracking { ahead, behind } => {
            let text = match (ahead, behind) {
                (0, behind) => format!("↓{behind}"),
                (ahead, 0) => format!("↑{ahead}"),
                (ahead, behind) => format!("↓{behind}↑{ahead}"),
            };
            Span::styled(text, Style::new().fg(palette.yellow))
        }
    })
}

/// A remote's branch: how recently its tip was committed, and its name.
pub fn remote_branch_line(branch: &RemoteBranch, look: BranchLook) -> Line<'static> {
    let BranchLook {
        theme,
        colors,
        icons,
    } = look;
    let style = colors.style(&branch.name, theme.default_text);
    let mut spans = vec![recency(branch.timestamp, theme), Span::raw(" ")];
    // In the branch's colour, as lazygit draws it.
    if let Some(icons) = icons {
        spans.extend([Span::styled(icons.branch(), style), Span::raw(" ")]);
    }
    spans.push(Span::styled(branch.name.clone(), style));
    Line::from(spans)
}

/// How long ago `timestamp` was, as the branches and stash panels start each row.
pub fn recency(timestamp: i64, theme: &Theme) -> Span<'static> {
    Span::styled(
        format!("{:<3}", time_ago(timestamp)),
        Style::new().fg(theme.palette.cyan),
    )
}

/// lazygit's `UnixToTimeAgo`: the time since `timestamp` in its largest whole unit.
pub fn time_ago(timestamp: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
        .try_into()
        .unwrap_or(i64::MAX);
    seconds_ago(now.saturating_sub(timestamp))
}

fn seconds_ago(seconds: i64) -> String {
    const PERIODS: [(&str, i64); 7] = [
        ("s", 1),
        ("m", 60),
        ("h", 3600),
        ("d", 86400),
        ("w", 604_800),
        ("M", 31_536_000 / 12),
        ("y", 31_536_000),
    ];
    let (label, length) = PERIODS
        .windows(2)
        .find(|pair| seconds < pair[1].1)
        .map_or(PERIODS[6], |pair| pair[0]);
    format!("{}{label}", seconds / length)
}

#[cfg(test)]
mod tests {
    use super::*;
    use poorgit_config::Background;
    use pretty_assertions::assert_eq;

    #[test]
    fn colours_a_branch_name_by_the_first_pattern_it_matches() {
        let colors = BranchColors::new(&ColorPatterns(
            [("[", "green"), ("^feat/", "#bd5eff"), ("feat", "red")]
                .map(|(pattern, color)| (pattern.into(), color.into()))
                .into(),
        ));
        let default = Style::new().fg(ratatui::style::Color::White);
        let style = |name| colors.style(name, default);
        assert_eq!(
            style("feat/x"),
            Style::new().fg(ratatui::style::Color::from_u32(0xbd5eff))
        );
        assert_eq!(
            style("my-feat"),
            Style::new().fg(ratatui::style::Color::Red)
        );
        assert_eq!(style("main"), default, "an invalid pattern matches nothing");
    }

    fn branch(name: &str, upstream: Option<UpstreamStatus>) -> Branch {
        Branch {
            name: name.into(),
            hash: "c0".into(),
            head: true,
            detached: false,
            timestamp: 0,
            upstream: upstream.map(|status| poorgit_git::Upstream {
                reference: format!("refs/remotes/origin/{name}"),
                remote: "origin".into(),
                branch: name.into(),
                status,
                push_replaces: None,
            }),
        }
    }

    #[test]
    fn shortens_a_branch_name_to_fit_beside_its_status() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let synced = UpstreamStatus::Tracking {
            ahead: 0,
            behind: 0,
        };
        for (name, upstream, width, expected) in [
            ("branch_name", None, 15, "  * branch_name"),
            ("branch_name", None, 14, "  * branch_na…"),
            ("🍉_special_char", None, 18, "  * 🍉_special_ch…"),
            ("branch_name", Some(synced), 14, "  * branch_… ✓"),
            ("branch_name", Some(synced), 5, "  * bra… ✓"),
            ("main", Some(synced), 5, "  * main ✓"),
        ] {
            let line = branch_line(
                &branch(name, upstream),
                &[],
                PullRequestColumn::Absent,
                width,
                None,
                BranchLook {
                    theme: &theme,
                    colors: &BranchColors::default(),
                    icons: None,
                },
            );
            assert_eq!(line.to_string(), expected, "{width} columns");
        }
    }

    #[test]
    fn shows_the_operation_under_way_in_place_of_the_upstream_status() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let synced = UpstreamStatus::Tracking {
            ahead: 1,
            behind: 0,
        };
        for (upstream, width, expected) in [
            (Some(synced), 99, "  * branch_name Pushing |"),
            (Some(synced), 20, "  * branc… Pushing |"),
            (None, 99, "  * branch_name Pushing |"),
        ] {
            let line = branch_line(
                &branch("branch_name", upstream),
                &[],
                PullRequestColumn::Absent,
                width,
                Some(Span::raw("Pushing |")),
                BranchLook {
                    theme: &theme,
                    colors: &BranchColors::default(),
                    icons: None,
                },
            );
            assert_eq!(line.to_string(), expected, "{width} columns");
        }
    }

    #[test]
    fn labels_a_branch_checked_out_in_another_worktree() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let synced = Some(UpstreamStatus::Tracking {
            ahead: 0,
            behind: 0,
        });
        let icons = Some(Icons(poorgit_config::NerdFontsVersion::V3));
        for (worktree, current, upstream, icons, width, expected) in [
            (
                "linked",
                false,
                None,
                None,
                33,
                "  * branch_name (worktree linked)",
            ),
            (
                "linked",
                false,
                None,
                None,
                32,
                "  * branch_name (worktree)",
            ),
            ("linked", false, None, None, 18, "  * bra… (worktree)"),
            (
                "linked",
                false,
                synced,
                None,
                35,
                "  * branch_name (worktree linked) ✓",
            ),
            (
                "linked",
                false,
                synced,
                None,
                34,
                "  * branch_name (worktree) ✓",
            ),
            (
                "branch_name",
                false,
                None,
                None,
                99,
                "  * branch_name (worktree)",
            ),
            (
                "linked",
                false,
                None,
                icons,
                99,
                "  * branch_name (\u{f0339} linked)",
            ),
            (
                "branch_name",
                false,
                None,
                icons,
                99,
                "  * branch_name \u{f0339}",
            ),
            ("linked", false, None, icons, 12, "  * branc… \u{f0339}"),
            ("linked", true, None, None, 99, "  * branch_name"),
        ] {
            let line = branch_line(
                &branch("branch_name", upstream),
                &[Worktree {
                    name: worktree.into(),
                    path: "/linked".into(),
                    branch: Some("branch_name".into()),
                    rebasing_or_bisecting: false,
                    head: "c0".into(),
                    main: false,
                    current,
                    missing: false,
                }],
                PullRequestColumn::Absent,
                width,
                None,
                BranchLook {
                    theme: &theme,
                    colors: &BranchColors::default(),
                    icons,
                },
            );
            assert_eq!(line.to_string(), expected, "{width} columns");
        }
    }

    fn pull_request(state: State, checks: Option<Checks>) -> PullRequest {
        PullRequest {
            head_ref_name: "branch_name".into(),
            head_owner: "owner".into(),
            number: 5871,
            title: "Improve checks".into(),
            state,
            checks,
            url: "https://github.com/owner/repo/pull/5871".into(),
            provider: poorgit_hosting::Provider::GitHub,
        }
    }

    #[test]
    fn gives_every_line_a_pull_request_column_once_a_branch_has_one() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let open = pull_request(State::Open, None);
        let line = |pull_request, width, icons| {
            branch_line(
                &branch("branch_name", None),
                &[],
                pull_request,
                width,
                None,
                BranchLook {
                    theme: &theme,
                    colors: &BranchColors::default(),
                    icons,
                },
            )
        };
        let icons = Some(Icons(poorgit_config::NerdFontsVersion::V3));
        assert_eq!(
            line(PullRequestColumn::Of(Some(&open)), 99, None).to_string(),
            "  * ● branch_name"
        );
        assert_eq!(
            line(PullRequestColumn::Of(Some(&open)), 99, icons).to_string(),
            "  * \u{e709} branch_name"
        );
        assert_eq!(
            line(PullRequestColumn::Of(None), 99, None).to_string(),
            "  *   branch_name"
        );
        assert_eq!(
            line(PullRequestColumn::Of(None), 16, None).to_string(),
            "  *   branch_na…"
        );
    }

    #[test]
    fn colours_a_pull_request_by_its_state_or_an_open_ones_checks() {
        let theme = Theme::new(&Default::default(), Background::Dark);
        let palette = theme.palette;
        for (state, checks, icon, color) in [
            (State::Open, None, "●", Color::from_u32(0x438440)),
            (State::Draft, None, "●", Color::from_u32(0x676c75)),
            (State::Merged, None, "●", Color::from_u32(0x8259dd)),
            (
                State::Closed,
                Some(Checks::Failure),
                "●",
                Color::from_u32(0xc9453c),
            ),
            (State::Open, Some(Checks::Success), "✓", palette.green),
            (State::Open, Some(Checks::Pending), "●", palette.yellow),
            (State::Open, Some(Checks::Failure), "✗", palette.red),
            (State::Open, Some(Checks::Error), "!", palette.red),
            (State::Open, Some(Checks::Expected), "○", Color::Reset),
        ] {
            assert_eq!(
                pull_request_icon(&pull_request(state, checks), &theme, None),
                Span::styled(icon, Style::new().fg(color)),
                "{state:?} {checks:?}"
            );
        }
    }

    #[test]
    fn heads_a_log_with_its_pull_requests_state_checks_and_title() {
        let palette = Theme::new(&Default::default(), Background::Dark).palette;
        let link = |text: &str, url: &str| format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\");
        let url = "https://github.com/owner/repo/pull/5871";
        let number = "#5871".with(palette.cyan.into_crossterm());
        let title = link(&format!("Improve checks  {number}"), url);
        let open = "Open".with(Color::from_u32(0x438440).into_crossterm());
        let passing = "✓ Passing".with(palette.green.into_crossterm());
        assert_eq!(
            pull_request_header(
                &pull_request(State::Open, Some(Checks::Success)),
                &Forges::default(),
                &palette,
                None
            ),
            [
                link(&open.to_string(), url),
                link(&passing.to_string(), &format!("{url}/checks")),
                title.clone(),
            ]
            .join("  ")
        );
        let trailing_slash = PullRequest {
            url: format!("{url}/"),
            ..pull_request(State::Open, Some(Checks::Success))
        };
        assert!(
            pull_request_header(&trailing_slash, &Forges::default(), &palette, None)
                .contains(&format!("{url}/checks\x1b"))
        );
        assert_eq!(
            pull_request_header(
                &pull_request(State::Open, None),
                &Forges::default(),
                &palette,
                None
            ),
            [link(&open.to_string(), url), title].join("  ")
        );
    }

    #[test]
    fn badges_a_pull_requests_state_with_nerd_fonts() {
        let palette = Theme::new(&Default::default(), Background::Dark).palette;
        let header = pull_request_header(
            &pull_request(State::Merged, None),
            &Forges::default(),
            &palette,
            Some(Icons(poorgit_config::NerdFontsVersion::V3)),
        );
        let merged = Color::from_u32(0x8259dd).into_crossterm();
        let badge = format!(
            "\u{e709}  {}{}{}",
            "\u{e0b6}".with(merged),
            "\u{f4c9} Merged"
                .with(Color::from_u32(0xffffff).into_crossterm())
                .on(merged),
            "\u{e0b4}".with(merged),
        );
        assert!(
            header.starts_with(&format!(
                "\x1b]8;;https://github.com/owner/repo/pull/5871\x1b\\{badge}\x1b]8;;\x1b\\"
            )),
            "{header:?}"
        );
    }

    #[test]
    fn says_how_long_ago_in_the_largest_whole_unit() {
        for (seconds, ago) in [
            (5, "5s"),
            (59, "59s"),
            (60, "1m"),
            (7200, "2h"),
            (86400 * 3, "3d"),
            (604_800 * 2, "2w"),
            (31_536_000 / 12 * 5, "5M"),
            (31_536_000 * 3, "3y"),
        ] {
            assert_eq!(seconds_ago(seconds), ago, "{seconds}");
        }
    }
}
