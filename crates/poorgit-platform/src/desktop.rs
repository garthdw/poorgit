//! Opening files and links in their default programs, and the clipboard.

use std::ffi::OsStr;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, anyhow, ensure};

/// Opens `path` in its default program directly, without a shell.
pub fn open_file(path: &Path) -> Command {
    open(path.as_os_str())
}

/// Opens `link` in its default program directly, without a shell.
pub fn open_link(link: &str) -> Command {
    open(OsStr::new(link))
}

fn open(target: &OsStr) -> Command {
    if cfg!(target_os = "macos") {
        let mut command = crate::command("open");
        command.arg("--").arg(target);
        command
    } else {
        let mut command = crate::command("xdg-open");
        command.arg(target);
        command
    }
}

/// The commands that copy their stdin to the clipboard, and print what is on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClipboardTool {
    copy: &'static [&'static str],
    paste: &'static [&'static str],
}

const MACOS_CLIPBOARD_TOOL: ClipboardTool = ClipboardTool {
    copy: &["pbcopy"],
    paste: &["pbpaste"],
};

const WAYLAND_CLIPBOARD_TOOL: ClipboardTool = ClipboardTool {
    copy: &["wl-copy"],
    paste: &["wl-paste", "--no-newline"],
};

/// The clipboard tools lazygit's clipboard library tries away from macOS, in its order.
const CLIPBOARD_TOOLS: [ClipboardTool; 4] = [
    WAYLAND_CLIPBOARD_TOOL,
    ClipboardTool {
        copy: &["xclip", "-in", "-selection", "clipboard"],
        paste: &["xclip", "-out", "-selection", "clipboard"],
    },
    ClipboardTool {
        copy: &["xsel", "--input", "--clipboard"],
        paste: &["xsel", "--output", "--clipboard"],
    },
    ClipboardTool {
        copy: &["termux-clipboard-set"],
        paste: &["termux-clipboard-get"],
    },
];

/// Copies `text` to the clipboard.
pub fn copy(text: &str) -> Result<()> {
    copy_with(command_of(clipboard_tool()?.copy)?, text)
}

/// The text on the clipboard.
pub fn paste() -> Result<String> {
    paste_with(command_of(clipboard_tool()?.paste)?)
}

fn command_of(tool: &[&str]) -> Result<Command> {
    let (program, args) = tool.split_first().context("no clipboard tool")?;
    let mut command = crate::command(program);
    command.args(args);
    Ok(command)
}

/// Copies to the clipboard with `command`, which is given `input`.
pub fn copy_with(mut command: Command, input: &str) -> Result<()> {
    // Tools such as xclip and wl-copy stay behind to serve the clipboard, holding on to
    // whatever output they were given, so they get none to wait on.
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("couldn't run {command:?}"))?;
    child
        .stdin
        .take()
        .context("no stdin for the clipboard")?
        .write_all(input.as_bytes())
        .context("couldn't give the clipboard the text")?;
    let status = child.wait()?;
    ensure!(
        status.success(),
        "copying to the clipboard failed: {status}"
    );
    Ok(())
}

/// The text on the clipboard, which `command` prints.
pub fn paste_with(mut command: Command) -> Result<String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("couldn't run {command:?}"))?;
    ensure!(
        output.status.success(),
        "reading the clipboard failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"))
}

fn clipboard_tool() -> Result<ClipboardTool> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty());
    pick_clipboard_tool(wayland, |program| crate::on_path(program).is_some()).ok_or_else(|| {
        anyhow!(
            "No clipboard utilities available. Please install xsel, xclip, wl-clipboard or \
             Termux:API add-on for termux-clipboard-get/set."
        )
    })
}

/// macOS's own, else the first of [`CLIPBOARD_TOOLS`] that is `installed`, Wayland's only if
/// `wayland`.
fn pick_clipboard_tool(wayland: bool, installed: impl Fn(&str) -> bool) -> Option<ClipboardTool> {
    if cfg!(target_os = "macos") {
        return Some(MACOS_CLIPBOARD_TOOL);
    }
    CLIPBOARD_TOOLS
        .into_iter()
        .filter(|tool| wayland || *tool != WAYLAND_CLIPBOARD_TOOL)
        .find(|tool| (tool.copy.first()).is_some_and(|program| installed(program)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn picks_the_clipboard_tool_as_lazygit_does() {
        let copies_with = |wayland, installed: &dyn Fn(&str) -> bool| {
            pick_clipboard_tool(wayland, installed).map(|tool| tool.copy)
        };
        if cfg!(target_os = "macos") {
            assert_eq!(copies_with(false, &|_| false), Some(&["pbcopy"][..]));
            return;
        }
        assert_eq!(copies_with(true, &|_| true), Some(&["wl-copy"][..]));
        assert_eq!(
            copies_with(false, &|_| true),
            Some(&["xclip", "-in", "-selection", "clipboard"][..]),
            "Wayland's only under Wayland"
        );
        assert_eq!(
            copies_with(false, &|tool| tool == "xsel"),
            Some(&["xsel", "--input", "--clipboard"][..])
        );
        assert_eq!(copies_with(false, &|_| false), None);
    }
}
