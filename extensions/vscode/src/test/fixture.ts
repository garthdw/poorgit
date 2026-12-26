import { execFileSync } from "node:child_process";
import * as fs from "node:fs";
import * as path from "node:path";

/** Keeps the user's settings from changing what git does. */
const ISOLATED = {
  GIT_CONFIG_GLOBAL: "/dev/null",
  GIT_CONFIG_SYSTEM: "/dev/null",
  GIT_AUTHOR_NAME: "me",
  GIT_AUTHOR_EMAIL: "me@example.com",
  GIT_COMMITTER_NAME: "me",
  GIT_COMMITTER_EMAIL: "me@example.com",
};

/** Tells the tests where the fixture is. */
const DIRECTORY = "POORGIT_TEST_DIRECTORY";

/** Makes a repository whose pull request #7 changes `count` and `main`, and a `gh` that knows of it. */
export function createFixture(directory: string): { repository: string; env: Record<string, string> } {
  const repository = path.join(directory, "repository");
  fs.mkdirSync(repository);
  const git = (...args: string[]) =>
    execFileSync("git", args, { cwd: repository, env: { ...process.env, ...ISOLATED }, encoding: "utf8" }).trim();
  const commit = (files: Record<string, string>) => {
    for (const [name, content] of Object.entries(files)) {
      fs.writeFileSync(path.join(repository, name), content);
    }
    git("add", ".");
    git("commit", "-q", "-m", "change");
    return git("rev-parse", "HEAD");
  };
  git("init", "-q", "-b", "main");
  git("remote", "add", "origin", "git@github.com:me/repo.git");
  const base = commit({ count: "one\ntwo\n", main: "count(two)\n" });
  const head = commit({ count: "one\n2\n", main: "count(2)\n" });
  const gh = path.join(directory, "gh");
  fs.writeFileSync(gh, ghScript(directory, answers(base, head)), { mode: 0o755 });
  return { repository, env: { ...ISOLATED, GH_PATH: gh, XDG_CONFIG_HOME: directory, [DIRECTORY]: directory } };
}

/** What was asked of `gh` that has `text` in it. */
export function requestsWith(text: string): string[] {
  const requests: string[] = fs.readFileSync(inFixture("requests"), "utf8").split("\0");
  return requests.filter((request) => request.includes(text));
}

/** Has `gh` refuse to merge for `reason`, or not any more. */
export function refuseMerges(reason: string | undefined): void {
  if (reason === undefined) {
    fs.rmSync(inFixture("refusal"));
  } else {
    fs.writeFileSync(inFixture("refusal"), reason);
  }
}

function inFixture(name: string): string {
  return path.join(process.env[DIRECTORY] ?? "", name);
}

/** By text in the query, the first that matches. */
function answers(base: string, head: string): [string, unknown][] {
  const pullRequest = {
    id: "PR",
    number: 7,
    title: "Count with digits",
    body: "Uses digits.",
    state: "OPEN",
    isDraft: false,
    url: "https://github.com/me/repo/pull/7",
    author: { login: "me" },
    headRepositoryOwner: { login: "me" },
    headRef: null,
    headRefName: "topic",
    headRefOid: head,
    baseRefName: "main",
    baseRefOid: base,
    mergeable: "MERGEABLE",
    autoMergeRequest: null,
    reviews: { nodes: [] },
  };
  const merges = {
    state: "OPEN",
    isDraft: false,
    baseRefName: "main",
    baseRef: { target: { oid: base }, associatedPullRequests: { nodes: [] } },
    headRefOid: head,
    mergeStateStatus: "CLEAN",
    isMergeQueueEnabled: false,
    isInMergeQueue: false,
    autoMergeRequest: null,
    stackAutoMergeRequest: null,
    viewerCanEnableAutoMerge: true,
    viewerCanEnableStackAutoMerge: true,
    viewerCanDisableAutoMerge: true,
    viewerCanDisableStackAutoMerge: true,
    mergeHeadline: "Merge #7",
    mergeBody: "",
    squashHeadline: "Count with digits (#7)",
    squashBody: "",
    repository: {
      defaultBranchRef: { name: "main" },
      mergeCommitAllowed: true,
      squashMergeAllowed: true,
      rebaseMergeAllowed: true,
      viewerDefaultMergeMethod: "SQUASH",
      autoMergeAllowed: true,
    },
  };
  const files = {
    nodes: ["count", "main"].map((name) => ({ path: name, viewerViewedState: "UNVIEWED" })),
    pageInfo: { hasNextPage: false, endCursor: null },
  };
  const threads = {
    headRefOid: head,
    reviewThreads: { nodes: [] },
    comments: { nodes: [] },
    reviews: { nodes: [] },
  };
  return [
    ["arkFileAsViewed", {}],
    ["mergePullRequest(", {}],
    ["entries(first", { node: { stack: null, stackEntry: null } }],
    ["mergeStateStatus isMergeQueueEnabled", { node: merges }],
    ["viewerViewedState", { node: { files } }],
    ["PullRequest { headRefOid }", { node: { headRefOid: head } }],
    ["reviewThreads", { node: threads }],
    ["pullRequests(", { repository: { defaultBranchRef: { name: "main" }, pullRequests: { nodes: [pullRequest] } } }],
  ];
}

function ghScript(directory: string, answers: [string, unknown][]): string {
  return `#!/usr/bin/env node
const fs = require("node:fs");
const directory = ${JSON.stringify(directory)};
const asked = process.argv.slice(2).join(" ");
fs.appendFileSync(directory + "/requests", asked + "\\0");
const answer = ${JSON.stringify(answers)}.find(([text]) => asked.includes(text));
if (asked.includes("mergePullRequest(") && fs.existsSync(directory + "/refusal")) {
  console.error(fs.readFileSync(directory + "/refusal", "utf8"));
  process.exitCode = 1;
} else if (asked.startsWith("auth ")) {
  console.log("token");
} else if (answer) {
  console.log(JSON.stringify({ data: answer[1] }));
} else {
  console.error("not expected by the test: " + asked);
  process.exitCode = 1;
}
`;
}
