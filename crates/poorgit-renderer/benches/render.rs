//! Rendering a large diff through the pty and libghostty to its last row, in the repository
//! `scripts/bench-repo.sh` makes, as `scripts/bench.sh` runs it.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use poorgit_config::{Background, Git};
use poorgit_git::{GitProgram, Repo};
use poorgit_renderer::{Render, Values, diff_options};

/// How many commits the diff spans.
const SPAN: usize = 20;

fn render(c: &mut Criterion) {
    let Some(path) = std::env::var_os("POORGIT_BENCH_REPO").map(PathBuf::from) else {
        eprintln!("POORGIT_BENCH_REPO isn't set; run scripts/bench.sh");
        return;
    };
    let setup = || -> anyhow::Result<_> {
        let repo = Repo::open(&path, &GitProgram::find())?;
        let commits = repo.history().commits(&repo.refs()?, SPAN + 1, &[])?;
        let (Some(newest), Some(oldest)) = (commits.first(), commits.last()) else {
            anyhow::bail!("the repository has too few commits");
        };
        let command = repo.commands().commit_diff_command(
            &newest.hash,
            Some(&oldest.hash),
            &[],
            &diff_options(None, &Git::default()),
        )?;
        Ok(command)
    };
    let command = match setup() {
        Ok(command) => command,
        Err(error) => {
            eprintln!("{error:#}");
            return;
        }
    };
    let values = Values {
        width: 160,
        height: 45,
        tab_width: 4,
        wrap: true,
        background: Background::Dark,
        diff_context: 3,
    };
    // Every row, as reading on to the end does.
    let read_all = || -> anyhow::Result<usize> {
        let (done, finished) = mpsc::channel();
        let _render = Render::start(
            command.clone(),
            Vec::new(),
            None,
            None,
            &values,
            usize::MAX,
            move |update| {
                if let Ok(update) = update
                    && update.done
                    && done.send(update.from + update.rows.len()).is_err()
                {
                    // The bench has stopped waiting.
                }
            },
        )?;
        Ok(finished.recv()?)
    };
    let rows = match read_all() {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("{error:#}");
            return;
        }
    };
    let mut group = c.benchmark_group("render");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(10))
        .throughput(Throughput::Elements(rows as u64));
    group.bench_function("large_diff", |b| b.iter(read_all));
    group.finish();
}

criterion_group!(benches, render);
criterion_main!(benches);
