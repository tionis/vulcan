<script lang="ts">
  // Creating a note, with an optional template, and capturing into the
  // inbox (roadmap 14.2, docs/specs/web-app.md §8). The reader's profile
  // decides what may be written; refusals come back from the server.
  import { onMount } from "svelte";
  import { api, type TemplateEntry } from "../lib/api";
  import { go, href } from "../lib/router.svelte";
  import { notesChanged } from "../lib/store.svelte";
  import { notePathFor } from "../lib/manage";
  import { t } from "../lib/strings";

  let { vaultId, folder: initialFolder }: { vaultId: string; folder: string | null } = $props();

  let folder = $state("");
  let name = $state("");
  let template = $state("");
  let body = $state("");
  let templates = $state<TemplateEntry[]>([]);
  let creating = $state(false);
  let createError = $state<string | null>(null);

  let capture = $state("");
  let capturing = $state(false);
  let captured = $state<string | null>(null);
  let captureError = $state<string | null>(null);

  onMount(() => {
    folder = initialFolder ?? "";
    api.templates(vaultId).then(
      (loaded) => (templates = loaded),
      () => (templates = []),
    );
  });

  const path = $derived(notePathFor(folder, name));

  async function create(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (path === null || creating) return;
    creating = true;
    createError = null;
    try {
      const created = await api.createNote(vaultId, {
        path,
        ...(template ? { template } : {}),
        ...(body.trim() ? { body } : {}),
      });
      notesChanged();
      go({ view: "note", vault: vaultId, path: created.path });
    } catch (caught) {
      createError = t("new.failed", { message: caught instanceof Error ? caught.message : String(caught) });
    } finally {
      creating = false;
    }
  }

  async function captureText(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (capture.trim() === "" || capturing) return;
    capturing = true;
    captured = null;
    captureError = null;
    try {
      const answer = await api.capture(vaultId, { text: capture });
      captured = answer.path;
      capture = "";
      notesChanged();
    } catch (caught) {
      captureError = t("capture.failed", { message: caught instanceof Error ? caught.message : String(caught) });
    } finally {
      capturing = false;
    }
  }
</script>

<div class="manage-page">
  <h1 tabindex="-1">{t("new.title")}</h1>
  <form class="stack" onsubmit={create}>
    <label>
      <span>{t("new.folder")}</span>
      <input name="folder" bind:value={folder} placeholder={t("new.folderHint")} autocomplete="off" />
    </label>
    <label>
      <span>{t("new.name")}</span>
      <input name="name" bind:value={name} required autocomplete="off" />
    </label>
    <label>
      <span>{t("new.template")}</span>
      <select name="template" value={template} onchange={(event) => (template = event.currentTarget.value)}>
        <option value="">{t("new.noTemplate")}</option>
        {#each templates as each (each.name)}
          <option value={each.name}>{each.name}</option>
        {/each}
      </select>
    </label>
    <label>
      <span>{t("new.body")}</span>
      <textarea name="body" rows="6" bind:value={body}></textarea>
    </label>
    {#if path}
      <p class="muted">{t("new.path", { path })}</p>
    {/if}
    {#if createError}
      <p class="error" role="alert">{createError}</p>
    {/if}
    <div>
      <button type="submit" class="button primary" disabled={path === null || creating}>
        {creating ? t("new.creating") : t("new.create")}
      </button>
    </div>
  </form>

  <section aria-labelledby="capture-title">
    <h2 id="capture-title">{t("capture.title")}</h2>
    <form class="stack" onsubmit={captureText}>
      <label>
        <span>{t("capture.text")}</span>
        <textarea name="capture" rows="3" bind:value={capture}></textarea>
      </label>
      {#if captured}
        <p role="status">
          <a href={href({ view: "note", vault: vaultId, path: captured })}>{t("capture.done", { path: captured })}</a>
        </p>
      {/if}
      {#if captureError}
        <p class="error" role="alert">{captureError}</p>
      {/if}
      <div>
        <button type="submit" class="button" disabled={capture.trim() === "" || capturing}>{t("capture.submit")}</button>
      </div>
    </form>
  </section>
</div>

<style>
  .manage-page {
    max-width: 680px;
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
  input,
  select,
  textarea {
    font: inherit;
    padding: 6px 8px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
  }
  section {
    margin-top: 40px;
  }
  .primary {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
  }
  button:disabled {
    opacity: 0.6;
    cursor: default;
  }
</style>
