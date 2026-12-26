use std::io::{BufRead as _, BufReader, Lines, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{Context as _, Result, ensure};
use poorgit_git::test_support::{ISOLATED, git, write_executable};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Server {
    process: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
}

impl Server {
    /// Starts it with none of the user's config, and the `gh` in `dir`.
    fn start(dir: &Path) -> Result<Self> {
        let mut process = Command::new(env!("CARGO_BIN_EXE_poorgit-json"))
            .envs(ISOLATED)
            .env("XDG_CONFIG_HOME", dir)
            .env("GH_PATH", dir.join("gh"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            stdin: process.stdin.take().context("no stdin")?,
            stdout: BufReader::new(process.stdout.take().context("no stdout")?).lines(),
            process,
        })
    }

    fn send(&mut self, line: &str) -> Result<()> {
        Ok(writeln!(self.stdin, "{line}")?)
    }

    fn receive(&mut self) -> Result<Value> {
        let line = self.stdout.next().context("it stopped")??;
        Ok(serde_json::from_str(&line)?)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.send(&json!({ "id": 1, "method": method, "params": params }).to_string())?;
        self.receive()
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({ "method": method, "params": params }).to_string())
    }

    /// The first event that `find` takes something from, or why something failed.
    fn wait_for<T>(&mut self, find: impl Fn(&str, &Value) -> Option<T>) -> Result<T> {
        loop {
            let event = self.receive()?;
            let method = event["method"].as_str().context("not an event")?;
            if let Some(found) = find(method, &event["params"]) {
                return Ok(found);
            }
            ensure!(
                method != "failed" || event["params"]["of"].is_null(),
                "{event}"
            );
        }
    }

    fn event(&mut self, name: &str) -> Result<Value> {
        self.wait_for(|method, params| (method == name).then(|| params.clone()))
    }

    /// Opens the pull request, and gives its files once they are listed.
    fn open_pull_request(&mut self) -> Result<Value> {
        self.notify("loadPullRequests", Value::Null)?;
        self.event("pullRequestsLoaded")?;
        self.notify("openPullRequest", json!({ "id": "PR" }))?;
        self.event("commitFilesLoaded")
    }

    /// The whole diff of the pull request in `repository`, or that of `path`.
    fn diff(&mut self, repository: &Path, path: Option<&str>, id: u32) -> Result<Value> {
        let view = json!({
            "slot": 0, "id": id, "renderer": null, "columns": 80, "rows": 40, "rowsWanted": 1000
        });
        let head = git(repository, &["rev-parse", "HEAD"])?;
        let parent = git(repository, &["rev-parse", "HEAD~1"])?;
        let of = json!({ "kind": "pullRequest", "id": "PR" });
        let mut params = json!({ "of": of, "hash": head.trim(), "view": view });
        let method = match path {
            Some(path) => {
                params["path"] = path.into();
                "diffCommitFile"
            }
            None => {
                params["parent"] = parent.trim().into();
                "diffCommit"
            }
        };
        self.notify(method, params)?;
        let mut rows = Vec::new();
        loop {
            let mut update = self.wait_for(|method, params| {
                (method == "rendered" && params["id"] == id).then(|| params.clone())
            })?;
            let from = update["from"].as_u64().context("no start")?;
            rows.truncate(usize::try_from(from)?);
            rows.extend(update["rows"].as_array().cloned().unwrap_or_default());
            if update["done"] == true {
                update["rows"] = rows.into();
                return Ok(update);
            }
        }
    }

    fn initialize(&mut self, repository: &Path) -> Result<Value> {
        let options = json!({ "protocolVersion": 1, "repository": repository, "isDark": true });
        self.call("initialize", options)
    }
}

/// A repository with pull request #7, which changes the second line of `file` and has a thread on
/// it, and an outdated one. `gh` knows of it, and writes the marks on viewed files to `marks`.
fn reviewed() -> Result<TempDir> {
    let dir = tempfile::tempdir()?;
    let repository = dir.path().join("repository");
    std::fs::create_dir(&repository)?;
    git(&repository, &["init", "-q", "-b", "main"])?;
    git(
        &repository,
        &["remote", "add", "origin", "git@github.com:me/repo.git"],
    )?;
    for content in ["one\ntwo\nthree\n", "one\n2\nthree\n"] {
        std::fs::write(repository.join("file"), content)?;
        git(&repository, &["add", "file"])?;
        git(&repository, &["commit", "-q", "-m", "change"])?;
    }
    std::fs::write(repository.join("a"), "new\n")?;
    git(&repository, &["add", "a"])?;
    git(&repository, &["commit", "-q", "--amend", "--no-edit"])?;
    let base = git(&repository, &["rev-parse", "HEAD~1"])?;
    let head = git(&repository, &["rev-parse", "HEAD"])?;
    let (base, head) = (base.trim(), head.trim());
    let thread = |id: &str, line: Option<u32>| {
        json!({
            "id": id, "path": "file", "line": line, "startLine": null, "diffSide": "RIGHT",
            "startDiffSide": null, "subjectType": "LINE", "isResolved": false,
            "originalLine": 2, "originalStartLine": null,
            "first": { "nodes": [{ "diffHunk": "@@ -1,3 +1,3 @@" }] },
            "comments": { "nodes": [{
                "id": "C", "author": { "login": "you" }, "createdAt": "1970-01-01T00:01:00Z",
                "body": "Why?", "state": "SUBMITTED"
            }] }
        })
    };
    let threads = json!({ "data": { "node": {
        "headRefOid": head,
        "reviewThreads": { "nodes": [thread("on", Some(2)), thread("outdated", None)] },
        "comments": { "nodes": [] },
        "reviews": { "nodes": [{
            "author": null, "createdAt": "1970-01-01T00:02:00Z", "body": "Good", "state": "APPROVED"
        }] }
    } } });
    let pull_requests = json!({ "data": { "repository": { "pullRequests": { "nodes": [{
        "id": "PR", "number": 7, "title": "Count", "headRefName": "topic", "state": "OPEN",
        "isDraft": true, "url": "https://github.com/me/repo/pull/7", "headRef": null,
        "headRepositoryOwner": { "login": "me" }, "body": "Uses digits.", "baseRefName": "main",
        "baseRefOid": base, "headRefOid": head, "author": { "login": "me" },
        "mergeable": "MERGEABLE", "autoMergeRequest": null, "reviews": { "nodes": [] }
    }] } } } });
    let viewed = json!({ "data": { "node": { "files": {
        "nodes": [
            { "path": "a", "viewerViewedState": "UNVIEWED" },
            { "path": "file", "viewerViewedState": "DISMISSED" }
        ],
        "pageInfo": { "hasNextPage": false, "endCursor": null }
    } } } });
    let at_head = json!({ "data": { "node": { "headRefOid": head } } });
    let marks = dir.path().join("marks");
    let marks = marks.display();
    let script = format!(
        "#!/bin/sh
case \"$*\" in
  *arkFileAsViewed*) echo \"$*\" >>'{marks}'; echo '{{\"data\": {{}}}}' ;;
  *viewerViewedState*) echo '{viewed}' ;;
  *'PullRequest {{ headRefOid }}'*) echo '{at_head}' ;;
  *reviewThreads*) echo '{threads}' ;;
  *) echo '{pull_requests}' ;;
esac"
    );
    write_executable(&dir.path().join("gh"), &script)?;
    Ok(dir)
}

fn text(row: &Value) -> String {
    let spans = row["spans"].as_array().into_iter().flatten();
    spans.filter_map(|span| span["text"].as_str()).collect()
}

/// The rows of git's own diff that start a file.
fn headings(diff: &Value) -> Vec<String> {
    let rows = diff["rows"].as_array().into_iter().flatten().map(text);
    rows.filter(|row| row.starts_with("diff --git")).collect()
}

#[test]
fn serves_a_pull_request_with_its_threads_on_the_rows_of_its_diff() -> Result<()> {
    let dir = reviewed()?;
    let mut server = Server::start(dir.path())?;
    let repository = dir.path().join("repository");
    assert_eq!(
        server.initialize(&repository)?,
        json!({
            "jsonrpc": "2.0", "id": 1,
            "result": { "protocolVersion": 1, "renderers": [], "canOrderFiles": false }
        })
    );
    let (head, base) = (
        git(&repository, &["rev-parse", "HEAD"])?,
        git(&repository, &["rev-parse", "HEAD~1"])?,
    );
    server.notify("loadPullRequests", Value::Null)?;
    assert_eq!(
        server.receive()?,
        json!({
            "jsonrpc": "2.0", "method": "pullRequestsLoaded",
            "params": { "problem": null, "pullRequests": [{
                "id": "PR", "number": 7, "title": "Count", "author": "me", "body": "Uses digits.",
                "headBranch": "topic", "baseBranch": "main", "head": head.trim(),
                "url": "https://github.com/me/repo/pull/7", "isDraft": true, "checks": null,
                "hasConflicts": false, "autoMerge": false, "basedOn": null, "stack": null,
                "place": { "indent": 0, "isBased": false, "on": null, "rail": null },
                "pending": 0
            }] }
        })
    );

    server.notify("openPullRequest", json!({ "id": "PR" }))?;
    let (mut ready, mut listed, mut threads) = (None, None, None);
    while ready.is_none() || listed.is_none() || threads.is_none() {
        let (method, params) =
            server.wait_for(|method, params| Some((method.to_owned(), params.clone())))?;
        match method.as_str() {
            "pullRequestReady" => ready = Some(params),
            "commitFilesLoaded" => listed = Some(params),
            "threadsLoaded" => threads = Some(params),
            _ => {}
        }
    }
    assert_eq!(
        ready,
        Some(json!({
            "id": "PR", "head": head.trim(), "start": base.trim(), "since": null,
            "choices": [{ "kind": "all", "since": null }]
        }))
    );
    let of = json!({ "kind": "pullRequest", "id": "PR" });
    let listed = listed.context("no files are listed")?;
    assert_eq!(listed["files"][0]["path"], "a");
    assert_eq!(listed["files"][0]["lineCounts"], Value::Null);
    let comment = json!({
        "id": "C", "author": "you", "created": 60, "body": "Why?", "isPending": false
    });
    assert_eq!(
        threads,
        Some(json!({
            "pullRequest": "PR",
            "threads": [
                {
                    "id": "on", "path": "file", "place": "file R2", "state": "open",
                    "isOutdated": false, "comments": [comment]
                },
                {
                    "id": "outdated", "path": "file", "place": "file R2", "state": "open",
                    "isOutdated": true, "comments": [comment]
                }
            ],
            "remarks": [{ "author": "", "created": 120, "body": "Good", "kind": "approved" }],
            "rows": []
        }))
    );

    server.notify("loadPullRequestLineCounts", json!({ "id": "PR" }))?;
    let counted = server.wait_for(|method, params| {
        let file = &params["files"][0];
        let is_complete = method == "commitFilesLoaded"
            && !file["lineCounts"].is_null()
            && !file["viewed"].is_null();
        is_complete.then(|| params.clone())
    })?;
    assert_eq!(
        counted,
        json!({ "of": of, "isOrdered": false, "conflictingPaths": [], "files": [
            {
                "path": "a", "displayPath": "a", "previousPath": null, "status": "A",
                "lineCounts": { "added": 1, "deleted": 0 }, "viewed": "unviewed"
            },
            {
                "path": "file", "displayPath": "file", "previousPath": null, "status": "M",
                "lineCounts": { "added": 1, "deleted": 1 }, "viewed": "changedSince"
            }
        ] })
    );

    let diff = server.diff(&repository, Some("file"), 1)?;
    let rows = diff["rows"].as_array().context("no rows")?;
    let added = rows.iter().position(|row| text(row) == "+2");
    let added = added.context("the added line isn't shown")?;
    assert_eq!(rows[added]["spans"][0]["foreground"], json!(2), "green");
    assert_eq!(
        diff["threads"],
        json!([{ "thread": "on", "firstRow": added, "lastRow": added }])
    );
    assert_eq!(headings(&diff), ["diff --git a/file b/file"]);

    let diff = server.diff(&repository, None, 2)?;
    assert_eq!(
        headings(&diff),
        ["diff --git a/a b/a", "diff --git a/file b/file"]
    );
    let mut starts: Vec<_> = (diff["rows"].as_array().into_iter().flatten())
        .filter_map(|row| Some((row["path"].as_str()?, text(row))))
        .collect();
    starts.dedup_by_key(|(path, _)| *path); // Each message names the file of its first row.
    assert_eq!(
        starts,
        [
            ("a", "diff --git a/a b/a".to_owned()),
            ("file", "diff --git a/file b/file".to_owned())
        ]
    );
    let row = diff["threads"][0]["firstRow"].as_u64();
    let row = usize::try_from(row.context("the thread isn't shown")?)?;
    assert_eq!(text(&diff["rows"][row]), "+2");
    Ok(())
}

#[test]
fn places_the_pull_requests_that_go_together() -> Result<()> {
    let dir = reviewed()?;
    let gh = std::fs::read_to_string(dir.path().join("gh"))?;
    let (start, node) = gh
        .split_once(r#""pullRequests":{"nodes":["#)
        .context("no pull requests")?;
    let (node, end) = node.split_once("]}}}}'").context("no end")?;
    let node: Value = serde_json::from_str(node)?;
    let pull_request = |number: u32, base: &str, position: Option<u32>| {
        let mut node = node.clone();
        node["number"] = number.into();
        node["id"] = format!("PR{number}").into();
        node["headRefName"] = format!("topic{number}").into();
        node["baseRefName"] = base.into();
        if let Some(position) = position {
            node["stack"] = json!({ "number": 1, "baseRefName": "main", "size": 2 });
            node["stackEntry"] = json!({ "position": position });
        }
        node.to_string()
    };
    let nodes = [
        pull_request(9, "topic7", None),
        pull_request(8, "topic7", Some(2)),
        pull_request(7, "main", Some(1)),
    ];
    let gh = format!(
        r#"{start}"pullRequests":{{"nodes":[{}]}}}}}}}}'{end}"#,
        nodes.join(",")
    );
    write_executable(&dir.path().join("gh"), &gh)?;

    let mut server = Server::start(dir.path())?;
    server.initialize(&dir.path().join("repository"))?;
    server.notify("loadPullRequests", Value::Null)?;
    let loaded = server.event("pullRequestsLoaded")?;
    let listed = loaded["pullRequests"].as_array().context("no list")?;
    let places: Vec<_> = (listed.iter())
        .map(|it| (it["number"].clone(), it["place"].clone()))
        .collect();
    let place = |indent: u32, is_based: bool, on: Value, rail: Value| json!({ "indent": indent, "isBased": is_based, "on": on, "rail": rail });
    assert_eq!(
        places,
        [
            (json!(7), place(0, false, Value::Null, "lowest".into())),
            (json!(8), place(0, false, Value::Null, "highest".into())),
            (json!(9), place(1, true, 7.into(), Value::Null)),
        ]
    );
    Ok(())
}

#[test]
fn answers_what_it_cant_take_with_an_error() -> Result<()> {
    let dir = reviewed()?;
    let mut server = Server::start(dir.path())?;
    let error = |reply: Value| reply["error"]["message"].as_str().map(str::to_owned);

    server.send("{")?;
    let reply = server.receive()?;
    assert_eq!(reply["id"], Value::Null);
    assert!(error(reply).is_some_and(|error| error.starts_with("not JSON")));
    let reply = server.call("merge", Value::Null)?;
    assert_eq!(reply["id"], 1);
    assert!(error(reply).is_some_and(|error| error.contains("unknown variant `merge`")));
    server.notify("loadPullRequests", Value::Null)?;
    assert_eq!(
        server.receive()?["params"],
        json!({ "of": null, "message": "Send `initialize` first" })
    );
    let options = json!({ "protocolVersion": 0, "repository": dir.path(), "isDark": true });
    let reply = server.call("initialize", options)?;
    assert!(error(reply).is_some_and(|error| error.contains("version 1 of the protocol, not 0")));
    Ok(())
}

#[test]
fn says_what_a_failure_is_of() -> Result<()> {
    let dir = reviewed()?;
    let repository = dir.path().join("repository");
    let mut server = Server::start(dir.path())?;
    server.initialize(&repository)?;
    let of = json!({ "kind": "changes", "of": { "kind": "pullRequest", "id": "PR" } });
    server.notify("openPullRequest", json!({ "id": "PR" }))?;
    assert_eq!(server.receive()?["params"]["of"], of, "it isn't listed yet");
    let of_diff = server.diff(&repository, None, 3).err();
    let of_diff = of_diff.context("it isn't open yet")?.to_string();
    assert!(
        of_diff.contains(r#""of":{"id":3,"kind":"diff"}"#),
        "{of_diff}"
    );
    Ok(())
}

#[test]
fn orders_the_files_as_a_renderer_says() -> Result<()> {
    let dir = reviewed()?;
    std::fs::create_dir(dir.path().join("poorgit"))?;
    std::fs::write(
        dir.path().join("poorgit/config.yml"),
        r#"git:
  diffRenderers:
    - fileOrderCommand: |-
        echo '{"files": [{"path": "file"}]}'
"#,
    )?;
    let repository = dir.path().join("repository");
    let mut server = Server::start(dir.path())?;
    let initialized = server.initialize(&repository)?;
    assert_eq!(initialized["result"]["canOrderFiles"], true);
    let paths = |files: &Value| -> Vec<String> {
        let files = files["files"].as_array().into_iter().flatten();
        let paths = files.filter_map(|file| file["path"].as_str());
        paths.map(str::to_owned).collect()
    };
    server.notify("layOutCommitFiles", json!({ "layout": "flat" }))?;
    let opened = server.open_pull_request()?;
    assert_eq!(paths(&opened), ["a", "file"]);
    server.notify("layOutCommitFiles", json!({ "layout": "ordered" }))?;
    let ordered = server.wait_for(|method, params| {
        (method == "commitFilesLoaded" && params["isOrdered"] == true).then(|| paths(params))
    })?;
    assert_eq!(ordered, ["file", "a"], "those it leaves out last");
    let diff = server.diff(&repository, None, 1)?;
    assert_eq!(
        headings(&diff),
        ["diff --git a/file b/file", "diff --git a/a b/a"]
    );
    Ok(())
}

#[test]
fn marks_files_as_viewed_and_sends_the_marks_before_it_stops() -> Result<()> {
    let dir = reviewed()?;
    let mut server = Server::start(dir.path())?;
    server.initialize(&dir.path().join("repository"))?;
    let has_marks = |files: &Value| !files["files"][0]["viewed"].is_null();
    // The marks may be loaded before the files, and are with them then.
    if !has_marks(&server.open_pull_request()?) {
        server.wait_for(|method, params| {
            (method == "commitFilesLoaded" && has_marks(params)).then_some(())
        })?;
    }
    let mark =
        |path: &str| json!({ "pullRequest": "PR", "path": path, "viewed": true, "goesOn": true });
    server.notify(
        "findNextToView",
        json!({ "pullRequest": "PR", "after": "a" }),
    )?;
    let next = |path: Value| json!({ "pullRequest": "PR", "path": path });
    assert_eq!(server.event("nextToView")?, next("file".into()));

    server.notify("markViewed", mark("a"))?;
    let marked = server.event("commitFilesLoaded")?;
    assert_eq!(marked["files"][0]["viewed"], "viewed");
    assert_eq!(
        server.event("viewedMarksChanged")?,
        json!({ "pullRequest": "PR", "isSending": true, "failure": null })
    );
    assert_eq!(server.event("nextToView")?, next("file".into()));
    server.notify("markViewed", mark("file"))?;
    assert_eq!(server.event("nextToView")?, next(Value::Null));
    server.notify("markViewed", mark("gone"))?;
    let refused = server.event("failed")?;
    assert_eq!(refused["of"], json!({ "kind": "viewing" }));

    drop(server.stdin);
    assert!(server.process.wait()?.success());
    let sent = std::fs::read_to_string(dir.path().join("marks"))?;
    for path in ["path1=a", "path2=file"] {
        assert!(sent.contains(path), "{sent}");
    }
    Ok(())
}

#[test]
fn shows_only_the_changes_since_a_commit() -> Result<()> {
    let dir = reviewed()?;
    let repository = dir.path().join("repository");
    let hash = || anyhow::Ok(git(&repository, &["rev-parse", "HEAD"])?.trim().to_owned());
    let seen = hash()?;
    std::fs::write(repository.join("a"), "newer\n")?;
    git(&repository, &["commit", "-qam", "Again"])?;
    let gh = std::fs::read_to_string(dir.path().join("gh"))?;
    write_executable(&dir.path().join("gh"), &gh.replace(&seen, &hash()?))?;

    let mut server = Server::start(dir.path())?;
    server.initialize(&repository)?;
    server.notify("loadPullRequests", Value::Null)?;
    server.event("pullRequestsLoaded")?;
    server.notify("openPullRequest", json!({ "id": "PR" }))?;
    let show = |since: Value| json!({ "pullRequest": "PR", "since": since });
    // A frontend that restarts it shows what was shown before, without waiting for the commits.
    server.notify("showChangesSince", show(seen.as_str().into()))?;
    let ready = server.event("pullRequestReady")?;
    assert_eq!(
        (&ready["since"], &ready["start"]),
        (&json!(seen), &json!(seen))
    );
    assert_eq!(
        ready["choices"],
        json!([
            { "kind": "all", "since": null },
            { "kind": "lastCommits", "count": 1, "subject": "Again", "since": seen }
        ])
    );
    let paths = |files: &Value| -> Vec<Value> {
        let files = files["files"].as_array().into_iter().flatten();
        files.map(|file| file["path"].clone()).collect()
    };
    assert_eq!(paths(&server.event("commitFilesLoaded")?), ["a"]);
    server.notify("showChangesSince", show(Value::Null))?;
    assert_eq!(server.event("pullRequestReady")?["since"], Value::Null);
    assert_eq!(paths(&server.event("commitFilesLoaded")?), ["a", "file"]);
    Ok(())
}

#[test]
fn names_the_files_that_conflict() -> Result<()> {
    let dir = reviewed()?;
    let repository = dir.path().join("repository");
    git(&repository, &["checkout", "-q", "-b", "base", "HEAD~1"])?;
    std::fs::write(repository.join("file"), "one\nzwei\nthree\n")?;
    git(&repository, &["commit", "-qam", "Moved on"])?;
    let tip = git(&repository, &["rev-parse", "HEAD"])?;
    let conflicting = format!(
        r#""mergeable":"CONFLICTING","baseRef":{{"target":{{"oid":"{}"}}}}"#,
        tip.trim()
    );
    let gh = std::fs::read_to_string(dir.path().join("gh"))?;
    let gh = gh.replace(r#""mergeable":"MERGEABLE""#, &conflicting);
    write_executable(&dir.path().join("gh"), &gh)?;

    let mut server = Server::start(dir.path())?;
    server.initialize(&repository)?;
    server.notify("loadPullRequests", Value::Null)?;
    let listed = server.event("pullRequestsLoaded")?;
    assert_eq!(listed["pullRequests"][0]["hasConflicts"], true);
    server.notify("openPullRequest", json!({ "id": "PR" }))?;
    let conflicting = server.wait_for(|method, params| {
        let paths = &params["conflictingPaths"];
        (method == "commitFilesLoaded" && *paths != json!([])).then(|| paths.clone())
    })?;
    assert_eq!(conflicting, json!(["file"]));
    Ok(())
}

#[test]
fn asks_which_remote_pull_requests_go_into() -> Result<()> {
    let dir = reviewed()?;
    let repository = dir.path().join("repository");
    let other = ["remote", "add", "other", "git@github.com:other/repo.git"];
    git(&repository, &other)?;
    let mut server = Server::start(dir.path())?;
    server.initialize(&repository)?;
    server.notify("loadPullRequests", Value::Null)?;
    assert_eq!(
        server.receive()?["params"],
        json!({ "remotes": ["origin", "other"] })
    );
    server.notify("setBaseRemote", json!({ "name": "origin" }))?;
    let loaded = server.event("pullRequestsLoaded")?;
    assert_eq!(loaded["pullRequests"][0]["id"], "PR");
    Ok(())
}

#[test]
fn asks_for_the_credentials_that_a_fetch_needs() -> Result<()> {
    let dir = reviewed()?;
    let repository = dir.path().join("repository");
    let head = git(&repository, &["rev-parse", "HEAD"])?;
    let gh = std::fs::read_to_string(dir.path().join("gh"))?;
    let missing = "1".repeat(40);
    write_executable(&dir.path().join("gh"), &gh.replace(head.trim(), &missing))?;
    let (ssh, answered) = (dir.path().join("ssh"), dir.path().join("answered"));
    let script = format!(
        "#!/bin/sh
printf \"Password for 'https://me@github.com': \" >/dev/tty
read -r answer </dev/tty
echo \"$answer\" >'{}'
exit 1",
        answered.display()
    );
    write_executable(&ssh, &script)?;
    let ssh = ssh.to_str().context("not UTF-8")?;
    git(&repository, &["config", "core.sshCommand", ssh])?;

    let mut server = Server::start(dir.path())?;
    server.initialize(&repository)?;
    server.notify("loadPullRequests", Value::Null)?;
    server.event("pullRequestsLoaded")?;
    server.notify("openPullRequest", json!({ "id": "PR" }))?;
    assert_eq!(
        server.event("credentialRequested")?,
        json!({ "credential": "password", "isSecret": true })
    );
    server.notify("answerCredential", json!({ "answer": "secret" }))?;
    let failed = server.event("commitFilesLoaded").err().context("fetched")?;
    assert!(
        failed.to_string().contains(r#""kind":"pullRequest""#),
        "{failed}"
    );
    assert_eq!(std::fs::read_to_string(answered)?, "secret\n");
    Ok(())
}

#[test]
fn reviews_a_pull_request_and_gives_agents_comments() -> Result<()> {
    let dir = reviewed()?;
    let repository = dir.path().join("repository");
    let (asked, given) = (dir.path().join("asked"), dir.path().join("given"));
    let head = git(&repository, &["rev-parse", "HEAD"])?;
    let answers = format!(
        r#"case "$*" in
  *'states: PENDING) {{ nodes {{ id }} }}'*)
    echo '{{"data": {{"node": {{"headRefOid": "{}", "reviews": {{"nodes": [{{"id": "R"}}]}}}}}}}}' ;;
  *'PullRequestReviewComment {{ state }}'*) echo '{{"data": {{"node": {{"state": "PENDING"}}}}}}' ;;
  *mutation*) echo "$*" >>'{}'
    echo '{{"data": {{"addPullRequestReviewThread": {{"thread": {{"id": "T"}}}}}}}}' ;;"#,
        head.trim(),
        asked.display()
    );
    let gh = std::fs::read_to_string(dir.path().join("gh"))?;
    let gh = gh.replacen("case \"$*\" in", &answers, 1);
    write_executable(&dir.path().join("gh"), &gh)?;
    std::fs::create_dir(dir.path().join("poorgit"))?;
    std::fs::write(
        dir.path().join("poorgit/config.yml"),
        format!(
            "agents:\n  - name: Notes\n    command: cat >'{}'\n",
            given.display()
        ),
    )?;

    let mut server = Server::start(dir.path())?;
    server.initialize(&repository)?;
    server.open_pull_request()?;
    let diff = server.diff(&repository, Some("file"), 1)?;
    // The threads on it may be loaded after it.
    let mut rows = diff["rows"].as_array().context("no rows")?.iter();
    let row = rows.position(|row| text(row) == "+2").context("no row")?;
    let on = json!([{ "thread": "on", "firstRow": row, "lastRow": row }]);
    let done = |done: &str| json!({ "done": done, "failure": null });

    let comment = json!({ "slot": 0, "firstRow": row, "lastRow": row, "body": "Why not 3?" });
    server.notify("commentInReview", comment)?;
    assert_eq!(
        server.event("reviewChanged")?,
        done("Added to your pending review of #7")
    );
    let again = server.event("threadsLoaded")?;
    assert_eq!(again["rows"], json!([{ "diff": 1, "rows": on }]));
    let reply = json!({ "pullRequest": "PR", "thread": "on", "body": "As it is a digit" });
    server.notify("replyToThread", reply)?;
    server.event("reviewChanged")?;
    server.notify(
        "deleteReviewComment",
        json!({ "pullRequest": "PR", "id": "C" }),
    )?;
    server.event("reviewChanged")?;
    let submission = json!({ "pullRequest": "PR", "verdict": "requestChanges", "summary": "No" });
    server.notify("submitReview", submission)?;
    assert_eq!(
        server.event("reviewChanged")?,
        done("Requested changes to #7")
    );
    let asked = std::fs::read_to_string(asked)?;
    for part in [
        "line: 2, side: RIGHT",
        "Why not 3?",
        "thread=on",
        "id=C",
        "REQUEST_CHANGES",
    ] {
        assert!(asked.contains(part), "{part} isn't in {asked}");
    }

    server.notify("findAgents", Value::Null)?;
    let agents = server.event("agentsFound")?;
    let agents = agents["inRepository"].as_array().context("no agents")?;
    let notes = agents.iter().find(|agent| agent["name"] == "Notes");
    let notes = &notes.context("not listed")?["id"];
    let target = json!({ "kind": "thread", "id": "on" });
    server.notify(
        "sendToAgent",
        json!({ "agent": notes, "slot": 0, "target": target, "text": "Do so" }),
    )?;
    assert_eq!(
        server.event("sentToAgent")?,
        json!({ "to": "Notes", "isPasted": false, "failure": null })
    );
    let given = std::fs::read_to_string(given)?;
    assert!(
        given.contains("Do so") && given.contains("> Why?"),
        "{given}"
    );
    Ok(())
}

#[test]
fn stops_when_the_frontend_goes() -> Result<()> {
    let dir = reviewed()?;
    let mut server = Server::start(dir.path())?;
    server.initialize(&dir.path().join("repository"))?;
    drop(server.stdin);
    assert!(server.process.wait()?.success());
    Ok(())
}
