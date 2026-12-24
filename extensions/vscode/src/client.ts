import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";

/** Matches `VERSION` in `apps/poorgit-json/src/protocol.rs`, whose types these restate. */
const PROTOCOL_VERSION = 1;

export interface PullRequest {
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

export interface OpenedPullRequest {
  files: ChangedFile[];
  threads: Thread[];
  remarks: Remark[];
  added: number;
  deleted: number;
}

export interface ChangedFile {
  path: string;
  previousPath: string | null;
  status: string;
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

export interface Diff {
  rows: Row[];
  threads: { thread: string; firstRow: number; lastRow: number }[];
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

interface Call {
  resolve(result: unknown): void;
  reject(error: Error): void;
}

/** A `poorgit-json` that serves one repository. */
export class Client {
  private readonly process: ChildProcessWithoutNullStreams;
  private readonly calls = new Map<number, Call>();
  private nextId = 1;
  private failure: Error | undefined;

  constructor(program: string, log: (text: string) => void) {
    this.process = spawn(program);
    this.process.on("error", (error) => this.stop(new Error(`Couldn't run ${program}: ${error.message}`)));
    this.process.on("exit", (code, signal) => this.stop(new Error(`${program} stopped (${signal ?? code})`)));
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

  initialize(repository: string, isDark: boolean): Promise<{ canOrderFiles: boolean }> {
    return this.call("initialize", { protocolVersion: PROTOCOL_VERSION, repository, isDark });
  }

  pullRequests(): Promise<PullRequest[]> {
    return this.call("pullRequests");
  }

  openPullRequest(number: number): Promise<OpenedPullRequest> {
    return this.call("openPullRequest", { number });
  }

  /** The files of a pull request that is open, in the order to read them in. */
  orderFiles(pullRequest: number): Promise<ChangedFile[]> {
    return this.call("orderFiles", { pullRequest });
  }

  /** The diff of a file, or all of a pull request's, `inOrder` if `orderFiles` has answered. */
  diff(pullRequest: number, path: string | undefined, inOrder: boolean, columns: number): Promise<Diff> {
    return this.call("diff", { pullRequest, path, inOrder, columns });
  }

  dispose(): void {
    this.stop(new Error("poorgit was refreshed or closed"));
    this.process.stdin.end();
  }

  private call<T>(method: string, params?: object): Promise<T> {
    if (this.failure) {
      return Promise.reject(this.failure);
    }
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      this.calls.set(id, { resolve: (result) => resolve(result as T), reject });
      this.process.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    });
  }

  private receive(line: string): void {
    const { id, result, error } = JSON.parse(line);
    const call = this.calls.get(id);
    this.calls.delete(id);
    if (error) {
      call?.reject(new Error(error.message));
    } else {
      call?.resolve(result);
    }
  }

  private stop(failure: Error): void {
    this.failure ??= failure;
    for (const call of this.calls.values()) {
      call.reject(this.failure);
    }
    this.calls.clear();
  }
}
