"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const {
  VulcanRemoteViewsClient,
  normalizeRemoteUrl,
} = require("../protocol");

const READ_TOKEN = `vat_01JABCDEFGHJKMNPQRSTVWXYZ0_${"r".repeat(43)}`;
const COMPANION_TOKEN = "c".repeat(43);

/** The documented proxy's `@views` allowlist: methods and exact paths. */
function documentedAllowlist() {
  const caddyfile = fs.readFileSync(path.join(__dirname, "..", "proxy", "Caddyfile"), "utf8");
  const block = caddyfile.split("@views {")[1].split("}")[0];
  const words = (directive) => block.split("\n")
    .map((line) => line.trim())
    .filter((line) => line.startsWith(`${directive} `))
    .flatMap((line) => line.split(/\s+/).slice(1));
  return { methods: words("method"), paths: words("path") };
}

async function listen(server) {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return `http://127.0.0.1:${server.address().port}`;
}

/**
 * A daemon stand-in for wiki `notes` that knows one token and its scope, and
 * a proxy in front of it applying `allowlist` as the Caddyfile does.
 */
async function fixture(t, { scope = "read", wiki = "notes", allowlist = documentedAllowlist() } = {}) {
  const daemonRequests = [];
  const daemon = http.createServer((request, response) => {
    daemonRequests.push({ method: request.method, url: request.url });
    response.setHeader("content-type", "application/json");
    const send = (status, value) => {
      response.statusCode = status;
      response.end(JSON.stringify(value));
    };
    if (request.headers.authorization !== `Bearer ${READ_TOKEN}`
      || request.headers["vulcan-protocol-version"] !== "1") {
      return send(401, { kind: "permission_denied", detail: "missing or invalid bearer credential" });
    }
    if (request.method !== "GET" && scope === "read") {
      return send(403, { kind: "permission_denied", detail: "this API token is read-only" });
    }
    const url = new URL(request.url, "http://daemon");
    if (url.pathname === "/capabilities") {
      return send(200, { protocol_version: 1, credential: { scope, wiki_id: wiki } });
    }
    if (url.pathname === "/notes/calendar/generations") {
      return send(200, { sources: [{ source: "team", refreshed_unix_seconds: 1, generation: 3 }] });
    }
    if (url.pathname === "/notes/calendar/agenda") {
      return send(200, {
        sources: [{ source: "team", refreshed_unix_seconds: 1 }],
        occurrences: [{ source: "team", summary: "Design review", start: { kind: "date_time", local: "2026-12-03T12:00" } }],
        window: { from: url.searchParams.get("from"), to: url.searchParams.get("to") },
      });
    }
    if (url.pathname === "/notes/contacts/person") {
      return send(200, { path: url.searchParams.get("path"), contacts: [{ uid: "kim", source: "people" }], events: [] });
    }
    return send(404, { kind: "not_found", detail: "no such route for this API token" });
  });
  const daemonUrl = await listen(daemon);
  const proxyRequests = [];
  const proxy = http.createServer((request, response) => {
    const pathname = new URL(request.url, "http://proxy").pathname;
    proxyRequests.push({ method: request.method, url: request.url });
    if (!allowlist.methods.includes(request.method) || !allowlist.paths.includes(pathname)) {
      response.statusCode = 404;
      response.setHeader("content-type", "text/plain");
      response.end("Not found");
      return;
    }
    const upstream = http.request(`${daemonUrl}${request.url}`, {
      method: request.method,
      headers: request.headers,
    }, (answer) => {
      response.writeHead(answer.statusCode, answer.headers);
      answer.pipe(response);
    });
    request.pipe(upstream);
  });
  const proxyUrl = await listen(proxy);
  t.after(() => {
    daemon.close();
    proxy.close();
  });
  return { proxyUrl, daemonRequests, proxyRequests };
}

/** The companion's transport, over fetch rather than Obsidian's requestUrl. */
async function request({ url, method, headers, body }) {
  const response = await fetch(url, { method, headers, body });
  return { status: response.status, text: await response.text() };
}

function remote(baseUrl, token = READ_TOKEN, wiki = "notes") {
  return new VulcanRemoteViewsClient({ baseUrl, token, wiki, request });
}

test("remote endpoints must be HTTPS without credentials, query, or fragment", () => {
  assert.equal(normalizeRemoteUrl("https://vulcan.example.com"), "https://vulcan.example.com");
  assert.equal(normalizeRemoteUrl("https://example.com/vulcan/"), "https://example.com/vulcan");
  assert.equal(normalizeRemoteUrl("http://127.0.0.1:8443"), "http://127.0.0.1:8443");
  assert.throws(() => normalizeRemoteUrl("http://vulcan.example.com"), /HTTPS/);
  assert.throws(() => normalizeRemoteUrl("https://user:secret@vulcan.example.com"), /credentials/);
  assert.throws(() => normalizeRemoteUrl("https://vulcan.example.com/?token=x"), /query/);
  assert.throws(() => normalizeRemoteUrl("not a url"), /absolute HTTPS URL/);
});

test("the remote client never takes the companion credential or a malformed token", () => {
  for (const token of [COMPANION_TOKEN, "", "vat_short", `${READ_TOKEN}\n`.replace("vat_", "vat-")]) {
    assert.throws(() => remote("https://vulcan.example.com", token), /read-only API token/);
  }
  assert.throws(() => remote("https://vulcan.example.com", READ_TOKEN, ""), /wiki ID/);
  const client = remote("https://vulcan.example.com");
  for (const write of ["sync", "pause", "resume", "request", "connectEvents", "conflicts"]) {
    assert.equal(client[write], undefined, write);
  }
});

test("the views read through the documented proxy with a read-only token", async (t) => {
  const { proxyUrl, daemonRequests } = await fixture(t);
  const client = remote(proxyUrl);

  const generations = await client.calendarGenerations("notes");
  assert.equal(generations.sources[0].generation, 3);
  const agenda = await client.calendarAgenda("notes", { from: "2026-12-01", to: "2026-12-08" });
  assert.equal(agenda.occurrences[0].summary, "Design review");
  assert.deepEqual(agenda.window, { from: "2026-12-01", to: "2026-12-08" });
  const person = await client.personPanel("notes", "People/Kim Lee.md");
  assert.equal(person.path, "People/Kim Lee.md");
  assert.equal(person.contacts[0].uid, "kim");

  // The token is checked once, then only the views' reads follow.
  assert.deepEqual(daemonRequests.map((entry) => entry.url.split("?")[0]), [
    "/capabilities",
    "/notes/calendar/generations",
    "/notes/calendar/agenda",
    "/notes/contacts/person",
  ]);
  assert.ok(daemonRequests.every((entry) => entry.method === "GET"));
  await assert.rejects(client.calendarAgenda("other"), /reads wiki `notes` only/);
});

test("the documented proxy forwards nothing but the views' reads", async (t) => {
  const { proxyUrl, daemonRequests } = await fixture(t);
  const headers = { Authorization: `Bearer ${READ_TOKEN}`, "Vulcan-Protocol-Version": "1" };
  for (const [method, route] of [
    ["POST", "/notes/notes"],
    ["POST", "/notes/sync"],
    ["GET", "/notes/sync/status"],
    ["GET", "/notes/search?q=Kim"],
    ["GET", "/events"],
    ["GET", "/vaults"],
    ["POST", "/notes/calendar/agenda"],
  ]) {
    const response = await request({ url: `${proxyUrl}${route}`, method, headers, body: method === "GET" ? undefined : "{}" });
    assert.equal(response.status, 404, `${method} ${route}`);
  }
  assert.deepEqual(daemonRequests, []);
});

test("a token broader than a read token of the wiki is refused before any view read", async (t) => {
  for (const [scope, wiki, message] of [
    ["vault", "notes", /too broad \(scope `vault`\).*--read-only/],
    ["device", undefined, /too broad \(scope `device`\)/],
    ["read", "projects", /belongs to wiki `projects`, not `notes`/],
  ]) {
    const { proxyUrl, daemonRequests } = await fixture(t, { scope, wiki });
    const client = remote(proxyUrl);
    await assert.rejects(client.calendarAgenda("notes"), message);
    assert.deepEqual(daemonRequests.map((entry) => entry.url), ["/capabilities"], scope);
  }
});

test("a missing or incomplete proxy and a refused token say what is wrong", async (t) => {
  // Nothing listens there.
  const closed = http.createServer();
  const closedUrl = await listen(closed);
  await new Promise((resolve) => closed.close(resolve));
  await assert.rejects(remote(closedUrl).calendarGenerations("notes"), /Cannot reach the Vulcan proxy/);

  // A proxy that forwards the views but not `/capabilities`.
  const views = documentedAllowlist();
  const withoutCapabilities = await fixture(t, {
    allowlist: { ...views, paths: views.paths.filter((entry) => entry !== "/capabilities") },
  });
  await assert.rejects(
    remote(withoutCapabilities.proxyUrl).calendarGenerations("notes"),
    /does not forward \/capabilities/,
  );

  // A proxy whose allowlist lacks the person panel.
  const withoutPerson = await fixture(t, {
    allowlist: { ...views, paths: views.paths.filter((entry) => !entry.endsWith("/contacts/person")) },
  });
  const client = remote(withoutPerson.proxyUrl);
  assert.ok(await client.calendarGenerations("notes"));
  await assert.rejects(client.personPanel("notes", "Kim.md"), /does not forward \/notes\/contacts\/person/);

  // The daemon does not know the token (revoked, or another device's).
  const other = `vat_01JABCDEFGHJKMNPQRSTVWXYZ1_${"o".repeat(43)}`;
  const { proxyUrl } = await fixture(t);
  await assert.rejects(remote(proxyUrl, other).calendarGenerations("notes"), /refused the read-only token/);
});

test("a failed token check is retried on the next read", async (t) => {
  let up = false;
  const client = new VulcanRemoteViewsClient({
    baseUrl: "https://vulcan.example.com",
    token: READ_TOKEN,
    wiki: "notes",
    request: async ({ url }) => {
      if (!up) throw new Error("connection refused");
      if (url.endsWith("/capabilities")) {
        return { status: 200, json: { protocol_version: 1, credential: { scope: "read", wiki_id: "notes" } } };
      }
      return { status: 200, json: { sources: [] } };
    },
  });
  await assert.rejects(client.calendarGenerations("notes"), /Cannot reach the Vulcan proxy at https:\/\/vulcan.example.com/);
  up = true;
  assert.deepEqual(await client.calendarGenerations("notes"), { sources: [] });
  t.diagnostic("verified after the proxy came back");
});
