import * as path from "node:path";

import Mocha from "mocha";

/** VS Code calls this in the process that the extension runs in. */
export async function run(): Promise<void> {
  const mocha = new Mocha({ ui: "tdd", color: true, timeout: 30_000 });
  mocha.addFile(path.join(__dirname, "extension.test.js"));
  await mocha.loadFilesAsync();
  const failures = await new Promise<number>((resolve) => mocha.run(resolve));
  if (failures > 0) {
    throw new Error(`${failures} failed`);
  }
}
