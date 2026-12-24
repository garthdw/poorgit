//! Opening files and links in their default programs, and the clipboard.

use std::io::Write as _;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, anyhow, ensure};

/// Opens `{{filename}}` in its default program, as lazygit does.
pub const OPEN_FILE: &str = if cfg!(target_os = "macos") {
    "open -- {{filename}}"
} else {
    "xdg-open {{filename}} >/dev/null"
};

/// Opens `{{link}}` in its default program, as lazygit does.
pub const OPEN_LINK: &str = if cfg!(target_os = "macos") {
    "open {{link}}"
} else {
    "xdg-open {{link}} >/dev/null"
};

/// The clipboard tools lazygit's clipboard library tries away from macOS, in its order.
const CLIPBOARD_TOOLS: [&[&str]; 4] = [
    &["wl-copy"],
    &["xclip", "-in", "-selection", "clipboard"],
    &["xsel", "--input", "--clipboard"],
    &["termux-clipboard-set"],
];

/// Copies `text` to the clipboard.
pub fn copy(text: &str) -> Result<()> {
    let (program, args) = clipboard_tool()?
        .split_first()
        .context("no clipboard tool")?;
    let mut command = crate::command(program);
    command.args(args);
    copy_with(command, text)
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

/// The tool, with its arguments, that copies its stdin to the clipboard.
fn clipboard_tool() -> Result<&'static [&'static str]> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty());
    pick_clipboard_tool(wayland, |program| crate::on_path(program).is_some()).ok_or_else(|| {
        anyhow!(
            "No clipboard utilities available. Please install xsel, xclip, wl-clipboard or \
             Termux:API add-on for termux-clipboard-get/set."
        )
    })
}

/// `pbcopy` on macOS, else the first of [`CLIPBOARD_TOOLS`] that is `installed`, Wayland's only if
/// `wayland`.
fn pick_clipboard_tool(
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

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn picks_the_clipboard_tool_as_lazygit_does() {
        if cfg!(target_os = "macos") {
            assert_eq!(pick_clipboard_tool(false, |_| false), Some(&["pbcopy"][..]));
            return;
        }
        let all = |_: &str| true;
        assert_eq!(pick_clipboard_tool(true, all), Some(&["wl-copy"][..]));
        assert_eq!(
            pick_clipboard_tool(false, all),
            Some(&["xclip", "-in", "-selection", "clipboard"][..]),
            "Wayland's only under Wayland"
        );
        assert_eq!(
            pick_clipboard_tool(false, |tool| tool == "xsel"),
            Some(&["xsel", "--input", "--clipboard"][..])
        );
        assert_eq!(pick_clipboard_tool(false, |_| false), None);
    }
}
