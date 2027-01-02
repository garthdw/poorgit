//! A repository open in a frontend: it takes commands and answers with events.

pub(crate) mod background_fetch;
pub(crate) mod queue;
#[cfg(feature = "reviews")]
mod viewed_marks;
pub(crate) mod workflow;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::Duration;

#[cfg(feature = "agents")]
use poorgit_agents::Agents;
use poorgit_config as config;
use poorgit_git::bstr::ByteSlice;
use poorgit_git::command_log::{CommandLog, Logged};
use poorgit_git::{
    Commands, Credential, GitCommand, Head, Operation, OperationStep, Repo, Stopper,
};
use poorgit_renderer::speaks_osc1717;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior};

#[cfg(feature = "agents")]
use crate::agents;
use crate::background_fetch::{BackgroundFetch, FetchTimes};
use crate::bisect;
use crate::branches::{self, BranchOp, Checkout};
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
    #[cfg(feature = "pull-requests")]
    pull_requests: pull_requests::Follower,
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
    #[cfg(feature = "reviews")]
    viewed_marks: viewed_marks::ViewedMarks,
    on_event: Arc<OnEvent>,
    runtime: Handle,
    /// Whether a refresh reads only the first commits.
    limit_commits: AtomicBool,
    /// The refresh that is waiting to start, if any, which any refresh asked for meanwhile can join:
    /// timer ticks pile up while a command in the terminal holds the repository.
    queued_refresh: Mutex<Option<Locks>>,
    /// How many times the frontend has asked for everything to be read again.
    readings: AtomicU64,
    /// Told after each refresh.
    refreshed: Notify,
    /// Told whenever work that quitting waits for may have changed.
    settling: Settling,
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
            graph_symbols,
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
        let on_event: Arc<OnEvent> = Arc::new(on_event);
        let log = CommandLog::new({
            let on_event = on_event.clone();
            move |logged| on_event(Event::CommandLogged(logged))
        });
        let repo = repo.logging_to(log.clone());
        let commands = repo.commands();
        let workdir = repo.workdir().to_owned();
        let credential_answer = Arc::default();
        let terminal_answer = Arc::default();
        let head_repo = Arc::new(Mutex::new(repo.clone()));
        let diffs = Arc::new(Diffs::new(
            commands.clone(),
            head_repo.clone(),
            DiffLook {
                background,
                graph_symbols,
                tab_width,
                wrap_diffs,
            },
            on_event.clone(),
        ));
        #[cfg(feature = "reviews")]
        let reviews = (capabilities.reviews)
            .then(|| Reviews::new(forges.clone(), services.clone(), review_cache, log.clone()));
        #[cfg(feature = "pull-requests")]
        let pull_requests = pull_requests::Follower::new(forges, services, pull_request_cache, log);
        let shared = Arc::new(Shared {
            head_repo,
            repo: Mutex::new(repo),
            commands,
            git: Mutex::new(Arc::new(git)),
            capabilities,
            #[cfg(feature = "pull-requests")]
            pull_requests,
            #[cfg(feature = "agents")]
            agents,
            sequence_editor,
            changes: Mutex::default(),
            background_fetch: BackgroundFetch::default(),
            diffs,
            #[cfg(feature = "reviews")]
            reviews,
            #[cfg(feature = "reviews")]
            viewed_marks: viewed_marks::ViewedMarks::default(),
            on_event,
            runtime: Handle::current(),
            limit_commits: AtomicBool::new(true),
            queued_refresh: Mutex::default(),
            readings: AtomicU64::default(),
            refreshed: Notify::new(),
            settling: Settling::default(),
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
                    shared.log_error(format!("Error watching the repository: {error:#}"));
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

    /// The repository's commands, for a frontend to run some itself. What they change goes in the
    /// session's command log.
    pub fn commands(&self) -> &Commands {
        &self.shared.commands
    }

    /// Which optional subsystems this session has enabled.
    pub fn capabilities(&self) -> Capabilities {
        self.shared.capabilities
    }

    /// Waits until the marks on viewed files that are held back are sent, for a frontend that quits
    /// without waiting for the runtime's threads.
    #[cfg(feature = "reviews")]
    pub fn finish_viewed_marks(&self) {
        self.shared.viewed_marks.finish();
    }

    /// Stops background timers, hurries marks on viewed files, and waits until running changes
    /// and viewed marks settle, calling `on_update` whenever the remaining items change.
    pub fn finish(&self, mut on_update: impl FnMut(&[String])) {
        self.stop_background();
        let mut shown = Vec::new();
        #[cfg(feature = "reviews")]
        let mut viewed_deadline = None;
        loop {
            let seen = self.shared.settling.generation();
            #[cfg(feature = "reviews")]
            let (items, timeout) = {
                let mut items = self.shared.running_names();
                let timeout = if self.shared.viewed_marks.is_sending() {
                    let now = std::time::Instant::now();
                    let deadline =
                        *viewed_deadline.get_or_insert_with(|| now + viewed_marks::FINISH_TIMEOUT);
                    (now < deadline).then(|| {
                        items.push("saving viewed files".into());
                        deadline.saturating_duration_since(now)
                    })
                } else {
                    None
                };
                (items, timeout)
            };
            #[cfg(not(feature = "reviews"))]
            let (items, timeout) = (self.shared.running_names(), None);
            if items.is_empty() {
                break;
            }
            if items != shown {
                on_update(&items);
                shown = items;
            }
            self.shared.settling.wait_since(seen, timeout);
        }
    }

    /// Stops background timers and hurries marks on viewed files.
    fn stop_background(&self) {
        for timer in &self.timers {
            timer.abort();
        }
        #[cfg(feature = "reviews")]
        self.shared.viewed_marks.hurry();
    }

    pub fn send(&self, command: Command) {
        let Some(command) = self.unless_disabled(command) else {
            return;
        };
        match command {
            Command::Refresh => self.shared.refresh(),
            Command::RefreshAll => {
                self.shared.readings.fetch_add(1, Ordering::Relaxed);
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
                let result = repo
                    .branches()
                    .base_of(&reference, &shared.git().main_branches);
                Event::BaseBranchFound {
                    result: result.map_err(error_text),
                    branch,
                }
            }),
            Command::PlanMoveCommits(branch) => self.shared.run(move |shared, repo| {
                let reference = format!("refs/heads/{branch}");
                let base_branch = repo
                    .branches()
                    .base_of(&reference, &shared.git().main_branches);
                Event::MoveCommitsPlanned {
                    base_branch: base_branch.map_err(error_text),
                    branch,
                }
            }),
            Command::CheckMarkedBase(hash) => self.shared.run(move |_, repo| {
                let in_branch = repo.history().is_in_head(&hash).map_err(error_text);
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
                let result = repo.working_tree().unstaged_files().map_err(error_text);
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
            Command::Review(command) => self.send_review(command),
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
                let result = repo.history().message(&hash).map_err(error_text);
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
                    Some(since) => {
                        repo.history()
                            .changes_between(Some(since), &hash, rename_threshold)
                    }
                    None => repo.history().files(&hash, rename_threshold),
                };
                let result = changes
                    .and_then(|changes| repo.history().mark_generated(&hash, changes))
                    .map_err(error_text);
                Event::CommitFilesLoaded { id, hash, result }
            }),
            Command::LoadCommitLineCounts(hash) => self.shared.run(move |shared, repo| {
                let result = repo
                    .history()
                    .line_counts(&hash, shared.git().rename_similarity_threshold)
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
                let found = (repo.refs()).and_then(|refs| {
                    repo.history()
                        .fixup_base(&refs, &shared.git().main_branches)
                });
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
                    .is_some_and(|renderer| speaks_osc1717(renderer, shared.commands.git()));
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
            Command::Agent(command) => match command {
                crate::AgentCommand::WriteComment { on, text } => {
                    self.shared.run(move |shared, repo| {
                        let result = agents::write_comment(repo, &shared.git(), &on, text)
                            .map_err(error_text);
                        Event::Agent(crate::AgentEvent::CommentWritten(result))
                    })
                }
                crate::AgentCommand::FindAgents => self.shared.spawn_detached(|shared| {
                    let worktrees = lock(&shared.head_repo).worktrees().list();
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
                    Event::Agent(crate::AgentEvent::AgentsFound(found))
                }),
                crate::AgentCommand::SendComment { agent, comment } => {
                    self.shared.spawn(move |_| {
                        let result = poorgit_agents::send(&agent, &comment).map_err(error_text);
                        Event::Agent(crate::AgentEvent::CommentSent {
                            comment,
                            to: agent.name,
                            result,
                        })
                    })
                }
            },
        }
    }

    /// `command`, unless it needs a subsystem that is off: then the frontend is told so instead.
    /// `Shared::reviews` says so for reviews.
    fn unless_disabled(&self, command: Command) -> Option<Command> {
        let checked: Result<Command, Event> = match command {
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Command::Change(Change::SetBaseRemote(_))
                if !(self.shared.capabilities.pull_requests
                    || self.shared.capabilities.reviews) =>
            {
                Err(Event::BaseRemoteSet(Err(
                    "Pull requests are disabled".into()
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
            Command::Agent(command) if !self.shared.capabilities.agents => {
                let refusal = match command {
                    crate::AgentCommand::WriteComment { .. } => {
                        crate::AgentEvent::CommentWritten(Err("Agents are disabled".into()))
                    }
                    crate::AgentCommand::FindAgents => {
                        crate::AgentEvent::AgentsFound(Agents::default())
                    }
                    crate::AgentCommand::SendComment { agent, comment } => {
                        crate::AgentEvent::CommentSent {
                            comment,
                            to: agent.name,
                            result: Err("Agents are disabled".into()),
                        }
                    }
                };
                Err(Event::Agent(refusal))
            }
            command => Ok(command),
        };
        checked
            .map_err(|refusal| (self.shared.on_event)(refusal))
            .ok()
    }

    #[cfg(feature = "reviews")]
    fn send_review(&self, command: crate::ReviewCommand) {
        use crate::{ReviewCommand as Rc, ReviewEvent as Re};
        match command {
            Rc::LoadReviews => self.shared.spawn_detached(|shared| {
                let loaded = (shared.reviews()).and_then(|reviews| {
                    let show = |cached| (shared.on_event)(Event::Review(Re::ReviewsCached(cached)));
                    reviews.load(&shared.repo, &shared.head_repo, shared.workdir(), show)
                });
                Event::Review(Re::ReviewsLoaded(loaded.map_err(error_text)))
            }),
            Rc::FindBaseRemotes => self.shared.spawn_detached(|shared| {
                let found = (shared.reviews())
                    .and_then(|reviews| reviews.base_remotes(&shared.head_repo))
                    .map_err(error_text);
                Event::Review(Re::BaseRemotesFound(found))
            }),
            Rc::FetchReviewCommits { commits, base_tip } => {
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
                        let repo = lock(&shared.head_repo).clone();
                        let history = repo.history().commits_since(
                            &repo.refs()?,
                            &merge_base,
                            head,
                            &shared.git().main_branches,
                        )?;
                        Ok(FetchedCommits {
                            merge_base,
                            history,
                        })
                    });
                    Event::Review(Re::ReviewCommitsFetched {
                        commits,
                        fetched: fetched.map_err(error_text),
                    })
                });
            }
            Rc::LoadReviewConflicts(tips) => self.shared.spawn_detached(move |shared| {
                let reviews::Commits { remote, base, head } = &tips;
                let files = shared.reviews().and_then(|_| {
                    (shared.commands).fetch_conflicts(remote, base, head, |credential| {
                        shared.ask_for_credential(credential)
                    })
                });
                Event::Review(Re::ReviewConflictsLoaded {
                    tips,
                    files: files.map_err(error_text),
                })
            }),
            Rc::LoadReviewThreads(pull_request) => {
                self.shared.spawn_detached(move |shared| {
                    let threads = (shared.reviews())
                        .and_then(|reviews| reviews.threads(&pull_request))
                        .map_err(error_text);
                    let id = pull_request.id;
                    Event::Review(Re::ReviewThreadsLoaded { id, threads })
                });
            }
            Rc::DeleteComment { pull_request, id } => self.shared.spawn(move |shared| {
                let result = (shared.reviews())
                    .and_then(|reviews| reviews.delete_comment(&pull_request, &id))
                    .map_err(error_text);
                Event::Review(Re::CommentDeleted {
                    id: pull_request.id,
                    result,
                })
            }),
            Rc::LoadMerges(pull_request) => self.shared.spawn_detached(move |shared| {
                let merges = (shared.reviews())
                    .and_then(|reviews| reviews.merges(&pull_request))
                    .map_err(error_text);
                Event::Review(Re::MergesLoaded {
                    pull_request,
                    merges,
                })
            }),
            Rc::LoadStackLink {
                pull_request,
                likely_below,
            } => self.shared.spawn_detached(move |shared| {
                let link = (shared.reviews())
                    .and_then(|reviews| reviews.stack_link(&pull_request, likely_below))
                    .map_err(error_text);
                Event::Review(Re::StackLinkLoaded { pull_request, link })
            }),
            Rc::Submit(request) => self.shared.spawn(move |shared| {
                let result = (shared.reviews())
                    .and_then(|reviews| reviews.review(&request))
                    .map_err(error_text);
                Event::Review(Re::Reviewed { request, result })
            }),
            Rc::LoadReviewFiles { range } => self.shared.run(move |shared, repo| {
                let threshold = shared.git().rename_similarity_threshold;
                let (from, to) = &range;
                let files = (shared.reviews())
                    .and_then(|_| {
                        repo.history()
                            .changes_between(from.as_deref(), to, threshold)
                    })
                    .and_then(|changes| repo.history().mark_generated(to, changes))
                    .map(|changes| changes.files)
                    .map_err(error_text);
                Event::Review(Re::ReviewFilesLoaded { range, files })
            }),
            Rc::FindReviewStart {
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
                    repo.history()
                        .diff_start(&commits.base, &merge_base, &since)
                };
                Event::Review(Re::ReviewStartFound {
                    start: find().map_err(error_text),
                    id,
                    commits,
                    since,
                })
            }),
            Rc::LoadViewedFiles(pull_request) => {
                self.shared.spawn_detached(move |shared| {
                    // What is read before they are made would lack them.
                    shared.viewed_marks.finish();
                    let viewed = (shared.reviews())
                        .and_then(|reviews| reviews.viewed_files(&pull_request))
                        .map_err(error_text);
                    let id = pull_request.id;
                    Event::Review(Re::ViewedFilesLoaded { id, viewed })
                });
            }
            Rc::LoadImage { repo, url } => {
                self.shared.spawn_detached(move |shared| {
                    let image = (shared.reviews())
                        .and_then(|reviews| reviews.image(&repo, &url))
                        .map_err(error_text);
                    Event::Review(Re::ImageLoaded { url, image })
                });
            }
            Rc::LoadVideo { repo, url } => {
                self.shared.spawn_detached(move |shared| {
                    let video = (shared.reviews())
                        .and_then(|reviews| reviews.video(&repo, &url))
                        .map_err(error_text);
                    Event::Review(Re::VideoLoaded { url, video })
                });
            }
            Rc::MarkViewed {
                pull_request,
                paths,
                viewed,
            } => {
                if (self.shared.viewed_marks).add(*pull_request, paths, viewed) {
                    self.shared.send_viewed_marks();
                }
            }
        }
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
        repo.git().log().log(Logged::Command(error));
        false
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_background();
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

    /// Tells the user of an error that stops nothing, in the command log.
    fn log_error(&self, error: String) {
        self.commands.git().log().log(Logged::Command(error));
    }

    /// Runs `job` on the repository, off the runtime's threads, and tells the frontend what it
    /// gives.
    fn run(self: &Arc<Self>, job: impl FnOnce(&Self, &Repo) -> Event + Send + 'static) {
        self.spawn(move |shared| job(shared, &lock(&shared.repo)));
    }

    /// Does `read` on a repository of its own, not to hold up others: following a file through a
    /// long history can take seconds.
    fn read_apart<T>(&self, read: impl FnOnce(&Repo) -> anyhow::Result<T>) -> anyhow::Result<T> {
        read(&Repo::open(self.workdir(), self.commands.git())?)
    }

    /// Runs `job` off the runtime's threads, and tells the frontend what it gives.
    fn spawn(self: &Arc<Self>, job: impl FnOnce(&Self) -> Event + Send + 'static) {
        let shared = self.clone();
        self.runtime
            .spawn_blocking(move || shared.tell(job(&shared)));
    }

    /// Sends the marks on viewed files a batch at a time, until none are left. The thread waits for
    /// each to be due, rather than starting then, as quitting waits for it.
    #[cfg(feature = "reviews")]
    fn send_viewed_marks(self: &Arc<Self>) {
        let shared = self.clone();
        self.runtime.spawn_blocking(move || {
            while let Some(batch) = shared.viewed_marks.next_due() {
                let sent = catch_unwind(AssertUnwindSafe(|| shared.mark_viewed(&batch)));
                // The panic hook has said why.
                let result = sent.unwrap_or_else(|_| Err("Marking the files failed".into()));
                shared.tell(Event::Review(crate::ReviewEvent::MarkedViewed {
                    id: batch.pull_request.id,
                    marks: batch.marks,
                    result,
                }));
            }
            shared.settling.notify();
        });
    }

    #[cfg(feature = "reviews")]
    fn mark_viewed(&self, batch: &viewed_marks::Batch) -> Result<(), String> {
        let reviews = self.reviews().map_err(error_text)?;
        for viewed in [true, false] {
            let paths = batch.paths(viewed);
            if !paths.is_empty() {
                (reviews.mark_viewed(&batch.pull_request, &paths, viewed)).map_err(error_text)?;
            }
        }
        Ok(())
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
            Ok(Head::Detached(_)) => Branches::only(&repo.rebase().branch()),
            Err(_) => Branches::Any,
        }
    }

    /// The names of the changes running now.
    fn running_names(&self) -> Vec<String> {
        lock(&self.changes)
            .unfinished()
            .running
            .into_iter()
            .map(|sent| sent.change.name())
            .collect()
    }

    /// Does `update` to the queue, and tells the frontend if other changes run or wait after it.
    fn update_queue<T>(&self, update: impl FnOnce(&mut Queue) -> T) -> T {
        let mut queue = lock(&self.changes);
        let before = queue.unfinished();
        let updated = update(&mut queue);
        let unfinished = queue.unfinished();
        if unfinished != before {
            (self.on_event)(Event::QueueChanged(unfinished));
            self.settling.notify();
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
                Event::StagedAll(repo.working_tree().stage_all().map_err(error_text))
            }
            Change::Ignore {
                path,
                untrack,
                ignore_in,
            } => {
                let repo = &lock(&self.repo);
                let ignored = repo
                    .working_tree()
                    .ignore(path.as_bstr(), untrack, ignore_in);
                Event::FileWritten(ignored.map_err(error_text))
            }
            Change::Discard { op, accepted } => {
                let repo = &lock(&self.repo);
                let started = || (self.on_event)(Event::Started(op.action()));
                let result = staging::discard(repo, &self.git(), &op, &accepted, started);
                Event::Discarded { op, result }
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
                    op: BranchOp::Checkout(op),
                }
            }
            Change::AddWorktree { path, base, branch } => {
                let repo = &lock(&self.repo);
                let result = repo.worktrees().add(&path, &base, branch.as_deref());
                Event::WorktreeAdded {
                    result: result.map_err(error_text),
                    path,
                }
            }
            Change::Rebase { op, accepted, head } => self.rebase(op, accepted, head),
            Change::WriteFile { path, content } => {
                let result = std::fs::write(self.workdir().join(&path), content)
                    .map_err(|error| format!("couldn't write {path}: {error}"));
                Event::FileWritten(result)
            }
            Change::MergeFile { path, strategy } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .conflicts()
                    .merge_file(path.as_bytes().as_bstr(), strategy)
                    .map_err(error_text);
                Event::ConflictResolved(result)
            }
            Change::ResolveConflict { path, resolution } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .conflicts()
                    .resolve_whole(path.as_bstr(), resolution)
                    .map_err(error_text);
                Event::ConflictResolved(result)
            }
            Change::Sync(op) => self.sync(op, stopper),
            Change::Stash { op, accepted } => {
                let repo = &lock(&self.repo);
                let started = || (self.on_event)(Event::Started(op.action()));
                let result = stash::change_stash(repo, &op, &accepted, started);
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
            Change::SetBaseRemote(remote) => {
                let repo = &mut lock(&self.repo);
                let result = self.pull_requests.set_base_remote(repo, &remote);
                Event::BaseRemoteSet(result.map_err(error_text))
            }
            Change::Commit(op) => {
                let result = self.commit(&lock(&self.repo), &op);
                Event::Committed { op, result }
            }
            Change::Undo {
                step,
                direction,
                head,
            } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .check_head_is_still(head.as_deref())
                    .and_then(|()| repo.undo().take_step(&step, direction.is_redo()))
                    .map_err(error_text);
                Event::Undone { direction, result }
            }
        }
    }

    fn rebase(
        &self,
        op: RebaseOp,
        accepted: Vec<poorgit_git::DiscardLoss>,
        head: Option<String>,
    ) -> Event {
        let repo = &lock(&self.repo);
        if op.plans_on_head()
            && let Err(error) = repo.check_head_is_still(head.as_deref())
        {
            let result = Err(error.into());
            return Event::Rebased { op, result };
        }
        let stop = repo.operation().stop();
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
                _ => workflow.rebased(&op, &result, repo.operation().stop()),
            }
            result
        });
        Event::Rebased { op, result }
    }

    fn sync(&self, op: sync::SyncOp, stopper: &Stopper) -> Event {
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
        let reading = self.readings.load(Ordering::Relaxed);
        let snapshot = read_snapshot(&self.repo, &self.git(), commit_limit, locks, reading)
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
        self.pull_requests.want();
    }

    /// Finds the pull requests of the branches that a refresh read: in the cache at first, then
    /// from their forge when that may have others.
    #[cfg(feature = "pull-requests")]
    fn follow_pull_requests(self: &Arc<Self>, basis: pull_requests::Basis) {
        let Some(fetch) = self
            .pull_requests
            .prepare(self.workdir(), basis, self.on_event.as_ref())
        else {
            return;
        };
        let shared = self.clone();
        // A thread of its own, unlike tokio's blocking pool, which quitting would wait for.
        std::thread::spawn(move || {
            shared.pull_requests.fetch_and_report(
                &shared.repo,
                shared.workdir(),
                fetch,
                shared.on_event.as_ref(),
            );
        });
    }

    /// Brings the branches that `git.autoForwardBranches` says to their upstreams, just fetched.
    fn auto_forward(&self) -> anyhow::Result<()> {
        let git = self.git();
        let names = match git.auto_forward_branches {
            config::AutoForwardBranches::None => return Ok(()),
            config::AutoForwardBranches::OnlyMainBranches => Some(&git.main_branches[..]),
            config::AutoForwardBranches::AllBranches => None,
        };
        lock(&self.repo).sync().forward_behind(names, || {
            (self.on_event)(Event::Started("Auto-forward branches"));
        })
    }

    /// Fetches in the background, then refreshes. Does nothing if the last is still under way.
    fn fetch_in_background(self: &Arc<Self>) {
        let Some(stopper) = self.background_fetch.start() else {
            return;
        };
        let shared = self.clone();
        // A thread of its own, unlike tokio's blocking pool, which quitting would wait for.
        std::thread::spawn(move || {
            let command = lock(&shared.repo)
                .sync()
                .fetch_command(lock(&shared.git).fetch_all);
            if shared.background_fetch.run(command, &stopper) {
                // After one that failed, offline say, theirs would fail too, and be logged each time.
                #[cfg(feature = "pull-requests")]
                shared.wants_pull_requests();
                (shared.on_event)(Event::FetchedInBackground);
            }
            // The sync that stopped it says how it went, and refreshes.
            if !stopper.is_stopped() {
                if let Err(error) = shared.auto_forward() {
                    shared.log_error(error_text(error));
                }
                shared.refresh_now();
            }
        });
    }
}

#[derive(Default)]
struct Settling {
    /// Incremented whenever work that quitting waits for may have changed.
    generation: Mutex<u64>,
    changed: Condvar,
}

impl Settling {
    fn notify(&self) {
        *lock(&self.generation) += 1;
        self.changed.notify_all();
    }

    fn generation(&self) -> u64 {
        *lock(&self.generation)
    }

    fn wait_since(&self, seen: u64, timeout: Option<Duration>) {
        let generation = lock(&self.generation);
        if *generation != seen {
            return;
        }
        match timeout {
            Some(timeout) => {
                drop(
                    self.changed
                        .wait_timeout_while(generation, timeout, |current| *current == seen)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
            None => {
                drop(
                    self.changed
                        .wait_while(generation, |current| *current == seen)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
