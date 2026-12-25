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
// A fixed device name, so the loopback connection is `loopback@e2e` on every machine: the
// fixture config gives it a triage role (threads.spec.ts pins a thread).
process.env.VULCAN_DEVICE_NAME = "e2e";

rmSync(run, { recursive: true, force: true });
cpSync(join(here, "fixtures", "vault"), vault, { recursive: true });
mkdirSync(join(vault, ".vulcan"), { recursive: true });
copyFileSync(join(here, "fixtures", "config.toml"), join(vault, ".vulcan", "config.toml"));
// A template for the create form (manage.spec.ts), kept out of the vault's notes.
mkdirSync(join(vault, ".vulcan", "templates"), { recursive: true });
writeFileSync(join(vault, ".vulcan", "templates", "Meeting.md"), "---\nkind: meeting\n---\n## Agenda\n");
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

// A hub thread about the task "Ship the guide" with a decision Eric
// answered, for the item page and "Add to Log" (docs/specs/hub-attention.md §6.2).
// The ask's title has Markdown an agent might put there, which the log line escapes.
function vulcan(...args) {
  const result = spawnSync(binary, ["--root", vault, ...args, "--output", "json"], { encoding: "utf8" });
  if (result.status !== 0) {
    console.error(`vulcan ${args.join(" ")} failed:\n${result.stderr}`);
    process.exit(result.status ?? 1);
  }
  return JSON.parse(result.stdout);
}
const started = vulcan(
  "hub", "post", "--to", "topic:coordination", "--task", "ship-guide", "--title", "Guide review",
  "Review the guide before Friday",
);
const asked = vulcan(
  "hub", "ask", "--type", "decision", "--title", "Release day #public [[Home]]",
  "--choice", "Friday", "--choice", "Monday", "--thread", started.thread.id, "human:eric",
);
vulcan("hub", "answer", "--as-human", "eric", asked.ask.id, "Friday");

// The vault as a Git repository with its first commit, for history.spec.ts;
// `.vulcan/` (the cache, the hub's log) stays out of it.
function git(...args) {
  const result = spawnSync(
    "git",
    ["-C", vault, "-c", "user.name=E2E", "-c", "user.email=e2e@example.test", ...args],
    { encoding: "utf8" },
  );
  if (result.status !== 0) {
    console.error(`git ${args.join(" ")} failed:\n${result.stderr}`);
    process.exit(result.status ?? 1);
  }
}
git("-c", "init.defaultBranch=main", "init", "-q");
writeFileSync(join(vault, ".git", "info", "exclude"), ".vulcan/\n");
git("add", "-A");
git("commit", "-q", "-m", "Start the field guide");

const server = spawn(
  binary,
  ["--root", vault, "mcp", "--transport", "http", "--bind", `127.0.0.1:${port}`],
  { stdio: "inherit" },
);
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => server.kill(signal));
server.on("exit", (code) => process.exit(code ?? 0));
