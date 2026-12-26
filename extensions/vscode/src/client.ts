import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";

import { type Command, type Event, type Initialize, type Initialized, PROTOCOL_VERSION } from "./protocol";

/** More than the ten seconds that it gives the marks on viewed files to be sent. */
const STOP_WAIT_MS = 15_000;

type Params<Method extends Event["method"]> = Extract<Event, { method: Method; params: unknown }>["params"];

/** What the diff of a pull request is between. */
export type Commits = Omit<Params<"pullRequestReady">, "id">;

export type ChangedFiles = Omit<Params<"commitFilesLoaded">, "of">;

export type Conversation = Pick<Params<"threadsLoaded">, "threads" | "remarks">;

/** What can be done with a pull request, for the user to choose from. */
export type Offered = Omit<Params<"changesOffered">, "pullRequest">;

/** A `poorgit-json` that serves one repository. */
export class Client {
  private readonly process: ChildProcessWithoutNullStreams;
  private readonly initialized = Promise.withResolvers<Initialized>();
  private readonly exited = Promise.withResolvers<void>();

  /** `onStopped` is told why it stopped, unless `dispose` had it stop. */
  constructor(
    program: string,
    log: (text: string) => void,
    private readonly onEvent: (event: Event) => void,
    private onStopped: (failure: Error) => void,
  ) {
    this.process = spawn(program);
    this.process.on("error", (error) => this.stopped(new Error(`Couldn't run ${program}: ${error.message}`)));
    this.process.on("exit", (code, signal) => this.stopped(new Error(`${program} stopped (${signal ?? code})`)));
    // `exit` tells why it can't be written to.
    this.process.stdin.on("error", (error) => log(`writing to ${program}: ${error.message}`));
    this.process.stderr.setEncoding("utf8").on("data", log);
    let line = "";
    // Not `readline`, which also ends a line at U+2028, and JSON may have one in a string.
    this.process.stdout.setEncoding("utf8").on("data", (data: string) => {
      const [end = "", ...starts] = data.split("\n");
      line += end;
      for (const start of starts) {
        this.receive(line);
        line = start;
      }
    });
  }

  initialize(repository: string, isDark: boolean): Promise<Initialized> {
    const params: Initialize = { protocolVersion: PROTOCOL_VERSION, repository, isDark };
    this.write({ id: 1, method: "initialize", params });
    return this.initialized.promise;
  }

  send(command: Command): void {
    this.write(command);
  }

  /** Settled once it has stopped, which waits for the marks on viewed files to be sent. */
  dispose(): Promise<void> {
    this.onStopped = () => {};
    this.process.stdin.end();
    // It may hang, and the next one waits for it.
    const kill = setTimeout(() => this.process.kill("SIGKILL"), STOP_WAIT_MS);
    return this.exited.promise.finally(() => clearTimeout(kill));
  }

  private write(message: object): void {
    this.process.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
  }

  private receive(line: string): void {
    const message = JSON.parse(line);
    if (message.method) {
      this.onEvent(message);
    } else if (message.error) {
      this.initialized.reject(new Error(message.error.message));
    } else {
      this.initialized.resolve(message.result);
    }
  }

  private stopped(failure: Error): void {
    this.exited.resolve();
    this.initialized.reject(failure);
    this.onStopped(failure);
  }
}
