import * as assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { setTimeout as sleep } from "node:timers/promises";

import * as vscode from "vscode";

import { Fixture } from "./fixture";

const { executeCommand } = vscode.commands;
const github = new Fixture();

/** Waits until `find` gives something. Mocha stops a test that waits for too long. */
async function waitFor<T>(find: () => T | undefined | false | Promise<T | undefined | false>): Promise<T> {
  for (;;) {
    const found = await find();
    if (found) {
      return found;
    }
    await sleep(50);
  }
}

/** The active editor, once it has `text`. */
function editorWith(text: string): Promise<vscode.TextEditor> {
  return waitFor(() => {
    const editor = vscode.window.activeTextEditor;
    return editor?.document.getText().includes(text) && editor;
  });
}

/** The editor that a message is written in, once the first choice offered has opened it. */
function messageEditor(): Promise<vscode.TextEditor> {
  return waitFor(async () => {
    // Does nothing until the choices are shown.
    await executeCommand("workbench.action.acceptSelectedQuickOpenItem");
    const editor = vscode.window.activeTextEditor;
    return editor?.document.languageId === "poorgit-message" && editor;
  });
}

/** The process ID of the `poorgit-json` that runs, if any. The tests run in the process that starts it. */
function server(): number | undefined {
  const { stdout } = spawnSync("pgrep", ["-P", String(process.pid), "poorgit-json"], { encoding: "utf8" });
  return Number(stdout) || undefined;
}

suite("extension", () => {
  suiteSetup(async () => {
    // Showing the list activates the extension, but the command doesn't wait for that.
    await executeCommand("poorgit.pullRequests.focus");
    await waitFor(() => vscode.extensions.getExtension("garthdw.poorgit")?.isActive);
  });
  teardown(async () => {
    await executeCommand("workbench.action.closeAllEditors");
    github.reset();
  });

  test("does every command that it declares", async () => {
    const { contributes } = vscode.extensions.getExtension("garthdw.poorgit")?.packageJSON;
    const declared: string[] = contributes.commands.map(({ command }: { command: string }) => command);
    const known = await vscode.commands.getCommands(true);
    assert.deepEqual(
      declared.filter((command) => !known.includes(command)),
      [],
    );
  });

  test("marks a file as viewed and opens the next one", async () => {
    await executeCommand("poorgit.showDiff", 7, "count");
    const { document } = await editorWith("+2");
    assert.equal(document.languageId, "poorgit-diff");
    await executeCommand("poorgit.toggleViewed");
    await editorWith("+count(2)");
    await waitFor(() => github.requestsWith("markFileAsViewed").some((request) => request.includes("=count")));
  });

  test("keeps the message of a merge that is refused, and then merges with it", async () => {
    github.answer({ text: "mergePullRequest(", refusal: "Base branch was modified" });
    await executeCommand("poorgit.showDiff", 7, "count");
    await editorWith("+2");
    const merged = executeCommand("poorgit.merge");
    const { document } = await messageEditor();
    await merged;
    assert.match(document.getText(), /^Count with digits \(#7\)/);
    await vscode.window.activeTextEditor?.edit((edit) => edit.insert(new vscode.Position(0, 0), "Mine: "));

    await executeCommand("poorgit.sendMessage");
    assert.equal(github.requestsWith("mergePullRequest(").length, 1);
    assert.equal(vscode.window.activeTextEditor?.document, document);

    github.answer({ text: "mergePullRequest(", data: {} });
    await executeCommand("poorgit.sendMessage");
    const [, request] = github.requestsWith("mergePullRequest(");
    assert.match(request ?? "", /Mine: Count with digits \(#7\)/);
    await waitFor(() => vscode.window.activeTextEditor?.document !== document);
  });

  test("fails the command of a comment that is refused, so that VS Code keeps its text", async () => {
    await executeCommand("poorgit.showDiff", 7, "count");
    const { document } = await editorWith("+2");
    const line = document.getText().split("\n").indexOf("+2");
    let isClosed = false;
    const thread = {
      uri: document.uri,
      range: new vscode.Range(line, 0, line, 0),
      comments: [],
      dispose: () => {
        isClosed = true;
      },
    };
    const add = async () => executeCommand("poorgit.comment", { thread, text: "Why a digit?" });
    github.answer({ text: "addPullRequestReviewThread(", refusal: "Something went wrong" });
    await assert.rejects(add, /Something went wrong/);
    assert.equal(isClosed, false);

    github.answer({ text: "addPullRequestReviewThread(", data: { addPullRequestReviewThread: { thread: { id: "new" } } } });
    await add();
    assert.equal(isClosed, true);
    const [, request] = github.requestsWith("addPullRequestReviewThread(");
    assert.match(request ?? "", /path=count .*body=Why a digit\?/s);
  });

  test("doesn't submit a review of commits that the user hasn't seen", async () => {
    await executeCommand("poorgit.showDiff", 7, "count");
    await editorWith("+2");
    const write = async (summary: string) => {
      const asked = executeCommand("poorgit.submitReview");
      const editor = await messageEditor();
      await asked;
      await editor.edit((edit) => edit.insert(new vscode.Position(0, 0), summary));
      return editor.document;
    };
    const outdated = await write("Good");
    github.pushCommit();
    await executeCommand("poorgit.refresh");
    await executeCommand("poorgit.sendMessage");
    assert.deepEqual(github.requestsWith("submitPullRequestReview("), []);
    assert.equal(vscode.window.activeTextEditor?.document, outdated);

    await executeCommand("poorgit.showDiff", 7, "count");
    await editorWith("+II");
    await write("Still good");
    await executeCommand("poorgit.sendMessage");
    const requests = github.requestsWith("submitPullRequestReview(");
    assert.equal(requests.length, 1);
    assert.match(requests[0] ?? "", /body=Still good/);

    // Or the next test may still be shown the commit.
    github.reset();
    await executeCommand("poorgit.refresh");
  });

  test("starts poorgit-json again when it stops, but only once by itself", async () => {
    const stop = async () => {
      const running = await waitFor(server);
      process.kill(running);
      return waitFor(() => server() !== running && { running });
    };
    await executeCommand("poorgit.showDiff", 7, "count");
    await editorWith("+2");
    const { running } = await stop();
    const next = await waitFor(server);
    assert.notEqual(next, running);
    await executeCommand("poorgit.showDiff", 7, "main");
    await editorWith("+count(2)");

    await stop();
    await sleep(1000);
    assert.equal(server(), undefined);
    // The button of the error that offers to.
    await executeCommand("notification.acceptPrimaryAction");
    await waitFor(server);
  });
});
