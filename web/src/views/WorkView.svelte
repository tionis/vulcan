<script lang="ts">
  // Work (docs/specs/hub-attention.md §6.2, §7.3): the task notes the reader may read, with
  // filters saved per person and a "needs me" marker; and one task's item page, the rendered
  // note with the threads that reference it and their asks.
  import { api, ApiError, type NoteView } from "../lib/api";
  import { hub, type TaskThreads, type TaskWork } from "../lib/hub";
  import { href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { ALL_SITE } from "../lib/sites";
  import { t } from "../lib/strings";
  import {
    applyNeeds,
    decisionLogLine,
    filtersKey,
    loadFilters,
    marksBySlug,
    NO_FILTERS,
    saveFilters,
    taskLabel,
    workQuery,
    type WorkFilters,
    type WorkItem,
    type WorkList,
  } from "../lib/work";
  import Article from "../components/Article.svelte";
  import AskCard from "../components/AskCard.svelte";

  let {
    vaultId,
    slug,
    human,
  }: { vaultId: string; slug: string | null; human: string | null } = $props();

  const key = $derived(filtersKey(vaultId, human));
  let filters = $state<WorkFilters>({ ...NO_FILTERS });
  $effect(() => {
    filters = loadFilters(key);
  });

  let list = $state<WorkList | null>(null);
  let marks = $state<Map<string, TaskWork>>(new Map());
  let error = $state<string | null>(null);

  // The item page.
  let item = $state<WorkItem | null>(null);
  let note = $state<NoteView | null>(null);
  let threads = $state<TaskThreads | null>(null);
  let missing = $state(false);
  let logged = $state<Record<string, string>>({});

  function change(update: Partial<WorkFilters>): void {
    filters = { ...filters, ...update };
    saveFilters(key, filters);
  }

  async function loadMarks(): Promise<void> {
    // Without a hub (or hub access) Work still lists the notes.
    try {
      marks = marksBySlug(await hub.work(vaultId));
    } catch {
      marks = new Map();
    }
  }

  $effect(() => {
    void vault.changes; // task notes follow edits
    if (slug !== null) return;
    const query = workQuery(filters);
    error = null;
    void loadMarks();
    api.work(vaultId, query).then(
      (loaded) => {
        if (slug === null) list = loaded;
      },
      (caught: unknown) => {
        error = caught instanceof Error ? caught.message : String(caught);
      },
    );
  });

  async function loadItem(target: string): Promise<void> {
    item = null;
    note = null;
    threads = null;
    missing = false;
    error = null;
    try {
      const all = await api.work(vaultId, { state: "all" });
      const found = all.items.filter((each) => each.slug === target);
      if (target !== slug) return;
      if (found.length !== 1) {
        missing = true;
        return;
      }
      item = found[0] ?? null;
      const [loadedNote, loadedThreads] = await Promise.all([
        api.note(vaultId, ALL_SITE, found[0]!.path),
        hub.taskThreads(vaultId, target).catch(() => null),
      ]);
      if (target !== slug) return;
      note = loadedNote;
      threads = loadedThreads;
    } catch (caught) {
      if (target !== slug) return;
      if (caught instanceof ApiError && caught.status === 404) missing = true;
      else error = caught instanceof Error ? caught.message : String(caught);
    }
  }

  $effect(() => {
    void vault.changes;
    if (slug !== null) void loadItem(slug);
  });

  async function addToLog(askId: string, line: string): Promise<void> {
    if (slug === null) return;
    try {
      const outcome = await hub.taskLog(vaultId, slug, line);
      logged = { ...logged, [askId]: outcome.log.line };
      void loadItem(slug);
    } catch (caught) {
      logged = { ...logged, [askId]: caught instanceof Error ? caught.message : String(caught) };
    }
  }

  const shown = $derived(list ? applyNeeds(list.items, marks, filters.needs) : []);
</script>

{#if error}
  <p class="error">{error}</p>
{:else if slug === null}
  <h1>{t("work.title")}</h1>
  {#if list}
    <p class="counts muted">
      {t("work.counts", { open: list.open, closed: list.closed })}
    </p>
  {/if}
  <form class="filters" aria-label={t("work.filters")} onsubmit={(event) => event.preventDefault()}>
    <label>
      {t("work.state")}
      <select value={filters.state} onchange={(event) => change({ state: event.currentTarget.value })}>
        <option value="open">{t("work.open")}</option>
        <option value="closed">{t("work.closed")}</option>
        <option value="all">{t("work.all")}</option>
      </select>
    </label>
    {#each [["project", list?.projects ?? []], ["status", list?.statuses ?? []], ["owner", list?.owners ?? []], ["tag", list?.tags ?? []]] as [name, values] (name)}
      {@const field = name as "project" | "status" | "owner" | "tag"}
      <label>
        {t(`work.${field}`)}
        <select value={filters[field]} onchange={(event) => change({ [field]: event.currentTarget.value })}>
          <option value="">{t("work.any")}</option>
          {#each values as value (value)}
            <option {value}>{value}</option>
          {/each}
          {#if filters[field] && !(values as string[]).includes(filters[field])}
            <option value={filters[field]}>{filters[field]}</option>
          {/if}
        </select>
      </label>
    {/each}
    <label class="check">
      <input type="checkbox" checked={filters.needs} onchange={(event) => change({ needs: event.currentTarget.checked })} />
      {t("work.needs")}
    </label>
  </form>
  {#if list === null}
    <p class="muted">{t("app.loading")}</p>
  {:else if shown.length === 0}
    <p class="muted">{t("work.empty")}</p>
  {:else}
    <ul class="items">
      {#each shown as each (each.path)}
        {@const mark = marks.get(each.slug)}
        <li class:closed={each.closed}>
          <a href={href({ view: "work", vault: vaultId, slug: each.slug })}>{each.title}</a>
          {#if mark && mark.needs_me > 0}
            <span class="needs" title={t("work.needsTitle")}>{t("work.needsMe", { count: mark.needs_me })}</span>
          {/if}
          <span class="meta muted">
            <span class="status">{each.status}</span>
            {#if each.project}· {each.project}{/if}
            {#if each.owner}· {each.owner}{/if}
            {#if each.due}· {t("work.due", { date: each.due })}{/if}
            {#if mark}· {t("work.threads", { count: mark.threads })}{/if}
            {#if each.ambiguous}· <span class="warn">{t("work.ambiguous")}</span>{/if}
          </span>
        </li>
      {/each}
    </ul>
  {/if}
{:else if missing}
  <h1>{t("note.notFound")}</h1>
  <p class="muted">{t("work.missing")}</p>
  <p><a href={href({ view: "work", vault: vaultId, slug: null })}>{t("work.back")}</a></p>
{:else if item === null || note === null}
  <p class="muted">{t("app.loading")}</p>
{:else}
  <p><a href={href({ view: "work", vault: vaultId, slug: null })}>{t("work.back")}</a></p>
  <h1>{item.title}</h1>
  <p class="meta muted">
    <span class="status">{item.status}</span>
    {#if item.project}· {item.project}{/if}
    {#if item.owner}· {item.owner}{/if}
    · <a href={href({ view: "note", vault: vaultId, path: item.path })}>{item.path}</a>
  </p>
  <div class="item">
    <Article html={note.html} title={note.title} h1IsTitle={note.h1_is_title} />
    <section class="threads" aria-label={t("work.threadsLabel")}>
      <h2>{t("work.threadsLabel")}</h2>
      {#if threads === null || threads.threads.length === 0}
        <p class="muted">{t("work.noThreads")}</p>
      {:else}
        <p class="muted">{taskLabel(threads.task)}</p>
        {#each threads.threads as entry (entry.thread.id)}
          <article class="thread">
            <h3>
              <a href={href({ view: "hub", vault: vaultId, section: "t", id: entry.thread.id })}>{entry.thread.title}</a>
              <span class="muted">{entry.thread.state}</span>
            </h3>
            {#each entry.asks ?? [] as ask (ask.id)}
              {@const line = decisionLogLine(ask)}
              <AskCard {ask} {vaultId} changed={() => slug !== null && void loadItem(slug)} />
              {#if line}
                {#if logged[ask.id]}
                  <p class="muted logged">{logged[ask.id]}</p>
                {:else}
                  <button type="button" class="log" onclick={() => addToLog(ask.id, line)}>{t("work.addToLog")}</button>
                {/if}
              {/if}
            {/each}
          </article>
        {/each}
      {/if}
    </section>
  </div>
{/if}

<style>
  .filters {
    display: flex;
    flex-wrap: wrap;
    gap: 8px 14px;
    align-items: center;
    margin: 0 0 16px;
  }
  .filters label {
    display: flex;
    gap: 6px;
    align-items: center;
    font-size: 0.875rem;
  }
  .filters select {
    font: inherit;
    padding: 3px 6px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
    max-width: 180px;
  }
  .items {
    list-style: none;
    padding: 0;
  }
  .items li {
    padding: 8px 0;
    border-bottom: 1px solid var(--line);
  }
  .items li.closed a {
    color: var(--muted);
    text-decoration: line-through;
  }
  .meta {
    display: block;
    font-size: 0.8rem;
  }
  .needs {
    margin-left: 8px;
    padding: 0 6px;
    border-radius: 9px;
    background: var(--accent);
    color: var(--accent-fg);
    font-size: 0.75rem;
  }
  .warn {
    color: var(--danger);
  }
  .item {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(260px, 360px);
    gap: 32px;
  }
  .threads h3 {
    font-size: 1rem;
    margin: 16px 0 8px;
  }
  .log {
    margin: 4px 0 12px;
    font-size: 0.85rem;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
  @media (max-width: 999px) {
    .item {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
