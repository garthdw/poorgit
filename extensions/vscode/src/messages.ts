import * as vscode from "vscode";

/** The language of a message being written, by which `package.json` gives its editor a button. */
const LANGUAGE = "poorgit-message";

export interface Asked {
  /** What is done with the message. */
  title: string;
  detail: string;
  /** The text to start from. */
  text: string;
  /** Does it. The editor stays open if that fails. */
  send: (text: string) => Promise<void>;
}

/** Has the user write text of several lines, which VS Code has no box for, each in an editor of its own. */
export class Messages implements vscode.CodeLensProvider, vscode.Disposable {
  /** By the documents they are written in. */
  private readonly asked = new Map<vscode.TextDocument, Asked>();
  private readonly sending = new Set<vscode.TextDocument>();
  private readonly subscriptions = [
    vscode.languages.registerCodeLensProvider({ language: LANGUAGE }, this),
    vscode.workspace.onDidCloseTextDocument((document) => this.asked.delete(document)),
  ];

  async write(asked: Asked): Promise<void> {
    const document = await vscode.workspace.openTextDocument({ language: LANGUAGE, content: asked.text });
    // Before it is shown, which asks for the lines above the text.
    this.asked.set(document, asked);
    await vscode.window.showTextDocument(document);
  }

  /** Sends the message in the editor that has focus. */
  async send(): Promise<void> {
    const document = vscode.window.activeTextEditor?.document;
    // Pressed twice, it is sent once.
    if (document?.languageId !== LANGUAGE || this.sending.has(document)) {
      return;
    }
    const asked = this.asked.get(document);
    if (!asked) {
      throw new Error("What this message was for is no longer known. Start again, and copy it from here.");
    }
    this.sending.add(document);
    try {
      await asked.send(document.getText());
    } finally {
      this.sending.delete(document);
    }
    if (!document.isClosed) {
      await vscode.window.showTextDocument(document);
      // Closing it by its tab would ask whether to save it.
      await vscode.commands.executeCommand("workbench.action.revertAndCloseActiveEditor");
    }
  }

  provideCodeLenses(document: vscode.TextDocument): vscode.CodeLens[] {
    const asked = this.asked.get(document);
    const top = new vscode.Range(0, 0, 0, 0);
    return asked
      ? [
          new vscode.CodeLens(top, { command: "poorgit.sendMessage", title: `$(check) ${asked.title}` }),
          ...(asked.detail ? [new vscode.CodeLens(top, { command: "", title: asked.detail })] : []),
        ]
      : [];
  }

  dispose(): void {
    vscode.Disposable.from(...this.subscriptions).dispose();
  }
}
