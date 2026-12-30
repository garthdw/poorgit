import * as path from "node:path";
import * as vscode from "vscode";

import { Decorations } from "./decorations";
import { Messages } from "./messages";
import type { ChangedFile, ChangesChoice, Comment, Credential, ListPlace, PullRequest, Question, Verdict } from "./protocol";
import { type Diff, type Review, Reviews } from "./reviews";
import { authorOf, Threads } from "./threads";

const DIFF = "poorgit-diff";
const DESCRIPTION = "poorgit-description";
const COMMENTS = "poorgit-comments";

/** Whether files are in dependency order: `dependency` or `path`, or unset where only by path. */
const FILE_ORDER = "poorgit.fileOrder";

/** `poorgit-json` restarts by itself no sooner than this, as what stopped it may stop it again. */
const RESTART_AGAIN_MS = 60_000;

/** How long the status bar says that a comment was sent. */
const DONE_SHOWN_MS = 5_000;

const LOG_IN =
  "Pull requests are listed with the GitHub CLI. If you haven't, install it from cli.github.com and log in with `gh auth login`, then refresh.";

const CREDENTIALS: Record<Credential, string> = {
  username: "Username, to fetch the pull request",
  password: "Password, to fetch the pull request",
  passphrase: "Passphrase of the SSH key, to fetch the pull request",
  pin: "PIN of the SSH key, to fetch the pull request",
  token: "Two-factor token, to fetch the pull request",
};

/** Worded as in the TUI. */
const VERDICTS: { label: string; verdict: Verdict; title: (number: number) => string; detail: string }[] = [
  {
    label: "Comment",
    verdict: "comment",
    title: (number) => `Review #${number}`,
    detail: "With this summary, which can be empty",
  },
  {
    label: "Approve",
    verdict: "approve",
    title: (number) => `Approve #${number}`,
    detail: "With this summary, which can be empty",
  },
  {
    label: "Request changes",
    verdict: "requestChanges",
    title: (number) => `Request changes to #${number}`,
    detail: "With this summary",
  },
];

type PullRequestNode = { kind: "pullRequest"; pullRequest: PullRequest };

type FilesNode = { kind: "files"; number: number; files: ChangedFile[]; since: string | null };

type Node =
  | PullRequestNode
  | { kind: "comments"; number: number }
  | FilesNode
  | { kind: "file"; number: number; file: ChangedFile; threads: number; isConflicting: boolean };

export function activate(context: vscode.ExtensionContext): void {
  const log = vscode.window.createOutputChannel("poorgit", { log: true });
  const reviews = new Reviews(context.extensionPath, log);
  const tree = new PullRequestTree(reviews);
  const view = vscode.window.createTreeView("poorgit.pullRequests", {
    treeDataProvider: tree,
    // Marking the files of a section would mark ones the user hasn't seen.
    manageCheckboxStateManually: true,
  });
  tree.onProblem = (problem) => {
    view.message = problem;
  };
  reviews.askForRemote = async (remotes) =>
    vscode.window.showQuickPick(remotes, { title: "Which remote do pull requests go into?", ignoreFocusOut: true });
  reviews.askForCredential = async (credential, isSecret) =>
    vscode.window.showInputBox({ title: CREDENTIALS[credential], password: isSecret, ignoreFocusOut: true });
  let canOrder = false;
  const showOrder = () => {
    const order = canOrder ? (reviews.byDependency ? "dependency" : "path") : undefined;
    vscode.commands.executeCommand("setContext", FILE_ORDER, order);
  };
  reviews.onCanOrder = (can) => {
    canOrder = can;
    showOrder();
  };
  const diffs = new DiffDocuments(reviews);
  const messages = new Messages();
  const orderFiles = (byDependency: boolean) => {
    reviews.byDependency = byDependency;
    showOrder();
    // The whole diffs are in the order that the files are now in.
    diffs.reread(({ file }) => file === undefined);
  };
  const descriptions = new PageDocuments((number) => description(reviews, number));
  reviews.onFilesChanged = (number) => {
    tree.changed.fire();
    descriptions.reload(number);
  };
  reviews.onListed = () => {
    tree.changed.fire();
    descriptions.reload();
  };
  reviews.onMoved = (number) => {
    diffs.reread((shown) => shown.number === number);
    vscode.window.showInformationMessage(`#${number} has new commits, which its diffs now show`);
  };
  reviews.onOrderReady = (diff) => diffs.reload(diff);
  const conversations = new PageDocuments((number) => comments(reviews, number));
  reviews.onThreadsChanged = (number) => {
    diffs.placeThreadsAgain(number);
    conversations.reload(number);
    tree.changed.fire();
  };
  const failed = (message: string) => {
    vscode.window.showErrorMessage(message);
    // VS Code has already changed the checkbox.
    tree.changed.fire();
  };
  reviews.onFailed = failed;
  let saved: PromiseWithResolvers<void> | undefined;
  reviews.onSaving = (isSaving) => {
    if (!isSaving) {
      saved?.resolve();
      saved = undefined;
    } else if (!saved) {
      const { promise } = (saved = Promise.withResolvers<void>());
      const options = { location: vscode.ProgressLocation.Window, title: "Saving viewed files" };
      vscode.window.withProgress(options, () => promise);
    }
  };
  let isGoingOn = false;
  /** Goes to the next file to view. `toggles` marks the one that is read first, or takes its mark off and stays. */
  const goOn = async (toggles: boolean) => {
    const editor = vscode.window.activeTextEditor;
    // Again before the next file shows, it would take the mark off that it just made.
    if (isGoingOn || editor?.document.uri.scheme !== DIFF) {
      return;
    }
    isGoingOn = true;
    try {
      const { number } = shownBy(editor.document.uri);
      const file = diffs.fileAt(editor);
      const { files } = await reviews.open(number);
      if (toggles && file && files.find(({ displayPath }) => displayPath === file)?.viewed === "viewed") {
        await reviews.mark(number, file, false);
        return;
      }
      const next = await reviews.nextToView(number, file, toggles);
      if (next === null) {
        vscode.window.showInformationMessage("You have viewed every file");
      } else if (!diffs.reveal(editor, next)) {
        await openDiff(number, next);
      }
    } catch (error) {
      vscode.window.showErrorMessage(messageOf(error));
    } finally {
      isGoingOn = false;
    }
  };
  /** The pull request that a command is for: that of the item of the list it is given, or else of the diff that is open. */
  const numberOf = (node?: Node): number | undefined => {
    // From an editor's menu, it is given the document's URI.
    switch (node?.kind) {
      case "pullRequest":
        return node.pullRequest.number;
      case "files":
        return node.number;
    }
    const uri = vscode.window.activeTextEditor?.document.uri;
    return uri?.scheme === DIFF ? shownBy(uri).number : undefined;
  };
  /** Has the user choose one of the changes that `method` offers for a pull request, and makes it once they confirm. */
  const offer = async (node: Node | undefined, method: "loadStackLink" | "loadMerges") => {
    const number = numberOf(node);
    if (number === undefined) {
      return;
    }
    try {
      const { title, offers, make } = await inProgress("Checking the pull request", () => reviews.offers(number, method));
      const items = offers.map(({ label, question }, index) => ({ label, question, index }));
      const chosen = items.length > 1 ? await vscode.window.showQuickPick(items, { title }) : items[0];
      if (!chosen) {
        return;
      }
      const { index, question } = chosen;
      const send = (message: string | null) => update(() => make(index, message));
      if (question?.message != null) {
        await messages.write({ ...question, text: question.message, send });
      } else if (!question || (await confirms(question))) {
        await send(null);
      }
    } catch (error) {
      showError(error);
    }
  };
  /** Submits the user's review of a pull request, with the verdict and summary that it asks for. */
  const submitReview = async (node?: Node) => {
    const number = numberOf(node);
    if (number === undefined) {
      return;
    }
    try {
      const { head } = await inProgress("Loading the pull request", () => reviews.open(number));
      const pending = (await reviews.find(number))?.pending ?? 0;
      const title = `Submit review of #${number}${pending > 0 ? ` (${pending} pending)` : ""}`;
      const chosen = await vscode.window.showQuickPick(VERDICTS, { title });
      if (chosen) {
        await messages.write({
          title: chosen.title(number),
          detail: chosen.detail,
          text: "",
          send: (summary) => update(() => reviews.submit(number, head, chosen.verdict, summary.trim())),
        });
      }
    } catch (error) {
      showError(error);
    }
  };
  /** Opens a box for a comment on the lines selected. */
  const startComment = async () => {
    const { start, end } = vscode.window.activeTextEditor?.selection ?? {};
    if (start && end) {
      // Lines selected whole end at the start of the next one.
      const last = end.character === 0 && end.line > start.line ? end.line - 1 : end.line;
      const range = { startLineNumber: start.line + 1, startColumn: 1, endLineNumber: last + 1, endColumn: 1 };
      await vscode.commands.executeCommand("workbench.action.addComment", { range });
    }
  };
  /** A command for what the user wrote in a comment box, or for a thread from its title. */
  const written =
    (send: (reply: vscode.CommentReply) => Promise<string | null>) =>
    async (from: vscode.CommentReply | vscode.CommentThread) => {
      const isReply = "thread" in from;
      try {
        const done = await send(isReply ? from : { thread: from, text: "" });
        if (done !== null) {
          vscode.window.setStatusBarMessage(done, DONE_SHOWN_MS);
        }
      } catch (error) {
        if (!(error instanceof vscode.CancellationError)) {
          showError(error);
        }
        if (isReply) {
          // VS Code empties the box unless the command fails.
          throw error;
        }
      }
    };
  /** Asks which changes to show of a pull request. */
  const showChangesSince = async (node?: Node) => {
    const number = numberOf(node);
    if (number === undefined) {
      return;
    }
    try {
      const { choices, since: shown } = await reviews.open(number);
      const items = choices.map((choice) => ({
        label: choiceLabel(choice),
        description: choice.since === shown ? "shown now" : undefined,
        since: choice.since,
      }));
      const title = `Show which changes of #${number}?`;
      const chosen = await vscode.window.showQuickPick(items, { title });
      if (!chosen) {
        return;
      }
      const { files, since } = await reviews.showSince(number, chosen.since);
      if (since !== null && files.length === 0) {
        vscode.window.showInformationMessage(`No changes since ${shortHash(since)}`);
      }
      diffs.reread((shownNow) => shownNow.number === number);
    } catch (error) {
      vscode.window.showErrorMessage(messageOf(error));
    }
  };
  const providers = {
    [DIFF]: diffs,
    [DESCRIPTION]: descriptions,
    [COMMENTS]: conversations,
  };
  const refresh = () => {
    reviews.reset();
    tree.changed.fire();
    for (const { uri } of vscode.workspace.textDocuments) {
      providers[uri.scheme as keyof typeof providers]?.changed.fire(uri);
    }
  };
  let restartedAt = Number.NEGATIVE_INFINITY;
  reviews.onStopped = async ({ message }) => {
    log.error(message);
    if (Date.now() - restartedAt > RESTART_AGAIN_MS) {
      restartedAt = Date.now();
      refresh();
    } else if ((await vscode.window.showErrorMessage(message, "Restart")) === "Restart") {
      refresh();
    }
  };
  context.subscriptions.push(
    log,
    reviews,
    view,
    diffs,
    messages,
    ...Object.entries(providers).map(([scheme, provider]) =>
      vscode.workspace.registerTextDocumentContentProvider(scheme, provider),
    ),
    view.onDidChangeCheckboxState(({ items }) => {
      for (const [node, state] of items) {
        if (node.kind === "file") {
          const isViewed = state === vscode.TreeItemCheckboxState.Checked;
          reviews.mark(node.number, node.file.displayPath, isViewed).catch((error) => failed(messageOf(error)));
        }
      }
    }),
    vscode.commands.registerCommand("poorgit.showDiff", openDiff),
    vscode.commands.registerCommand("poorgit.showChangesSince", showChangesSince),
    vscode.commands.registerCommand("poorgit.merge", (node?: Node) => offer(node, "loadMerges")),
    vscode.commands.registerCommand("poorgit.submitReview", submitReview),
    vscode.commands.registerCommand("poorgit.startComment", startComment),
    vscode.commands.registerCommand("poorgit.comment", written((reply) => diffs.threads.comment(reply))),
    vscode.commands.registerCommand("poorgit.sendToAgent", written((reply) => diffs.threads.sendToAgent(reply))),
    vscode.commands.registerCommand("poorgit.deleteComment", (comment: vscode.Comment) =>
      diffs.threads.deleteComment(comment).catch(showError),
    ),
    vscode.commands.registerCommand("poorgit.sendMessage", () => messages.send().catch(showError)),
    vscode.commands.registerCommand("poorgit.stack", (node?: Node) => offer(node, "loadStackLink")),
    vscode.commands.registerCommand("poorgit.toggleViewed", () => goOn(true)),
    vscode.commands.registerCommand("poorgit.nextToView", () => goOn(false)),
    // VS Code expands an item that is clicked only if it has no command.
    vscode.commands.registerCommand("poorgit.showPullRequest", async (node: PullRequestNode) => {
      const { number } = node.pullRequest;
      const { command, arguments: uri = [] } = showPage(DESCRIPTION, `Pull request #${number}`, number);
      await Promise.all([
        vscode.commands.executeCommand(command, ...uri),
        view.reveal(node, { expand: true, select: false }),
      ]);
    }),
    vscode.commands.registerCommand("poorgit.orderByDependency", () => orderFiles(true)),
    vscode.commands.registerCommand("poorgit.orderByPath", () => orderFiles(false)),
    vscode.commands.registerCommand("poorgit.refresh", refresh),
  );
}

class PullRequestTree implements vscode.TreeDataProvider<Node> {
  readonly changed = new vscode.EventEmitter<Node | void>();
  readonly onDidChangeTreeData = this.changed.event;
  onProblem: (problem: string | undefined) => void = () => {};

  constructor(private readonly reviews: Reviews) {}

  async getChildren(parent?: Node): Promise<Node[]> {
    try {
      const children = await this.children(parent);
      this.onProblem(parent || children.length > 0 ? undefined : "There are no open pull requests.");
      return children;
    } catch (error) {
      // VS Code shows no `viewsWelcome` in a view that has a message, so this says what to do too.
      // It also drops line breaks from the message.
      this.onProblem(parent ? messageOf(error) : messageOf(error).replace(/[.\s]*$/, `. ${LOG_IN}`));
      return [];
    }
  }

  /** `reveal` asks for it, which is only given pull requests, and they are at the top. */
  getParent(): undefined {
    return undefined;
  }

  private async children(parent?: Node): Promise<Node[]> {
    if (!parent) {
      const listed = await this.reviews.list();
      return listed.map((pullRequest) => ({ kind: "pullRequest", pullRequest }));
    }
    if (parent.kind === "pullRequest") {
      const { number } = parent.pullRequest;
      const { files, since } = await this.reviews.open(number);
      return [
        { kind: "comments", number },
        { kind: "files", number, files, since },
      ];
    }
    if (parent.kind !== "files") {
      return [];
    }
    const { number } = parent;
    const { files, threads, conflictingPaths } = await this.reviews.files(number);
    return files.map((file) => ({
      kind: "file",
      number,
      file,
      threads: threads.filter((thread) => thread.path === file.displayPath).length,
      isConflicting: conflictingPaths.includes(file.displayPath),
    }));
  }

  getTreeItem(node: Node): vscode.TreeItem {
    switch (node.kind) {
      case "pullRequest": {
        const { number, title, author, body, isDraft, checks, hasConflicts, autoMerge, headBranch, baseBranch } =
          node.pullRequest;
        const { place, pending } = node.pullRequest;
        const label = `${joined(place)}#${number} ${title}`;
        const item = new vscode.TreeItem(label, vscode.TreeItemCollapsibleState.Collapsed);
        item.id = String(number);
        item.description = [
          checks && CHECKS[checks].mark,
          place.on !== null && `on #${place.on}`,
          hasConflicts && "conflicts",
          autoMerge && "auto-merge",
          author,
          isDraft && "draft",
          pending > 0 && `${pending} pending`,
        ]
          .filter(Boolean)
          .join(" · ");
        const status = checks ? `\n\nChecks: ${CHECKS[checks].words}` : "";
        item.tooltip = new vscode.MarkdownString(body || "No description.").appendText(
          `\n\n${headBranch} → ${baseBranch}${status}`,
        );
        item.iconPath = new vscode.ThemeIcon(isDraft ? "git-pull-request-draft" : "git-pull-request");
        item.contextValue = "pullRequest";
        item.command = { command: "poorgit.showPullRequest", title: "Show Pull Request", arguments: [node] };
        return item;
      }
      case "comments": {
        const item = new vscode.TreeItem("Comments");
        item.iconPath = new vscode.ThemeIcon("comment-discussion");
        item.command = showPage(COMMENTS, `Comments on #${node.number}`, node.number);
        return item;
      }
      case "files": {
        const item = new vscode.TreeItem("Files", vscode.TreeItemCollapsibleState.Expanded);
        // Keeps it as it was left when the list is drawn again.
        item.id = `${node.number}/files`;
        item.iconPath = new vscode.ThemeIcon("files");
        item.contextValue = "files";
        item.description = [viewedCount(node.files), node.since && `since ${shortHash(node.since)}`]
          .filter(Boolean)
          .join(" · ");
        item.command = showDiff(node.number);
        return item;
      }
      case "file": {
        const { file, number, threads, isConflicting } = node;
        const { displayPath, previousPath, viewed } = file;
        const item = new vscode.TreeItem(path.posix.basename(displayPath));
        // Not a file's URI, which would show the state of the one in the working tree.
        item.resourceUri = vscode.Uri.from({ scheme: DIFF, path: `/${displayPath}` });
        item.iconPath = vscode.ThemeIcon.File;
        const directory = path.posix.dirname(displayPath);
        item.description = [
          isConflicting && "conflicts",
          viewed === "changedSince" && "● changed",
          file.status,
          threads > 0 && `${threads} thread${threads === 1 ? "" : "s"}`,
          // Last, as VS Code cuts off the end of a long line.
          directory !== "." && directory,
        ]
          .filter(Boolean)
          .join(" · ");
        if (viewed !== null) {
          const { Checked, Unchecked } = vscode.TreeItemCheckboxState;
          item.checkboxState = { state: viewed === "viewed" ? Checked : Unchecked, tooltip: "Viewed" };
        }
        item.tooltip = [
          previousPath ? `${previousPath} → ${displayPath}` : displayPath,
          ...(viewed === "changedSince" ? ["Changed since you viewed it"] : []),
        ].join("\n");
        item.command = showDiff(number, displayPath);
        return item;
      }
    }
  }
}

const RAILS: Record<NonNullable<ListPlace["rail"]>, string> = { lowest: "┌", middle: "│", highest: "└" };

/** What joins a pull request to its stack or the one it is based on, as in the TUI. */
function joined({ indent, isBased, rail }: ListPlace): string {
  const marks = `${isBased ? "↳" : ""}${rail ? RAILS[rail] : ""}`;
  // An em space, as VS Code may drop plain ones at the start.
  return "\u2003".repeat(indent) + (marks && `${marks} `);
}

/** How many of `files` the user has viewed, of those that can be, or only how many there are until that is known. */
function viewedCount(files: ChangedFile[]): string {
  const marked = files.filter(({ viewed }) => viewed !== null);
  const viewed = marked.filter(({ viewed }) => viewed === "viewed");
  return marked.length > 0 ? `${viewed.length} of ${marked.length} viewed` : String(files.length);
}

function shortHash(hash: string): string {
  return hash.slice(0, 8);
}

/** Worded as in the TUI's menu. */
function choiceLabel(choice: ChangesChoice): string {
  switch (choice.kind) {
    case "all":
      return "All changes";
    case "sinceReview":
      return `Since your last review, of ${shortHash(choice.since ?? "")}`;
    case "lastCommits":
      return choice.count === 1
        ? `Last commit: ${choice.subject}`
        : `Last ${choice.count} commits, from: ${choice.subject}`;
  }
}

/** Says `title` in the status bar until `task` is done. */
function inProgress<T>(title: string, task: () => Promise<T>): Thenable<T> {
  return vscode.window.withProgress({ location: vscode.ProgressLocation.Window, title }, task);
}

/** Makes a change to a pull request, and tells the user what `change` says was done. */
async function update(change: () => Promise<string | null>): Promise<void> {
  const done = await inProgress("Updating the pull request", change);
  if (done !== null) {
    vscode.window.showInformationMessage(done);
  }
}

async function confirms({ title, detail, verb }: Question): Promise<boolean> {
  const button = verb.charAt(0).toUpperCase() + verb.slice(1);
  return (await vscode.window.showInformationMessage(title, { modal: true, detail }, button)) === button;
}

/** Says why something failed: in a dialog where that has several lines, which a notification would join. */
function showError(error: unknown): void {
  const [message = "", ...detail] = messageOf(error).split("\n");
  vscode.window.showErrorMessage(message, detail.length > 0 ? { modal: true, detail: detail.join("\n").trim() } : {});
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Shows the document of `scheme` for a pull request as Markdown, in a tab named `name`. */
function showPage(scheme: string, name: string, number: number): vscode.Command {
  const uri = vscode.Uri.from({ scheme, path: `/${name}.md`, query: String(number) });
  return { command: "markdown.showPreview", title: "Show", arguments: [uri] };
}

function showDiff(number: number, file?: string): vscode.Command {
  // `vscode.open` would leave the focus in the list, and its keys are for the diff.
  return { command: "poorgit.showDiff", title: "Show Diff", arguments: [number, file] };
}

/** Shows the diff of `file`, or of the whole pull request. */
async function openDiff(number: number, file?: string): Promise<void> {
  const uri = vscode.Uri.from({
    scheme: DIFF,
    // It names the tab. The number after a file keeps VS Code from colouring it as its language, and
    // `package.json` tells the language of a diff by it.
    path: file ? `/${file} (#${number})` : `/Files of #${number}`,
    query: file ? `${number}/${file}` : String(number),
  });
  await vscode.commands.executeCommand("vscode.open", uri, { preserveFocus: false });
}

/** The pull request, and the file unless it is the whole diff, that `openDiff` gives a URI for. */
function shownBy({ query }: vscode.Uri): { number: number; file: string | undefined } {
  const [number, ...file] = query.split("/");
  return { number: Number(number), file: file.join("/") || undefined };
}

interface ShownDiff {
  number: number;
  diff: Diff;
  text: string;
  review: Review;
  /** Whether the threads are on their rows, which waits until the document has `text`. */
  isPlaced: boolean;
}

/** Diffs as documents, with their colours, and the threads on their lines. */
class DiffDocuments implements vscode.TextDocumentContentProvider, vscode.Disposable {
  readonly changed = new vscode.EventEmitter<vscode.Uri>();
  readonly onDidChange = this.changed.event;
  private readonly decorations = new Decorations();
  readonly threads: Threads;
  /** By URI, for the documents open. */
  private readonly shown = new Map<string, ShownDiff>();
  /** Where `poorgit-json` keeps the diff of each document, by URI. */
  private readonly slots = new Map<string, number>();
  private nextSlot = 0;
  private readonly subscriptions = [
    vscode.window.onDidChangeVisibleTextEditors((editors) => editors.forEach((editor) => this.decorate(editor))),
    vscode.workspace.onDidOpenTextDocument((document) => this.placeThreads(document)),
    vscode.workspace.onDidChangeTextDocument(({ document }) => {
      this.placeThreads(document);
      for (const editor of vscode.window.visibleTextEditors) {
        if (editor.document === document) {
          this.decorate(editor);
        }
      }
    }),
    vscode.workspace.onDidCloseTextDocument(({ uri }) => this.close(uri)),
  ];

  constructor(private readonly reviews: Reviews) {
    this.threads = new Threads(reviews, (uri) => this.shown.get(uri.toString()));
  }

  /** Has the diffs open that `which` picks read again. */
  reread(which: (shown: { number: number; file: string | undefined }) => boolean): void {
    for (const { uri } of vscode.workspace.textDocuments) {
      if (uri.scheme === DIFF && which(shownBy(uri))) {
        this.changed.fire(uri);
      }
    }
  }

  /** The file that `editor` shows the diff of, or in the whole diff, that the cursor is in. */
  fileAt({ document, selection }: vscode.TextEditor): string | undefined {
    const rows = this.shown.get(document.uri.toString())?.diff.rows ?? [];
    const above = rows.slice(0, selection.active.line + 1);
    return shownBy(document.uri).file ?? above.findLast(({ path }) => path !== undefined)?.path;
  }

  /** Goes to `file` in `editor`, if that shows the whole diff and has it. */
  reveal(editor: vscode.TextEditor, file: string): boolean {
    const { uri } = editor.document;
    const row = this.shown.get(uri.toString())?.diff.rows.findIndex(({ path }) => path === file) ?? -1;
    if (shownBy(uri).file || row < 0) {
      return false;
    }
    editor.selection = new vscode.Selection(row, 0, row, 0);
    editor.revealRange(editor.selection, vscode.TextEditorRevealType.AtTop);
    return true;
  }

  /** Has the diff with this ID read again, if it is still shown. */
  reload(id: number): void {
    for (const [uri, { diff }] of this.shown) {
      if (diff.id === id) {
        this.changed.fire(vscode.Uri.parse(uri));
      }
    }
  }

  async provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
    const { number, file } = shownBy(uri);
    const { files, since } = await this.reviews.open(number);
    if (file && since && !files.some(({ displayPath }) => displayPath === file)) {
      this.forget(uri);
      const text = `No changes to ${file} since ${shortHash(since)}`;
      // Without rows, so that the colours of the diff that was there go.
      const diff = { id: 0, slot: -1, rows: [], threads: [] };
      this.shown.set(uri.toString(), { number, diff, text, review: await this.reviews.open(number), isPlaced: true });
      return text;
    }
    const slot = this.slots.get(uri.toString()) ?? this.nextSlot++;
    this.slots.set(uri.toString(), slot);
    const diff = await this.reviews.diff(slot, number, file);
    // Again, as it may have been refreshed meanwhile.
    const review = await this.reviews.open(number);
    this.forget(uri);
    const text = diff.rows.map((row) => row.spans.map((span) => span.text).join("")).join("\n");
    this.shown.set(uri.toString(), { number, diff, text, review, isPlaced: false });
    // No event tells of a document read again that is the same.
    const open = vscode.workspace.textDocuments.find((document) => document.uri.toString() === uri.toString());
    if (open) {
      this.placeThreads(open);
    }
    return text;
  }

  /** Follows what is said on a pull request in the diffs of it. */
  placeThreadsAgain(number: number): void {
    for (const document of vscode.workspace.textDocuments) {
      const shown = this.shown.get(document.uri.toString());
      if (shown?.number === number) {
        shown.isPlaced = false;
        this.placeThreads(document);
      }
    }
  }

  /** Puts the threads on their rows once the document has them. */
  private placeThreads(document: vscode.TextDocument): void {
    const { uri } = document;
    const shown = this.shown.get(uri.toString());
    if (shown && !shown.isPlaced && document.getText() === shown.text) {
      shown.isPlaced = true;
      this.threads.place(uri, shown);
    }
  }

  dispose(): void {
    vscode.Disposable.from(this.decorations, this.threads, ...this.subscriptions).dispose();
  }

  private decorate(editor: vscode.TextEditor): void {
    const shown = this.shown.get(editor.document.uri.toString());
    if (shown) {
      // They would count the diff's rows, not the file's lines.
      editor.options.lineNumbers = vscode.TextEditorLineNumbersStyle.Off;
      this.decorations.apply(editor, shown.diff.rows);
    }
  }

  private close(uri: vscode.Uri): void {
    this.forget(uri);
    const slot = this.slots.get(uri.toString());
    if (slot !== undefined) {
      this.slots.delete(uri.toString());
      this.reviews.stopDiff(slot);
    }
  }

  private forget(uri: vscode.Uri): void {
    this.threads.clear(uri);
    this.shown.delete(uri.toString());
  }
}

/** Text about a pull request, whose number its URI's query is, for VS Code's Markdown preview. */
class PageDocuments implements vscode.TextDocumentContentProvider {
  readonly changed = new vscode.EventEmitter<vscode.Uri>();
  readonly onDidChange = this.changed.event;
  /** By pull request, those asked for: one isn't among the open documents until it has its text. */
  private readonly asked = new Map<number, vscode.Uri>();

  constructor(private readonly write: (number: number) => Promise<string>) {}

  provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
    const number = Number(uri.query);
    this.asked.set(number, uri);
    return this.write(number);
  }

  /** Has the page about a pull request read again, if there is one, or all of them. */
  reload(number?: number): void {
    for (const [asked, uri] of this.asked) {
      if (number === undefined || number === asked) {
        this.changed.fire(uri);
      }
    }
  }
}

/** Laid out as `description_rows` in `poorgit-ui`. It is to be read again once the lines are counted. */
async function description(reviews: Reviews, number: number): Promise<string> {
  const pullRequest = await reviews.find(number);
  if (!pullRequest) {
    return `Pull request #${number} is no longer open.`;
  }
  reviews.open(number).catch(() => {}); // The list of its files says why it failed.
  const lines = reviews.lineCounts(pullRequest);
  const conflicting = reviews.conflictingPaths(pullRequest);
  const { title, author, headBranch, baseBranch, basedOn, stack, checks, hasConflicts, autoMerge } = pullRequest;
  const by = [
    `<b>${escapeHtml(authorOf({ author }))}</b>`,
    lines && `${colored("green", `+${lines.added}`)} ${colored("red", `-${lines.deleted}`)}`,
    faint(`${headBranch} → ${baseBranch}${basedOn === null ? "" : ` (#${basedOn})`}`),
  ];
  const place = stack && `<b>${stack.position} of ${stack.size}</b> in a stack into <b>${escapeHtml(stack.base)}</b>`;
  const status = [
    checks && colored(CHECKS[checks].color, `${CHECKS[checks].mark} ${CHECKS[checks].words}`),
    hasConflicts && colored("red", escapeHtml(conflictsLabel(conflicting))),
    autoMerge && colored("purple", "Auto-merge"),
  ];
  const separated = (parts: (string | false | null | undefined)[]) => parts.filter(Boolean).join(faint(" · "));
  // GitHub formats only the code in a title.
  const heading = escapeHtml(title).replace(/`([^`]+)`/g, "<code>$1</code>");
  return [
    // Without a blank line, so that Markdown leaves all of it as HTML.
    `<h1>${heading}</h1>\n<p>${[separated(by), place, separated(status)].filter(Boolean).join("<br>")}</p>`,
    pullRequest.body.trim() || faint("No description"),
  ].join("\n\n");
}

/** Worded as in the TUI. */
function conflictsLabel(paths: string[]): string {
  const named = 3;
  const more = paths.length > named ? ` and ${paths.length - named} more` : "";
  return paths.length > 0 ? `Conflicts in ${paths.slice(0, named).join(", ")}${more}` : "Conflicts";
}

const CHECKS: Record<NonNullable<PullRequest["checks"]>, { color: string; mark: string; words: string }> = {
  SUCCESS: { color: "green", mark: "✓", words: "Passing" },
  PENDING: { color: "yellow", mark: "●", words: "Pending" },
  FAILURE: { color: "red", mark: "✗", words: "Failing" },
  ERROR: { color: "red", mark: "!", words: "Error" },
  EXPECTED: { color: "foreground", mark: "○", words: "Expected" },
};

/** `text` in one of the theme's `charts` colours. */
function colored(color: string, text: string): string {
  return `<span style="color: var(--vscode-charts-${color})">${text}</span>`;
}

function faint(text: string): string {
  return `<span style="color: var(--vscode-descriptionForeground)">${escapeHtml(text)}</span>`;
}

function escapeHtml(text: string): string {
  return text.replace(/[&<>"']/g, (character) => `&#${character.charCodeAt(0)};`);
}

/** Every comment on a pull request, those no longer on the diff included. */
async function comments(reviews: Reviews, number: number): Promise<string> {
  const { threads, remarks } = await reviews.open(number);
  const said = (comment: Omit<Comment, "id" | "isPending">, how: string) =>
    `**${escapeHtml(authorOf(comment))}** ${how} on ${new Date(comment.created * 1000).toLocaleString()}\n\n${comment.body}`;
  const items = [
    ...remarks.map((remark) => said(remark, remark.kind)),
    ...threads.map((thread) =>
      [
        `### \`${thread.place}\` · ${thread.state}${thread.isOutdated ? " · lines changed since" : ""}`,
        ...thread.comments.map((comment) => said(comment, comment.isPending ? "commented, still pending," : "commented")),
      ].join("\n\n"),
    ),
  ];
  return items.join("\n\n---\n\n") || "No comments";
}
