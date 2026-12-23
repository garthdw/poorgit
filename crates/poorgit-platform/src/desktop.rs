//! Opening files and links in their default programs, and the clipboard.

use anyhow::{Result, anyhow};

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

/// The clipboard tools lazygit's clipboard library tries away from macOS, in its order; the
/// first, Wayland's, only under Wayland.
const CLIPBOARD_TOOLS: [&[&str]; 4] = [
    &["wl-copy"],
    &["xclip", "-in", "-selection", "clipboard"],
    &["xsel", "--input", "--clipboard"],
    &["termux-clipboard-set"],
];

/// The tool, with its arguments, that copies its stdin to the clipboard.
pub fn clipboard_tool() -> Result<&'static [&'static str]> {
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
