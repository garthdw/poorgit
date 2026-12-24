//! The messages, which `docs/contributing/internals/json-cli.md` describes and
//! `extensions/vscode/src/client.ts` restates in TypeScript.

use libghostty_vt::style::{Style as TermStyle, StyleColor, Underline};
use poorgit_core::FileLineCounts;
use poorgit_core::reviews::place_name;
use poorgit_git::File;
use poorgit_hosting::pull_request::{
    self, Checks, RemarkKind, Reviewable, State, ThreadState, Threads,
};
use poorgit_term::Row as TermRow;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Raised by a change that an older frontend would misread.
pub const VERSION: u32 = 1;

#[derive(Debug, Deserialize)]
pub struct Call {
    pub id: Value,
    #[serde(flatten)]
    pub method: Method,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "camelCase")]
pub enum Method {
    Initialize(Initialize),
    PullRequests,
    #[serde(rename_all = "camelCase")]
    OpenPullRequest {
        number: u64,
    },
    #[serde(rename_all = "camelCase")]
    OrderFiles {
        pull_request: u64,
    },
    #[serde(rename_all = "camelCase")]
    Diff {
        pull_request: u64,
        /// The file to give the diff of, or none for the whole diff.
        path: Option<String>,
        /// Whether the files of the whole diff are in the order of `Method::OrderFiles`, which has to have been
        /// answered: without it, a diff doesn't wait long for the order before it goes by path.
        in_order: bool,
        /// How wide the diff is laid out.
        columns: u16,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Initialize {
    pub protocol_version: u32,
    /// The path of the repository, or of a folder in it.
    pub repository: String,
    pub is_dark: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Initialized {
    pub protocol_version: u32,
    /// Whether a diff renderer gives an order for `Method::OrderFiles`.
    pub can_order_files: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    /// Empty once the account is deleted.
    pub author: String,
    /// Markdown.
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
    pub url: String,
    pub is_draft: bool,
    pub checks: Option<Checks>,
    /// Whether it can't be merged as both branches changed the same lines, as far as is known.
    pub has_conflicts: bool,
    /// Whether its hosting service will merge it by itself once it is ready.
    pub auto_merge: bool,
    /// The number of the open pull request whose branch it goes into, unless they are in a stack
    /// together.
    pub based_on: Option<u64>,
    pub stack: Option<StackEntry>,
}

/// The place of a pull request in a stack.
#[derive(Debug, Serialize)]
pub struct StackEntry {
    /// The branch that the stack goes into.
    pub base: String,
    /// From 1, the lowest.
    pub position: usize,
    pub size: usize,
}

impl From<&Reviewable> for PullRequest {
    fn from(pull_request: &Reviewable) -> Self {
        let summary = &pull_request.summary;
        Self {
            number: summary.number,
            title: summary.title.clone(),
            author: pull_request.author.clone(),
            body: pull_request.body.clone(),
            head_branch: summary.head_ref_name.clone(),
            base_branch: pull_request.base_ref_name.clone(),
            url: summary.url.clone(),
            is_draft: summary.state == State::Draft,
            checks: summary.checks,
            has_conflicts: pull_request.conflicts == Some(true),
            auto_merge: pull_request.auto_merge,
            based_on: pull_request.based_on,
            stack: pull_request.stack.as_ref().map(|stack| StackEntry {
                base: stack.base.clone(),
                position: stack.position,
                size: stack.size,
            }),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedPullRequest {
    pub files: Vec<ChangedFile>,
    pub threads: Vec<Thread>,
    /// The oldest first.
    pub remarks: Vec<Remark>,
    /// How many lines it adds in all its files, and deletes.
    pub added: u64,
    pub deleted: u64,
}

impl OpenedPullRequest {
    pub fn new(files: &[File], threads: &Threads, counts: &FileLineCounts) -> Self {
        let counts = counts.values().flatten();
        Self {
            files: files.iter().map(Into::into).collect(),
            threads: threads.threads.iter().map(Into::into).collect(),
            remarks: threads.remarks.iter().map(Into::into).collect(),
            added: counts.clone().map(|file| file.added).sum(),
            deleted: counts.map(|file| file.deleted).sum(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    pub previous_path: Option<String>,
    /// As git names it, such as `M`.
    pub status: String,
}

impl From<&File> for ChangedFile {
    fn from(file: &File) -> Self {
        Self {
            path: file.path.to_string(),
            previous_path: file.previous_path.as_ref().map(ToString::to_string),
            status: String::from_utf8_lossy(&file.short_status)
                .trim()
                .to_owned(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub path: String,
    /// Where it is, as GitHub names lines, such as `src/a.rs R9-R10`.
    pub place: String,
    pub state: &'static str,
    /// Whether commits since changed its lines, so that it is on none of the diff's rows.
    pub is_outdated: bool,
    /// The oldest first.
    pub comments: Vec<Comment>,
}

impl From<&pull_request::Thread> for Thread {
    fn from(thread: &pull_request::Thread) -> Self {
        Self {
            id: thread.id.clone(),
            path: thread.place.path.clone(),
            place: place_name(&thread.place),
            state: match thread.state() {
                ThreadState::Resolved => "resolved",
                ThreadState::Open => "open",
                ThreadState::Pending => "pending",
            },
            is_outdated: thread.is_outdated,
            comments: thread
                .comments
                .iter()
                .map(|comment| Comment {
                    author: comment.author.clone(),
                    created: comment.created,
                    body: comment.body.clone(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Comment {
    /// Empty once the account is deleted.
    pub author: String,
    /// In seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
}

/// A comment on a pull request as a whole, or a review of it.
#[derive(Debug, Serialize)]
pub struct Remark {
    #[serde(flatten)]
    pub comment: Comment,
    pub kind: &'static str,
}

impl From<&pull_request::Remark> for Remark {
    fn from(remark: &pull_request::Remark) -> Self {
        Self {
            comment: Comment {
                author: remark.author.clone(),
                created: remark.created,
                body: remark.body.clone(),
            },
            kind: match remark.kind {
                RemarkKind::Comment | RemarkKind::Commented => "commented",
                RemarkKind::Approved => "approved",
                RemarkKind::ChangesRequested => "requested changes",
                RemarkKind::Dismissed => "reviewed, since dismissed",
            },
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Diff {
    pub rows: Vec<Row>,
    pub threads: Vec<ThreadRows>,
}

/// The rows of a diff, from the first to the last, that a thread is on.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRows {
    pub thread: String,
    pub first_row: usize,
    pub last_row: usize,
}

#[derive(Debug, Serialize)]
pub struct Row {
    /// Its text, in parts of one style.
    pub spans: Vec<Span>,
    /// The style of the row after its text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rest: Option<Style>,
}

impl From<&TermRow> for Row {
    fn from(row: &TermRow) -> Self {
        Self {
            spans: row
                .line(0)
                .map(|(text, format)| Span {
                    text: text.to_owned(),
                    style: format.style.into(),
                })
                .collect(),
            rest: row.rest(0).map(Into::into),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Span {
    pub text: String,
    #[serde(flatten)]
    pub style: Style,
}

/// What isn't there is as the frontend draws plain text.
#[derive(Debug, Serialize)]
pub struct Style {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground: Option<Color>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<Color>,
    #[serde(skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub faint: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub inverse: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub strikethrough: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub underline: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl From<TermStyle> for Style {
    fn from(style: TermStyle) -> Self {
        Self {
            foreground: color(style.fg_color),
            background: color(style.bg_color),
            bold: style.bold,
            italic: style.italic,
            faint: style.faint,
            inverse: style.inverse,
            strikethrough: style.strikethrough,
            underline: style.underline != Underline::None,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Color {
    /// One of a terminal's 256.
    Palette(u8),
    /// Such as `#ff8000`.
    Rgb(String),
}

fn color(color: StyleColor) -> Option<Color> {
    match color {
        StyleColor::None => None,
        StyleColor::Palette(index) => Some(Color::Palette(index.0)),
        StyleColor::Rgb(rgb) => Some(Color::Rgb(format!(
            "#{:02x}{:02x}{:02x}",
            rgb.r, rgb.g, rgb.b
        ))),
    }
}
