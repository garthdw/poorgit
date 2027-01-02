use pretty_assertions::assert_eq;

use super::*;

#[cfg(any(feature = "pull-requests", feature = "reviews"))]
#[derive(Default)]
pub(super) struct FakeForge {
    /// None while offline.
    pull_requests: Option<Vec<poorgit_hosting::pull_request::PullRequest>>,
    reviewable: Vec<poorgit_hosting::pull_request::Reviewable>,
    /// The merged pull request of each branch.
    merged: BTreeMap<String, u64>,
    /// The ids in each request for what pull requests build on.
    asked: Mutex<Vec<Vec<String>>>,
    threads: poorgit_hosting::pull_request::Threads,
    reviewed: Mutex<Vec<poorgit_hosting::pull_request::ReviewRequest>>,
    viewed: Mutex<BTreeMap<String, poorgit_hosting::pull_request::ViewedState>>,
    /// The files of each request to mark some, and whether as viewed.
    marked: Mutex<Vec<(Vec<String>, bool)>>,
    deleted: Mutex<Vec<String>>,
}

#[cfg(any(feature = "pull-requests", feature = "reviews"))]
impl poorgit_hosting::forge::Forge for FakeForge {
    fn provider(&self) -> poorgit_hosting::Provider {
        poorgit_hosting::Provider::GitHub
    }

    fn no_remotes(&self) -> &'static str {
        "no remotes"
    }

    fn is_signed_in(&self, host: &str) -> anyhow::Result<bool> {
        Ok(host != "signed-out.dev")
    }

    fn base_setting(&self) -> poorgit_hosting::forge::BaseSetting {
        poorgit_hosting::forge::BaseSetting {
            key: "fake-base",
            value: "chosen",
        }
    }

    fn pull_requests(
        &self,
        _repo: &poorgit_hosting::HostedRepo,
        _branches: &[String],
    ) -> Result<Vec<poorgit_hosting::pull_request::PullRequest>> {
        self.pull_requests.clone().context("offline")
    }

    fn reviewable(
        &self,
        _repo: &poorgit_hosting::HostedRepo,
    ) -> Result<Vec<poorgit_hosting::pull_request::Reviewable>> {
        Ok(self.reviewable.clone())
    }

    fn threads(
        &self,
        _pull_request: &poorgit_hosting::pull_request::Reviewable,
    ) -> Result<poorgit_hosting::pull_request::Threads> {
        Ok(self.threads.clone())
    }

    fn delete_pending_comment(
        &self,
        _pull_request: &poorgit_hosting::pull_request::Reviewable,
        id: &str,
    ) -> Result<()> {
        lock(&self.deleted).push(id.to_owned());
        Ok(())
    }

    fn review(&self, request: &poorgit_hosting::pull_request::ReviewRequest) -> Result<()> {
        lock(&self.reviewed).push(request.clone());
        Ok(())
    }

    fn merges(
        &self,
        _pull_request: &poorgit_hosting::pull_request::Reviewable,
    ) -> Result<poorgit_hosting::pull_request::MergeOffer> {
        Ok(poorgit_hosting::pull_request::MergeOffer::Ways(Vec::new()))
    }

    fn builds_on(
        &self,
        _repo: &poorgit_hosting::HostedRepo,
        ids: &[String],
    ) -> Result<Vec<poorgit_hosting::pull_request::BuildsOn>> {
        lock(&self.asked).push(ids.to_vec());
        let asked = self.reviewable.iter().filter(|it| ids.contains(&it.id));
        let builds_on = asked.map(|now| {
            let of_base = |it: &&poorgit_hosting::pull_request::Reviewable| {
                it.summary.head_ref_name == now.base_ref_name
            };
            poorgit_hosting::pull_request::BuildsOn {
                open: self.reviewable.iter().filter(of_base).cloned().collect(),
                merged: (self.merged.get(&now.base_ref_name)).map(|number| {
                    poorgit_hosting::pull_request::MergedBase {
                        number: *number,
                        into: "main".into(),
                    }
                }),
                pull_request: now.clone(),
            }
        });
        Ok(builds_on.collect())
    }

    fn viewed_files(
        &self,
        _pull_request: &poorgit_hosting::pull_request::Reviewable,
    ) -> Result<BTreeMap<String, poorgit_hosting::pull_request::ViewedState>> {
        Ok(lock(&self.viewed).clone())
    }

    fn mark_viewed(
        &self,
        _pull_request: &poorgit_hosting::pull_request::Reviewable,
        paths: &[String],
        viewed: bool,
    ) -> Result<()> {
        use poorgit_hosting::pull_request::ViewedState;
        let state = if viewed {
            ViewedState::Viewed
        } else {
            ViewedState::Unviewed
        };
        lock(&self.marked).push((paths.to_vec(), viewed));
        lock(&self.viewed).extend(paths.iter().map(|path| (path.clone(), state)));
        Ok(())
    }

    fn image(&self, _repo: &poorgit_hosting::HostedRepo, url: &str) -> Result<Vec<u8>> {
        Ok(url.into())
    }

    fn video(
        &self,
        _repo: &poorgit_hosting::HostedRepo,
        url: &str,
        directory: &Path,
    ) -> Result<PathBuf> {
        let path = directory.join("video.mp4");
        std::fs::write(&path, url)?;
        Ok(path)
    }

    fn line_url(
        &self,
        _pull_request: &poorgit_hosting::pull_request::PullRequest,
        _commits: &str,
        _path: &str,
        _line: Option<poorgit_hosting::pull_request::DiffLine>,
    ) -> String {
        String::new()
    }

    fn checks_url(&self, _pull_request: &poorgit_hosting::pull_request::PullRequest) -> String {
        String::new()
    }
}

#[cfg(feature = "reviews")]
pub(super) fn hosted_remote(name: &str, url: &str) -> Result<poorgit_hosting::forge::HostedRemote> {
    Ok(poorgit_hosting::forge::HostedRemote {
        name: name.into(),
        repo: poorgit_hosting::HostedRepo::of_remote(url, &std::collections::BTreeMap::new())?,
    })
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn finds_the_remotes_signed_in_to_for_pull_requests_to_go_into() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let work = "git@signed-out.dev:me/repo.git";
    git(dir.path(), &["remote", "add", "work", work])?;
    let settings = Settings {
        forges: Forges::new(vec![Arc::new(FakeForge::default())]),
        services: [("signed-out.dev".into(), "github:signed-out.dev".into())].into(),
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
    let find = Command::Review(crate::ReviewCommand::FindBaseRemotes);

    session.send(find.clone());
    let Event::Review(crate::ReviewEvent::BaseRemotesFound(found)) = next(&mut events).await?
    else {
        anyhow::bail!("something else happened");
    };
    assert_eq!(found, Err("no remotes".into()));

    let url = "git@github.com:me/repo.git";
    git(dir.path(), &["remote", "add", "origin", url])?;
    session.send(find);
    let Event::Review(crate::ReviewEvent::BaseRemotesFound(found)) = next(&mut events).await?
    else {
        anyhow::bail!("something else happened");
    };
    assert_eq!(found, Ok(vec![hosted_remote("origin", url)?]));
    Ok(())
}

#[cfg(feature = "pull-requests")]
#[tokio::test]
async fn fetches_and_caches_pull_requests_and_sets_the_base_remote() -> Result<()> {
    let dir = repo_with_commits(1)?;
    git(
        dir.path(),
        &["remote", "add", "origin", "git@github.com:me/repo.git"],
    )?;
    git(
        dir.path(),
        &["remote", "add", "other", "git@github.com:them/repo.git"],
    )?;
    let pr = PullRequest {
        head_ref_name: "topic".into(),
        head_owner: "me".into(),
        number: 7,
        title: "Topic".into(),
        state: poorgit_hosting::pull_request::State::Open,
        checks: None,
        url: "https://github.com/me/repo/pull/7".into(),
        provider: poorgit_hosting::Provider::GitHub,
    };
    let forge = Arc::new(FakeForge {
        pull_requests: Some(vec![pr.clone()]),
        ..FakeForge::default()
    });
    let cache = tempfile::tempdir()?;
    let settings = Settings {
        forges: Forges::new(vec![forge]),
        pull_request_cache: Some(Cache::at(cache.path().join("prs.json"))),
        ..quiet()
    };
    git(dir.path(), &["config", "branch.main.remote", "origin"])?;
    git(
        dir.path(),
        &["config", "branch.main.merge", "refs/heads/topic"],
    )?;
    let (session, mut events) = open(dir.path(), settings.clone(), FetchTimes::default())?;

    session.send(Command::Refresh);
    refreshed(&mut events).await?;
    assert!(matches!(
        next(&mut events).await?,
        Event::BaseRemoteNeeded(remotes) if remotes.len() == 2
    ));

    session.send(Command::Change(Change::SetBaseRemote("origin".into())));
    assert!(matches!(
        made(&mut events).await?,
        Event::BaseRemoteSet(Ok(()))
    ));
    let marked = open_repo(dir.path())?.remotes().with_setting("fake-base")?;
    assert_eq!(marked.as_deref(), Some("origin"));

    let found: PullRequests = [("main".into(), pr)].into_iter().collect();
    refreshed(&mut events).await?;
    assert!(matches!(
        next(&mut events).await?,
        Event::PullRequestsFound(Ok(told)) if told == found
    ));

    let offline = Settings {
        forges: Forges::new(vec![Arc::new(FakeForge {
            pull_requests: None,
            ..FakeForge::default()
        })]),
        ..settings
    };
    let (session, mut events) = open(dir.path(), offline, FetchTimes::default())?;
    session.send(Command::Refresh);
    refreshed(&mut events).await?;
    assert!(matches!(
        next(&mut events).await?,
        Event::PullRequestsFound(Ok(cached)) if cached == found
    ));
    assert!(matches!(
        next(&mut events).await?,
        Event::PullRequestsFound(Err(error)) if error.contains("offline")
    ));
    Ok(())
}

#[cfg(feature = "pull-requests")]
#[tokio::test]
async fn fetches_pull_requests_after_a_background_fetch_only_if_it_succeeds() -> Result<()> {
    let remote = repo_with_commits(1)?;
    let dir = repo_with_commits(1)?;
    let config = |name: &str, value: &str| git(dir.path(), &["config", name, value]);
    git(
        dir.path(),
        &["remote", "add", "origin", "git@github.com:me/repo.git"],
    )?;
    config("branch.main.remote", "origin")?;
    config("branch.main.merge", "refs/heads/main")?;
    config("ssh.variant", "simple")?;
    config("core.sshCommand", "false")?;
    let settings = Settings {
        forges: Forges::new(vec![Arc::new(FakeForge::default())]),
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
    let is_offline = |event: &Event| match event {
        Event::PullRequestsFound(Err(error)) => error.contains("offline"),
        _ => false,
    };
    session.send(Command::Refresh);
    refreshed(&mut events).await?;
    let event = next(&mut events).await?;
    assert!(is_offline(&event), "{event:?}");

    session.shared.fetch_in_background();
    refreshed(&mut events).await?;
    let event = tokio::time::timeout(Duration::from_secs(1), events.recv()).await;
    assert!(event.is_err(), "{event:?}");

    // The comment sign drops the host and command that git adds.
    let connect = format!("git-upload-pack '{}' #", remote.path().display());
    config("core.sshCommand", &connect)?;
    session.shared.fetch_in_background();
    let event = next(&mut events).await?;
    assert!(matches!(event, Event::FetchedInBackground), "{event:?}");
    refreshed(&mut events).await?;
    git(dir.path(), &["rev-parse", "origin/main"])?;
    let event = next(&mut events).await?;
    assert!(is_offline(&event), "{event:?}");
    Ok(())
}

#[cfg(feature = "reviews")]
pub(super) fn reviewable(repo: poorgit_hosting::HostedRepo) -> Reviewable {
    Reviewable {
        repo,
        id: "PR_1".into(),
        summary: PullRequest {
            head_ref_name: "topic".into(),
            head_owner: "me".into(),
            number: 7,
            title: "Topic".into(),
            state: poorgit_hosting::pull_request::State::Open,
            checks: None,
            url: "https://github.com/me/repo/pull/7".into(),
            provider: poorgit_hosting::Provider::GitHub,
        },
        author: "me".into(),
        body: String::new(),
        base_ref_name: "main".into(),
        based_on: None,
        stack: None,
        base: "base".into(),
        base_tip: "tip".into(),
        head: "head".into(),
        conflicts: Some(false),
        auto_merge: false,
        pending: 1,
        reviewed: None,
    }
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn links_a_stack_as_its_pull_requests_are_now() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let origin = hosted_remote("origin", "git@github.com:me/repo.git")?;
    let pull_request = |number: u64, head: &str, base: &str| {
        let mut it = reviewable(origin.repo.clone());
        it.id = format!("PR_{number}");
        it.summary.number = number;
        it.summary.head_ref_name = head.into();
        it.summary.head_owner = "me".into();
        it.base_ref_name = base.into();
        it
    };
    let mut merged = pull_request(10, "ten", "two");
    merged.summary.state = poorgit_hosting::pull_request::State::Merged;
    let forge = FakeForge {
        reviewable: vec![
            merged,
            pull_request(1, "one", "release"),
            pull_request(2, "two", "one"),
            pull_request(3, "three", "two"),
            pull_request(4, "four", "done"),
            pull_request(5, "five", "four"),
            pull_request(6, "both", "main"),
            pull_request(7, "both", "release"),
            pull_request(8, "eight", "both"),
        ],
        merged: BTreeMap::from([("done".into(), 9)]),
        ..FakeForge::default()
    };
    let forge = Arc::new(forge);
    let (session, mut events) = open_with_forge(dir.path(), &forge)?;
    for (number, likely_below, expected, requests) in [
        (3, vec![2, 1], Ok(("release", vec![1, 2, 3])), 1),
        // #2 went into the branch of #1 since it was listed.
        (3, vec![2], Ok(("release", vec![1, 2, 3])), 2),
        (3, vec![], Ok(("release", vec![1, 2, 3])), 3),
        // It went into the branches of others when it was listed, one of them merged since.
        (3, vec![10, 5], Ok(("release", vec![1, 2, 3])), 3),
        (
            5,
            vec![4],
            Err(
                "#4 goes into done, the branch of #9, which is merged already. Change its \
                 base to main first",
            ),
            1,
        ),
        (
            8,
            vec![6],
            Err(
                "#8 goes into both, the branch of both #6 and #7, so it isn't clear which one \
                 to stack it on",
            ),
            1,
        ),
        (10, vec![], Err("#10 is already merged"), 1),
    ] {
        // As it was when it was listed, before it went into another branch.
        let listed = pull_request(number, "old", "main");
        session.send(Command::Review(crate::ReviewCommand::LoadStackLink {
            pull_request: Box::new(listed),
            likely_below: (likely_below.iter())
                .map(|number| format!("PR_{number}"))
                .collect(),
        }));
        let Event::Review(crate::ReviewEvent::StackLinkLoaded { link, .. }) =
            next(&mut events).await?
        else {
            anyhow::bail!("no link of #{number}");
        };
        let link = link.map(|link| (link.base.clone(), link.numbers()));
        let expected = expected.map(|(base, numbers)| (base.to_owned(), numbers));
        assert_eq!(link, expected.map_err(ToOwned::to_owned));
        let asked = std::mem::take(&mut *lock(&forge.asked));
        assert_eq!(asked.len(), requests, "#{number} asked for {asked:?}");
    }
    Ok(())
}

#[cfg(feature = "reviews")]
fn open_with_forge(
    dir: &Path,
    forge: &Arc<FakeForge>,
) -> Result<(Session, UnboundedReceiver<Event>)> {
    let settings = Settings {
        forges: Forges::new(vec![forge.clone()]),
        ..quiet()
    };
    open(dir, settings, FetchTimes::default())
}

#[cfg(feature = "reviews")]
fn mark(path: &str, viewed: bool) -> Result<Command> {
    let repo = hosted_remote("origin", "git@github.com:me/repo.git")?.repo;
    Ok(Command::Review(crate::ReviewCommand::MarkViewed {
        pull_request: Box::new(reviewable(repo)),
        paths: vec![path.into()],
        viewed,
    }))
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn sends_marks_on_viewed_files_together() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let forge = Arc::default();
    let (session, mut events) = open_with_forge(dir.path(), &forge)?;
    session.send(mark("a", true)?);
    session.send(mark("a", false)?);
    for path in ["b", "c", "d", "e"] {
        session.send(mark(path, true)?);
    }
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(crate::ReviewEvent::MarkedViewed {
            marks: 6,
            result: Ok(()),
            ..
        })
    ));
    let viewed = ["b", "c", "d", "e"].map(String::from).into();
    assert_eq!(
        *lock(&forge.marked),
        [(viewed, true), (vec!["a".into()], false)]
    );

    session.send(mark("f", true)?);
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(crate::ReviewEvent::MarkedViewed {
            marks: 1,
            result: Ok(()),
            ..
        })
    ));
    Ok(())
}

#[cfg(feature = "reviews")]
#[test]
fn sends_the_marks_that_wait_before_quitting() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let forge = Arc::default();
    let (session, _events) = runtime.block_on(async { open_with_forge(dir.path(), &forge) })?;
    session.send(mark("a", true)?);
    session.send(mark("b", true)?);
    session.finish_viewed_marks();
    let both = (vec!["a".into(), "b".into()], true);
    assert_eq!(lock(&forge.marked).as_slice(), std::slice::from_ref(&both));

    session.send(mark("c", true)?);
    // For its thread to have started, as quitting starts no more.
    std::thread::sleep(Duration::from_millis(100));
    drop(session);
    drop(runtime);
    assert_eq!(*lock(&forge.marked), [both, (vec!["c".into()], true)]);
    Ok(())
}

#[cfg(feature = "reviews")]
#[test]
fn reports_viewed_marks_while_finishing_on_quit() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let forge = Arc::default();
    let (session, _events) = runtime.block_on(async { open_with_forge(dir.path(), &forge) })?;
    let mut updates = Vec::new();
    session.finish(|items| updates.push(items.to_vec()));
    assert!(updates.is_empty());

    session.send(mark("a", true)?);
    session.finish(|items| updates.push(items.to_vec()));
    assert_eq!(updates, [vec!["saving viewed files".to_owned()]]);
    assert_eq!(
        *lock(&forge.marked),
        [(vec!["a".into()], true)],
        "marks are sent before finish returns"
    );
    Ok(())
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn loads_reviews_threads_and_sends_and_deletes_review_comments() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let url = "git@github.com:me/repo.git";
    let origin = hosted_remote("origin", url)?;
    let pr = reviewable(origin.repo.clone());
    let threads = Threads {
        head: "head".into(),
        threads: Vec::new(),
        remarks: Vec::new(),
    };
    let forge = Arc::new(FakeForge {
        pull_requests: Some(Vec::new()),
        reviewable: vec![pr.clone()],
        threads: threads.clone(),
        ..FakeForge::default()
    });
    let settings = Settings {
        forges: Forges::new(vec![forge.clone()]),
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;

    use crate::{ReviewCommand as Rc, ReviewEvent as Re};
    session.send(Command::Review(Rc::LoadReviews));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::ReviewsLoaded(Ok(Fetched::NoRemotes)))
    ));

    git(dir.path(), &["remote", "add", "origin", url])?;
    session.send(Command::Review(Rc::LoadReviews));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::ReviewsLoaded(Ok(Fetched::Found(loaded))))
            if loaded.remote == "origin" && loaded.pull_requests == [pr.clone()]
    ));

    session.send(Command::Review(Rc::LoadReviewThreads(Box::new(pr.clone()))));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::ReviewThreadsLoaded { id, threads: Ok(loaded) })
            if id == "PR_1" && loaded == threads
    ));

    let request = ReviewRequest {
        pull_request: pr.clone(),
        change: poorgit_hosting::pull_request::ReviewChange::Submit {
            verdict: poorgit_hosting::pull_request::Verdict::Approve,
            summary: "LGTM".into(),
        },
    };
    session.send(Command::Review(Rc::Submit(Box::new(request.clone()))));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::Reviewed { request: sent, result: Ok(()) }) if *sent == request
    ));
    assert_eq!(*lock(&forge.reviewed), [request]);

    session.send(Command::Review(Rc::LoadMerges(Box::new(pr.clone()))));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::MergesLoaded { pull_request, merges: Ok(MergeOffer::Ways(_)) })
            if *pull_request == pr
    ));

    session.send(Command::Review(Rc::MarkViewed {
        pull_request: Box::new(pr.clone()),
        paths: vec!["file1".into()],
        viewed: true,
    }));
    // Sends the mark first, not to lack it.
    session.send(Command::Review(Rc::LoadViewedFiles(Box::new(pr.clone()))));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::MarkedViewed { id, marks: 1, result: Ok(()) }) if id == "PR_1"
    ));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::ViewedFilesLoaded { id, viewed: Ok(viewed) })
            if id == "PR_1" && viewed == BTreeMap::from([("file1".into(), ViewedState::Viewed)])
    ));

    session.send(Command::Review(Rc::LoadImage {
        repo: pr.repo.clone(),
        url: "https://a.dev/cat".into(),
    }));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::ImageLoaded { url, image: Ok(image) })
            if url == "https://a.dev/cat" && image == url.as_bytes()
    ));

    session.send(Command::Review(Rc::LoadVideo {
        repo: pr.repo.clone(),
        url: "https://a.dev/clip".into(),
    }));
    let Event::Review(Re::VideoLoaded {
        video: Ok(video), ..
    }) = next(&mut events).await?
    else {
        anyhow::bail!("expected the video to be loaded");
    };
    assert_eq!(std::fs::read(&video)?, b"https://a.dev/clip");

    session.send(Command::Review(Rc::DeleteComment {
        pull_request: Box::new(pr),
        id: "C_1".into(),
    }));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(Re::CommentDeleted { id, result: Ok(()) }) if id == "PR_1"
    ));
    assert_eq!(*lock(&forge.deleted), ["C_1"]);
    Ok(())
}

#[tokio::test]
async fn orders_files_by_a_renderer() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let order = |command: &str| {
        let mut settings = quiet();
        settings.git.diff_renderers = vec![config::DiffRenderer {
            file_order_command: command.into(),
            ..config::DiffRenderer::default()
        }];
        open(dir.path(), settings, FetchTimes::default())
    };
    let empty_tree = open_repo(dir.path())?.empty_tree();
    let (session, mut events) = order(r#"echo '{"files": [{"path": "'{{ from }}..{{ to }}'"}]}'"#)?;
    for (from, start) in [(Some("a".to_owned()), "a"), (None, &empty_tree)] {
        session.send(Command::OrderFiles {
            from: from.clone(),
            to: "b".into(),
        });
        let range = format!("{start}..b");
        assert!(matches!(
            next(&mut events).await?,
            Event::FilesOrdered { from: of, to, paths: Ok(paths) }
                if of == from && to == "b" && paths == [range]
        ));
    }
    let (session, mut events) = order("")?;
    session.send(Command::OrderFiles {
        from: None,
        to: "b".into(),
    });
    assert!(matches!(
        next(&mut events).await?,
        Event::FilesOrdered { paths: Err(error), .. }
            if error == "No diff renderer has a fileOrderCommand"
    ));
    Ok(())
}

#[tokio::test]
async fn orders_uncommitted_files_against_head_or_nothing() -> Result<()> {
    let committed = repo_with_commits(1)?;
    let head = open_repo(committed.path())?.head_hash()?;
    let unborn = repo_with_commits(0)?;
    let empty_tree = open_repo(unborn.path())?.empty_tree();
    for (dir, start) in [(&committed, head), (&unborn, empty_tree)] {
        let mut settings = quiet();
        settings.git.diff_renderers = vec![config::DiffRenderer {
            file_order_command:
                r#"echo '{"files": [{"path": "'{{ from }}{% if to %}..{% endif %}'"}]}'"#.into(),
            ..config::DiffRenderer::default()
        }];
        let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
        session.send(Command::OrderUncommittedFiles);
        assert!(matches!(
            next(&mut events).await?,
            Event::UncommittedFilesOrdered(Ok(paths)) if paths == [start]
        ));
    }
    Ok(())
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn shows_the_pull_requests_cached_until_they_are_loaded() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let url = "git@github.com:me/repo.git";
    git(dir.path(), &["remote", "add", "origin", url])?;
    let cache = tempfile::tempdir()?;
    let settings = |title: &str| -> Result<Settings> {
        let mut pull_request = reviewable(hosted_remote("origin", url)?.repo);
        pull_request.summary.title = title.into();
        Ok(Settings {
            forges: Forges::new(vec![Arc::new(FakeForge {
                reviewable: vec![pull_request],
                ..FakeForge::default()
            })]),
            review_cache: Some(Cache::at(cache.path().join("reviews.json"))),
            ..quiet()
        })
    };
    let title = |loaded: &crate::reviews::Loaded| loaded.pull_requests[0].summary.title.clone();
    let mut told = Vec::new();
    for (now, loads) in [("first", 1), ("second", 2), ("third", 1)] {
        if now == "third" {
            let elsewhere = "git@github.com:me/other.git";
            git(dir.path(), &["remote", "set-url", "origin", elsewhere])?;
        }
        let (session, mut events) = open(dir.path(), settings(now)?, FetchTimes::default())?;
        for _ in 0..loads {
            session.send(Command::Review(crate::ReviewCommand::LoadReviews));
            loop {
                match next(&mut events).await? {
                    Event::Review(crate::ReviewEvent::ReviewsCached(cached)) => {
                        told.push(("cached", title(&cached)))
                    }
                    Event::Review(crate::ReviewEvent::ReviewsLoaded(Ok(Fetched::Found(
                        loaded,
                    )))) => {
                        told.push(("loaded", title(&loaded)));
                        break;
                    }
                    event => anyhow::bail!("{event:?} answers a load"),
                }
            }
        }
    }
    let expected = [
        ("loaded", "first"),
        ("cached", "first"),
        ("loaded", "second"),
        ("loaded", "second"),
        ("loaded", "third"),
    ];
    assert_eq!(
        told,
        expected.map(|(how, title)| (how, title.to_owned())),
        "once a session, and only for the same repository"
    );
    Ok(())
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn fetches_a_pull_requests_commits_to_find_their_merge_base() -> Result<()> {
    let remote = repo_with_commits(1)?;
    let base = git(remote.path(), &["rev-parse", "main"])?
        .trim()
        .to_owned();
    let dir = tempfile::tempdir()?;
    let url = remote.path().to_string_lossy();
    git(dir.path(), &["clone", "-q", &url, "."])?;

    git(remote.path(), &["switch", "-q", "-c", "topic"])?;
    std::fs::write(remote.path().join("added"), "")?;
    git(remote.path(), &["add", "added"])?;
    git(remote.path(), &["commit", "-q", "-m", "pr commit"])?;
    let head = git(remote.path(), &["rev-parse", "topic"])?
        .trim()
        .to_owned();
    git(remote.path(), &["switch", "-q", "main"])?;
    git(
        remote.path(),
        &["commit", "-q", "--allow-empty", "-m", "main moved"],
    )?;
    let new_base = git(remote.path(), &["rev-parse", "main"])?
        .trim()
        .to_owned();

    let forge = Arc::new(FakeForge {
        pull_requests: Some(Vec::new()),
        ..FakeForge::default()
    });
    let settings = Settings {
        forges: Forges::new(vec![forge]),
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
    let commits = crate::reviews::Commits {
        remote: "origin".into(),
        base: new_base,
        head,
    };
    session.send(Command::Review(crate::ReviewCommand::FetchReviewCommits {
        commits: commits.clone(),
        base_tip: None,
    }));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(crate::ReviewEvent::ReviewCommitsFetched {
            commits: of,
            fetched: Ok(fetched),
        }) if of == commits
            && fetched.merge_base == base
            && fetched.history.iter().map(|it| it.hash.as_str()).eq([commits.head.as_str()])
    ));
    let range = (Some(base), commits.head);
    session.send(Command::Review(crate::ReviewCommand::LoadReviewFiles {
        range: range.clone(),
    }));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(crate::ReviewEvent::ReviewFilesLoaded { range: listed, files: Ok(files) })
            if listed == range && matches!(&files[..], [file] if file.path == "added" && file.short_status == *b"A ")
    ));
    Ok(())
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn finds_what_changed_in_a_pull_request_since_a_commit() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let commit = |files: &[&str], text: &str| -> Result<String> {
        for file in files {
            std::fs::write(dir.path().join(file), text)?;
        }
        git(dir.path(), &["add", "-A"])?;
        git(dir.path(), &["commit", "-q", "-m", text])?;
        Ok(git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned())
    };
    let base = commit(&["base"], "base\n")?;
    let first = commit(&["changed", "unchanged"], "one\n")?;
    let head = commit(&["changed"], "two\n")?;
    let settings = Settings {
        forges: Forges::new(vec![Arc::new(FakeForge::default())]),
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
    let commits = crate::reviews::Commits {
        remote: "origin".into(),
        base: base.clone(),
        head: head.clone(),
    };
    session.send(Command::Review(crate::ReviewCommand::FindReviewStart {
        id: "PR_1".into(),
        commits,
        merge_base: base,
        since: first.clone(),
    }));
    let start = match next(&mut events).await? {
        Event::Review(crate::ReviewEvent::ReviewStartFound {
            since,
            start: Ok(start),
            ..
        }) if since == first => start,
        event => anyhow::bail!("{event:?}"),
    };
    session.send(Command::Review(crate::ReviewCommand::LoadReviewFiles {
        range: (Some(start), head),
    }));
    assert!(matches!(
        next(&mut events).await?,
        Event::Review(crate::ReviewEvent::ReviewFilesLoaded { files: Ok(files), .. })
            if matches!(&files[..], [file] if file.path == "changed")
    ));
    Ok(())
}
