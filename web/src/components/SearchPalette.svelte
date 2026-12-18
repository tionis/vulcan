<script lang="ts" module>
  import type { TitleIndex as Titles } from "../lib/api";

  /**
   * Title indexes by vault, site and reader (`recentKey`), kept across
   * opens and refreshed when older; another reader never sees them.
   */
  const titleCache = new Map<string, { fetched: number; value: Titles }>();
  const TITLES_FRESH_MS = 30_000;
</script>

<script lang="ts">
  // The search palette (docs/specs/wiki-shell.md §6): a combobox over one
  // listbox. Empty, it offers the operators and recent pages; plain words
  // match titles, aliases and headings at once from the title index, with
  // full-text results below; an operator switches to query mode, where the
  // caret's operator value completes. Grouped results show a preview beside
  // them on wide screens; on phones the palette fills the screen.
  import { onMount, tick } from "svelte";
  import {
    api,
    QueryError,
    type NotePreview,
    type SearchCapabilities,
    type SearchNote,
    type SearchOperator,
    type TitleIndex,
  } from "../lib/api";
  import { go } from "../lib/router.svelte";
  import { session, vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";
  import {
    matchTitles,
    recentKey,
    recentPages,
    segments,
    slugifyFragment,
    type RecentPage,
    type TitleMatch,
  } from "../lib/palette";
  import { applyCompletion, completionAt, isQueryMode, prefixLast, type Completion } from "../lib/searchquery";

  let {
    vaultId,
    recentScope,
    onclose,
  }: {
    vaultId: string;
    /** Where recent pages are kept (`recentKey`). */
    recentScope: string;
    /** Closes the palette; `navigated` when it opened a page. */
    onclose: (navigated?: boolean) => void;
  } = $props();

  type Item =
    | { kind: "hint"; operator: SearchOperator }
    | { kind: "recent"; page: RecentPage }
    | { kind: "title"; match: TitleMatch }
    | { kind: "note"; note: SearchNote }
    | { kind: "completion"; value: string; label: string; count: number | null }
    | { kind: "all" };
  interface Group {
    id: string;
    label: string;
    items: Item[];
  }

  /** Operators offered as chips on phones, where typing `[` or `:` is slow. */
  const CHIPS = ["tag:", "path:", "[]", "-", '""', "OR"];

  let input = $state<HTMLInputElement | null>(null);
  let text = $state("");
  let caret = $state(0);
  let active = $state(0);
  let capabilities = $state<SearchCapabilities | null>(null);
  let titles = $state<TitleIndex | null>(null);
  let recent = $state<RecentPage[]>([]);
  let results = $state<{ query: string; notes: SearchNote[]; total: number; capped: boolean } | null>(null);
  let warnings = $state<string[]>([]);
  let failure = $state<QueryError | Error | null>(null);
  let searching = $state(false);
  let completions = $state<{ key: string; items: { value: string; count: number }[] } | null>(null);
  let preview = $state<{ key: string; value: NotePreview | null } | null>(null);
  let wide = $state(false);

  const site = $derived(vault.site.name);
  const query = $derived(text.trim());
  const queryMode = $derived(isQueryMode(text));
  const completion = $derived.by((): Completion | null => {
    const found = completionAt(text, caret);
    // Plain words stay words: operator names are offered once a query starts.
    if (found?.kind === "operator" && (!queryMode || found.prefix.length < 2)) return null;
    return found;
  });
  const completionKey = $derived(
    completion && completion.kind !== "operator"
      ? `${completion.kind}\n${completion.key ?? ""}\n${completion.prefix}`
      : null,
  );
  const completionItems = $derived.by((): Item[] => {
    if (!completion) return [];
    if (completion.kind === "operator") {
      return (capabilities?.operators ?? [])
        .filter((each) => each.insert.endsWith(":") && each.insert.startsWith(completion.prefix) && each.insert !== completion.prefix)
        .map((each) => ({ kind: "completion", value: each.insert, label: `${each.insert} ${each.description}`, count: null }));
    }
    if (completions?.key !== completionKey) return [];
    return completions.items.map((each) => ({ kind: "completion", value: each.value, label: each.value, count: each.count }));
  });

  const groups = $derived.by((): Group[] => {
    if (query === "") {
      const hints = (capabilities?.operators ?? []).filter((each) => each.kind !== "syntax");
      return [
        { id: "hints", label: t("search.hints"), items: hints.map((operator) => ({ kind: "hint", operator })) },
        { id: "recent", label: t("search.recent"), items: recent.map((page) => ({ kind: "recent", page })) },
      ].filter((group) => group.items.length > 0) as Group[];
    }
    const out: Group[] = [];
    if (completionItems.length > 0) out.push({ id: "completions", label: t("search.completions"), items: completionItems });
    if (!queryMode && titles) {
      const matches = matchTitles(titles.entries, query);
      if (matches.length > 0) out.push({ id: "pages", label: t("search.pages"), items: matches.map((match) => ({ kind: "title", match })) });
    }
    if (results && results.query === query && results.notes.length > 0) {
      out.push({ id: "results", label: t("search.results"), items: results.notes.map((note) => ({ kind: "note", note })) });
    }
    out.push({ id: "all", label: t("search.page"), items: [{ kind: "all" }] });
    return out;
  });
  const items = $derived(groups.flatMap((group) => group.items));
  const current = $derived(items[active] ?? null);

  // Keeps the active option in range as the list changes.
  $effect(() => {
    if (active >= items.length) active = Math.max(0, items.length - 1);
  });

  onMount(() => {
    // Only pages the reader can still read in this site.
    const readable = vault.notes ? new Set(vault.notes.map((note) => note.path)) : null;
    recent = recentPages(recentScope).filter((page) => readable === null || readable.has(page.path));
    const media = window.matchMedia("(min-width: 900px)");
    wide = media.matches;
    const changed = () => (wide = media.matches);
    media.addEventListener("change", changed);
    void input?.focus();
    return () => media.removeEventListener("change", changed);
  });

  // Capabilities load per open; the title index is kept across opens and
  // refreshed in the background once it is older than half a minute.
  $effect(() => {
    const scope = site;
    void api.searchCapabilities(vaultId, scope).then((value) => (capabilities = value), () => {});
    const key = recentKey(vaultId, scope, session.me?.subject ?? null);
    const kept = titleCache.get(key);
    if (kept) titles = kept.value;
    if (kept && Date.now() - kept.fetched < TITLES_FRESH_MS) return;
    void api.searchTitles(vaultId, scope).then((value) => {
      titleCache.set(key, { fetched: Date.now(), value });
      if (scope === vault.site.name) titles = value;
    }, () => {});
  });

  // Full-text results follow the text after a short pause.
  $effect(() => {
    const asked = query;
    const scope = site;
    if (asked === "") {
      results = null;
      failure = null;
      warnings = [];
      return;
    }
    const timer = setTimeout(async () => {
      searching = true;
      try {
        // The word being typed matches as a prefix, so results come early.
        const page = await api.search(vaultId, scope, prefixLast(asked), 0, 8);
        if (asked !== query) return;
        results = { query: asked, notes: page.notes, total: page.total, capped: page.capped };
        warnings = page.warnings ?? [];
        failure = null;
      } catch (caught) {
        if (asked !== query) return;
        results = null;
        warnings = [];
        failure = caught instanceof Error ? caught : new Error(String(caught));
      } finally {
        if (asked === query) searching = false;
      }
    }, 150);
    return () => clearTimeout(timer);
  });

  // Completion values come from the server, scoped like every read.
  $effect(() => {
    const key = completionKey;
    const asked = completion;
    if (key === null || asked === null || asked.kind === "operator") return;
    const timer = setTimeout(() => {
      void api.complete(vaultId, site, asked.kind, asked.prefix, asked.key).then(
        (body) => {
          if (key === completionKey) completions = { key, items: body.items.slice(0, 12) };
        },
        () => {},
      );
    }, 80);
    return () => clearTimeout(timer);
  });

  /** The note (and heading) an item opens. */
  function target(item: Item): { path: string; heading: string | null } | null {
    switch (item.kind) {
      case "recent":
        return { path: item.page.path, heading: null };
      case "title":
        return { path: item.match.path, heading: item.match.matched === "heading" ? (item.match.label ?? null) : null };
      case "note": {
        const first = item.note.sections[0];
        const heading = item.note.matched === "title" ? null : (first?.heading_path.at(-1) ?? null);
        return { path: item.note.path, heading };
      }
      default:
        return null;
    }
  }

  // The preview pane shows the active page on wide screens.
  $effect(() => {
    const shown = current ? target(current) : null;
    if (!wide || shown === null) return;
    const key = `${shown.path}#${shown.heading ?? ""}`;
    if (preview?.key === key) return;
    const timer = setTimeout(() => {
      void api.preview(vaultId, site, shown.path, shown.heading ? slugifyFragment(shown.heading) : null).then(
        (value) => (preview = { key, value }),
        () => (preview = { key, value: null }),
      );
    }, 120);
    return () => clearTimeout(timer);
  });
  const previewShown = $derived.by(() => {
    const shown = current ? target(current) : null;
    if (!shown || !preview) return null;
    return preview.key === `${shown.path}#${shown.heading ?? ""}` ? preview.value : null;
  });

  async function setText(next: string, at: number): Promise<void> {
    text = next;
    caret = at;
    active = 0;
    await tick();
    input?.focus();
    input?.setSelectionRange(at, at);
  }

  function insert(operator: string): void {
    const before = text.slice(0, caret);
    const after = text.slice(caret);
    const gap = before === "" || before.endsWith(" ") ? "" : " ";
    let piece = operator;
    let back = 0;
    if (operator === "[]" || operator === '""') back = 1;
    else if (operator === "OR") piece = "OR ";
    const next = `${before}${gap}${piece}${after}`;
    void setText(next, before.length + gap.length + piece.length - back);
  }

  function accept(item: Item & { kind: "completion" }): void {
    if (!completion) return;
    const applied = applyCompletion(text, completion, item.value);
    void setText(applied.query, applied.caret);
  }

  function choose(item: Item): void {
    switch (item.kind) {
      case "hint":
        insert(item.operator.insert);
        return;
      case "completion":
        accept(item);
        return;
      case "all":
        onclose(true);
        go({ view: "search", vault: vaultId, query });
        return;
      default: {
        const opened = target(item);
        if (!opened) return;
        onclose(true);
        go({ view: "note", vault: vaultId, path: opened.path }, false, undefined, opened.heading ? slugifyFragment(opened.heading) : null);
      }
    }
  }

  function keydown(event: KeyboardEvent): void {
    // Keys that commit or move within an input method's composition are its own.
    if (event.isComposing || event.keyCode === 229) return;
    const count = items.length;
    if (event.key === "ArrowDown" && count > 0) {
      event.preventDefault();
      active = (active + 1) % count;
    } else if (event.key === "ArrowUp" && count > 0) {
      event.preventDefault();
      active = (active - 1 + count) % count;
    } else if (event.key === "Enter") {
      event.preventDefault();
      if ((event.metaKey || event.ctrlKey) && query !== "") choose({ kind: "all" });
      else if (current) choose(current);
    } else if (event.key === "Tab" && !event.shiftKey) {
      const chosen = current?.kind === "completion" ? current : completionItems[0];
      if (chosen?.kind === "completion") {
        event.preventDefault();
        accept(chosen);
      } else if (current?.kind === "hint") {
        event.preventDefault();
        insert(current.operator.insert);
      }
    } else if (event.key === "Escape") {
      event.preventDefault();
      onclose();
    }
  }

  function moved(): void {
    caret = input?.selectionStart ?? text.length;
  }

  // The active option stays in view as the arrows move it.
  $effect(() => {
    const id = `palette-option-${active}`;
    void tick().then(() => document.getElementById(id)?.scrollIntoView({ block: "nearest" }));
  });

  const indexOf = (item: Item): number => items.indexOf(item);
  const total = $derived(
    results === null ? "" : results.capped ? t("search.countMore", { count: results.total }) : t("search.count", { count: results.total }),
  );
</script>

{#snippet marked(value: string, ranges: [number, number][])}
  {#each segments(value, ranges) as part, index (index)}{#if part.mark}<mark>{part.text}</mark>{:else}{part.text}{/if}{/each}
{/snippet}

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" onclick={() => onclose()}></div>
<div class="palette" class:wide role="dialog" aria-modal="true" aria-label={t("search.label")}>
  <div class="bar">
    <input
      bind:this={input}
      type="text"
      role="combobox"
      aria-expanded={items.length > 0}
      aria-controls="palette-listbox"
      aria-autocomplete="list"
      aria-activedescendant={items.length > 0 ? `palette-option-${active}` : undefined}
      aria-describedby="palette-keys"
      aria-label={t("search.input")}
      placeholder={t("search.input")}
      autocomplete="off"
      spellcheck="false"
      bind:value={text}
      oninput={() => {
        active = 0;
        moved();
      }}
      onkeydown={keydown}
      onkeyup={moved}
      onclick={moved}
    />
    <button type="button" class="close" onclick={() => onclose()}>Esc<span class="sr-only"> ({t("search.close")})</span></button>
  </div>
  <div class="chips" role="toolbar" aria-label={t("search.hints")}>
    {#each CHIPS as chip (chip)}
      <button type="button" tabindex="-1" onclick={() => insert(chip)}>{chip}</button>
    {/each}
  </div>
  {#if failure}
    <div class="problem" role="alert">
      <p>{failure instanceof QueryError ? t("search.error", { message: failure.message }) : failure.message}</p>
      {#if failure instanceof QueryError && failure.suggestions.length > 0}
        <p class="muted">{t("search.try")}</p>
        <ul>
          {#each failure.suggestions as suggestion (suggestion)}<li>{suggestion}</li>{/each}
        </ul>
      {/if}
    </div>
  {/if}
  {#each warnings as warning (warning)}
    <p class="warning muted">{warning}</p>
  {/each}
  <div class="body">
    <div id="palette-listbox" class="list" role="listbox" aria-label={t("search.label")}>
      {#each groups as group (group.id)}
        <div role="group" aria-label={group.label} class="group">
          <div class="heading" aria-hidden="true">
            {group.label}{#if group.id === "results" && total}<span class="muted"> · {total}</span>{/if}
          </div>
          {#each group.items as item (item)}
            {@const index = indexOf(item)}
            <div
              id="palette-option-{index}"
              role="option"
              tabindex="-1"
              aria-selected={index === active}
              class="option {item.kind}"
              onmousedown={(event) => event.preventDefault()}
              onclick={() => choose(item)}
              onkeydown={() => {}}
              onmousemove={() => (active = index)}
            >
              {#if item.kind === "hint"}
                <code>{item.operator.insert}</code>
                <span class="muted">{item.operator.description}</span>
                <span class="example muted">{item.operator.example}</span>
              {:else if item.kind === "recent"}
                <span class="title">{item.page.title}</span>
                <span class="path muted">{item.page.path}</span>
              {:else if item.kind === "title"}
                {#if item.match.matched === "title"}
                  <span class="title">{@render marked(item.match.title, [item.match.highlight])}</span>
                {:else}
                  <span class="title">{item.match.title}</span>
                  <span class="muted">
                    {item.match.matched === "alias" ? "alias" : "#"}
                    {@render marked(item.match.label ?? "", [item.match.highlight])}
                  </span>
                {/if}
                <span class="path muted">{item.match.path}</span>
              {:else if item.kind === "note"}
                <span class="title">{item.note.title}</span>
                <span class="path muted">{item.note.path}</span>
                {#each item.note.sections as section, at (at)}
                  <span class="section">
                    {#if section.heading_path.length > 0}<span class="crumb muted">{section.heading_path.join(" › ")}</span>{/if}
                    <span class="snippet">{@render marked(section.snippet, section.highlights)}</span>
                  </span>
                {/each}
                {#if item.note.more_sections > 0}
                  <span class="muted more">
                    {item.note.more_sections === 1 ? t("search.moreOne") : t("search.more", { count: item.note.more_sections })}
                  </span>
                {/if}
              {:else if item.kind === "completion"}
                <code>{item.label}</code>
                {#if item.count !== null}<span class="muted">{item.count}</span>{/if}
              {:else}
                <span>{t("search.allResults", { query })}</span>
              {/if}
            </div>
          {/each}
        </div>
      {/each}
      {#if query !== "" && results?.query === query && results.notes.length === 0 && !failure && !searching}
        <p class="muted empty">{t("search.nothing", { query })}</p>
      {/if}
    </div>
    {#if wide}
      <aside class="preview" aria-label={t("search.preview")}>
        {#if previewShown}
          <!-- The server renders previews with the reader's permissions and sanitises them. -->
          <div class="rendered">{@html previewShown.html}</div>
        {/if}
      </aside>
    {/if}
  </div>
  <p id="palette-keys" class="keys muted">{t("search.keys")}</p>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    background: rgb(0 0 0 / 35%);
    z-index: 40;
  }
  .palette {
    position: fixed;
    z-index: 41;
    top: 8vh;
    left: 50%;
    transform: translateX(-50%);
    width: min(640px, calc(100vw - 24px));
    max-height: 80vh;
    display: flex;
    flex-direction: column;
    background: var(--bg-raised);
    color: var(--fg);
    border: 1px solid var(--line);
    border-radius: 10px;
    box-shadow: 0 12px 40px rgb(0 0 0 / 25%);
    overflow: hidden;
  }
  .palette.wide {
    width: min(1040px, calc(100vw - 48px));
  }
  .bar {
    display: flex;
    gap: 8px;
    padding: 10px;
    border-bottom: 1px solid var(--line);
  }
  .bar input {
    flex: 1;
    min-width: 0;
    padding: 8px 10px;
    font: inherit;
    font-size: 1.05rem;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg);
    color: var(--fg);
  }
  .close {
    font-size: 0.8rem;
  }
  .chips {
    display: none;
    gap: 6px;
    padding: 6px 10px;
    overflow-x: auto;
    border-bottom: 1px solid var(--line);
  }
  .chips button {
    font-family: var(--mono, monospace);
    padding: 4px 10px;
    border-radius: 999px;
    min-height: 32px;
  }
  .body {
    display: flex;
    min-height: 0;
    flex: 1;
  }
  .list {
    flex: 1;
    overflow-y: auto;
    padding: 4px 0;
    min-width: 0;
  }
  .heading {
    padding: 8px 12px 4px;
    font-size: 0.75rem;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--muted);
  }
  .option {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px 10px;
    padding: 6px 12px;
    cursor: pointer;
  }
  .option[aria-selected="true"] {
    background: var(--selected);
    outline: 2px solid var(--focus);
    outline-offset: -2px;
  }
  .option.note,
  .option.recent,
  .option.title {
    flex-direction: column;
    align-items: stretch;
  }
  .title {
    font-weight: 600;
  }
  .path,
  .crumb,
  .example,
  .more {
    font-size: 0.8rem;
  }
  .section {
    display: flex;
    flex-direction: column;
  }
  .snippet {
    font-size: 0.9rem;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  mark {
    background: var(--mark);
    color: var(--fg);
    border-radius: 2px;
  }
  .preview {
    width: 45%;
    border-left: 1px solid var(--line);
    overflow-y: auto;
    padding: 0 16px;
    font-size: 0.9rem;
  }
  .problem {
    padding: 8px 12px;
    border-bottom: 1px solid var(--line);
    color: var(--danger);
  }
  .problem p,
  .problem ul,
  .warning {
    margin: 2px 0;
  }
  .problem ul {
    color: var(--fg);
  }
  .warning {
    padding: 4px 12px;
  }
  .muted {
    color: var(--muted);
  }
  .empty {
    padding: 8px 12px;
  }
  .keys {
    margin: 0;
    padding: 6px 12px;
    font-size: 0.75rem;
    border-top: 1px solid var(--line);
  }
  @media (max-width: 640px) {
    .palette {
      inset: 0;
      top: 0;
      left: 0;
      transform: none;
      width: 100vw;
      max-height: none;
      height: 100dvh;
      border-radius: 0;
      border: 0;
    }
    .chips {
      display: flex;
    }
    .keys {
      display: none;
    }
    .option {
      min-height: 44px;
    }
  }
</style>
