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
const CONVERSATION = "poorgit-conversation";

type Node =
  | { kind: "pullRequest"; pullRequest: PullRequest }
  | { kind: "conversation"; pullRequest: PullRequest }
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
  const conversations = new ConversationDocuments(reviews);
  context.subscriptions.push(
    log,
    reviews,
    view,
    diffs,
    vscode.workspace.registerTextDocumentContentProvider(DIFF, diffs),
    vscode.workspace.registerTextDocumentContentProvider(CONVERSATION, conversations),
    vscode.commands.registerCommand("poorgit.refresh", () => {
      reviews.reset();
      tree.changed.fire();
      for (const { uri } of vscode.workspace.textDocuments) {
        if (uri.scheme === DIFF) {
          diffs.changed.fire(uri);
        } else if (uri.scheme === CONVERSATION) {
          conversations.changed.fire(uri);
        }
      }
    }),
  );
}

/** What is known of the pull requests of the first folder open, each loaded once until `reset`. */
class Reviews implements vscode.Disposable {
  private client: Promise<Client> | undefined;
  private listed: Promise<PullRequest[]> | undefined;
  private readonly opened = new Map<number, Promise<OpenedPullRequest>>();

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
    }
    return opened;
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
      { kind: "conversation", pullRequest },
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
        return item;
      }
      case "conversation": {
        const item = new vscode.TreeItem("Conversation");
        item.iconPath = new vscode.ThemeIcon("comment-discussion");
        const { number } = node.pullRequest;
        const uri = vscode.Uri.from({
          scheme: CONVERSATION,
          path: `/Pull request #${number}.md`,
          query: String(number),
        });
        item.command = { command: "markdown.showPreview", title: "Show Conversation", arguments: [uri] };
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

/** A pull request's description and every comment on it, those no longer on the diff included. */
class ConversationDocuments implements vscode.TextDocumentContentProvider {
  readonly changed = new vscode.EventEmitter<vscode.Uri>();
  readonly onDidChange = this.changed.event;

  constructor(private readonly reviews: Reviews) {}

  async provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
    const number = Number(uri.query);
    const { threads, remarks } = await this.reviews.open(number);
    const pullRequest = (await this.reviews.list()).find((it) => it.number === number);
    const said = (comment: Comment, how: string) =>
      `**${authorOf(comment)}** ${how} on ${new Date(comment.created * 1000).toLocaleString()}\n\n${comment.body}`;
    return [
      `# ${pullRequest?.title}`,
      pullRequest?.body || "_No description._",
      ...remarks.map((remark) => `---\n\n${said(remark, remark.kind)}`),
      ...threads.flatMap((thread) => [
        `---\n\n### \`${thread.place}\` · ${thread.state}${thread.isOutdated ? " · outdated" : ""}`,
        ...thread.comments.map((comment) => said(comment, "commented")),
      ]),
    ].join("\n\n");
  }
}

function authorOf(comment: Comment): string {
  return comment.author || "a deleted account";
}
