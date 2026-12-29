//! The commit graph of the whole history of the repository `scripts/bench-repo.sh` makes, as
//! `scripts/bench.sh` runs it: its pipes, which a refresh works out, and the rows a frame shows
//! at the bottom of the commits.

use std::path::PathBuf;

use criterion::{Criterion, criterion_group, criterion_main};
use poorgit_git::{Commit, GitProgram, Repo};
use poorgit_graph::{Graph, Symbols};

const ROWS_SHOWN: usize = 40;

fn graph(c: &mut Criterion) {
    let Some(path) = std::env::var_os("POORGIT_BENCH_REPO").map(PathBuf::from) else {
        eprintln!("POORGIT_BENCH_REPO isn't set; run scripts/bench.sh");
        return;
    };
    let read = || -> anyhow::Result<Vec<Commit>> {
        let repo = Repo::open(&path, &GitProgram::find())?;
        repo.history()
            .commits(&repo.refs()?, usize::MAX, &["main".into()])
    };
    let commits = match read() {
        Ok(commits) => commits,
        Err(error) => {
            eprintln!("{error:#}");
            return;
        }
    };
    let pipes = || {
        Graph::new(
            commits
                .iter()
                .map(|commit| (commit.hash.as_str(), commit.parents.as_slice())),
        )
    };
    let mut group = c.benchmark_group("graph");
    group.bench_function("pipes", |b| b.iter(pipes));
    let graph = pipes();
    group.bench_function("deep_rows", |b| {
        b.iter(|| {
            graph.render(
                commits.len().saturating_sub(ROWS_SHOWN)..commits.len(),
                |row| (&commits[row].hash, 'd'),
                None,
                'd',
                'h',
                Symbols::BoxDrawing,
            )
        })
    });
    group.finish();
}

criterion_group!(benches, graph);
criterion_main!(benches);
