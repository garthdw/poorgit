//! What a refresh reads, in the repository `scripts/bench-repo.sh` makes, as `scripts/bench.sh`
//! runs it: each read, and all of them as a refresh does them one after the other.

use std::path::PathBuf;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use poorgit_git::{GitProgram, LogOptions, Repo};

/// lazygit's defaults, as poorgit reads with them.
const RENAME_THRESHOLD: u32 = 50;
const COMMIT_LIMIT: usize = 300;

fn main_branches() -> Vec<String> {
    vec!["master".into(), "main".into()]
}

fn refresh(c: &mut Criterion) {
    let Some(path) = std::env::var_os("POORGIT_BENCH_REPO").map(PathBuf::from) else {
        eprintln!("POORGIT_BENCH_REPO isn't set; run scripts/bench.sh");
        return;
    };
    let mut repo = match Repo::open(&path, &GitProgram::find()) {
        Ok(repo) => repo,
        Err(error) => {
            eprintln!("{error:#}");
            return;
        }
    };
    let mut group = c.benchmark_group("refresh");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(5));
    let refs = match repo.refs() {
        Ok(refs) => refs,
        Err(error) => {
            eprintln!("{error:#}");
            return;
        }
    };
    group.bench_function("status", |b| {
        b.iter(|| repo.working_tree().status(RENAME_THRESHOLD))
    });
    group.bench_function("refs", |b| b.iter(|| repo.refs()));
    group.bench_function("commits", |b| {
        b.iter(|| {
            repo.history()
                .commits(&refs, COMMIT_LIMIT, &main_branches())
        })
    });
    group.bench_function("all_commits", |b| {
        b.iter(|| repo.history().commits(&refs, usize::MAX, &main_branches()))
    });
    group.bench_function("whole_graph", |b| {
        let options = LogOptions {
            whole_graph: true,
            ..LogOptions::default()
        };
        b.iter(|| {
            repo.history()
                .log(&refs, options, usize::MAX, &main_branches())
        })
    });
    group.bench_function("branches", |b| b.iter(|| repo.branches().list(&refs)));
    group.bench_function("remotes", |b| b.iter(|| repo.remotes().list(&refs)));
    group.bench_function("tags", |b| b.iter(|| repo.tags().list()));
    group.bench_function("reflog", |b| b.iter(|| repo.history().reflog("HEAD")));
    group.bench_function("stash", |b| b.iter(|| repo.history().reflog("refs/stash")));
    group.bench_function("worktrees", |b| b.iter(|| repo.worktrees().list()));
    group.bench_function("submodules", |b| b.iter(|| repo.submodules().list()));
    group.bench_function("reopen", |b| b.iter(|| repo.reopen()));
    // As the UI's `read_snapshot` reads them: status beside the rest.
    group.bench_function("snapshot", |b| {
        b.iter(|| -> anyhow::Result<()> {
            repo.reopen()?;
            let workdir = repo.workdir().to_owned();
            let git = repo.git().clone();
            std::thread::scope(|scope| -> anyhow::Result<()> {
                let status = scope.spawn(|| {
                    Repo::open(&workdir, &git)?
                        .working_tree()
                        .status(RENAME_THRESHOLD)
                });
                read_the_rest(&repo)?;
                status
                    .join()
                    .map_err(|_| anyhow::anyhow!("reading the status panicked"))??;
                Ok(())
            })
        })
    });
    group.finish();
}

fn read_the_rest(repo: &Repo) -> anyhow::Result<()> {
    repo.head()?;
    let refs = repo.refs()?;
    repo.history()
        .commits(&refs, COMMIT_LIMIT, &main_branches())?;
    repo.branches().list(&refs)?;
    repo.remotes().list(&refs)?;
    repo.sync().pushes_to_current();
    repo.history().reflog("refs/stash")?;
    repo.history().reflog("HEAD")?;
    repo.tags().list()?;
    repo.operation().current();
    repo.rebase().branch();
    repo.rebase().commits()?;
    repo.worktrees().list()?;
    repo.submodules().list()?;
    Ok(())
}

criterion_group!(benches, refresh);
criterion_main!(benches);
