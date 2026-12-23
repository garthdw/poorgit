use std::ffi::OsString;
use std::process::Command;

use anyhow::Result;
use pretty_assertions::assert_eq;

#[test]
fn a_build_that_isnt_a_release_says_so() -> Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_poorgit"))
        .arg("--version")
        .output()?;
    assert!(output.status.success());
    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()?;
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("poorgit dev-{}", String::from_utf8(commit.stdout)?)
    );
    Ok(())
}

fn joined(option: &str, dir: &OsString) -> OsString {
    let mut arg = OsString::from(option);
    arg.push("=");
    arg.push(dir);
    arg
}

#[test]
fn reads_the_config_in_the_directory_given() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config_path = dir.path().join("config.yml");
    // A config that can't be parsed stops poorgit before it takes the terminal.
    std::fs::write(&config_path, "gui: [")?;
    let expected = format!("reading {}", config_path.display());
    let spellings: [fn(OsString) -> Vec<OsString>; 6] = [
        |dir| vec!["--use-config-dir".into(), dir],
        |dir| vec![joined("--use-config-dir", &dir)],
        |dir| vec!["-ucd".into(), dir],
        |dir| vec![joined("-ucd", &dir)],
        |dir| vec!["-ucd".into(), dir, "repo".into()],
        |dir| vec!["repo".into(), "-ucd".into(), dir],
    ];
    for args in spellings {
        let output = Command::new(env!("CARGO_BIN_EXE_poorgit"))
            .args(args(dir.path().into()))
            .output()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success());
        assert!(stderr.contains(&expected), "{stderr}");
    }
    Ok(())
}

#[test]
fn refuses_arguments_it_cannot_place() -> Result<()> {
    for args in [
        &["--use-config-dir"][..],
        &["--use-config-dir="],
        &["-ucd", ""],
        &["--screen-mode"],
        &["-sm=huge"],
        &["one", "two"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_poorgit"))
            .args(args)
            .output()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success());
        assert!(
            stderr.contains(
                "usage: poorgit [--version | [--use-config-dir <dir>] \
                 [--screen-mode normal|half|full] [path]]"
            ),
            "{args:?}: {stderr}"
        );
    }
    Ok(())
}
