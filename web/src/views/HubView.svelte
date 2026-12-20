<script lang="ts">
  import AskCard from "../components/AskCard.svelte";
  import PostBody from "../components/PostBody.svelte";
  import PostCard from "../components/PostCard.svelte";
  import {
    appendPage,
    askBadge,
    choosable,
    hub,
    settledLine,
    newestShown,
    sortNeedsMe,
    type Ask,
    openQuestions,
    sendAfter,
    touches,
    type Address,
    type Grant,
    type InboxEvent,
    type InboxThreads,
    type Outcome,
    type Post,
    type RequestRecord,
    type Subscription,
    type Thread,
    type ThreadPage,
    type Webhook,
  } from "../lib/hub";
  import { untrack } from "svelte";
  import { go, href } from "../lib/router.svelte";
  import { taskLabel } from "../lib/work";
  import { session, vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";

  let {
    vaultId,
    section: routeSection,
    id,
  }: { vaultId: string; section: string; id: string | null } = $props();
  // `t/<id>` is a thread's address; `thread/<id>` still works.
  const section = $derived(routeSection === "t" ? "thread" : routeSection);
  /** The post a `post/<id>` address named, shown marked in its thread. */
  let focus = $state<string | null>(null);
  /** A thread already loaded around a post: its address shows it as is. */
  let loadedAround: string | null = null;

  const operator = $derived(
    session.me?.vaults.find((each) => each.id === vaultId)?.operator === true,
  );
  let needsMe = $state<{ ask: Ask }[] | null>(null);
  const sections = $derived<[string, string][]>([
    ["needs-me", needsMe === null ? "Needs me" : `Needs me (${needsMe.length})`],
    // The same count as the Hub badge in the top bar.
    ["inbox", vault.unread ? t("hub.inboxCount", { count: vault.unread }) : t("hub.inbox")],
    ["questions", "Questions"],
    ["threads", "Threads"],
    ["scheduled", "Scheduled"],
    ["subscriptions", "Subscriptions"],
    ...(operator
      ? ([
          ["requests", "Requests"],
          ["connections", "Connections"],
          ["webhooks", "Webhooks"],
        ] as [string, string][])
      : []),
    ...((session.me?.vaults.length ?? 0) > 1 ? ([["all", "All vaults"]] as [string, string][]) : []),
  ]);
  const link = (name: string, thread: string | null = null): string =>
    href({ view: "hub", vault: vaultId, section: name, id: thread });
  const when = (time: string | number | undefined): string =>
    time === undefined || time === 0
      ? "never"
      : new Date(typeof time === "number" ? time * 1000 : time).toLocaleString();
  const message = (caught: unknown): string =>
    caught instanceof Error ? caught.message : String(caught);

  // What the shown section loaded.
  let error = $state<string | null>(null);
  let inbox = $state<InboxThreads | null>(null);
  let questions = $state<{ thread: Thread; post: Post }[] | null>(null);
  let threadState = $state("open");
  let threads = $state<Thread[] | null>(null);
  let shown = $state<ThreadPage | null>(null);
  let scheduled = $state<Outcome[] | null>(null);
  let subscriptions = $state<Subscription[] | null>(null);
  let requests = $state<RequestRecord[] | null>(null);
  let grants = $state<Grant[] | null>(null);
  let webhooks = $state<Webhook[] | null>(null);
  let addresses = $state<Address[]>([]);
  let oneAsk = $state<Ask | null>(null);
  let everywhere = $state<{ vault: string; ask: Ask }[] | null>(null);

  // The tab title counts what waits (docs/specs/hub-attention.md §7.3).
  $effect(() => {
    if (needsMe === null) return;
    const previous = document.title;
    document.title = needsMe.length > 0 ? `(${needsMe.length}) Needs me · ${vaultId}` : `Hub · ${vaultId}`;
    return () => {
      document.title = previous;
    };
  });

  async function load(name: string, thread: string | null): Promise<void> {
    error = null;
    try {
      switch (name) {
        case "needs-me":
          needsMe = sortNeedsMe((await hub.asks(vaultId)).map((ask) => ({ ask })));
          break;
        case "ask":
          if (thread !== null) oneAsk = await hub.ask(vaultId, thread);
          break;
        case "all": {
          // Read-only: each ask is answered on its own vault's page.
          const found: { vault: string; ask: Ask }[] = [];
          for (const each of session.me?.vaults ?? []) {
            const asks = await hub.asks(each.id).catch(() => [] as Ask[]);
            found.push(...asks.map((ask) => ({ vault: each.id, ask })));
          }
          everywhere = sortNeedsMe(found);
          break;
        }
        case "inbox":
          // A thread just opened is read before the inbox is listed without it.
          await marking;
          inbox = await hub.inboxThreads(vaultId);
          // The badge and the Inbox tab show the count this list clears.
          // Set as already seen, so the count dropping to it is not taken for a read elsewhere.
          lastUnread = inbox.unread_items;
          vault.unread = inbox.unread_items;
          break;
        case "questions": {
          const open = await hub.threads(vaultId, "open");
          const found: { thread: Thread; post: Post }[] = [];
          for (const each of open.slice(0, 50)) {
            const page = await hub.thread(vaultId, each.id);
            for (const post of openQuestions(page.posts)) found.push({ thread: each, post });
          }
          questions = found;
          break;
        }
        case "threads":
          threads = await hub.threads(vaultId, threadState);
          break;
        case "thread": {
          // The inbox waits for this whole step, the fetch included, before it lists.
          const step = (async () => {
            if (thread !== null && loadedAround === thread) {
              // The page around the post, which may be past the first page.
              loadedAround = null;
            } else if (thread !== null) {
              // Reloaded (a live change), the thread keeps the pages it had loaded, and
              // one loaded to its end is loaded to its end again, so a new post shows.
              // `shown` is read afresh each round, as "Show later posts" may add pages
              // meanwhile, and untracked: the load must not rerun because it sets it.
              const wanted = (): { count: number; toEnd: boolean } =>
                untrack(() =>
                  shown?.thread.id === thread
                    ? { count: shown.posts.length, toEnd: !shown.has_more }
                    : { count: 0, toEnd: false },
                );
              let page = await hub.thread(vaultId, thread);
              while (page.has_more && page.next_after != null) {
                const { count, toEnd } = wanted();
                if (!toEnd && page.posts.length >= count) break;
                const after = page.next_after;
                const next = await hub.thread(vaultId, thread, after);
                // A page that does not move on would load forever.
                if (next.has_more && (next.next_after == null || next.next_after <= after)) break;
                page = appendPage(page, next);
              }
              // A slower answer for a thread no longer shown is dropped.
              if (section !== "thread" || id !== thread) return;
              shown = page;
            }
            if (thread !== null) await markShownRead(thread);
          })();
          marking = step.catch(() => {});
          await step;
          break;
        }
        case "post":
          if (thread !== null) {
            const found = await hub.postThread(vaultId, thread);
            shown = found;
            focus = thread;
            loadedAround = found.thread.id;
            go({ view: "hub", vault: vaultId, section: "t", id: found.thread.id }, true);
          }
          break;
        case "new":
          addresses = await hub.addresses(vaultId);
          break;
        case "scheduled":
          scheduled = await hub.scheduled(vaultId);
          break;
        case "subscriptions":
          subscriptions = await hub.subscriptions(vaultId);
          break;
        case "requests":
          requests = await hub.requests(vaultId);
          break;
        case "connections":
          grants = await hub.grants(vaultId);
          break;
        case "webhooks":
          webhooks = await hub.webhooks(vaultId);
          break;
      }
    } catch (caught) {
      error = message(caught);
    }
  }

  $effect(() => {
    void load(section, id);
  });

  // A post's address scrolls to it once its thread is shown.
  // The mark goes after a few seconds, so it does not stay on the thread.
  $effect(() => {
    if (shown === null || focus === null) return;
    const target = focus;
    queueMicrotask(() => document.getElementById(`post-${target}`)?.scrollIntoView({ block: "center" }));
    const clear = setTimeout(() => {
      if (focus === target) focus = null;
    }, 4000);
    return () => clearTimeout(clear);
  });

  // The live stream: a hub event refreshes what it touches.
  let seen = 0;
  $effect(() => {
    const latest = vault.hubEvents.at(-1);
    if (latest === undefined || latest.position <= seen) return;
    seen = latest.position;
    const thread = section === "thread" ? id : null;
    if (
      ["needs-me", "ask", "all", "inbox", "questions", "threads", "thread", "scheduled"].includes(section) &&
      touches(latest, thread)
    ) {
      void load(section, id);
    }
  });

  /**
   * Showing a thread reads it, through the newest post on the page: those posts leave the
   * inbox and the unread badge, other threads stay unread. Only a page the reader can see
   * marks anything (a background tab marks once it is looked at), and only the thread the
   * address still names. A failure only leaves the thread unread, so it is not shown.
   */
  let marking: Promise<void> = Promise.resolve();
  async function markShownRead(thread: string): Promise<void> {
    if (section !== "thread" || id !== thread || shown?.thread.id !== thread) return;
    if (document.visibilityState !== "visible") return;
    const through = newestShown(shown.posts);
    if (through === null) return;
    try {
      const read = await hub.markThreadRead(vaultId, thread, through);
      vault.unread = read.unread;
    } catch {
      // The live stream's count stays as it was.
    }
  }

  /** The thread's next page: shown after the others, and read as they are. */
  let loadingMore = $state(false);
  async function loadMore(): Promise<void> {
    if (shown === null || !shown.has_more || shown.next_after == null || loadingMore) return;
    const thread = shown.thread.id;
    loadingMore = true;
    try {
      const page = await hub.thread(vaultId, thread, shown.next_after);
      if (section !== "thread" || shown?.thread.id !== thread) return;
      shown = appendPage(shown, page);
      marking = markShownRead(thread);
      await marking;
    } catch (caught) {
      error = message(caught);
    } finally {
      loadingMore = false;
    }
  }

  // A thread left open in a background tab is read when the reader comes back to it.
  $effect(() => {
    const visible = (): void => {
      if (document.visibilityState === "visible" && section === "thread" && id !== null) {
        marking = markShownRead(id);
      }
    };
    document.addEventListener("visibilitychange", visible);
    return () => document.removeEventListener("visibilitychange", visible);
  });

  // Read elsewhere (another tab, another device): the inbox lists again when the count drops.
  let lastUnread: number | null = null;
  $effect(() => {
    const unread = vault.unread;
    const before = lastUnread;
    lastUnread = unread;
    if (section === "inbox" && unread !== null && before !== null && unread < before) {
      untrack(() => void load("inbox", null));
    }
  });

  async function markRead(): Promise<void> {
    if (!inbox) return;
    try {
      await hub.markRead(vaultId, inbox.read_through);
      await load("inbox", null);
    } catch (caught) {
      error = message(caught);
    }
  }

  // Reply and compose.
  let text = $state("");
  let title = $state("");
  let to = $state("");
  let asks = $state(false);
  let resolve = $state(false);
  let after = $state("");
  let sending = $state(false);
  let sendError = $state<string | null>(null);

  function resetForm(): void {
    text = "";
    title = "";
    asks = false;
    resolve = false;
    after = "";
    sendError = null;
  }

  async function send(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (text.trim() === "") return;
    sending = true;
    sendError = null;
    try {
      const outcome = await hub.post(
        vaultId,
        section === "thread" && id !== null
          ? {
              thread: id,
              body: text,
              expects_reply: asks,
              resolve: resolve ? true : null,
              not_before: sendAfter(after),
            }
          : {
              to,
              title: title.trim() || undefined,
              body: text,
              expects_reply: asks,
              not_before: sendAfter(after),
            },
      );
      resetForm();
      if (outcome.not_before) go({ view: "hub", vault: vaultId, section: "scheduled", id: null });
      else if (section === "thread") await load("thread", id);
      else go({ view: "hub", vault: vaultId, section: "t", id: outcome.thread.id });
    } catch (caught) {
      sendError = message(caught);
    } finally {
      sending = false;
    }
  }

  async function answer(post: Post, choice: string): Promise<void> {
    if (id === null) return;
    try {
      await hub.answer(vaultId, id, post.id, choice);
      await load("thread", id);
    } catch (caught) {
      error = message(caught);
    }
  }

  async function reopen(): Promise<void> {
    if (id === null) return;
    try {
      await hub.post(vaultId, { thread: id, body: "Reopened.", resolve: false });
      await load("thread", id);
    } catch (caught) {
      error = message(caught);
    }
  }

  async function cancel(outcome: Outcome): Promise<void> {
    if (!confirm("Call off this post? It will not be delivered.")) return;
    try {
      await hub.cancelScheduled(vaultId, outcome.post.id);
      await load("scheduled", null);
    } catch (caught) {
      error = message(caught);
    }
  }

  let newTopic = $state("");
  let newPath = $state("");
  async function subscribe(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const body: Record<string, unknown> = {};
    if (newTopic.trim()) body.topics = [newTopic.trim().replace(/^topic:/, "")];
    if (newPath.trim()) body.paths = [newPath.trim()];
    if (Object.keys(body).length === 0) return;
    try {
      subscriptions = (await hub.subscribe(vaultId, body)).subscriptions;
      newTopic = "";
      newPath = "";
    } catch (caught) {
      error = message(caught);
    }
  }
  async function unsubscribe(subscription: Subscription): Promise<void> {
    try {
      subscriptions = (await hub.subscribe(vaultId, { remove: subscription.id })).subscriptions;
    } catch (caught) {
      error = message(caught);
    }
  }

  let names = $state<Record<string, string>>({});
  async function grantAction(grant: Grant, action: "rename" | "revoke"): Promise<void> {
    if (action === "revoke" && !confirm(`Revoke ${grant.name ?? grant.id}? Its client loses access at once.`)) return;
    try {
      await hub.grantAction(
        vaultId,
        grant.id,
        action,
        action === "rename" ? { name: (names[grant.id] ?? "").trim() || null } : {},
      );
      await load("connections", null);
    } catch (caught) {
      error = message(caught);
    }
  }
</script>

<nav class="tabs" aria-label="Hub">
  {#each sections as [name, label] (name)}
    <a href={link(name)} aria-current={section === name ? "page" : undefined}>{label}</a>
  {/each}
  <a href={link("new")} class="new" aria-current={section === "new" ? "page" : undefined}>New thread</a>
</nav>

{#if error}<p class="error" role="alert">{error}</p>{/if}

{#snippet form(reply: boolean)}
  <form class="compose" onsubmit={send}>
    {#if !reply}
      <label>
        To
        <select bind:value={to} required>
          <option value="" disabled>Choose…</option>
          {#each addresses as address (address.address)}
            <option value={address.address}
              >{address.address}{address.description ? ` — ${address.description}` : ""}</option
            >
          {/each}
        </select>
      </label>
      <input placeholder="Title (optional: the first line otherwise)" bind:value={title} />
    {/if}
    <textarea rows={reply ? 4 : 6} placeholder={reply ? "Reply…" : "Message"} bind:value={text} required></textarea>
    <div class="row">
      <label><input type="checkbox" bind:checked={asks} /> expects a reply</label>
      {#if reply}<label><input type="checkbox" bind:checked={resolve} /> resolve</label>{/if}
      <label>send after <input type="datetime-local" bind:value={after} /></label>
      <button type="submit" disabled={sending}>{reply ? "Send" : "Post"}</button>
    </div>
    {#if sendError}<p class="error">{sendError}</p>{/if}
  </form>
{/snippet}

{#if section === "needs-me"}
  <h1>Needs me</h1>
  {#if needsMe === null}
    <p class="muted">Loading…</p>
  {:else}
    {#each needsMe as entry (entry.ask.id)}
      <AskCard ask={entry.ask} {vaultId} changed={() => void load("needs-me", null)} />
    {:else}
      <p class="muted">Nothing needs you.</p>
    {/each}
  {/if}
{:else if section === "ask"}
  {#if oneAsk === null}
    <p class="muted">Loading…</p>
  {:else}
    <h1>{oneAsk.title}</h1>
    <AskCard ask={oneAsk} {vaultId} changed={() => void load("ask", id)} />
    <p><a href={link("t", oneAsk.thread)}>Open the thread</a></p>
  {/if}
{:else if section === "all"}
  <h1>Needs me (all vaults)</h1>
  {#if everywhere === null}
    <p class="muted">Loading…</p>
  {:else}
    {#each everywhere as entry (`${entry.vault}/${entry.ask.id}`)}
      <p class="muted">
        {entry.vault} ·
        <a href={href({ view: "hub", vault: entry.vault, section: "ask", id: entry.ask.id })}>answer it there</a>
      </p>
      <AskCard ask={entry.ask} vaultId={entry.vault} readOnly />
    {:else}
      <p class="muted">Nothing needs you in any vault.</p>
    {/each}
  {/if}
{:else if section === "inbox"}
  <h1>Inbox</h1>
  {#if inbox === null}
    <p class="muted">Loading…</p>
  {:else}
    <p class="muted">
      {inbox.unread_items} unread
      {#if inbox.threads.length + (inbox.events?.length ?? 0) + (inbox.asks?.length ?? 0) > 0}
        · <button type="button" onclick={markRead}>Mark these read</button>
      {/if}
    </p>
    {#each inbox.threads as entry (entry.thread.id)}
      <div class="thread-row" class:asks={entry.question}>
        <a href={link("t", entry.thread.id)}><strong>{entry.thread.title}</strong></a>
        <span class="tag">{entry.thread.topic ? `#${entry.thread.topic}` : "direct"}</span>
        <span class="muted">{entry.unread} unread · last from {entry.last_sender.display}</span>
        {#if entry.question}
          <div class="question">
            <span aria-hidden="true">❓</span>
            <PostBody html={entry.question.body_html} text={entry.question.body} clamp />
          </div>
        {/if}
      </div>
    {:else}
      {#if !inbox.events?.length && !inbox.asks?.length}<p class="muted">Nothing new.</p>{/if}
    {/each}
    {#if inbox.total_threads > inbox.threads.length}
      <p class="muted">{inbox.total_threads - inbox.threads.length} older threads are not shown.</p>
    {/if}
    {#each inbox.asks ?? [] as ask (ask.id)}
      <div class="thread-row">
        <strong>{askBadge(ask.type)}</strong>
        <a href={link("t", ask.thread)}>{ask.title}</a>
        <span class="muted">{settledLine(ask)}</span>
      </div>
    {/each}
    {#each inbox.events ?? [] as event (event.position)}
      <div class="thread-row">
        <strong>Vault changes</strong> <span class="muted">{when(event.time)}</span>
        <ul>
          {#each event.changes as change (change.path)}
            <li>{change.change} {change.path}</li>
          {/each}
        </ul>
      </div>
    {/each}
  {/if}
{:else if section === "questions"}
  <h1>Open questions</h1>
  {#if questions === null}
    <p class="muted">Loading…</p>
  {:else}
    {#each questions as entry (entry.post.id)}
      <p><a href={link("t", entry.thread.id)}>{entry.thread.title}</a></p>
      <PostCard post={entry.post} {vaultId} />
    {:else}
      <p class="muted">No open questions.</p>
    {/each}
  {/if}
{:else if section === "threads"}
  <h1>Threads</h1>
  <p>
    <select
      aria-label="Thread state"
      bind:value={threadState}
      onchange={() => void load("threads", null)}
    >
      <option value="open">open</option>
      <option value="resolved">resolved</option>
      <option value="all">all</option>
    </select>
  </p>
  {#if threads === null}
    <p class="muted">Loading…</p>
  {:else if threads.length === 0}
    <p class="muted">No threads.</p>
  {:else}
    <table>
      <thead><tr><th>Thread</th><th>Topic</th><th>State</th><th>Posts</th><th>Updated</th></tr></thead>
      <tbody>
        {#each threads as thread (thread.id)}
          <tr>
            <td><a href={link("t", thread.id)}>{thread.title}</a></td>
            <td>{thread.topic ?? "direct"}</td>
            <td>{thread.state}</td>
            <td>{thread.posts}</td>
            <td>{when(thread.updated_at)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
{:else if section === "thread"}
  {#if shown === null}
    <p class="muted">Loading…</p>
  {:else}
    <h1>{shown.thread.title}</h1>
    <p class="muted">
      {shown.thread.topic ? `#${shown.thread.topic}` : "direct"} · {shown.thread.state} ·
      {shown.thread.participants.join(", ")}
      {#if shown.thread.state === "resolved"}
        · <button type="button" onclick={reopen}>Reopen</button>
      {/if}
    </p>
    {#if shown.thread.task}
      {@const task = shown.thread.task}
      <p class="task-ref">
        Task:
        {#if task.state === "linked" && task.slug}
          <a href={href({ view: "work", vault: vaultId, slug: task.slug })}>{taskLabel(task)}</a>
        {:else}
          <span class="muted">{taskLabel(task)}</span>
        {/if}
      </p>
    {/if}
    {@const open = shown.read_only ? null : choosable(shown.posts, shown.thread.state)}
    {#each shown.posts as post (post.id)}
      <PostCard
        {post}
        {vaultId}
        focused={focus === post.id}
        choose={open?.id === post.id ? (choice) => answer(post, choice) : null}
      />
    {/each}
    {#if shown.has_more}
      <p>
        <button type="button" onclick={loadMore} disabled={loadingMore}>{t("hub.loadMore")}</button>
      </p>
    {/if}
    {#if shown.read_only}
      <p class="muted">You read this thread as an operator. Only its participants can reply.</p>
    {:else}
      {@render form(true)}
    {/if}
  {/if}
{:else if section === "new"}
  <h1>New thread</h1>
  {#if addresses.length === 0}
    <p class="muted">You may not post in this hub.</p>
  {:else}
    {@render form(false)}
  {/if}
{:else if section === "scheduled"}
  <h1>Scheduled posts</h1>
  {#if scheduled === null}
    <p class="muted">Loading…</p>
  {:else}
    <p class="muted">
      {operator ? "Delayed posts not yet delivered, everyone's." : "Your delayed posts not yet delivered."}
    </p>
    {#each scheduled as outcome (outcome.post.id)}
      <p>
        Due {when(outcome.not_before)} ·
        {#if outcome.thread.posts}
          <a href={link("t", outcome.thread.id)}>{outcome.thread.title}</a>
        {:else}
          new thread “{outcome.thread.title}”
        {/if}
        <button type="button" onclick={() => cancel(outcome)}>Cancel</button>
      </p>
      <PostCard post={outcome.post} {vaultId} />
    {:else}
      <p class="muted">No delayed posts waiting.</p>
    {/each}
  {/if}
{:else if section === "subscriptions"}
  <h1>Subscriptions</h1>
  <p class="about">{t("hub.subscriptions.about")}</p>
  <form class="row" onsubmit={subscribe}>
    <input placeholder="Topic" bind:value={newTopic} />
    <input placeholder="Path glob, e.g. Projects/**/*.md" bind:value={newPath} />
    <button type="submit">Subscribe</button>
  </form>
  {#if subscriptions === null}
    <p class="muted">Loading…</p>
  {:else if subscriptions.length === 0}
    <p class="muted">No subscriptions.</p>
  {:else}
    <table>
      <thead><tr><th>Id</th><th>Paths</th><th>Topics</th><th>Threads</th><th>Principals</th><th></th></tr></thead>
      <tbody>
        {#each subscriptions as subscription (subscription.id)}
          <tr>
            <td>{subscription.id}</td>
            <td>{subscription.paths.join(", ")}</td>
            <td>{subscription.topics.join(", ")}</td>
            <td>{subscription.threads.join(", ")}</td>
            <td>{subscription.principals.join(", ")}</td>
            <td><button type="button" onclick={() => unsubscribe(subscription)}>Remove</button></td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
{:else if section === "requests" && operator}
  <h1>Requests</h1>
  {#if requests === null}
    <p class="muted">Loading…</p>
  {:else}
    <table>
      <thead><tr><th>Time</th><th>Grant</th><th>Tool</th><th>Outcome</th><th>ms</th></tr></thead>
      <tbody>
        {#each requests as record, index (index)}
          <tr>
            <td>{when(record.time)}</td>
            <td>{record.grant_name ?? record.grant ?? ""}</td>
            <td>{record.tool ?? record.method ?? ""}</td>
            <td>{record.outcome}</td>
            <td>{record.latency_ms ?? ""}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
{:else if section === "connections" && operator}
  <h1>Connections</h1>
  <p class="muted">
    Service tokens are created with <code>vulcan mcp connections create-token</code>; revoking one is
    immediate and final.
  </p>
  {#if grants === null}
    <p class="muted">Loading…</p>
  {:else}
    <table>
      <thead>
        <tr><th>Name</th><th>Kind</th><th>Profile</th><th>State</th><th>Expires</th><th>Last used</th><th></th></tr>
      </thead>
      <tbody>
        {#each grants as grant (grant.id)}
          <tr>
            <td>
              {#if grant.state === "active"}
                <input
                  aria-label="Name"
                  placeholder={grant.id}
                  value={names[grant.id] ?? grant.name ?? ""}
                  oninput={(event) => (names[grant.id] = event.currentTarget.value)}
                />
              {:else}
                {grant.name ?? grant.id}
              {/if}
            </td>
            <td>{grant.kind === "service_token" ? "service token" : `OAuth ${grant.client_id ?? ""}`}</td>
            <td>{grant.permission_profile}</td>
            <td>{grant.state}</td>
            <td>{when(grant.expires_at)}</td>
            <td>{when(grant.last_used_at)}</td>
            <td>
              {#if grant.state === "active"}
                <button type="button" onclick={() => grantAction(grant, "rename")}>Rename</button>
                <button type="button" onclick={() => grantAction(grant, "revoke")}>Revoke</button>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
{:else if section === "webhooks" && operator}
  <h1>Webhooks</h1>
  {#if webhooks === null}
    <p class="muted">Loading…</p>
  {:else if webhooks.length === 0}
    <p class="muted">No agent has a live webhook.</p>
  {:else}
    <table>
      <thead>
        <tr><th>Owner</th><th>Host</th><th>Lease ends</th><th>Last rung</th><th>Last failure</th><th>Failing</th></tr>
      </thead>
      <tbody>
        {#each webhooks as hook, index (index)}
          <tr>
            <td>{hook.grant}{hook.session ? ` / ${hook.session}` : ""}</td>
            <td>{hook.host}</td>
            <td>{when(hook.expires_at)}</td>
            <td>{when(hook.delivery?.last_rung_at)}</td>
            <td>
              {#if hook.delivery?.last_failed_at}
                {when(hook.delivery.last_failed_at)} · {hook.delivery.last_error}
              {/if}
            </td>
            <td class:error={hook.delivery?.failures}>
              {hook.delivery?.failures ? `${hook.delivery.failures} in a row` : "no"}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
{:else}
  <h1>Nothing here</h1>
  <p><a href={link("needs-me")}>Go to Needs me</a></p>
{/if}

<style>
  .tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 14px;
    border-bottom: 1px solid var(--line);
    padding-bottom: 6px;
    margin-bottom: 12px;
  }
  .tabs a[aria-current="page"] {
    font-weight: 600;
    color: var(--accent);
  }
  .tabs .new {
    margin-left: auto;
  }
  .thread-row {
    padding: 8px 0;
    border-bottom: 1px solid var(--line);
    max-width: 820px;
  }
  .thread-row.asks {
    border-left: 3px solid var(--accent);
    padding-left: 8px;
  }
  .question {
    display: flex;
    gap: 6px;
    align-items: baseline;
    margin: 4px 0 0;
  }
  .question :global(.body) {
    flex: 1;
    min-width: 0;
  }
  .tag {
    font-size: 0.85em;
    border: 1px solid var(--line);
    border-radius: 4px;
    padding: 0 4px;
    margin: 0 6px;
  }
  .compose {
    display: grid;
    gap: 8px;
    max-width: 820px;
    margin-top: 12px;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: 12px;
    align-items: center;
  }
  table {
    border-collapse: collapse;
    width: 100%;
    max-width: 1000px;
  }
  th,
  td {
    text-align: left;
    padding: 4px 8px;
    border-bottom: 1px solid var(--line);
    vertical-align: top;
  }
  .muted {
    color: var(--muted);
  }
  .about {
    max-width: 820px;
  }
  .error {
    color: var(--danger);
  }
</style>
