import * as path from "node:path";
import * as vscode from "vscode";

import {
  type ChangedFile,
  Client,
  type Comment,
  type Diff,
  type OpenedPullRequest,
  type PullRequest,
  type Thread,
} from "./client";
import { Decorations } from "./decorations";

const DIFF = "poorgit-diff";
const DESCRIPTION = "poorgit-description";
const COMMENTS = "poorgit-comments";

/** Whether files are in dependency order: `dependency` or `path`, or unset where only by path. */
const FILE_ORDER = "poorgit.fileOrder";
/** How long the files wait for their order before they are listed by path. */
const ORDER_WAIT_MS = 400;

type PullRequestNode = { kind: "pullRequest"; pullRequest: PullRequest };

type FilesNode = { kind: "files"; number: number; count: number };

type Node =
  | PullRequestNode
  | { kind: "comments"; number: number }
  | FilesNode
  | { kind: "file"; number: number; file: ChangedFile; threads: number };

export function activate(context: vscode.ExtensionContext): void {
  const log = vscode.window.createOutputChannel("poorgit", { log: true });
  const reviews = new Reviews(context.extensionPath, log);
  const tree = new PullRequestTree(reviews);
  const view = vscode.window.createTreeView("poorgit.pullRequests", { treeDataProvider: tree });
  tree.onProblem = (problem) => {
    view.message = problem;
  };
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
  const orderFiles = (byDependency: boolean) => {
    reviews.byDependency = byDependency;
    showOrder();
    tree.changed.fire();
    diffs.reorder();
  };
  const providers = {
    [DIFF]: diffs,
    [DESCRIPTION]: new PageDocuments((number, changed) => description(reviews, number, changed)),
    [COMMENTS]: new PageDocuments((number) => comments(reviews, number)),
  };
  context.subscriptions.push(
    log,
    reviews,
    view,
    diffs,
    ...Object.entries(providers).map(([scheme, provider]) =>
      vscode.workspace.registerTextDocumentContentProvider(scheme, provider),
    ),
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
    vscode.commands.registerCommand("poorgit.refresh", () => {
      reviews.reset();
      tree.changed.fire();
      for (const { uri } of vscode.workspace.textDocuments) {
        providers[uri.scheme as keyof typeof providers]?.changed.fire(uri);
      }
    }),
  );
}

/** What is known of the pull requests of the first folder open, each loaded once until `reset`. */
class Reviews implements vscode.Disposable {
  private client: Promise<Client> | undefined;
  private listed: Promise<PullRequest[]> | undefined;
  private readonly opened = new Map<number, Promise<OpenedPullRequest>>();
  private readonly loadedReviews = new Map<number, OpenedPullRequest>();
  private readonly ordered = new Map<number, Promise<ChangedFile[]>>();
  private canOrder = false;
  /** Whether files are to be in dependency order, where a diff renderer gives it. */
  byDependency = true;
  onCanOrder: (canOrder: boolean) => void = () => {};

  constructor(
    private readonly extensionPath: string,
    private readonly log: vscode.LogOutputChannel,
  ) {}

  list(): Promise<PullRequest[]> {
    this.listed ??= this.start().then((client) => client.pullRequests());
    return this.listed;
  }

  open(number: number): Promise<OpenedPullRequest> {
    let opened = this.opened.get(number);
    if (!opened) {
      // `poorgit-json` opens only what it has listed.
      opened = this.list().then(async () => (await this.start()).openPullRequest(number));
      this.opened.set(number, opened);
      opened.then(
        (loaded) => {
          if (this.opened.get(number) === opened) {
            this.loadedReviews.set(number, loaded);
          }
        },
        () => {}, // Whoever asked for it is told why it failed.
      );
    }
    return opened;
  }

  /** What `open` gives, if it is loaded by now. */
  loaded(number: number): OpenedPullRequest | undefined {
    return this.loadedReviews.get(number);
  }

  /** The files in dependency order, or nothing where no diff renderer gives it. */
  async inOrder(number: number): Promise<ChangedFile[] | undefined> {
    await this.open(number);
    if (!this.canOrder) {
      return undefined;
    }
    let ordered = this.ordered.get(number);
    if (!ordered) {
      ordered = (await this.start()).orderFiles(number);
      this.ordered.set(number, ordered);
    }
    return ordered.catch((error) => {
      this.log.error(`ordering the files of #${number}: ${error}`);
      return undefined;
    });
  }

  /** The diff of `file`, or of all the files in the order they are listed in. */
  async diff(number: number, file: string | undefined): Promise<Diff> {
    await this.open(number);
    const inOrder = !file && this.byDependency && (await this.inOrder(number)) !== undefined;
    const columns = vscode.workspace.getConfiguration("poorgit").get("diffColumns", 120);
    return (await this.start()).diff(number, file, inOrder, columns);
  }

  /** Forgets everything, and has the next request start `poorgit-json` again. */
  reset(): void {
    this.client?.then(
      (client) => client.dispose(),
      () => {}, // Whoever asked for it was told why it failed.
    );
    this.client = undefined;
    this.listed = undefined;
    this.opened.clear();
    this.loadedReviews.clear();
    this.ordered.clear();
  }

  dispose(): void {
    this.reset();
  }

  private start(): Promise<Client> {
    this.client ??= this.connect();
    return this.client;
  }

  private async connect(): Promise<Client> {
    const folder = vscode.workspace.workspaceFolders?.[0];
    if (!folder) {
      throw new Error("Open a folder to see its pull requests");
    }
    const program =
      vscode.workspace.getConfiguration("poorgit").get<string>("cliPath") ||
      path.join(this.extensionPath, "../../target/debug/poorgit-json");
    const client = new Client(program, (text) => this.log.info(text.trimEnd()));
    const theme = vscode.window.activeColorTheme.kind;
    const isDark = theme === vscode.ColorThemeKind.Dark || theme === vscode.ColorThemeKind.HighContrast;
    try {
      const { canOrderFiles } = await client.initialize(folder.uri.fsPath, isDark);
      this.canOrder = canOrderFiles;
      this.onCanOrder(canOrderFiles);
    } catch (error) {
      client.dispose();
      throw error;
    }
    return client;
  }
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
      this.onProblem(String(error));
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
      const { files } = await this.reviews.open(number);
      return [
        { kind: "comments", number },
        { kind: "files", number, count: files.length },
      ];
    }
    if (parent.kind !== "files") {
      return [];
    }
    const { number } = parent;
    const { files: byPath, threads } = await this.reviews.open(number);
    const files = (this.reviews.byDependency && (await this.ordered(parent))) || byPath;
    return files.map((file) => ({
      kind: "file",
      number,
      file,
      threads: threads.filter((thread) => thread.path === file.path).length,
    }));
  }

  /** The files in order, or nothing if that takes long, which lists them again once it is known. */
  private async ordered(node: FilesNode): Promise<ChangedFile[] | undefined> {
    const ordered = this.reviews.inOrder(node.number);
    const late = Symbol();
    const first = await Promise.race([
      ordered,
      new Promise<typeof late>((resolve) => setTimeout(() => resolve(late), ORDER_WAIT_MS)),
    ]);
    if (first !== late) {
      return first;
    }
    ordered.then((files) => files && this.changed.fire(node));
    return undefined;
  }

  getTreeItem(node: Node): vscode.TreeItem {
    switch (node.kind) {
      case "pullRequest": {
        const { number, title, author, body, isDraft, checks, headBranch, baseBranch } = node.pullRequest;
        const item = new vscode.TreeItem(`#${number} ${title}`, vscode.TreeItemCollapsibleState.Collapsed);
        item.id = String(number);
        item.description = [author, isDraft && "draft", checks?.toLowerCase()].filter(Boolean).join(" · ");
        item.tooltip = new vscode.MarkdownString(body || "No description.").appendText(
          `\n\n${headBranch} → ${baseBranch}`,
        );
        item.iconPath = new vscode.ThemeIcon(isDraft ? "git-pull-request-draft" : "git-pull-request");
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
        item.description = String(node.count);
        item.command = showDiff(node.number);
        return item;
      }
      case "file": {
        const { file, number, threads } = node;
        const item = new vscode.TreeItem(path.posix.basename(file.path));
        // Not a file's URI, which would show the state of the one in the working tree.
        item.resourceUri = vscode.Uri.from({ scheme: DIFF, path: `/${file.path}` });
        item.iconPath = vscode.ThemeIcon.File;
        const directory = path.posix.dirname(file.path);
        item.description = [
          directory !== "." && directory,
          file.status,
          threads > 0 && `${threads} thread${threads === 1 ? "" : "s"}`,
        ]
          .filter(Boolean)
          .join(" · ");
        item.tooltip = file.previousPath ? `${file.previousPath} → ${file.path}` : file.path;
        item.command = showDiff(number, file.path);
        return item;
      }
    }
  }
}

/** Shows the document of `scheme` for a pull request as Markdown, in a tab named `name`. */
function showPage(scheme: string, name: string, number: number): vscode.Command {
  const uri = vscode.Uri.from({ scheme, path: `/${name}.md`, query: String(number) });
  return { command: "markdown.showPreview", title: "Show", arguments: [uri] };
}

/** Shows the diff of `file`, or of the whole pull request. */
function showDiff(number: number, file?: string): vscode.Command {
  const uri = vscode.Uri.from({
    scheme: DIFF,
    // It names the tab. The number after a file keeps VS Code from colouring it as its language.
    path: file ? `/${file} (#${number})` : `/Files of #${number}`,
    query: file ? `${number}/${file}` : String(number),
  });
  return { command: "vscode.open", title: "Show Diff", arguments: [uri] };
}

/** The pull request, and the file unless it is the whole diff, that `showDiff` gives a URI for. */
function shownBy({ query }: vscode.Uri): { number: number; file: string | undefined } {
  const [number, ...file] = query.split("/");
  return { number: Number(number), file: file.join("/") || undefined };
}

interface ShownDiff {
  diff: Diff;
  text: string;
  threads: Thread[];
  /** `threads` as VS Code shows them, once the document has `text`. */
  placed: vscode.CommentThread[] | undefined;
}

/** Diffs as documents, with their colours, and the threads on their lines. */
class DiffDocuments implements vscode.TextDocumentContentProvider, vscode.Disposable {
  readonly changed = new vscode.EventEmitter<vscode.Uri>();
  readonly onDidChange = this.changed.event;
  private readonly decorations = new Decorations();
  private readonly controller = vscode.comments.createCommentController("poorgit", "Pull request review");
  /** By URI, for the documents open. */
  private readonly shown = new Map<string, ShownDiff>();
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
    vscode.workspace.onDidCloseTextDocument(({ uri }) => this.forget(uri)),
  ];

  constructor(private readonly reviews: Reviews) {}

  /** Has the whole diffs open read again, in the order that files are now in. */
  reorder(): void {
    for (const { uri } of vscode.workspace.textDocuments) {
      if (uri.scheme === DIFF && !shownBy(uri).file) {
        this.changed.fire(uri);
      }
    }
  }

  async provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
    const { number, file } = shownBy(uri);
    const [diff, { threads }] = await Promise.all([
      this.reviews.diff(number, file),
      this.reviews.open(number),
    ]);
    this.forget(uri);
    const text = diff.rows.map((row) => row.spans.map((span) => span.text).join("")).join("\n");
    this.shown.set(uri.toString(), { diff, text, threads, placed: undefined });
    // No event tells of a document read again that is the same.
    const open = vscode.workspace.textDocuments.find((document) => document.uri.toString() === uri.toString());
    if (open) {
      this.placeThreads(open);
    }
    return text;
  }

  /** Puts the threads on their rows once the document has them: an edit moves those there before. */
  private placeThreads(document: vscode.TextDocument): void {
    const { uri } = document;
    const shown = this.shown.get(uri.toString());
    if (!shown || shown.placed || document.getText() !== shown.text) {
      return;
    }
    shown.placed = shown.diff.threads.flatMap(({ thread: id, lastRow }) => {
      const thread = shown.threads.find((thread) => thread.id === id);
      if (!thread) {
        return [];
      }
      const placed = this.controller.createCommentThread(
        uri,
        new vscode.Range(lastRow, 0, lastRow, 0),
        thread.comments.map((comment) => ({
          author: { name: authorOf(comment) },
          body: new vscode.MarkdownString(comment.body),
          mode: vscode.CommentMode.Preview,
          timestamp: new Date(comment.created * 1000),
        })),
      );
      placed.canReply = false;
      placed.label = `${thread.place} · ${thread.state}`;
      placed.collapsibleState =
        thread.state === "resolved"
          ? vscode.CommentThreadCollapsibleState.Collapsed
          : vscode.CommentThreadCollapsibleState.Expanded;
      return [placed];
    });
  }

  dispose(): void {
    vscode.Disposable.from(this.decorations, this.controller, ...this.subscriptions).dispose();
  }

  private decorate(editor: vscode.TextEditor): void {
    const shown = this.shown.get(editor.document.uri.toString());
    if (shown) {
      // They would count the diff's rows, not the file's lines.
      editor.options.lineNumbers = vscode.TextEditorLineNumbersStyle.Off;
      this.decorations.apply(editor, shown.diff.rows);
    }
  }

  private forget(uri: vscode.Uri): void {
    const shown = this.shown.get(uri.toString());
    shown?.placed?.forEach((thread) => thread.dispose());
    this.shown.delete(uri.toString());
  }
}

/** Text about a pull request, whose number its URI's query is, for VS Code's Markdown preview. */
class PageDocuments implements vscode.TextDocumentContentProvider {
  readonly changed = new vscode.EventEmitter<vscode.Uri>();
  readonly onDidChange = this.changed.event;

  constructor(private readonly write: (number: number, changed: () => void) => Promise<string>) {}

  provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
    return this.write(Number(uri.query), () => this.changed.fire(uri));
  }
}

/** Laid out as `description_rows` in `poorgit-ui`. The lines are counted later, and then `changed`. */
async function description(reviews: Reviews, number: number, changed: () => void): Promise<string> {
  const pullRequest = (await reviews.list()).find((it) => it.number === number);
  if (!pullRequest) {
    return `Pull request #${number} is no longer open.`;
  }
  const loaded = reviews.loaded(number);
  if (!loaded) {
    reviews.open(number).then(changed, () => {}); // The list of its files says why it failed.
  }
  const { title, author, headBranch, baseBranch, basedOn, stack, checks, hasConflicts, autoMerge } = pullRequest;
  const by = [
    `<b>${escapeHtml(author || DELETED)}</b>`,
    loaded && `${colored("green", `+${loaded.added}`)} ${colored("red", `-${loaded.deleted}`)}`,
    faint(`${headBranch} → ${baseBranch}${basedOn === null ? "" : ` (#${basedOn})`}`),
  ];
  const place = stack && `<b>${stack.position} of ${stack.size}</b> in a stack into <b>${escapeHtml(stack.base)}</b>`;
  const status = [
    checks && colored(...CHECKS[checks]),
    hasConflicts && colored("red", "Conflicts"),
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

const CHECKS: Record<NonNullable<PullRequest["checks"]>, [color: string, words: string]> = {
  SUCCESS: ["green", "✓ Passing"],
  PENDING: ["yellow", "● Pending"],
  FAILURE: ["red", "✗ Failing"],
  ERROR: ["red", "! Error"],
  EXPECTED: ["foreground", "○ Expected"],
};

/** `text` in one of the theme's `charts` colours. */
function colored(color: string, text: string): string {
  return `<span style="color: var(--vscode-charts-${color})">${text}</span>`;
}

function faint(text: string): string {
  return `<span style="color: var(--vscode-descriptionForeground)">${escapeHtml(text)}</span>`;
}

function escapeHtml(text: string): string {
  return text.replace(/[&<>"]/g, (character) => `&#${character.charCodeAt(0)};`);
}

/** Every comment on a pull request, those no longer on the diff included. */
async function comments(reviews: Reviews, number: number): Promise<string> {
  const { threads, remarks } = await reviews.open(number);
  const said = (comment: Comment, how: string) =>
    `**${authorOf(comment)}** ${how} on ${new Date(comment.created * 1000).toLocaleString()}\n\n${comment.body}`;
  const items = [
    ...remarks.map((remark) => said(remark, remark.kind)),
    ...threads.map((thread) =>
      [
        `### \`${thread.place}\` · ${thread.state}${thread.isOutdated ? " · lines changed since" : ""}`,
        ...thread.comments.map((comment) => said(comment, "commented")),
      ].join("\n\n"),
    ),
  ];
  return items.join("\n\n---\n\n") || "No comments";
}

const DELETED = "a deleted account";

function authorOf(comment: Comment): string {
  return comment.author || DELETED;
}
