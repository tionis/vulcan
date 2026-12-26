// Vulcan's co-editing provider (docs/design/web-coediting.md §3, §5, §6.5,
// §11): one WebSocket to `<endpoint>/app/collab`, the server's `hello`
// first, and the epoch gate. y-websocket is not used: it syncs the moment
// the socket opens, treats some close codes as terminal and drops quiet
// connections, each of which breaks this protocol.
//
// The gate: nothing is synced before `hello` settled the connection
// `fresh` or `resume`, none at all on a `stale` one, and local updates are
// held until the client answered the server's sync step 1 (design §18,
// step 1): the answer carries everything the server lacks, held edits
// included, so a new edit never reaches the server ahead of the offline
// edits it builds on.

import * as decoding from "lib0/decoding";
import * as encoding from "lib0/encoding";
import * as awarenessProtocol from "y-protocols/awareness";
import * as Y from "yjs";

const MESSAGE_SYNC = 0;
const MESSAGE_AWARENESS = 1;
const MESSAGE_QUERY_AWARENESS = 3;
const MESSAGE_VULCAN = 100;
const SYNC_STEP_1 = 0;
const SYNC_STEP_2 = 1;
const SYNC_UPDATE = 2;

/** The client reconnects after this long without any frame (the server pings every 10 s). */
export const WATCHDOG_MS = 30_000;

export interface Holder {
  connector: string;
  holder: string;
}

export interface Hello {
  t: "hello";
  epoch: string;
  mode: "edit" | "read";
  reason?: string;
  holder?: Holder;
  path: string;
  maxBytes: number;
  settled: "fresh" | "resume" | "stale";
  flushed?: boolean;
}

export type ServerMessage =
  | Hello
  | { t: "ack"; clocks: Record<string, number> }
  | { t: "status"; saved: boolean; flushedAt?: number; error?: string }
  | { t: "ping" }
  | { t: "pong" }
  | { t: "closing"; reason: string; retry: boolean };

/** Why the server would not open a connection, read from the plain answer to the same URL. */
export interface Refusal {
  status: number;
  code: string;
  message: string;
}

export type Connection =
  /** Opening a socket, or waiting for `hello`. */
  | "connecting"
  /** Settled; the first sync has not finished. */
  | "syncing"
  /** In sync with the server; edits flow. */
  | "synced"
  /** No connection; reconnecting after a delay. Local edits are kept. */
  | "offline"
  /** No document for this note here (`not_open`, `held`): nothing syncs. */
  | "detached"
  /** The client's copy is from an epoch the server no longer has (§6.5). */
  | "stale"
  /** Closed for good: by the server without `retry`, a refusal, or `destroy`. */
  | "closed";

export interface ProviderState {
  connection: Connection;
  /** The epoch this copy belongs to, once a `hello` named one. */
  epoch: string | null;
  mode: "edit" | "read" | null;
  /** Why the connection only reads: `held`, `not_open`, `orphaned`, `log_failed`, `not_coeditable`. */
  reason: string | null;
  holder: Holder | null;
  /** The note's path as the server spells it; follows moves. */
  path: string;
  maxBytes: number | null;
  /** Whether the file holds the document's text (`status`). */
  saved: boolean;
  /** Why the last flush failed, or why the document cannot flush. */
  error: string | null;
  /** Local changes (Yjs clock ticks of this client) the server has not acknowledged. */
  unacked: number;
  /** For a `stale` connection: whether the server knows the old epoch's text reached the file. */
  flushed: boolean | null;
  /** The server's last deliberate close. */
  closing: { reason: string; retry: boolean } | null;
  /** Why the server refused the connection before upgrading it. */
  refused: Refusal | null;
}

/** What a stale copy may do (§6.5): reload fresh only when nothing can be lost. */
export function staleDecision(flushed: boolean | null, unacked: number): "reload" | "copy" {
  return flushed === true && unacked === 0 ? "reload" : "copy";
}

/** The reconnect delay after `failures` failures: 1 s doubling to 60 s, with jitter. */
export function backoff(failures: number, random: () => number = Math.random): number {
  const base = Math.min(60_000, 1_000 * 2 ** Math.min(failures, 6));
  return Math.round(base * (0.5 + random() / 2));
}

export interface Timers {
  setTimeout(callback: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

/** The parts of a WebSocket the provider uses, so tests can stand in for one. */
export interface SocketLike {
  binaryType: string;
  readyState: number;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: { code: number }) => void) | null;
  onerror: ((event: unknown) => void) | null;
  send(data: Uint8Array): void;
  close(code?: number): void;
}

export interface ProviderOptions {
  doc: Y.Doc;
  awareness: awarenessProtocol.Awareness;
  /** The note's path as the app knows it. */
  path: string;
  /** The socket URL for a connection resuming `epoch` (none: fresh). */
  url(path: string, epoch: string | null): string;
  /**
   * Asks the same URL without upgrading, after a socket closed before
   * `hello`: a browser cannot read why an upgrade was refused.
   */
  probe?(path: string, epoch: string | null): Promise<Refusal | null>;
  socket?(url: string): SocketLike;
  timers?: Timers;
  random?: () => number;
}

const OPEN = 1;

export class VulcanProvider {
  readonly doc: Y.Doc;
  readonly awareness: awarenessProtocol.Awareness;
  state: ProviderState;

  private readonly options: ProviderOptions;
  private readonly timers: Timers;
  private socket: SocketLike | null = null;
  /** The socket's `hello` has settled it so sync may flow. */
  private settled = false;
  /** The client answered the server's sync step 1 on this socket. */
  private answered = false;
  /** The server's sync step 2 arrived on this socket. */
  private gotStep2 = false;
  private sawHello = false;
  private failures = 0;
  private retryTimer: unknown = null;
  private watchdog: unknown = null;
  private destroyed = false;
  /** Client ids this copy authored under, with their highest acknowledged clock. */
  private readonly acked = new Map<number, number>();
  private readonly listeners = new Set<(state: ProviderState) => void>();

  constructor(options: ProviderOptions) {
    this.options = options;
    this.doc = options.doc;
    this.awareness = options.awareness;
    this.timers = options.timers ?? {
      setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
      clearTimeout: (handle) => globalThis.clearTimeout(handle as number),
    };
    this.state = {
      connection: "connecting",
      epoch: null,
      mode: null,
      reason: null,
      holder: null,
      path: options.path,
      maxBytes: null,
      saved: true,
      error: null,
      unacked: 0,
      flushed: null,
      closing: null,
      refused: null,
    };
    this.doc.on("update", this.onDocUpdate);
    this.awareness.on("update", this.onAwarenessUpdate);
  }

  /** Calls `listener` with every new state, and once now. */
  subscribe(listener: (state: ProviderState) => void): () => void {
    this.listeners.add(listener);
    listener(this.state);
    return () => this.listeners.delete(listener);
  }

  /** Opens the connection. */
  connect(): void {
    if (this.destroyed || this.socket) return;
    this.cancelRetry();
    const url = this.options.url(this.state.path, this.state.epoch);
    const socket = this.options.socket
      ? this.options.socket(url)
      : (new WebSocket(url) as unknown as SocketLike);
    socket.binaryType = "arraybuffer";
    this.socket = socket;
    this.settled = false;
    this.answered = false;
    this.gotStep2 = false;
    this.sawHello = false;
    this.update({ connection: "connecting", closing: null, refused: null });
    socket.onopen = () => this.armWatchdog();
    socket.onmessage = (event) => {
      if (this.socket !== socket) return;
      this.armWatchdog();
      const data = event.data;
      const bytes =
        data instanceof ArrayBuffer
          ? new Uint8Array(data)
          : data instanceof Uint8Array
            ? data
            : null;
      if (bytes) this.onFrame(bytes);
    };
    socket.onclose = () => {
      if (this.socket === socket) this.onClosed();
    };
    socket.onerror = () => {};
  }

  /**
   * Connects again now, without waiting for the backoff: the browser came
   * back online, or a detached view learned that a document exists.
   */
  reconnect(): void {
    if (this.destroyed) return;
    if (this.state.connection === "stale" || this.state.connection === "synced") return;
    this.restart();
  }

  private restart(): void {
    this.failures = 0;
    this.drop();
    this.connect();
  }

  /**
   * The browser says it lost the network: a socket may not notice for a
   * long time, so stop using it now and retry with the backoff.
   */
  offline(): void {
    if (this.destroyed || !this.socket) return;
    if (this.state.connection === "stale" || this.state.connection === "detached") return;
    this.drop();
    this.scheduleRetry();
  }

  /** Closes the connection for good and stops listening to the document. */
  destroy(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    this.cancelRetry();
    this.drop();
    awarenessProtocol.removeAwarenessStates(this.awareness, [this.doc.clientID], "destroy");
    this.doc.off("update", this.onDocUpdate);
    this.awareness.off("update", this.onAwarenessUpdate);
    this.update({ connection: "closed" });
    this.listeners.clear();
  }

  private update(patch: Partial<ProviderState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener(this.state);
  }

  private send(bytes: Uint8Array): void {
    if (this.socket && this.socket.readyState === OPEN) this.socket.send(bytes);
  }

  /** Whether sync messages may flow on the current socket. */
  private get syncing(): boolean {
    return this.settled && this.socket !== null;
  }

  private onFrame(bytes: Uint8Array): void {
    let decoder: decoding.Decoder;
    let type: number;
    try {
      decoder = decoding.createDecoder(bytes);
      type = decoding.readVarUint(decoder);
    } catch {
      return;
    }
    switch (type) {
      case MESSAGE_VULCAN: {
        let message: ServerMessage;
        try {
          message = JSON.parse(decoding.readVarString(decoder)) as ServerMessage;
        } catch {
          return;
        }
        this.onVulcan(message);
        return;
      }
      case MESSAGE_SYNC:
        if (this.syncing) this.onSync(decoder);
        return;
      case MESSAGE_AWARENESS:
        if (this.sawHello && this.state.connection !== "stale") {
          awarenessProtocol.applyAwarenessUpdate(
            this.awareness,
            decoding.readVarUint8Array(decoder),
            this,
          );
        }
        return;
      case MESSAGE_QUERY_AWARENESS:
        if (this.sawHello && this.state.connection !== "stale") this.sendAwareness([this.doc.clientID]);
        return;
      default:
        return;
    }
  }

  private onSync(decoder: decoding.Decoder): void {
    const step = decoding.readVarUint(decoder);
    const payload = decoding.readVarUint8Array(decoder);
    switch (step) {
      case SYNC_STEP_1: {
        // A reader's copy never changes locally; it answers nothing.
        if (this.state.mode === "edit") {
          const encoder = encoding.createEncoder();
          encoding.writeVarUint(encoder, MESSAGE_SYNC);
          encoding.writeVarUint(encoder, SYNC_STEP_2);
          encoding.writeVarUint8Array(encoder, Y.encodeStateAsUpdate(this.doc, payload));
          this.send(encoding.toUint8Array(encoder));
        }
        this.answered = true;
        // Ask for what this copy lacks.
        const ask = encoding.createEncoder();
        encoding.writeVarUint(ask, MESSAGE_SYNC);
        encoding.writeVarUint(ask, SYNC_STEP_1);
        encoding.writeVarUint8Array(ask, Y.encodeStateVector(this.doc));
        this.send(encoding.toUint8Array(ask));
        return;
      }
      case SYNC_STEP_2:
        Y.applyUpdate(this.doc, payload, this);
        if (!this.gotStep2) {
          this.gotStep2 = true;
          this.failures = 0;
          this.update({ connection: "synced" });
        }
        return;
      case SYNC_UPDATE:
        Y.applyUpdate(this.doc, payload, this);
        return;
      default:
        return;
    }
  }

  private onVulcan(message: ServerMessage): void {
    switch (message.t) {
      case "hello":
        this.onHello(message);
        return;
      case "ack": {
        for (const [client, clock] of Object.entries(message.clocks)) {
          const id = Number(client);
          if (this.acked.has(id)) this.acked.set(id, Math.max(this.acked.get(id) ?? 0, clock));
        }
        this.update({ unacked: this.countUnacked() });
        return;
      }
      case "status":
        this.update({ saved: message.saved, error: message.error ?? null });
        return;
      case "ping": {
        const encoder = encoding.createEncoder();
        encoding.writeVarUint(encoder, MESSAGE_VULCAN);
        encoding.writeVarString(encoder, JSON.stringify({ t: "pong" }));
        this.send(encoding.toUint8Array(encoder));
        return;
      }
      case "closing":
        this.update({ closing: { reason: message.reason, retry: message.retry } });
        return;
      default:
        return;
    }
  }

  private onHello(hello: Hello): void {
    const first = !this.sawHello;
    this.sawHello = true;
    const common: Partial<ProviderState> = {
      mode: hello.mode,
      reason: hello.reason ?? null,
      holder: hello.holder ?? null,
      path: hello.path,
      maxBytes: hello.maxBytes,
    };
    if (hello.epoch === "") {
      // No document here: the server closes after this.
      this.settled = false;
      this.failures = 0;
      this.update({ ...common, connection: "detached" });
      return;
    }
    // A later `hello` on the same socket keeps the connection's settlement
    // unless it names another epoch (a rollover, §6.4).
    if (hello.settled === "stale" || (!first && hello.epoch !== this.state.epoch)) {
      this.settled = false;
      this.answered = false;
      this.update({ ...common, connection: "stale", flushed: hello.flushed ?? false });
      return;
    }
    if (hello.settled === "fresh" && this.state.epoch === null && Y.encodeStateVector(this.doc).length > 1) {
      // A fresh connection must start from an empty document, or its text
      // would be merged in twice; treat such a copy as stale.
      this.settled = false;
      this.update({ ...common, connection: "stale", flushed: false });
      return;
    }
    if (!first && this.state.mode === "read" && hello.mode === "edit") {
      // Turned writable: start over on a new socket, whose sync step 1
      // asks for whatever this copy holds.
      this.update(common);
      this.restart();
      return;
    }
    this.settled = true;
    this.update({
      ...common,
      epoch: hello.epoch,
      connection: first ? "syncing" : this.state.connection,
      flushed: null,
    });
    if (first) this.sendAwareness([this.doc.clientID]);
  }

  private onClosed(): void {
    this.socket = null;
    this.settled = false;
    this.answered = false;
    this.disarmWatchdog();
    this.clearRemoteAwareness();
    if (this.destroyed) return;
    const connection = this.state.connection;
    if (connection === "detached" || connection === "stale") return;
    const closing = this.state.closing;
    if (closing && !closing.retry) {
      this.update({ connection: "closed" });
      return;
    }
    if (!this.sawHello && this.options.probe) {
      const epoch = this.state.epoch;
      void this.options.probe(this.state.path, epoch).then(
        (refusal) => this.afterProbe(refusal),
        () => this.afterProbe(null),
      );
      this.update({ connection: "offline" });
      return;
    }
    this.scheduleRetry();
  }

  /** A refusal that retrying cannot change ends the connection; anything else retries. */
  private afterProbe(refusal: Refusal | null): void {
    if (this.destroyed || this.socket) return;
    if (refusal && refusal.status !== 503 && refusal.status !== 426 && refusal.status < 500) {
      this.update({ connection: "closed", refused: refusal });
      return;
    }
    this.update({ refused: refusal });
    this.scheduleRetry();
  }

  private scheduleRetry(): void {
    this.update({ connection: "offline" });
    this.cancelRetry();
    const delay = backoff(this.failures++, this.options.random);
    this.retryTimer = this.timers.setTimeout(() => {
      this.retryTimer = null;
      this.connect();
    }, delay);
  }

  private cancelRetry(): void {
    if (this.retryTimer !== null) this.timers.clearTimeout(this.retryTimer);
    this.retryTimer = null;
  }

  /** Closes the socket without the close counting as the server's. */
  private drop(): void {
    const socket = this.socket;
    this.socket = null;
    this.settled = false;
    this.answered = false;
    this.disarmWatchdog();
    if (socket) {
      socket.onopen = socket.onmessage = socket.onclose = socket.onerror = null;
      socket.close();
    }
    this.clearRemoteAwareness();
  }

  private armWatchdog(): void {
    this.disarmWatchdog();
    this.watchdog = this.timers.setTimeout(() => {
      this.watchdog = null;
      // Nothing for too long: the connection is dead even if the socket
      // does not know it yet.
      const socket = this.socket;
      if (!socket) return;
      this.drop();
      this.onClosedAfterDrop();
    }, WATCHDOG_MS);
  }

  private onClosedAfterDrop(): void {
    if (this.destroyed) return;
    if (this.state.connection === "detached" || this.state.connection === "stale") return;
    this.scheduleRetry();
  }

  private disarmWatchdog(): void {
    if (this.watchdog !== null) this.timers.clearTimeout(this.watchdog);
    this.watchdog = null;
  }

  private clearRemoteAwareness(): void {
    const others = [...this.awareness.getStates().keys()].filter((id) => id !== this.doc.clientID);
    if (others.length > 0) awarenessProtocol.removeAwarenessStates(this.awareness, others, this);
  }

  private countUnacked(): number {
    let unacked = 0;
    for (const [client, acked] of this.acked) {
      unacked += Math.max(0, Y.getState(this.doc.store, client) - acked);
    }
    return unacked;
  }

  private readonly onDocUpdate = (update: Uint8Array, origin: unknown): void => {
    if (origin === this) return;
    // Yjs may change a client's id on a detected collision: track each.
    if (!this.acked.has(this.doc.clientID)) this.acked.set(this.doc.clientID, 0);
    this.update({ unacked: this.countUnacked() });
    if (this.syncing && this.answered && this.state.mode === "edit") {
      const encoder = encoding.createEncoder();
      encoding.writeVarUint(encoder, MESSAGE_SYNC);
      encoding.writeVarUint(encoder, SYNC_UPDATE);
      encoding.writeVarUint8Array(encoder, update);
      this.send(encoding.toUint8Array(encoder));
    }
    // Otherwise held: the answer to the next sync step 1 carries it.
  };

  private sendAwareness(clients: number[]): void {
    if (!this.socket || !this.sawHello || this.state.connection === "stale") return;
    if (this.state.connection === "detached") return;
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_AWARENESS);
    encoding.writeVarUint8Array(encoder, awarenessProtocol.encodeAwarenessUpdate(this.awareness, clients));
    this.send(encoding.toUint8Array(encoder));
  }

  private readonly onAwarenessUpdate = (
    { added, updated, removed }: { added: number[]; updated: number[]; removed: number[] },
    origin: unknown,
  ): void => {
    if (origin === this) return;
    const mine = [...added, ...updated, ...removed].filter((id) => id === this.doc.clientID);
    if (mine.length > 0) this.sendAwareness(mine);
  };
}
