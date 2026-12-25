import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";

/** Matches `VERSION` in `apps/poorgit-json/src/protocol.rs`, whose types these restate. */
const PROTOCOL_VERSION = 1;

export interface Initialized {
  renderers: string[];
  canOrderFiles: boolean;
}

/** What to ask for once it is initialized. `Event`s tell of what comes of it. */
export type Command =
  | { method: "loadPullRequests" }
  | { method: "openPullRequest"; params: { id: string } }
  | { method: "loadPullRequestLineCounts"; params: { id: string } }
  | { method: "layOutCommitFiles"; params: { layout: "flat" | "ordered" } }
  | { method: "diffCommit"; params: { of: ChangesOf; hash: string; parent: string | null; view: DiffView } }
  | { method: "diffCommitFile"; params: { of: ChangesOf; hash: string; path: Path; view: DiffView } }
  | { method: "stopDiff"; params: { slot: number } };

export type Event =
  | { method: "pullRequestsLoaded"; params: { pullRequests: PullRequest[]; problem: string | null } }
  | { method: "baseRemoteNeeded"; params: { remotes: string[] } }
  | { method: "pullRequestReady"; params: { id: string } & Commits }
  | { method: "commitFilesLoaded"; params: { of: ChangesOf } & ChangedFiles }
  | { method: "threadsLoaded"; params: { pullRequest: string } & Conversation }
  | { method: "rendered"; params: DiffUpdate }
  | { method: "diffOrderReady"; params: { id: number } }
  | { method: "renderNotice"; params: { message: string } }
  | { method: "failed"; params: { of: FailureOf | null; message: string } };

export type ChangesOf =
  | { kind: "commit"; hash: string }
  | { kind: "branch"; name: string }
  | { kind: "pullRequest"; id: string };

export type FailureOf = { kind: "changes"; of: ChangesOf } | { kind: "diff"; id: number };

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
  url: string;
  isDraft: boolean;
  checks: "SUCCESS" | "PENDING" | "FAILURE" | "ERROR" | "EXPECTED" | null;
  hasConflicts: boolean;
  autoMerge: boolean;
  basedOn: number | null;
  stack: { base: string; position: number; size: number } | null;
}

/** What the diff of a pull request is between. */
export interface Commits {
  head: string;
  mergeBase: string;
}

export interface ChangedFiles {
  files: ChangedFile[];
  /** Whether they are in the order asked for with `ordered`, and not by path until it is known. */
  isOrdered: boolean;
}

export interface ChangedFile {
  path: Path;
  displayPath: string;
  previousPath: string | null;
  status: string;
  /** Null for a binary file, or until they are counted. */
  lineCounts: { added: number; deleted: number } | null;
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

export interface Comment {
  author: string;
  created: number;
  body: string;
}

export interface Remark extends Comment {
  kind: string;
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

  dispose(): void {
    this.onStopped = () => {};
    this.process.stdin.end();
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
    this.initialized.reject(failure);
    this.onStopped(failure);
  }
}
