// Serves the fixture vault the way a hosted wiki runs: a named remote
// (`vulcan mcp remote run`) behind an HTTPS proxy, with web sign-in through
// the local IndieAuth issuer in issuer.mjs (signin.spec.ts). Everything is
// under e2e/.run-signin/: a fresh copy of the vault and this device's
// configuration (XDG directories), so the machine's own remotes are never
// touched. The proxy's certificate is self-signed and made per run with
// openssl; the tests' browser ignores HTTPS errors.
import { spawn, spawnSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { request as forward } from "node:http";
import { createServer } from "node:https";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { startIssuer } from "./issuer.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const run = join(here, ".run-signin");
const vault = join(run, "vault");
const binary = resolve(process.env.VULCAN_BIN ?? join(here, "..", "..", "target", "debug", "vulcan"));
const port = Number(process.env.E2E_SIGNIN_PORT ?? 38768);
const listenerPort = port + 1;
const issuerPort = port + 2;

rmSync(run, { recursive: true, force: true });
cpSync(join(here, "fixtures", "vault"), vault, { recursive: true });
mkdirSync(join(vault, ".vulcan"), { recursive: true });
for (const name of ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"]) {
  process.env[name] = join(run, name.toLowerCase());
  mkdirSync(process.env[name], { recursive: true });
}
process.env.VULCAN_DEVICE_NAME = "e2e";

const { server: issuer, me } = startIssuer(issuerPort);
// The vault knows the issuer's person as Eric, so the app names them.
const config = readFileSync(join(here, "fixtures", "config.toml"), "utf8");
if (!config.includes("[hub.humans.eric]\n")) throw new Error("the fixture config lost [hub.humans.eric]");
writeFileSync(
  join(vault, ".vulcan", "config.toml"),
  config.replace("[hub.humans.eric]\n", `[hub.humans.eric]\nme = "${me}"\n`),
);

function vulcan(...args) {
  const result = spawnSync(binary, args, { encoding: "utf8" });
  if (result.status !== 0) {
    console.error(`vulcan ${args.join(" ")} failed:\n${result.stderr}`);
    process.exit(result.status ?? 1);
  }
  return result.stdout;
}
vulcan("--root", vault, "scan");
vulcan("vault", "add", "e2e", vault);
vulcan(
  "mcp", "remote", "init", "e2e", "--wiki", "e2e", "--identity", me,
  "--public-url", `https://127.0.0.1:${port}/mcp`, "--bind", `127.0.0.1:${listenerPort}`,
  "--ceiling-profile", "writer", "--default-profile", "writer",
);
// An agent's service token, which the tests post to the hub with.
const token = JSON.parse(
  vulcan("mcp", "connections", "create-token", "agent", "--profile", "writer", "--expires", "1d", "--output", "json"),
);
writeFileSync(join(run, "agent-token"), token.token);

const tls = join(run, "tls");
mkdirSync(tls);
const made = spawnSync(
  "openssl",
  [
    "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "2",
    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
    "-keyout", join(tls, "key.pem"), "-out", join(tls, "cert.pem"),
  ],
  { stdio: ["ignore", "ignore", "inherit"] },
);
if (made.status !== 0) {
  console.error("could not make the proxy's certificate with openssl");
  process.exit(made.status ?? 1);
}

// The remote discovers the issuer's endpoints as it starts.
await new Promise((ready) => (issuer.listening ? ready() : issuer.once("listening", ready)));
const remote = spawn(binary, ["mcp", "remote", "run", "e2e"], { stdio: "inherit" });

// The TLS-terminating proxy in front of the loopback listener, streaming
// (the live stream never ends).
const proxy = createServer(
  { key: readFileSync(join(tls, "key.pem")), cert: readFileSync(join(tls, "cert.pem")) },
  (request, response) => {
    const upstream = forward(
      { host: "127.0.0.1", port: listenerPort, path: request.url, method: request.method, headers: request.headers },
      (answer) => {
        response.writeHead(answer.statusCode ?? 502, answer.headers);
        answer.pipe(response);
      },
    );
    upstream.on("error", () => {
      if (!response.headersSent) response.writeHead(502);
      response.end();
    });
    request.pipe(upstream);
  },
);
proxy.listen(port, "127.0.0.1");

for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => remote.kill(signal));
remote.on("exit", (code) => process.exit(code ?? 0));
