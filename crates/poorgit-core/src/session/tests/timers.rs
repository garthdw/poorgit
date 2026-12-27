use pretty_assertions::assert_eq;

use super::*;

#[tokio::test]
async fn refreshes_with_the_repositorys_state() -> Result<()> {
    let dir = repo_with_commits(2)?;
    git(dir.path(), &["branch", "topic"])?;
    std::fs::write(dir.path().join("new"), "new")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Refresh);
    let snapshot = refreshed(&mut events).await?;

    assert_eq!(snapshot.head, Head::Branch("main".into()));
    let branches: Vec<_> = snapshot.branches.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(branches, ["main", "topic"]);
    let files: Vec<_> = snapshot.files.iter().map(|f| f.path.to_string()).collect();
    assert_eq!(files, ["new"]);
    assert_eq!(snapshot.commits.commits.len(), 2);
    Ok(())
}

#[tokio::test]
async fn bisects_down_to_a_commit_past_those_read_otherwise() -> Result<()> {
    let dir = repo_with_commits(1000)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let mut take = async |op: BisectOp| -> Result<Box<Snapshot>> {
        session.send(Command::Change(Change::Bisect(op.clone())));
        match made(&mut events).await? {
            Event::Bisected {
                op: done,
                result: Ok(_),
            } if done == op => {}
            event => anyhow::bail!("{event:?}"),
        }
        refreshed(&mut events).await
    };
    let start = BisectOp::Start {
        revision: "refs/heads/main".into(),
        term: DefaultBisectTerm::Bad,
    };
    let started = take(start).await?;
    assert_eq!(started.commit_limit, Some(COMMIT_LIMIT));

    let old = Repo::open(dir.path())?.commit_named("main~999")?;
    let mark = BisectOp::Mark {
        revision: old,
        term: "good".into(),
    };
    let searching = take(mark).await?;
    let bisect = searching.bisect.context("no bisect")?;
    let current = bisect.commit_to_look_at().context("none to test")?;
    let commits = &searching.commits.commits;
    let place = commits.iter().position(|commit| commit.hash == current);
    assert!(place.is_some_and(|place| place > COMMIT_LIMIT), "{place:?}");
    assert!(commits[0].off_head && commits.len() < 1000);

    let reset = take(BisectOp::Reset).await?;
    assert_eq!(reset.bisect, None);
    assert_eq!(reset.commits.commits.len(), COMMIT_LIMIT);
    assert_eq!(reset.head, Head::Branch("main".into()));
    Ok(())
}

#[tokio::test]
async fn reads_the_first_commits_until_asked_for_all() -> Result<()> {
    let dir = repo_with_commits(COMMIT_LIMIT + 1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Refresh);
    let limited = refreshed(&mut events).await?;
    assert_eq!(limited.commits.commits.len(), COMMIT_LIMIT);
    assert_eq!(limited.commit_limit, Some(COMMIT_LIMIT));

    session.send(Command::LoadAllCommits);
    let all = refreshed(&mut events).await?;
    assert_eq!(all.commits.commits.len(), COMMIT_LIMIT + 1);
    assert_eq!(all.commit_limit, None);

    session.send(Command::Refresh);
    let still_all = refreshed(&mut events).await?;
    assert_eq!(still_all.commits.commits.len(), COMMIT_LIMIT + 1);
    Ok(())
}

#[tokio::test]
async fn lists_the_commits_of_every_branch_once_asked() -> Result<()> {
    let dir = repo_with_commits(1)?;
    git(dir.path(), &["checkout", "-q", "--orphan", "other"])?;
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "other"],
    )?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    session.send(Command::Refresh);
    assert_eq!(refreshed(&mut events).await?.commits.commits.len(), 1);

    session.send(Command::SetLog(config::Log {
        show_whole_graph: true,
        ..config::Log::default()
    }));
    let whole = refreshed(&mut events).await?.commits.commits;
    let off_head: Vec<bool> = whole.iter().map(|commit| commit.off_head).collect();
    assert_eq!(off_head.len(), 2);
    assert!(off_head.contains(&true) && off_head.contains(&false));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn refreshes_at_the_interval() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let started = Instant::now();
    let (_session, mut events) = open(dir.path(), auto_refreshing(), FetchTimes::default())?;
    refreshed(&mut events).await?;
    assert_eq!(started.elapsed(), Duration::from_secs(10));
    refreshed(&mut events).await?;
    assert_eq!(started.elapsed(), Duration::from_secs(20));
    Ok(())
}

/// The files of the first refresh whose files are as `is_expected` says.
async fn files_once(
    events: &mut UnboundedReceiver<Event>,
    is_expected: impl Fn(&[File]) -> bool,
) -> Result<Vec<File>> {
    loop {
        let files = refreshed(events).await?.files;
        if is_expected(&files) {
            return Ok(files);
        }
    }
}

/// Settings that refresh on their own only when something changes.
fn watching() -> Settings {
    Settings {
        refresher: config::Refresher {
            refresh_interval: 0,
            ..config::Refresher::default()
        },
        watches: true,
        ..auto_refreshing()
    }
}

#[tokio::test]
async fn refreshes_as_soon_as_something_changes() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), watching(), FetchTimes::default())?;
    session.send(Command::Refresh);
    refreshed(&mut events).await?;
    // The one that comes once the watch is in place.
    refreshed(&mut events).await?;

    std::fs::write(dir.path().join("new"), "new")?;
    files_once(&mut events, |files| files.iter().any(File::is_untracked)).await?;
    git(dir.path(), &["add", "new"])?;
    files_once(&mut events, |files| files.iter().any(|f| !f.is_untracked())).await?;
    git(dir.path(), &["branch", "topic"])?;
    while refreshed(&mut events).await?.branches.len() < 2 {}
    Ok(())
}

/// A diff with untracked files reads a copy of the index, so a refresh for that would draw the
/// diff again, and so on for good.
#[tokio::test]
async fn refreshes_for_no_copy_of_the_index() -> Result<()> {
    let dir = repo_with_file("one\n", "two\n")?;
    let (session, mut events) = open(dir.path(), watching(), FetchTimes::default())?;
    session.send(Command::Refresh);
    refreshed(&mut events).await?;
    refreshed(&mut events).await?;
    let quiet = Duration::from_secs(1);
    while tokio::time::timeout(quiet, events.recv()).await.is_ok() {}

    let elsewhere = tempfile::tempdir()?;
    std::fs::copy(
        dir.path().join(".git/index"),
        elsewhere.path().join("index"),
    )?;

    let event = tokio::time::timeout(quiet, events.recv()).await;
    assert!(event.is_err(), "{event:?}");
    Ok(())
}

#[tokio::test]
async fn stages_resolved_conflicts_only_when_a_refresh_may_lock_the_index() -> Result<()> {
    let dir = repo_with_file("one\n", "one\n")?;
    let commit = |text: &str| -> Result<()> {
        std::fs::write(dir.path().join("file1"), text)?;
        git(dir.path(), &["commit", "-qam", text])?;
        Ok(())
    };
    git(dir.path(), &["switch", "-qc", "topic"])?;
    commit("topic\n")?;
    git(dir.path(), &["switch", "-q", "main"])?;
    commit("main\n")?;
    assert!(git(dir.path(), &["merge", "topic"]).is_err());
    std::fs::write(dir.path().join("file1"), "resolved\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.shared.refresh_with(Locks::Avoided);
    let files = refreshed(&mut events).await?.files;
    assert!(files[0].has_merge_conflicts(), "{files:?}");

    // The last joins the second, or the first if that hasn't started.
    {
        let _held = lock(&session.shared.repo);
        session.shared.refresh_with(Locks::Avoided);
        session.shared.refresh_with(Locks::Avoided);
        session.shared.refresh();
    }
    files_once(&mut events, |files| !files[0].has_merge_conflicts()).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn refreshes_only_when_asked_without_auto_refresh() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (_session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
    assert!(event.is_err(), "{event:?}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn stops_refreshing_once_closed() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), auto_refreshing(), FetchTimes::default())?;
    drop(session);
    let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
    assert!(matches!(event, Err(_) | Ok(None)), "{event:?}");
    Ok(())
}

#[tokio::test]
async fn fetches_at_once_then_refreshes() -> Result<()> {
    let (remote, dir) = behind_its_remote()?;
    let (_session, mut events) = open(dir.path(), auto_fetching(), FetchTimes::default())?;

    let event = next(&mut events).await?;
    assert!(matches!(event, Event::FetchedInBackground), "{event:?}");
    let snapshot = refreshed(&mut events).await?;

    let origin = snapshot
        .remotes
        .iter()
        .find(|remote| remote.name == "origin");
    let main = origin.and_then(|origin| origin.branches.iter().find(|b| b.name == "main"));
    let new = git(remote.path(), &["rev-parse", "main"])?;
    assert_eq!(main.map(|main| main.hash.as_str()), Some(new.trim()));
    Ok(())
}

#[tokio::test]
async fn forwards_main_branches_after_a_fetch() -> Result<()> {
    use config::AutoForwardBranches::{AllBranches, None, OnlyMainBranches};
    for (forwarding, forwarded) in [
        (None, &[][..]),
        (OnlyMainBranches, &["main"]),
        (AllBranches, &["main", "topic"]),
    ] {
        for in_background in [true, false] {
            let (_remote, dir) = behind_its_remote()?;
            git(
                dir.path(),
                &["branch", "-q", "--track", "topic", "origin/main"],
            )?;
            git(dir.path(), &["switch", "-q", "other"])?;
            let mut settings = auto_fetching();
            settings.git.auto_fetch = in_background;
            settings.git.auto_forward_branches = forwarding;
            let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
            if !in_background {
                session.send(Command::Change(Change::Sync(SyncOp::Fetch)));
            }

            let snapshot = loop {
                if let Event::Refreshed(snapshot) = next(&mut events).await? {
                    break snapshot.map_err(anyhow::Error::msg)?;
                }
            };

            let new = git(dir.path(), &["rev-parse", "origin/main"])?;
            for name in ["main", "topic", "other"] {
                let branch = snapshot.branches.iter().find(|branch| branch.name == name);
                let is_new = branch.map(|branch| branch.hash.as_str()) == Some(new.trim());
                let context = format!("{forwarding:?} {in_background} {name}");
                assert_eq!(is_new, forwarded.contains(&name), "{context}");
            }
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn waits_to_fetch_a_repository_fetched_within_the_interval() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let workdir = Repo::open(dir.path())?.workdir().to_owned();
    let fetched = FetchTimes::default();
    fetched.fetching(&workdir);
    let last = Instant::now();
    tokio::time::advance(Duration::from_secs(1)).await;
    let (_session, _events) = open(dir.path(), auto_fetching(), fetched.clone())?;
    let last_fetched = || fetched.last(&workdir);

    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(last_fetched(), Some(last));
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(last_fetched(), Some(last + Duration::from_secs(60)));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn fetches_a_repository_opened_again_an_interval_after_it_last_was() {
    let period = Duration::from_secs(60);
    let (repo, submodule) = (Path::new("repo"), Path::new("repo/submodule"));
    let fetched = FetchTimes::default();
    let started = Instant::now();
    assert_eq!(fetched.next(repo, period), started, "at once, at first");
    fetched.fetching(repo);

    tokio::time::advance(Duration::from_secs(20)).await;
    let now = Instant::now();
    assert_eq!(
        fetched.next(submodule, period),
        now,
        "at once, never fetched"
    );
    assert_eq!(fetched.next(repo, period), started + period);

    tokio::time::advance(Duration::from_secs(50)).await;
    let now = Instant::now();
    assert_eq!(
        fetched.next(repo, period),
        now,
        "at once, the interval is up"
    );
}

#[test]
fn quits_while_fetching_in_the_background() -> Result<()> {
    let dir = repo_with_commits(1)?;
    git(dir.path(), &["remote", "add", "origin", "."])?;
    let slow = "touch fetching; sleep 3;";
    git(dir.path(), &["config", "remote.origin.uploadpack", slow])?;
    let runtime = tokio::runtime::Runtime::new()?;
    let _session = runtime.block_on(async {
        let opened = open(dir.path(), auto_fetching(), FetchTimes::default())?;
        until_exists(&dir.path().join("fetching")).await?;
        anyhow::Ok(opened)
    })?;
    let quitting = std::time::Instant::now();
    drop(runtime);
    assert!(quitting.elapsed() < Duration::from_secs(2));
    Ok(())
}

#[tokio::test]
async fn stops_the_background_fetch_for_a_sync_but_not_for_another_change() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    hold_fetches(dir.path())?;
    let (session, mut events) = open(dir.path(), auto_fetching(), FetchTimes::default())?;
    let is_fetching = || session.shared.background_fetch.is_under_way();
    until_exists(&dir.path().join("fetching")).await?;

    session.send(create_tag("v1"));
    let tagged = made(&mut events).await?;
    assert!(!tagged.is_failure(), "{tagged:?}");
    assert!(is_fetching());

    session.send(Command::Change(Change::Sync(SyncOp::PushTag {
        remote: "origin".into(),
        tag: "v1".into(),
    })));
    let pushed = done(&mut events).await?;
    assert!(
        matches!(pushed, Event::Synced { result: Ok(()), .. }),
        "{pushed:?}"
    );
    assert!(!is_fetching(), "nothing let it finish");
    Ok(())
}
