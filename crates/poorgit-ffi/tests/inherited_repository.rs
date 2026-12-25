//! A repository opened by a process that git started for another one, as from a hook. The process
//! has to be this test's own, as the variables are.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use poorgit_ffi::{CoreSession, FfiCommand, FfiEvent, SessionListener};
use poorgit_git::test_support::{git, isolate};

struct Listener(std::sync::Mutex<std::sync::mpsc::Sender<FfiEvent>>);

impl SessionListener for Listener {
    fn on_event(&self, event: FfiEvent) {
        if let Ok(sender) = self.0.lock()
            && sender.send(event).is_err()
        {
            // The test has what it waited for.
        }
    }
}

#[test]
fn stages_in_the_repository_opened() -> Result<()> {
    isolate();
    let dir = tempfile::tempdir()?;
    let [opened, other] = ["opened", "other"].map(|name| dir.path().join(name));
    for repository in [&opened, &other] {
        std::fs::create_dir(repository)?;
        git(repository, &["init", "-q", "-b", "main"])?;
        std::fs::write(repository.join("file"), "new\n")?;
    }
    for (name, value) in [
        ("GIT_DIR", other.join(".git")),
        ("GIT_INDEX_FILE", other.join(".git/index")),
        ("GIT_WORK_TREE", other.clone()),
        ("XDG_CONFIG_HOME", dir.path().to_owned()),
    ] {
        // SAFETY: this is the process's only test, and has started no other thread.
        unsafe { std::env::set_var(name, value) };
    }
    let (sender, events) = channel();
    let listener = Box::new(Listener(sender.into()));
    let path = opened.to_string_lossy().into_owned();
    let session = CoreSession::open(path, None, true, listener)?;

    session.send(FfiCommand::StageAll);

    let staged = |repository| git(repository, &["diff", "--cached", "--name-only"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(FfiEvent::Failed { message, .. }) => bail!(message),
            Ok(_) if staged(&opened)? == "file\n" => break,
            Ok(_) => {}
            Err(error) => bail!("the file was never staged: {error}"),
        }
    }
    assert_eq!(staged(&other)?, "");
    Ok(())
}
