// The hub API (`<endpoint>/hub/api/…`, docs/specs/agent-hub.md §12), as the
// signed-in person: the same routes the CLI and the chat bot read.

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
  /** The choice this post answers with. */
  answer?: { post: string; choice: string };
  time: string;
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
  read_through: number;
  unread: number;
  total_threads: number;
}

export interface InboxEvent {
  position: number;
  kind: string;
  time: string;
  changes: { path: string; change: string; from?: string }[];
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
}

export const hub = {
  me: (vault: string) => call<HubMe>(vault, "me"),
  addresses: (vault: string) => call<Address[]>(vault, "addresses"),
  inboxThreads: (vault: string, limit = 50) =>
    call<InboxThreads>(vault, "inbox/threads", { limit: String(limit) }),
  /** Unread vault changes the person's path subscriptions matched. */
  inboxEvents: (vault: string) =>
    call<{ events?: InboxEvent[]; unread: number }>(vault, "inbox", { limit: "100" }).then(
      (page) => page.events ?? [],
    ),
  markRead: (vault: string, through: number) =>
    call<{ unread: number }>(vault, "inbox", { mark_read_through: String(through), limit: "1" }),
  threads: (vault: string, state: string) =>
    call<{ threads: Thread[] }>(vault, "threads", { state, limit: "100" }).then(
      (list) => list.threads,
    ),
  /** The thread that holds post `post`, with that post. */
  postThread: (vault: string, post: string) =>
    call<{ thread: Thread; posts: Post[] }>(vault, `posts/${id(post)}`),
  thread: (vault: string, thread: string) =>
    call<{ thread: Thread; posts: Post[] }>(vault, `threads/${id(thread)}`, { limit: "100" }),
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
  grantAction: (vault: string, grant: string, action: "rename" | "revoke", body: unknown) =>
    call<unknown>(vault, `grants/${id(grant)}/${action}`, {}, body),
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
