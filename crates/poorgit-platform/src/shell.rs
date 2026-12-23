//! Running commands in a shell, and quoting for it.

use std::process::Command;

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

/// `script` run by `sh`, as git runs the programs it is configured with.
pub fn sh_command(script: &str) -> Command {
    let mut shell = crate::command("sh");
    shell.arg("-c").arg(script);
    shell
}

/// Quotes `value` for the user's shell, as lazygit's `Quote` does.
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
        assert_eq!(quote(r#"a "b" $c `d` \e"#), r#""a \"b\" \$c \`d\` \\e""#);
    }

    #[test]
    fn quotes_for_sh() {
        assert_eq!(quote_for_sh("/a b/it's"), r"'/a b/it'\''s'");
    }
}
