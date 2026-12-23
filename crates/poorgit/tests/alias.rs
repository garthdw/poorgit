use std::io::Read as _;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use poorgit_git::test_support::{ISOLATED, git};
use poorgit_platform::pty::{CommandBuilder, Pty};

/// git runs an alias in a linked worktree with `GIT_DIR` set, which the git that poorgit runs in
/// other repositories isn't to take for theirs.
#[test]
fn shows_a_nested_repository_when_run_by_git() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let main = dir.path().join("main");
    git(dir.path(), &["init", "-q", "main"])?;
    git(&main, &["commit", "-q", "--allow-empty", "-m", "base"])?;
    git(&main, &["worktree", "add", "-q", "../linked"])?;
    let linked = dir.path().join("linked");
    git(&linked, &["init", "-q", "-b", "inner-branch", "nested"])?;

    let mut command = CommandBuilder::new("git");
    let alias = format!("alias.ui=!'{}'", env!("CARGO_BIN_EXE_poorgit"));
    command.args(["-c", &alias, "ui"]);
    command.cwd(&linked);
    command.env("HOME", dir.path());
    command.env("XDG_CONFIG_HOME", dir.path());
    command.env("TERM", "xterm-256color");
    for (name, value) in ISOLATED {
        command.env(name, value);
    }
    let mut pty = Pty::spawn(command, 40, 150)?;
    let process_group = pty.process_group();
    let (sender, received) = mpsc::channel();
    std::thread::spawn(move || {
        let mut screen = Vec::new();
        let mut buffer = [0; 4096];
        while let Ok(read @ 1..) = pty.read(&mut buffer) {
            screen.extend(buffer.iter().take(read));
            if sender
                .send(String::from_utf8_lossy(&screen).into_owned())
                .is_err()
            {
                break;
            }
        }
    });
    let started = Instant::now();
    let mut screen = String::new();
    while !screen.contains("inner-branch") && started.elapsed() < Duration::from_secs(10) {
        if let Ok(shown) = received.recv_timeout(Duration::from_millis(100)) {
            screen = shown;
        }
    }
    process_group.hang_up();
    assert!(screen.contains("inner-branch"), "{screen:?}");
    Ok(())
}
