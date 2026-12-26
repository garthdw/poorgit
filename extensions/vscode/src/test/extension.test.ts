import * as assert from "node:assert/strict";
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
    const { document } = await waitFor(async () => {
      // The first way to merge, once they are offered.
      await executeCommand("workbench.action.acceptSelectedQuickOpenItem");
      const editor = vscode.window.activeTextEditor;
      return editor?.document.languageId === "poorgit-message" && editor;
    });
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
});
