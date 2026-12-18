use std::path::Path;

use schemars::JsonSchema;
use serde::Deserialize;

/// lazygit's `os`, for the commands poorgit runs: the editor, the file and link openers and the
/// clipboard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Os {
    /// Opens files, with `{{filename}}` for them; the preset's if empty.
    pub edit: String,
    /// Opens a file at a line, with `{{filename}}` and `{{line}}`; the preset's if empty.
    pub edit_at_line: String,
    /// Whether poorgit gives the terminal to the editor while it runs; the preset's if unset.
    pub edit_in_terminal: Option<bool>,
    /// One of lazygit's editor presets, such as `vim`, `nvim-remote`, `vscode` or `helix`;
    /// guessed from the editor git or the environment names if empty.
    pub edit_preset: String,
    /// Opens a file in its default program, with `{{filename}}`; the platform's opener if empty.
    pub open: String,
    /// Opens a link, with `{{link}}`; the platform's opener if empty.
    pub open_link: String,
    /// Copies `{{text}}` to the clipboard; the platform's clipboard tool if empty.
    pub copy_to_clipboard_cmd: String,
}

/// How to copy text to the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clipboard {
    /// `os.copyToClipboardCmd`, the text in it, to run in the user's shell.
    Shell(String),
    /// A clipboard tool and its arguments, to give the text on its stdin.
    Tool(&'static [&'static str]),
}

/// The clipboard tools lazygit's clipboard library tries away from macOS, in its order; the
/// first, Wayland's, only under Wayland.
const CLIPBOARD_TOOLS: [&[&str]; 4] = [
    &["wl-copy"],
    &["xclip", "-in", "-selection", "clipboard"],
    &["xsel", "--input", "--clipboard"],
    &["termux-clipboard-set"],
];

/// A command to run in the user's shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommand {
    pub command: String,
    /// Whether the command takes over the terminal, so that poorgit has to step aside for it.
    pub suspend: bool,
}

impl Os {
    /// The command that opens `paths` in the editor, at `line` if given. `default_editor` is
    /// what [`guess_default_editor`] found.
    pub fn edit(
        &self,
        shell: &str,
        default_editor: &str,
        paths: &[impl AsRef<Path>],
        line: Option<u32>,
    ) -> ShellCommand {
        let preset = preset(shell, &self.edit_preset, default_editor);
        let filenames: Vec<String> = paths
            .iter()
            .map(|path| quote(&path.as_ref().to_string_lossy()))
            .collect();
        let filename = filenames.join(" ");
        let command = match line {
            Some(line) => resolve(
                pick(&self.edit_at_line, &preset.edit_at_line),
                &[("filename", &filename), ("line", &line.to_string())],
            ),
            None => resolve(pick(&self.edit, &preset.edit), &[("filename", &filename)]),
        };
        ShellCommand {
            command,
            suspend: self.edit_in_terminal.unwrap_or(preset.suspend),
        }
    }

    /// The command that opens the file or directory at `path` in its default program, as
    /// lazygit's `OpenFile` builds it.
    pub fn open(&self, path: &Path) -> String {
        let platform = if cfg!(target_os = "macos") {
            "open -- {{filename}}"
        } else {
            "xdg-open {{filename}} >/dev/null"
        };
        let filename = quote(&path.to_string_lossy());
        resolve(pick(&self.open, platform), &[("filename", &filename)])
    }

    /// The command that opens `link`, as lazygit's `OpenLink` builds it.
    pub fn open_link(&self, link: &str) -> String {
        let platform = if cfg!(target_os = "macos") {
            "open {{link}}"
        } else {
            "xdg-open {{link}} >/dev/null"
        };
        resolve(pick(&self.open_link, platform), &[("link", &quote(link))])
    }

    /// How to copy `text` to the clipboard, as lazygit's `CopyToClipboard`.
    pub fn copy_to_clipboard(&self, text: &str) -> anyhow::Result<Clipboard> {
        if !self.copy_to_clipboard_cmd.is_empty() {
            let command = resolve(&self.copy_to_clipboard_cmd, &[("text", &quote(text))]);
            return Ok(Clipboard::Shell(command));
        }
        let wayland =
            std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty());
        let on_path = |program: &str| {
            std::env::var_os("PATH").is_some_and(|paths| {
                std::env::split_paths(&paths).any(|dir| dir.join(program).is_file())
            })
        };
        clipboard_tool(wayland, on_path)
            .map(Clipboard::Tool)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "No clipboard utilities available. Please install xsel, xclip, wl-clipboard or \
                 Termux:API add-on for termux-clipboard-get/set."
                )
            })
    }
}

/// The clipboard tool to use: `pbcopy` on macOS, else the first of [`CLIPBOARD_TOOLS`] that is
/// `installed`, Wayland's only if `wayland`.
fn clipboard_tool(
    wayland: bool,
    installed: impl Fn(&str) -> bool,
) -> Option<&'static [&'static str]> {
    if cfg!(target_os = "macos") {
        return Some(&["pbcopy"]);
    }
    CLIPBOARD_TOOLS
        .into_iter()
        .filter(|tool| wayland || tool[0] != "wl-copy")
        .find(|tool| installed(tool[0]))
}

/// The shell poorgit runs commands in, as lazygit picks it.
pub fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "bash".to_owned())
}

/// `command` run by the user's shell.
pub fn shell_command(command: &str) -> std::process::Command {
    let mut shell = std::process::Command::new(user_shell());
    shell.arg("-c").arg(command);
    shell
}

/// The editor git would use, by name: `core.editor`, else `$GIT_EDITOR`, `$VISUAL` or `$EDITOR`.
/// Only the command's name counts, so `code -w` is `code`.
pub fn guess_default_editor(core_editor: Option<&str>) -> String {
    let editor = core_editor
        .map(ToOwned::to_owned)
        .filter(|editor| !editor.is_empty())
        .or_else(|| {
            ["GIT_EDITOR", "VISUAL", "EDITOR"]
                .into_iter()
                .find_map(|variable| {
                    std::env::var(variable)
                        .ok()
                        .filter(|value| !value.is_empty())
                })
        })
        .unwrap_or_default();
    let command = editor.split(' ').next().unwrap_or_default();
    Path::new(command)
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// Quotes `value` for the shell, as lazygit's `Quote` does.
pub fn quote(value: &str) -> String {
    let mut quoted = String::from("\"");
    for character in value.chars() {
        if matches!(character, '\\' | '"' | '$' | '`') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

fn pick<'a>(set: &'a str, default: &'a str) -> &'a str {
    if set.is_empty() { default } else { set }
}

/// Fills in lazygit's placeholders, written `{{name}}` or `{{.name}}`.
fn resolve(template: &str, values: &[(&str, &str)]) -> String {
    let mut resolved = template.to_owned();
    for (name, value) in values {
        resolved = resolved
            .replace(&format!("{{{{{name}}}}}"), value)
            .replace(&format!("{{{{.{name}}}}}"), value);
    }
    resolved
}

struct Preset {
    edit: String,
    edit_at_line: String,
    suspend: bool,
}

fn terminal_editor(editor: &str) -> Preset {
    Preset {
        edit: format!("{editor} -- {{{{filename}}}}"),
        edit_at_line: format!("{editor} +{{{{line}}}} -- {{{{filename}}}}"),
        suspend: true,
    }
}

fn gui_editor(edit: &str, edit_at_line: &str) -> Preset {
    Preset {
        edit: edit.to_owned(),
        edit_at_line: edit_at_line.to_owned(),
        suspend: false,
    }
}

/// lazygit's editor presets (`pkg/config/editor_presets.go`): the configured one, else the one
/// for the guessed editor, else vim's.
fn preset(shell: &str, name: &str, default_editor: &str) -> Preset {
    let name = if name.is_empty() {
        match default_editor {
            "kak" => "kakoune",
            "hx" => "helix (hx)",
            "code" => "vscode",
            "subl" => "sublime",
            "xed" => "xcode",
            editor => editor,
        }
    } else {
        name
    };
    match name {
        "vi" | "vim" | "nvim" | "lvim" | "emacs" | "nano" => terminal_editor(name),
        "kakoune" => terminal_editor("kak"),
        "nvim-remote" => nvim_remote(shell),
        "micro" => Preset {
            edit: "micro {{filename}}".into(),
            edit_at_line: "micro +{{line}} {{filename}}".into(),
            suspend: true,
        },
        "helix" | "helix (hx)" => {
            let helix = if name == "helix" { "helix" } else { "hx" };
            Preset {
                edit: format!("{helix} -- {{{{filename}}}}"),
                edit_at_line: format!("{helix} -- {{{{filename}}}}:{{{{line}}}}"),
                suspend: true,
            }
        }
        "vscode" => gui_editor(
            "code --reuse-window -- {{filename}}",
            "code --reuse-window --goto -- {{filename}}:{{line}}",
        ),
        "sublime" => gui_editor("subl -- {{filename}}", "subl -- {{filename}}:{{line}}"),
        "bbedit" => gui_editor("bbedit -- {{filename}}", "bbedit +{{line}} -- {{filename}}"),
        "xcode" => gui_editor("xed -- {{filename}}", "xed --line {{line}} -- {{filename}}"),
        "zed" => gui_editor("zed -- {{filename}}", "zed -- {{filename}}:{{line}}"),
        "acme" => gui_editor("B {{filename}}", "B {{filename}}:{{line}}"),
        _ => terminal_editor("vim"),
    }
}

/// nvim, or a tab of the nvim poorgit runs inside, in the syntax of the user's shell.
fn nvim_remote(shell: &str) -> Preset {
    let (edit, edit_at_line) = if shell.ends_with("fish")
        || std::env::var_os("FISH_VERSION").is_some()
    {
        (
            r#"begin; if test -z "$NVIM"; nvim -- {{filename}}; else; nvim --server "$NVIM" --remote-send "q"; nvim --server "$NVIM" --remote-tab {{filename}}; end; end"#,
            r#"begin; if test -z "$NVIM"; nvim +{{line}} -- {{filename}}; else; nvim --server "$NVIM" --remote-send "q"; nvim --server "$NVIM" --remote-tab {{filename}}; nvim --server "$NVIM" --remote-send ":{{line}}<CR>"; end; end"#,
        )
    } else if shell.ends_with("nu")
        || shell.ends_with("nushell")
        || std::env::var_os("NU_VERSION").is_some()
    {
        (
            r#"if ($env.NVIM? | is-empty) { nvim -- {{filename}} } else { nvim --server $env.NVIM --remote-send "q"; nvim --server $env.NVIM --remote-tab {{filename}} }"#,
            r#"if ($env.NVIM? | is-empty) { nvim +{{line}} -- {{filename}} } else { nvim --server $env.NVIM --remote-send "q"; nvim --server $env.NVIM --remote-tab {{filename}}; nvim --server $env.NVIM --remote-send ":{{line}}<CR>" }"#,
        )
    } else {
        (
            r#"[ -z "$NVIM" ] && (nvim -- {{filename}}) || (nvim --server "$NVIM" --remote-send "q" && nvim --server "$NVIM" --remote-tab {{filename}})"#,
            r#"[ -z "$NVIM" ] && (nvim +{{line}} -- {{filename}}) || (nvim --server "$NVIM" --remote-send "q" &&  nvim --server "$NVIM" --remote-tab {{filename}} && nvim --server "$NVIM" --remote-send ":{{line}}<CR>")"#,
        )
    };
    Preset {
        edit: edit.to_owned(),
        edit_at_line: edit_at_line.to_owned(),
        // Inside nvim the file opens in a tab of it, which needs no terminal of its own.
        suspend: std::env::var_os("NVIM").is_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// The edit and edit-at-line commands for `a.txt` at line 3, and whether they suspend.
    fn commands(os: &Os, default_editor: &str) -> (String, String, bool) {
        let edit = os.edit("bash", default_editor, &["a.txt"], None);
        let at_line = os.edit("bash", default_editor, &["a.txt"], Some(3));
        assert_eq!(edit.suspend, at_line.suspend);
        (edit.command, at_line.command, edit.suspend)
    }

    #[test]
    fn opens_several_files_at_once() {
        let edit = Os::default().edit("bash", "", &["a.txt", "b c.txt"], None);
        assert_eq!(edit.command, r#"vim -- "a.txt" "b c.txt""#);
    }

    #[test]
    fn picks_the_editor_as_lazygit_does() {
        let vscode = Os {
            edit_preset: "vscode".into(),
            ..Os::default()
        };
        let cases = [
            (
                "the default is vim",
                Os::default(),
                "",
                ("vim -- \"a.txt\"", "vim +3 -- \"a.txt\"", true),
            ),
            (
                "a preset",
                vscode.clone(),
                "",
                (
                    "code --reuse-window -- \"a.txt\"",
                    "code --reuse-window --goto -- \"a.txt\":3",
                    false,
                ),
            ),
            (
                "a preset wins over the guessed editor",
                vscode.clone(),
                "nano",
                (
                    "code --reuse-window -- \"a.txt\"",
                    "code --reuse-window --goto -- \"a.txt\":3",
                    false,
                ),
            ),
            (
                "an explicit edit command overrides the preset's",
                Os {
                    edit: "myeditor {{filename}}".into(),
                    edit_in_terminal: Some(true),
                    ..vscode.clone()
                },
                "",
                (
                    "myeditor \"a.txt\"",
                    "code --reuse-window --goto -- \"a.txt\":3",
                    true,
                ),
            ),
            (
                "an explicit edit-at-line command overrides the preset's",
                Os {
                    edit_at_line: "myeditor --line={{line}} {{.filename}}".into(),
                    edit_in_terminal: Some(true),
                    ..vscode
                },
                "",
                (
                    "code --reuse-window -- \"a.txt\"",
                    "myeditor --line=3 \"a.txt\"",
                    true,
                ),
            ),
            (
                "an unknown preset is vim",
                Os {
                    edit_preset: "thisPresetDoesNotExist".into(),
                    ..Os::default()
                },
                "",
                ("vim -- \"a.txt\"", "vim +3 -- \"a.txt\"", true),
            ),
            (
                "the guessed editor picks the preset",
                Os::default(),
                "emacs",
                ("emacs -- \"a.txt\"", "emacs +3 -- \"a.txt\"", true),
            ),
            (
                "an editor whose preset has another name",
                Os::default(),
                "hx",
                ("hx -- \"a.txt\"", "hx -- \"a.txt\":3", true),
            ),
        ];
        for (name, os, default_editor, (edit, at_line, suspend)) in cases {
            assert_eq!(
                commands(&os, default_editor),
                (edit.to_owned(), at_line.to_owned(), suspend),
                "{name}"
            );
        }
    }

    #[test]
    fn guesses_the_editor_from_core_editor_first() {
        assert_eq!(guess_default_editor(Some("/usr/local/bin/code -w")), "code");
    }

    #[test]
    fn quotes_as_lazygit_does() {
        assert_eq!(quote(r#"a "b" $c `d` \e"#), r#""a \"b\" \$c \`d\` \\e""#);
    }

    #[test]
    fn opens_files_with_the_configured_command() {
        let os = Os {
            open: "xv {{filename}}".into(),
            ..Os::default()
        };
        assert_eq!(os.open(Path::new("/a b/$c")), r#"xv "/a b/\$c""#);
        if cfg!(target_os = "macos") {
            assert_eq!(Os::default().open(Path::new("/a")), r#"open -- "/a""#);
        }
    }

    #[test]
    fn opens_links_with_the_configured_command() {
        let os = Os {
            open_link: "firefox {{link}}".into(),
            ..Os::default()
        };
        assert_eq!(
            os.open_link("https://example.com/?a=$b"),
            r#"firefox "https://example.com/?a=\$b""#
        );
    }

    #[test]
    fn copies_with_the_configured_command() -> anyhow::Result<()> {
        let os = Os {
            copy_to_clipboard_cmd: "printf %s {{text}} | clip".into(),
            ..Os::default()
        };
        assert_eq!(
            os.copy_to_clipboard("a \"b\"")?,
            Clipboard::Shell(r#"printf %s "a \"b\"" | clip"#.into())
        );
        Ok(())
    }

    #[test]
    fn picks_the_clipboard_tool_as_lazygit_does() {
        if cfg!(target_os = "macos") {
            assert_eq!(clipboard_tool(false, |_| false), Some(&["pbcopy"][..]));
            return;
        }
        let all = |_: &str| true;
        assert_eq!(clipboard_tool(true, all), Some(&["wl-copy"][..]));
        assert_eq!(
            clipboard_tool(false, all),
            Some(&["xclip", "-in", "-selection", "clipboard"][..]),
            "Wayland's only under Wayland"
        );
        assert_eq!(
            clipboard_tool(false, |tool| tool == "xsel"),
            Some(&["xsel", "--input", "--clipboard"][..])
        );
        assert_eq!(clipboard_tool(false, |_| false), None);
    }
}
