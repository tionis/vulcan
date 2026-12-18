// Serves the end-to-end fixture vault with Vulcan's HTTP listener: a fresh
// copy under e2e/.run/, scanned, then `vulcan mcp --transport http` on a
// loopback port. A loopback listener without a token admits local callers
// as a connection to its vault, which is how the tests read the app; no
// sign-in path is opened for them (docs/specs/wiki-shell.md §10 item 8).
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, cpSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const run = join(here, ".run");
const vault = join(run, "vault");
const binary = resolve(process.env.VULCAN_BIN ?? join(here, "..", "..", "target", "debug", "vulcan"));
const port = process.env.E2E_PORT ?? "38765";

rmSync(run, { recursive: true, force: true });
cpSync(join(here, "fixtures", "vault"), vault, { recursive: true });
mkdirSync(join(vault, ".vulcan"), { recursive: true });
copyFileSync(join(here, "fixtures", "config.toml"), join(vault, ".vulcan", "config.toml"));
// A folder larger than the explorer shows at once.
mkdirSync(join(vault, "wiki", "Archive"), { recursive: true });
for (let index = 1; index <= 250; index++) {
  writeFileSync(join(vault, "wiki", "Archive", `Entry ${index}.md`), `# Entry ${index}\n\nArchived.\n`);
}

const scan = spawnSync(binary, ["--root", vault, "scan"], { stdio: "inherit" });
if (scan.status !== 0) {
  console.error(`could not scan the fixture vault with ${binary}`);
  process.exit(scan.status ?? 1);
}

const server = spawn(
  binary,
  ["--root", vault, "mcp", "--transport", "http", "--bind", `127.0.0.1:${port}`],
  { stdio: "inherit" },
);
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => server.kill(signal));
server.on("exit", (code) => process.exit(code ?? 0));
