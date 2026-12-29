//! What goes in the command log. On its own, as the log is the whole process's.

use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use poorgit_git::{
    MergeVariant,
    command_log::{self, Logged},
    test_support::{git, isolate, open_repo},
};
use pretty_assertions::assert_eq;

#[test]
fn logs_what_changes_something_and_not_what_only_reads() -> Result<()> {
    isolate();
    let logged = Arc::new(Mutex::new(Vec::new()));
    command_log::set({
        let logged = logged.clone();
        move |entry| {
            if let Logged::Command(command) = entry {
                logged.lock().expect("no test panicked").push(command);
            }
        }
    });
    let take = || std::mem::take(&mut *logged.lock().expect("no test panicked"));

    let dir = tempfile::tempdir()?;
    let commit = |name: &str| -> Result<()> {
        std::fs::write(dir.path().join(name), name)?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-q", "-m", name])?;
        Ok(())
    };
    git(dir.path(), &["init", "-q", "-b", "main"])?;
    commit("base")?;
    git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
    commit("theirs")?;
    git(dir.path(), &["checkout", "-q", "main"])?;
    commit("ours")?;
    let repo = open_repo(dir.path())?;

    repo.merge_losses("topic")?;
    assert_eq!(take(), [""; 0], "what a merge would lose");
    repo.merge_command("topic", MergeVariant::Regular, "")?
        .run()?;
    let merged = take();
    assert_eq!(merged.len(), 1, "{merged:?}");

    std::fs::write(dir.path().join("base"), "changed")?;
    let base = repo.status(50)?.pop().context("nothing changed")?;
    repo.stage_files(std::slice::from_ref(&base))?;
    assert_eq!(take(), ["git add --update -- base"]);
    Ok(())
}
