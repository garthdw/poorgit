import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { runTests } from "@vscode/test-electron";

import { createFixture } from "./fixture";

/** Runs `suite.ts` in the oldest VS Code that the extension supports, on a made-up repository. */
async function main(): Promise<void> {
  const extension = path.resolve(__dirname, "../..");
  const { engines } = JSON.parse(fs.readFileSync(path.join(extension, "package.json"), "utf8"));
  // Not in the checkout, as VS Code makes sockets in its profile, whose paths can't be long.
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "poorgit-"));
  try {
    const { repository, env } = createFixture(directory);
    const profile = path.join(directory, "profile");
    fs.mkdirSync(path.join(profile, "User"), { recursive: true });
    // Its log would be mostly of agents that no one is signed in to.
    fs.writeFileSync(path.join(profile, "User/settings.json"), JSON.stringify({ "chat.disableAIFeatures": true }));
    await runTests({
      version: engines.vscode.replace("^", ""),
      extensionDevelopmentPath: extension,
      extensionTestsPath: path.join(__dirname, "suite.js"),
      extensionTestsEnv: env,
      launchArgs: [repository, "--disable-extensions", `--user-data-dir=${profile}`],
    });
  } finally {
    fs.rmSync(directory, { recursive: true, force: true, maxRetries: 5 });
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
