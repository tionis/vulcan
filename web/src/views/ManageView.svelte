<script lang="ts">
  // Moving, renaming and deleting one note (roadmap 14.2,
  // docs/specs/web-app.md §8). Each change is previewed first with the
  // server's dry run: the links a move rewrites, the links a delete
  // leaves broken. The reader's profile decides; a note they may not read
  // shows as missing.
  import { onMount } from "svelte";
  import { api, ApiError, type DeleteAnswer, type MoveAnswer, type NoteView } from "../lib/api";
  import { go, href } from "../lib/router.svelte";
  import { notesChanged, vault } from "../lib/store.svelte";
  import { destinationPath } from "../lib/manage";
  import { t } from "../lib/strings";
  import NotFound from "../components/NotFound.svelte";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let note = $state<NoteView | null>(null);
  let missing = $state(false);
  let loadError = $state<string | null>(null);

  let destination = $state("");
  let movePreview = $state<MoveAnswer | null>(null);
  let moveError = $state<string | null>(null);
  let moving = $state(false);

  let deletePreview = $state<DeleteAnswer | null>(null);
  let deleteError = $state<string | null>(null);
  let deleting = $state(false);

  const message = (caught: unknown): string => (caught instanceof Error ? caught.message : String(caught));

  onMount(() => {
    destination = path;
    api.note(vaultId, vault.site.name, path).then(
      (loaded) => {
        note = loaded;
        void previewDelete();
      },
      (caught: unknown) => {
        if (caught instanceof ApiError && caught.status === 404) missing = true;
        else loadError = message(caught);
      },
    );
  });

  const target = $derived(destinationPath(destination));
  // A preview stands for the destination it was made for only.
  const previewed = $derived(movePreview !== null && movePreview.destination_path === target);

  async function previewMove(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (target === null || moving) return;
    moving = true;
    moveError = null;
    movePreview = null;
    try {
      movePreview = await api.moveNote(vaultId, { path, destination: target, dry_run: true });
    } catch (caught) {
      moveError = t("manage.moveFailed", { message: message(caught) });
    } finally {
      moving = false;
    }
  }

  async function applyMove(): Promise<void> {
    if (!previewed || target === null || moving) return;
    moving = true;
    moveError = null;
    try {
      const moved = await api.moveNote(vaultId, { path, destination: target });
      notesChanged();
      go({ view: "note", vault: vaultId, path: moved.destination_path });
    } catch (caught) {
      moveError = t("manage.moveFailed", { message: message(caught) });
      moving = false;
    }
  }

  async function previewDelete(): Promise<void> {
    deleteError = null;
    try {
      deletePreview = await api.deleteNote(vaultId, { path, dry_run: true });
    } catch (caught) {
      deleteError = t("manage.deleteFailed", { message: message(caught) });
    }
  }

  async function applyDelete(): Promise<void> {
    if (deletePreview === null || deleting) return;
    deleting = true;
    deleteError = null;
    try {
      await api.deleteNote(vaultId, {
        path,
        ...(note ? { expected_hash: note.content_hash } : {}),
      });
      notesChanged();
      go({ view: "home", vault: vaultId });
    } catch (caught) {
      deleteError = t("manage.deleteFailed", { message: message(caught) });
      deleting = false;
    }
  }

  const rewriteText = (count: number): string =>
    count === 1 ? t("manage.rewritesOne") : t("manage.rewrites", { count });
  const breakText = (count: number): string =>
    count === 0
      ? t("manage.breaksNone")
      : count === 1
        ? t("manage.breaksOne")
        : t("manage.breaks", { count });
</script>

{#if missing}
  <NotFound {vaultId} title={t("note.notFound")} text={t("note.notFoundText", { path })} />
{:else if loadError}
  <div class="notice">
    <h1 tabindex="-1">{t("note.failed")}</h1>
    <p class="error">{loadError}</p>
  </div>
{:else if !note}
  <p class="muted">{t("app.loading")}</p>
{:else}
  <div class="manage-page">
    <h1 tabindex="-1">{t("manage.title", { title: note.title })}</h1>
    <p><a href={href({ view: "note", vault: vaultId, path })}>{t("manage.back")}</a> · <code>{path}</code></p>

    <section aria-labelledby="move-title">
      <h2 id="move-title">{t("manage.move")}</h2>
      <form class="stack" onsubmit={previewMove}>
        <label>
          <span>{t("manage.destination")}</span>
          <input name="destination" bind:value={destination} required autocomplete="off" />
        </label>
        <div>
          <button type="submit" class="button" disabled={target === null || target === path || moving}>
            {moving && !previewed ? t("manage.previewing") : t("manage.preview")}
          </button>
        </div>
      </form>
      {#if movePreview && previewed}
        <div class="preview" role="status">
          {#if movePreview.rewritten_files.length === 0}
            <p>{t("manage.noRewrites")}</p>
          {:else}
            <p>{rewriteText(movePreview.rewritten_files.length)}</p>
            <ul class="changes">
              {#each movePreview.rewritten_files as file (file.path)}
                <li>
                  <code>{file.path}</code>
                  <ul>
                    {#each file.changes as change, index (index)}
                      <li><del>{change.before}</del> → <ins>{change.after}</ins></li>
                    {/each}
                  </ul>
                </li>
              {/each}
            </ul>
          {/if}
          <button type="button" class="button primary" onclick={applyMove} disabled={moving}>
            {moving ? t("manage.moving") : t("manage.apply", { path: movePreview.destination_path })}
          </button>
        </div>
      {/if}
      {#if moveError}
        <p class="error" role="alert">{moveError}</p>
      {/if}
    </section>

    <section aria-labelledby="delete-title">
      <h2 id="delete-title">{t("manage.delete")}</h2>
      {#if deletePreview}
        <div class="preview">
          <p>{breakText(deletePreview.backlink_count)}</p>
          {#if deletePreview.backlinks.length > 0}
            <ul class="changes">
              {#each deletePreview.backlinks as link, index (`${link.source_path}#${index}`)}
                <li>
                  <a href={href({ view: "note", vault: vaultId, path: link.source_path })}>{link.source_path}</a>
                  <code>{link.raw_text}</code>
                </li>
              {/each}
            </ul>
          {/if}
          <button type="button" class="button danger" onclick={applyDelete} disabled={deleting}>
            {deleting ? t("manage.deleting") : t("manage.deleteApply")}
          </button>
        </div>
      {/if}
      {#if deleteError}
        <p class="error" role="alert">{deleteError}</p>
      {/if}
    </section>
  </div>
{/if}

<style>
  .manage-page {
    max-width: 760px;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  label span {
    font-weight: 600;
    font-size: 0.9rem;
  }
  input {
    font: inherit;
    padding: 6px 8px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
  }
  section {
    margin-top: 32px;
  }
  .preview {
    margin-top: 12px;
    padding: 12px 16px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
  }
  .changes {
    margin: 8px 0 12px;
    padding-left: 20px;
  }
  .changes li {
    margin: 4px 0;
  }
  .primary {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
  }
  .danger {
    border-color: var(--danger);
    color: var(--danger);
  }
  button:disabled {
    opacity: 0.6;
    cursor: default;
  }
</style>
