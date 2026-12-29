//! Which files are generated, as GitHub has it: those with the `linguist-generated` attribute, and
//! lockfiles without it.

use anyhow::Result;
use gix::attrs::StateRef;
use gix::bstr::{BStr, ByteSlice as _};
use gix::worktree::stack::state::attributes::Source;

use crate::{CommitChanges, RepoHistory};

/// Those that GitHub's linguist takes to be generated, and others it leaves out, such as `go.sum` and
/// `yarn.lock`.
const LOCKFILES: [&str; 34] = [
    ".terraform.lock.hcl",
    "Cargo.lock",
    "Cartfile.resolved",
    "Chart.lock",
    "Gemfile.lock",
    "Gopkg.lock",
    "MODULE.bazel.lock",
    "Package.resolved",
    "Pipfile.lock",
    "Podfile.lock",
    "apm.lock.yaml",
    "buf.lock",
    "bun.lock",
    "bun.lockb",
    "composer.lock",
    "deno.lock",
    "esy.lock",
    "flake.lock",
    "glide.lock",
    "go.sum",
    "go.work.sum",
    "gradle.lockfile",
    "mise.lock",
    "mix.lock",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "packages.lock.json",
    "pdm.lock",
    "pixi.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "pubspec.lock",
    "uv.lock",
    "yarn.lock",
];

impl RepoHistory<'_> {
    /// `changes`, saying which of their files are generated, by the attributes in commit `hash`. It
    /// needn't be checked out, as a pull request's seldom is.
    pub fn mark_generated(&self, hash: &str, mut changes: CommitChanges) -> Result<CommitChanges> {
        let index = self
            .repo
            .gix
            .index_from_tree(&self.repo.find_commit(hash)?.tree_id()?)?;
        let mut stack = self.repo.gix.attributes_only(&index, Source::IdMapping)?;
        let mut outcome = stack.selected_attribute_matches(["linguist-generated"]);
        for file in &mut changes.files {
            stack
                .at_entry(file.path.as_bstr(), None)?
                .matching_attributes(&mut outcome);
            let stated = outcome
                .iter_selected()
                .find_map(|found| match found.assignment.state {
                    StateRef::Set => Some(true),
                    StateRef::Unset => Some(false),
                    StateRef::Value(value) => Some(value.as_bstr() == "true"),
                    StateRef::Unspecified => None,
                });
            file.is_generated = stated.unwrap_or_else(|| is_lockfile(file.path.as_bstr()));
        }
        Ok(changes)
    }
}

fn is_lockfile(path: &BStr) -> bool {
    let name = path.rsplit_str("/").next().unwrap_or_default();
    LOCKFILES.iter().any(|lockfile| lockfile.as_bytes() == name)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::File;
    use crate::test_support::{git, open_repo};

    #[test]
    fn marks_generated_files_by_a_commit_that_isnt_checked_out() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "base"])?;
        git(path, &["switch", "-q", "-c", "topic"])?;
        std::fs::create_dir_all(path.join("api/deep"))?;
        std::fs::write(
            path.join(".gitattributes"),
            "[attr]made linguist-generated=true diff=made\n\
             *.made made\n\
             api/** linguist-generated\n\
             /uv.lock linguist-generated=false\n\
             /yarn.lock -linguist-generated\n",
        )?;
        std::fs::write(
            path.join("api/deep/.gitattributes"),
            "mine -linguist-generated\n",
        )?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "attributes"])?;
        let topic = git(path, &["rev-parse", "HEAD"])?;
        git(path, &["switch", "-q", "main"])?;
        let base = git(path, &["rev-parse", "HEAD"])?;

        let repo = open_repo(path)?;
        let generated = |hash: &str| -> Result<Vec<String>> {
            let files = [
                "a.made",
                "api/a",
                "api/deep/b",
                "api/deep/mine",
                "src/Cargo.lock",
                "src/go.mod",
                "src/go.sum",
                "src/main.rs",
                "src/uv.lock",
                "uv.lock",
                "yarn.lock",
            ]
            .map(|path| File::new(path.into(), *b"M "));
            let changes = CommitChanges {
                parent: None,
                files: files.into(),
                versions: BTreeMap::new(),
            };
            let changes = repo.history().mark_generated(hash.trim(), changes)?;
            let generated = changes.files.iter().filter(|file| file.is_generated);
            Ok(generated.map(|file| file.path.to_string()).collect())
        };
        assert_eq!(
            generated(&topic)?,
            [
                "a.made",
                "api/a",
                "api/deep/b",
                "src/Cargo.lock",
                "src/go.sum",
                "src/uv.lock"
            ]
        );
        assert_eq!(
            generated(&base)?,
            [
                "src/Cargo.lock",
                "src/go.sum",
                "src/uv.lock",
                "uv.lock",
                "yarn.lock"
            ],
            "without attributes"
        );
        Ok(())
    }
}
