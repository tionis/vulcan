import * as decoding from "lib0/decoding";
import * as encoding from "lib0/encoding";
import { describe, expect, it } from "vitest";
import * as awarenessProtocol from "y-protocols/awareness";
import * as Y from "yjs";
import {
  backoff,
  staleDecision,
  VulcanProvider,
  WATCHDOG_MS,
  type Hello,
  type Refusal,
  type SocketLike,
} from "./provider";

// A socket the test drives, and frames as the server (vulcan-app::collab::protocol) encodes them.
class FakeSocket implements SocketLike {
  binaryType = "blob";
  readyState = 0;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: { code: number }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  sent: Uint8Array[] = [];
  closed = false;
  constructor(readonly url: string) {}
  send(data: Uint8Array): void {
    this.sent.push(data);
  }
  close(): void {
    this.closed = true;
    this.readyState = 3;
  }
  open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }
  deliver(frame: Uint8Array): void {
    this.onmessage?.({ data: frame.slice().buffer });
  }
  /** The server closes. */
  end(code = 1006): void {
    this.readyState = 3;
    this.onclose?.({ code });
  }
}

class FakeTimers {
  now = 0;
  private next = 1;
  private readonly pending = new Map<number, { at: number; callback: () => void }>();
  setTimeout = (callback: () => void, ms: number): number => {
    const id = this.next++;
    this.pending.set(id, { at: this.now + ms, callback });
    return id;
  };
  clearTimeout = (handle: unknown): void => {
    this.pending.delete(handle as number);
  };
  advance(ms: number): void {
    const until = this.now + ms;
    for (;;) {
      const due = [...this.pending.entries()]
        .filter(([, timer]) => timer.at <= until)
        .sort((a, b) => a[1].at - b[1].at)[0];
      if (!due) break;
      this.pending.delete(due[0]);
      this.now = due[1].at;
      due[1].callback();
    }
    this.now = until;
  }
}

function vulcan(message: object): Uint8Array {
  const encoder = encoding.createEncoder();
  encoding.writeVarUint(encoder, 100);
  encoding.writeVarString(encoder, JSON.stringify(message));
  return encoding.toUint8Array(encoder);
}

function sync(step: number, payload: Uint8Array): Uint8Array {
  const encoder = encoding.createEncoder();
  encoding.writeVarUint(encoder, 0);
  encoding.writeVarUint(encoder, step);
  encoding.writeVarUint8Array(encoder, payload);
  return encoding.toUint8Array(encoder);
}

const hello = (patch: Partial<Hello> = {}): Uint8Array =>
  vulcan({ t: "hello", epoch: "E1", mode: "edit", path: "Plan.md", maxBytes: 1 << 20, settled: "fresh", ...patch });

interface Decoded {
  kind: string;
  payload?: Uint8Array;
  message?: { t: string };
}

function decode(frame: Uint8Array): Decoded {
  const decoder = decoding.createDecoder(frame);
  const type = decoding.readVarUint(decoder);
  if (type === 100) return { kind: "vulcan", message: JSON.parse(decoding.readVarString(decoder)) };
  if (type === 1) return { kind: "awareness" };
  const step = decoding.readVarUint(decoder);
  const payload = decoding.readVarUint8Array(decoder);
  return { kind: ["step1", "step2", "update"][step] ?? "unknown", payload };
}

const kinds = (socket: FakeSocket): string[] => socket.sent.map((frame) => decode(frame).kind);

function setup(options: { probe?: (path: string, epoch: string | null) => Promise<Refusal | null> } = {}) {
  const doc = new Y.Doc();
  const awareness = new awarenessProtocol.Awareness(doc);
  awareness.setLocalStateField("user", { name: "me" });
  const timers = new FakeTimers();
  const sockets: FakeSocket[] = [];
  const provider = new VulcanProvider({
    doc,
    awareness,
    path: "Plan.md",
    url: (path, epoch) => `ws://test/collab?path=${path}${epoch ? `&epoch=${epoch}` : ""}`,
    probe: options.probe,
    socket: (url) => {
      const socket = new FakeSocket(url);
      sockets.push(socket);
      return socket;
    },
    timers,
    random: () => 1,
  });
  provider.connect();
  const socket = (): FakeSocket => sockets[sockets.length - 1]!;
  return { doc, awareness, timers, sockets, socket, provider, text: doc.getText("content") };
}

/** A server document seeded with `text`, as the client would receive it. */
function serverDoc(text: string): Y.Doc {
  const server = new Y.Doc();
  server.clientID = 1;
  server.getText("content").insert(0, text);
  return server;
}

describe("the provider", () => {
  it("sends nothing before hello, then presence, and answers the server's step 1", () => {
    const { socket, provider, text } = setup();
    socket().open();
    expect(socket().sent).toEqual([]);
    const server = serverDoc("hello");
    socket().deliver(hello());
    expect(kinds(socket())).toEqual(["awareness"]);
    expect(provider.state.connection).toBe("syncing");
    socket().deliver(sync(0, Y.encodeStateVector(server)));
    expect(kinds(socket())).toEqual(["awareness", "step2", "step1"]);
    const step1 = decode(socket().sent[2]!);
    socket().deliver(sync(1, Y.encodeStateAsUpdate(server, step1.payload!)));
    expect(text.toString()).toBe("hello");
    expect(provider.state.connection).toBe("synced");
    expect(provider.state.epoch).toBe("E1");
  });

  it("holds local updates until it answered the server's step 1, then sends them in the answer", () => {
    const { socket, provider, text } = setup();
    socket().open();
    socket().deliver(hello());
    socket().deliver(sync(0, Y.encodeStateVector(new Y.Doc())));
    socket().deliver(sync(1, Y.encodeStateAsUpdate(serverDoc("abc"))));
    text.insert(3, "d");
    expect(kinds(socket()).at(-1)).toBe("update");
    expect(provider.state.unacked).toBe(1);
    // Offline: typing goes on, nothing is sent.
    socket().end();
    expect(provider.state.connection).toBe("offline");
    text.insert(4, "ef");
    expect(provider.state.unacked).toBe(3);
    // Back: the URL resumes the epoch; still nothing before hello and step 1.
    provider.reconnect();
    expect(socket().url).toContain("epoch=E1");
    socket().open();
    socket().deliver(hello({ settled: "resume" }));
    text.insert(6, "g");
    expect(kinds(socket())).toEqual(["awareness"]);
    const server = new Y.Doc();
    Y.applyUpdate(server, Y.encodeStateAsUpdate(serverDoc("abc")));
    socket().deliver(sync(0, Y.encodeStateVector(server)));
    const answer = decode(socket().sent[1]!);
    expect(answer.kind).toBe("step2");
    Y.applyUpdate(server, answer.payload!);
    expect(server.getText("content").toString()).toBe("abcdefg");
    text.insert(7, "h");
    expect(kinds(socket()).at(-1)).toBe("update");
  });

  it("counts acknowledgments per client id", () => {
    const { socket, provider, text, doc } = setup();
    socket().open();
    socket().deliver(hello());
    socket().deliver(sync(0, Y.encodeStateVector(new Y.Doc())));
    text.insert(0, "abcd");
    expect(provider.state.unacked).toBe(4);
    socket().deliver(vulcan({ t: "ack", clocks: { [doc.clientID]: 3, 99: 50 } }));
    expect(provider.state.unacked).toBe(1);
    socket().deliver(vulcan({ t: "ack", clocks: { [doc.clientID]: 4 } }));
    expect(provider.state.unacked).toBe(0);
    // Yjs changed the id: both are tracked.
    const old = doc.clientID;
    doc.clientID = old + 1;
    text.insert(4, "e");
    expect(provider.state.unacked).toBe(1);
    socket().deliver(vulcan({ t: "ack", clocks: { [old]: 4, [old + 1]: 1 } }));
    expect(provider.state.unacked).toBe(0);
  });

  it("neither sends nor applies sync on a stale connection", () => {
    const { socket, provider, text } = setup();
    socket().open();
    socket().deliver(hello());
    socket().deliver(sync(0, Y.encodeStateVector(new Y.Doc())));
    text.insert(0, "mine");
    socket().end();
    provider.reconnect();
    socket().open();
    socket().deliver(hello({ epoch: "E2", settled: "stale", flushed: false }));
    expect(provider.state.connection).toBe("stale");
    expect(provider.state.flushed).toBe(false);
    socket().deliver(sync(0, Y.encodeStateVector(new Y.Doc())));
    socket().deliver(sync(2, Y.encodeStateAsUpdate(serverDoc("theirs"))));
    text.insert(4, "!");
    expect(kinds(socket())).toEqual([]);
    expect(text.toString()).toBe("mine!");
    // A stale copy does not reconnect by itself.
    socket().end();
    expect(provider.state.connection).toBe("stale");
  });

  it("goes stale on a rollover hello, but keeps syncing through a mode change", () => {
    const { socket, provider } = setup();
    socket().open();
    socket().deliver(hello());
    socket().deliver(sync(0, Y.encodeStateVector(new Y.Doc())));
    socket().deliver(sync(1, Y.encodeStateAsUpdate(new Y.Doc())));
    // A lost write grant: the same epoch and settlement, read only.
    socket().deliver(hello({ mode: "read" }));
    expect(provider.state.connection).toBe("synced");
    expect(provider.state.mode).toBe("read");
    socket().deliver(sync(2, Y.encodeStateAsUpdate(serverDoc("x"))));
    expect(provider.doc.getText("content").toString()).toBe("x");
    socket().deliver(hello({ epoch: "E2", settled: "stale", flushed: true }));
    expect(provider.state.connection).toBe("stale");
    expect(provider.state.flushed).toBe(true);
  });

  it("follows a move named by a later hello", () => {
    const { socket, provider } = setup();
    socket().open();
    socket().deliver(hello());
    socket().deliver(hello({ path: "Moved/Plan.md" }));
    expect(provider.state.path).toBe("Moved/Plan.md");
    socket().end();
    provider.reconnect();
    expect(socket().url).toContain("path=Moved/Plan.md");
  });

  it("starts over when a reader turns writable", () => {
    const { socket, sockets, provider } = setup();
    socket().open();
    socket().deliver(hello({ mode: "read" }));
    socket().deliver(hello({ mode: "edit" }));
    expect(sockets).toHaveLength(2);
    expect(sockets[0]!.closed).toBe(true);
    expect(socket().url).toContain("epoch=E1");
    expect(provider.state.mode).toBe("edit");
  });

  it("stays detached when there is no document, without reconnecting", () => {
    const { socket, sockets, provider, timers } = setup();
    socket().open();
    socket().deliver(
      hello({ epoch: "", mode: "read", reason: "held", holder: { connector: "hedgedoc", holder: "cli" } }),
    );
    socket().end(1000);
    timers.advance(120_000);
    expect(provider.state.connection).toBe("detached");
    expect(provider.state.holder).toEqual({ connector: "hedgedoc", holder: "cli" });
    expect(sockets).toHaveLength(1);
    expect(kinds(socket())).toEqual([]);
    provider.reconnect();
    expect(sockets).toHaveLength(2);
  });

  it("reconnects only when closing says retry", () => {
    const first = setup();
    first.socket().open();
    first.socket().deliver(hello());
    first.socket().deliver(vulcan({ t: "closing", reason: "deleted", retry: false }));
    first.socket().end(4404);
    first.timers.advance(120_000);
    expect(first.provider.state.connection).toBe("closed");
    expect(first.provider.state.closing).toEqual({ reason: "deleted", retry: false });
    expect(first.sockets).toHaveLength(1);

    const second = setup();
    second.socket().open();
    second.socket().deliver(hello());
    second.socket().deliver(vulcan({ t: "closing", reason: "shutdown", retry: true }));
    second.socket().end(1001);
    expect(second.provider.state.connection).toBe("offline");
    second.timers.advance(999);
    expect(second.sockets).toHaveLength(1);
    second.timers.advance(1);
    expect(second.sockets).toHaveLength(2);
  });

  it("stops using its socket when the browser goes offline", () => {
    const { socket, sockets, provider, text, timers } = setup();
    socket().open();
    socket().deliver(hello());
    socket().deliver(sync(0, Y.encodeStateVector(new Y.Doc())));
    provider.offline();
    expect(sockets[0]!.closed).toBe(true);
    expect(provider.state.connection).toBe("offline");
    text.insert(0, "kept");
    expect(provider.state.unacked).toBe(4);
    timers.advance(1_000);
    expect(sockets).toHaveLength(2);
    expect(socket().url).toContain("epoch=E1");
  });

  it("backs off from 1 s doubling to 60 s with jitter", () => {
    expect(backoff(0, () => 1)).toBe(1_000);
    expect(backoff(1, () => 1)).toBe(2_000);
    expect(backoff(5, () => 1)).toBe(32_000);
    expect(backoff(6, () => 1)).toBe(60_000);
    expect(backoff(40, () => 1)).toBe(60_000);
    expect(backoff(0, () => 0)).toBe(500);
    const { socket, sockets, timers } = setup();
    for (const wait of [1_000, 2_000, 4_000]) {
      socket().end();
      timers.advance(wait - 1);
      const count = sockets.length;
      timers.advance(1);
      expect(sockets.length).toBe(count + 1);
    }
  });

  it("answers pings and reconnects after 30 s without a frame", () => {
    const { socket, sockets, timers } = setup();
    socket().open();
    socket().deliver(hello());
    timers.advance(WATCHDOG_MS - 1);
    socket().deliver(vulcan({ t: "ping" }));
    expect(decode(socket().sent.at(-1)!)).toEqual({ kind: "vulcan", message: { t: "pong" } });
    timers.advance(WATCHDOG_MS - 1);
    expect(sockets).toHaveLength(1);
    timers.advance(1);
    expect(sockets[0]!.closed).toBe(true);
    timers.advance(1_000);
    expect(sockets).toHaveLength(2);
    expect(socket().url).toContain("epoch=E1");
  });

  it("reads why an upgrade was refused and stops for a refusal retrying cannot change", async () => {
    const answers: (Refusal | null)[] = [
      { status: 503, code: "collab_busy", message: "busy" },
      { status: 409, code: "not_coeditable", message: "the note is larger than 1 MiB" },
    ];
    const { socket, sockets, provider, timers } = setup({ probe: async () => answers.shift() ?? null });
    socket().end();
    await Promise.resolve();
    await Promise.resolve();
    expect(provider.state.connection).toBe("offline");
    expect(provider.state.refused?.code).toBe("collab_busy");
    timers.advance(1_000);
    expect(sockets).toHaveLength(2);
    socket().end();
    await Promise.resolve();
    await Promise.resolve();
    expect(provider.state.connection).toBe("closed");
    expect(provider.state.refused?.code).toBe("not_coeditable");
    timers.advance(120_000);
    expect(sockets).toHaveLength(2);
  });

  it("keeps status and treats a fresh hello on a used copy as stale", () => {
    const { socket, provider, text } = setup();
    text.insert(0, "typed before any hello");
    socket().open();
    socket().deliver(hello());
    expect(provider.state.connection).toBe("stale");
    const other = setup();
    other.socket().open();
    other.socket().deliver(hello());
    other.socket().deliver(vulcan({ t: "status", saved: false, error: "the file keeps changing" }));
    expect(other.provider.state.saved).toBe(false);
    expect(other.provider.state.error).toBe("the file keeps changing");
  });

  it("removes presence when it closes", () => {
    const { socket, provider, awareness, doc } = setup();
    socket().open();
    socket().deliver(hello());
    const peer = new awarenessProtocol.Awareness(new Y.Doc());
    peer.setLocalStateField("user", { name: "ada" });
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, 1);
    encoding.writeVarUint8Array(encoder, awarenessProtocol.encodeAwarenessUpdate(peer, [peer.clientID]));
    socket().deliver(encoding.toUint8Array(encoder));
    expect(awareness.getStates().size).toBe(2);
    socket().end();
    expect([...awareness.getStates().keys()]).toEqual([doc.clientID]);
    provider.destroy();
    expect(awareness.getStates().size).toBe(0);
  });
});

describe("the stale decision", () => {
  it("reloads only when the old text reached the file and everything was acknowledged", () => {
    expect(staleDecision(true, 0)).toBe("reload");
    expect(staleDecision(true, 2)).toBe("copy");
    expect(staleDecision(false, 0)).toBe("copy");
    expect(staleDecision(null, 0)).toBe("copy");
  });
});
