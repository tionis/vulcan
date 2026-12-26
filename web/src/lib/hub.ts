// The hub API (`<endpoint>/hub/api/…`, docs/specs/agent-hub.md §12), as the
// signed-in person: the same routes the CLI and the chat bot read.

import type { AdminHealth, AdminVaults } from "./admin";
import { ApiError, appBase } from "./api";

export interface Sender {
  display: string;
  grant: string;
  session?: string;
  human?: string;
}

export interface Attachment {
  sha256: string;
  name?: string;
  type: string;
  size: number;
}

export interface Post {
  id: string;
  position: number;
  thread: string;
  sender: Sender;
  kind: string;
  body: string;
  /** The body as sanitized HTML, rendered by the server for the web app. */
  body_html?: string;
  expects_reply?: boolean;
  priority: string;
  reply_to?: string;
  resolve?: boolean;
  attachments?: Attachment[];
  /** Answers a question offers as buttons. */
  choices?: string[];
  /** The choice this post answers with (posts written before asks). */
  answer?: { post: string; choice: string };
  /** The ask this post carries (docs/specs/hub-attention.md §4). */
  ask?: Ask;
  /** The ask this post answers. */
  ask_answer?: { ask: string; choice?: string; text?: string };
  /** An answer taken back within its five seconds. */
  answer_retracted?: boolean;
  time: string;
}

export type AskType = "permission" | "decision" | "question" | "review" | "ack";

/** An ask as the hub shows it to the reader (docs/specs/hub-attention.md §4). */
export interface Ask {
  id: string;
  thread: string;
  thread_title: string;
  position: number;
  state_position: number;
  asker: Sender;
  to: string;
  type: AskType;
  title: string;
  body?: string;
  /** The body as sanitized HTML, rendered by the server for the web app. */
  body_html?: string;
  choices?: string[];
  /** The buttons that answer it. */
  buttons: string[];
  /** Whether a text answer is taken. */
  text: boolean;
  scope?: { action: string; target?: string; cost?: string };
  deadline: string;
  urgency: string;
  notify?: string;
  state: "pending" | "answered" | "expired" | "withdrawn";
  settled: boolean;
  created_at: string;
  settled_at?: string;
  answer?: {
    choice?: string;
    text?: string;
    by: Sender;
    via?: string;
    at: string;
    retract_until: string;
  };
  reason?: string;
  outcome?: { outcome: string; reason?: string; at: string };
  forwarded_from?: string[];
  redacted?: boolean;
  answerable?: boolean;
  mine?: boolean;
  /** The project its thread shows (docs/specs/hub-rethink.md §4.3). */
  thread_project?: string;
  /** Its thread's stored type (`chat` when none was set). */
  thread_type?: string;
  /** Who its thread is for: `#topic`, `@role`, a person or an agent. */
  audience?: string;
  /** Who started its thread. */
  starter?: Sender;
}

/** What answering an ask returned. */
export interface AskOutcome {
  ask: Ask;
  post?: Post;
  replayed?: boolean;
}

/** A thread with its posts. `read_only`: an operator reads it through the
 * operator view and may not reply or answer in it. */
/** A page of a thread: its posts in stream order, where the next page starts, and whether
 * the reader only reads it (an operator outside the thread). */
export interface ThreadPage {
  thread: Thread;
  posts: Post[];
  read_only?: boolean;
  next_after?: number | null;
  has_more?: boolean;
  /** The reader's own pending asks in the thread, which resolving withdraws. */
  own_pending_asks?: number;
}

export interface Thread {
  id: string;
  topic?: string;
  title: string;
  started_for: string;
  state: string;
  posts: number;
  participants: string[];
  created_at: string;
  updated_at: string;
  last_position: number;
  /** The thread's task note, as far as the reader may read it. */
  task?: TaskRef;
  /** The project shown: a readable task's, else the thread's own. */
  project?: string;
  /** The thread's own stored project. */
  project_own?: string;
  /** The stored type; `chat` when none was set. */
  type?: string;
  /** The type shown: `ask` or `task` for a chat thread with one. */
  shown_type?: string;
  /** A report's first post kind (`bug`, `idea`, …). */
  report_kind?: string;
  pinned?: boolean;
  archived?: boolean;
  archived_by?: string;
  /** Who started the thread. */
  starter?: Sender;
  /** Who the thread is for: `#topic`, `@role`, a person or an agent. */
  audience?: string;
  /** Whom the thread waits on: a pending ask's addressee or the task's claimant. */
  waiting_on?: string;
  /** Whether it waits on the reader. */
  waiting_on_me?: boolean;
  /** A report nobody but its starter has taken up. */
  no_owner?: boolean;
}

/** The keys `POST threads/<id>/meta` changes; `null` clears one. */
export interface ThreadMetaFields {
  project?: string | null;
  type?: string | null;
  title?: string | null;
  archived?: boolean;
  pinned?: boolean;
}

/** What changing a thread's metadata did. */
export interface ThreadMetaOutcome {
  thread: Thread;
  changes: Record<string, unknown>;
  skipped?: { key: string; reason: string; refused?: boolean }[];
  hints?: string[];
  dry_run?: boolean;
}

/**
 * A thread's task reference (docs/specs/hub-attention.md §6.2): only
 * `state` when the reader may not read the note ("a task note").
 */
export interface TaskRef {
  state: "linked" | "hidden" | "unsynced" | "missing" | "ambiguous";
  slug?: string;
  title?: string;
  path?: string;
  status?: string;
  closed?: boolean;
  project?: string;
}

/** The threads referencing one task, with their asks. */
export interface TaskThreads {
  task: TaskRef;
  threads: { thread: Thread; asks?: Ask[] }[];
}

/** One task's marks on Work. */
export interface TaskWork {
  slug: string;
  threads: number;
  needs_me: number;
}

export interface InboxThread {
  thread: Thread;
  unread: number;
  last_sender: Sender;
  last_position: number;
  question?: Post;
}

export interface InboxThreads {
  threads: InboxThread[];
  position: number;
  /** Marks every listed post, change and settled ask read, nothing unlisted. */
  read_through: number;
  /** Unread posts. */
  unread: number;
  total_threads: number;
  /** Unread changes the person's path subscriptions matched. */
  events?: InboxEvent[];
  /** Their settled asks not yet read. */
  asks?: Ask[];
  /** Every unread item: what the Hub badge counts. */
  unread_items: number;
}

export interface InboxEvent {
  position: number;
  kind: string;
  time: string;
  changes: { path: string; change: string; from?: string }[];
  /** A calendar or contact source change: counts only, never item content. */
  source?: {
    vault: string;
    source: string;
    generation: number;
    baseline?: boolean;
    added: number;
    changed: number;
    removed: number;
  };
}

export interface Address {
  address: string;
  kind: string;
  name: string;
  description?: string;
}

export interface Outcome {
  post: Post;
  thread: Thread;
  not_before?: string;
}

export interface Subscription {
  id: string;
  paths: string[];
  topics: string[];
  threads: string[];
  principals: string[];
}

export interface HubMe {
  human: string | null;
  operator?: boolean;
  signed_in?: boolean;
  /** Holds a triage role: may archive, pin and rename threads it reads. */
  triage?: boolean;
}

export interface Grant {
  id: string;
  name?: string | null;
  kind: string;
  client_id?: string;
  permission_profile: string;
  state: string;
  expires_at?: number;
  last_used_at?: number;
}

export interface GrantList {
  grants: Grant[];
  /** The profiles within the remote's ceiling a new token may have. */
  token_profiles?: string[];
  default_profile?: string | null;
}

export interface RequestRecord {
  time: string;
  grant?: string;
  grant_name?: string;
  tool?: string;
  method?: string;
  outcome: string;
  latency_ms?: number;
}

export interface Webhook {
  grant: string;
  session?: string;
  host: string;
  expires_at: string;
  delivery?: {
    last_rung_at?: string;
    last_failed_at?: string;
    last_error?: string;
    failures?: number;
  };
}

/** The address of a hub API route for `vault`. */
export function hubUrl(base: URL, vault: string, route: string, params: Record<string, string> = {}): URL {
  const url = new URL(`../hub/api/${route}`, base);
  url.searchParams.set("vault", vault);
  for (const [key, value] of Object.entries(params)) url.searchParams.set(key, value);
  return url;
}

async function call<T>(
  vault: string,
  route: string,
  params: Record<string, string> = {},
  body?: unknown,
): Promise<T> {
  const response = await fetch(hubUrl(appBase(), vault, route, params), {
    method: body === undefined ? "GET" : "POST",
    credentials: "same-origin",
    headers:
      body === undefined
        ? { accept: "application/json" }
        : { accept: "application/json", "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const parsed: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const error = (parsed as { error?: { code?: string; message?: string } } | null)?.error;
    throw new ApiError(
      response.status,
      error?.code ?? "failed",
      error?.message ?? `${response.status} ${response.statusText}`,
    );
  }
  return parsed as T;
}

const id = (value: string): string => encodeURIComponent(value);

/** What the person sends to start a thread or reply. */
export interface PostBody {
  to?: string;
  thread?: string;
  title?: string;
  body: string;
  expects_reply?: boolean;
  resolve?: boolean | null;
  reply_to?: string;
  not_before?: string | null;
  project?: string;
  thread_type?: string;
}

export const hub = {
  me: (vault: string) => call<HubMe>(vault, "me"),
  addresses: (vault: string) => call<Address[]>(vault, "addresses"),
  inboxThreads: (vault: string, limit = 50) =>
    call<InboxThreads>(vault, "inbox/threads", { limit: String(limit) }),
  markRead: (vault: string, through: number) =>
    call<{ unread: number }>(vault, "inbox", { mark_read_through: String(through), limit: "1" }),
  /** Marks a thread's posts read for the reader, leaving other threads unread. */
  markThreadRead: (vault: string, thread: string, through: number) =>
    call<{ thread: string; position: number; unread: number }>(
      vault,
      `threads/${id(thread)}/read`,
      {},
      { through },
    ),
  /** Up to 100 threads, pinned first; `archived` is `only` or `include` to see archived ones. */
  threads: (vault: string, state: string, archived?: "only" | "include") =>
    call<{ threads: Thread[] }>(vault, "threads", {
      state,
      limit: "100",
      ...(archived ? { archived } : {}),
    }).then((list) => list.threads),
  /** Rename a thread, set its project or type, archive or pin it (docs/specs/hub-rethink.md §4.1). */
  setThreadMeta: (vault: string, thread: string, fields: ThreadMetaFields) =>
    call<ThreadMetaOutcome>(vault, `threads/${id(thread)}/meta`, {}, { fields }),
  /** Write a task note from the thread (its title and project) and link it. */
  makeTask: (vault: string, thread: string) =>
    call<{ task: { path: string; slug: string; title: string }; thread: Thread }>(
      vault,
      `threads/${id(thread)}/make-task`,
      {},
      {},
    ),
  /** The thread that holds post `post`, with that post. */
  postThread: (vault: string, post: string) => call<ThreadPage>(vault, `posts/${id(post)}`),
  /** A page of a thread's posts, oldest first: the first, or those after position `after`. */
  thread: (vault: string, thread: string, after?: number) =>
    call<ThreadPage>(
      vault,
      `threads/${id(thread)}`,
      after === undefined ? { limit: "100" } : { limit: "100", after: String(after) },
    ),
  post: (vault: string, body: PostBody) => call<Outcome>(vault, "post", {}, body),
  /** Answer a question with one of its choices, as the signed-in person. */
  answer: (vault: string, thread: string, post: string, choice: string) =>
    call<Outcome>(vault, "answer", {}, { thread, post, choice }),
  scheduled: (vault: string) =>
    call<{ scheduled: Outcome[] }>(vault, "scheduled").then((list) => list.scheduled),
  cancelScheduled: (vault: string, post: string) =>
    call<Outcome>(vault, `scheduled/${id(post)}/cancel`, {}, {}),
  subscriptions: (vault: string) =>
    call<{ subscriptions: Subscription[] }>(vault, "subscriptions").then(
      (list) => list.subscriptions,
    ),
  subscribe: (vault: string, body: Record<string, unknown>) =>
    call<{ subscriptions: Subscription[] }>(vault, "subscribe", {}, body),
  requests: (vault: string) =>
    call<{ requests: RequestRecord[] }>(vault, "requests", { limit: "100" }).then(
      (list) => list.requests,
    ),
  grants: (vault: string) => call<{ grants: Grant[] }>(vault, "grants").then((list) => list.grants),
  /** The grants with the profiles a new token may have (operators only). */
  grantList: (vault: string) => call<GrantList>(vault, "grants"),
  /** Make a service token; the answer holds it, the only time it is shown. */
  createToken: (vault: string, body: { name: string; expires: string; profile?: string }) =>
    call<{ grant: Grant; token: string }>(vault, "grants/token", {}, body),
  /** The vaults this operator runs, with their status (roadmap 13.2). */
  adminVaults: (vault: string) => call<AdminVaults>(vault, "admin/vaults"),
  /** The daemon's and this listener's health, and recent errors (roadmap 13.2). */
  adminHealth: (vault: string) => call<AdminHealth>(vault, "admin/health"),
  grantAction: (vault: string, grant: string, action: "rename" | "revoke", body: unknown) =>
    call<unknown>(vault, `grants/${id(grant)}/${action}`, {}, body),
  /** Asks waiting for the person (`needs_me`) or their own (`mine`). */
  asks: (vault: string, filter: "needs_me" | "mine" = "needs_me") =>
    call<{ asks: Ask[] }>(vault, "asks", { filter }).then((list) => list.asks),
  ask: (vault: string, ask: string) => call<Ask>(vault, `asks/${id(ask)}`),
  answerAsk: (vault: string, ask: string, answer: { choice?: string; text?: string }) =>
    call<AskOutcome>(vault, `asks/${id(ask)}/answer`, {}, answer),
  /** Take an answer back within its five seconds. */
  retractAnswer: (vault: string, ask: string) =>
    call<Ask>(vault, `asks/${id(ask)}/retract`, {}, {}),
  /** Per task the reader may read: referencing threads and asks waiting for them. */
  work: (vault: string) =>
    call<{ tasks: TaskWork[] }>(vault, "work").then((body) => body.tasks),
  taskThreads: (vault: string, slug: string) =>
    call<TaskThreads>(vault, `tasks/${id(slug)}/threads`),
  /** Append a dated line to the task note's `## Log`, as the signed-in person. */
  taskLog: (vault: string, slug: string, text: string, post = false) =>
    call<{ log: { path: string; line: string }; post?: Outcome; post_skipped?: string }>(
      vault,
      `tasks/${id(slug)}/log`,
      {},
      { text, post },
    ),
  webhooks: (vault: string) =>
    call<{ webhooks: Webhook[] }>(vault, "webhooks").then((list) => list.webhooks),
  blobUrl: (vault: string, sha256: string) =>
    hubUrl(appBase(), vault, `blobs/${id(sha256)}`).href,
};

/** A local `datetime-local` value as an RFC 3339 time, or `null` for now. */
export function sendAfter(value: string): string | null {
  if (value.trim() === "") return null;
  const time = new Date(value);
  return Number.isNaN(time.getTime()) ? null : time.toISOString();
}

/** `shown` with the next page's posts after its own (each once) and the next page's paging. */
export function appendPage(shown: ThreadPage, page: ThreadPage): ThreadPage {
  const seen = new Set(shown.posts.map((post) => post.id));
  // The next page's own fields (`read_only` among them) with both pages' posts.
  return { ...page, posts: [...shown.posts, ...page.posts.filter((post) => !seen.has(post.id))] };
}

/** The newest position among the posts shown, `null` when none is: what reading the page read. */
export function newestShown(posts: readonly Pick<Post, "position">[]): number | null {
  return posts.reduce<number | null>((newest, post) => Math.max(newest ?? 0, post.position), null);
}

/** The posts of a thread still waiting for an answer: questions nobody replied to. */
export function openQuestions(posts: Post[]): Post[] {
  return posts.filter(
    (post) => post.expects_reply && !posts.some((reply) => reply.reply_to === post.id),
  );
}

/**
 * The question whose choices can still be tapped: the thread's latest question, while the thread
 * is open and nobody has answered it with a choice. The hub checks this again.
 */
export function choosable(posts: Post[], state: string): Post | null {
  if (state !== "open") return null;
  const question = [...posts].reverse().find((post) => post.expects_reply);
  if (!question?.choices?.length) return null;
  return posts.some((post) => post.answer?.post === question.id) ? null : question;
}

/** Whether a live hub event should refresh a view showing `thread` (or any view). */
export function touches(event: { type: string; data: unknown }, thread: string | null): boolean {
  if (thread === null) return true;
  const data = event.data as { thread?: string; post?: { thread?: string } } | null;
  return data?.thread === thread || data?.post?.thread === thread;
}

/** The badge an ask carries; posts never carry one. */
export function askBadge(type: AskType): string {
  switch (type) {
    case "permission":
      return "🔐 Permission";
    case "decision":
      return "🔀 Decision";
    case "question":
      return "❓ Question";
    case "review":
      return "👀 Review";
    case "ack":
      return "☑️ Ack";
  }
}

const URGENCY: Record<string, number> = { urgent: 0, high: 1, normal: 2, low: 3 };

/** Needs me's order: deadline, then urgency, then age (docs/specs/hub-attention.md §7.3). */
export function sortNeedsMe<T extends { ask: Ask }>(entries: T[]): T[] {
  return [...entries].sort(
    (a, b) =>
      Date.parse(a.ask.deadline) - Date.parse(b.ask.deadline) ||
      (URGENCY[a.ask.urgency] ?? 2) - (URGENCY[b.ask.urgency] ?? 2) ||
      Date.parse(a.ask.created_at) - Date.parse(b.ask.created_at),
  );
}

/** Whole seconds left to take an answer back at `now` (milliseconds), 0 once it is too late. */
export function undoSeconds(ask: Ask, now: number): number {
  if (ask.state !== "answered" || ask.answer === undefined) return 0;
  return Math.max(0, Math.ceil((Date.parse(ask.answer.retract_until) - now) / 1000));
}

/** The one line a settled ask reads as. */
export function settledLine(ask: Ask): string {
  switch (ask.state) {
    case "answered": {
      const what = ask.answer?.choice ?? ask.answer?.text ?? "Answered";
      if (ask.outcome?.outcome === "lapsed") return `${what} lapsed`;
      const by = ask.answer ? ` · ${ask.answer.by.display}${ask.answer.via ? `, via ${ask.answer.via}` : ""}` : "";
      const mark = what === "Deny" || what === "Changes requested" ? "⛔" : "✅";
      return `${mark} ${what}${by}`;
    }
    case "withdrawn":
      return ask.reason ? `↩ Withdrawn: ${ask.reason}` : "↩ Withdrawn";
    case "expired":
      return "⌛ Expired";
    default:
      return "Waiting";
  }
}

/** A thread type as a word: `report` reads `Report`, a bug report `Report · bug`. */
export function typeLabel(shownType: string | undefined, reportKind?: string): string {
  const kind = shownType || "chat";
  const word = kind.charAt(0).toUpperCase() + kind.slice(1);
  return kind === "report" && reportKind && reportKind !== "message" ? `${word} · ${reportKind}` : word;
}

/**
 * Who → whom (docs/specs/hub-rethink.md §4.3): the starter and the audience, "you" for the
 * reader. Never "direct".
 */
export function whoToWhom(
  thread: { starter?: Sender; audience?: string; topic?: string; started_for?: string },
  me: string | null | undefined,
): string {
  const audience = thread.audience || (thread.topic ? `#${thread.topic}` : (thread.started_for ?? ""));
  const whom = me && audience === me ? "you" : audience;
  const starter = thread.starter ? (thread.starter.human ?? thread.starter.grant) : null;
  if (starter === null) return `→ ${whom}`;
  return `${me && starter === me ? "you" : starter} → ${whom}`;
}

/** The project, type and who → whom of a thread, as one line. */
export function threadHeader(thread: Thread, me: string | null | undefined): string {
  return [thread.project, typeLabel(thread.shown_type, thread.report_kind), whoToWhom(thread, me)]
    .filter((part): part is string => Boolean(part))
    .join(" · ");
}

/**
 * Threads by shown project, pinned first in each, groups by name and "No project" last. Names
 * group case-insensitively (a task's project may be spelt otherwise), under the first spelling.
 */
export function groupByProject<T extends Pick<Thread, "project" | "pinned">>(
  threads: readonly T[],
): { project: string | null; threads: T[] }[] {
  const groups = new Map<string | null, { project: string | null; list: T[] }>();
  for (const thread of threads) {
    const project = thread.project?.trim() || null;
    const key = project?.toLowerCase() ?? null;
    const group = groups.get(key) ?? { project, list: [] };
    group.list.push(thread);
    groups.set(key, group);
  }
  return [...groups.entries()]
    .sort(([a], [b]) => (a === null ? 1 : b === null ? -1 : a.localeCompare(b)))
    .map(([, { project, list }]) => ({
      project,
      // Stable: the hub's order (newest first) within pinned and unpinned.
      threads: [...list.filter((thread) => thread.pinned), ...list.filter((thread) => !thread.pinned)],
    }));
}

/** The Threads views (docs/specs/hub-rethink.md §9.3). */
export type ThreadsView = "open" | "waiting" | "no-owner" | "resolved" | "all" | "archived";

/** The threads a Threads view shows, from those the hub listed for it. */
export function threadsInView<T extends Pick<Thread, "waiting_on_me" | "no_owner">>(
  view: ThreadsView,
  threads: readonly T[],
): T[] {
  switch (view) {
    case "waiting":
      return threads.filter((thread) => thread.waiting_on_me);
    case "no-owner":
      return threads.filter((thread) => thread.no_owner);
    default:
      return [...threads];
  }
}

/** The resolve control's label: what resolving withdraws, said first. */
export function resolveLabel(ownPendingAsks: number | undefined): string {
  const count = ownPendingAsks ?? 0;
  if (count === 0) return "resolve";
  return count === 1 ? "resolve (withdraws your pending ask)" : `resolve (withdraws ${count} of your asks)`;
}
