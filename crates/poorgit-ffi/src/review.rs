//! What reviewing takes over the bridge, restated for UniFFI.

pub type Checks = poorgit_hosting::pull_request::Checks;

#[uniffi::remote(Enum)]
pub enum Checks {
    Success,
    Pending,
    Failure,
    Error,
    Expected,
}

pub type RemarkKind = poorgit_hosting::pull_request::RemarkKind;

#[uniffi::remote(Enum)]
pub enum RemarkKind {
    Comment,
    Commented,
    Approved,
    ChangesRequested,
    Dismissed,
}

pub type ThreadState = poorgit_hosting::pull_request::ThreadState;

#[uniffi::remote(Enum)]
pub enum ThreadState {
    Resolved,
    Open,
    Pending,
}

pub type ViewedState = poorgit_hosting::pull_request::ViewedState;

#[uniffi::remote(Enum)]
pub enum ViewedState {
    Viewed,
    Unviewed,
    ChangedSince,
}

pub type Verdict = poorgit_hosting::pull_request::Verdict;

#[uniffi::remote(Enum)]
pub enum Verdict {
    Comment,
    Approve,
    RequestChanges,
}

pub type FfiPullRequest = poorgit_bridge::PullRequestRow;

#[uniffi::remote(Record)]
pub struct FfiPullRequest {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub author: String,
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
    pub head: String,
    pub url: String,
    pub is_draft: bool,
    pub checks: Option<Checks>,
    pub has_conflicts: bool,
    pub auto_merge: bool,
    pub based_on: Option<u64>,
    pub stack: Option<FfiStackPlace>,
    pub place: FfiListPlace,
    pub pending: u32,
}

pub type FfiOffer = poorgit_bridge::Offer;

#[uniffi::remote(Record)]
pub struct FfiOffer {
    pub label: String,
    pub question: Option<FfiQuestion>,
}

pub type FfiQuestion = poorgit_bridge::Question;

#[uniffi::remote(Record)]
pub struct FfiQuestion {
    pub title: String,
    pub detail: String,
    pub verb: String,
    pub message: Option<String>,
}

pub type FfiChangesChoice = poorgit_bridge::ChangesChoice;

#[uniffi::remote(Record)]
pub struct FfiChangesChoice {
    pub kind: FfiChangesKind,
    pub since: Option<String>,
}

pub type FfiChangesKind = poorgit_bridge::ChangesKind;

#[uniffi::remote(Enum)]
pub enum FfiChangesKind {
    All,
    SinceReview,
    LastCommits { count: u32, subject: String },
}

pub type FfiListPlace = poorgit_bridge::ListPlace;

#[uniffi::remote(Record)]
pub struct FfiListPlace {
    pub indent: u32,
    pub is_based: bool,
    pub on: Option<u64>,
    pub rail: Option<Rail>,
}

pub type Rail = poorgit_hosting::pull_request::Rail;

#[uniffi::remote(Enum)]
pub enum Rail {
    Lowest,
    Middle,
    Highest,
}

pub type FfiStackPlace = poorgit_bridge::StackPlace;

#[uniffi::remote(Record)]
pub struct FfiStackPlace {
    pub base: String,
    pub position: u32,
    pub size: u32,
}

pub type FfiThread = poorgit_bridge::ReviewThread;

#[uniffi::remote(Record)]
pub struct FfiThread {
    pub id: String,
    pub path: String,
    pub place: String,
    pub state: ThreadState,
    pub is_outdated: bool,
    pub code: Vec<String>,
    pub comments: Vec<FfiComment>,
}

pub type FfiComment = poorgit_bridge::ReviewComment;

#[uniffi::remote(Record)]
pub struct FfiComment {
    pub id: String,
    pub author: String,
    pub created: i64,
    pub body: String,
    pub is_pending: bool,
}

pub type FfiRemark = poorgit_bridge::ReviewRemark;

#[uniffi::remote(Record)]
pub struct FfiRemark {
    pub author: String,
    pub created: i64,
    pub body: String,
    pub kind: RemarkKind,
}

pub type FfiThreadRows = poorgit_bridge::ThreadRows;

#[uniffi::remote(Record)]
pub struct FfiThreadRows {
    pub thread: String,
    pub first_row: u32,
    pub last_row: u32,
}

pub type FfiAgents = poorgit_bridge::AgentRows;

#[uniffi::remote(Record)]
pub struct FfiAgents {
    pub in_repository: Vec<FfiAgent>,
    pub nearby: Vec<FfiAgent>,
    pub elsewhere: Vec<FfiAgent>,
    pub likeliest: Option<String>,
    pub problems: Vec<String>,
}

pub type FfiAgent = poorgit_bridge::AgentRow;

#[uniffi::remote(Record)]
pub struct FfiAgent {
    pub id: String,
    pub name: String,
    pub folder: Option<String>,
    pub status: Option<String>,
    pub is_pasted_to: bool,
}

pub type FfiRowKind = poorgit_bridge::RowKind;

#[uniffi::remote(Enum)]
pub enum FfiRowKind {
    FileHeader,
    HunkHeader,
    Context,
    Added,
    Deleted,
    Span,
    NoNewline,
}

pub type FfiRowPlace = poorgit_bridge::RowPlace;

#[uniffi::remote(Record)]
pub struct FfiRowPlace {
    pub path: String,
    pub kind: FfiRowKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
}

pub type FfiCommentTarget = poorgit_bridge::CommentTarget;

#[uniffi::remote(Enum)]
pub enum FfiCommentTarget {
    Rows { first: u32, last: u32 },
    Thread { id: String },
}
