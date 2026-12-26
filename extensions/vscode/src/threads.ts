import * as vscode from "vscode";

import type { Agent, Agents, Comment, CommentTarget, Thread } from "./protocol";
import type { Diff, Review, Reviews } from "./reviews";

/** The diff in a document, and what was said on its pull request, which changes as that does. */
export interface Commented {
  number: number;
  diff: Diff;
  review: Review;
}

/** One of a thread's comments, as VS Code gives it back to the commands in its title. */
interface PlacedComment extends vscode.Comment {
  number: number;
  id: string;
}

/** The threads on the rows of diffs, and what the user writes there. */
export class Threads implements vscode.Disposable {
  private readonly controller = vscode.comments.createCommentController("poorgit", "Pull request review");
  /** Those on the diff in each document, by its URI, by their IDs. */
  private readonly placed = new Map<string, Map<string, vscode.CommentThread>>();
  /** The ID of the agent that a comment was given to last. */
  private lastAgent: string | undefined;

  constructor(
    private readonly reviews: Reviews,
    private readonly shownIn: (uri: vscode.Uri) => Commented | undefined,
  ) {
    this.controller.options = { prompt: "Reply", placeHolder: "Comment for the review, or for an agent" };
    this.controller.commentingRangeProvider = {
      provideCommentingRanges: ({ uri, lineCount }) =>
        // The core says which rows can't have one, once the user sends it.
        shownIn(uri)?.diff.rows.length ? [new vscode.Range(0, 0, lineCount - 1, 0)] : undefined,
    };
  }

  /** Puts the threads on their rows. Those there before stay, as the user may be writing a reply in one. */
  place(uri: vscode.Uri, { number, diff, review }: Commented): void {
    const before = this.placed.get(uri.toString()) ?? new Map<string, vscode.CommentThread>();
    const now = new Map<string, vscode.CommentThread>();
    for (const { thread: id, lastRow } of diff.threads) {
      const thread = review.threads.find((thread) => thread.id === id);
      if (thread) {
        const placed = before.get(id) ?? this.add(uri, lastRow, thread);
        before.delete(id);
        placed.comments = thread.comments.map((comment) => placedComment(number, comment));
        placed.label = `${thread.place} · ${thread.state}`;
        now.set(id, placed);
      }
    }
    before.forEach((gone) => gone.dispose());
    this.placed.set(uri.toString(), now);
  }

  /** Takes the threads off the document, before its text changes: VS Code would move them with it. */
  clear(uri: vscode.Uri): void {
    this.placed.get(uri.toString())?.forEach((thread) => thread.dispose());
    this.placed.delete(uri.toString());
  }

  /** Adds what the user wrote to their pending review, and gives what to tell them. */
  async comment({ thread, text }: vscode.CommentReply): Promise<string | null> {
    const { number, diff, target } = this.about(thread);
    const done = await (target.kind === "thread"
      ? this.reviews.reply(number, target.id, text)
      : this.reviews.comment(diff, target.first, target.last, text));
    this.sent(thread);
    return done;
  }

  /** Gives an agent that the user chooses what they wrote, with the comments of its thread. */
  async sendToAgent({ thread, text }: vscode.CommentReply): Promise<string | null> {
    const { diff, target } = this.about(thread);
    if (target.kind === "rows" && !text.trim()) {
      throw new Error("Write what to tell the agent first");
    }
    const agents = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Window, title: "Looking for agents" },
      () => this.reviews.agents(),
    );
    const agent = await this.choose(agents);
    if (!agent) {
      throw new vscode.CancellationError();
    }
    const done = await this.reviews.sendToAgent(agent.id, diff, target, text);
    this.lastAgent = agent.id;
    this.sent(thread);
    return done;
  }

  /** Deletes a pending comment, if the user confirms it. */
  async deleteComment(comment: vscode.Comment): Promise<void> {
    const { number, id, body } = comment as PlacedComment;
    const detail = typeof body === "string" ? body : body.value;
    const options = { modal: true, detail };
    if ((await vscode.window.showWarningMessage("Delete pending comment?", options, "Delete")) === "Delete") {
      await this.reviews.deleteComment(number, id);
    }
  }

  dispose(): void {
    this.controller.dispose();
  }

  private add(uri: vscode.Uri, row: number, { state }: Thread): vscode.CommentThread {
    const { Collapsed, Expanded } = vscode.CommentThreadCollapsibleState;
    const thread = this.controller.createCommentThread(uri, new vscode.Range(row, 0, row, 0), []);
    thread.collapsibleState = state === "resolved" ? Collapsed : Expanded;
    return thread;
  }

  /** What a comment in `thread` is on: that thread, or the rows it was started on. */
  private about(thread: vscode.CommentThread): { number: number; diff: Diff; target: CommentTarget } {
    const { uri, range } = thread;
    const shown = this.shownIn(uri);
    if (!shown || !range) {
      throw new Error("The diff is no longer shown");
    }
    const [id] = [...(this.placed.get(uri.toString()) ?? [])].find(([, placed]) => placed === thread) ?? [];
    const target: CommentTarget =
      id === undefined
        ? { kind: "rows", first: range.start.line, last: range.end.line }
        : { kind: "thread", id };
    return { number: shown.number, diff: shown.diff, target };
  }

  /** Closes `thread` if it only held what the user wrote. What is in the review comes back as a thread of it. */
  private sent(thread: vscode.CommentThread): void {
    if (thread.comments.length === 0) {
      thread.dispose();
    }
  }

  private async choose({ inRepository, nearby, elsewhere, likeliest, problems }: Agents): Promise<Agent | undefined> {
    const groups: [string, Agent[]][] = [
      ["In This Repository", inRepository],
      ["Nearby", nearby],
      ["Elsewhere", elsewhere],
    ];
    const all = groups.flatMap(([, agents]) => agents);
    if (all.length === 0) {
      throw new Error(["No agents are running", ...problems].join("\n"));
    }
    const first = all.find(({ id }) => id === this.lastAgent) ?? all.find(({ id }) => id === likeliest);
    const items: (vscode.QuickPickItem & { agent?: Agent })[] = [
      // `<enter>` picks the first, and one that may have nothing to do with the repository isn't to be by accident.
      first ? agentItem(first) : { label: "Don't Send" },
      ...groups.flatMap(([label, agents]) => {
        const others = agents.filter((agent) => agent !== first);
        return others.length > 0
          ? [{ label, kind: vscode.QuickPickItemKind.Separator }, ...others.map(agentItem)]
          : [];
      }),
    ];
    const options = { title: "Send to which agent?", placeHolder: problems.join("; "), ignoreFocusOut: true };
    return (await vscode.window.showQuickPick(items, options))?.agent;
  }
}

function agentItem(agent: Agent): vscode.QuickPickItem & { agent: Agent } {
  const { name, folder, status, isPastedTo } = agent;
  const description = [folder && `in ${folder}`, status, isPastedTo && "pasted, for you to send"];
  return { label: name, description: description.filter(Boolean).join(" · "), agent };
}

function placedComment(number: number, comment: Comment): PlacedComment {
  return {
    number,
    id: comment.id,
    author: { name: authorOf(comment) },
    body: new vscode.MarkdownString(comment.body),
    mode: vscode.CommentMode.Preview,
    timestamp: new Date(comment.created * 1000),
    ...(comment.isPending && { label: "Pending", contextValue: "pending" }),
  };
}

export function authorOf({ author }: Pick<Comment, "author">): string {
  return author || "a deleted account";
}
