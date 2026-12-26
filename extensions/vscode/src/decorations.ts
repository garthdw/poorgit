import * as vscode from "vscode";

import type { Color, Row, Style } from "./protocol";

const ANSI = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];

/** Colours the rows of a diff as the terminal that they were rendered for would. */
export class Decorations implements vscode.Disposable {
  /** By their options as JSON. An editor keeps what it isn't given again, so they are shared. */
  private readonly types = new Map<string, vscode.TextEditorDecorationType>();

  apply(editor: vscode.TextEditor, rows: Row[]): void {
    const ranges = new Map<vscode.TextEditorDecorationType, vscode.Range[]>();
    const add = (options: vscode.DecorationRenderOptions, range: vscode.Range) => {
      const type = this.type(options);
      const same = ranges.get(type);
      if (same) {
        same.push(range);
      } else {
        ranges.set(type, [range]);
      }
    };
    for (const [line, row] of rows.entries()) {
      let start = 0;
      for (const { text, ...style } of row.spans) {
        const end = start + text.length;
        if (Object.keys(style).length > 0) {
          add(options(style), new vscode.Range(line, start, line, end));
        }
        start = end;
      }
      if (row.rest?.background !== undefined) {
        add(
          { backgroundColor: color(row.rest.background), isWholeLine: true },
          new vscode.Range(line, start, line, start),
        );
      }
    }
    for (const type of this.types.values()) {
      editor.setDecorations(type, ranges.get(type) ?? []);
    }
  }

  dispose(): void {
    for (const type of this.types.values()) {
      type.dispose();
    }
  }

  private type(options: vscode.DecorationRenderOptions): vscode.TextEditorDecorationType {
    const key = JSON.stringify(options);
    let type = this.types.get(key);
    if (!type) {
      type = vscode.window.createTextEditorDecorationType(options);
      this.types.set(key, type);
    }
    return type;
  }
}

function options(style: Style): vscode.DecorationRenderOptions {
  let foreground = style.foreground === undefined ? undefined : color(style.foreground);
  let background = style.background === undefined ? undefined : color(style.background);
  if (style.inverse) {
    [foreground, background] = [
      background ?? new vscode.ThemeColor("editor.background"),
      foreground ?? new vscode.ThemeColor("editor.foreground"),
    ];
  }
  const lines = [style.underline && "underline", style.strikethrough && "line-through"].filter(Boolean);
  return {
    color: foreground,
    backgroundColor: background,
    fontWeight: style.bold ? "bold" : undefined,
    fontStyle: style.italic ? "italic" : undefined,
    opacity: style.faint ? "0.6" : undefined,
    textDecoration: lines.join(" ") || undefined,
  };
}

function color(color: Color): string | vscode.ThemeColor {
  if (typeof color === "string") {
    return color;
  }
  if (color < 16) {
    return new vscode.ThemeColor(`terminal.ansi${color < 8 ? "" : "Bright"}${ANSI[color % 8]}`);
  }
  if (color >= 232) {
    const grey = 8 + (color - 232) * 10;
    return `rgb(${grey}, ${grey}, ${grey})`;
  }
  // The rest are a cube of six levels each of red, green and blue.
  const level = (step: number) => (step === 0 ? 0 : 55 + step * 40);
  const cube = color - 16;
  return `rgb(${level(Math.floor(cube / 36))}, ${level(Math.floor(cube / 6) % 6)}, ${level(cube % 6)})`;
}
