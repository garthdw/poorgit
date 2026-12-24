import * as path from "node:path";
import * as vscode from "vscode";

import {
  type ChangedFile,
  Client,
  type Comment,
  type Diff,
  type OpenedPullRequest,
  type PullRequest,
} from "./client";
import { Decorations } from "./decorations";

const DIFF = "poorgit-diff";
const DESCRIPTION = "poorgit-description";
const COMMENTS = "poorgit-comments";

type PullRequestNode = { kind: "pullRequest"; pullRequest: PullRequest };

type Node =
  | PullRequestNode
  | { kind: "comments"; number: number }
  | { kind: "file"; number: number; file: ChangedFile; threads: number };

export function activate(context: vscode.ExtensionContext): void {
  const log = vscode.window.createOutputChannel("poorgit", { log: true });
  const reviews = new Reviews(context.extensionPath, log);
  const tree = new PullRequestTree(reviews);
  const view = vscode.window.createTreeView("poorgit.pullRequests", { treeDataProvider: tree });
  tree.onProblem = (problem) => {
    view.message = problem;
  };
  const diffs = new DiffDocuments(reviews);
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

  async diff(number: number, file: string): Promise<Diff> {
    await this.open(number);
    const columns = vscode.workspace.getConfiguration("poorgit").get("diffColumns", 120);
    return (await this.start()).diff(number, file, columns);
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
      await client.initialize(folder.uri.fsPath, isDark);
    } catch (error) {
      client.dispose();
      throw error;
    }
    return client;
  }
}

class PullRequestTree implements vscode.TreeDataProvider<Node> {
  readonly changed = new vscode.EventEmitter<void>();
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
    if (parent.kind !== "pullRequest") {
      return [];
    }
    const { pullRequest } = parent;
    const { files, threads } = await this.reviews.open(pullRequest.number);
    return [
      { kind: "comments", number: pullRequest.number },
      ...files.map(
        (file): Node => ({
          kind: "file",
          number: pullRequest.number,
          file,
          threads: threads.filter((thread) => thread.path === file.path).length,
        }),
      ),
    ];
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
        item.command = { command: "vscode.open", title: "Show Diff", arguments: [diffUri(number, file.path)] };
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

/** The suffix names it in its tab, and keeps VS Code from colouring it as the file's language. */
function diffUri(number: number, file: string): vscode.Uri {
  return vscode.Uri.from({ scheme: DIFF, path: `/${file} (#${number})`, query: String(number) });
}

function fileOf(uri: vscode.Uri): string {
  return uri.path.slice(1, -` (#${uri.query})`.length);
}

/** The diff of each file as a document, with its colours, and its threads on their lines. */
class DiffDocuments implements vscode.TextDocumentContentProvider, vscode.Disposable {
  readonly changed = new vscode.EventEmitter<vscode.Uri>();
  readonly onDidChange = this.changed.event;
  private readonly decorations = new Decorations();
  private readonly controller = vscode.comments.createCommentController("poorgit", "Pull request review");
  /** By URI, for the documents open. */
  private readonly shown = new Map<string, { diff: Diff; threads: vscode.CommentThread[] }>();
  private readonly subscriptions = [
    vscode.window.onDidChangeVisibleTextEditors((editors) => editors.forEach((editor) => this.decorate(editor))),
    vscode.workspace.onDidChangeTextDocument(({ document }) => {
      for (const editor of vscode.window.visibleTextEditors) {
        if (editor.document === document) {
          this.decorate(editor);
        }
      }
    }),
    vscode.workspace.onDidCloseTextDocument(({ uri }) => this.forget(uri)),
  ];

  constructor(private readonly reviews: Reviews) {}

  async provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
    const number = Number(uri.query);
    const [diff, { threads }] = await Promise.all([
      this.reviews.diff(number, fileOf(uri)),
      this.reviews.open(number),
    ]);
    this.forget(uri);
    const placed = diff.threads.flatMap(({ thread: id, lastRow }) => {
      const thread = threads.find((thread) => thread.id === id);
      if (!thread) {
        return [];
      }
      const shown = this.controller.createCommentThread(
        uri,
        new vscode.Range(lastRow, 0, lastRow, 0),
        thread.comments.map((comment) => ({
          author: { name: authorOf(comment) },
          body: new vscode.MarkdownString(comment.body),
          mode: vscode.CommentMode.Preview,
          timestamp: new Date(comment.created * 1000),
        })),
      );
      shown.canReply = false;
      shown.label = `${thread.place} · ${thread.state}`;
      shown.collapsibleState =
        thread.state === "resolved"
          ? vscode.CommentThreadCollapsibleState.Collapsed
          : vscode.CommentThreadCollapsibleState.Expanded;
      return [shown];
    });
    this.shown.set(uri.toString(), { diff, threads: placed });
    return diff.rows.map((row) => row.spans.map((span) => span.text).join("")).join("\n");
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
    shown?.threads.forEach((thread) => thread.dispose());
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
