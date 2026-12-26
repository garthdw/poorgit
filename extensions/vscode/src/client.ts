import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";

/** Matches `VERSION` in `apps/poorgit-json/src/protocol.rs`, whose types these restate. */
const PROTOCOL_VERSION = 1;

export interface Initialized {
  renderers: string[];
  canOrderFiles: boolean;
}

/** More than the ten seconds that it gives the marks on viewed files to be sent. */
const STOP_WAIT_MS = 15_000;

/** What to ask for once it is initialized. `Event`s tell of what comes of it. */
export type Command =
  | { method: "loadPullRequests" }
  /** One of `baseRemoteNeeded`, whose pull requests are then listed. */
  | { method: "setBaseRemote"; params: { name: string } }
  /** Nothing has git fail. */
  | { method: "answerCredential"; params: { answer: string } }
  | { method: "openPullRequest"; params: { id: string } }
  | { method: "loadPullRequestLineCounts"; params: { id: string } }
  | { method: "layOutCommitFiles"; params: { layout: "flat" | "ordered" } }
  | { method: "diffCommit"; params: { of: ChangesOf; hash: string; parent: string | null; view: DiffView } }
  | { method: "diffCommitFile"; params: { of: ChangesOf; hash: string; path: Path; view: DiffView } }
  | { method: "stopDiff"; params: { slot: number } }
  /** Asks for all changes, or only those since one of `Commits.choices`. */
  | { method: "showChangesSince"; params: { pullRequest: string; since: string | null } }
  /** `goesOn` asks for the next file to view too, as `findNextToView` does. */
  | { method: "markViewed"; params: { pullRequest: string; path: Path; viewed: boolean; goesOn: boolean } }
  | { method: "findNextToView"; params: { pullRequest: string; after: Path | null } }
  /** Asks how to put a pull request in a stack with those that it builds on. */
  | { method: "loadStackLink"; params: { id: string } }
  /** Makes the change at `index` of the `offers` that `changesOffered` gave as `offered`. */
  | { method: "makeChange"; params: { offered: number; index: number; message: string | null } }
  /** Asks how a pull request can be merged, now or once it is ready. */
  | { method: "loadMerges"; params: { id: string } }
  /** Adds a comment on rows of the diff in `slot` to the user's pending review. `reviewChanged` answers this and the next three. */
  | { method: "commentInReview"; params: { slot: number; firstRow: number; lastRow: number; body: string } }
  | { method: "replyToThread"; params: { pullRequest: string; thread: string; body: string } }
  | { method: "deleteReviewComment"; params: { pullRequest: string; id: string } }
  | { method: "submitReview"; params: { pullRequest: string; verdict: Verdict; summary: string } }
  | { method: "findAgents" }
  /** Gives a comment on the diff in `slot` to the agent with this ID. */
  | { method: "sendToAgent"; params: { agent: string; slot: number; target: CommentTarget; text: string } };

export type Verdict = "comment" | "approve" | "requestChanges";

export type CommentTarget =
  | { kind: "rows"; first: number; last: number }
  /** Its comments are given with the user's own text, which can be empty. */
  | { kind: "thread"; id: string };

export type Event =
  | { method: "pullRequestsLoaded"; params: { pullRequests: PullRequest[]; problem: string | null } }
  | { method: "baseRemoteNeeded"; params: { remotes: string[] } }
  | { method: "credentialRequested"; params: { credential: CredentialKind; isSecret: boolean } }
  | { method: "pullRequestReady"; params: { id: string } & Commits }
  | { method: "commitFilesLoaded"; params: { of: ChangesOf } & ChangedFiles }
  /** `rows` says where the threads are now in the diffs shown, by their IDs. */
  | {
      method: "threadsLoaded";
      params: { pullRequest: string; rows: { diff: number; rows: ThreadRows[] }[] } & Conversation;
    }
  | { method: "rendered"; params: DiffUpdate }
  | { method: "diffOrderReady"; params: { id: number } }
  | { method: "viewedMarksChanged"; params: { pullRequest: string; isSending: boolean; failure: string | null } }
  /** `path` is a `displayPath`, or null once the user has viewed every file. */
  | { method: "nextToView"; params: { pullRequest: string; path: string | null } }
  | { method: "changesOffered"; params: { pullRequest: string } & Offered }
  /** `done` tells the user what was. */
  | { method: "reviewChanged"; params: { done: string | null; failure: string | null } }
  | { method: "agentsFound"; params: Agents }
  | { method: "sentToAgent"; params: { to: string; isPasted: boolean; failure: string | null } }
  | { method: "renderNotice"; params: { message: string } }
  | { method: "failed"; params: { of: FailureOf | null; message: string } };

/** What git, or ssh under it, waits for. */
export type CredentialKind = "username" | "password" | "passphrase" | "pin" | "token";

export type ChangesOf =
  | { kind: "commit"; hash: string }
  | { kind: "branch"; name: string }
  | { kind: "pullRequest"; id: string };

export type FailureOf =
  | { kind: "changes"; of: ChangesOf }
  | { kind: "diff"; id: number }
  /** `showChangesSince`, `markViewed` or `findNextToView`. */
  | { kind: "viewing" }
  /** `loadStackLink` or `loadMerges`. */
  | { kind: "offering"; pullRequest: string };

/** The coding agents found, by how likely they are to know about the repository's changes. */
export interface Agents {
  /** Those in the repository's worktrees. */
  inRepository: Agent[];
  nearby: Agent[];
  elsewhere: Agent[];
  /** The ID of the one to offer first, if any can be assumed. */
  likeliest: string | null;
  /** Why some may be missing. */
  problems: string[];
}

export interface Agent {
  id: string;
  name: string;
  /** The folder it works in, unless that is the worktree open. */
  folder: string | null;
  /** What it is doing, if it says, such as `busy`. */
  status: string | null;
  /** Whether a comment is only typed in its prompt, for the user to send. */
  isPastedTo: boolean;
}

/** What can be done with a pull request, for the user to choose from. */
export interface Offered {
  id: number;
  title: string;
  offers: Offer[];
}

export interface Offer {
  label: string;
  /** Null where having chosen it says enough. */
  question: Question | null;
}

export interface Question {
  title: string;
  /** Of several lines. */
  detail: string;
  /** What the button that does it says, in lower case. */
  verb: string;
  /** The commit's message for the user to edit first, or null if it makes none. */
  message: string | null;
}

/** To give back as it came: one that isn't UTF-8 is its bytes. `displayPath` is for the user. */
export type Path = string | number[];

export interface DiffView {
  /** Where it is shown, in place of the diff that was there. */
  slot: number;
  /** What its updates name it by. */
  id: number;
  /** An index into `Initialized.renderers`, or null for git's own diff. */
  renderer: number | null;
  columns: number;
  rows: number;
  rowsWanted: number;
}

export interface PullRequest {
  id: string;
  number: number;
  title: string;
  author: string;
  body: string;
  headBranch: string;
  baseBranch: string;
  /** The commit its branch is at. */
  head: string;
  url: string;
  isDraft: boolean;
  checks: "SUCCESS" | "PENDING" | "FAILURE" | "ERROR" | "EXPECTED" | null;
  hasConflicts: boolean;
  autoMerge: boolean;
  basedOn: number | null;
  stack: { base: string; position: number; size: number } | null;
  place: ListPlace;
  /** How many comments the user's pending review of it has. */
  pending: number;
}

/** How a pull request is drawn in the list, next to those it goes with. */
export interface ListPlace {
  /** How many columns are empty before it. */
  indent: number;
  /** Whether it is under the one whose branch it goes into, without being in a stack with it. */
  isBased: boolean;
  /** The number of that one, where others of its stack are between them. */
  on: number | null;
  /** The part of the line that joins its stack. */
  rail: "lowest" | "middle" | "highest" | null;
}

/** What the diff of a pull request is between. */
export interface Commits {
  head: string;
  /** The merge base, unless only some changes are shown. */
  start: string;
  /** The commit that the changes shown are since, or null for all of them. */
  since: string | null;
  /** Which changes the user can choose to show, all of them first. */
  choices: ChangesChoice[];
}

export type ChangesChoice = { since: string | null } & (
  | { kind: "all" | "sinceReview" }
  /** `subject` is that of the first of the commits. */
  | { kind: "lastCommits"; count: number; subject: string }
);

export interface ChangedFiles {
  files: ChangedFile[];
  /** Whether they are in the order asked for with `ordered`, and not by path until it is known. */
  isOrdered: boolean;
  /** The `displayPath` of each file of the pull request that conflicts, once they are found. */
  conflictingPaths: string[];
}

export interface ChangedFile {
  path: Path;
  displayPath: string;
  previousPath: string | null;
  status: string;
  /** Null for a binary file, or until they are counted. */
  lineCounts: { added: number; deleted: number } | null;
  /** Null until it is loaded, or if GitHub doesn't list the file. */
  viewed: "viewed" | "unviewed" | "changedSince" | null;
}

export interface Conversation {
  threads: Thread[];
  remarks: Remark[];
}

export interface Thread {
  id: string;
  path: string;
  place: string;
  state: "resolved" | "open" | "pending";
  isOutdated: boolean;
  comments: Comment[];
}

/** What someone said on a pull request as a whole. */
export interface Remark {
  author: string;
  created: number;
  body: string;
  kind: string;
}

export interface Comment extends Omit<Remark, "kind"> {
  id: string;
  /** Whether it is in the user's pending review, so that nobody else sees it. */
  isPending: boolean;
}

export interface DiffUpdate {
  id: number;
  /** The row that `rows` go in from, in place of those there. */
  from: number;
  rows: Row[];
  done: boolean;
  threads: ThreadRows[];
}

export interface ThreadRows {
  thread: string;
  firstRow: number;
  lastRow: number;
}

export interface Row {
  spans: ({ text: string } & Style)[];
  rest?: Style;
  /** The `displayPath` of its file, in the first row of each file, and of each update. */
  path?: string;
}

/** One of a terminal's 256, or such as `#ff8000`. */
export type Color = number | string;

export interface Style {
  foreground?: Color;
  background?: Color;
  bold?: boolean;
  italic?: boolean;
  faint?: boolean;
  inverse?: boolean;
  strikethrough?: boolean;
  underline?: boolean;
}

/** A `poorgit-json` that serves one repository. */
export class Client {
  private readonly process: ChildProcessWithoutNullStreams;
  private readonly initialized = Promise.withResolvers<Initialized>();
  private readonly exited = Promise.withResolvers<void>();

  /** `onStopped` is told why it stopped, unless `dispose` had it stop. */
  constructor(
    program: string,
    log: (text: string) => void,
    private readonly onEvent: (event: Event) => void,
    private onStopped: (failure: Error) => void,
  ) {
    this.process = spawn(program);
    this.process.on("error", (error) => this.stopped(new Error(`Couldn't run ${program}: ${error.message}`)));
    this.process.on("exit", (code, signal) => this.stopped(new Error(`${program} stopped (${signal ?? code})`)));
    // `exit` tells why it can't be written to.
    this.process.stdin.on("error", (error) => log(`writing to ${program}: ${error.message}`));
    this.process.stderr.setEncoding("utf8").on("data", log);
    let line = "";
    // Not `readline`, which also ends a line at U+2028, and JSON may have one in a string.
    this.process.stdout.setEncoding("utf8").on("data", (data: string) => {
      const [end = "", ...starts] = data.split("\n");
      line += end;
      for (const start of starts) {
        this.receive(line);
        line = start;
      }
    });
  }

  initialize(repository: string, isDark: boolean): Promise<Initialized> {
    const params = { protocolVersion: PROTOCOL_VERSION, repository, isDark };
    this.write({ id: 1, method: "initialize", params });
    return this.initialized.promise;
  }

  send(command: Command): void {
    this.write(command);
  }

  /** Settled once it has stopped, which waits for the marks on viewed files to be sent. */
  dispose(): Promise<void> {
    this.onStopped = () => {};
    this.process.stdin.end();
    // It may hang, and the next one waits for it.
    const kill = setTimeout(() => this.process.kill("SIGKILL"), STOP_WAIT_MS);
    return this.exited.promise.finally(() => clearTimeout(kill));
  }

  private write(message: object): void {
    this.process.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
  }

  private receive(line: string): void {
    const message = JSON.parse(line);
    if (message.method) {
      this.onEvent(message);
    } else if (message.error) {
      this.initialized.reject(new Error(message.error.message));
    } else {
      this.initialized.resolve(message.result);
    }
  }

  private stopped(failure: Error): void {
    this.exited.resolve();
    this.initialized.reject(failure);
    this.onStopped(failure);
  }
}
