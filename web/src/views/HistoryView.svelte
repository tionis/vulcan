<script lang="ts">
  // One note's history (roadmap 14.3, docs/specs/web-app.md §8): its
  // uncommitted changes, the timeline of commits that changed it (followed
  // across renames), side-by-side diffs between any two versions or a
  // version and the file now, and restoring a version through the
  // note-write workflow, previewed first. The reader's profile decides: a
  // note they may not read shows as missing, and a commit that also
  // changed files they cannot see shows without its message.
  import { onMount } from "svelte";
  import {
    api,
    ApiError,
    type DiffSide,
    type HistoryEntry,
    type NoteHistory,
    type NoteView,
    type PendingNote,
    type RestoreAnswer,
  } from "../lib/api";
  import { href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { formatDate, t } from "../lib/strings";
  import { ago } from "../lib/time";
  import DiffTable from "../components/DiffTable.svelte";
  import NotFound from "../components/NotFound.svelte";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let note = $state<NoteView | null>(null);
  let missing = $state(false);
  let loadError = $state<string | null>(null);

  let entries = $state<HistoryEntry[]>([]);
  let next = $state<number | null>(null);
  let unavailable = $state<string | null>(null);
  let loadingMore = $state(false);
  let pending = $state<PendingNote | null>(null);

  interface Shown {
    before: string;
    after: string;
    beforeLabel: string;
    afterLabel: string;
  }
  let fromCommit = $state("");
  let toCommit = $state("");
  let shown = $state<Shown | null>(null);
  let comparing = $state(false);
  let diffError = $state<string | null>(null);

  let restoring = $state<HistoryEntry | null>(null);
  let restorePreview = $state<RestoreAnswer | null>(null);
  let restoreError = $state<string | null>(null);
  let restoreBusy = $state(false);
  let restored = $state<string | null>(null);

  const message = (caught: unknown): string => (caught instanceof Error ? caught.message : String(caught));
  const when = (entry: HistoryEntry): string => formatDate(entry.committed_at);
  const label = (side: DiffSide): string =>
    side.commit === null ? t("history.current") : `${side.short.slice(0, 7)} · ${formatDate(side.committed_at)}`;
  const optionText = (entry: HistoryEntry): string =>
    `${entry.short.slice(0, 7)} · ${formatDate(entry.committed_at)}${entry.summary ? ` · ${entry.summary}` : ""}`;

  async function loadHistory(): Promise<void> {
    const loaded: NoteHistory = await api.history(vaultId, path);
    entries = loaded.entries;
    next = loaded.next ?? null;
    unavailable = loaded.unavailable;
    if (fromCommit === "" && entries[0]) fromCommit = entries[0].commit;
    pending = loaded.pending ? await api.pendingNote(vaultId, path) : null;
  }

  onMount(() => {
    api.note(vaultId, vault.site.name, path).then(
      (loaded) => {
        note = loaded;
        loadHistory().catch((caught: unknown) => {
          loadError = t("history.failed", { message: message(caught) });
        });
      },
      (caught: unknown) => {
        if (caught instanceof ApiError && caught.status === 404) missing = true;
        else loadError = message(caught);
      },
    );
  });

  async function older(): Promise<void> {
    if (next === null || loadingMore) return;
    loadingMore = true;
    try {
      const page = await api.history(vaultId, path, next);
      entries = [...entries, ...page.entries];
      next = page.next ?? null;
    } catch (caught) {
      loadError = t("history.failed", { message: message(caught) });
    } finally {
      loadingMore = false;
    }
  }

  async function compare(event?: SubmitEvent): Promise<void> {
    event?.preventDefault();
    if (fromCommit === "" || comparing) return;
    comparing = true;
    diffError = null;
    try {
      const sides = await api.diff(vaultId, path, fromCommit, toCommit || null);
      shown = {
        before: sides.from.content ?? "",
        after: sides.to.content ?? "",
        beforeLabel: label(sides.from),
        afterLabel: label(sides.to),
      };
    } catch (caught) {
      diffError = t("history.diffFailed", { message: message(caught) });
    } finally {
      comparing = false;
    }
  }

  /** What `entry`'s commit changed: the version before it against it. */
  async function changesOf(index: number): Promise<void> {
    const entry = entries[index];
    if (!entry) return;
    diffError = null;
    try {
      let previous: HistoryEntry | null = entries[index + 1] ?? null;
      if (previous === null && next !== null) {
        previous = (await api.history(vaultId, path, index + 1, 1)).entries[0] ?? null;
      }
      toCommit = entry.commit;
      if (previous === null) {
        // The note's first commit: everything in it is new.
        const { version } = await api.version(vaultId, path, entry.commit);
        fromCommit = entry.commit;
        shown = { before: "", after: version.content ?? "", beforeLabel: "—", afterLabel: label(version) };
        return;
      }
      fromCommit = previous.commit;
      await compare();
    } catch (caught) {
      diffError = t("history.diffFailed", { message: message(caught) });
    }
    document.getElementById("compare-title")?.scrollIntoView({ block: "start" });
  }

  async function previewRestore(entry: HistoryEntry): Promise<void> {
    restoring = entry;
    restorePreview = null;
    restoreError = null;
    restored = null;
    try {
      restorePreview = await api.restoreNote(vaultId, { path, commit: entry.commit, dry_run: true });
    } catch (caught) {
      restoreError = t("history.restoreFailed", { message: message(caught) });
    }
  }

  async function applyRestore(): Promise<void> {
    if (restoring === null || restorePreview === null || restoreBusy) return;
    const entry = restoring;
    restoreBusy = true;
    restoreError = null;
    try {
      await api.restoreNote(vaultId, {
        path,
        commit: entry.commit,
        ...(restorePreview.content_hash ? { expected_hash: restorePreview.content_hash } : {}),
      });
      restoring = null;
      restorePreview = null;
      restored = t("history.restored", { when: when(entry) });
      await loadHistory();
    } catch (caught) {
      restoreError = t("history.restoreFailed", { message: message(caught) });
    } finally {
      restoreBusy = false;
    }
  }

  function cancelRestore(): void {
    restoring = null;
    restorePreview = null;
    restoreError = null;
  }
</script>

{#if missing}
  <NotFound {vaultId} title={t("note.notFound")} text={t("note.notFoundText", { path })} />
{:else if loadError && !note}
  <div class="notice">
    <h1 tabindex="-1">{t("note.failed")}</h1>
    <p class="error">{loadError}</p>
  </div>
{:else if !note}
  <p class="muted">{t("app.loading")}</p>
{:else}
  <div class="history-page">
    <h1 tabindex="-1">{t("history.title", { title: note.title })}</h1>
    <p>
      <a href={href({ view: "note", vault: vaultId, path })}>{t("manage.back")}</a> · <code>{path}</code> ·
      <a href={href({ view: "changes", vault: vaultId })}>{t("history.allChanges")}</a>
    </p>
    {#if loadError}
      <p class="error" role="alert">{loadError}</p>
    {/if}
    {#if restored}
      <p class="ok" role="status">{restored}</p>
    {/if}

    {#if unavailable}
      <p class="muted">
        {unavailable === "git_not_permitted" ? t("history.unavailableGit") : t("history.unavailableRepo")}
      </p>
    {:else}
      <section aria-labelledby="pending-title">
        <h2 id="pending-title">{t("history.pending")}</h2>
        {#if pending}
          <DiffTable
            before={pending.from?.content ?? ""}
            after={pending.to.content ?? ""}
            beforeLabel={pending.from ? label(pending.from) : "—"}
            afterLabel={t("history.current")}
            caption={t("history.pending")}
          />
        {:else}
          <p class="muted">{t("history.pendingNone")}</p>
        {/if}
      </section>

      <section aria-labelledby="timeline-title">
        <h2 id="timeline-title">{t("history.timeline")}</h2>
        {#if entries.length === 0}
          <p class="muted">{t("history.empty")}</p>
        {:else}
          <ol class="timeline">
            {#each entries as entry, index (entry.commit)}
              <li>
                <div class="entry">
                  <div>
                    {#if entry.summary !== null}
                      <span class="summary">{entry.summary}</span>
                    {:else}
                      <span class="summary muted">{t("history.redacted")}</span>
                    {/if}
                    <span class="muted">
                      {entry.author} · <time datetime={entry.committed_at} title={entry.committed_at}>{ago(entry.committed_at)}</time>
                      · <code title={entry.commit}>{entry.short.slice(0, 7)}</code>
                      {#if entry.path && entry.path !== path}· {t("history.renamed", { path: entry.path })}{/if}
                      {#if entry.deleted}· {t("history.deletedHere")}{/if}
                    </span>
                    {#if entry.files && entry.files.filter((file) => file !== entry.path).length > 0}
                      <span class="muted also">
                        {t("history.alsoChanged", { files: entry.files.filter((file) => file !== entry.path).join(", ") })}
                      </span>
                    {/if}
                  </div>
                  <div class="actions">
                    <button type="button" onclick={() => changesOf(index)}>{t("history.changes")}</button>
                    {#if !entry.deleted}
                      <button type="button" onclick={() => previewRestore(entry)}>{t("history.restore")}</button>
                    {/if}
                  </div>
                </div>
                {#if restoring?.commit === entry.commit}
                  <div class="preview" role="group" aria-label={t("history.restoreTitle", { when: when(entry) })}>
                    {#if restorePreview}
                      <p>{restorePreview.would_change ? t("history.restoreWill") : t("history.restoreSame")}</p>
                      <button
                        type="button"
                        class="button primary"
                        onclick={applyRestore}
                        disabled={restoreBusy || !restorePreview.would_change}
                      >
                        {restoreBusy ? t("history.restoring") : t("history.restoreApply")}
                      </button>
                    {/if}
                    <button type="button" onclick={cancelRestore}>{t("history.cancel")}</button>
                    {#if restoreError}
                      <p class="error" role="alert">{restoreError}</p>
                    {/if}
                  </div>
                {/if}
              </li>
            {/each}
          </ol>
          {#if next !== null}
            <button type="button" onclick={older} disabled={loadingMore}>{t("history.older")}</button>
          {/if}
        {/if}
      </section>

      {#if entries.length > 0}
        <section aria-labelledby="compare-title">
          <h2 id="compare-title">{t("history.compare")}</h2>
          <form class="compare" onsubmit={compare}>
            <label>
              <span>{t("history.from")}</span>
              <select name="from" bind:value={fromCommit}>
                {#each entries as entry (entry.commit)}
                  <option value={entry.commit}>{optionText(entry)}</option>
                {/each}
              </select>
            </label>
            <label>
              <span>{t("history.to")}</span>
              <select name="to" bind:value={toCommit}>
                <option value="">{t("history.current")}</option>
                {#each entries as entry (entry.commit)}
                  <option value={entry.commit}>{optionText(entry)}</option>
                {/each}
              </select>
            </label>
            <div>
              <button type="submit" class="button" disabled={comparing}>
                {comparing ? t("history.loading") : t("history.show")}
              </button>
            </div>
          </form>
          {#if diffError}
            <p class="error" role="alert">{diffError}</p>
          {/if}
          {#if shown}
            <DiffTable
              before={shown.before}
              after={shown.after}
              beforeLabel={shown.beforeLabel}
              afterLabel={shown.afterLabel}
              caption={t("history.compare")}
            />
          {/if}
        </section>
      {/if}
    {/if}
  </div>
{/if}

<style>
  .history-page {
    max-width: 1100px;
  }
  section {
    margin-top: 32px;
  }
  .timeline {
    list-style: none;
    padding: 0;
    margin: 0 0 12px;
  }
  .timeline li {
    padding: 8px 0;
    border-bottom: 1px solid var(--line);
  }
  .entry {
    display: flex;
    gap: 12px;
    justify-content: space-between;
    align-items: flex-start;
  }
  .entry > div:first-child {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .summary {
    font-weight: 600;
  }
  .also {
    font-size: 0.85rem;
    overflow-wrap: anywhere;
  }
  .actions {
    display: flex;
    gap: 6px;
    flex-shrink: 0;
  }
  .preview {
    margin-top: 8px;
    padding: 12px 16px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
  }
  .preview p {
    margin-top: 0;
  }
  .compare {
    display: flex;
    flex-wrap: wrap;
    gap: 12px;
    align-items: flex-end;
    margin-bottom: 16px;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  label span {
    font-weight: 600;
    font-size: 0.9rem;
  }
  select {
    font: inherit;
    max-width: 28rem;
    padding: 4px 6px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
  }
  .primary {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
  }
  .ok {
    color: var(--ok);
  }
  button:disabled {
    opacity: 0.6;
    cursor: default;
  }
</style>
