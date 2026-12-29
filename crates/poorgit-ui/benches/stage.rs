//! Staging a line of the largest changed file, as the UI's `stage` does it, in the repository
//! `scripts/bench-repo.sh` makes, as `scripts/bench.sh` runs it.

use std::path::PathBuf;
use std::time::Duration;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use poorgit_config::Git;
use poorgit_diff::Staging;
use poorgit_git::bstr::{BStr, ByteSlice};
use poorgit_git::{DiffSide, GitProgram, Repo};
use poorgit_renderer::diff_options;

fn stage(c: &mut Criterion) {
    let Some(path) = std::env::var_os("POORGIT_BENCH_REPO").map(PathBuf::from) else {
        eprintln!("POORGIT_BENCH_REPO isn't set; run scripts/bench.sh");
        return;
    };
    let setup = || -> anyhow::Result<_> {
        let repo = Repo::open(&path, &GitProgram::find())?;
        let largest = repo
            .working_tree()
            .status(50)?
            .into_iter()
            .filter(|file| &file.short_status == b" M")
            .max_by_key(|file| {
                std::fs::metadata(repo.workdir().join(file.path.to_str_lossy().as_ref()))
                    .map_or(0, |metadata| metadata.len())
            })
            .ok_or_else(|| anyhow::anyhow!("no changed file to stage"))?;
        Ok((repo, largest.path.to_str_lossy().into_owned()))
    };
    let (repo, file) = match setup() {
        Ok(found) => found,
        Err(error) => {
            eprintln!("{error:#}");
            return;
        }
    };
    let options = diff_options(None, &Git::default());
    let paths: [&BStr; 1] = [file.as_bytes().as_bstr()];
    // The first line the file adds, as selecting it in the diff pane would give it.
    let first_line = || -> anyhow::Result<Vec<poorgit_diff::ChangeLine>> {
        let diff = repo.diffs().plain(&paths, DiffSide::Unstaged, &options)?;
        let text: Vec<String> = diff.lines().map(str::to_owned).collect();
        let lines = poorgit_diff::diff_lines::<Vec<osc1717e::Record>>(&[], || text);
        lines
            .iter()
            .flatten()
            .map(|line| line.change_lines())
            .find(|changes| !changes.is_empty())
            .ok_or_else(|| anyhow::anyhow!("{file} has no line to stage"))
    };
    let lines = match first_line() {
        Ok(lines) => lines,
        Err(error) => {
            eprintln!("{error:#}");
            return;
        }
    };
    let mut group = c.benchmark_group("stage");
    group
        .sample_size(20)
        .measurement_time(Duration::from_secs(5));
    group.bench_function("line", |b| {
        b.iter_batched(
            || repo.working_tree().unstage(&paths),
            |_| -> anyhow::Result<()> {
                let diff = repo.diffs().plain(&paths, DiffSide::Unstaged, &options)?;
                match poorgit_diff::staging(&diff, &lines, &file, false) {
                    Some(Staging::Lines(patch)) => {
                        repo.working_tree().apply_to_index(&patch, false)
                    }
                    Some(Staging::WholeFile) => repo.working_tree().stage_file(paths[0]),
                    None => anyhow::bail!("{file} changed under the bench"),
                }
            },
            BatchSize::PerIteration,
        )
    });
    group.finish();
    if let Err(error) = repo.working_tree().unstage(&paths) {
        eprintln!("{error:#}");
    }
}

criterion_group!(benches, stage);
criterion_main!(benches);
