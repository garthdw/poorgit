//! A repository open for a frontend: what it asks for as the core's commands, and the core's
//! events as the answers.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, ensure};
use poorgit_config::{Background, Config};
use poorgit_core::reviews::Loaded;
use poorgit_core::{
    Command, CountedDiff, DiffRange, DiffRequest, Event, FetchTimes, FileLineCounts, FileTree,
    Layout, Review, Session, Settings, ShownDiff, TreeOptions,
};
use poorgit_git::bstr::{BString, ByteSlice as _};
use poorgit_git::{File, Repo};
use poorgit_hosting::forge::{Fetched, Forges};
use serde::Serialize;
use serde_json::{Value, json};

use crate::protocol::{
    ChangedFile, Diff, Initialize, Initialized, Method, OpenedPullRequest, PullRequest, ThreadRows,
    VERSION,
};

/// What a call is answered with: a result, or why there is none.
pub struct Reply {
    pub id: Value,
    pub result: Result<Value, String>,
}

impl Reply {
    pub fn new(id: Value, result: Result<impl Serialize, String>) -> Self {
        let result =
            result.and_then(|it| serde_json::to_value(it).map_err(|error| error.to_string()));
        Self { id, result }
    }
}

pub struct Server {
    session: Session,
    forges: Forges,
    /// The index of the diff renderer to use, or none for git's own diff.
    renderer: Option<usize>,
    can_order_files: bool,
    context: u32,
    ignore_whitespace: bool,
    rename_threshold: u32,
    /// The calls waiting for the pull requests to be listed.
    listing: Vec<Value>,
    pull_requests: Option<Loaded>,
    /// By number.
    reviews: HashMap<u64, OpenReview>,
    /// The calls waiting for the order of a pull request's files, with its number and commits.
    ordering: Vec<(Value, u64, DiffRange)>,
    /// The diffs asked for. Only the first is being rendered: macOS can fail to open many ptys at
    /// once, and a renderer may use every core.
    renders: VecDeque<Rendering>,
}

struct OpenReview {
    review: Review,
    files: Option<Vec<File>>,
    line_counts: Option<FileLineCounts>,
    /// The calls waiting for it to be loaded.
    opening: Vec<Value>,
}

struct Rendering {
    call: Value,
    pull_request: u64,
    diff: ShownDiff,
}

impl Server {
    pub fn open(
        options: &Initialize,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!(
            options.protocol_version == VERSION,
            "this poorgit-json speaks version {VERSION} of the protocol, not {}",
            options.protocol_version
        );
        let config: Config = poorgit_core::load_config(None)?.config;
        let mut settings = Settings {
            background: if options.is_dark {
                Background::Dark
            } else {
                Background::Light
            },
            wrap_diffs: false,
            ..Settings::from_config(&config)
        };
        // Nothing shows the state of the repository, or the pull requests of its branches.
        settings.git.auto_refresh = false;
        settings.git.auto_fetch = false;
        settings.features.pull_requests = false;
        let repo = Repo::open(Path::new(&options.repository))?;
        Ok(Self {
            forges: settings.forges.clone(),
            renderer: (!settings.git.diff_renderers.is_empty()).then_some(0),
            can_order_files: settings.git.file_orderer().is_some(),
            context: settings.git.diff_context_size,
            ignore_whitespace: settings.git.ignore_whitespace_in_diff_view,
            rename_threshold: settings.git.rename_similarity_threshold,
            session: Session::open(repo, settings, FetchTimes::default(), on_event),
            listing: Vec::new(),
            pull_requests: None,
            reviews: HashMap::new(),
            ordering: Vec::new(),
            renders: VecDeque::new(),
        })
    }

    pub fn initialized(&self) -> Initialized {
        Initialized {
            protocol_version: VERSION,
            can_order_files: self.can_order_files,
        }
    }

    /// Starts what is asked for, whose answer `event` gives, or says why it can't.
    pub fn call(&mut self, id: Value, method: Method) -> Option<Reply> {
        let started = match method {
            Method::Initialize(_) => Err("It is already initialized".into()),
            Method::PullRequests => {
                self.listing.push(id.clone());
                self.session.send(Command::LoadReviews);
                Ok(())
            }
            Method::OpenPullRequest { number } => self.open_pull_request(id.clone(), number),
            Method::OrderFiles { pull_request } => self.order_files(id.clone(), pull_request),
            Method::Diff {
                pull_request,
                path,
                in_order,
                columns,
            } => self.render(id.clone(), pull_request, path.as_deref(), in_order, columns),
        };
        let error = started.err()?;
        Some(Reply::new(id, Err::<(), _>(error)))
    }

    fn open_pull_request(&mut self, call: Value, number: u64) -> Result<(), String> {
        let loaded = self.pull_requests.as_ref();
        let loaded = loaded.ok_or("The pull requests haven't been listed yet")?;
        let mut listed = loaded.pull_requests.iter();
        let pull_request = listed
            .find(|it| it.summary.number == number)
            .ok_or_else(|| format!("Pull request #{number} isn't open"))?;
        let mut opening = self
            .reviews
            .remove(&number)
            .map(|open| open.opening)
            .unwrap_or_default();
        opening.push(call);
        let review = Review::new(pull_request.clone(), loaded.remote.clone());
        self.session.send(Command::FetchReviewCommits {
            commits: review.commits.clone(),
            base_tip: None,
        });
        self.session
            .send(Command::LoadReviewThreads(Box::new(pull_request.clone())));
        self.reviews.insert(
            number,
            OpenReview {
                review,
                files: None,
                line_counts: None,
                opening,
            },
        );
        Ok(())
    }

    fn order_files(&mut self, call: Value, number: u64) -> Result<(), String> {
        let open = self.reviews.get(&number);
        let range = open
            .and_then(OpenReview::range)
            .ok_or_else(|| format!("Pull request #{number} hasn't been opened"))?;
        let (from, to) = range.clone();
        self.ordering.push((call, number, range));
        self.session.send(Command::OrderFiles { from, to });
        Ok(())
    }

    fn render(
        &mut self,
        call: Value,
        number: u64,
        path: Option<&str>,
        in_order: bool,
        columns: u16,
    ) -> Result<(), String> {
        let open = self.reviews.get(&number);
        let (review, files) = open
            .and_then(|open| Some((&open.review, open.files.as_ref()?)))
            .ok_or_else(|| format!("Pull request #{number} hasn't been opened"))?;
        let (path, paths): (_, Arc<[BString]>) = match path {
            Some(path) => {
                let file = files
                    .iter()
                    .find(|file| file.path.to_str_lossy() == path)
                    .ok_or_else(|| format!("Pull request #{number} doesn't change {path}"))?;
                let paths = [&file.path].into_iter().chain(&file.previous_path);
                (file.path.clone(), paths.cloned().collect())
            }
            None => (BString::default(), [].into()),
        };
        let request = DiffRequest {
            path,
            paths,
            source: review.source().ok_or("Its commits aren't fetched yet")?,
            renderer: self.renderer,
            columns: columns.max(20),
            rows: 40,
            context: self.context,
            ignore_whitespace: self.ignore_whitespace,
            rename_threshold: self.rename_threshold,
            in_order,
            hides_generated: None,
        };
        self.renders.push_back(Rendering {
            call,
            pull_request: number,
            diff: ShownDiff::new(request, None),
        });
        if self.renders.len() == 1 {
            self.render_first();
        }
        Ok(())
    }

    fn render_first(&self) {
        if let Some(rendering) = self.renders.front() {
            self.session.send(Command::Render {
                slot: 0,
                id: 0,
                request: rendering.diff.request.clone(),
                rows_wanted: usize::MAX,
            });
        }
    }

    /// Takes what a command found, and gives the answers to the calls that waited for it.
    pub fn event(&mut self, event: Event) -> Vec<Reply> {
        match event {
            Event::ReviewsLoaded(loaded) => self.listed(loaded),
            // There is nothing to ask the user with, and git waits for an answer. It fails without.
            Event::CredentialRequested(_) => {
                self.session.send(Command::AnswerCredential(String::new()));
                Vec::new()
            }
            Event::ReviewCommitsFetched {
                commits,
                merge_base,
            } => {
                let mut replies = Vec::new();
                for open in self.reviews.values_mut() {
                    if !open.review.fetched(&commits, merge_base.clone()) {
                        continue;
                    }
                    if let Err(error) = &merge_base {
                        replies.extend(open.fail(error));
                    }
                    let count = open.range().map(|range| {
                        Command::CountLines(CountedDiff {
                            range,
                            ignore_whitespace: self.ignore_whitespace,
                            rename_threshold: self.rename_threshold,
                            hides_generated: false,
                        })
                    });
                    for command in open.review.load_files().into_iter().chain(count) {
                        self.session.send(command);
                    }
                }
                replies
            }
            Event::ReviewFilesLoaded { commits, files } => {
                let opened = self.reviews.values_mut();
                opened
                    .filter(|open| open.review.commits == commits)
                    .flat_map(|open| match &files {
                        Ok(files) => {
                            open.files = Some(files.clone());
                            open.opened()
                        }
                        Err(error) => open.fail(error),
                    })
                    .collect()
            }
            Event::FilesOrdered { from, to, paths } => {
                let range = (from, to);
                let (ordered, waiting) = std::mem::take(&mut self.ordering)
                    .into_iter()
                    .partition(|(_, _, of)| *of == range);
                self.ordering = waiting;
                let ordered: Vec<_> = ordered;
                ordered
                    .into_iter()
                    .map(|(call, number, _)| {
                        let files = paths.clone().map(|paths| self.in_order(number, paths));
                        Reply::new(call, files)
                    })
                    .collect()
            }
            Event::LinesCounted { diff, result } => {
                let opened = self.reviews.values_mut();
                opened
                    .filter(|open| open.range().as_ref() == Some(&diff.range))
                    .flat_map(|open| match &result {
                        Ok(counts) => {
                            open.line_counts = Some(counts.clone());
                            open.opened()
                        }
                        Err(error) => open.fail(error),
                    })
                    .collect()
            }
            Event::ReviewThreadsLoaded { id, threads } => {
                let mut opened = self.reviews.values_mut();
                match (
                    opened.find(|open| open.review.pull_request.id == id),
                    threads,
                ) {
                    (Some(open), Ok(threads)) => {
                        open.review.threads = Some(threads);
                        open.opened()
                    }
                    (Some(open), Err(error)) => open.fail(&error),
                    (None, _) => Vec::new(),
                }
            }
            Event::Rendered { update, .. } => {
                let result = match update {
                    Ok(update) => {
                        if let Some(rendering) = self.renders.front_mut() {
                            rendering.diff.read(update.from, update.rows);
                        }
                        if !update.done {
                            return Vec::new();
                        }
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                let rendered = self.renders.pop_front();
                self.render_first();
                let reply = rendered.map(|rendering| {
                    let diff = result.map(|()| self.diff(&rendering));
                    Reply::new(rendering.call, diff)
                });
                reply.into_iter().collect()
            }
            Event::RenderNotice(notice) => {
                eprintln!("{notice}");
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn listed(&mut self, loaded: Result<Fetched<Loaded>, String>) -> Vec<Reply> {
        let result = match loaded {
            Ok(Fetched::Found(loaded)) => {
                let listed: Vec<PullRequest> =
                    loaded.pull_requests.iter().map(Into::into).collect();
                self.pull_requests = Some(loaded);
                Ok(json!(listed))
            }
            Ok(Fetched::NoRemotes) => Err(self.forges.no_remotes()),
            Ok(Fetched::AskBase(remotes)) => {
                let names: Vec<_> = remotes.into_iter().map(|remote| remote.name).collect();
                Err(format!(
                    "Pull requests could go into any of {}. Choose one with `gh repo set-default`",
                    names.join(", ")
                ))
            }
            Err(error) => Err(error),
        };
        let waiting = std::mem::take(&mut self.listing);
        waiting
            .into_iter()
            .map(|id| Reply::new(id, result.clone()))
            .collect()
    }

    /// The files of pull request `number` in the order of `paths`, and any others after them.
    fn in_order(&self, number: u64, paths: Vec<String>) -> Vec<ChangedFile> {
        let mut tree = FileTree::new(TreeOptions {
            layout: Layout::Ordered,
            ..TreeOptions::default()
        });
        let open = self.reviews.get(&number);
        tree.set_files(open.and_then(|open| open.files.clone()).unwrap_or_default());
        tree.set_order(paths.into_iter().map(Into::into).collect());
        tree.root().files().map(Into::into).collect()
    }

    fn diff(&self, rendering: &Rendering) -> Diff {
        let threads = self.reviews.get(&rendering.pull_request);
        let threads = threads.map(|open| open.review.thread_rows(&rendering.diff));
        Diff {
            rows: rendering.diff.rows().iter().map(Into::into).collect(),
            threads: threads
                .into_iter()
                .flatten()
                .map(|(thread, rows)| ThreadRows {
                    thread: thread.to_owned(),
                    first_row: rows.start,
                    last_row: rows.end.saturating_sub(1),
                })
                .collect(),
        }
    }
}

impl OpenReview {
    /// The commits its diff is between, once they are fetched.
    fn range(&self) -> Option<DiffRange> {
        self.review.source()?.range()
    }

    /// Answers the calls to open it, once all of it is loaded.
    fn opened(&mut self) -> Vec<Reply> {
        let (Some(files), Some(threads), Some(counts)) =
            (&self.files, &self.review.threads, &self.line_counts)
        else {
            return Vec::new();
        };
        let opened = json!(OpenedPullRequest::new(files, threads, counts));
        let calls = self.opening.drain(..);
        calls.map(|id| Reply::new(id, Ok(opened.clone()))).collect()
    }

    fn fail(&mut self, error: &str) -> Vec<Reply> {
        let calls = self.opening.drain(..);
        calls
            .map(|id| Reply::new(id, Err::<(), _>(error.to_owned())))
            .collect()
    }
}
