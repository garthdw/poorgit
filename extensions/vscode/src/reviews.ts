import * as path from "node:path";
import * as vscode from "vscode";

import {
  type ChangedFiles,
  type ChangesOf,
  Client,
  type Command,
  type Commits,
  type Conversation,
  type DiffView,
  type Event,
  type Initialized,
  type PullRequest,
  type Row,
  type ThreadRows,
} from "./client";

/** How long the files wait for their order before they are listed by path. */
const ORDER_WAIT_MS = 400;

/** A pull request that is loaded. Its files are replaced as their order and lines are known. */
export type Review = Commits & ChangedFiles & Conversation;

interface Opening {
  readonly number: number;
  /** What is loaded so far. */
  readonly parts: Partial<Review>;
  readonly loaded: PromiseWithResolvers<Review>;
  /** Settled once the files are in order, or have waited long enough for it. */
  readonly ordered: PromiseWithResolvers<void>;
}

export interface Diff {
  /** What `onOrderReady` names it by. */
  id: number;
  rows: Row[];
  threads: ThreadRows[];
}

interface Rendering {
  readonly slot: number;
  /** Asks for it, as the diff with this ID. */
  readonly ask: (id: number) => void;
  rows: Row[];
  readonly rendered: PromiseWithResolvers<Diff>;
}

/** The pull requests of the first folder open, each loaded once until `reset`. */
export class Reviews implements vscode.Disposable {
  private client: Client | undefined;
  /** Why there is no client to ask, once there was. */
  private failure: Error | undefined;
  private started: Promise<Initialized> | undefined;
  private listed: PromiseWithResolvers<PullRequest[]> | undefined;
  /** By the pull request's ID. */
  private readonly opened = new Map<string, Opening>();
  /** The diff being rendered, by its ID. */
  private readonly renderings = new Map<number, Rendering>();
  /**
   * Settled once the diffs asked for are rendered. Each waits for the last: macOS can fail to open
   * many ptys at once, and a renderer may use every core.
   */
  private lastRendered: Promise<unknown> = Promise.resolve();
  private nextDiffId = 1;
  private canOrder = false;
  private wantsDependencyOrder = true;
  onCanOrder: (canOrder: boolean) => void = () => {};
  /** Told of a pull request whose files are in another order, or have their lines counted. */
  onFilesChanged: (number: number) => void = () => {};
  /** Told of a diff that was rendered by path, as the order of its files took long. */
  onOrderReady: (diff: number) => void = () => {};

  constructor(
    private readonly extensionPath: string,
    private readonly log: vscode.LogOutputChannel,
  ) {}

  /** Whether files are to be in dependency order, where a diff renderer gives it. */
  get byDependency(): boolean {
    return this.wantsDependencyOrder;
  }

  set byDependency(byDependency: boolean) {
    this.wantsDependencyOrder = byDependency;
    if (this.canOrder) {
      this.layOut();
    }
  }

  list(): Promise<PullRequest[]> {
    if (!this.listed) {
      this.listed = pending();
      this.start().then(() => this.send({ method: "loadPullRequests" }), this.listed.reject);
    }
    return this.listed.promise;
  }

  async open(number: number): Promise<Review> {
    return (await this.opening(number)).loaded.promise;
  }

  /** The files of a pull request, after a while to wait for the order wanted. */
  async files(number: number): Promise<Review> {
    const { loaded, ordered } = await this.opening(number);
    const review = await loaded.promise;
    if (this.canOrder && this.byDependency) {
      await ordered.promise;
    }
    return review;
  }

  private async opening(number: number): Promise<Opening> {
    const listed = this.list();
    const pullRequest = await this.find(number);
    if (listed !== this.list()) {
      // It was refreshed meanwhile, and `poorgit-json` opens only what it has listed.
      return this.opening(number);
    }
    if (!pullRequest) {
      throw new Error(`Pull request #${number} is no longer open`);
    }
    const { id } = pullRequest;
    let opening = this.opened.get(id);
    if (!opening) {
      opening = { number, parts: {}, loaded: pending(), ordered: pending() };
      this.opened.set(id, opening);
      this.send({ method: "openPullRequest", params: { id } });
    }
    return opening;
  }

  async find(number: number): Promise<PullRequest | undefined> {
    return (await this.list()).find((pullRequest) => pullRequest.number === number);
  }

  /** How many lines a pull request adds and deletes, if they are counted by now. */
  lineCounts({ id }: PullRequest): { added: number; deleted: number } | undefined {
    const counts = this.opened.get(id)?.parts.files?.flatMap(({ lineCounts }) => lineCounts ?? []);
    return counts?.length
      ? {
          added: counts.reduce((sum, { added }) => sum + added, 0),
          deleted: counts.reduce((sum, { deleted }) => sum + deleted, 0),
        }
      : undefined;
  }

  /** The diff of `file`, or of all the files in the order they are listed in, to show in `slot`. */
  async diff(slot: number, number: number, file: string | undefined): Promise<Diff> {
    const pullRequest = await this.find(number);
    const { head, mergeBase, files } = await this.open(number);
    const of: ChangesOf = { kind: "pullRequest", id: pullRequest?.id ?? "" };
    const path = files.find(({ displayPath }) => displayPath === file)?.path;
    if (file && path === undefined) {
      throw new Error(`Pull request #${number} doesn't change ${file}`);
    }
    const { renderers } = await this.start();
    const columns = vscode.workspace.getConfiguration("poorgit").get("diffColumns", 120);
    const ask = (id: number) => {
      const view: DiffView = {
        slot,
        id,
        renderer: renderers.length > 0 ? 0 : null,
        columns,
        rows: 40,
        rowsWanted: 0xffff_ffff,
      };
      this.send(
        path === undefined
          ? { method: "diffCommit", params: { of, hash: head, parent: mergeBase, view } }
          : { method: "diffCommitFile", params: { of, hash: head, path, view } },
      );
    };
    const rendering: Rendering = { slot, ask, rows: [], rendered: pending() };
    const diff = this.lastRendered.then(() => {
      this.render(rendering);
      return rendering.rendered.promise;
    });
    this.lastRendered = diff.catch(() => {}); // Whoever asked for it is told why it failed.
    return diff;
  }

  /** Forgets the diff in `slot`, once it is no longer shown. */
  stopDiff(slot: number): void {
    this.send({ method: "stopDiff", params: { slot } });
    for (const [id, rendering] of this.renderings) {
      if (rendering.slot === slot) {
        this.renderings.delete(id);
        rendering.rendered.reject(new Error("The diff was closed"));
      }
    }
  }

  /** Forgets everything, and has the next request start `poorgit-json` again. */
  reset(): void {
    this.client?.dispose();
    this.client = undefined;
    this.started = undefined;
    this.stopped(new Error("poorgit was refreshed or closed"));
    this.listed = undefined;
    this.opened.clear();
  }

  dispose(): void {
    this.reset();
  }

  private render(rendering: Rendering): void {
    const id = this.nextDiffId++;
    rendering.rows = [];
    this.renderings.set(id, rendering);
    rendering.ask(id);
  }

  private stopped(failure: Error): void {
    this.failure = failure;
    this.fail(failure);
  }

  /** Rejects all that is waited for. What is loaded stays. */
  private fail(failure: Error): void {
    this.listed?.reject(failure);
    for (const { loaded } of this.opened.values()) {
      loaded.reject(failure);
    }
    for (const { rendered } of this.renderings.values()) {
      rendered.reject(failure);
    }
    this.renderings.clear();
  }

  private send(command: Command): void {
    if (this.failure) {
      this.fail(this.failure);
    } else {
      this.client?.send(command);
    }
  }

  private layOut(): void {
    this.send({ method: "layOutCommitFiles", params: { layout: this.byDependency ? "ordered" : "flat" } });
  }

  private start(): Promise<Initialized> {
    this.started ??= this.connect();
    return this.started;
  }

  private async connect(): Promise<Initialized> {
    const folder = vscode.workspace.workspaceFolders?.[0];
    if (!folder) {
      throw new Error("Open a folder to see its pull requests");
    }
    const program =
      vscode.workspace.getConfiguration("poorgit").get<string>("cliPath") ||
      path.join(this.extensionPath, "../../target/debug/poorgit-json");
    const client: Client = new Client(
      program,
      (text) => this.log.info(text.trimEnd()),
      (event) => {
        // One that was replaced may still have some to tell.
        if (this.client === client) {
          this.receive(event);
        }
      },
      (failure) => {
        if (this.client === client) {
          this.stopped(failure);
        }
      },
    );
    this.client = client;
    this.failure = undefined;
    const theme = vscode.window.activeColorTheme.kind;
    const isDark = theme === vscode.ColorThemeKind.Dark || theme === vscode.ColorThemeKind.HighContrast;
    const initialized = await client.initialize(folder.uri.fsPath, isDark);
    this.canOrder = initialized.canOrderFiles;
    this.onCanOrder(this.canOrder);
    this.layOut();
    return initialized;
  }

  private receive(event: Event): void {
    switch (event.method) {
      case "pullRequestsLoaded": {
        const { pullRequests, problem } = event.params;
        if (problem === null) {
          this.listed?.resolve(pullRequests);
        } else {
          this.listed?.reject(new Error(problem));
        }
        return;
      }
      case "baseRemoteNeeded": {
        const names = event.params.remotes.join(", ");
        this.listed?.reject(
          new Error(`Pull requests could go into any of ${names}. Choose one with \`gh repo set-default\``),
        );
        return;
      }
      case "pullRequestReady": {
        const { id, head, mergeBase } = event.params;
        this.send({ method: "loadPullRequestLineCounts", params: { id } });
        this.load(id, { head, mergeBase });
        return;
      }
      case "commitFilesLoaded": {
        const { of, files, isOrdered } = event.params;
        if (of.kind === "pullRequest") {
          this.load(of.id, { files, isOrdered });
          this.filesChanged(of.id, isOrdered);
        }
        return;
      }
      case "threadsLoaded": {
        const { pullRequest, threads, remarks } = event.params;
        this.load(pullRequest, { threads, remarks });
        return;
      }
      case "rendered": {
        const { id, from, rows, done, threads } = event.params;
        const rendering = this.renderings.get(id);
        if (!rendering) {
          return;
        }
        rendering.rows.length = from;
        for (const row of rows) {
          rendering.rows.push(row);
        }
        if (done) {
          this.renderings.delete(id);
          rendering.rendered.resolve({ id, rows: rendering.rows, threads });
        }
        return;
      }
      case "diffOrderReady": {
        const { id } = event.params;
        const rendering = this.renderings.get(id);
        if (rendering) {
          this.renderings.delete(id);
          this.render(rendering);
        } else {
          this.onOrderReady(id);
        }
        return;
      }
      case "renderNotice":
        this.log.warn(event.params.message);
        return;
      case "failed": {
        const { of, message } = event.params;
        this.log.error(message);
        if (of?.kind === "diff") {
          this.renderings.get(of.id)?.rendered.reject(new Error(message));
          this.renderings.delete(of.id);
        } else if (of?.of.kind === "pullRequest") {
          this.opened.get(of.of.id)?.loaded.reject(new Error(message));
        }
        return;
      }
    }
  }

  private load(id: string, loaded: Partial<Review>): void {
    const opening = this.opened.get(id);
    if (!opening) {
      return;
    }
    const parts = Object.assign(opening.parts, loaded);
    if (isLoaded(parts)) {
      opening.loaded.resolve(parts);
    }
  }

  private filesChanged(id: string, isOrdered: boolean): void {
    const opening = this.opened.get(id);
    if (!opening) {
      return;
    }
    if (isOrdered) {
      opening.ordered.resolve();
    } else {
      setTimeout(opening.ordered.resolve, ORDER_WAIT_MS);
    }
    this.onFilesChanged(opening.number);
  }
}

function isLoaded(parts: Partial<Review>): parts is Review {
  return parts.head !== undefined && parts.files !== undefined && parts.threads !== undefined;
}

/** A promise that may be rejected before anyone waits for it. */
function pending<T>(): PromiseWithResolvers<T> {
  const resolvers = Promise.withResolvers<T>();
  resolvers.promise.catch(() => {});
  return resolvers;
}
