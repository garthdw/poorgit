// Written by `just protocol-types` from apps/poorgit-json/src/protocol.rs.

export const PROTOCOL_VERSION = 1;

export type Agent = { id: string, name: string, 
/**
 * The name of the folder it works in, unless that is the worktree open.
 */
folder: string | null, 
/**
 * What it is doing, if it says, such as `busy`.
 */
status: string | null, 
/**
 * Whether a comment is only typed in its prompt, for the user to send.
 */
isPastedTo: boolean, };

/**
 * The coding agents found, by how likely they are to know about the repository's changes.
 */
export type Agents = { 
/**
 * Those in the repository's worktrees.
 */
inRepository: Array<Agent>, nearby: Array<Agent>, elsewhere: Array<Agent>, 
/**
 * The `Agent::id` of the one to offer first, if any can be assumed.
 */
likeliest: string | null, 
/**
 * Why some may be missing.
 */
problems: Array<string>, };

export type ChangedFile = { path: Path, displayPath: string, previousPath: string | null, 
/**
 * As git names it, such as `M`.
 */
status: string, 
/**
 * `None` for a binary file, or until they are counted.
 */
lineCounts: Lines | null, 
/**
 * `None` until it is loaded, or if GitHub doesn't list the file.
 */
viewed: ViewedState | null, };

/**
 * Some of a pull request's changes, which the user can choose to show.
 */
export type ChangesChoice = { 
/**
 * What to give `ShowChangesSince` for them.
 */
since: string | null, } & ({ "kind": "all" }
  | { "kind": "sinceReview" }
  | { "kind": "lastCommits", count: number, subject: string, });

export type ChangesOf = { "kind": "commit", hash: string, }
  | { "kind": "branch", name: string, }
  | { "kind": "pullRequest", id: string, };

/**
 * The state of a pull request's checks taken together, as GitHub names it.
 */
export type Checks = "SUCCESS" | "PENDING" | "FAILURE" | "ERROR" | "EXPECTED";

export type Color = number | string;

/**
 * What the frontend asks for once it is initialized. `Event`s tell of what comes of it.
 */
export type Command = { "method": "loadPullRequests" }
  | { "method": "setBaseRemote", "params": { name: string, } }
  | { "method": "answerCredential", "params": { answer: string, } }
  | { "method": "openPullRequest", "params": { id: string, } }
  | { "method": "loadPullRequestLineCounts", "params": { id: string, } }
  | { "method": "layOutCommitFiles", "params": { layout: FileLayout, } }
  | { "method": "diffCommit", "params": { of: ChangesOf, hash: string, parent: string | null, view: DiffView, } }
  | { "method": "diffCommitFile", "params": { of: ChangesOf, hash: string, path: Path, view: DiffView, } }
  | { "method": "stopDiff", "params": { slot: number, } }
  | { "method": "showChangesSince", "params": { pullRequest: string, since: string | null, } }
  | { "method": "markViewed", "params": { pullRequest: string, path: Path, viewed: boolean, goesOn: boolean, } }
  | { "method": "findNextToView", "params": { pullRequest: string, after: Path | null, } }
  | { "method": "loadStackLink", "params": { id: string, } }
  | { "method": "loadMerges", "params": { id: string, } }
  | { "method": "makeChange", "params": { offered: number, index: number, 
/**
 * What the user made of `Question::message`.
 */
message: string | null, } }
  | { "method": "commentInReview", "params": { slot: number, firstRow: number, lastRow: number, body: string, } }
  | { "method": "replyToThread", "params": { pullRequest: string, thread: string, body: string, } }
  | { "method": "deleteReviewComment", "params": { pullRequest: string, id: string, } }
  | { "method": "submitReview", "params": { pullRequest: string, verdict: Verdict, summary: string, } }
  | { "method": "findAgents" }
  | { "method": "sendToAgent", "params": { agent: string, slot: number, target: CommentTarget, text: string, } };

export type Comment = { id: string, 
/**
 * Empty once the account is deleted.
 */
author: string, 
/**
 * In seconds since the Unix epoch.
 */
created: number, 
/**
 * Markdown.
 */
body: string, 
/**
 * Whether it is in the user's pending review, so that nobody else sees it.
 */
isPending: boolean, };

/**
 * What a comment for an agent is on.
 */
export type CommentTarget = { "kind": "rows", first: number, last: number, }
  | { "kind": "thread", id: string, };

/**
 * What git, or ssh under it, waits for.
 */
export type Credential = "username" | "password" | "passphrase" | "pin" | "token";

/**
 * Where the threads are in a diff.
 */
export type DiffThreads = { 
/**
 * The diff's ID.
 */
diff: number, rows: Array<ThreadRows>, };

export type DiffView = { 
/**
 * Where it is shown, in place of the diff that was there.
 */
slot: number, 
/**
 * What its updates name it by.
 */
id: number, 
/**
 * An index into `Initialized::renderers`, or `None` for git's own diff.
 */
renderer: number | null, columns: number, rows: number, rowsWanted: number, };

export type Event = { "method": "pullRequestsLoaded", "params": { pullRequests: Array<PullRequest>, problem: string | null, } }
  | { "method": "baseRemoteNeeded", "params": { remotes: Array<string>, } }
  | { "method": "credentialRequested", "params": { credential: Credential, 
/**
 * Whether what is typed for it is to be hidden.
 */
isSecret: boolean, } }
  | { "method": "pullRequestReady", "params": { id: string, head: string, 
/**
 * The merge base, unless only some changes are shown.
 */
start: string, 
/**
 * What `ShowChangesSince` was given for the changes shown.
 */
since: string | null, 
/**
 * Which changes the user can choose to show, all of them first.
 */
choices: Array<ChangesChoice>, } }
  | { "method": "commitFilesLoaded", "params": { of: ChangesOf, 
/**
 * Whether they are in the order asked for with `FileLayout::Ordered`, and not by path until
 * it is known.
 */
isOrdered: boolean, files: Array<ChangedFile>, 
/**
 * The `ChangedFile::display_path` of each that conflicts, those of files not shown included.
 */
conflictingPaths: Array<string>, } }
  | { "method": "threadsLoaded", "params": { pullRequest: string, threads: Array<Thread>, 
/**
 * The oldest first.
 */
remarks: Array<Remark>, 
/**
 * Where the threads are now in the diffs shown of the pull request.
 */
rows: Array<DiffThreads>, } }
  | { "method": "rendered", "params": { id: number, 
/**
 * The row that `rows` go in from, in place of those there.
 */
from: number, rows: Array<Row>, done: boolean, threads: Array<ThreadRows>, } }
  | { "method": "diffOrderReady", "params": { id: number, } }
  | { "method": "viewedMarksChanged", "params": { pullRequest: string, isSending: boolean, failure: string | null, } }
  | { "method": "nextToView", "params": { pullRequest: string, 
/**
 * As `ChangedFile::display_path` has it, or `None` once all are viewed.
 */
path: string | null, } }
  | { "method": "changesOffered", "params": { id: number, pullRequest: string, title: string, offers: Array<Offer>, } }
  | { "method": "reviewChanged", "params": { done: string | null, failure: string | null, } }
  | { "method": "agentsFound", "params": Agents }
  | { "method": "sentToAgent", "params": { to: string, 
/**
 * Whether it is only typed in the agent's prompt, for the user to send.
 */
isPasted: boolean, failure: string | null, } }
  | { "method": "renderNotice", "params": { message: string, } }
  | { "method": "failed", "params": { 
/**
 * `None` for what the frontend doesn't wait for.
 */
of: FailureOf | null, message: string, } };

/**
 * What couldn't be loaded or done.
 */
export type FailureOf = { "kind": "changes", of: ChangesOf, }
  | { "kind": "diff", id: number, }
  | { "kind": "viewing" }
  | { "kind": "offering", pullRequest: string, };

export type FileLayout = "flat" | "ordered";

/**
 * The parameters of `initialize`, which comes first and is the only message that is answered.
 */
export type Initialize = { protocolVersion: number, 
/**
 * The path of the repository, or of a folder in it.
 */
repository: string, isDark: boolean, };

export type Initialized = { protocolVersion: number, 
/**
 * The names of the diff renderers, which `DiffView` picks from.
 */
renderers: Array<string>, 
/**
 * Whether a diff renderer gives an order for `FileLayout::Ordered`.
 */
canOrderFiles: boolean, };

export type Lines = { added: number, deleted: number, };

/**
 * How a pull request is drawn in the list, next to those it goes with.
 */
export type ListPlace = { 
/**
 * How many columns are empty before it.
 */
indent: number, 
/**
 * Whether it is under the one whose branch it goes into, without being in a stack with it.
 */
isBased: boolean, 
/**
 * The number of that one, where others of its stack are between them.
 */
on: number | null, 
/**
 * The part of the line that joins its stack.
 */
rail: Rail | null, };

/**
 * A change to a pull request that the user can have made with `MakeChange`.
 */
export type Offer = { label: string, 
/**
 * What to ask before making it, or `None` where having chosen it says enough.
 */
question: Question | null, };

/**
 * A path to give back as it came, as one that isn't UTF-8 can't be text.
 */
export type Path = string | Array<number>;

export type PullRequest = { id: string, number: number, title: string, 
/**
 * Empty once the account is deleted.
 */
author: string, 
/**
 * Markdown.
 */
body: string, headBranch: string, baseBranch: string, 
/**
 * The commit its branch is at.
 */
head: string, url: string, isDraft: boolean, checks: Checks | null, 
/**
 * Whether it can't be merged as both branches changed the same lines, as far as is known.
 */
hasConflicts: boolean, 
/**
 * Whether its hosting service will merge it by itself once it is ready.
 */
autoMerge: boolean, 
/**
 * The number of the open pull request whose branch it goes into, unless they are in a stack
 * together.
 */
basedOn: number | null, stack: StackPlace | null, place: ListPlace, 
/**
 * How many comments the user's pending review of it has.
 */
pending: number, };

/**
 * What to ask the user before making a change.
 */
export type Question = { title: string, 
/**
 * Of several lines.
 */
detail: string, 
/**
 * What the button that makes it says, in lower case.
 */
verb: string, 
/**
 * The message to start from of the commit that it makes, for the user to edit first.
 */
message: string | null, };

/**
 * The part of the line that joins a stack.
 */
export type Rail = "lowest" | "middle" | "highest";

/**
 * A comment on a pull request as a whole, or a review of it.
 */
export type Remark = { 
/**
 * Empty once the account is deleted.
 */
author: string, 
/**
 * In seconds since the Unix epoch.
 */
created: number, 
/**
 * Markdown.
 */
body: string, kind: string, };

export type Row = { 
/**
 * Its text, in parts of one style.
 */
spans: Array<Span>, 
/**
 * The style of the row after its text.
 */
rest?: Style, 
/**
 * The file it is of, as `ChangedFile::display_path` has it, where that isn't the one of the
 * row before in the same message.
 */
path?: string, };

export type Span = { text: string, foreground?: Color, background?: Color, bold?: boolean, italic?: boolean, faint?: boolean, inverse?: boolean, strikethrough?: boolean, underline?: boolean, };

/**
 * The place of a pull request in a stack.
 */
export type StackPlace = { 
/**
 * The branch that the stack goes into.
 */
base: string, 
/**
 * From 1, the lowest.
 */
position: number, size: number, };

/**
 * What isn't there is as the frontend draws plain text. `default` tells ts-rs that it may not be.
 */
export type Style = { foreground?: Color, background?: Color, bold?: boolean, italic?: boolean, faint?: boolean, inverse?: boolean, strikethrough?: boolean, underline?: boolean, };

export type Thread = { id: string, 
/**
 * As `ChangedFile::display_path` has it.
 */
path: string, 
/**
 * Where it is, as GitHub names lines, such as `src/a.rs R9-R10`.
 */
place: string, state: ThreadState, 
/**
 * Whether commits since changed its lines, so that it is on none of the diff's rows.
 */
isOutdated: boolean, 
/**
 * The oldest first.
 */
comments: Array<Comment>, };

/**
 * The rows of a diff, from the first to the last, that a thread is on.
 */
export type ThreadRows = { thread: string, firstRow: number, lastRow: number, };

/**
 * Whether a thread still needs an answer.
 */
export type ThreadState = "resolved" | "open" | "pending";

export type Verdict = "comment" | "approve" | "requestChanges";

/**
 * Whether the user has viewed a file.
 */
export type ViewedState = "viewed" | "unviewed" | "changedSince";
