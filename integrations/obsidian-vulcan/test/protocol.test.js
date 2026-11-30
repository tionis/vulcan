"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const {
  VulcanCompanionClient,
  VulcanProtocolError,
  normalizeBaseUrl,
} = require("../protocol");

const TOKEN = "a".repeat(43);

test("connection accepts the daemon capability protocol field and rejects incompatible versions", async () => {
  let protocolVersion = 1;
  const client = new VulcanCompanionClient({
    baseUrl: "http://127.0.0.1:3210",
    token: TOKEN,
    request: async () => ({ status: 200, json: { protocol_version: protocolVersion } }),
  });

  assert.deepEqual(await client.capabilities(), { protocol_version: 1 });
  protocolVersion = 2;
  await assert.rejects(client.capabilities(), /unsupported companion protocol version/);
});

test("loopback validation rejects remote, credential-bearing, and path endpoints", () => {
  assert.equal(normalizeBaseUrl("http://127.0.0.1:3210"), "http://127.0.0.1:3210");
  assert.equal(normalizeBaseUrl("http://[::1]:3210"), "http://[::1]:3210");
  assert.throws(() => normalizeBaseUrl("https://127.0.0.1:3210"), /loopback/);
  assert.throws(() => normalizeBaseUrl("http://example.com:3210"), /loopback/);
  assert.throws(() => normalizeBaseUrl("http://token@127.0.0.1:3210"), /only a loopback origin/);
  assert.throws(() => normalizeBaseUrl("http://127.0.0.1:3210/api"), /only a loopback origin/);
});

test("manual sync carries authentication, protocol, and idempotency contracts", async () => {
  const calls = [];
  const client = new VulcanCompanionClient({
    baseUrl: "http://127.0.0.1:3210",
    token: TOKEN,
    idempotencyKey: () => "obsidian-fixed",
    request: async (request) => {
      calls.push(request);
      return { status: 202, json: { replayed: false, job: { id: "job-1" } } };
    },
  });

  const report = await client.sync("personal notes");
  assert.equal(report.job.id, "job-1");
  assert.deepEqual(calls, [{
    url: "http://127.0.0.1:3210/personal%20notes/sync",
    method: "POST",
    headers: {
      Authorization: `Bearer ${TOKEN}`,
      "Vulcan-Protocol-Version": "1",
      "Idempotency-Key": "obsidian-fixed",
    },
    body: undefined,
  }]);
});

test("versioned daemon errors remain typed and do not expose response bodies", async () => {
  const client = new VulcanCompanionClient({
    baseUrl: "http://127.0.0.1:3210",
    token: TOKEN,
    request: async () => ({
      status: 409,
      json: { version: 1, kind: "conflict", detail: "stale accepted ref" },
      text: "secret unrelated body",
    }),
  });
  await assert.rejects(
    client.pause("wiki"),
    (error) => error instanceof VulcanProtocolError
      && error.kind === "conflict"
      && error.status === 409
      && error.message === "stale accepted ref",
  );
});

test("event stream uses bearer subprotocol and accepts only v1 state snapshots", () => {
  class FakeWebSocket {
    constructor(url, protocols) {
      this.url = url;
      this.protocols = protocols;
      FakeWebSocket.instance = this;
    }
  }
  const snapshots = [];
  const errors = [];
  const client = new VulcanCompanionClient({
    baseUrl: "http://127.0.0.1:3210",
    token: TOKEN,
    request: async () => ({ status: 200, json: {} }),
    WebSocketCtor: FakeWebSocket,
  });
  client.connectEvents({ onSnapshot: (value) => snapshots.push(value), onError: (error) => errors.push(error) });
  assert.equal(FakeWebSocket.instance.url, "ws://127.0.0.1:3210/events");
  assert.deepEqual(FakeWebSocket.instance.protocols, ["vulcan.v1", `vulcan.bearer.${TOKEN}`]);

  FakeWebSocket.instance.onmessage({ data: JSON.stringify({ version: 1, event: "state_snapshot", statuses: [] }) });
  FakeWebSocket.instance.onmessage({ data: JSON.stringify({ version: 2, event: "state_snapshot" }) });
  assert.equal(snapshots.length, 1);
  assert.equal(errors.length, 1);
});

test("calendar requests build vault-scoped, encoded query strings", async () => {
  const calls = [];
  const client = new VulcanCompanionClient({
    baseUrl: "http://127.0.0.1:3210",
    token: TOKEN,
    request: async (request) => {
      calls.push(request);
      return { status: 200, json: { occurrences: [] } };
    },
  });
  await client.calendarAgenda("notes", { from: "2026-12-01" });
  await client.personPanel("notes", "People/Kim Lee.md");
  assert.equal(calls[0].url, "http://127.0.0.1:3210/notes/calendar/agenda?from=2026-12-01");
  assert.equal(
    calls[1].url,
    "http://127.0.0.1:3210/notes/contacts/person?path=People%2FKim%20Lee.md",
  );
  assert.equal(calls[1].method, "GET");
});

