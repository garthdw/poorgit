//! A repository open in a frontend: it takes commands and answers with events.

#[cfg(any(feature = "pull-requests", feature = "reviews"))]
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

#[cfg(feature = "agents")]
use poorgit_agents::Agents;
use poorgit_config as config;
use poorgit_git::bstr::ByteSlice;
use poorgit_git::command_log::Logged;
use poorgit_git::{
    Commands, Credential, GitCommand, Head, Operation, OperationStep, Repo, Stopper,
};
#[cfg(any(feature = "pull-requests", feature = "reviews"))]
use poorgit_hosting::forge::Forges;
#[cfg(feature = "pull-requests")]
use poorgit_hosting::pull_request::{Cache, PullRequest};
use poorgit_renderer::speaks_osc1717;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior};

#[cfg(feature = "agents")]
use crate::agents;
use crate::background_fetch::{BackgroundFetch, FetchTimes};
use crate::bisect;
use crate::branches::{self, Checkout};
use crate::commits::{self, CommitOp};
use crate::protocol::{Change, Command, Event, OnEvent};
#[cfg(feature = "pull-requests")]
use crate::pull_requests;
use crate::queue::{Branches, Queue, Running};
use crate::rebase::{self, RebaseFailure, RebaseOp, Runner};
use crate::render::{DiffLook, DiffSettings, Diffs};
#[cfg(feature = "reviews")]
use crate::review::FetchedCommits;
#[cfg(feature = "reviews")]
use crate::reviews::{self, Reviews};
use crate::settings::{Capabilities, Settings};
use crate::staging;
use crate::stash;
use crate::submodules;
use crate::sync::{self, SyncFailure};
use crate::workflow::Workflow;
use crate::{COMMIT_LIMIT, Locks, Snapshot, error_text, lock, read_snapshot};

type Answer<T> = Mutex<Option<Sender<T>>>;

/// One repository open in a frontend. It refreshes and fetches in the background as its
/// settings say, on the tokio runtime it was opened on, until it is dropped.
pub struct Session {
    shared: Arc<Shared>,
    timers: Vec<JoinHandle<()>>,
    /// Where the answer to what a fetch, pull or push asked for goes.
    credential_answer: Arc<Answer<String>>,
    /// Where the outcome of a command run in the frontend's terminal goes.
    terminal_answer: Arc<Answer<Result<(), String>>>,
}

struct Shared {
    repo: Mutex<Repo>,
    commands: Commands,
    /// Behind an `Arc` for the many reads, which `SetDiffSettings`'s rare writes copy on.
    git: Mutex<Arc<config::Git>>,
    capabilities: Capabilities,
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    forges: Forges,
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    services: BTreeMap<String, String>,
    #[cfg(feature = "pull-requests")]
    pull_request_cache: Option<Cache<Vec<PullRequest>>>,
    /// Locked while the frontend is told of them, for it to learn of the latest last.
    #[cfg(feature = "pull-requests")]
    pull_requests: Mutex<pull_requests::Tracker>,
    /// Whether to fetch them after the next refresh, whatever it reads. Apart from
    /// `pull_requests`, as a frontend may send a command while it is told something.
    #[cfg(feature = "pull-requests")]
    pull_requests_wanted: AtomicBool,
    #[cfg(feature = "agents")]
    agents: Vec<config::AgentCommand>,
    sequence_editor: Option<PathBuf>,
    changes: Mutex<Queue>,
    background_fetch: BackgroundFetch,
    /// To read what is checked out as a change starts, and what else can't wait for a command to
    /// end, since `repo` is held across them.
    head_repo: Arc<Mutex<Repo>>,
    diffs: Arc<Diffs>,
    /// `None` with them off.
    #[cfg(feature = "reviews")]
    reviews: Option<Reviews>,
    on_event: Arc<OnEvent>,
    runtime: Handle,
    /// Whether a refresh reads only the first commits.
    limit_commits: AtomicBool,
    /// The refresh that is waiting to start, if any, which any refresh asked for meanwhile can join:
    /// timer ticks pile up while a command in the terminal holds the repository.
    queued_refresh: Mutex<Option<Locks>>,
    /// Told after each refresh.
    refreshed: Notify,
    /// Never locked while waiting for `repo`, which is held across commands.
    workflow: Mutex<Workflow>,
    /// The session's, weak for dropping it to drop the senders of answers that will never come.
    credential_answer: Weak<Answer<String>>,
    terminal_answer: Weak<Answer<Result<(), String>>>,
}

impl Session {
    /// Opens `repo`, telling `on_event` what happens, from whichever thread it happens on.
    pub fn open(
        repo: Repo,
        settings: Settings,
        fetched: FetchTimes,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        let Settings {
            git,
            refresher,
            watches,
            features,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services,
            #[cfg(feature = "pull-requests")]
            pull_request_cache,
            #[cfg(feature = "reviews")]
            review_cache,
            #[cfg(feature = "agents")]
            agents,
            background,
            tab_width,
            wrap_diffs,
            sequence_editor,
        } = settings;
        #[cfg(any(feature = "pull-requests", feature = "reviews"))]
        let has_forges = !forges.is_empty();
        #[cfg(not(any(feature = "pull-requests", feature = "reviews")))]
        let has_forges = false;
        let capabilities = Capabilities::resolve(features, has_forges);
        let watches = watches && git.auto_refresh;
        let refresh_every = (git.auto_refresh && refresher.refresh_interval > 0)
            .then(|| Duration::from_secs(refresher.refresh_interval));
        let fetch_every = (git.auto_fetch && refresher.fetch_interval > 0)
            .then(|| Duration::from_secs(refresher.fetch_interval));
        let commands = repo.commands();
        let workdir = repo.workdir().to_owned();
        let credential_answer = Arc::default();
        let terminal_answer = Arc::default();
        let head_repo = Arc::new(Mutex::new(repo.clone()));
        let on_event: Arc<OnEvent> = Arc::new(on_event);
        let diffs = Arc::new(Diffs::new(
            commands.clone(),
            head_repo.clone(),
            DiffLook {
                background,
                tab_width,
                wrap_diffs,
            },
            on_event.clone(),
        ));
        #[cfg(feature = "reviews")]
        let reviews = (capabilities.reviews)
            .then(|| Reviews::new(forges.clone(), services.clone(), review_cache));
        let shared = Arc::new(Shared {
            head_repo,
            repo: Mutex::new(repo),
            commands,
            git: Mutex::new(Arc::new(git)),
            capabilities,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services,
            #[cfg(feature = "pull-requests")]
            pull_request_cache,
            #[cfg(feature = "pull-requests")]
            pull_requests: Mutex::default(),
            #[cfg(feature = "pull-requests")]
            pull_requests_wanted: AtomicBool::new(false),
            #[cfg(feature = "agents")]
            agents,
            sequence_editor,
            changes: Mutex::default(),
            background_fetch: BackgroundFetch::default(),
            diffs,
            #[cfg(feature = "reviews")]
            reviews,
            on_event,
            runtime: Handle::current(),
            limit_commits: AtomicBool::new(true),
            queued_refresh: Mutex::default(),
            refreshed: Notify::new(),
            workflow: Mutex::default(),
            credential_answer: Arc::downgrade(&credential_answer),
            terminal_answer: Arc::downgrade(&terminal_answer),
        });
        let mut timers = Vec::new();
        if let Some(period) = refresh_every {
            let shared = shared.clone();
            timers.push(tokio::spawn(async move {
                let mut ticks = every(Instant::now() + period, period);
                loop {
                    ticks.tick().await;
                    shared.refresh();
                }
            }));
        }
        if watches {
            let shared = shared.clone();
            timers.push(tokio::spawn(async move {
                // Setting up the watch would compete with the first refresh, which the user awaits.
                shared.refreshed.notified().await;
                if let Err(error) = shared.refresh_on_changes().await {
                    let error = format!("Error watching the repository: {error:#}");
                    poorgit_git::command_log::log(Logged::Command(error));
                }
            }));
        }
        // As lazygit's `startBackgroundFetch`.
        if let Some(period) = fetch_every {
            let shared = shared.clone();
            timers.push(tokio::spawn(async move {
                let mut ticks = every(fetched.next(&workdir, period), period);
                loop {
                    ticks.tick().await;
                    fetched.fetching(&workdir);
                    shared.fetch_in_background();
                }
            }));
        }
        Self {
            shared,
            timers,
            credential_answer,
            terminal_answer,
        }
    }

    /// Which optional subsystems this session has enabled.
    pub fn capabilities(&self) -> Capabilities {
        self.shared.capabilities
    }

    pub fn send(&self, command: Command) {
        let Some(command) = self.unless_disabled(command) else {
            return;
        };
        match command {
            Command::Refresh => self.shared.refresh(),
            Command::RefreshAll => {
                #[cfg(feature = "pull-requests")]
                self.shared.wants_pull_requests();
                self.shared.refresh();
            }
            Command::LoadAllCommits => {
                self.shared.limit_commits.store(false, Ordering::Relaxed);
                self.shared.refresh();
            }
            Command::Change(change) => self.shared.enqueue(change),
            Command::Answer { question, change } => self.shared.answer(question, change),
            Command::Cancel(id) => self.shared.cancel(id),
            Command::DropWaiting => self.shared.update_queue(Queue::drop_waiting),
            Command::LoadBranchCommits { of, limit, reload } => {
                self.shared.spawn_detached(move |shared| {
                    let result = shared
                        .read_apart(|repo| branches::read_commits(repo, &shared.git(), &of, limit));
                    Event::BranchCommitsLoaded {
                        result: result.map_err(error_text),
                        of,
                        limit,
                        reload,
                    }
                });
            }
            Command::LoadFilteredCommits { filter, limit } => {
                self.shared.spawn_detached(move |shared| {
                    let result = shared.read_apart(|repo| {
                        crate::read_filtered_commits(repo, &shared.git(), &filter, limit)
                    });
                    Event::FilteredCommitsLoaded {
                        result: result.map_err(error_text),
                        filter,
                        limit,
                    }
                })
            }
            Command::FindBaseBranch(branch) => self.shared.run(move |shared, repo| {
                let reference = format!("refs/heads/{branch}");
                let result = repo.base_branch(&reference, &shared.git().main_branches);
                Event::BaseBranchFound {
                    result: result.map_err(error_text),
                    branch,
                }
            }),
            Command::PlanMoveCommits(branch) => self.shared.run(move |shared, repo| {
                let reference = format!("refs/heads/{branch}");
                let base_branch = repo.base_branch(&reference, &shared.git().main_branches);
                Event::MoveCommitsPlanned {
                    base_branch: base_branch.map_err(error_text),
                    branch,
                }
            }),
            Command::CheckMarkedBase(hash) => self.shared.run(move |_, repo| {
                let in_branch = repo.is_in_head(&hash).map_err(error_text);
                Event::MarkedBaseChecked {
                    in_branch: in_branch.map(|in_branch| in_branch == Some(true)),
                    hash,
                }
            }),
            Command::PlanMerge(branch) => self.shared.run(move |shared, repo| {
                let plan = rebase::plan_merge(repo, &shared.git(), &branch).map_err(error_text);
                Event::MergePlanned { branch, plan }
            }),
            Command::PlanRebase { branch, name } => self.shared.run(move |shared, repo| {
                let base_branch =
                    rebase::plan_rebase(repo, &shared.git(), &branch).map_err(error_text);
                Event::RebasePlanned {
                    branch,
                    name,
                    base_branch,
                }
            }),
            Command::FindUnstaged(stop) => self.shared.run(move |_, repo| {
                let result = repo.unstaged_files().map_err(error_text);
                Event::UnstagedFound { stop, result }
            }),
            Command::LoadConflicts(path) => self.shared.spawn(move |shared| {
                let result = std::fs::read(shared.workdir().join(&path))
                    .map(|content| String::from_utf8_lossy(&content).into_owned())
                    .map_err(|error| format!("couldn't read {path}: {error}"));
                Event::ConflictsLoaded { path, result }
            }),
            Command::AnswerCredential(credential) => answer(&self.credential_answer, credential),
            #[cfg(feature = "reviews")]
            Command::LoadReviews => self.shared.spawn_detached(|shared| {
                let loaded = (shared.reviews()).and_then(|reviews| {
                    let show = |cached| (shared.on_event)(Event::ReviewsCached(cached));
                    reviews.load(&shared.repo, &shared.head_repo, shared.workdir(), show)
                });
                Event::ReviewsLoaded(loaded.map_err(error_text))
            }),
            #[cfg(feature = "reviews")]
            Command::FetchReviewCommits { commits, base_tip } => {
                self.shared.spawn_detached(move |shared| {
                    let reviews::Commits { remote, base, head } = &commits;
                    let fetched = shared.reviews().and_then(|_| {
                        let merge_base = (shared.commands).fetch_merge_base(
                            remote,
                            base,
                            head,
                            base_tip.as_deref(),
                            |credential| shared.ask_for_credential(credential),
                        )?;
                        let history = shared.commands.commits_since(&merge_base, head)?;
                        Ok(FetchedCommits {
                            merge_base,
                            history,
                        })
                    });
                    Event::ReviewCommitsFetched {
                        commits,
                        fetched: fetched.map_err(error_text),
                    }
                });
            }
            #[cfg(feature = "reviews")]
            Command::LoadReviewConflicts(tips) => self.shared.spawn_detached(move |shared| {
                let reviews::Commits { remote, base, head } = &tips;
                let files = shared.reviews().and_then(|_| {
                    (shared.commands).fetch_conflicts(remote, base, head, |credential| {
                        shared.ask_for_credential(credential)
                    })
                });
                Event::ReviewConflictsLoaded {
                    tips,
                    files: files.map_err(error_text),
                }
            }),
            #[cfg(feature = "reviews")]
            Command::LoadReviewThreads(pull_request) => {
                self.shared.spawn_detached(move |shared| {
                    let threads = (shared.reviews())
                        .and_then(|reviews| reviews.threads(&pull_request))
                        .map_err(error_text);
                    let id = pull_request.id;
                    Event::ReviewThreadsLoaded { id, threads }
                });
            }
            #[cfg(feature = "reviews")]
            Command::DeleteComment { pull_request, id } => self.shared.spawn(move |shared| {
                let result = (shared.reviews())
                    .and_then(|reviews| reviews.delete_comment(&pull_request, &id))
                    .map_err(error_text);
                Event::CommentDeleted(result)
            }),
            #[cfg(feature = "reviews")]
            Command::LoadMerges(pull_request) => self.shared.spawn_detached(move |shared| {
                let merges = (shared.reviews())
                    .and_then(|reviews| reviews.merges(&pull_request))
                    .map_err(error_text);
                Event::MergesLoaded {
                    pull_request,
                    merges,
                }
            }),
            #[cfg(feature = "reviews")]
            Command::LoadStackLink(pull_request) => self.shared.spawn_detached(move |shared| {
                let link = (shared.reviews())
                    .and_then(|reviews| reviews.stack_link(&pull_request))
                    .map_err(error_text);
                Event::StackLinkLoaded { pull_request, link }
            }),
            #[cfg(feature = "reviews")]
            Command::Review(request) => self.shared.spawn(move |shared| {
                let result = (shared.reviews())
                    .and_then(|reviews| reviews.review(&request))
                    .map_err(error_text);
                Event::Reviewed { request, result }
            }),
            #[cfg(feature = "reviews")]
            Command::LoadReviewFiles { range } => self.shared.run(move |shared, repo| {
                let threshold = shared.git().rename_similarity_threshold;
                let (from, to) = &range;
                let files = (shared.reviews())
                    .and_then(|_| repo.changes_between(from.as_deref(), to, threshold))
                    .and_then(|changes| repo.mark_generated(to, changes))
                    .map(|changes| changes.files)
                    .map_err(error_text);
                Event::ReviewFilesLoaded { range, files }
            }),
            #[cfg(feature = "reviews")]
            Command::FindReviewStart {
                id,
                commits,
                merge_base,
                since,
            } => self.shared.spawn_detached(move |shared| {
                let find = || {
                    shared.reviews()?;
                    (shared.commands).fetch_since(&commits.remote, &since, |credential| {
                        shared.ask_for_credential(credential)
                    })?;
                    let repo = lock(&shared.head_repo).clone();
                    repo.diff_start(&commits.base, &merge_base, &since)
                };
                Event::ReviewStartFound {
                    start: find().map_err(error_text),
                    id,
                    commits,
                    since,
                }
            }),
            #[cfg(feature = "reviews")]
            Command::LoadViewedFiles(pull_request) => {
                self.shared.spawn_detached(move |shared| {
                    let viewed = (shared.reviews())
                        .and_then(|reviews| reviews.viewed_files(&pull_request))
                        .map_err(error_text);
                    let id = pull_request.id;
                    Event::ViewedFilesLoaded { id, viewed }
                });
            }
            #[cfg(feature = "reviews")]
            Command::LoadImage { repo, url } => {
                self.shared.spawn_detached(move |shared| {
                    let image = (shared.reviews())
                        .and_then(|reviews| reviews.image(&repo, &url))
                        .map_err(error_text);
                    Event::ImageLoaded { url, image }
                });
            }
            #[cfg(feature = "reviews")]
            Command::MarkViewed {
                pull_request,
                paths,
                viewed,
            } => self.shared.spawn(move |shared| {
                let result = (shared.reviews())
                    .and_then(|reviews| reviews.mark_viewed(&pull_request, &paths, viewed))
                    .map_err(error_text);
                let id = pull_request.id;
                Event::MarkedViewed { id, result }
            }),
            Command::SetDiffSettings(DiffSettings {
                context,
                ignore_whitespace,
                rename_threshold,
            }) => {
                let previous_threshold = {
                    let mut git = lock(&self.shared.git);
                    let git = Arc::make_mut(&mut git);
                    git.diff_context_size = context;
                    git.ignore_whitespace_in_diff_view = ignore_whitespace;
                    std::mem::replace(&mut git.rename_similarity_threshold, rename_threshold)
                };
                if previous_threshold != rename_threshold {
                    self.shared.refresh();
                }
            }
            Command::SetLog(log) => {
                Arc::make_mut(&mut lock(&self.shared.git)).log = log;
                self.shared.refresh();
            }
            Command::TerminalFinished(result) => answer(&self.terminal_answer, result),
            Command::LoadCommitMessage { id, hash } => self.shared.run(move |_, repo| {
                let result = repo.commit_message(&hash).map_err(error_text);
                Event::CommitMessageLoaded { id, hash, result }
            }),
            Command::OrderFiles { from, to } => self.shared.spawn_detached(move |shared| {
                let paths =
                    (shared.diffs).order_between(&shared.git(), &(from.clone(), to.clone()));
                Event::FilesOrdered { from, to, paths }
            }),
            Command::OrderUncommittedFiles => self.shared.spawn_detached(|shared| {
                let head = lock(&shared.repo).head_or_empty_tree();
                let paths =
                    head.and_then(|head| shared.diffs.order_uncommitted(&shared.git(), &head));
                Event::UncommittedFilesOrdered(paths.map_err(error_text))
            }),
            Command::FindCommit(name) => self.shared.run(move |_, repo| {
                let result = repo.commit_named(&name).map_err(error_text);
                Event::CommitNamed { name, result }
            }),
            Command::LoadCommitFiles { id, hash, since } => self.shared.run(move |shared, repo| {
                let rename_threshold = shared.git().rename_similarity_threshold;
                let changes = match &since {
                    Some(since) => repo.changes_between(Some(since), &hash, rename_threshold),
                    None => repo.commit_files(&hash, rename_threshold),
                };
                let result = changes
                    .and_then(|changes| repo.mark_generated(&hash, changes))
                    .map_err(error_text);
                Event::CommitFilesLoaded { id, hash, result }
            }),
            Command::LoadCommitLineCounts(hash) => self.shared.run(move |shared, repo| {
                let result = repo
                    .commit_line_counts(&hash, shared.git().rename_similarity_threshold)
                    .map_err(error_text);
                Event::CommitLineCountsLoaded { hash, result }
            }),
            Command::CountLines(diff) => self.shared.run(move |shared, repo| {
                let result = (shared.diffs).count_lines(repo, &diff).map_err(error_text);
                Event::LinesCounted { diff, result }
            }),
            Command::CompareBranch(branch) => self.shared.run(move |shared, repo| {
                let result = branches::compare(repo, &shared.git(), &branch).map_err(error_text);
                Event::BranchCompared { branch, result }
            }),
            Command::ReadText(text) => self.shared.run(move |shared, repo| {
                (shared.on_event)(Event::Started(text.action()));
                Event::TextRead {
                    what: text.what(),
                    result: text.read(repo, &shared.git()).map_err(error_text),
                }
            }),
            Command::FindFixupBase => self.shared.run(|shared, repo| {
                let found = (repo.refs())
                    .and_then(|refs| repo.fixup_base(&refs, &shared.git().main_branches));
                Event::FixupBaseFound(found.map_err(error_text))
            }),
            Command::Render {
                slot,
                id,
                request,
                rows_wanted,
            } => {
                let git = self.shared.git();
                (self.shared.diffs).render(git, slot, id, request, rows_wanted);
            }
            Command::ReadRender { slot, rows } => self.shared.diffs.read_until(slot, rows),
            Command::StopRender(slot) => self.shared.diffs.stop(slot),
            Command::ProbeRenderer(renderer) => self.shared.spawn_detached(move |shared| {
                let speaks = shared
                    .git()
                    .diff_renderers
                    .get(renderer)
                    .is_some_and(speaks_osc1717);
                Event::RendererProbed { renderer, speaks }
            }),
            #[cfg(feature = "consumers")]
            Command::FindConsumers(request) => self.shared.spawn_detached(move |shared| {
                let report =
                    poorgit_renderer::find_consumers(&shared.git(), shared.workdir(), &request)
                        .map_err(error_text);
                Event::ConsumersFound { request, report }
            }),
            #[cfg(feature = "agents")]
            Command::WriteComment { on, text } => self.shared.run(move |shared, repo| {
                let result =
                    agents::write_comment(repo, &shared.git(), &on, text).map_err(error_text);
                Event::CommentWritten(result)
            }),
            #[cfg(feature = "agents")]
            Command::FindAgents => self.shared.spawn_detached(|shared| {
                let worktrees = lock(&shared.head_repo).worktrees();
                let (worktrees, problem) = match worktrees {
                    Ok(worktrees) => (worktrees, None),
                    Err(error) => (Vec::new(), Some(error_text(error))),
                };
                let worktrees: Vec<PathBuf> = worktrees
                    .into_iter()
                    .map(|worktree| worktree.path)
                    .collect();
                let configured = shared
                    .agents
                    .iter()
                    .map(|agent| (agent.name.as_str(), agent.command.as_str()));
                let mut found =
                    poorgit_agents::find_agents(shared.workdir(), &worktrees, configured);
                found.problems.extend(problem);
                Event::AgentsFound(found)
            }),
            #[cfg(feature = "agents")]
            Command::SendComment { agent, comment } => self.shared.spawn(move |_| {
                let result = poorgit_agents::send(&agent, &comment).map_err(error_text);
                Event::CommentSent {
                    comment,
                    to: agent.name,
                    result,
                }
            }),
        }
    }

    /// `command`, unless it needs a subsystem that is off: then the frontend is told so instead.
    /// `Shared::reviews` says so for reviews.
    fn unless_disabled(&self, command: Command) -> Option<Command> {
        let checked: Result<Command, Event> = match command {
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Command::Change(Change::SetGithubBaseRemote(_))
                if !(self.shared.capabilities.pull_requests
                    || self.shared.capabilities.reviews) =>
            {
                Err(Event::GithubBaseRemoteSet(Err(
                    "Pull requests are disabled".into(),
                )))
            }
            #[cfg(feature = "consumers")]
            Command::FindConsumers(request) if !self.shared.capabilities.consumers => {
                Err(Event::ConsumersFound {
                    request,
                    report: Err("Consumers are disabled".into()),
                })
            }
            #[cfg(feature = "agents")]
            Command::WriteComment { .. } if !self.shared.capabilities.agents => {
                Err(Event::CommentWritten(Err("Agents are disabled".into())))
            }
            #[cfg(feature = "agents")]
            Command::FindAgents if !self.shared.capabilities.agents => {
                Err(Event::AgentsFound(Agents::default()))
            }
            #[cfg(feature = "agents")]
            Command::SendComment { agent, comment } if !self.shared.capabilities.agents => {
                Err(Event::CommentSent {
                    comment,
                    to: agent.name,
                    result: Err("Agents are disabled".into()),
                })
            }
            command => Ok(command),
        };
        checked
            .map_err(|refusal| (self.shared.on_event)(refusal))
            .ok()
    }
}

fn answer<T>(answers: &Answer<T>, value: T) {
    if let Some(answers) = lock(answers).take()
        && answers.send(value).is_err()
    {
        // What asked has stopped already, and its result says why.
    }
}

/// Whether git runs a hook for `event` in `repo`, logging why if it can't tell.
fn has_hook(repo: &Repo, event: &str) -> bool {
    repo.has_hook(event).unwrap_or_else(|error| {
        let error = format!("Error finding {event} hooks: {error:#}");
        poorgit_git::command_log::log(Logged::Command(error));
        false
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        for timer in &self.timers {
            timer.abort();
        }
    }
}

fn every(start: Instant, period: Duration) -> Interval {
    let mut interval = tokio::time::interval_at(start, period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

impl Shared {
    fn git(&self) -> Arc<config::Git> {
        lock(&self.git).clone()
    }

    fn workdir(&self) -> &Path {
        self.commands.workdir()
    }

    /// Runs `job` on the repository, off the runtime's threads, and tells the frontend what it
    /// gives.
    fn run(self: &Arc<Self>, job: impl FnOnce(&Self, &Repo) -> Event + Send + 'static) {
        self.spawn(move |shared| job(shared, &lock(&shared.repo)));
    }

    /// Does `read` on a repository of its own, not to hold up others: following a file through a
    /// long history can take seconds.
    fn read_apart<T>(&self, read: impl FnOnce(&Repo) -> anyhow::Result<T>) -> anyhow::Result<T> {
        read(&Repo::open(self.workdir())?)
    }

    /// Runs `job` off the runtime's threads, and tells the frontend what it gives.
    fn spawn(self: &Arc<Self>, job: impl FnOnce(&Self) -> Event + Send + 'static) {
        let shared = self.clone();
        self.runtime
            .spawn_blocking(move || shared.tell(job(&shared)));
    }

    /// Makes `change` once those sent before it allow, and tells the frontend how it went.
    fn enqueue(self: &Arc<Self>, change: Change) {
        self.update_queue(|queue| queue.push(change));
        self.make_changes();
    }

    fn answer(self: &Arc<Self>, question: u64, change: Option<Change>) {
        let cancelled = self.update_queue(|queue| match change {
            Some(change) => {
                queue.answer(question, change);
                None
            }
            None => queue.decline(question),
        });
        if let Some(cancelled) = cancelled {
            self.tell(Event::Cancelled(cancelled));
        }
        self.make_changes();
    }

    fn cancel(self: &Arc<Self>, id: u64) {
        if let Some(cancelled) = self.update_queue(|queue| queue.cancel(id)) {
            self.tell(Event::Cancelled(cancelled));
            // Those left may have waited for it alone.
            self.make_changes();
        }
    }

    /// Makes the changes waiting, off the runtime's threads, until none may start. The thread that
    /// made one goes on to the next, as quitting waits for threads that run but starts no more.
    fn make_changes(self: &Arc<Self>) {
        let shared = self.clone();
        self.runtime.spawn_blocking(move || {
            loop {
                let started = shared.update_queue(|queue| queue.start(|| shared.checked_out()));
                let Some(running) = started else {
                    return;
                };
                // Another may be able to run beside it.
                shared.make_changes();
                let told = catch_unwind(AssertUnwindSafe(|| shared.make(&running)));
                shared.update_queue(|queue| queue.finish(&running));
                if told.is_err() {
                    // The panic hook has said why, and those waiting can still be made.
                }
            }
        });
    }

    /// Makes `running`, and tells the frontend how it went. If it failed, those waiting that depend
    /// on it are cancelled first, as what the frontend sends once it knows doesn't. If it asks
    /// something, those waiting are held instead.
    fn make(self: &Arc<Self>, running: &Running) {
        let made = catch_unwind(AssertUnwindSafe(|| {
            self.change(Change::clone(&running.sent.change), &running.stopper)
        }));
        let asks = made.as_ref().is_ok_and(Event::is_question);
        let failed = made.as_ref().map_or(true, Event::is_failure);
        let (question, cancelled) = self.update_queue(|queue| {
            queue.made(running);
            let question = asks.then(|| queue.hold(running)).flatten();
            let cancels = failed && question.is_none();
            let cancelled = cancels.then(|| queue.cancel_after(running)).flatten();
            (question, cancelled)
        });
        if let Ok(event) = made {
            self.tell(match question {
                Some(question) => Event::Asked {
                    question,
                    event: Box::new(event),
                },
                None => event,
            });
        }
        if let Some(cancelled) = cancelled {
            self.tell(Event::Cancelled(cancelled));
        }
    }

    /// The branch checked out, or being rebased, if any.
    fn checked_out(&self) -> Branches {
        let repo = lock(&self.head_repo);
        match repo.head() {
            Ok(Head::Branch(name)) => Branches::only([&name]),
            Ok(Head::Detached(_)) => Branches::only(&repo.rebased_branch()),
            Err(_) => Branches::Any,
        }
    }

    /// Does `update` to the queue, and tells the frontend if other changes run or wait after it.
    fn update_queue<T>(&self, update: impl FnOnce(&mut Queue) -> T) -> T {
        let mut queue = lock(&self.changes);
        let before = queue.unfinished();
        let updated = update(&mut queue);
        let unfinished = queue.unfinished();
        if unfinished != before {
            (self.on_event)(Event::QueueChanged(unfinished));
        }
        updated
    }

    /// As `spawn`, on a thread of its own, unlike tokio's blocking pool, which quitting would
    /// wait for: for what can take as long as the network, or as a walk through the whole history.
    fn spawn_detached(self: &Arc<Self>, job: impl FnOnce(&Self) -> Event + Send + 'static) {
        let shared = self.clone();
        std::thread::spawn(move || shared.tell(job(&shared)));
    }

    #[cfg(feature = "reviews")]
    fn reviews(&self) -> anyhow::Result<&Reviews> {
        (self.reviews.as_ref()).ok_or_else(|| anyhow::anyhow!("Reviews are disabled"))
    }

    /// Asks the frontend for a credential through `Event::CredentialRequested`, and waits for
    /// `Command::AnswerCredential`, or for nothing if another command asks meanwhile or the
    /// session is dropped.
    fn ask_for_credential(&self, credential: Credential) -> Option<String> {
        self.ask(
            &self.credential_answer,
            Event::CredentialRequested(credential),
        )
    }

    /// Asks the frontend to run `command` in its terminal through `Event::TerminalRequested`, and
    /// waits for `Command::TerminalFinished`, or fails if the session is dropped meanwhile.
    fn run_in_terminal(&self, command: GitCommand) -> Result<(), String> {
        self.ask(&self.terminal_answer, Event::TerminalRequested(command))
            .unwrap_or_else(|| Err("the session closed".into()))
    }

    /// Tells the frontend `question`, and waits for its answer through `answers`, or for nothing
    /// if the session is dropped or another question replaces this one meanwhile.
    fn ask<T>(&self, answers: &Weak<Answer<T>>, question: Event) -> Option<T> {
        let (answer, answered) = std::sync::mpsc::channel();
        *lock(&*answers.upgrade()?) = Some(answer);
        (self.on_event)(question);
        answered.recv().ok()
    }

    fn commit(&self, repo: &Repo, op: &CommitOp) -> Result<(), String> {
        let (command, needs_terminal) =
            commits::commit_command(repo, &self.git(), op).map_err(error_text)?;
        if needs_terminal {
            return self.run_in_terminal(command);
        }
        let hooked = op.runs_pre_commit_hook() && has_hook(repo, "pre-commit");
        self.with_hook(hooked, || command.run().map_err(error_text))
    }

    /// Makes `change`, and gives the event that answers it. `stopper` stops one that
    /// `can_be_stopped`.
    fn change(&self, change: Change, stopper: &Stopper) -> Event {
        if change.starts_at_once() {
            (self.on_event)(Event::Started(change.action()));
        }
        match change {
            Change::Stage(files) => {
                let repo = &lock(&self.repo);
                let staged = staging::stage(repo, &self.git(), &files).map(|()| Vec::new());
                Event::Staged(staged.map_err(error_text))
            }
            Change::StageEntities { renderer, stagings } => {
                let repo = &lock(&self.repo);
                let staged = staging::stage_entities(repo, &self.git(), renderer, &stagings);
                Event::Staged(staged.map_err(error_text))
            }
            Change::ToggleStaged(shown) => {
                let repo = &lock(&self.repo);
                let started = |action| (self.on_event)(Event::Started(action));
                let staged = staging::toggle_staged(repo, &self.git(), &shown, started);
                Event::Staged(staged.map(|()| Vec::new()).map_err(error_text))
            }
            Change::StageAll => {
                let repo = &lock(&self.repo);
                Event::StagedAll(repo.stage_all().map_err(error_text))
            }
            Change::Ignore {
                path,
                untrack,
                ignore_in,
            } => {
                let repo = &lock(&self.repo);
                let ignored = repo.ignore(path.as_bstr(), untrack, ignore_in);
                Event::FileWritten(ignored.map_err(error_text))
            }
            Change::Discard { op, accepted } => {
                let repo = &lock(&self.repo);
                let started = || (self.on_event)(Event::Started(op.action()));
                let result = staging::discard(repo, &self.git(), &op, &accepted, started);
                Event::Discarded {
                    result: result.map_err(error_text),
                    op,
                }
            }
            Change::Branch(op) => {
                let repo = &lock(&self.repo);
                Event::BranchDone {
                    result: branches::change_branches(repo, &op),
                    op,
                }
            }
            Change::Checkout(Checkout {
                op,
                stashes,
                accepted,
            }) => {
                let repo = &lock(&self.repo);
                Event::BranchDone {
                    result: branches::check_out(repo, &op, stashes, accepted),
                    op,
                }
            }
            Change::AddWorktree { path, base, branch } => {
                let repo = &lock(&self.repo);
                let result = repo.add_worktree(&path, &base, branch.as_deref());
                Event::WorktreeAdded {
                    result: result.map_err(error_text),
                    path,
                }
            }
            Change::Rebase { op, accepted, head } => {
                let repo = &lock(&self.repo);
                if op.plans_on_head()
                    && let Err(error) = repo.check_head_is_still(head.as_deref())
                {
                    let result = Err(error.into());
                    return Event::Rebased { op, result };
                }
                let stop = repo.stop();
                if let RebaseOp::StageAndContinue { stop: asked_at, .. } = &op
                    && stop.as_ref() != Some(asked_at)
                {
                    let result = Err(RebaseFailure::Failed(
                        "Not continued, as it has moved on since you were asked".into(),
                    ));
                    return Event::Rebased { op, result };
                }
                let git = self.git();
                let started = || (self.on_event)(Event::Started(op.action()));
                let resumed = lock(&self.workflow).resume(&op, stop.as_ref());
                let result = resumed.and_then(|resumed| {
                    let run = resumed.as_ref().unwrap_or(&op);
                    let runner = Runner {
                        repo,
                        git: &git,
                        sequence_editor: self.sequence_editor.as_deref(),
                        run_in_terminal: &|command| self.run_in_terminal(command),
                        commit: &|op| self.commit(repo, op),
                    };
                    let result = runner.rebase(run, &accepted, started);
                    let mut workflow = lock(&self.workflow);
                    match (resumed, &result) {
                        (
                            Some(RebaseOp::Resume { steps, .. }),
                            Err(RebaseFailure::WouldLose(_) | RebaseFailure::Failed(_)),
                        ) => workflow.not_resumed(steps, stop),
                        _ => workflow.rebased(&op, &result, repo.stop()),
                    }
                    result
                });
                Event::Rebased { op, result }
            }
            Change::WriteFile { path, content } => {
                let result = std::fs::write(self.workdir().join(&path), content)
                    .map_err(|error| format!("couldn't write {path}: {error}"));
                Event::FileWritten(result)
            }
            Change::MergeFile { path, strategy } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .merge_file(path.as_bytes().as_bstr(), strategy)
                    .map_err(error_text);
                Event::ConflictResolved(result)
            }
            Change::ResolveConflict { path, resolution } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .resolve_whole(path.as_bstr(), resolution)
                    .map_err(error_text);
                Event::ConflictResolved(result)
            }
            Change::Sync(op) => {
                self.background_fetch.stop();
                let hooked = op.runs_pre_push_hook() && has_hook(&lock(&self.repo), "pre-push");
                let fetch_all = lock(&self.git).fetch_all;
                let result = self.with_hook(hooked, || {
                    sync::sync(&self.repo, &op, fetch_all, stopper, |credential| {
                        self.ask_for_credential(credential)
                    })
                });
                // However git put it.
                let result = result.map_err(|failure| match stopper.is_stopped() {
                    true => SyncFailure::Stopped,
                    false => failure,
                });
                let result = result.and_then(|()| match op {
                    sync::SyncOp::Fetch | sync::SyncOp::FetchRemote(_) => Ok(self.auto_forward()?),
                    _ => Ok(()),
                });
                // As lazygit's `PostFetchRefresh`, whatever the sync did.
                #[cfg(feature = "pull-requests")]
                self.wants_pull_requests();
                Event::Synced { op, result }
            }
            Change::Stash { op, accepted } => {
                let repo = &lock(&self.repo);
                let started = || (self.on_event)(Event::Started(op.action()));
                let result = stash::change_stash(repo, &op, &accepted, started).map_err(error_text);
                Event::StashDone { op, result }
            }
            Change::Bisect(op) => {
                let repo = &lock(&self.repo);
                let result = bisect::bisect(repo, &op).map_err(error_text);
                Event::Bisected { op, result }
            }
            Change::Tag(op) => {
                let repo = &lock(&self.repo);
                let in_terminal = |command| self.run_in_terminal(command);
                let result = sync::change_tag(repo, &self.git(), &op, in_terminal);
                Event::TagDone { op, result }
            }
            Change::Submodule(op) => {
                let ask = |credential| self.ask_for_credential(credential);
                let result = submodules::change_submodules(&self.repo, &op, ask);
                Event::SubmoduleDone {
                    op,
                    result: result.map_err(error_text),
                }
            }
            Change::Remote(op) => {
                let repo = &lock(&self.repo);
                let result = sync::change_remote(repo, &op).map_err(error_text);
                Event::RemoteDone { op, result }
            }
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Change::SetGithubBaseRemote(remote) => {
                let repo = &lock(&self.repo);
                let result = repo.set_github_base_remote(&remote).map_err(error_text);
                self.wants_pull_requests();
                Event::GithubBaseRemoteSet(result)
            }
            Change::Commit(op) => {
                let result = self.commit(&lock(&self.repo), &op);
                Event::Committed { op, result }
            }
            Change::Undo { step, redo, head } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .check_head_is_still(head.as_deref())
                    .and_then(|()| repo.take_undo_step(&step, redo))
                    .map_err(error_text);
                Event::Undone { redo, result }
            }
        }
    }

    /// Tells the frontend `event`, then what the repository has become if it changed.
    fn tell(self: &Arc<Self>, event: Event) {
        let answer = match &event {
            Event::Asked { event, .. } => event,
            event => event,
        };
        lock(&self.workflow).saw(answer);
        let changed = answer.changed_repository();
        (self.on_event)(event);
        if changed {
            self.refresh();
        }
    }

    /// Runs `job`, telling the frontend that a hook runs and how it went, if `hooked`.
    fn with_hook<T, E>(&self, hooked: bool, job: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        if hooked {
            (self.on_event)(Event::HookStarted);
        }
        let result = job();
        if hooked {
            let failed = result.is_err();
            (self.on_event)(Event::HookFinished { failed });
        }
        result
    }

    /// Refreshes whenever the repository changes, until it can't be watched.
    async fn refresh_on_changes(self: &Arc<Self>) -> anyhow::Result<()> {
        let mut watch = lock(&self.head_repo).watch()?;
        loop {
            watch = watch.changed().await?;
            self.refresh_with(Locks::Avoided);
        }
    }

    fn refresh(self: &Arc<Self>) {
        self.refresh_with(Locks::Allowed);
    }

    fn refresh_with(self: &Arc<Self>, locks: Locks) {
        // One that joins another still gets the locks it asked for.
        let queued = {
            let mut waiting = lock(&self.queued_refresh);
            let queued = *waiting;
            *waiting = queued.max(Some(locks));
            queued
        };
        if queued.is_some() {
            return;
        }
        let shared = self.clone();
        self.runtime.spawn_blocking(move || shared.refresh_now());
    }

    fn refresh_now(self: &Arc<Self>) {
        // With none queued, this is the one that follows a fetch in the background.
        let locks = lock(&self.queued_refresh).take().unwrap_or(Locks::Avoided);
        let commit_limit = self
            .limit_commits
            .load(Ordering::Relaxed)
            .then_some(COMMIT_LIMIT);
        let snapshot = read_snapshot(&self.repo, &self.git(), commit_limit, locks)
            .map(Box::new)
            .map_err(error_text);
        let after = snapshot.as_ref().ok().map(|snapshot| {
            let Snapshot {
                files, stop, stash, ..
            } = &**snapshot;
            lock(&self.workflow).refreshed(files, stop.as_ref(), stash)
        });
        #[cfg(feature = "pull-requests")]
        let basis = snapshot
            .as_ref()
            .ok()
            .filter(|_| self.capabilities.pull_requests)
            .map(|snapshot| pull_requests::Basis::of(&snapshot.branches, &snapshot.remotes));
        (self.on_event)(Event::Refreshed(snapshot));
        self.refreshed.notify_one();
        #[cfg(feature = "pull-requests")]
        if let Some(basis) = basis {
            self.follow_pull_requests(basis);
        }
        let Some(after) = after else {
            return;
        };
        if let Some(stop) = after.resolved {
            (self.on_event)(Event::ConflictsResolved(stop));
        }
        if let Some(message) = after.left_stashed {
            (self.on_event)(Event::LeftStashed(message));
        }
        if after.aborts_squash_merge {
            self.enqueue(Change::Rebase {
                op: RebaseOp::Step(Operation::SquashMerge, OperationStep::Abort),
                accepted: Vec::new(),
                head: None,
            });
        }
    }

    #[cfg(feature = "pull-requests")]
    fn wants_pull_requests(&self) {
        self.pull_requests_wanted.store(true, Ordering::Relaxed);
    }

    /// Finds the pull requests of the branches that a refresh read: in the cache at first, then
    /// from their forge when that may have others.
    #[cfg(feature = "pull-requests")]
    fn follow_pull_requests(self: &Arc<Self>, basis: pull_requests::Basis) {
        let fetch = {
            let mut tracker = lock(&self.pull_requests);
            if tracker.is_new() {
                let cache = self.pull_request_cache.as_ref();
                match pull_requests::load_cached(self.workdir(), cache) {
                    Ok(cached) => tracker.cached(cached),
                    Err(error) => {
                        (self.on_event)(Event::PullRequestsFound(Err(error_text(error))));
                    }
                }
            }
            let wanted = &self.pull_requests_wanted;
            let fetch = tracker.refreshed(basis, wanted, &self.forges, &self.services);
            self.tell_of_pull_requests(&mut tracker);
            fetch
        };
        let Some(fetch) = fetch else {
            return;
        };
        let shared = self.clone();
        // A thread of its own, unlike tokio's blocking pool, which quitting would wait for.
        std::thread::spawn(move || {
            let fetched = pull_requests::fetch(
                &shared.repo,
                shared.workdir(),
                &shared.forges,
                shared.pull_request_cache.as_ref(),
                fetch,
            );
            let mut tracker = lock(&shared.pull_requests);
            match tracker.fetched(fetched) {
                Ok(Some(remotes)) => (shared.on_event)(Event::BaseRemoteNeeded(remotes)),
                Ok(None) => {}
                Err(error) => {
                    (shared.on_event)(Event::PullRequestsFound(Err(error_text(error))));
                }
            }
            shared.tell_of_pull_requests(&mut tracker);
        });
    }

    #[cfg(feature = "pull-requests")]
    fn tell_of_pull_requests(&self, tracker: &mut pull_requests::Tracker) {
        if let Some(found) = tracker.news().transpose() {
            (self.on_event)(Event::PullRequestsFound(found.map_err(error_text)));
        }
    }

    /// Fetches in the background, then refreshes. Does nothing if the last is still under way.
    /// Brings the branches that `git.autoForwardBranches` says to their upstreams, just fetched.
    fn auto_forward(&self) -> anyhow::Result<()> {
        let git = self.git();
        let names = match git.auto_forward_branches {
            config::AutoForwardBranches::None => return Ok(()),
            config::AutoForwardBranches::OnlyMainBranches => Some(&git.main_branches[..]),
            config::AutoForwardBranches::AllBranches => None,
        };
        lock(&self.repo).forward_behind(names, || {
            (self.on_event)(Event::Started("Auto-forward branches"));
        })
    }

    fn fetch_in_background(self: &Arc<Self>) {
        let Some(stopper) = self.background_fetch.start() else {
            return;
        };
        let shared = self.clone();
        // A thread of its own, unlike tokio's blocking pool, which quitting would wait for.
        std::thread::spawn(move || {
            let command = lock(&shared.repo).fetch_command(lock(&shared.git).fetch_all);
            shared.background_fetch.run(command, &stopper);
            // The sync that stopped it says how it went, and refreshes.
            if !stopper.is_stopped() {
                if let Err(error) = shared.auto_forward() {
                    poorgit_git::command_log::log(Logged::Command(format!("{error:#}")));
                }
                #[cfg(feature = "pull-requests")]
                shared.wants_pull_requests();
                shared.refresh_now();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use anyhow::{Context as _, Result};
    use poorgit_diff::{ChangeLine, CustomPatch};
    use poorgit_git::bstr::BString;
    use poorgit_git::test_support::{git, isolate, repo_with_commits};
    use poorgit_git::{
        DiffSide, DiscardLoss, File, Head, LineCounts, MergeStrategy, Reset, ResetMode, undo,
    };
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    #[cfg(feature = "reviews")]
    use poorgit_hosting::{
        forge::Fetched,
        pull_request::{MergeOffer, ReviewRequest, Reviewable, Threads, ViewedState},
    };
    use pretty_assertions::assert_eq;
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    use super::*;
    #[cfg(feature = "agents")]
    use crate::DiffSelection;
    #[cfg(feature = "pull-requests")]
    use crate::PullRequests;
    use crate::{
        BisectOp, BranchFailure, BranchOp, Cancelled, CommitsOf, CountedDiff, DiffRequest,
        DiscardOp, PaneFile, RebaseFailure, RemoteOp, SelectedLines, SentChange, Snapshot, Source,
        StashOp, SubmoduleOp, SyncOp, TagOp, Unfinished,
    };
    #[cfg(feature = "consumers")]
    use poorgit_renderer::ConsumersRequest;

    /// Settings that neither refresh nor fetch on their own, nor watch once either is on.
    fn quiet() -> Settings {
        Settings {
            git: config::Git {
                auto_refresh: false,
                auto_fetch: false,
                ..config::Git::default()
            },
            watches: false,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges: Forges::none(),
            ..Settings::default()
        }
    }

    fn auto_refreshing() -> Settings {
        Settings {
            git: config::Git {
                auto_fetch: false,
                ..config::Git::default()
            },
            ..quiet()
        }
    }

    fn auto_fetching() -> Settings {
        Settings {
            git: config::Git {
                auto_refresh: false,
                ..config::Git::default()
            },
            ..quiet()
        }
    }

    /// A session of the repository at `path`, and its events.
    fn open(
        path: &Path,
        settings: Settings,
        fetched: FetchTimes,
    ) -> Result<(Session, UnboundedReceiver<Event>)> {
        open_with(path, settings, fetched, |_| {})
    }

    /// As `open`, calling `before` with each event before passing it on.
    fn open_with(
        path: &Path,
        settings: Settings,
        fetched: FetchTimes,
        before: impl Fn(&Event) + Send + Sync + 'static,
    ) -> Result<(Session, UnboundedReceiver<Event>)> {
        isolate();
        let (events, received) = mpsc::unbounded_channel();
        let session = Session::open(Repo::open(path)?, settings, fetched, move |event| {
            before(&event);
            if events.send(event).is_err() {
                // The test is over.
            }
        });
        Ok((session, received))
    }

    /// The next event, but for `Event::QueueChanged`, which comes with every change.
    async fn next(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        loop {
            let event = next_of_all(events).await?;
            if !matches!(event, Event::QueueChanged(_)) {
                return Ok(event);
            }
        }
    }

    async fn next_of_all(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        tokio::time::timeout(Duration::from_secs(60), events.recv())
            .await?
            .context("the session went away")
    }

    /// The event after the one that says a change started, which is to be next.
    async fn made(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        match next(events).await? {
            Event::Started(_) => next(events).await,
            event => anyhow::bail!("{event:?} before a change started"),
        }
    }

    async fn refreshed(events: &mut UnboundedReceiver<Event>) -> Result<Box<Snapshot>> {
        match next(events).await? {
            Event::Refreshed(snapshot) => snapshot.map_err(anyhow::Error::msg),
            event => anyhow::bail!("{event:?} rather than a refresh"),
        }
    }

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
            term: "bad".into(),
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

    /// A repository with `file1` committed as `before`, then changed to `after`.
    fn repo_with_file(before: &str, after: &str) -> Result<tempfile::TempDir> {
        let dir = repo_with_commits(1)?;
        std::fs::write(dir.path().join("file1"), before)?;
        git(dir.path(), &["add", "file1"])?;
        git(dir.path(), &["commit", "-q", "-m", "file1"])?;
        std::fs::write(dir.path().join("file1"), after)?;
        Ok(dir)
    }

    fn unstaged_lines(lines: &[u32]) -> Vec<SelectedLines> {
        let lines = lines.iter().map(|&line| ChangeLine {
            line,
            deleted: false,
        });
        vec![SelectedLines {
            file: PaneFile {
                path: "file1".into(),
                previous_path: None,
                side: DiffSide::Unstaged,
            },
            lines: lines.collect(),
        }]
    }

    fn index(dir: &tempfile::TempDir) -> Result<String> {
        git(dir.path(), &["show", ":file1"])
    }

    #[tokio::test]
    async fn stages_lines() -> Result<()> {
        let dir = repo_with_file("one\n", "one\ntwo\nthree\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Stage(unstaged_lines(&[2]))));

        let staged = made(&mut events).await?;
        assert!(
            matches!(&staged, Event::Staged(Ok(warnings)) if warnings.is_empty()),
            "{staged:?}"
        );
        assert_eq!(index(&dir)?, "one\ntwo\n");
        Ok(())
    }

    #[tokio::test]
    async fn toggles_whether_files_are_staged() -> Result<()> {
        let dir = repo_with_file("one\n", "two\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Refresh);
        let files = refreshed(&mut events).await?.files;

        for (action, in_index) in [("Stage file", "two\n"), ("Unstage file", "one\n")] {
            session.send(Command::Change(Change::ToggleStaged(files.clone())));
            let started = next(&mut events).await?;
            assert!(
                matches!(started, Event::Started(started) if started == action),
                "{started:?}"
            );
            let staged = next(&mut events).await?;
            assert!(matches!(staged, Event::Staged(Ok(_))), "{staged:?}");
            assert_eq!(index(&dir)?, in_index);
            refreshed(&mut events).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn stages_everything() -> Result<()> {
        let dir = repo_with_file("one\n", "two\n")?;
        std::fs::write(dir.path().join("new"), "new\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::StageAll));

        let staged = made(&mut events).await?;
        assert!(matches!(staged, Event::StagedAll(Ok(()))), "{staged:?}");
        assert_eq!(
            git(dir.path(), &["status", "--short"])?,
            "M  file1\nA  new\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn ignores_a_file() -> Result<()> {
        let dir = repo_with_file("one\n", "two\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let ignore = |path: &str| {
            session.send(Command::Change(Change::Ignore {
                path: path.into(),
                untrack: true,
                ignore_in: poorgit_git::IgnoreIn::Exclude,
            }));
        };

        ignore("file1");
        let ignored = made(&mut events).await?;
        assert!(matches!(ignored, Event::FileWritten(Ok(()))), "{ignored:?}");
        assert_eq!(git(dir.path(), &["status", "--short"])?, "D  file1\n");
        refreshed(&mut events).await?;

        ignore(".gitignore");
        let refused = made(&mut events).await?;
        assert!(matches!(refused, Event::FileWritten(Err(_))), "{refused:?}");
        Ok(())
    }

    #[tokio::test]
    async fn discards_once_what_it_loses_is_accepted() -> Result<()> {
        let dir = repo_with_file("one\n", "one\ntwo\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let op = DiscardOp::Lines {
            files: unstaged_lines(&[2]),
            ask: true,
        };

        session.send(Command::Change(Change::Discard {
            op: op.clone(),
            accepted: Vec::new(),
        }));
        let Event::Discarded {
            result: Ok(losses), ..
        } = next(&mut events).await?
        else {
            anyhow::bail!("not asked what it loses");
        };
        assert!(!losses.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("file1"))?,
            "one\ntwo\n"
        );

        session.send(Command::Change(Change::Discard {
            op: op.clone(),
            accepted: losses,
        }));
        let started = next(&mut events).await?;
        assert!(
            matches!(started, Event::Started("Apply patch")),
            "{started:?}"
        );
        let discarded = next(&mut events).await?;
        assert!(
            matches!(&discarded, Event::Discarded { op: done, result: Ok(losses) } if *done == op && losses.is_empty()),
            "{discarded:?}"
        );
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, "one\n");
        refreshed(&mut events).await?;
        Ok(())
    }

    /// The result of a change to the branches, after which the session refreshes.
    async fn branch_done(
        events: &mut UnboundedReceiver<Event>,
    ) -> Result<Result<(), BranchFailure>> {
        let result = match made(events).await? {
            Event::BranchDone { result, .. } => result,
            event => anyhow::bail!("{event:?} rather than a branch change"),
        };
        refreshed(events).await?;
        Ok(result)
    }

    fn head(dir: &tempfile::TempDir) -> Result<String> {
        Ok(git(dir.path(), &["branch", "--show-current"])?
            .trim()
            .to_owned())
    }

    #[tokio::test]
    async fn creates_and_checks_out_branches() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Branch(BranchOp::Create {
            name: "topic".into(),
            base: None,
        })));
        assert_eq!(branch_done(&mut events).await?, Ok(()));
        assert_eq!(head(&dir)?, "topic");

        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "main".into(),
        ))));
        assert_eq!(branch_done(&mut events).await?, Ok(()));
        assert_eq!(head(&dir)?, "main");

        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "gone".into(),
        ))));
        assert_eq!(
            branch_done(&mut events).await?,
            Err(BranchFailure::NotFound)
        );
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_stashing_changes_around_it() -> Result<()> {
        let dir = repo_with_file("one\n", "one\n")?;
        git(dir.path(), &["branch", "topic"])?;
        std::fs::write(dir.path().join("file1"), "two\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Checkout(Checkout {
            op: BranchOp::Checkout("topic".into()),
            stashes: true,
            accepted: Vec::new(),
        })));

        assert_eq!(branch_done(&mut events).await?, Ok(()));
        assert_eq!(head(&dir)?, "topic");
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, "two\n");
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_over_what_is_in_the_way_once_accepted() -> Result<()> {
        let dir = repo_with_file("1\n2\n3\n4\n5\n", "1\n2\n3\n4\n5\n")?;
        let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        write("file1", "topic\n2\n3\n4\n5\n")?;
        write("local.conf", "theirs\n")?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-q", "-m", "topic"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        write(".git/info/exclude", "local.conf\n")?;
        write("local.conf", "mine\n")?;
        write("file1", "1\n2\n3\n4\nmine\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let checkout = BranchOp::Checkout("topic".into());
        let accepted = vec![DiscardLoss::Ignored(vec!["local.conf".into()])];
        let answered = |stashes| {
            Change::Checkout(Checkout {
                op: checkout.clone(),
                stashes,
                accepted: accepted.clone(),
            })
        };

        for (change, expected) in [
            (
                Change::Branch(checkout.clone()),
                Err(BranchFailure::Losing(accepted.clone())),
            ),
            (
                answered(false),
                Err(BranchFailure::ChangesInTheWay {
                    accepted: accepted.clone(),
                }),
            ),
            (answered(true), Ok(())),
        ] {
            session.send(Command::Change(change));
            assert_eq!(branch_done(&mut events).await?, expected);
        }

        assert_eq!(
            std::fs::read_to_string(dir.path().join("file1"))?,
            "topic\n2\n3\n4\nmine\n"
        );
        assert_eq!(git(dir.path(), &["stash", "list"])?, "");
        Ok(())
    }

    #[tokio::test]
    async fn adds_a_worktree() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let worktree = tempfile::tempdir()?;
        let path = worktree.path().join("added").to_string_lossy().into_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::AddWorktree {
            path: path.clone(),
            base: "main".into(),
            branch: Some("added".into()),
        }));

        match made(&mut events).await? {
            Event::WorktreeAdded {
                path: added,
                result,
            } => {
                assert_eq!(added, path);
                assert_eq!(result, Ok(()));
            }
            event => anyhow::bail!("{event:?} rather than a worktree added"),
        }
        let branch = git(Path::new(&path), &["branch", "--show-current"])?;
        assert_eq!(branch.trim(), "added");
        Ok(())
    }

    #[tokio::test]
    async fn reads_a_branchs_commits() -> Result<()> {
        let dir = repo_with_commits(3)?;
        git(dir.path(), &["branch", "topic", "main~1"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let of = CommitsOf::new("refs/heads/topic");

        session.send(Command::LoadBranchCommits {
            of: of.clone(),
            limit: Some(1),
            reload: true,
        });

        match next(&mut events).await? {
            Event::BranchCommitsLoaded {
                of: read,
                limit,
                reload,
                result,
            } => {
                assert_eq!((read, limit, reload), (of, Some(1), true));
                let commits = result.map_err(anyhow::Error::msg)?.commits;
                let names: Vec<_> = commits.iter().map(|c| c.subject.as_str()).collect();
                assert_eq!(names, ["2"]);
            }
            event => anyhow::bail!("{event:?} rather than commits"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn reads_the_commits_a_filter_leaves() -> Result<()> {
        let dir = repo_with_commits(1)?;
        std::fs::write(dir.path().join("only"), "text\n")?;
        git(dir.path(), &["add", "only"])?;
        git(dir.path(), &["commit", "-q", "-m", "only"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let filter = poorgit_git::LogFilter::Path("only".into());
        let subjects = |result: Result<crate::GraphedCommits, String>| -> Result<Vec<String>> {
            let commits = result.map_err(anyhow::Error::msg)?.commits.into_iter();
            Ok(commits.map(|commit| commit.subject).collect())
        };

        session.send(Command::LoadFilteredCommits {
            filter: filter.clone(),
            limit: Some(2),
        });
        match next(&mut events).await? {
            Event::FilteredCommitsLoaded {
                filter: read,
                limit,
                result,
            } => {
                assert_eq!((&read, limit), (&filter, Some(2)));
                assert_eq!(subjects(result)?, ["only"]);
            }
            event => anyhow::bail!("{event:?} rather than commits"),
        }

        session.send(Command::LoadBranchCommits {
            of: CommitsOf {
                filter: Some(filter),
                ..CommitsOf::new("refs/heads/main")
            },
            limit: None,
            reload: false,
        });
        match next(&mut events).await? {
            Event::BranchCommitsLoaded { result, .. } => assert_eq!(subjects(result)?, ["only"]),
            event => anyhow::bail!("{event:?} rather than commits"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn finds_a_branchs_base_branch() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::FindBaseBranch("topic".into()));

        match next(&mut events).await? {
            Event::BaseBranchFound { branch, result } => {
                assert_eq!(branch, "topic");
                assert_eq!(result, Ok(Some("refs/heads/main".into())));
            }
            event => anyhow::bail!("{event:?} rather than a base branch"),
        }
        Ok(())
    }

    /// How the change sent went, whether or not it started.
    async fn done(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        loop {
            match next(events).await? {
                Event::Started(_) | Event::Refreshed(_) => {}
                event => return Ok(event),
            }
        }
    }

    #[tokio::test]
    async fn changes_nothing_planned_on_a_head_that_moved() -> Result<()> {
        let dir = repo_with_commits(3)?;
        let rev = |name: &str| git(dir.path(), &["rev-parse", name]);
        let planned_on = rev("HEAD")?.trim().to_owned();
        let parent = rev("HEAD~1")?.trim().to_owned();
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "since"],
        )?;
        let moved_to = rev("HEAD")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let changes = |head: &str| {
            let head = Some(head.to_owned());
            [
                Change::Rebase {
                    op: RebaseOp::Reword {
                        hash: moved_to.trim().to_owned(),
                        summary: "reworded".into(),
                        description: String::new(),
                    },
                    accepted: Vec::new(),
                    head: head.clone(),
                },
                Change::Undo {
                    step: undo::Step::SoftReset(parent.clone()),
                    redo: false,
                    head: head.clone(),
                },
                Change::Discard {
                    op: DiscardOp::Reset(Reset::To {
                        to: parent.clone(),
                        mode: ResetMode::Hard,
                        head,
                    }),
                    accepted: Vec::new(),
                },
            ]
        };
        for change in changes(&planned_on) {
            let action = change.action();
            session.send(Command::Change(change));
            let error = match done(&mut events).await? {
                Event::Rebased {
                    result: Err(RebaseFailure::Failed(error)),
                    ..
                }
                | Event::Undone {
                    result: Err(error), ..
                }
                | Event::Discarded {
                    result: Err(error), ..
                } => error,
                event => anyhow::bail!("{event:?} rather than a failure to {action}"),
            };
            assert!(error.starts_with("HEAD has moved"), "{action}: {error}");
            assert_eq!(rev("HEAD")?, moved_to, "{action}");
            // Which may hold the index's lock.
            refreshed(&mut events).await?;
        }

        for change in changes(moved_to.trim()) {
            let action = change.action();
            git(dir.path(), &["reset", "-q", "--hard", moved_to.trim()])?;
            session.send(Command::Change(change));
            let event = done(&mut events).await?;
            assert!(!event.is_failure(), "{action}: {event:?}");
            assert_ne!(rev("HEAD")?, moved_to, "{action}");
            refreshed(&mut events).await?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn amends_the_head_it_was_chosen_for_and_no_other() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let path = dir.path();
        git(path, &["config", "commit.gpgSign", "false"])?;
        let hook = path.join(".git/hooks/pre-commit");
        poorgit_git::test_support::write_executable(&hook, "#!/bin/sh\nexit 0\n")?;
        let rev = |name: &str| git(path, &["rev-parse", name]);
        let head = rev("HEAD")?.trim().to_owned();
        let parent = rev("HEAD~1")?;
        let (session, mut events) = open(path, quiet(), FetchTimes::default())?;
        let amend = |hash: &str| {
            Command::Change(Change::Rebase {
                op: RebaseOp::AmendTo(hash.to_owned()),
                accepted: Vec::new(),
                head: Some(hash.to_owned()),
            })
        };
        std::fs::write(path.join("amended"), "")?;
        git(path, &["add", "amended"])?;
        session.send(amend(&head));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Amend commit")
        ));
        assert!(matches!(next(&mut events).await?, Event::HookStarted));
        assert!(matches!(
            next(&mut events).await?,
            Event::HookFinished { failed: false }
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        refreshed(&mut events).await?;
        assert_eq!(rev("HEAD~1")?, parent, "without a commit of its own");
        assert!(git(path, &["show", "--name-only", "HEAD"])?.contains("amended"));

        let head = rev("HEAD")?.trim().to_owned();
        std::fs::write(path.join("committed"), "")?;
        git(path, &["add", "committed"])?;
        session.send(Command::Change(Change::Commit(CommitOp::Commit {
            summary: "newer".into(),
            description: String::new(),
            skip_hooks: true,
        })));
        session.send(amend(&head));
        let answers = answers(&mut events, 2).await?;
        assert!(
            matches!(
                &answers[..],
                [
                    Event::Committed { result: Ok(()), .. },
                    Event::Rebased { result: Err(RebaseFailure::Failed(error)), .. }
                ] if error.starts_with("HEAD has moved")
            ),
            "{answers:?}"
        );
        assert_eq!(rev("HEAD~1")?.trim(), head);
        Ok(())
    }

    #[tokio::test]
    async fn rewords_head_in_the_editor_without_a_rebase() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::RewordInEditor {
                hash: head.clone(),
                message: None,
            },
            accepted: Vec::new(),
            head: Some(head),
        }));
        let Event::TerminalRequested(command) = made(&mut events).await? else {
            anyhow::bail!("the editor needs the terminal");
        };
        assert!(
            command.args.iter().any(|arg| arg == "--amend"),
            "{command:?}"
        );
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn steps_through_what_is_under_way_wherever_head_is() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let before = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        // Stops at the last commit, for one to be made on top.
        git(
            dir.path(),
            &["rebase", "-q", "--no-ff", "--exec", "false", "HEAD~1"],
        )
        .expect_err("stops where the command fails");
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "since"],
        )?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::Step(Operation::Rebase, OperationStep::Abort),
            accepted: Vec::new(),
            head: Some("0".repeat(40)),
        }));
        let event = made(&mut events).await?;
        assert!(!event.is_failure(), "{event:?}");
        assert_eq!(git(dir.path(), &["rev-parse", "HEAD"])?.trim(), before);
        Ok(())
    }

    #[tokio::test]
    async fn plans_a_merge_and_merges_once_what_it_loses_is_accepted() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("ignored"), "theirs\n")?;
        git(dir.path(), &["add", "ignored"])?;
        git(dir.path(), &["commit", "-q", "-m", "topic"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        std::fs::write(dir.path().join(".git/info/exclude"), "ignored\n")?;
        std::fs::write(dir.path().join("ignored"), "mine\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::PlanMerge("topic".into()));
        match next(&mut events).await? {
            Event::MergePlanned { branch, plan } => {
                assert_eq!(branch, "topic");
                let plan = plan.map_err(anyhow::Error::msg)?;
                assert!(plan.can_fast_forward);
            }
            event => anyhow::bail!("{event:?} rather than a merge plan"),
        }

        let op = RebaseOp::Merge {
            branch: "topic".into(),
            variant: poorgit_git::MergeVariant::FastForward,
        };
        session.send(Command::Change(Change::Rebase {
            op: op.clone(),
            accepted: Vec::new(),
            head: None,
        }));
        let losses = match next(&mut events).await? {
            Event::Rebased {
                op: done,
                result: Err(RebaseFailure::WouldLose(losses)),
            } => {
                assert_eq!(done, op);
                losses
            }
            event => anyhow::bail!("{event:?} rather than what it would lose"),
        };
        assert_eq!(losses, [DiscardLoss::Ignored(vec!["ignored".into()])]);

        session.send(Command::Change(Change::Rebase {
            op: op.clone(),
            accepted: losses,
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started("Merge")));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased {
                op: done,
                result: Ok(()),
            } if done == op
        ));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("ignored"))?,
            "theirs\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn plans_a_rebase_and_checks_a_marked_base() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let on_main = git(dir.path(), &["rev-parse", "main~1"])?.trim().to_owned();
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "topic"],
        )?;
        let on_topic = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::PlanRebase {
            branch: "refs/heads/main".into(),
            name: "main".into(),
        });
        match next(&mut events).await? {
            Event::RebasePlanned {
                branch,
                name,
                base_branch,
            } => {
                assert_eq!(branch, "refs/heads/main");
                assert_eq!(name, "main");
                assert_eq!(base_branch, Ok(Some("refs/heads/main".into())));
            }
            event => anyhow::bail!("{event:?} rather than a rebase plan"),
        }

        session.send(Command::CheckMarkedBase(on_main.clone()));
        assert!(matches!(
            next(&mut events).await?,
            Event::MarkedBaseChecked { hash, in_branch: Ok(true) } if hash == on_main
        ));

        git(dir.path(), &["switch", "-q", "main"])?;
        session.send(Command::CheckMarkedBase(on_topic.clone()));
        assert!(matches!(
            next(&mut events).await?,
            Event::MarkedBaseChecked { hash, in_branch: Ok(false) } if hash == on_topic
        ));
        Ok(())
    }

    #[tokio::test]
    async fn reads_writes_and_resolves_a_conflicted_file() -> Result<()> {
        let dir = repo_with_file("base\n", "base\n")?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("file1"), "theirs\n")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        std::fs::write(dir.path().join("file1"), "ours\n")?;
        git(dir.path(), &["commit", "-q", "-am", "ours"])?;
        assert!(git(dir.path(), &["merge", "topic"]).is_err());
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::LoadConflicts("file1".into()));
        let text = match next(&mut events).await? {
            Event::ConflictsLoaded { path, result } => {
                assert_eq!(path, "file1");
                result.map_err(anyhow::Error::msg)?
            }
            event => anyhow::bail!("{event:?} rather than conflicts"),
        };
        assert!(text.contains("<<<<<<<"), "{text}");

        // Still conflicted, as the refresh after it would stage a file with no markers left.
        let content = format!("edited\n{text}");
        session.send(Command::Change(Change::WriteFile {
            path: "file1".into(),
            content: content.clone(),
        }));
        assert!(matches!(
            made(&mut events).await?,
            Event::FileWritten(Ok(()))
        ));
        refreshed(&mut events).await?;
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, content);

        session.send(Command::Change(Change::MergeFile {
            path: "file1".into(),
            strategy: MergeStrategy::Ours,
        }));
        assert!(matches!(
            made(&mut events).await?,
            Event::ConflictResolved(Ok(()))
        ));
        assert_eq!(index(&dir)?, "ours\n");
        refreshed(&mut events).await?;

        std::fs::write(dir.path().join("file1"), "edited\n")?;
        let stop = Repo::open(dir.path())?
            .stop()
            .context("nothing is under way")?;
        session.send(Command::FindUnstaged(stop.clone()));
        match next(&mut events).await? {
            Event::UnstagedFound {
                stop: found,
                result,
            } => {
                assert_eq!(found, stop);
                assert_eq!(result, Ok(vec!["file1".into()]));
            }
            event => anyhow::bail!("{event:?} rather than unstaged files"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn says_when_the_conflicts_it_stopped_for_are_resolved() -> Result<()> {
        let dir = repo_with_file("base\n", "base\n")?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("file1"), "theirs\n")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        std::fs::write(dir.path().join("file1"), "ours\n")?;
        git(dir.path(), &["commit", "-q", "-am", "ours"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::Merge {
                branch: "topic".into(),
                variant: poorgit_git::MergeVariant::Regular,
            },
            accepted: Vec::new(),
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started("Merge")));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased {
                result: Err(RebaseFailure::Conflicts { .. }),
                ..
            }
        ));
        let snapshot = refreshed(&mut events).await?;
        assert!(snapshot.files.iter().any(File::has_merge_conflicts));

        std::fs::write(dir.path().join("file1"), "both\n")?;
        git(dir.path(), &["add", "file1"])?;
        session.send(Command::Refresh);
        refreshed(&mut events).await?;
        assert!(matches!(
            next(&mut events).await?,
            Event::ConflictsResolved(stop) if stop.operation == Operation::Merge
        ));
        Ok(())
    }

    #[tokio::test]
    async fn continues_nothing_that_has_moved_on_since_it_asked() -> Result<()> {
        let dir = repo_with_file("base\n", "base\n")?;
        let git = |args: &[&str]| git(dir.path(), args);
        let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
        git(&["switch", "-q", "-c", "topic"])?;
        for (file, content) in [("file1", "one\n"), ("file1", "two\n"), ("file2", "three\n")] {
            write(file, content)?;
            git(&["add", file])?;
            git(&["commit", "-q", "-m", content])?;
        }
        git(&["switch", "-q", "main"])?;
        write("file1", "ours\n")?;
        git(&["commit", "-q", "-am", "ours"])?;
        git(&["switch", "-q", "topic"])?;
        git(&["rebase", "-q", "main"]).expect_err("conflicts");
        write("file1", "resolved\n")?;
        git(&["add", "file1"])?;

        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let rebase = |op| {
            session.send(Command::Change(Change::Rebase {
                op,
                accepted: Vec::new(),
                head: None,
            }));
        };
        rebase(RebaseOp::Step(Operation::Rebase, OperationStep::Continue));
        assert!(matches!(
            done(&mut events).await?,
            Event::Rebased {
                result: Err(RebaseFailure::Conflicts { .. }),
                ..
            }
        ));
        refreshed(&mut events).await?;
        let todo = dir.path().join(".git/rebase-merge/git-rebase-todo");
        std::fs::write(
            &todo,
            std::fs::read_to_string(&todo)?.replace("pick", "edit"),
        )?;
        write("file1", "resolved again\n")?;
        session.send(Command::Refresh);
        let stop = match done(&mut events).await? {
            Event::ConflictsResolved(stop) => stop,
            event => anyhow::bail!("{event:?} rather than resolved conflicts"),
        };

        // Continued elsewhere, to the `edit`.
        git(&["-c", "core.editor=true", "rebase", "--continue"])?;
        let head = git(&["rev-parse", "HEAD"])?;
        write("file2", "changed\n")?;
        rebase(RebaseOp::StageAndContinue {
            stop,
            stage: vec!["file2".into()],
        });
        assert!(matches!(
            done(&mut events).await?,
            Event::Rebased { result: Err(RebaseFailure::Failed(error)), .. }
                if error.starts_with("Not continued")
        ));
        assert_eq!(git(&["rev-parse", "HEAD"])?, head);
        assert_eq!(git(&["status", "--porcelain"])?, " M file2\n");
        assert!(todo.exists(), "still at the `edit`");
        Ok(())
    }

    /// Has a session make the change that `start` readies, which stops for conflicts in `file1`
    /// that `topic` has with `main`, resolves them beside an untracked file, changes `file1` to
    /// `fixed`, if given, and continues with what is unstaged. Gives that, `git status` and the
    /// file committed.
    async fn continued(
        start: fn(&Path) -> Result<RebaseOp>,
        fixed: Option<&str>,
    ) -> Result<(Vec<BString>, String, String)> {
        let dir = repo_with_file("base", "base")?;
        let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        write("file1", "theirs")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        write("file1", "ours")?;
        git(dir.path(), &["commit", "-q", "-am", "ours"])?;
        let op = start(dir.path())?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let rebase = |op| {
            session.send(Command::Change(Change::Rebase {
                op,
                accepted: Vec::new(),
                head: None,
            }));
        };
        rebase(op);
        assert!(matches!(
            done(&mut events).await?,
            Event::Rebased {
                result: Err(RebaseFailure::Conflicts { .. }),
                ..
            }
        ));
        refreshed(&mut events).await?;

        write("untracked", "precious")?;
        write("file1", "resolved")?;
        session.send(Command::Refresh);
        let stop = match done(&mut events).await? {
            Event::ConflictsResolved(stop) => stop,
            event => anyhow::bail!("{event:?} rather than resolved conflicts"),
        };
        if let Some(fixed) = fixed {
            write("file1", fixed)?;
        }
        session.send(Command::FindUnstaged(stop.clone()));
        let stage = match done(&mut events).await? {
            Event::UnstagedFound { result, .. } => result.map_err(anyhow::Error::msg)?,
            event => anyhow::bail!("{event:?} rather than unstaged files"),
        };
        rebase(RebaseOp::StageAndContinue {
            stop,
            stage: stage.clone(),
        });
        assert!(matches!(
            done(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        Ok((
            stage,
            git(dir.path(), &["status", "--porcelain"])?,
            git(dir.path(), &["show", "HEAD:file1"])?,
        ))
    }

    #[tokio::test]
    async fn continues_without_committing_untracked_files() -> Result<()> {
        let merge: fn(&Path) -> Result<RebaseOp> = |_| {
            Ok(RebaseOp::Merge {
                branch: "topic".into(),
                variant: poorgit_git::MergeVariant::Regular,
            })
        };
        // Continuing past the first of two commits that conflict.
        let rebase: fn(&Path) -> Result<RebaseOp> = |path| {
            std::fs::write(path.join("file1"), "ours again")?;
            git(path, &["commit", "-q", "-am", "ours again"])?;
            assert!(git(path, &["rebase", "topic"]).is_err());
            std::fs::write(path.join("file1"), "first")?;
            git(path, &["add", "file1"])?;
            Ok(RebaseOp::Step(Operation::Rebase, OperationStep::Continue))
        };
        for start in [merge, rebase] {
            let (staged, status, committed) = continued(start, None).await?;
            assert_eq!(staged, [""; 0]);
            assert_eq!(status, "?? untracked\n");
            assert_eq!(committed, "resolved");

            let (staged, status, committed) = continued(start, Some("fixed")).await?;
            assert_eq!(staged, ["file1"]);
            assert_eq!(status, "?? untracked\n");
            assert_eq!(committed, "fixed");
        }
        Ok(())
    }

    #[tokio::test]
    async fn aborts_a_squash_merge_whose_changes_are_all_discarded() -> Result<()> {
        let dir = repo_with_file("base\n", "base\n")?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("file1"), "theirs\n")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::SquashMerge {
                branch: "topic".into(),
                message: "squashed".into(),
                commit: false,
            },
            accepted: Vec::new(),
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started(_)));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        let snapshot = refreshed(&mut events).await?;
        assert_eq!(snapshot.operation, Some(Operation::SquashMerge));

        session.send(Command::Change(Change::Discard {
            op: DiscardOp::Files {
                discards: poorgit_git::Discards::All,
                files: snapshot.files.clone(),
                directories: Vec::new(),
            },
            accepted: Vec::new(),
        }));
        assert!(matches!(next(&mut events).await?, Event::Started(_)));
        assert!(matches!(
            next(&mut events).await?,
            Event::Discarded { result: Ok(_), .. }
        ));
        refreshed(&mut events).await?;
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Merge/Rebase: abort")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased {
                op: RebaseOp::Step(Operation::SquashMerge, OperationStep::Abort),
                result: Ok(()),
            }
        ));
        assert_eq!(refreshed(&mut events).await?.operation, None);
        Ok(())
    }

    #[tokio::test]
    async fn answers_and_cancels_credential_requests() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let shared = session.shared.clone();
        let (answered, answers) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..3 {
                if answered
                    .send(shared.ask_for_credential(Credential::Password))
                    .is_err()
                {
                    return;
                }
            }
        });

        assert!(matches!(
            next(&mut events).await?,
            Event::CredentialRequested(Credential::Password)
        ));
        session.send(Command::AnswerCredential("secret".into()));
        assert_eq!(
            answers.recv_timeout(Duration::from_secs(5))?,
            Some("secret".into())
        );

        // The second request is cancelled when the session is dropped, and the third arrives
        // after it is gone.
        assert!(matches!(
            next(&mut events).await?,
            Event::CredentialRequested(Credential::Password)
        ));
        drop(session);
        for _ in 0..2 {
            assert_eq!(answers.recv_timeout(Duration::from_secs(5))?, None);
        }
        Ok(())
    }

    #[tokio::test]
    async fn syncs_with_a_remote_and_reports_pre_push_hooks() -> Result<()> {
        let upstream = tempfile::tempdir()?;
        git(upstream.path(), &["init", "-q", "--bare", "-b", "main"])?;
        let dir = repo_with_commits(1)?;
        let url = upstream.path().to_string_lossy().into_owned();
        git(dir.path(), &["remote", "add", "origin", &url])?;

        #[cfg(unix)]
        {
            let hook = dir.path().join(".git/hooks/pre-push");
            poorgit_git::test_support::write_executable(&hook, "#!/bin/sh\nexit 0\n")?;
        }

        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let push = SyncOp::Push {
            branch: "main".into(),
            lease: None,
            target: poorgit_git::PushTarget::New(poorgit_git::NewUpstream {
                remote: "origin".into(),
                branch: "main".into(),
            }),
        };
        session.send(Command::Change(Change::Sync(push.clone())));

        assert!(matches!(next(&mut events).await?, Event::Started("Push")));
        #[cfg(unix)]
        {
            assert!(matches!(next(&mut events).await?, Event::HookStarted));
            assert!(matches!(
                next(&mut events).await?,
                Event::HookFinished { failed: false }
            ));
        }
        match next(&mut events).await? {
            Event::Synced { op, result } => {
                assert_eq!(op, push);
                assert_eq!(result, Ok(()));
            }
            event => anyhow::bail!("{event:?} rather than a sync result"),
        }
        refreshed(&mut events).await?;

        session.send(Command::Change(Change::Sync(SyncOp::Fetch)));
        match made(&mut events).await? {
            Event::Synced { op, result } => {
                assert_eq!(op, SyncOp::Fetch);
                assert_eq!(result, Ok(()));
            }
            event => anyhow::bail!("{event:?} rather than a fetch result"),
        }
        Ok(())
    }

    /// The next `count` events that answer a change.
    async fn answers(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<Event>> {
        let mut answers = Vec::new();
        while answers.len() < count {
            let event = next(events).await?;
            if event.changed_repository() {
                answers.push(event);
            }
        }
        Ok(answers)
    }

    async fn until_exists(path: &Path) -> Result<()> {
        let exists = async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        Ok(tokio::time::timeout(Duration::from_secs(60), exists).await?)
    }

    /// A clone, on `main` and with `other` at the same commit, whose remote's `main` has moved on.
    fn behind_its_remote() -> Result<(tempfile::TempDir, tempfile::TempDir)> {
        let remote = repo_with_commits(1)?;
        let dir = tempfile::tempdir()?;
        let url = remote.path().to_string_lossy();
        git(dir.path(), &["clone", "-q", &url, "."])?;
        git(dir.path(), &["branch", "-q", "--no-track", "other"])?;
        let commit = ["commit", "-q", "--allow-empty", "-m", "new"];
        git(remote.path(), &commit)?;
        Ok((remote, dir))
    }

    /// Has fetches in `dir` make the file `fetching`, then wait for `let_go`.
    fn hold_fetches(dir: &Path) -> Result<()> {
        // Stops too once a failing test has removed the repository.
        let slow = "touch fetching; while [ -e fetching -a ! -e go ]; do sleep 0.02; done; git-upload-pack";
        git(dir, &["config", "remote.origin.uploadpack", slow])?;
        Ok(())
    }

    fn let_go(dir: &Path) -> Result<()> {
        Ok(std::fs::write(dir.join("go"), "")?)
    }

    /// A session of `dir` where `fetching` runs until `let_go`.
    async fn open_held(
        dir: &Path,
        fetching: Command,
    ) -> Result<(Session, UnboundedReceiver<Event>)> {
        hold_fetches(dir)?;
        let (session, events) = open(dir, quiet(), FetchTimes::default())?;
        session.send(fetching);
        until_exists(&dir.join("fetching")).await?;
        Ok((session, events))
    }

    fn pull(branch: &str) -> Command {
        Command::Change(Change::Sync(SyncOp::Pull {
            branch: branch.into(),
            upstream: None,
            reconcile: None,
        }))
    }

    fn create_tag(name: &str) -> Command {
        Command::Change(Change::Tag(TagOp::Create {
            name: name.into(),
            at: None,
            message: String::new(),
        }))
    }

    #[tokio::test]
    async fn makes_changes_in_the_order_sent() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let names: Vec<_> = (0..40).map(|tag| format!("v{tag}")).collect();
        for name in &names {
            session.send(create_tag(name));
        }
        let made: Vec<_> = answers(&mut events, names.len())
            .await?
            .into_iter()
            .filter_map(|event| match event {
                Event::TagDone {
                    op: TagOp::Create { name, .. },
                    result: Ok(()),
                } => Some(name),
                _ => None,
            })
            .collect();
        assert_eq!(made, names);
        Ok(())
    }

    #[tokio::test]
    async fn tells_which_changes_wait_for_a_pull() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(create_tag("v1"));
        session.send(Command::Change(Change::StageAll));
        let_go(dir.path())?;

        let mut told = Vec::new();
        loop {
            match next_of_all(&mut events).await? {
                Event::QueueChanged(Unfinished { running, waiting }) => {
                    let actions = |changes: Vec<SentChange>| {
                        let actions: Vec<_> =
                            (changes.iter()).map(|sent| sent.change.action()).collect();
                        actions.join(", ")
                    };
                    told.push(format!("{} | {}", actions(running), actions(waiting)));
                }
                Event::StagedAll(result) => {
                    assert_eq!(result, Ok(()));
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(
            told,
            [
                "Pull | ",
                "Pull | Create lightweight tag",
                "Pull | Create lightweight tag, Stage all files",
                "Create lightweight tag | Stage all files",
                "Stage all files | ",
                " | ",
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn says_that_a_change_started_once_those_before_it_are_done() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(create_tag("v1"));
        let_go(dir.path())?;

        let mut told = Vec::new();
        loop {
            match next(&mut events).await? {
                Event::Started(action) => told.push(action),
                Event::Synced { result, .. } => {
                    assert_eq!(result, Ok(()));
                    told.push("pulled");
                }
                Event::TagDone { result, .. } => {
                    assert_eq!(result, Ok(()));
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(told, ["Pull", "pulled", "Create lightweight tag"]);
        Ok(())
    }

    fn push_to_origin(branch: &str) -> Command {
        Command::Change(Change::Sync(SyncOp::Push {
            branch: branch.into(),
            lease: None,
            target: poorgit_git::PushTarget::New(poorgit_git::NewUpstream {
                remote: "origin".into(),
                branch: branch.into(),
            }),
        }))
    }

    fn commit(summary: &str) -> Command {
        Command::Change(Change::Commit(CommitOp::Commit {
            summary: summary.into(),
            description: String::new(),
            skip_hooks: false,
        }))
    }

    /// What answered or cancelled each change until `count` are, by `Change::name`, those
    /// cancelled together in one.
    async fn outcomes(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<String>> {
        let mut outcomes = Vec::new();
        let mut seen = 0;
        while seen < count {
            let event = next(events).await?;
            if let Event::Cancelled(Cancelled { after, changes, .. }) = &event {
                seen += changes.len();
                let names: Vec<_> = changes.iter().map(Change::name).collect();
                outcomes.push(format!("{after} cancelled {}", names.join(", ")));
            } else if event.changed_repository() {
                seen += 1;
                let went = if event.is_failure() { "failed" } else { "done" };
                outcomes.push(went.into());
            }
        }
        Ok(outcomes)
    }

    #[tokio::test]
    async fn cancels_the_push_of_a_commit_that_fails_but_not_of_another_branch() -> Result<()> {
        let (remote, dir) = behind_its_remote()?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(commit("with nothing staged"));
        session.send(push_to_origin("main"));
        session.send(push_to_origin("other"));
        let_go(dir.path())?;

        assert_eq!(
            outcomes(&mut events, 4).await?,
            [
                "done",
                "failed",
                "Commit \"with nothing staged\" cancelled Push main",
                "done"
            ]
        );
        let pushed = git(remote.path(), &["branch", "--list", "other"])?;
        assert_eq!(pushed.trim(), "other");
        Ok(())
    }

    #[tokio::test]
    async fn commits_nothing_on_the_branch_that_a_checkout_failed_to_leave() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        std::fs::write(dir.path().join("new"), "new\n")?;
        git(dir.path(), &["add", "new"])?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(Command::Change(Change::Branch(BranchOp::Create {
            name: "other".into(),
            base: None,
        })));
        session.send(commit("on the other branch"));
        let_go(dir.path())?;

        assert_eq!(
            outcomes(&mut events, 3).await?,
            [
                "done",
                "failed",
                "Create branch other cancelled Commit \"on the other branch\""
            ]
        );
        let subject = git(dir.path(), &["log", "-1", "--format=%s"])?;
        assert_eq!(subject.trim(), "new");
        Ok(())
    }

    /// The ids of the changes that run or wait, once `count` do.
    async fn unfinished(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<u64>> {
        loop {
            if let Event::QueueChanged(Unfinished { running, waiting }) =
                next_of_all(events).await?
                && running.len() + waiting.len() == count
            {
                return Ok(running.iter().chain(&waiting).map(|sent| sent.id).collect());
            }
        }
    }

    #[tokio::test]
    async fn stops_a_fetch_and_goes_on_to_what_waited() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) =
            open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
        session.send(create_tag("v1"));
        let [fetch, _] = unfinished(&mut events, 2).await?[..] else {
            anyhow::bail!("two were sent");
        };
        session.send(Command::Cancel(fetch));

        let done = answers(&mut events, 2).await?;
        assert!(
            matches!(
                done[..],
                [
                    Event::Synced {
                        result: Err(SyncFailure::Stopped),
                        ..
                    },
                    Event::TagDone { result: Ok(()), .. }
                ]
            ),
            "{done:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn starts_what_waited_only_for_a_change_cancelled() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) =
            open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
        session.send(create_tag("v1"));
        session.send(Command::Change(Change::StageAll));
        let [_, tag, _] = unfinished(&mut events, 3).await?[..] else {
            anyhow::bail!("three were sent");
        };
        session.send(Command::Cancel(tag));

        let tag = "Create lightweight tag v1";
        assert_eq!(
            outcomes(&mut events, 2).await?,
            [format!("{tag} cancelled {tag}"), "done".into()],
            "while the fetch is held"
        );
        let_go(dir.path())?;
        assert_eq!(outcomes(&mut events, 1).await?, ["done"]);
        assert_eq!(git(dir.path(), &["tag"])?, "");
        Ok(())
    }

    /// A repository on `main` with a change to `file` in the way of checking out `other`, and a
    /// session of it where that checkout asks about it, with a commit and a tag waiting.
    async fn asked_about_a_checkout()
    -> Result<(tempfile::TempDir, Session, UnboundedReceiver<Event>, u64)> {
        let (_remote, dir) = behind_its_remote()?;
        let write = |content: &str| std::fs::write(dir.path().join("file"), content);
        write("one\n")?;
        git(dir.path(), &["add", "file"])?;
        git(dir.path(), &["commit", "-qm", "on main"])?;
        git(dir.path(), &["checkout", "-q", "other"])?;
        write("other\n")?;
        git(dir.path(), &["add", "file"])?;
        git(dir.path(), &["commit", "-qm", "on other"])?;
        git(dir.path(), &["checkout", "-q", "main"])?;
        write("changed\n")?;
        std::fs::write(dir.path().join("staged"), "staged\n")?;
        git(dir.path(), &["add", "staged"])?;
        let (session, mut events) =
            open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
        session.send(create_tag("first"));
        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "other".into(),
        ))));
        session.send(commit("meant for the other branch"));
        session.send(create_tag("v1"));
        let_go(dir.path())?;
        loop {
            if let Event::Asked { question, event } = next(&mut events).await? {
                assert!(
                    matches!(
                        *event,
                        Event::BranchDone {
                            result: Err(BranchFailure::ChangesInTheWay { .. }),
                            ..
                        }
                    ),
                    "{event:?}"
                );
                return Ok((dir, session, events, question));
            }
        }
    }

    #[tokio::test]
    async fn makes_an_answer_before_what_waited_for_it() -> Result<()> {
        let (dir, session, mut events, question) = asked_about_a_checkout().await?;
        let main = git(dir.path(), &["rev-parse", "main"])?;
        session.send(Command::Answer {
            question,
            change: Some(Change::Branch(BranchOp::Create {
                name: "new".into(),
                base: None,
            })),
        });
        assert_eq!(outcomes(&mut events, 3).await?, ["done", "done", "done"]);
        assert_eq!(head(&dir)?, "new");
        assert_eq!(git(dir.path(), &["rev-parse", "main"])?, main);
        assert_eq!(git(dir.path(), &["tag", "--points-at", "new"])?, "v1\n");
        Ok(())
    }

    #[tokio::test]
    async fn goes_on_once_a_question_is_declined() -> Result<()> {
        let (dir, session, mut events, question) = asked_about_a_checkout().await?;
        let main = git(dir.path(), &["rev-parse", "main"])?;
        session.send(Command::Answer {
            question,
            change: None,
        });
        assert_eq!(
            outcomes(&mut events, 2).await?,
            [
                "Checkout branch other cancelled Commit \"meant for the other branch\"",
                "done"
            ]
        );
        assert_eq!(git(dir.path(), &["rev-parse", "main"])?, main);
        assert_eq!(git(dir.path(), &["tag"])?, "first\nv1\n");
        Ok(())
    }

    #[test]
    fn quits_without_an_answer() -> Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        let (dir, session, ..) = runtime.block_on(asked_about_a_checkout())?;
        drop(session);
        drop(runtime);
        assert_eq!(git(dir.path(), &["tag"])?, "first\n");
        Ok(())
    }

    #[tokio::test]
    async fn queues_nothing_sent_in_answer_to_the_last_change() -> Result<()> {
        let dir = repo_with_commits(1)?;
        isolate();
        let (told, mut events) = mpsc::unbounded_channel();
        let repo = Repo::open(dir.path())?;
        let session = Session::open(repo, quiet(), FetchTimes::default(), move |event| {
            let answers = matches!(event, Event::TagDone { .. });
            told.send(event).ok();
            if answers {
                // Long enough for the next change to be sent before this returns.
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        session.send(create_tag("v1"));
        while !matches!(next(&mut events).await?, Event::TagDone { .. }) {}
        session.send(Command::Change(Change::StageAll));
        loop {
            match next_of_all(&mut events).await? {
                Event::QueueChanged(Unfinished { waiting, .. }) if !waiting.is_empty() => {
                    anyhow::bail!("{waiting:?} waits for nothing")
                }
                Event::StagedAll(result) => {
                    assert_eq!(result, Ok(()));
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn goes_on_to_the_next_change_after_one_that_panics() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) =
            open_with(dir.path(), quiet(), FetchTimes::default(), |event| {
                if matches!(event, Event::TagDone { .. }) {
                    std::thread::sleep(Duration::from_millis(100));
                    panic!("as the test has it");
                }
            })?;
        session.send(create_tag("v1"));
        session.send(Command::Change(Change::StageAll));
        let done = answers(&mut events, 1).await?;
        assert!(matches!(done[..], [Event::StagedAll(Ok(()))]), "{done:?}");
        Ok(())
    }

    /// The tags made of two sent while everything is being staged, once the session is closed, by
    /// `leave` first.
    fn tags_made_once_left(leave: impl FnOnce(&Session)) -> Result<String> {
        let dir = repo_with_commits(1)?;
        let runtime = tokio::runtime::Runtime::new()?;
        let (started, has_started) = std::sync::mpsc::channel();
        let (session, _events) = runtime.block_on(async {
            let (session, events) =
                open_with(dir.path(), quiet(), FetchTimes::default(), move |event| {
                    if matches!(event, Event::StagedAll(_)) {
                        started.send(()).ok();
                        std::thread::sleep(Duration::from_millis(200));
                    }
                })?;
            session.send(Command::Change(Change::StageAll));
            for name in ["v1", "v2"] {
                session.send(create_tag(name));
            }
            anyhow::Ok((session, events))
        })?;
        has_started.recv_timeout(Duration::from_secs(60))?;
        leave(&session);
        drop(session);
        drop(runtime);
        git(dir.path(), &["tag"])
    }

    #[test]
    fn quits_once_the_changes_sent_are_made() -> Result<()> {
        assert_eq!(tags_made_once_left(|_| {})?, "v1\nv2\n");
        Ok(())
    }

    #[test]
    fn quits_without_the_changes_dropped() -> Result<()> {
        assert_eq!(
            tags_made_once_left(|session| session.send(Command::DropWaiting))?,
            ""
        );
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_only_once_a_pull_is_done() -> Result<()> {
        let (remote, dir) = behind_its_remote()?;
        let before = git(dir.path(), &["rev-parse", "other"])?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "other".into(),
        ))));
        // Long enough for a checkout that doesn't wait.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(head(&dir)?, "main");
        let_go(dir.path())?;

        let done = answers(&mut events, 2).await?;
        assert!(
            matches!(
                &done[..],
                [
                    Event::Synced { result: Ok(()), .. },
                    Event::BranchDone { result: Ok(()), .. }
                ]
            ),
            "{done:?}"
        );
        assert_eq!(head(&dir)?, "other");
        assert_eq!(git(dir.path(), &["rev-parse", "other"])?, before);
        assert_eq!(
            git(dir.path(), &["rev-parse", "main"])?,
            git(remote.path(), &["rev-parse", "main"])?
        );
        Ok(())
    }

    #[tokio::test]
    async fn pulls_into_no_branch_but_the_one_asked_for() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let before = git(dir.path(), &["rev-parse", "other"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "other".into(),
        ))));
        session.send(pull("main"));

        let done = answers(&mut events, 2).await?;
        let Some(Event::Synced { result, .. }) = done.last() else {
            anyhow::bail!("{done:?} rather than a pull last");
        };
        let refused = "Cannot pull 'main', as it is no longer checked out";
        assert_eq!(result, &Err(SyncFailure::Failed(refused.into())));
        assert_eq!(git(dir.path(), &["rev-parse", "other"])?, before);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commits_while_a_push_runs() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let hook = dir.path().join(".git/hooks/pre-push");
        let slow =
            "#!/bin/sh\ntouch pushing\nwhile [ -e pushing -a ! -e go ]; do sleep 0.02; done\n";
        poorgit_git::test_support::write_executable(&hook, slow)?;
        std::fs::write(dir.path().join("new"), "new\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(push_to_origin("other"));
        until_exists(&dir.path().join("pushing")).await?;
        session.send(Command::Change(Change::StageAll));
        session.send(commit("meanwhile"));
        let local = answers(&mut events, 2).await?;
        assert!(
            matches!(
                &local[..],
                [
                    Event::StagedAll(Ok(())),
                    Event::Committed { result: Ok(()), .. }
                ]
            ),
            "{local:?}"
        );
        let_go(dir.path())?;
        let pushed = answers(&mut events, 1).await?;
        assert!(
            matches!(&pushed[..], [Event::Synced { result: Ok(()), .. }]),
            "{pushed:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn stashes_and_applies_once_what_it_loses_is_accepted() -> Result<()> {
        let dir = repo_with_file("one\n", "one\n")?;
        std::fs::write(dir.path().join("ignored"), "stashed\n")?;
        git(dir.path(), &["add", "ignored"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let push = StashOp::Push {
            kind: poorgit_git::StashKind::Tracked,
            message: "wip".into(),
        };
        session.send(Command::Change(Change::Stash {
            op: push.clone(),
            accepted: Vec::new(),
        }));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Stash all changes")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::StashDone { op, result: Ok(losses) } if op == push && losses.is_empty()
        ));
        refreshed(&mut events).await?;

        // Recreate the file as ignored so applying the stash would overwrite it.
        std::fs::write(dir.path().join(".git/info/exclude"), "ignored\n")?;
        std::fs::write(dir.path().join("ignored"), "mine\n")?;
        let hash = git(dir.path(), &["rev-parse", "stash@{0}"])?
            .trim()
            .to_owned();
        let apply = StashOp::Apply(hash);
        session.send(Command::Change(Change::Stash {
            op: apply.clone(),
            accepted: Vec::new(),
        }));
        let losses = match next(&mut events).await? {
            Event::StashDone {
                op,
                result: Ok(losses),
            } => {
                assert_eq!(op, apply);
                losses
            }
            event => anyhow::bail!("{event:?} rather than what applying loses"),
        };
        assert_eq!(losses, [DiscardLoss::Ignored(vec!["ignored".into()])]);

        session.send(Command::Change(Change::Stash {
            op: apply.clone(),
            accepted: losses,
        }));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Apply stash")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::StashDone { op, result: Ok(losses) } if op == apply && losses.is_empty()
        ));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("ignored"))?,
            "stashed\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn creates_and_deletes_tags() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["config", "tag.gpgSign", "false"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let create = TagOp::Create {
            name: "v1.0".into(),
            at: None,
            message: String::new(),
        };
        session.send(Command::Change(Change::Tag(create.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == create
        ));
        assert_eq!(git(dir.path(), &["tag", "--list"])?, "v1.0\n");
        refreshed(&mut events).await?;

        let delete = TagOp::Delete("v1.0".into());
        session.send(Command::Change(Change::Tag(delete.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == delete
        ));
        assert_eq!(git(dir.path(), &["tag", "--list"])?, "");
        Ok(())
    }

    #[tokio::test]
    async fn adds_a_submodule() -> Result<()> {
        let upstream = repo_with_commits(1)?;
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let add = SubmoduleOp::Add {
            name: "lib".into(),
            path: "deps/lib".into(),
            url: upstream.path().to_string_lossy().into_owned(),
        };
        session.send(Command::Change(Change::Submodule(add.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::SubmoduleDone { op, result: Ok(()) } if op == add
        ));
        let snapshot = refreshed(&mut events).await?;
        let [submodule] = &snapshot.submodules[..] else {
            anyhow::bail!("{:?}", snapshot.submodules);
        };
        assert!(submodule.checked_out);
        assert_eq!(submodule.name, "lib");
        Ok(())
    }

    #[tokio::test]
    async fn adds_edits_and_removes_remotes() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let add = RemoteOp::Add {
            name: "origin".into(),
            url: "https://example.com/one.git".into(),
        };
        session.send(Command::Change(Change::Remote(add.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::RemoteDone { op, result: Ok(()) } if op == add
        ));
        refreshed(&mut events).await?;
        assert_eq!(
            git(dir.path(), &["remote", "get-url", "origin"])?.trim(),
            "https://example.com/one.git"
        );

        let edit = RemoteOp::Edit {
            name: "origin".into(),
            new_name: "upstream".into(),
            url: "https://example.com/two.git".into(),
        };
        session.send(Command::Change(Change::Remote(edit.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::RemoteDone { op, result: Ok(()) } if op == edit
        ));
        refreshed(&mut events).await?;
        assert_eq!(
            git(dir.path(), &["remote", "get-url", "upstream"])?.trim(),
            "https://example.com/two.git"
        );

        let remove = RemoteOp::Remove("upstream".into());
        session.send(Command::Change(Change::Remote(remove.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::RemoteDone { op, result: Ok(()) } if op == remove
        ));
        assert_eq!(git(dir.path(), &["remote"])?, "");
        Ok(())
    }

    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    #[derive(Default)]
    struct FakeForge {
        /// None while offline.
        pull_requests: Option<Vec<poorgit_hosting::pull_request::PullRequest>>,
        reviewable: Vec<poorgit_hosting::pull_request::Reviewable>,
        /// The merged pull request of each branch.
        merged: BTreeMap<String, u64>,
        threads: poorgit_hosting::pull_request::Threads,
        reviewed: Mutex<Vec<poorgit_hosting::pull_request::ReviewRequest>>,
        viewed: Mutex<BTreeMap<String, poorgit_hosting::pull_request::ViewedState>>,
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

        fn is_signed_in(&self, _host: &str) -> bool {
            true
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
            pull_request: &poorgit_hosting::pull_request::Reviewable,
        ) -> Result<poorgit_hosting::pull_request::BuildsOn> {
            let id = &pull_request.id;
            let now = self.reviewable.iter().find(|it| it.id == *id);
            let now = now.context("no such pull request")?.clone();
            let of_base = |it: &&poorgit_hosting::pull_request::Reviewable| {
                it.summary.head_ref_name == now.base_ref_name
            };
            Ok(poorgit_hosting::pull_request::BuildsOn {
                open: self.reviewable.iter().filter(of_base).cloned().collect(),
                merged: (self.merged.get(&now.base_ref_name)).map(|number| {
                    poorgit_hosting::pull_request::MergedBase {
                        number: *number,
                        into: "main".into(),
                    }
                }),
                pull_request: now,
            })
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
            lock(&self.viewed).extend(paths.iter().map(|path| (path.clone(), state)));
            Ok(())
        }

        fn image(&self, _repo: &poorgit_hosting::HostedRepo, url: &str) -> Result<Vec<u8>> {
            Ok(url.into())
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
    fn hosted_remote(name: &str, url: &str) -> Result<poorgit_hosting::forge::HostedRemote> {
        Ok(poorgit_hosting::forge::HostedRemote {
            name: name.into(),
            repo: poorgit_hosting::HostedRepo::of_remote(url, &std::collections::BTreeMap::new())?,
        })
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

        session.send(Command::Change(Change::SetGithubBaseRemote(
            "origin".into(),
        )));
        assert!(matches!(
            made(&mut events).await?,
            Event::GithubBaseRemoteSet(Ok(()))
        ));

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

    #[cfg(feature = "reviews")]
    fn reviewable(repo: poorgit_hosting::HostedRepo) -> Reviewable {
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
        let forge = FakeForge {
            reviewable: vec![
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
        let settings = Settings {
            forges: Forges::new(vec![Arc::new(forge)]),
            ..quiet()
        };
        let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
        for (number, expected) in [
            (3, Ok(("release", vec![1, 2, 3]))),
            (
                5,
                Err(
                    "#4 goes into done, the branch of #9, which is merged already. Change its \
                     base to main first",
                ),
            ),
            (
                8,
                Err(
                    "#8 goes into both, the branch of both #6 and #7, so it isn't clear which one \
                     to stack it on",
                ),
            ),
        ] {
            // As it was when it was listed, before it went into another branch.
            let listed = pull_request(number, "old", "main");
            session.send(Command::LoadStackLink(Box::new(listed)));
            let Event::StackLinkLoaded { link, .. } = next(&mut events).await? else {
                anyhow::bail!("no link of #{number}");
            };
            let link = link.map(|link| (link.base.clone(), link.numbers()));
            let expected = expected.map(|(base, numbers)| (base.to_owned(), numbers));
            assert_eq!(link, expected.map_err(ToOwned::to_owned));
        }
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

        session.send(Command::LoadReviews);
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewsLoaded(Ok(Fetched::NoRemotes))
        ));

        git(dir.path(), &["remote", "add", "origin", url])?;
        session.send(Command::LoadReviews);
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewsLoaded(Ok(Fetched::Found(loaded)))
                if loaded.remote == "origin" && loaded.pull_requests == [pr.clone()]
        ));

        session.send(Command::LoadReviewThreads(Box::new(pr.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewThreadsLoaded { id, threads: Ok(loaded) }
                if id == "PR_1" && loaded == threads
        ));

        let request = ReviewRequest {
            pull_request: pr.clone(),
            change: poorgit_hosting::pull_request::ReviewChange::Submit {
                verdict: poorgit_hosting::pull_request::Verdict::Approve,
                summary: "LGTM".into(),
            },
        };
        session.send(Command::Review(Box::new(request.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Reviewed { request: sent, result: Ok(()) } if *sent == request
        ));
        assert_eq!(*lock(&forge.reviewed), [request]);

        session.send(Command::LoadMerges(Box::new(pr.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::MergesLoaded { pull_request, merges: Ok(MergeOffer::Ways(_)) }
                if *pull_request == pr
        ));

        session.send(Command::MarkViewed {
            pull_request: Box::new(pr.clone()),
            paths: vec!["file1".into()],
            viewed: true,
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::MarkedViewed { id, result: Ok(()) } if id == "PR_1"
        ));
        session.send(Command::LoadViewedFiles(Box::new(pr.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::ViewedFilesLoaded { id, viewed: Ok(viewed) }
                if id == "PR_1" && viewed == BTreeMap::from([("file1".into(), ViewedState::Viewed)])
        ));

        session.send(Command::LoadImage {
            repo: pr.repo.clone(),
            url: "https://a.dev/cat".into(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::ImageLoaded { url, image: Ok(image) }
                if url == "https://a.dev/cat" && image == url.as_bytes()
        ));

        session.send(Command::DeleteComment {
            pull_request: Box::new(pr),
            id: "C_1".into(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::CommentDeleted(Ok(()))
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
        let empty_tree = Repo::open(dir.path())?.empty_tree();
        let (session, mut events) =
            order(r#"echo '{"files": [{"path": "'{{ from }}..{{ to }}'"}]}'"#)?;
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
        let head = Repo::open(committed.path())?.head_hash()?;
        let unborn = repo_with_commits(0)?;
        let empty_tree = Repo::open(unborn.path())?.empty_tree();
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
        let title = |loaded: &reviews::Loaded| loaded.pull_requests[0].summary.title.clone();
        let mut told = Vec::new();
        for (now, loads) in [("first", 1), ("second", 2), ("third", 1)] {
            if now == "third" {
                let elsewhere = "git@github.com:me/other.git";
                git(dir.path(), &["remote", "set-url", "origin", elsewhere])?;
            }
            let (session, mut events) = open(dir.path(), settings(now)?, FetchTimes::default())?;
            for _ in 0..loads {
                session.send(Command::LoadReviews);
                loop {
                    match next(&mut events).await? {
                        Event::ReviewsCached(cached) => told.push(("cached", title(&cached))),
                        Event::ReviewsLoaded(Ok(Fetched::Found(loaded))) => {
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
        let commits = reviews::Commits {
            remote: "origin".into(),
            base: new_base,
            head,
        };
        session.send(Command::FetchReviewCommits {
            commits: commits.clone(),
            base_tip: None,
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewCommitsFetched {
                commits: of,
                fetched: Ok(fetched),
            } if of == commits
                && fetched.merge_base == base
                && fetched.history.iter().map(|it| it.hash.as_str()).eq([commits.head.as_str()])
        ));
        let range = (Some(base), commits.head);
        session.send(Command::LoadReviewFiles {
            range: range.clone(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewFilesLoaded { range: listed, files: Ok(files) }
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
        let commits = reviews::Commits {
            remote: "origin".into(),
            base: base.clone(),
            head: head.clone(),
        };
        session.send(Command::FindReviewStart {
            id: "PR_1".into(),
            commits,
            merge_base: base,
            since: first.clone(),
        });
        let start = match next(&mut events).await? {
            Event::ReviewStartFound {
                since,
                start: Ok(start),
                ..
            } if since == first => start,
            event => anyhow::bail!("{event:?}"),
        };
        session.send(Command::LoadReviewFiles {
            range: (Some(start), head),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewFilesLoaded { files: Ok(files), .. }
                if matches!(&files[..], [file] if file.path == "changed")
        ));
        Ok(())
    }

    #[tokio::test]
    async fn commits_and_requests_terminal_when_needed() -> Result<()> {
        let dir = repo_with_file("one\n", "two\n")?;
        git(dir.path(), &["config", "user.name", "poorgit"])?;
        git(dir.path(), &["config", "user.email", "poorgit@example.com"])?;
        git(dir.path(), &["config", "commit.gpgSign", "false"])?;
        git(dir.path(), &["add", "file1"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let commit = CommitOp::Commit {
            summary: "update file1".into(),
            description: String::new(),
            skip_hooks: false,
        };
        session.send(Command::Change(Change::Commit(commit.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::Committed { op, result: Ok(()) } if op == commit
        ));
        refreshed(&mut events).await?;
        assert_eq!(
            git(dir.path(), &["log", "-1", "--format=%s"])?.trim(),
            "update file1"
        );

        session.send(Command::Change(Change::Commit(CommitOp::InEditor {
            message: Some("typed".into()),
            skip_hooks: true,
        })));
        assert!(matches!(
            made(&mut events).await?,
            Event::TerminalRequested(command)
                if command.args == ["commit", "--no-verify", "--edit", "-m", "typed"]
        ));
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Committed {
                op: CommitOp::InEditor { .. },
                result: Ok(()),
            }
        ));
        refreshed(&mut events).await?;

        git(dir.path(), &["config", "tag.gpgSign", "true"])?;
        let lightweight = TagOp::Create {
            name: "light".into(),
            at: None,
            message: String::new(),
        };
        session.send(Command::Change(Change::Tag(lightweight.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == lightweight
        ));
        refreshed(&mut events).await?;

        let tag = TagOp::Create {
            name: "v1".into(),
            at: None,
            message: "notes".into(),
        };
        session.send(Command::Change(Change::Tag(tag.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TerminalRequested(_)
        ));
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == tag
        ));
        refreshed(&mut events).await?;

        git(dir.path(), &["config", "commit.gpgSign", "true"])?;
        let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let reword = RebaseOp::Reword {
            hash: head,
            summary: "reworded".into(),
            description: String::new(),
        };
        session.send(Command::Change(Change::Rebase {
            op: reword.clone(),
            accepted: Vec::new(),
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started(_)));
        assert!(matches!(
            next(&mut events).await?,
            Event::TerminalRequested(_)
        ));
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { op, result: Ok(()) } if op == reword
        ));
        Ok(())
    }

    #[tokio::test]
    async fn compares_a_branch_with_its_main_branch() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let base = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
        std::fs::write(dir.path().join("topic"), "one\ntwo\n")?;
        git(dir.path(), &["add", "topic"])?;
        git(dir.path(), &["commit", "-q", "-m", "topic"])?;
        let tip = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::CompareBranch("topic".into()));
        let Event::BranchCompared {
            branch,
            result: Ok(Some(compared)),
        } = next(&mut events).await?
        else {
            anyhow::bail!("topic compared with main");
        };
        assert_eq!(branch, "topic");
        assert_eq!(
            (
                compared.comparison.merge_base.as_str(),
                compared.comparison.tip.as_str()
            ),
            (base.as_str(), tip.as_str())
        );
        let files: Vec<_> = compared
            .changes
            .files
            .iter()
            .map(|file| &file.path)
            .collect();
        assert_eq!(files, ["topic"]);
        assert_eq!(
            compared.line_counts.get(b"topic".as_bstr()),
            Some(&Some(LineCounts {
                added: 2,
                deleted: 0
            }))
        );

        session.send(Command::CompareBranch("main".into()));
        assert!(matches!(
            next(&mut events).await?,
            Event::BranchCompared { branch, result: Ok(None) } if branch == "main"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn loads_commit_details_builds_patches_and_undoes() -> Result<()> {
        let dir = repo_with_file("one\n", "one\n")?;
        let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let parent = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::LoadCommitMessage {
            id: 1,
            hash: head.clone(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::CommitMessageLoaded { id: 1, hash, result: Ok(message) }
                if hash == head && message.trim() == "file1"
        ));

        session.send(Command::LoadCommitFiles {
            id: 2,
            hash: head.clone(),
            since: None,
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::CommitFilesLoaded { id: 2, hash, result: Ok(changes) }
                if hash == head && changes.files.iter().any(|file| file.path == "file1")
        ));

        session.send(Command::FindCommit("HEAD~1".into()));
        assert!(matches!(
            next(&mut events).await?,
            Event::CommitNamed { name, result: Ok(hash) } if name == "HEAD~1" && hash == parent
        ));
        session.send(Command::FindCommit("nope".into()));
        assert!(matches!(
            next(&mut events).await?,
            Event::CommitNamed { result: Err(error), .. }
                if error == "There is no commit called 'nope'"
        ));

        session.send(Command::LoadCommitFiles {
            id: 3,
            hash: parent.clone(),
            since: Some(head.clone()),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::CommitFilesLoaded { id: 3, hash, result: Ok(changes) }
                if hash == parent && changes.parent.as_ref() == Some(&head)
                    && changes.files.iter().any(|file| file.short_status == *b"D ")
        ));

        for from in [Some(parent.clone()), None] {
            let diff = CountedDiff {
                range: (from, head.clone()),
                ignore_whitespace: false,
                rename_threshold: 50,
                hides_generated: false,
            };
            session.send(Command::CountLines(diff.clone()));
            assert!(matches!(
                next(&mut events).await?,
                Event::LinesCounted { diff: counted, result: Ok(counts) }
                    if counted == diff && counts.contains_key(b"file1".as_bstr())
            ));
        }

        let mut patch = CustomPatch::new(head.clone(), true);
        patch.set_file("file1", true);
        session.send(Command::ReadText(crate::TextToCopy::Patch(patch)));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Copy patch to clipboard")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::TextRead { what: "Patch", result: Ok(text) } if text.contains("file1")
        ));

        session.send(Command::FindFixupBase);
        assert!(matches!(
            next(&mut events).await?,
            Event::FixupBaseFound(Err(error)) if error == "No changed files"
        ));

        session.send(Command::Change(Change::Undo {
            step: undo::Step::SoftReset(parent.clone()),
            redo: false,
            head: None,
        }));
        assert!(matches!(
            made(&mut events).await?,
            Event::Undone {
                redo: false,
                result: Ok(()),
            }
        ));
        assert_eq!(git(dir.path(), &["rev-parse", "HEAD"])?.trim(), parent);
        Ok(())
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
            hides_generated: None,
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
            session.send(Command::WriteComment {
                on,
                text: "note".into(),
            });
            let comment = match next(&mut events).await? {
                Event::CommentWritten(Ok(comment)) => comment,
                event => anyhow::bail!("expected CommentWritten, got {event:?}"),
            };
            assert_eq!(comment.text, "note");

            session.send(Command::FindAgents);
            assert!(matches!(
                next(&mut events).await?,
                Event::AgentsFound(found)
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
            hides_generated: None,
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
        let all_branches = Source::AllBranchesLog("git log --all --format='%s and more'".into());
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
        let head = Repo::open(dir.path())?.head_hash()?;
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
                hides_generated: None,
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
        let last = Repo::open(dir.path())?.head_hash()?;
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
                    hides_generated: hides.then(|| "press x".to_owned()),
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
                hides_generated: None,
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
            session.send(Command::LoadReviews);
            assert!(matches!(
                next(&mut events).await?,
                Event::ReviewsLoaded(Err(error)) if error.contains("disabled")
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
            session.send(Command::WriteComment {
                on: DiffSelection::Changes(Vec::new()),
                text: "hi".into(),
            });
            assert!(matches!(
                next(&mut events).await?,
                Event::CommentWritten(Err(error)) if error.contains("disabled")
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
        let commands = [
            Command::LoadReviews,
            Command::FetchReviewCommits {
                commits: commits.clone(),
                base_tip: None,
            },
            Command::LoadReviewConflicts(commits.clone()),
            Command::LoadReviewThreads(pull_request.clone()),
            Command::DeleteComment {
                pull_request: pull_request.clone(),
                id: "C_1".into(),
            },
            Command::LoadMerges(pull_request.clone()),
            Command::LoadStackLink(pull_request.clone()),
            Command::Review(Box::new(ReviewRequest {
                pull_request: (*pull_request).clone(),
                change: poorgit_hosting::pull_request::ReviewChange::ChangeBase("main".into()),
            })),
            Command::LoadReviewFiles {
                range: (Some(commits.base.clone()), commits.head.clone()),
            },
            Command::FindReviewStart {
                id: pull_request.id.clone(),
                merge_base: commits.head.clone(),
                commits: commits.clone(),
                since: commits.head.clone(),
            },
            Command::LoadViewedFiles(pull_request.clone()),
            Command::LoadImage {
                repo,
                url: "https://a.dev/cat".into(),
            },
            Command::MarkViewed {
                pull_request,
                paths: vec!["file1".into()],
                viewed: true,
            },
        ];
        for command in commands {
            session.send(command.clone());
            let refusal = match next(&mut events).await? {
                Event::ReviewsLoaded(Err(error))
                | Event::CommentDeleted(Err(error))
                | Event::ReviewCommitsFetched {
                    fetched: Err(error),
                    ..
                }
                | Event::ReviewConflictsLoaded {
                    files: Err(error), ..
                }
                | Event::ReviewThreadsLoaded {
                    threads: Err(error),
                    ..
                }
                | Event::MergesLoaded {
                    merges: Err(error), ..
                }
                | Event::StackLinkLoaded {
                    link: Err(error), ..
                }
                | Event::Reviewed {
                    result: Err(error), ..
                }
                | Event::ReviewFilesLoaded {
                    files: Err(error), ..
                }
                | Event::ReviewStartFound {
                    start: Err(error), ..
                }
                | Event::ViewedFilesLoaded {
                    viewed: Err(error), ..
                }
                | Event::ImageLoaded {
                    image: Err(error), ..
                }
                | Event::MarkedViewed {
                    result: Err(error), ..
                } => error,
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
}
