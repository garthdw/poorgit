use std::path::Path;
use std::process::Command;

use poorgit_platform::desktop;
use poorgit_platform::shell::{quote, quote_for, shell_command};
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
    /// Prints the text on the clipboard; the platform's clipboard tool if empty.
    pub read_from_clipboard_cmd: String,
    /// Sourced before a command from the shell prompt, for its aliases and functions.
    pub shell_functions_file: String,
}

/// A command to run in the user's shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommand {
    pub command: String,
    /// Whether the command takes over the terminal, so that poorgit has to step aside for it.
    pub suspend: bool,
}

impl Os {
    /// `command`, typed into the shell prompt, with what `shell` runs before it.
    pub fn with_shell_functions(&self, shell: &str, command: &str) -> String {
        if self.shell_functions_file.is_empty() {
            return command.to_owned();
        }
        // Which bash only does by itself when it is interactive.
        let expand_aliases = if shell.ends_with("bash") {
            "shopt -s expand_aliases\n"
        } else {
            ""
        };
        format!(
            "{expand_aliases}source {}\n{command}",
            self.shell_functions_file
        )
    }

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
            .map(|path| quote_for(shell, &path.as_ref().to_string_lossy()))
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

    /// The command that opens the file or directory at `path` in its default program, running
    /// the platform opener directly unless `os.open` is configured.
    pub fn open_command(&self, path: &Path) -> Command {
        if self.open.is_empty() {
            return desktop::open_file(path);
        }
        let filename = quote(&path.to_string_lossy());
        shell_command(&resolve(&self.open, &[("filename", &filename)]))
    }

    /// The command that opens `link` in its default program, running the platform opener directly
    /// unless `os.openLink` is configured.
    pub fn open_link_command(&self, link: &str) -> Command {
        if self.open_link.is_empty() {
            return desktop::open_link(link);
        }
        shell_command(&resolve(&self.open_link, &[("link", &quote(link))]))
    }

    /// Copies `text` to the clipboard, as lazygit's `CopyToClipboard`.
    pub fn copy_to_clipboard(&self, text: &str) -> anyhow::Result<()> {
        if self.copy_to_clipboard_cmd.is_empty() {
            return desktop::copy(text);
        }
        let command = resolve(&self.copy_to_clipboard_cmd, &[("text", &quote(text))]);
        desktop::copy_with(shell_command(&command), "")
    }

    /// The text on the clipboard, as lazygit's `PasteFromClipboard`, which only runs the command
    /// configured where there is one to copy with too.
    pub fn read_clipboard(&self) -> anyhow::Result<String> {
        if self.read_from_clipboard_cmd.is_empty() {
            return desktop::paste();
        }
        desktop::paste_with(shell_command(&self.read_from_clipboard_cmd))
    }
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
    fn opens_files_with_the_configured_command() {
        let os = Os {
            open: "xv {{filename}}".into(),
            ..Os::default()
        };
        let command = os.open_command(Path::new("/a b/$c"));
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-c", r#"xv "/a b/\$c""#]);

        let default = Os::default().open_command(Path::new("/a b/$c`d`"));
        let default_args: Vec<_> = default
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if cfg!(target_os = "macos") {
            assert_eq!(default.get_program(), "open");
            assert_eq!(default_args, ["--", "/a b/$c`d`"]);
        } else {
            assert_eq!(default.get_program(), "xdg-open");
            assert_eq!(default_args, ["/a b/$c`d`"]);
        }
    }

    #[test]
    fn opens_links_with_the_configured_command() {
        let os = Os {
            open_link: "firefox {{link}}".into(),
            ..Os::default()
        };
        let command = os.open_link_command("https://example.com/?a=$b");
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-c", r#"firefox "https://example.com/?a=\$b""#]);

        let default = Os::default().open_link_command("https://example.com/?a=$b`c`");
        let default_args: Vec<_> = default
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if cfg!(target_os = "macos") {
            assert_eq!(default.get_program(), "open");
            assert_eq!(default_args, ["--", "https://example.com/?a=$b`c`"]);
        } else {
            assert_eq!(default.get_program(), "xdg-open");
            assert_eq!(default_args, ["https://example.com/?a=$b`c`"]);
        }
    }

    #[test]
    fn copies_with_the_configured_command() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let copied = dir.path().join("copied");
        let os = Os {
            copy_to_clipboard_cmd: format!("printf %s {{{{text}}}} > {}", copied.display()),
            ..Os::default()
        };
        os.copy_to_clipboard("a \"patch\" of $HOME\n")?;
        assert_eq!(std::fs::read_to_string(copied)?, "a \"patch\" of $HOME\n");
        Ok(())
    }

    #[test]
    fn reads_the_clipboard_with_the_configured_command() -> anyhow::Result<()> {
        let os = |command: &str| Os {
            read_from_clipboard_cmd: command.into(),
            ..Os::default()
        };
        assert_eq!(os("printf 'one\\r\\ntwo'").read_clipboard()?, "one\ntwo");
        let error = os("echo gone >&2; false").read_clipboard().unwrap_err();
        assert!(error.to_string().ends_with("gone"), "{error}");
        Ok(())
    }

    #[test]
    fn sources_the_shell_functions_before_a_command() {
        let mut os = Os::default();
        assert_eq!(os.with_shell_functions("/bin/zsh", "gs"), "gs");
        os.shell_functions_file = "~/.aliases".into();
        assert_eq!(
            os.with_shell_functions("/bin/zsh", "gs"),
            "source ~/.aliases\ngs"
        );
        assert_eq!(
            os.with_shell_functions("/bin/bash", "gs"),
            "shopt -s expand_aliases\nsource ~/.aliases\ngs"
        );
    }
}
