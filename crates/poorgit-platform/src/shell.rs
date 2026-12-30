//! Running commands in a shell, and quoting for it.

use std::fs::File;
use std::io::{Read as _, Seek as _};
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result};

/// The shell poorgit runs commands in, as lazygit picks it.
pub fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "bash".to_owned())
}

/// `command` run by the user's shell.
pub fn shell_command(command: &str) -> Command {
    let mut shell = crate::command(user_shell());
    shell.arg("-c").arg(command);
    shell
}

/// Runs `command` in the user's shell, as lazygit does, and waits for it. It has the terminal, or
/// if `printed` is given, prints there, which says why it failed.
pub fn run(command: &str, printed: Option<File>) -> Result<()> {
    run_command(shell_command(command), command, printed)
}

/// Runs `command` and waits for it. It has the terminal, or if `printed` is given, prints there,
/// which says why it failed.
pub fn run_command(
    mut command: Command,
    description: &str,
    mut printed: Option<File>,
) -> Result<()> {
    if let Some(printed) = &printed {
        command
            .stdin(Stdio::null())
            .stdout(printed.try_clone()?)
            .stderr(printed.try_clone()?);
    }
    let status = command
        .status()
        .with_context(|| format!("couldn't run {description}"))?;
    if status.success() {
        return Ok(());
    }
    let mut output = Vec::new();
    if let Some(printed) = &mut printed {
        printed.rewind()?;
        printed.read_to_end(&mut output)?;
    }
    match String::from_utf8_lossy(&output).trim() {
        "" => anyhow::bail!("{description} failed: {status}"),
        output => anyhow::bail!("{output}"),
    }
}

/// `script` run by `sh`, as git runs the programs it is configured with.
pub fn sh_command(script: &str) -> Command {
    let mut shell = crate::command("sh");
    shell.arg("-c").arg(script);
    shell
}

/// Quotes `value` for `shell` in double quotes, escaping `` ` `` only for shells that expand it.
pub fn quote_for(shell: &str, value: &str) -> String {
    let is_fish = std::path::Path::new(shell)
        .file_name()
        .is_some_and(|name| name == "fish");
    let mut quoted = String::from("\"");
    for character in value.chars() {
        if matches!(character, '\\' | '"' | '$') || (!is_fish && character == '`') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// Quotes `value` for the user's shell, as lazygit's `Quote` does.
pub fn quote(value: &str) -> String {
    quote_for(&user_shell(), value)
}

/// Quotes `value` for the `sh` that git runs the programs it is configured with in.
pub fn quote_for_sh(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn quotes_as_lazygit_does() {
        assert_eq!(
            quote_for("bash", r#"a "b" $c `d` \e"#),
            r#""a \"b\" \$c \`d\` \\e""#
        );
        assert_eq!(
            quote_for("/opt/homebrew/bin/fish", r#"a "b" $c `d` \e"#),
            r#""a \"b\" \$c `d` \\e""#
        );
    }

    #[test]
    fn quotes_for_sh() {
        assert_eq!(quote_for_sh("/a b/it's"), r"'/a b/it'\''s'");
    }

    #[test]
    fn says_what_a_command_that_fails_printed() -> Result<()> {
        run("true", Some(tempfile::tempfile()?))?;
        let failure = |command| -> Result<String> {
            let result = run(command, Some(tempfile::tempfile()?));
            Ok(result.err().context("it succeeded")?.to_string())
        };
        assert_eq!(
            failure("echo no such editor >&2; exit 3")?,
            "no such editor"
        );
        assert_eq!(failure("exit 3")?, "exit 3 failed: exit status: 3");
        Ok(())
    }
}
