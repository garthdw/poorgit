import * as path from "node:path";
import * as vscode from "vscode";

import {
  type Agents,
  type ChangedFile,
  type ChangedFiles,
  type ChangesOf,
  Client,
  type Command,
  type CommentTarget,
  type Commits,
  type Conversation,
  type CredentialKind,
  type DiffView,
  type Event,
  type Initialized,
  type Offered,
  type Path,
  type PullRequest,
  type Row,
  type ThreadRows,
  type Verdict,
} from "./client";

/** How long the files wait for their order before they are listed by path. */
const ORDER_WAIT_MS = 400;

const REFRESHED = "poorgit was refreshed or closed";

/** A pull request that is loaded. Its files are replaced as their order and lines are known. */
export type Review = Commits & ChangedFiles & Conversation;

interface Opening {
  readonly id: string;
  readonly number: number;
  /** What is loaded so far. */
  readonly parts: Partial<Review>;
  loaded: PromiseWithResolvers<Review>;
  /** Settled once the files are in order, or have waited long enough for it. */
  ordered: PromiseWithResolvers<void>;
}

export interface Offers extends Pick<Offered, "title" | "offers"> {
  make: (index: number, message: string | null) => Promise<string | null>;
}

export interface Diff {
  /** What `onOrderReady` names it by. */
  id: number;
  slot: number;
  rows: Row[];
  /** Replaced as threads are added and deleted, which `onThreadsChanged` tells of. */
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
  /** Why the client stopped, if it did by itself. */
  private failure: Error | undefined;
  /** Settled once the clients before this one have stopped. */
  private exited = Promise.resolve();
  private resets = 0;
  private started: Promise<Initialized> | undefined;
  private listed: PromiseWithResolvers<PullRequest[]> | undefined;
  /** What `listed` was last resolved with. */
  private latest: PullRequest[] | undefined;
  /** By the pull request's ID. */
  private readonly opened = new Map<string, Opening>();
  /** The commit that only the changes since are shown, by the pull request's ID. `reset` keeps it. */
  private readonly since = new Map<string, string>();
  /** The diff being rendered, by its ID. */
  private readonly renderings = new Map<number, Rendering>();
  /** The diff that `poorgit-json` has in each slot, once it is rendered. */
  private readonly diffs = new Map<number, Diff>();
  /**
   * Settled once the diffs asked for are rendered. Each waits for the last: macOS can fail to open
   * many ptys at once, and a renderer may use every core.
   */
  private lastRendered: Promise<unknown> = Promise.resolve();
  private nextDiffId = 1;
  /** The answer to `nextToView`. */
  private next: PromiseWithResolvers<string | null> | undefined;
  /** What can be done with each pull request that this is being asked of, by its ID. */
  private readonly offering = new Map<string, PromiseWithResolvers<Offered>>();
  /** The change being made. */
  private changing: PromiseWithResolvers<string | null> | undefined;
  /** Settled once the changes asked for are made. Each waits for the last, as no answer names its own. */
  private lastChanged: Promise<unknown> = Promise.resolve();
  /** The answer to `agents`. */
  private finding: PromiseWithResolvers<Agents> | undefined;
  /** The pull requests whose marks on viewed files are being sent, by ID. */
  private readonly saving = new Set<string>();
  private canOrder = false;
  private wantsDependencyOrder = true;
  onCanOrder: (canOrder: boolean) => void = () => {};
  /** Told of a pull request whose files are in another order, or have their lines counted. */
  onFilesChanged: (number: number) => void = () => {};
  /** Told that `list` gives others, though nobody asked. */
  onListed: () => void = () => {};
  /** Told of a pull request whose commits are others than those its diffs were read from. */
  onMoved: (number: number) => void = () => {};
  /** Told of a pull request whose threads, or what else was said on it, are others than before. */
  onThreadsChanged: (number: number) => void = () => {};
  /** Told of a diff that was rendered by path, as the order of its files took long. */
  onOrderReady: (diff: number) => void = () => {};
  /** Asks which of these remotes pull requests go into. */
  askForRemote: (remotes: string[]) => Promise<string | undefined> = async () => undefined;
  /** Asks for what git needs to fetch. */
  askForCredential: (credential: CredentialKind, isSecret: boolean) => Promise<string | undefined> = async () =>
    undefined;
  /** Told why `poorgit-json` stopped by itself, once it had started. All fails until `reset`. */
  onStopped: (failure: Error) => void = () => {};
  /** Told whether marks on viewed files are being sent. */
  onSaving: (isSaving: boolean) => void = () => {};
  /** Told why something that isn't waited for failed. Marks on viewed files are then as they were. */
  onFailed: (message: string) => void = () => {};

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
      opening = { id, number, parts: {}, loaded: pending(), ordered: pending() };
      this.opened.set(id, opening);
      this.send({ method: "openPullRequest", params: { id } });
      const since = this.since.get(id);
      if (since !== undefined) {
        this.send({ method: "showChangesSince", params: { pullRequest: id, since } });
      }
    }
    return opening;
  }

  async find(number: number): Promise<PullRequest | undefined> {
    return (await this.list()).find((pullRequest) => pullRequest.number === number);
  }

  /** Shows only the changes of a pull request since `since`, one of its `choices`, or all of them. */
  async showSince(number: number, since: string | null): Promise<Review> {
    const opening = await this.opening(number);
    const { id, loaded, parts } = opening;
    opening.loaded = pending();
    opening.ordered = pending();
    opening.loaded.promise.then(loaded.resolve, loaded.reject);
    // What comes until the new ones are ready is of the old ones.
    delete parts.head;
    this.send({ method: "showChangesSince", params: { pullRequest: id, since } });
    return opening.loaded.promise;
  }

  /** How many lines a pull request adds and deletes, if they are counted by now, and all are shown. */
  lineCounts({ id }: PullRequest): { added: number; deleted: number } | undefined {
    const { files, since } = this.opened.get(id)?.parts ?? {};
    const counts = since === null ? files?.flatMap(({ lineCounts }) => lineCounts ?? []) : undefined;
    return counts?.length
      ? {
          added: counts.reduce((sum, { added }) => sum + added, 0),
          deleted: counts.reduce((sum, { deleted }) => sum + deleted, 0),
        }
      : undefined;
  }

  /** Those of its files that conflict, as far as they are found by now. */
  conflictingPaths({ id }: PullRequest): string[] {
    return this.opened.get(id)?.parts.conflictingPaths ?? [];
  }

  /** The diff of `file`, or of all the files in the order they are listed in, to show in `slot`. */
  async diff(slot: number, number: number, file: string | undefined): Promise<Diff> {
    const { id, loaded } = await this.opening(number);
    const { head, start, files } = await loaded.promise;
    const of: ChangesOf = { kind: "pullRequest", id };
    const path = file === undefined ? undefined : pathOf(files, file);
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
          ? { method: "diffCommit", params: { of, hash: head, parent: start, view } }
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
    this.diffs.delete(slot);
    for (const [id, rendering] of this.renderings) {
      if (rendering.slot === slot) {
        this.renderings.delete(id);
        rendering.rendered.reject(new Error("The diff was closed"));
      }
    }
  }

  /** Marks `file` as viewed, or as not. `onFilesChanged` or `onFailed` tells of it. */
  async mark(number: number, file: string, viewed: boolean): Promise<void> {
    const { id, loaded } = await this.opening(number);
    const path = pathOf((await loaded.promise).files, file);
    this.send({ method: "markViewed", params: { pullRequest: id, path, viewed, goesOn: false } });
  }

  /**
   * The next file to view after `file`, or from the first without one, and null once the user has
   * viewed them all. `marks` has it mark `file` as viewed first. Ask for one at a time.
   */
  async nextToView(number: number, file: string | undefined, marks: boolean): Promise<string | null> {
    const { id: pullRequest, loaded } = await this.opening(number);
    const { files } = await loaded.promise;
    const after = file === undefined ? null : pathOf(files, file);
    this.next = pending();
    const { promise } = this.next;
    this.send(
      marks && after !== null
        ? { method: "markViewed", params: { pullRequest, path: after, viewed: true, goesOn: true } }
        : { method: "findNextToView", params: { pullRequest, after } },
    );
    return promise;
  }

  /** How a pull request can be put in a stack, or merged. `make` makes one of the changes offered, and says what it did. */
  async offers(number: number, method: "loadStackLink" | "loadMerges"): Promise<Offers> {
    const pullRequest = await this.find(number);
    if (!pullRequest) {
      throw new Error(`Pull request #${number} is no longer open`);
    }
    const { id } = pullRequest;
    const offered = pending<Offered>();
    this.offering.get(id)?.reject(new Error("It was asked for again"));
    this.offering.set(id, offered);
    this.send({ method, params: { id } });
    const { client } = this;
    const { id: offeredAs, title, offers } = await offered.promise;
    return {
      title,
      offers,
      make: (index, message) =>
        this.change(() => ({ method: "makeChange", params: { offered: offeredAs, index, message } }), client),
    };
  }

  /** Adds a comment on rows of `diff` to the user's pending review of its pull request. */
  comment(diff: Diff, firstRow: number, lastRow: number, body: string): Promise<string | null> {
    return this.change(() => ({
      method: "commentInReview",
      params: { slot: this.slotOf(diff), firstRow, lastRow, body },
    }));
  }

  async reply(number: number, thread: string, body: string): Promise<string | null> {
    const { id: pullRequest } = await this.opening(number);
    return this.change(() => ({ method: "replyToThread", params: { pullRequest, thread, body } }));
  }

  /** Deletes a comment of the user's pending review. */
  async deleteComment(number: number, id: string): Promise<void> {
    const { id: pullRequest } = await this.opening(number);
    await this.change(() => ({ method: "deleteReviewComment", params: { pullRequest, id } }));
  }

  /** Submits the user's review of a pull request, which they saw at the commit `head`. */
  async submit(number: number, head: string, verdict: Verdict, summary: string): Promise<string | null> {
    const { id: pullRequest } = await this.opening(number);
    if ((await this.find(number))?.head !== head) {
      throw new Error(`#${number} has new commits. Look at them before you send this`);
    }
    return this.change(() => ({ method: "submitReview", params: { pullRequest, verdict, summary } }));
  }

  async agents(): Promise<Agents> {
    await this.start();
    if (!this.finding) {
      this.finding = pending();
      this.send({ method: "findAgents" });
    }
    return this.finding.promise;
  }

  /** Gives an agent a comment on `diff`, and gives what to tell the user. */
  sendToAgent(agent: string, diff: Diff, target: CommentTarget, text: string): Promise<string | null> {
    return this.change(() => ({ method: "sendToAgent", params: { agent, slot: this.slotOf(diff), target, text } }));
  }

  /** The slot of `diff`, unless another is there now, whose rows aren't those that the user chose. */
  private slotOf(diff: Diff): number {
    if (this.diffs.get(diff.slot) !== diff) {
      throw new Error("The diff has changed since, so choose the lines again");
    }
    return diff.slot;
  }

  /** Has `client` make a change, and gives what to tell the user. */
  private change(command: () => Command, client = this.client): Promise<string | null> {
    const changed = this.lastChanged.then(() => {
      if (!client || client !== this.client) {
        throw new Error("poorgit was refreshed since, so start this again");
      }
      const asked = command();
      this.changing = pending();
      const { promise } = this.changing;
      this.send(asked);
      return promise;
    });
    this.lastChanged = changed.catch(() => {}); // Whoever asked for it is told why it failed.
    return changed;
  }

  /** Forgets everything, and has the next request start `poorgit-json` again. */
  reset(): void {
    this.resets++;
    if (this.client) {
      this.exited = this.client.dispose().then(() => this.saved());
      this.client = undefined;
    }
    this.failure = undefined;
    this.started = undefined;
    this.fail(new Error(REFRESHED));
    this.listed = undefined;
    this.latest = undefined;
    this.opened.clear();
    this.diffs.clear();
  }

  dispose(): void {
    this.reset();
  }

  private render(rendering: Rendering): void {
    if (!this.client) {
      rendering.rendered.reject(new Error(REFRESHED));
      return;
    }
    const id = this.nextDiffId++;
    this.diffs.delete(rendering.slot);
    rendering.rows = [];
    this.renderings.set(id, rendering);
    rendering.ask(id);
  }

  private stopped(failure: Error): void {
    this.failure = failure;
    this.fail(failure);
    this.saved();
  }

  private saved(): void {
    this.saving.clear();
    this.onSaving(false);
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
    this.next?.reject(failure);
    this.next = undefined;
    for (const offered of this.offering.values()) {
      offered.reject(failure);
    }
    this.offering.clear();
    this.changing?.reject(failure);
    this.changing = undefined;
    this.finding?.reject(failure);
    this.finding = undefined;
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
    const { resets } = this;
    // Or the marks it has yet to send would look lost.
    await this.exited;
    if (resets !== this.resets) {
      throw new Error(REFRESHED);
    }
    const program =
      vscode.workspace.getConfiguration("poorgit").get<string>("cliPath") ||
      path.join(this.extensionPath, "../../target/debug/poorgit-json");
    let hasStarted = false;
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
          if (hasStarted) {
            this.onStopped(failure);
          }
        }
      },
    );
    this.client = client;
    const theme = vscode.window.activeColorTheme.kind;
    const isDark = theme === vscode.ColorThemeKind.Dark || theme === vscode.ColorThemeKind.HighContrast;
    const initialized = await client.initialize(folder.uri.fsPath, isDark);
    hasStarted = true;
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
          this.pullRequestsLoaded(pullRequests);
        } else if (this.latest) {
          this.onFailed(problem);
        } else {
          this.listed?.reject(new Error(problem));
        }
        return;
      }
      case "baseRemoteNeeded": {
        const { client, listed } = this;
        this.askForRemote(event.params.remotes).then((name) => {
          if (this.client !== client) {
            return;
          }
          if (name === undefined) {
            listed?.reject(new Error("Refresh to choose the remote that pull requests go into"));
          } else {
            this.send({ method: "setBaseRemote", params: { name } });
          }
        });
        return;
      }
      case "credentialRequested": {
        const { client } = this;
        const { credential, isSecret } = event.params;
        this.askForCredential(credential, isSecret).then((answer = "") => {
          // Another one didn't ask.
          if (this.client === client) {
            this.send({ method: "answerCredential", params: { answer } });
          }
        });
        return;
      }
      case "pullRequestReady": {
        const { id, ...commits } = event.params;
        if (commits.since === null) {
          this.since.delete(id);
        } else {
          this.since.set(id, commits.since);
        }
        const opening = this.opened.get(id);
        const head = opening?.parts.head;
        // Theirs come next.
        delete opening?.parts.files;
        this.send({ method: "loadPullRequestLineCounts", params: { id } });
        if (opening && head !== undefined && head !== commits.head) {
          opening.loaded = pending();
          opening.ordered = pending();
          this.load(id, commits);
          this.onMoved(opening.number);
        } else {
          this.load(id, commits);
        }
        return;
      }
      case "commitFilesLoaded": {
        const { of, ...files } = event.params;
        if (of.kind === "pullRequest") {
          this.load(of.id, files);
          this.filesChanged(of.id, files.isOrdered);
        }
        return;
      }
      case "threadsLoaded": {
        const { pullRequest, threads, remarks, rows } = event.params;
        for (const diff of this.diffs.values()) {
          diff.threads = rows.find((moved) => moved.diff === diff.id)?.rows ?? diff.threads;
        }
        const opening = this.opened.get(pullRequest);
        const isAgain = opening?.parts.threads !== undefined;
        this.load(pullRequest, { threads, remarks });
        if (opening && isAgain) {
          this.onThreadsChanged(opening.number);
        }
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
          const diff: Diff = { id, slot: rendering.slot, rows: rendering.rows, threads };
          this.diffs.set(rendering.slot, diff);
          rendering.rendered.resolve(diff);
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
      case "viewedMarksChanged": {
        const { pullRequest, isSending, failure } = event.params;
        if (isSending) {
          this.saving.add(pullRequest);
        } else {
          this.saving.delete(pullRequest);
        }
        this.onSaving(this.saving.size > 0);
        if (failure !== null) {
          this.onFailed(failure);
        }
        return;
      }
      case "nextToView":
        this.next?.resolve(event.params.path);
        this.next = undefined;
        return;
      case "changesOffered": {
        const { pullRequest, ...offered } = event.params;
        this.offering.get(pullRequest)?.resolve(offered);
        this.offering.delete(pullRequest);
        return;
      }
      case "reviewChanged": {
        const { done, failure } = event.params;
        this.changed(done, failure);
        return;
      }
      case "sentToAgent": {
        const { to, isPasted, failure } = event.params;
        // Worded as in the TUI.
        const done = isPasted ? `Comment pasted into ${to}: press enter there to send it` : `Comment sent to ${to}`;
        this.changed(done, failure);
        return;
      }
      case "agentsFound":
        this.finding?.resolve(event.params);
        this.finding = undefined;
        return;
      case "renderNotice":
        this.log.warn(event.params.message);
        return;
      case "failed": {
        const { of, message } = event.params;
        this.log.error(message);
        if (of?.kind === "diff") {
          this.renderings.get(of.id)?.rendered.reject(new Error(message));
          this.renderings.delete(of.id);
        } else if (of?.kind === "viewing") {
          if (this.next) {
            this.next.reject(new Error(message));
            this.next = undefined;
          } else {
            this.onFailed(message);
          }
        } else if (of?.kind === "offering") {
          this.offering.get(of.pullRequest)?.reject(new Error(message));
          this.offering.delete(of.pullRequest);
        } else if (of?.of.kind === "pullRequest") {
          this.opened.get(of.of.id)?.loaded.reject(new Error(message));
        }
        return;
      }
    }
  }

  private changed(done: string | null, failure: string | null): void {
    const { changing } = this;
    this.changing = undefined;
    if (failure === null) {
      changing?.resolve(done);
    } else {
      changing?.reject(new Error(failure));
    }
  }

  private pullRequestsLoaded(pullRequests: PullRequest[]): void {
    const { latest } = this;
    this.latest = pullRequests;
    if (!latest) {
      this.listed?.resolve(pullRequests);
    } else if (JSON.stringify(latest) !== JSON.stringify(pullRequests)) {
      this.listed = pending();
      this.listed.resolve(pullRequests);
      this.onListed();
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

/** The path to ask for the file by that is shown as `file`. */
function pathOf(files: ChangedFile[], file: string): Path {
  const path = files.find(({ displayPath }) => displayPath === file)?.path;
  if (path === undefined) {
    throw new Error(`The pull request doesn't change ${file}`);
  }
  return path;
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
