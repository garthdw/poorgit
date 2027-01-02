use pretty_assertions::assert_eq;

#[cfg(feature = "reviews")]
use super::reviews::{FakeForge, hosted_remote, reviewable};
use super::*;

#[tokio::test]
async fn reads_as_far_as_asked_before_the_render_has_started() -> Result<()> {
    let lines = "line\n".repeat(500);
    let dir = repo_with_file("one\n", &lines)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    session.send(Command::Render {
        slot: 0,
        id: 0,
        request: DiffRequest {
            path: "file1".into(),
            paths: ["file1".into()].into(),
            source: Source::Side(DiffSide::Unstaged),
            renderer: None,
            columns: 80,
            rows: 20,
            settings: DiffSettings::default(),
            in_order: false,
            generated: GeneratedFiles::Show,
            version: None,
        },
        rows_wanted: 10,
    });
    session.send(Command::ReadRender {
        slot: 0,
        rows: usize::MAX,
    });
    loop {
        if let Event::Rendered { update, .. } = next(&mut events).await?
            && update.map_err(anyhow::Error::msg)?.done
        {
            return Ok(());
        }
    }
}

#[tokio::test]
async fn renders_diffs_probes_renderers_and_finds_agents() -> Result<()> {
    let dir = repo_with_file("1\n2\n3\n4\n5\n", "1\n2\nthree\n4\n5\n")?;
    let settings = Settings {
        #[cfg(feature = "agents")]
        agents: vec![config::AgentCommand {
            name: "custom".into(),
            command: "cat".into(),
        }],
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;

    let settings = DiffSettings {
        context: 1,
        ..DiffSettings::default()
    };
    session.send(Command::SetDiffSettings(settings));
    let request = DiffRequest {
        path: "file1".into(),
        paths: ["file1".into()].into(),
        source: Source::Side(DiffSide::Unstaged),
        renderer: None,
        columns: 80,
        rows: 20,
        settings,
        in_order: false,
        generated: GeneratedFiles::Show,
        version: None,
    };
    session.send(Command::Render {
        slot: 0,
        id: 0,
        request: request.clone(),
        rows_wanted: usize::MAX,
    });
    loop {
        if let Event::Rendered {
            slot: 0,
            request: of,
            update,
            ..
        } = next(&mut events).await?
            && of == request
        {
            let update = update.map_err(anyhow::Error::msg)?;
            if update.done {
                break;
            }
        }
    }
    session.send(Command::StopRender(0));

    session.send(Command::ProbeRenderer(0));
    assert!(matches!(
        next(&mut events).await?,
        Event::RendererProbed {
            renderer: 0,
            speaks: false,
        }
    ));

    #[cfg(feature = "agents")]
    {
        let on = DiffSelection::Changes(vec![(
            PaneFile {
                path: "file1".into(),
                previous_path: None,
                side: DiffSide::Unstaged,
            },
            poorgit_diff::FileLines {
                path: "file1".into(),
                changes: vec![ChangeLine {
                    line: 3,
                    deleted: false,
                }],
                context: Vec::new(),
            },
        )]);
        session.send(Command::Agent(crate::AgentCommand::WriteComment {
            on,
            text: "note".into(),
        }));
        let comment = match next(&mut events).await? {
            Event::Agent(crate::AgentEvent::CommentWritten(Ok(comment))) => comment,
            event => anyhow::bail!("expected CommentWritten, got {event:?}"),
        };
        assert_eq!(comment.text, "note");

        session.send(Command::Agent(crate::AgentCommand::FindAgents));
        assert!(matches!(
            next(&mut events).await?,
            Event::Agent(crate::AgentEvent::AgentsFound(found))
                if found.in_repository.iter().any(|agent| agent.name == "custom")
        ));
    }
    Ok(())
}

/// A request for git's own diff of `path` in `source`, 40 columns wide.
fn plain_diff(source: Source, path: &str) -> DiffRequest {
    DiffRequest {
        path: path.into(),
        paths: [path.into()].into(),
        source,
        renderer: None,
        columns: 40,
        rows: 20,
        settings: DiffSettings::default(),
        in_order: false,
        generated: GeneratedFiles::Show,
        version: None,
    }
}

/// Each row of the diff that `request` asks for, and how many lines it takes on screen.
async fn rendered(
    session: &Session,
    events: &mut UnboundedReceiver<Event>,
    request: DiffRequest,
) -> Result<Vec<(String, usize)>> {
    session.send(Command::Render {
        slot: 0,
        id: 0,
        request: request.clone(),
        rows_wanted: usize::MAX,
    });
    let mut rows = Vec::new();
    loop {
        if let Event::Rendered {
            request: of,
            update,
            ..
        } = next(events).await?
            && of == request
        {
            let update = update.map_err(anyhow::Error::msg)?;
            rows.extend(
                update
                    .rows
                    .iter()
                    .map(|row| (row.text.clone(), row.height())),
            );
            if update.done {
                return Ok(rows);
            }
        }
    }
}

#[tokio::test]
async fn renders_a_directorys_untracked_files_with_its_changes() -> Result<()> {
    let dir = repo_with_commits(1)?;
    std::fs::create_dir(dir.path().join("dir"))?;
    std::fs::write(dir.path().join("dir/new"), "untracked line\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let request = plain_diff(Source::Side(DiffSide::Unstaged), "dir");
    let rows = rendered(&session, &mut events, request).await?;
    assert!(
        rows.iter()
            .any(|(text, _)| text.contains("+untracked line")),
        "{rows:?}"
    );
    Ok(())
}

#[tokio::test]
async fn draws_the_commits_graph_beside_logs() -> Result<()> {
    let dir = repo_with_commits(1)?;
    git(dir.path(), &["checkout", "-q", "-b", "side"])?;
    git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "side"])?;
    git(dir.path(), &["checkout", "-q", "main"])?;
    git(
        dir.path(),
        &["merge", "-q", "--no-ff", "-m", "merge", "side"],
    )?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let log = Source::Log {
        branch: "main".into(),
        header: None,
    };
    for source in [log, Source::AllBranchesLog(None)] {
        let rows = rendered(&session, &mut events, plain_diff(source, "")).await?;
        let graph: Vec<&str> = rows
            .iter()
            .filter_map(|(text, _)| text.split_once("commit ").map(|(graph, _)| graph))
            .filter(|graph| !graph.ends_with("    "))
            .collect();
        assert_eq!(graph, ["◎─╮ ", "│ ○ ", "○─╯ "], "{rows:?}");
        assert!(
            rows.iter()
                .any(|(text, _)| text.trim_end() == "│ │     merge")
        );
    }
    Ok(())
}

#[tokio::test]
async fn wraps_a_branchs_log_whether_or_not_diffs_wrap() -> Result<()> {
    let long = "word ".repeat(50);
    let dir = repo_with_file("one\n", &long)?;
    git(dir.path(), &["commit", "-q", "--allow-empty", "-m", &long])?;
    let settings = Settings {
        wrap_diffs: false,
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
    let log = Source::Log {
        branch: "main".into(),
        header: None,
    };
    let all_branches = Source::AllBranchesLog(Some("git log --all --format='%s and more'".into()));
    let unstaged = Source::Side(DiffSide::Unstaged);
    for (source, path, wraps) in [
        (log, "", true),
        (all_branches, "", true),
        (unstaged, "file1", false),
    ] {
        let request = plain_diff(source, path);
        let rows = rendered(&session, &mut events, request).await?;
        let wrapped = rows.iter().any(|(_, height)| *height > 1);
        assert_eq!(wrapped, wraps, "{rows:?}");
    }
    Ok(())
}

#[tokio::test]
async fn refreshes_for_another_rename_threshold_alone() -> Result<()> {
    let dir = repo_with_file("one\n", "two\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let settings = DiffSettings {
        context: 1,
        ignore_whitespace: true,
        ..DiffSettings::default()
    };
    session.send(Command::SetDiffSettings(settings));
    session.send(Command::FindCommit("HEAD".into()));
    assert!(matches!(
        next(&mut events).await?,
        Event::CommitNamed { .. }
    ));
    session.send(Command::SetDiffSettings(DiffSettings {
        rename_threshold: 55,
        ..settings
    }));
    assert!(matches!(next(&mut events).await?, Event::Refreshed(Ok(_))));
    Ok(())
}

#[tokio::test]
async fn renders_with_the_context_the_request_asks_for() -> Result<()> {
    let before: String = (1..=9).map(|line| format!("{line}\n")).collect();
    let dir = repo_with_file(&before, &before.replace("5\n", "five\n"))?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let request = DiffRequest {
        settings: DiffSettings {
            context: 1,
            ..DiffSettings::default()
        },
        ..plain_diff(Source::Side(DiffSide::Unstaged), "file1")
    };
    let rows = rendered(&session, &mut events, request).await?;
    assert!(
        rows.iter()
            .any(|(text, _)| text.starts_with("@@ -4,3 +4,3 @@")),
        "{rows:?}"
    );
    Ok(())
}

/// The files of the diff rendered next, in its order.
async fn next_diff(events: &mut UnboundedReceiver<Event>) -> Result<Vec<String>> {
    let mut text = String::new();
    loop {
        if let Event::Rendered { update, .. } = next(events).await? {
            let update = update.map_err(anyhow::Error::msg)?;
            text.extend(update.rows.iter().map(|row| format!("{}\n", row.text)));
            if update.done {
                let files = text.lines().filter_map(|line| line.strip_prefix("+++ b/"));
                return Ok(files.map(str::to_owned).collect());
            }
        }
    }
}

#[tokio::test]
async fn renders_files_in_order_once_it_is_known() -> Result<()> {
    let dir = repo_with_commits(1)?;
    for name in ["a", "b", "c"] {
        std::fs::write(dir.path().join(name), "new\n")?;
    }
    git(dir.path(), &["add", "."])?;
    git(dir.path(), &["commit", "-qm", "files"])?;
    let head = open_repo(dir.path())?.head_hash()?;
    let parent = git(dir.path(), &["rev-parse", "HEAD~"])?.trim().to_owned();
    for name in ["a", "b", "c"] {
        std::fs::write(dir.path().join(name), "changed\n")?;
    }
    let open_ordered = |delay: &str| {
        let mut settings = quiet();
        settings.git.diff_renderers = vec![config::DiffRenderer {
            file_order_command: format!(
                r#"{delay} echo '{{"files": [{{"path": "c"}}, {{"path": "a"}}]}}'"#
            ),
            ..config::DiffRenderer::default()
        }];
        open(dir.path(), settings, FetchTimes::default())
    };
    let render = |source, in_order| Command::Render {
        slot: 0,
        id: 7,
        request: DiffRequest {
            path: BString::default(),
            paths: [].into(),
            source,
            renderer: None,
            columns: 80,
            rows: 20,
            settings: DiffSettings::default(),
            in_order,
            generated: GeneratedFiles::Show,
            version: None,
        },
        rows_wanted: usize::MAX,
    };
    let commit = Source::CommitFile {
        hash: head,
        parent: Some(parent),
    };

    let (session, mut events) = open_ordered("")?;
    session.send(render(commit.clone(), true));
    assert_eq!(next_diff(&mut events).await?, ["c", "a", "b"]);
    session.send(render(commit.clone(), false));
    assert_eq!(next_diff(&mut events).await?, ["a", "b", "c"]);

    let unstaged = Source::Side(DiffSide::Unstaged);
    session.send(render(unstaged.clone(), true));
    assert_eq!(
        next_diff(&mut events).await?,
        ["a", "b", "c"],
        "not asked for"
    );
    session.send(Command::OrderUncommittedFiles);
    while !matches!(
        next(&mut events).await?,
        Event::UncommittedFilesOrdered(Ok(_))
    ) {}
    session.send(render(unstaged, true));
    assert_eq!(next_diff(&mut events).await?, ["c", "a", "b"]);

    let (session, mut events) = open_ordered("sleep 1;")?;
    session.send(render(commit.clone(), true));
    assert_eq!(next_diff(&mut events).await?, ["a", "b", "c"], "goes ahead");
    assert!(matches!(
        next(&mut events).await?,
        Event::OrderReady { slot: 0, id: 7 }
    ));
    session.send(render(commit.clone(), true));
    assert_eq!(next_diff(&mut events).await?, ["c", "a", "b"]);

    let (session, mut events) = open_ordered("echo broken >&2; exit 1;")?;
    session.send(render(commit, true));
    assert!(matches!(
        next(&mut events).await?,
        Event::RenderNotice(error) if error == "The fileOrderCommand failed: broken"
    ));
    assert_eq!(next_diff(&mut events).await?, ["a", "b", "c"]);
    Ok(())
}

#[tokio::test]
async fn leaves_generated_files_out_of_a_diff_between_commits() -> Result<()> {
    let dir = repo_with_commits(1)?;
    std::fs::create_dir(dir.path().join("made"))?;
    for name in ["a.rs", "made/b\u{1b}c", "Cargo.lock"] {
        std::fs::write(dir.path().join(name), "new line\n")?;
    }
    std::fs::write(
        dir.path().join(".gitattributes"),
        "made/** linguist-generated\n",
    )?;
    git(dir.path(), &["add", "."])?;
    git(dir.path(), &["commit", "-qm", "files"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let last = open_repo(dir.path())?.head_hash()?;
    let parent = git(dir.path(), &["rev-parse", "HEAD~"])?.trim().to_owned();
    let whole = |parent| Source::CommitRange {
        first: last.clone(),
        parent,
        last: last.clone(),
    };
    let file = Source::CommitFile {
        hash: last.clone(),
        parent: Some(parent.clone()),
    };
    for hides_generated in [false, true] {
        session.send(Command::CountLines(CountedDiff {
            range: (Some(parent.clone()), last.clone()),
            ignore_whitespace: false,
            rename_threshold: 50,
            hides_generated,
        }));
        let Event::LinesCounted { result, .. } = next(&mut events).await? else {
            anyhow::bail!("the lines weren't counted");
        };
        let counts = result.map_err(anyhow::Error::msg)?;
        assert!(counts.contains_key(b"a.rs".as_bstr()));
        assert_eq!(
            counts.contains_key(b"Cargo.lock".as_bstr()),
            !hides_generated
        );
    }
    let mut diff = async |source, paths: &[&str], hides: bool| -> Result<String> {
        session.send(Command::Render {
            slot: 0,
            id: 0,
            request: DiffRequest {
                path: BString::default(),
                paths: paths.iter().map(|path| (*path).into()).collect(),
                source,
                renderer: None,
                columns: 80,
                rows: 20,
                settings: DiffSettings::default(),
                in_order: false,
                generated: if hides {
                    GeneratedFiles::Hide {
                        hint: "press x".to_owned(),
                    }
                } else {
                    GeneratedFiles::Show
                },
                version: None,
            },
            rows_wanted: usize::MAX,
        });
        let mut rows = Vec::new();
        loop {
            if let Event::Rendered { update, .. } = next(&mut events).await? {
                let update = update.map_err(anyhow::Error::msg)?;
                rows.truncate(update.from);
                rows.extend(update.rows.into_iter().map(|row| row.text));
                if update.done {
                    return Ok(rows.join("\n"));
                }
            }
        }
    };

    for parent in [Some(parent), None] {
        let text = diff(whole(parent), &[], true).await?;
        assert!(
            text.starts_with(
                "Generated files not shown (press x):\n  Cargo.lock  +1 -0\n  made/b\u{fffd}c  +1 -0\n"
            ),
            "{text}"
        );
        assert!(text.contains(" a.rs "), "the stat: {text}");
        assert!(text.contains("+++ b/a.rs"), "{text}");
        assert!(!text.contains("+++ b/Cargo.lock"), "{text}");
        assert!(!text.contains("+++ b/made"), "{text}");
    }
    let text = diff(file.clone(), &["Cargo.lock"], true).await?;
    assert_eq!(
        text.trim_end(),
        "Generated files not shown (press x):\n  Cargo.lock  +1 -0"
    );
    let text = diff(file.clone(), &["Cargo.lock"], false).await?;
    assert!(text.contains("+new line"), "{text}");
    let text = diff(file, &["a.rs"], true).await?;
    assert!(text.starts_with("diff --git"), "{text}");
    Ok(())
}

#[tokio::test]
async fn reports_capabilities_and_enforces_runtime_switches() -> Result<()> {
    let dir = repo_with_file("1\n", "2\n")?;
    let disabled = config::Features {
        pull_requests: false,
        reviews: false,
        agents: false,
        consumers: false,
    };
    let settings = Settings {
        features: disabled,
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
    assert_eq!(session.capabilities(), Capabilities::default());

    #[cfg(feature = "reviews")]
    {
        session.send(Command::Review(crate::ReviewCommand::LoadReviews));
        assert!(matches!(
            next(&mut events).await?,
            Event::Review(crate::ReviewEvent::ReviewsLoaded(Err(error))) if error.contains("disabled")
        ));
    }
    #[cfg(feature = "consumers")]
    {
        let request = ConsumersRequest {
            renderer: 0,
            entity: "e".into(),
            path: "file1".into(),
            depth: 1,
        };
        session.send(Command::FindConsumers(request.clone()));
        assert!(matches!(
            next(&mut events).await?,
            Event::ConsumersFound {
                request: got,
                report: Err(error),
            } if got == request && error.contains("disabled")
        ));
    }
    #[cfg(feature = "agents")]
    {
        session.send(Command::Agent(crate::AgentCommand::WriteComment {
            on: DiffSelection::Changes(Vec::new()),
            text: "hi".into(),
        }));
        assert!(matches!(
            next(&mut events).await?,
            Event::Agent(crate::AgentEvent::CommentWritten(Err(error))) if error.contains("disabled")
        ));
    }
    let _ = &mut events;
    Ok(())
}

#[cfg(feature = "reviews")]
#[tokio::test]
async fn refuses_every_review_command_with_reviews_off() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let settings = Settings {
        features: config::Features {
            reviews: false,
            ..config::Features::default()
        },
        forges: Forges::new(vec![Arc::new(FakeForge::default())]),
        ..quiet()
    };
    let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
    let repo = hosted_remote("origin", "git@github.com:me/repo.git")?.repo;
    let pull_request = Box::new(reviewable(repo.clone()));
    let commits = crate::reviews::Commits {
        remote: "origin".into(),
        base: "main".into(),
        head: head(&dir)?,
    };
    use crate::{ReviewCommand as Rc, ReviewEvent as Re};
    let commands = [
        Rc::LoadReviews,
        Rc::FindBaseRemotes,
        Rc::FetchReviewCommits {
            commits: commits.clone(),
            base_tip: None,
        },
        Rc::LoadReviewConflicts(commits.clone()),
        Rc::LoadReviewThreads(pull_request.clone()),
        Rc::DeleteComment {
            pull_request: pull_request.clone(),
            id: "C_1".into(),
        },
        Rc::LoadMerges(pull_request.clone()),
        Rc::LoadStackLink {
            pull_request: pull_request.clone(),
            likely_below: vec![],
        },
        Rc::Submit(Box::new(ReviewRequest {
            pull_request: (*pull_request).clone(),
            change: poorgit_hosting::pull_request::ReviewChange::ChangeBase("main".into()),
        })),
        Rc::LoadReviewFiles {
            range: (Some(commits.base.clone()), commits.head.clone()),
        },
        Rc::FindReviewStart {
            id: pull_request.id.clone(),
            merge_base: commits.head.clone(),
            commits: commits.clone(),
            since: commits.head.clone(),
        },
        Rc::LoadViewedFiles(pull_request.clone()),
        Rc::LoadImage {
            repo: repo.clone(),
            url: "https://a.dev/cat".into(),
        },
        Rc::LoadVideo {
            repo,
            url: "https://a.dev/clip".into(),
        },
        Rc::MarkViewed {
            pull_request,
            // Enough not to wait for more.
            paths: ["a", "b", "c", "d", "e"].map(String::from).into(),
            viewed: true,
        },
    ];
    for command in commands {
        let command = Command::Review(command);
        session.send(command.clone());
        let refusal = match next(&mut events).await? {
            Event::Review(
                Re::ReviewsLoaded(Err(error))
                | Re::BaseRemotesFound(Err(error))
                | Re::CommentDeleted {
                    result: Err(error), ..
                }
                | Re::ReviewCommitsFetched {
                    fetched: Err(error),
                    ..
                }
                | Re::ReviewConflictsLoaded {
                    files: Err(error), ..
                }
                | Re::ReviewThreadsLoaded {
                    threads: Err(error),
                    ..
                }
                | Re::MergesLoaded {
                    merges: Err(error), ..
                }
                | Re::StackLinkLoaded {
                    link: Err(error), ..
                }
                | Re::Reviewed {
                    result: Err(error), ..
                }
                | Re::ReviewFilesLoaded {
                    files: Err(error), ..
                }
                | Re::ReviewStartFound {
                    start: Err(error), ..
                }
                | Re::ViewedFilesLoaded {
                    viewed: Err(error), ..
                }
                | Re::ImageLoaded {
                    image: Err(error), ..
                }
                | Re::VideoLoaded {
                    video: Err(error), ..
                }
                | Re::MarkedViewed {
                    result: Err(error), ..
                },
            ) => error,
            event => anyhow::bail!("{event:?} answers {command:?}"),
        };
        assert_eq!(refusal, "Reviews are disabled", "{command:?}");
    }
    Ok(())
}

#[tokio::test]
async fn send_works_from_a_thread_without_a_tokio_runtime() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let sent = std::thread::spawn(move || {
        session.send(Command::Refresh);
        session
    })
    .join()
    .map_err(|_| anyhow::anyhow!("thread panicked while calling Session::send"))?;
    assert!(matches!(next(&mut events).await?, Event::Refreshed(Ok(_))));
    drop(sent);
    Ok(())
}

#[tokio::test]
async fn dropping_the_session_stops_a_paused_render() -> Result<()> {
    let old: String = (1..=500).map(|line| format!("{line}\n")).collect();
    let new: String = (1..=500).map(|line| format!("line {line}\n")).collect();
    let dir = repo_with_file(&old, &new)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    session.send(Command::Render {
        slot: 0,
        id: 0,
        request: DiffRequest {
            path: "file1".into(),
            paths: ["file1".into()].into(),
            source: Source::Side(DiffSide::Unstaged),
            renderer: None,
            columns: 80,
            rows: 20,
            settings: DiffSettings::default(),
            in_order: false,
            generated: GeneratedFiles::Show,
            version: None,
        },
        rows_wanted: 1,
    });
    match next(&mut events).await? {
        Event::Rendered {
            update: Ok(update), ..
        } => assert!(!update.done, "the render should wait for more rows"),
        event => anyhow::bail!("{event:?} rather than a render"),
    }

    let diffs = Arc::downgrade(&session.shared.diffs);
    drop(session);

    let deadline = Instant::now() + Duration::from_secs(10);
    while diffs.strong_count() > 0 {
        anyhow::ensure!(
            Instant::now() < deadline,
            "the paused render kept itself going"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}
