<script lang="ts">
  import { untrack } from "svelte";
  import { api, ApiError, type NoteHistory, type NoteView } from "../lib/api";
  import { ago } from "../lib/time";
  import type { GraphData } from "../lib/graph";
  import { touches } from "../lib/live";
  import { go, href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { noteTitle } from "../lib/tree";
  import { ALL_SITE } from "../lib/sites";
  import { settle } from "../lib/navigation";
  import { t } from "../lib/strings";
  import LinkPreview from "../components/LinkPreview.svelte";
  import GraphCanvas from "../components/GraphCanvas.svelte";
  import Article from "../components/Article.svelte";
  import Breadcrumbs from "../components/Breadcrumbs.svelte";
  import NotFound from "../components/NotFound.svelte";
  import Outline from "../components/Outline.svelte";
  import TitleBlock from "../components/TitleBlock.svelte";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let note = $state<NoteView | null>(null);
  let error = $state<{ status: number; message: string } | null>(null);
  let gone = $state(false);
  let article = $state<HTMLElement | null>(null);
  let heading = $state<HTMLElement | null>(null);
  let failedHeading = $state<HTMLElement | null>(null);
  let hiddenTitle = $state<string | null>(null);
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
  const titles = $derived(new Map((vault.notes ?? []).map((each) => [each.path, each.title])));
  const titleOf = (target: string): string => titles.get(target) ?? noteTitle(target);
  const outline = $derived((note?.headings ?? []).filter((heading) => heading.id !== hiddenTitle));
  const siteTitle = $derived(vault.site.name === ALL_SITE ? vaultId : vault.site.title);

  // A failed load settles too: focus, scroll and title move to the notice.
  $effect(() => {
    if (error && error.status !== 404 && failedHeading) {
      const target = failedHeading;
      untrack(() => settle(target, t("note.failed"), siteTitle));
    }
  });

  function ready(root: HTMLElement, hidden: string | null): void {
    article = root;
    hiddenTitle = hidden;
    if (note) settle(heading, note.title, siteTitle);
  }
</script>

{#if error}
  {#if error.status === 404}
    <NotFound {vaultId} title={t("note.notFound")} text={t("note.notFoundText", { path })} />
  {:else}
    <div class="notice">
      <h1 tabindex="-1" bind:this={failedHeading}>{t("note.failed")}</h1>
      <p>{error.message}</p>
    </div>
  {/if}
{:else if !note}
  <p class="muted loading">{t("app.loading")}</p>
{:else}
  <div class="note-frame" bind:this={page}>
    <div class="article-column">
      <Breadcrumbs {vaultId} path={note.path} root={note.outside ? "" : vault.site.root} />
      {#if note.outside}
        <p class="banner outside">
          {t("note.outside", { site: vault.site.title })} <a href={allNotesHref}>{t("note.openAll")}</a>
        </p>
      {/if}
      {#if gone}
        <p class="banner">{t("note.gone")}</p>
      {/if}
      <TitleBlock
        {vaultId}
        title={note.title}
        frontmatter={note.frontmatter}
        updated={history?.entries[0]?.committed_at ?? null}
        bind:heading
      />
      {#if note.drawing_href}
        <p class="drawing"><a href={note.drawing_href}>{t("drawing.view")}</a></p>
      {/if}
      <Article html={note.html} title={note.title} h1IsTitle={note.h1_is_title} onready={ready} />
      {#if note.diagnostics.length > 0}
        <details class="diagnostics">
          <summary>
            {note.diagnostics.length === 1
              ? t("note.notice")
              : t("note.notices", { count: note.diagnostics.length })}
          </summary>
          <ul>
            {#each note.diagnostics as diagnostic, index (index)}
              <li><code>{diagnostic.kind}</code> {diagnostic.message}</li>
            {/each}
          </ul>
        </details>
      {/if}
      <p class="facts muted">
        {t("note.words", { count: note.info.word_count })} ·
        <span title={note.content_hash}>{note.path}</span> ·
        <a href={href({ view: "edit", vault: vaultId, path: note.path })}>{t("note.edit")}</a> ·
        <a href={href({ view: "history", vault: vaultId, path: note.path })}>{t("note.history")}</a> ·
        <a href={href({ view: "manage", vault: vaultId, path: note.path })}>{t("note.manage")}</a>
      </p>
    </div>
    <aside class="side" aria-label={t("side.label")}>
      <Outline headings={outline} root={article} />
      <section>
        <h2>{t("side.backlinks")} <span class="count">{backlinks.length}</span></h2>
        {#if backlinks.length === 0}
          <p class="muted">{t("side.noBacklinks")}</p>
        {:else}
          <ul>
            {#each backlinks as link (link.source_path)}
              <li><a href={href({ view: "note", vault: vaultId, path: link.source_path })}>{titleOf(link.source_path)}</a></li>
            {/each}
          </ul>
        {/if}
      </section>
      {#if links.length > 0}
        <section>
          <h2>{t("side.links")} <span class="count">{links.length}</span></h2>
          <ul>
            {#each links as link (link.resolved_target_path ?? link.raw_text)}
              <li>
                {#if link.resolved_target_path?.endsWith(".md")}
                  <a href={href({ view: "note", vault: vaultId, path: link.resolved_target_path })}>{titleOf(link.resolved_target_path)}</a>
                {:else}
                  <span class="unresolved" title={t("side.unresolved")}>{link.display_text ?? link.raw_text}</span>
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}
      {#if local && local.nodes.length > 1}
        <section>
          <h2>{t("side.graph")} <a class="more" href={href({ view: "graph", vault: vaultId })}>{t("side.graphAll")}</a></h2>
          <GraphCanvas
            data={local}
            current={note.path}
            height={200}
            onopen={(target) => go({ view: "note", vault: vaultId, path: target })}
          />
        </section>
      {/if}
      {#if history && history.entries.length > 0}
        <section>
          <h2>
            {t("side.history")}
            <a class="more" href={href({ view: "history", vault: vaultId, path: note.path })}>{t("side.historyAll")}</a>
          </h2>
          {#if history.pending}
            <p class="muted">{t("side.pending")}</p>
          {/if}
          <ul class="history">
            {#each history.entries as entry (entry.commit)}
              <li title={`${entry.commit}\n${entry.committed_at}`}>
                <span class="summary">{entry.summary ?? t("history.redacted")}</span>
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
  /* The note frame: article and side column side by side from 1200 px,
     the side column under the article below that. */
  .note-frame {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 32px;
  }
  @media (min-width: 1200px) {
    .note-frame {
      grid-template-columns: minmax(0, 1fr) 248px;
      gap: 48px;
    }
    .side {
      position: sticky;
      top: calc(var(--header-height) + 16px);
      align-self: start;
      max-height: calc(100vh - var(--header-height) - 32px);
      overflow: auto;
      overscroll-behavior: contain;
    }
  }
  @media (max-width: 1199px) {
    .side {
      max-width: var(--measure);
      padding-top: 16px;
      border-top: 1px solid var(--line);
    }
  }
  .banner {
    max-width: var(--measure);
    padding: 8px 12px;
    border-radius: var(--radius);
    background: var(--warn-bg);
    border: 1px solid var(--warn-line);
  }
  .drawing {
    max-width: var(--measure);
    font-weight: 600;
  }
  .side {
    font-size: 0.875rem;
  }
  .side :global(h2) {
    font-size: 0.75rem;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 20px 0 8px;
  }
  .side > :global(:first-child h2),
  .side > section:first-child h2 {
    margin-top: 0;
  }
  .side ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .side li {
    padding: 2px 0;
  }
  .side a {
    text-decoration: none;
  }
  .side a:hover {
    text-decoration: underline;
  }
  .unresolved {
    color: var(--unresolved);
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
    margin-top: 40px;
  }
  .diagnostics {
    font-size: 0.85rem;
    color: var(--muted);
    max-width: var(--measure);
  }
  .notice {
    max-width: 640px;
  }
</style>
