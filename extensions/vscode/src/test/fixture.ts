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

/** What `gh` answers a request that has `text` in it. */
interface Answer {
  text: string;
  data?: unknown;
  /** Why it fails instead. */
  refusal?: string;
}

/** A repository whose pull request #7 changes `count` and `main`, and a `gh` that knows of it. */
export class Fixture {
  readonly repository: string;
  private readonly requests: string;
  private readonly answers: string;
  private readonly initial: string;
  private readonly moved: string;

  /** The one that `create` made in `directory`, which the tests are told of. */
  constructor(private readonly directory = process.env[DIRECTORY] ?? "") {
    this.repository = path.join(directory, "repository");
    this.requests = path.join(directory, "requests");
    this.answers = path.join(directory, "answers.json");
    this.initial = path.join(directory, "initial.json");
    this.moved = path.join(directory, "moved.json");
  }

  static create(directory: string): Fixture {
    const fixture = new Fixture(directory);
    const { repository } = fixture;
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
    const newer = commit({ count: "one\nII\n" });
    fs.writeFileSync(fixture.initial, JSON.stringify(answers(base, head)));
    fs.writeFileSync(fixture.moved, JSON.stringify(answers(base, newer)));
    fixture.reset();
    fs.writeFileSync(fixture.gh, ghScript(fixture.requests, fixture.answers), { mode: 0o755 });
    return fixture;
  }

  /** What poorgit runs with. */
  get env(): Record<string, string> {
    return { ...ISOLATED, GH_PATH: this.gh, XDG_CONFIG_HOME: this.directory, [DIRECTORY]: this.directory };
  }

  /** Has `gh` answer as at first, and forgets what it was asked. */
  reset(): void {
    this.replaceAnswers(fs.readFileSync(this.initial, "utf8"));
    fs.writeFileSync(this.requests, "");
  }

  /** Has the pull request get a commit that changes `count` again. */
  pushCommit(): void {
    this.replaceAnswers(fs.readFileSync(this.moved, "utf8"));
  }

  /** What was asked of `gh` that has `text` in it. */
  requestsWith(text: string): string[] {
    const requests: string[] = fs.readFileSync(this.requests, "utf8").split("\0");
    return requests.filter((request) => request.includes(text));
  }

  /** Has `gh` give `answer` from now on. */
  answer(answer: Answer): void {
    const answers: Answer[] = JSON.parse(fs.readFileSync(this.answers, "utf8"));
    this.replaceAnswers(JSON.stringify([answer, ...answers]));
  }

  /** In one step, as a `gh` that a refresh started may be reading them. */
  private replaceAnswers(answers: string): void {
    const replacement = `${this.answers}.new`;
    fs.writeFileSync(replacement, answers);
    fs.renameSync(replacement, this.answers);
  }

  private get gh(): string {
    return path.join(this.directory, "gh");
  }
}

/** By text in the query, the first that matches. */
function answers(base: string, head: string): Answer[] {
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
    stack: null,
    stackEntry: null,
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
    { text: "arkFileAsViewed", data: {} },
    { text: "mergePullRequest(", data: {} },
    { text: "addPullRequestReviewThread(", data: { addPullRequestReviewThread: { thread: { id: "new" } } } },
    { text: "submitPullRequestReview(", data: {} },
    {
      text: "states: PENDING) { nodes { id } }",
      data: { node: { headRefOid: head, reviews: { nodes: [{ id: "review" }] } } },
    },
    { text: "mergeStateStatus isMergeQueueEnabled", data: { node: merges } },
    { text: "viewerViewedState", data: { node: { files } } },
    { text: "PullRequest { headRefOid }", data: { node: { headRefOid: head } } },
    { text: "reviewThreads", data: { node: threads } },
    {
      text: "pullRequests(",
      data: { repository: { defaultBranchRef: { name: "main" }, pullRequests: { nodes: [pullRequest] } } },
    },
  ];
}

function ghScript(requests: string, answers: string): string {
  return `#!/usr/bin/env node
const fs = require("node:fs");
const asked = process.argv.slice(2).join(" ");
fs.appendFileSync(${JSON.stringify(requests)}, asked + "\\0");
const answers = JSON.parse(fs.readFileSync(${JSON.stringify(answers)}, "utf8"));
const refusal = "not expected by the test: " + asked;
const answer = answers.find(({ text }) => asked.includes(text)) ?? { refusal };
if (asked.startsWith("auth ")) {
  console.log("token");
} else if (answer.refusal) {
  console.error(answer.refusal);
  process.exitCode = 1;
} else {
  console.log(JSON.stringify({ data: answer.data }));
}
`;
}
