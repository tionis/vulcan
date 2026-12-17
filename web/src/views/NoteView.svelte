<script lang="ts">
  import { untrack } from "svelte";
  import { api, ApiError, type NoteHistory, type NoteView } from "../lib/api";
  import { ago } from "../lib/time";
  import type { GraphData } from "../lib/graph";
  import { touches } from "../lib/live";
  import { go, href, keepSite } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { noteTitle } from "../lib/tree";
  import { ALL_SITE, crumbs, visibleProperties } from "../lib/sites";
  import LinkPreview from "../components/LinkPreview.svelte";
  import GraphCanvas from "../components/GraphCanvas.svelte";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let note = $state<NoteView | null>(null);
  let error = $state<{ status: number; message: string } | null>(null);
  let gone = $state(false);
  let article = $state<HTMLElement | null>(null);
  let page = $state<HTMLElement | null>(null);
  let local = $state<GraphData | null>(null);
  let history = $state<NoteHistory | null>(null);
  let seen = 0;

  async function load(target: string, keep: boolean): Promise<void> {
    const site = vault.site.name;
    // Answers for another note or another site arrive too late to show.
    const current = () => target === path && site === vault.site.name;
    if (!keep) {
      note = null;
      error = null;
      local = null;
      history = null;
    }
    api.history(vaultId, target).then(
      (loaded) => {
        if (current()) history = loaded;
      },
      () => {},
    );
    // The local graph is a side panel: without it the note still shows.
    api.graph(vaultId, site, target, 1).then(
      (loaded) => {
        if (current()) local = loaded;
      },
      () => {},
    );
    try {
      const loaded = await api.note(vaultId, site, target);
      if (!current()) return;
      note = loaded;
      error = null;
      gone = false;
    } catch (caught) {
      if (!current()) return;
      const status = caught instanceof ApiError ? caught.status : 0;
      if (keep && status === 404) gone = true;
      else error = { status, message: caught instanceof Error ? caught.message : String(caught) };
    }
  }

  $effect(() => {
    void vault.site.name; // a new site reads the note again
    void load(path, false);
    gone = false;
    seen = untrack(() => vault.changes);
  });

  // Fetch again when the live stream reports a change this page shows.
  $effect(() => {
    const changes = vault.changes;
    if (changes === seen) return;
    seen = changes;
    untrack(() => {
      const effect = vault.lastChange;
      const shown = note;
      if (!shown) return;
      const related = [
        ...shown.backlinks.map((link) => link.source_path),
        ...shown.links.flatMap((link) => (link.resolved_target_path ? [link.resolved_target_path] : [])),
      ];
      if (effect === null || touches(effect, shown.path, related)) void load(path, true);
    });
  });

  // Rendered links keep the site when opened in a new tab or copied.
  $effect(() => {
    void note;
    void vault.site.name;
    if (article) keepSite(article);
  });

  const properties = $derived(
    note?.frontmatter
      ? visibleProperties(
          Object.entries(note.frontmatter).filter(([key]) => key !== "position"),
          vault.site.properties,
        )
      : [],
  );
  // "Open in All notes": the same note under the implicit site `all`,
  // named outright so following the link leaves the current site even
  // when `all` is the vault's default.
  const allNotesHref = $derived(href({ view: "note", vault: vaultId, path }, ALL_SITE));
  const backlinks = $derived(
    note ? [...new Map(note.backlinks.map((link) => [link.source_path, link])).values()] : [],
  );
  const links = $derived(
    note
      ? [
          ...new Map(
            note.links
              .filter((link) => link.link_kind !== "embed" || link.resolved_target_path?.endsWith(".md"))
              .map((link) => [link.resolved_target_path ?? link.raw_text, link]),
          ).values(),
        ]
      : [],
  );
  const headings = $derived((note?.outline ?? []).filter((section) => section.heading));

  function show(value: unknown): string {
    if (Array.isArray(value)) return value.map(show).join(", ");
    if (value !== null && typeof value === "object") return JSON.stringify(value);
    return String(value);
  }

  function scrollTo(heading: string): void {
    const target = [...(article?.querySelectorAll("h1, h2, h3, h4, h5, h6") ?? [])].find(
      (element) => element.textContent?.trim() === heading.trim(),
    );
    target?.scrollIntoView({ behavior: "smooth", block: "start" });
  }
</script>

{#if error}
  <div class="notice">
    {#if error.status === 404}
      <h1>Not found</h1>
      <p>There is no note <code>{path}</code> you can read in this vault.</p>
    {:else}
      <h1>Could not open this note</h1>
      <p>{error.message}</p>
    {/if}
  </div>
{:else if !note}
  <p class="muted loading">Loading…</p>
{:else}
  <div class="page" bind:this={page}>
    <div class="main">
      <nav class="crumbs" aria-label="Folders">
        {#each crumbs(note.path, note.outside ? "" : vault.site.root) as folder (folder.path)}
          <span title={folder.path}>{folder.label}</span><span class="sep">/</span>
        {/each}
      </nav>
      {#if note.outside}
        <p class="banner outside">
          Outside <em>{vault.site.title}</em>: <a href={allNotesHref}>open in All notes</a>
        </p>
      {/if}
      {#if gone}
        <p class="banner">This note was deleted or moved. What you see is its last version.</p>
      {/if}
      {#if properties.length > 0}
        <dl class="properties">
          {#each properties as [key, value] (key)}
            <dt><a href={href({ view: "properties", vault: vaultId, key })}>{key}</a></dt>
            <dd>{show(value)}</dd>
          {/each}
        </dl>
      {/if}
      <!-- Rendered and sanitized by the daemon's renderer; the CSP allows no inline script. -->
      <article class="prose" bind:this={article}>{@html note.html}</article>
      {#if note.diagnostics.length > 0}
        <details class="diagnostics">
          <summary>{note.diagnostics.length} rendering notice{note.diagnostics.length === 1 ? "" : "s"}</summary>
          <ul>
            {#each note.diagnostics as diagnostic, index (index)}
              <li><code>{diagnostic.kind}</code> {diagnostic.message}</li>
            {/each}
          </ul>
        </details>
      {/if}
      <p class="facts muted">
        {note.info.word_count} words · {note.info.backlink_count} backlinks ·
        <span title={note.content_hash}>{note.path}</span>
      </p>
    </div>
    <aside class="side">
      {#if headings.length > 1}
        <section>
          <h2>Outline</h2>
          <ul class="outline">
            {#each headings as section (section.id)}
              <li style:padding-left="{Math.max(0, section.level - 1) * 10}px">
                <button type="button" onclick={() => scrollTo(section.heading ?? "")}>{section.heading}</button>
              </li>
            {/each}
          </ul>
        </section>
      {/if}
      {#if local && local.nodes.length > 1}
        <section>
          <h2>Local graph <a class="more" href={href({ view: "graph", vault: vaultId })}>all</a></h2>
          <GraphCanvas
            data={local}
            current={note.path}
            height={200}
            onopen={(target) => go({ view: "note", vault: vaultId, path: target })}
          />
        </section>
      {/if}
      <section>
        <h2>Backlinks <span class="count">{backlinks.length}</span></h2>
        {#if backlinks.length === 0}
          <p class="muted">No note you can read links here.</p>
        {:else}
          <ul>
            {#each backlinks as link (link.source_path)}
              <li><a href={href({ view: "note", vault: vaultId, path: link.source_path })}>{noteTitle(link.source_path)}</a></li>
            {/each}
          </ul>
        {/if}
      </section>
      {#if links.length > 0}
        <section>
          <h2>Links <span class="count">{links.length}</span></h2>
          <ul>
            {#each links as link (link.resolved_target_path ?? link.raw_text)}
              <li>
                {#if link.resolved_target_path?.endsWith(".md")}
                  <a href={href({ view: "note", vault: vaultId, path: link.resolved_target_path })}>{noteTitle(link.resolved_target_path)}</a>
                {:else}
                  <span class="muted" title="Unresolved, or not a note you can read">{link.display_text ?? link.raw_text}</span>
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}
      {#if history && history.entries.length > 0}
        <section>
          <h2>History</h2>
          <ul class="history">
            {#each history.entries as entry (entry.commit)}
              <li title={`${entry.commit}\n${entry.committed_at}`}>
                <span class="summary">{entry.summary}</span>
                <span class="muted">{entry.author} · {ago(entry.committed_at)} · <code>{entry.short.slice(0, 7)}</code></span>
              </li>
            {/each}
          </ul>
        </section>
      {/if}
    </aside>
  </div>
  <LinkPreview root={page} {vaultId} />
{/if}

<style>
  .page {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 240px;
    gap: 32px;
    max-width: 1100px;
  }
  @media (max-width: 1000px) {
    .page {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .crumbs {
    color: var(--muted);
    font-size: 0.85rem;
    min-height: 1.2em;
  }
  .sep {
    margin: 0 4px;
  }
  .banner {
    padding: 8px 12px;
    border-radius: 8px;
    background: var(--warn-bg);
    border: 1px solid var(--warn-line);
  }
  .properties {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 4px 16px;
    margin: 12px 0 4px;
    padding: 10px 14px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--card);
    font-size: 0.9rem;
  }
  .properties dt a {
    color: var(--muted);
    text-decoration: none;
  }
  .properties dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .side {
    font-size: 0.9rem;
    position: sticky;
    top: 16px;
    align-self: start;
    max-height: calc(100vh - 100px);
    overflow: auto;
  }
  .side h2 {
    font-size: 0.75rem;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--muted);
    margin: 18px 0 6px;
  }
  .side ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .side li {
    padding: 2px 0;
  }
  .outline button {
    background: none;
    border: 0;
    padding: 0;
    font: inherit;
    color: var(--fg);
    cursor: pointer;
    text-align: left;
  }
  .outline button:hover {
    color: var(--accent);
  }
  .count {
    font-weight: normal;
  }
  .more {
    float: right;
    text-transform: none;
    letter-spacing: 0;
    font-weight: normal;
  }
  .history li {
    display: flex;
    flex-direction: column;
    padding: 4px 0;
  }
  .history .muted {
    font-size: 0.8rem;
  }
  .facts {
    font-size: 0.8rem;
    margin-top: 32px;
  }
  .diagnostics {
    font-size: 0.85rem;
    color: var(--muted);
  }
  .notice {
    max-width: 640px;
  }
  .muted {
    color: var(--muted);
  }
</style>
