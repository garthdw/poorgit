//! The messages, which `docs/contributing/internals/json-cli.md` describes and
//! `extensions/vscode/src/protocol.ts` has in TypeScript, which a test here writes. Those the
//! extension uses of the bridge's commands and events are here, by the same names.

use poorgit_bridge::{BridgeCommand, BridgeEvent};
use poorgit_filetree::Layout;
use poorgit_git::LineCounts;
use poorgit_git::bstr::{BString, ByteSlice as _};
use poorgit_hosting::pull_request;
use serde::{Deserialize, Serialize};

/// Raised by a change that an older frontend would misread.
pub const VERSION: u32 = 1;

/// The parameters of `initialize`, which comes first and is the only message that is answered.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Initialize {
    pub protocol_version: u32,
    /// The path of the repository, or of a folder in it.
    pub repository: String,
    pub is_dark: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Initialized {
    pub protocol_version: u32,
    /// The names of the diff renderers, which `DiffView` picks from.
    pub renderers: Vec<String>,
    /// Whether a diff renderer gives an order for `FileLayout::Ordered`.
    pub can_order_files: bool,
}

/// What the frontend asks for once it is initialized. `Event`s tell of what comes of it.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Command {
    LoadPullRequests,
    SetBaseRemote {
        name: String,
    },
    AnswerCredential {
        answer: String,
    },
    OpenPullRequest {
        id: String,
    },
    LoadPullRequestLineCounts {
        id: String,
    },
    LayOutCommitFiles {
        layout: FileLayout,
    },
    DiffCommit {
        of: ChangesOf,
        hash: String,
        parent: Option<String>,
        view: DiffView,
    },
    DiffCommitFile {
        of: ChangesOf,
        hash: String,
        path: Path,
        view: DiffView,
    },
    StopDiff {
        slot: u32,
    },
    ShowChangesSince {
        pull_request: String,
        since: Option<String>,
    },
    MarkViewed {
        pull_request: String,
        path: Path,
        viewed: bool,
        goes_on: bool,
    },
    FindNextToView {
        pull_request: String,
        after: Option<Path>,
    },
    LoadStackLink {
        id: String,
    },
    LoadMerges {
        id: String,
    },
    MakeChange {
        offered: u32,
        index: u32,
        /// What the user made of `Question::message`.
        message: Option<String>,
    },
    CommentInReview {
        slot: u32,
        first_row: u32,
        last_row: u32,
        body: String,
    },
    ReplyToThread {
        pull_request: String,
        thread: String,
        body: String,
    },
    DeleteReviewComment {
        pull_request: String,
        id: String,
    },
    SubmitReview {
        pull_request: String,
        verdict: Verdict,
        summary: String,
    },
    FindAgents,
    SendToAgent {
        agent: String,
        slot: u32,
        target: CommentTarget,
        text: String,
    },
}

impl From<Command> for BridgeCommand {
    fn from(command: Command) -> Self {
        match command {
            Command::LoadPullRequests => Self::LoadPullRequests,
            Command::SetBaseRemote { name } => Self::SetBaseRemote { name },
            Command::AnswerCredential { answer } => Self::AnswerCredential { answer },
            Command::OpenPullRequest { id } => Self::OpenPullRequest { id },
            Command::LoadPullRequestLineCounts { id } => Self::LoadPullRequestLineCounts { id },
            Command::LayOutCommitFiles { layout } => Self::LayOutCommitFiles {
                layout: match layout {
                    FileLayout::Flat => Layout::Flat,
                    FileLayout::Ordered => Layout::Ordered,
                },
            },
            Command::DiffCommit {
                of,
                hash,
                parent,
                view,
            } => Self::DiffCommit {
                of: of.into(),
                hash,
                parent,
                view: view.into(),
            },
            Command::DiffCommitFile {
                of,
                hash,
                path,
                view,
            } => Self::DiffCommitFile {
                of: of.into(),
                hash,
                path: path.into(),
                view: view.into(),
            },
            Command::StopDiff { slot } => Self::StopDiff { slot },
            Command::ShowChangesSince {
                pull_request,
                since,
            } => Self::ShowChangesSince {
                pull_request,
                since,
            },
            Command::MarkViewed {
                pull_request,
                path,
                viewed,
                goes_on,
            } => Self::MarkViewed {
                pull_request,
                path: path.into(),
                viewed,
                goes_on,
            },
            Command::FindNextToView {
                pull_request,
                after,
            } => Self::FindNextToView {
                pull_request,
                after: after.map(Into::into),
            },
            Command::LoadStackLink { id } => Self::LoadStackLink { id },
            Command::LoadMerges { id } => Self::LoadMerges { id },
            Command::MakeChange {
                offered,
                index,
                message,
            } => Self::MakeChange {
                offered,
                index,
                message,
            },
            Command::CommentInReview {
                slot,
                first_row,
                last_row,
                body,
            } => Self::CommentInReview {
                slot,
                first_row,
                last_row,
                body,
            },
            Command::ReplyToThread {
                pull_request,
                thread,
                body,
            } => Self::ReplyToThread {
                pull_request,
                thread,
                body,
            },
            Command::DeleteReviewComment { pull_request, id } => {
                Self::DeleteReviewComment { pull_request, id }
            }
            Command::SubmitReview {
                pull_request,
                verdict,
                summary,
            } => Self::SubmitReview {
                pull_request,
                verdict: match verdict {
                    Verdict::Comment => pull_request::Verdict::Comment,
                    Verdict::Approve => pull_request::Verdict::Approve,
                    Verdict::RequestChanges => pull_request::Verdict::RequestChanges,
                },
                summary,
            },
            Command::FindAgents => Self::FindAgents,
            Command::SendToAgent {
                agent,
                slot,
                target,
                text,
            } => Self::SendToAgent {
                agent,
                slot,
                target: match target {
                    CommentTarget::Rows { first, last } => {
                        poorgit_bridge::CommentTarget::Rows { first, last }
                    }
                    CommentTarget::Thread { id } => poorgit_bridge::CommentTarget::Thread { id },
                },
                text,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum Verdict {
    Comment,
    Approve,
    RequestChanges,
}

/// What a comment for an agent is on.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CommentTarget {
    /// The rows of the diff shown, from the first to the last.
    Rows { first: u32, last: u32 },
    /// A thread, whose comments the agent is given with the user's own words.
    Thread { id: String },
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum FileLayout {
    /// By path.
    Flat,
    Ordered,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChangesOf {
    Commit { hash: String },
    Branch { name: String },
    PullRequest { id: String },
}

impl From<ChangesOf> for poorgit_bridge::ChangesOf {
    fn from(of: ChangesOf) -> Self {
        match of {
            ChangesOf::Commit { hash } => Self::Commit { hash },
            ChangesOf::Branch { name } => Self::Branch { name },
            ChangesOf::PullRequest { id } => Self::PullRequest { id },
        }
    }
}

impl From<poorgit_bridge::ChangesOf> for ChangesOf {
    fn from(of: poorgit_bridge::ChangesOf) -> Self {
        match of {
            poorgit_bridge::ChangesOf::Commit { hash } => Self::Commit { hash },
            poorgit_bridge::ChangesOf::Branch { name } => Self::Branch { name },
            poorgit_bridge::ChangesOf::PullRequest { id } => Self::PullRequest { id },
        }
    }
}

/// A path to give back as it came, as one that isn't UTF-8 can't be text.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(untagged)]
pub enum Path {
    Text(String),
    Bytes(Vec<u8>),
}

impl From<Path> for BString {
    fn from(path: Path) -> Self {
        match path {
            Path::Text(path) => path.into(),
            Path::Bytes(path) => path.into(),
        }
    }
}

impl From<BString> for Path {
    fn from(path: BString) -> Self {
        match path.to_str() {
            Ok(text) => Self::Text(text.to_owned()),
            Err(_) => Self::Bytes(path.into()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DiffView {
    /// Where it is shown, in place of the diff that was there.
    pub slot: u32,
    /// What its updates name it by.
    pub id: u32,
    /// An index into `Initialized::renderers`, or `None` for git's own diff.
    pub renderer: Option<u32>,
    pub columns: u16,
    pub rows: u16,
    pub rows_wanted: u32,
}

impl From<DiffView> for poorgit_bridge::DiffView {
    fn from(view: DiffView) -> Self {
        Self {
            slot: view.slot,
            id: view.id,
            renderer: view.renderer,
            columns: view.columns,
            rows: view.rows,
            rows_wanted: view.rows_wanted,
            hides_generated: None,
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    PullRequestsLoaded {
        pull_requests: Vec<PullRequest>,
        problem: Option<String>,
    },
    BaseRemoteNeeded {
        remotes: Vec<String>,
    },
    CredentialRequested {
        credential: Credential,
        /// Whether what is typed for it is to be hidden.
        is_secret: bool,
    },
    PullRequestReady {
        id: String,
        head: String,
        /// The merge base, unless only some changes are shown.
        start: String,
        /// What `ShowChangesSince` was given for the changes shown.
        since: Option<String>,
        /// Which changes the user can choose to show, all of them first.
        choices: Vec<ChangesChoice>,
    },
    CommitFilesLoaded {
        of: ChangesOf,
        /// Whether they are in the order asked for with `FileLayout::Ordered`, and not by path until
        /// it is known.
        is_ordered: bool,
        files: Vec<ChangedFile>,
        /// The `ChangedFile::display_path` of each that conflicts, those of files not shown included.
        conflicting_paths: Vec<String>,
    },
    ThreadsLoaded {
        pull_request: String,
        threads: Vec<Thread>,
        /// The oldest first.
        remarks: Vec<Remark>,
        /// Where the threads are now in the diffs shown of the pull request.
        rows: Vec<DiffThreads>,
    },
    Rendered {
        id: u32,
        /// The row that `rows` go in from, in place of those there.
        from: u32,
        rows: Vec<Row>,
        done: bool,
        threads: Vec<ThreadRows>,
    },
    DiffOrderReady {
        id: u32,
    },
    ViewedMarksChanged {
        pull_request: String,
        is_sending: bool,
        failure: Option<String>,
    },
    NextToView {
        pull_request: String,
        /// As `ChangedFile::display_path` has it, or `None` once all are viewed.
        path: Option<String>,
    },
    ChangesOffered {
        id: u32,
        pull_request: String,
        title: String,
        offers: Vec<Offer>,
    },
    ReviewChanged {
        done: Option<String>,
        failure: Option<String>,
    },
    AgentsFound(Agents),
    SentToAgent {
        to: String,
        /// Whether it is only typed in the agent's prompt, for the user to send.
        is_pasted: bool,
        failure: Option<String>,
    },
    RenderNotice {
        message: String,
    },
    Failed {
        /// `None` for what the frontend doesn't wait for.
        of: Option<FailureOf>,
        message: String,
    },
}

/// What git, or ssh under it, waits for.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum Credential {
    Username,
    Password,
    Passphrase,
    Pin,
    Token,
}

impl Event {
    /// The message for `event`, or `None` for one that the extension has no use for yet.
    pub fn from_bridge(event: BridgeEvent) -> Option<Self> {
        Some(match event {
            BridgeEvent::PullRequestsLoaded {
                pull_requests,
                problem,
            } => Self::PullRequestsLoaded {
                pull_requests: pull_requests.into_iter().map(Into::into).collect(),
                problem,
            },
            BridgeEvent::BaseRemoteNeeded { remotes } => Self::BaseRemoteNeeded { remotes },
            BridgeEvent::CredentialRequested { credential } => Self::CredentialRequested {
                credential: match credential {
                    poorgit_git::Credential::Username => Credential::Username,
                    poorgit_git::Credential::Password => Credential::Password,
                    poorgit_git::Credential::Passphrase => Credential::Passphrase,
                    poorgit_git::Credential::Pin => Credential::Pin,
                    poorgit_git::Credential::Token => Credential::Token,
                },
                is_secret: credential.is_secret(),
            },
            BridgeEvent::PullRequestReady {
                id,
                head,
                start,
                since,
                choices,
            } => Self::PullRequestReady {
                id,
                head,
                start,
                since,
                choices: choices.into_iter().map(Into::into).collect(),
            },
            BridgeEvent::CommitFilesLoaded { files } => Self::CommitFilesLoaded {
                of: files.of.into(),
                is_ordered: files.is_ordered,
                conflicting_paths: files.conflicting_paths,
                files: files.rows.into_iter().map(Into::into).collect(),
            },
            BridgeEvent::ThreadsLoaded {
                pull_request,
                threads,
                remarks,
                rows,
            } => Self::ThreadsLoaded {
                pull_request,
                threads: threads.into_iter().map(Into::into).collect(),
                remarks: remarks.into_iter().map(Into::into).collect(),
                rows: (rows.into_iter())
                    .map(|shown| DiffThreads {
                        diff: shown.diff,
                        rows: shown.rows.into_iter().map(Into::into).collect(),
                    })
                    .collect(),
            },
            BridgeEvent::Rendered { update } => Self::Rendered {
                id: update.id,
                from: update.from,
                rows: rows(update.rows),
                done: update.done,
                threads: update.threads.into_iter().map(Into::into).collect(),
            },
            BridgeEvent::DiffOrderReady { id } => Self::DiffOrderReady { id },
            BridgeEvent::ViewedMarksChanged {
                pull_request,
                is_sending,
                failure,
            } => Self::ViewedMarksChanged {
                pull_request,
                is_sending,
                failure,
            },
            BridgeEvent::NextToView { pull_request, path } => Self::NextToView {
                pull_request,
                path: path.map(|path| path.to_str_lossy().into_owned()),
            },
            BridgeEvent::ChangesOffered {
                id,
                pull_request,
                title,
                offers,
            } => Self::ChangesOffered {
                id,
                pull_request,
                title,
                offers: offers.into_iter().map(Into::into).collect(),
            },
            BridgeEvent::ReviewChanged { done, failure } => Self::ReviewChanged { done, failure },
            BridgeEvent::AgentsFound { agents } => Self::AgentsFound(agents.into()),
            BridgeEvent::SentToAgent {
                to,
                is_pasted,
                failure,
            } => Self::SentToAgent {
                to,
                is_pasted,
                failure,
            },
            BridgeEvent::RenderNotice { message } => Self::RenderNotice { message },
            BridgeEvent::Failed { of, message } => Self::Failed {
                of: of.map(Into::into),
                message,
            },
            _ => return None,
        })
    }
}

/// A change to a pull request that the user can have made with `MakeChange`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Offer {
    pub label: String,
    /// What to ask before making it, or `None` where having chosen it says enough.
    pub question: Option<Question>,
}

/// What to ask the user before making a change.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Question {
    pub title: String,
    /// Of several lines.
    pub detail: String,
    /// What the button that makes it says, in lower case.
    pub verb: String,
    /// The message to start from of the commit that it makes, for the user to edit first.
    pub message: Option<String>,
}

impl From<poorgit_bridge::Offer> for Offer {
    fn from(offer: poorgit_bridge::Offer) -> Self {
        Self {
            label: offer.label,
            question: offer.question.map(|question| Question {
                title: question.title,
                detail: question.detail,
                verb: question.verb,
                message: question.message,
            }),
        }
    }
}

/// Some of a pull request's changes, which the user can choose to show.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ChangesChoice {
    #[serde(flatten)]
    pub kind: ChangesKind,
    /// What to give `ShowChangesSince` for them.
    pub since: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChangesKind {
    All,
    SinceReview,
    LastCommits { count: u32, subject: String },
}

impl From<poorgit_bridge::ChangesChoice> for ChangesChoice {
    fn from(choice: poorgit_bridge::ChangesChoice) -> Self {
        Self {
            kind: match choice.kind {
                poorgit_bridge::ChangesKind::All => ChangesKind::All,
                poorgit_bridge::ChangesKind::SinceReview => ChangesKind::SinceReview,
                poorgit_bridge::ChangesKind::LastCommits { count, subject } => {
                    ChangesKind::LastCommits { count, subject }
                }
            },
            since: choice.since,
        }
    }
}

/// What couldn't be loaded or done.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FailureOf {
    Changes {
        of: ChangesOf,
    },
    /// The diff with this id.
    Diff {
        id: u32,
    },
    /// `ShowChangesSince`, `MarkViewed` or `FindNextToView`, which the user asked for.
    Viewing,
    /// What can be offered for this pull request: `LoadStackLink` or `LoadMerges`.
    #[serde(rename_all = "camelCase")]
    Offering {
        pull_request: String,
    },
}

impl From<poorgit_bridge::FailureOf> for FailureOf {
    fn from(of: poorgit_bridge::FailureOf) -> Self {
        match of {
            poorgit_bridge::FailureOf::Changes { of } => Self::Changes { of: of.into() },
            poorgit_bridge::FailureOf::Diff { id } => Self::Diff { id },
            poorgit_bridge::FailureOf::Viewing => Self::Viewing,
            poorgit_bridge::FailureOf::Offering { pull_request } => Self::Offering { pull_request },
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub id: String,
    pub number: u64,
    pub title: String,
    /// Empty once the account is deleted.
    pub author: String,
    /// Markdown.
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
    /// The commit its branch is at.
    pub head: String,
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
    pub stack: Option<StackPlace>,
    pub place: ListPlace,
    /// How many comments the user's pending review of it has.
    pub pending: u32,
}

/// The state of a pull request's checks taken together, as GitHub names it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Checks {
    Success,
    Pending,
    Failure,
    Error,
    Expected,
}

/// How a pull request is drawn in the list, next to those it goes with.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ListPlace {
    /// How many columns are empty before it.
    pub indent: u32,
    /// Whether it is under the one whose branch it goes into, without being in a stack with it.
    pub is_based: bool,
    /// The number of that one, where others of its stack are between them.
    pub on: Option<u64>,
    /// The part of the line that joins its stack.
    pub rail: Option<Rail>,
}

/// The part of the line that joins a stack.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum Rail {
    Lowest,
    Middle,
    Highest,
}

/// The place of a pull request in a stack.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct StackPlace {
    /// The branch that the stack goes into.
    pub base: String,
    /// From 1, the lowest.
    pub position: u32,
    pub size: u32,
}

impl From<poorgit_bridge::PullRequestRow> for PullRequest {
    fn from(pull_request: poorgit_bridge::PullRequestRow) -> Self {
        Self {
            id: pull_request.id,
            number: pull_request.number,
            title: pull_request.title,
            author: pull_request.author,
            body: pull_request.body,
            head_branch: pull_request.head_branch,
            base_branch: pull_request.base_branch,
            head: pull_request.head,
            url: pull_request.url,
            is_draft: pull_request.is_draft,
            checks: pull_request.checks.map(|checks| match checks {
                pull_request::Checks::Success => Checks::Success,
                pull_request::Checks::Pending => Checks::Pending,
                pull_request::Checks::Failure => Checks::Failure,
                pull_request::Checks::Error => Checks::Error,
                pull_request::Checks::Expected => Checks::Expected,
            }),
            has_conflicts: pull_request.has_conflicts,
            auto_merge: pull_request.auto_merge,
            based_on: pull_request.based_on,
            stack: pull_request.stack.map(|stack| StackPlace {
                base: stack.base,
                position: stack.position,
                size: stack.size,
            }),
            place: ListPlace {
                indent: pull_request.place.indent,
                is_based: pull_request.place.is_based,
                on: pull_request.place.on,
                rail: pull_request.place.rail.map(|rail| match rail {
                    pull_request::Rail::Lowest => Rail::Lowest,
                    pull_request::Rail::Middle => Rail::Middle,
                    pull_request::Rail::Highest => Rail::Highest,
                }),
            },
            pending: pull_request.pending,
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: Path,
    pub display_path: String,
    pub previous_path: Option<String>,
    /// As git names it, such as `M`.
    pub status: String,
    /// `None` for a binary file, or until they are counted.
    pub line_counts: Option<Lines>,
    /// `None` until it is loaded, or if GitHub doesn't list the file.
    pub viewed: Option<ViewedState>,
}

/// Whether the user has viewed a file.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ViewedState {
    Viewed,
    Unviewed,
    /// Viewed, and changed since.
    ChangedSince,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Lines {
    pub added: u64,
    pub deleted: u64,
}

impl From<poorgit_bridge::CommitFileRow> for ChangedFile {
    fn from(file: poorgit_bridge::CommitFileRow) -> Self {
        Self {
            path: file.path.into(),
            display_path: file.display_path,
            previous_path: file.previous_path,
            status: file.status,
            line_counts: (file.line_counts)
                .map(|LineCounts { added, deleted }| Lines { added, deleted }),
            viewed: file.viewed.map(|viewed| match viewed {
                pull_request::ViewedState::Viewed => ViewedState::Viewed,
                pull_request::ViewedState::Unviewed => ViewedState::Unviewed,
                pull_request::ViewedState::ChangedSince => ViewedState::ChangedSince,
            }),
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    /// As `ChangedFile::display_path` has it.
    pub path: String,
    /// Where it is, as GitHub names lines, such as `src/a.rs R9-R10`.
    pub place: String,
    pub state: ThreadState,
    /// Whether commits since changed its lines, so that it is on none of the diff's rows.
    pub is_outdated: bool,
    /// The oldest first.
    pub comments: Vec<Comment>,
}

/// Whether a thread still needs an answer.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ThreadState {
    Resolved,
    Open,
    /// With a comment in the user's pending review.
    Pending,
}

impl From<poorgit_bridge::ReviewThread> for Thread {
    fn from(thread: poorgit_bridge::ReviewThread) -> Self {
        let comments = thread.comments.into_iter();
        Self {
            id: thread.id,
            path: thread.path,
            place: thread.place,
            state: match thread.state {
                pull_request::ThreadState::Resolved => ThreadState::Resolved,
                pull_request::ThreadState::Open => ThreadState::Open,
                pull_request::ThreadState::Pending => ThreadState::Pending,
            },
            is_outdated: thread.is_outdated,
            comments: comments
                .map(|comment| Comment {
                    id: comment.id,
                    author: comment.author,
                    created: comment.created,
                    body: comment.body,
                    is_pending: comment.is_pending,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: String,
    /// Empty once the account is deleted.
    pub author: String,
    /// In seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
    /// Whether it is in the user's pending review, so that nobody else sees it.
    pub is_pending: bool,
}

/// A comment on a pull request as a whole, or a review of it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Remark {
    /// Empty once the account is deleted.
    pub author: String,
    /// In seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
    pub kind: &'static str,
}

impl From<poorgit_bridge::ReviewRemark> for Remark {
    fn from(remark: poorgit_bridge::ReviewRemark) -> Self {
        Self {
            author: remark.author,
            created: remark.created,
            body: remark.body,
            kind: match remark.kind {
                pull_request::RemarkKind::Comment | pull_request::RemarkKind::Commented => {
                    "commented"
                }
                pull_request::RemarkKind::Approved => "approved",
                pull_request::RemarkKind::ChangesRequested => "requested changes",
                pull_request::RemarkKind::Dismissed => "reviewed, since dismissed",
            },
        }
    }
}

/// The coding agents found, by how likely they are to know about the repository's changes.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Agents {
    /// Those in the repository's worktrees.
    pub in_repository: Vec<Agent>,
    pub nearby: Vec<Agent>,
    pub elsewhere: Vec<Agent>,
    /// The `Agent::id` of the one to offer first, if any can be assumed.
    pub likeliest: Option<String>,
    /// Why some may be missing.
    pub problems: Vec<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: String,
    pub name: String,
    /// The name of the folder it works in, unless that is the worktree open.
    pub folder: Option<String>,
    /// What it is doing, if it says, such as `busy`.
    pub status: Option<String>,
    /// Whether a comment is only typed in its prompt, for the user to send.
    pub is_pasted_to: bool,
}

impl From<poorgit_bridge::AgentRows> for Agents {
    fn from(agents: poorgit_bridge::AgentRows) -> Self {
        let rows = |rows: Vec<poorgit_bridge::AgentRow>| {
            let agents = rows.into_iter().map(|agent| Agent {
                id: agent.id,
                name: agent.name,
                folder: agent.folder,
                status: agent.status,
                is_pasted_to: agent.is_pasted_to,
            });
            agents.collect()
        };
        Self {
            in_repository: rows(agents.in_repository),
            nearby: rows(agents.nearby),
            elsewhere: rows(agents.elsewhere),
            likeliest: agents.likeliest,
            problems: agents.problems,
        }
    }
}

/// Where the threads are in a diff.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DiffThreads {
    /// The diff's ID.
    pub diff: u32,
    pub rows: Vec<ThreadRows>,
}

/// The rows of a diff, from the first to the last, that a thread is on.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ThreadRows {
    pub thread: String,
    pub first_row: u32,
    pub last_row: u32,
}

impl From<poorgit_bridge::ThreadRows> for ThreadRows {
    fn from(rows: poorgit_bridge::ThreadRows) -> Self {
        Self {
            thread: rows.thread,
            first_row: rows.first_row,
            last_row: rows.last_row,
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Row {
    /// Its text, in parts of one style.
    pub spans: Vec<Span>,
    /// The style of the row after its text.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub rest: Option<Style>,
    /// The file it is of, as `ChangedFile::display_path` has it, where that isn't the one of the
    /// row before in the same message.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub path: Option<String>,
}

fn rows(rows: Vec<poorgit_bridge::DiffRow>) -> Vec<Row> {
    let mut last = None;
    rows.into_iter()
        .map(|mut row| {
            let path = row.place.take().map(|place| place.path);
            let mut row = Row::from(row);
            if path.is_some() && path != last {
                row.path.clone_from(&path);
                last = path;
            }
            row
        })
        .collect()
}

impl From<poorgit_bridge::DiffRow> for Row {
    fn from(row: poorgit_bridge::DiffRow) -> Self {
        // It has one line, as diffs aren't wrapped.
        let (spans, rest) = (row.lines.into_iter().next())
            .map(|line| (line.spans, line.rest_style))
            .unwrap_or_default();
        Self {
            spans: spans
                .into_iter()
                .map(|span| Span {
                    text: span.text,
                    style: span.style.into(),
                })
                .collect(),
            rest: rest.map(Into::into),
            path: None,
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Span {
    pub text: String,
    #[serde(flatten)]
    pub style: Style,
}

/// What isn't there is as the frontend draws plain text. `default` tells ts-rs that it may not be.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Style {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub foreground: Option<Color>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub background: Option<Color>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub faint: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverse: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub strikethrough: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl From<poorgit_bridge::Style> for Style {
    fn from(style: poorgit_bridge::Style) -> Self {
        Self {
            foreground: color(style.fg),
            background: color(style.bg),
            bold: style.bold,
            italic: style.italic,
            faint: style.faint,
            inverse: style.inverse,
            strikethrough: style.strikethrough,
            underline: style.underline,
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(untagged)]
pub enum Color {
    /// One of a terminal's 256.
    Palette(u8),
    /// Such as `#ff8000`.
    Rgb(String),
}

fn color(color: poorgit_bridge::Color) -> Option<Color> {
    match color {
        poorgit_bridge::Color::Default => None,
        poorgit_bridge::Color::Palette { index } => Some(Color::Palette(index)),
        poorgit_bridge::Color::Rgb { r, g, b } => {
            Some(Color::Rgb(format!("#{r:02x}{g:02x}{b:02x}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use anyhow::Result;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use ts_rs::{Config, TS, TypeVisitor};

    use super::*;

    /// The declarations of types and of all that they are made of, by name.
    struct Declarations {
        config: Config,
        by_name: BTreeMap<String, String>,
    }

    impl TypeVisitor for Declarations {
        fn visit<T: TS + 'static + ?Sized>(&mut self) {
            // Only a type of ours is declared in a file.
            let name = T::ident(&self.config);
            if T::output_path().is_none() || self.by_name.contains_key(&name) {
                return;
            }
            let docs = T::docs().unwrap_or_default();
            // A line for each member of a union, or one that changes would be lost among the others.
            let declaration = T::decl(&self.config).replace(" | {", "\n  | {");
            (self.by_name).insert(name, format!("{docs}export {declaration}\n"));
            T::visit_dependencies(self);
        }
    }

    /// Run with `UPDATE_DOCS=1` to write the types after changing one.
    #[test]
    fn writes_the_types_for_typescript() -> Result<()> {
        let mut declarations = Declarations {
            // A JSON number is never a `bigint`.
            config: Config::default().with_large_int("number"),
            by_name: BTreeMap::new(),
        };
        declarations.visit::<Initialize>();
        declarations.visit::<Initialized>();
        declarations.visit::<Command>();
        declarations.visit::<Event>();
        let declared: Vec<_> = declarations.by_name.into_values().collect();
        let generated = format!(
            "// Written by `just protocol-types` from apps/poorgit-json/src/protocol.rs.\n\n\
             export const PROTOCOL_VERSION = {VERSION};\n\n{}",
            declared.join("\n")
        );
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../extensions/vscode/src/protocol.ts"
        );
        if std::env::var_os("UPDATE_DOCS").is_some() {
            std::fs::write(path, generated)?;
        } else {
            let written = std::fs::read_to_string(path).unwrap_or_default();
            assert!(written == generated, "run `just protocol-types`");
        }
        Ok(())
    }

    #[test]
    fn takes_a_path_back_as_it_was() -> Result<()> {
        for (path, sent) in [
            ("a b".into(), json!("a b")),
            (BString::from(b"caf\xe9"), json!([99, 97, 102, 233])),
        ] {
            assert_eq!(json!(Path::from(path.clone())), sent);
            assert_eq!(BString::from(serde_json::from_value::<Path>(sent)?), path);
        }
        Ok(())
    }
}
