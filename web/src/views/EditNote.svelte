<script lang="ts">
  // The co-editing editor (roadmap 14.1, docs/design/web-coediting.md §11):
  // one note's text, shared live with everyone else editing it through
  // this listener. The status line says whether the text reached the file;
  // editing goes on through disconnects and merges on reconnect; a copy the
  // server can no longer merge (stale, orphaned, over the size limit) is
  // kept and can be saved as a new note. Completion, a live preview of
  // the text and a properties form assist it (roadmap 14.1); the form's
  // edits go through the shared document like typing.
  import { onDestroy, onMount, untrack } from "svelte";
  import * as awarenessProtocol from "y-protocols/awareness";
  import * as Y from "yjs";
  import { api, appBase, type EditorPreview, type NoteView, type PropertyField } from "../lib/api";
  import { assistCompletion } from "../lib/collab/assist";
  import { createEditor, peerClass, type Editor } from "../lib/collab/editor";
  import { parseFrontmatter, type TextChange } from "../lib/collab/frontmatter";
  import { staleDecision, VulcanProvider, type ProviderState } from "../lib/collab/provider";
  import { collabUrl, copyPath, probeUrl, readOnlyReason, readRefusal, statusLine } from "../lib/collab/session";
  import { settle } from "../lib/navigation";
  import { go, href } from "../lib/router.svelte";
  import { ALL_SITE } from "../lib/sites";
  import { notesChanged, session, vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";
  import { noteTitle } from "../lib/tree";
  import Article from "../components/Article.svelte";
  import NotFound from "../components/NotFound.svelte";
  import PropertiesForm from "../components/PropertiesForm.svelte";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let live = $state<ProviderState | null>(null);
  /** The first sync finished on some connection: the text is the document's. */
  let synced = $state(false);
  let host = $state<HTMLElement | null>(null);
  let heading = $state<HTMLElement | null>(null);
  let rendered = $state<NoteView | null>(null);
  let notice = $state<string | null>(null);
  let busy = $state(false);

  /** The shared text, as of the last change (for the preview and the form). */
  let buffer = $state("");
  let showPreview = $state(readToggle("vulcan.edit.preview", false));
  let showProperties = $state(readToggle("vulcan.edit.properties", true));
  let preview = $state<EditorPreview | null>(null);
  let previewError = $state<string | null>(null);
  let fields = $state<PropertyField[]>([]);

  let doc: Y.Doc | null = null;
  let provider: VulcanProvider | null = null;
  let editor: Editor | null = null;
  let heldTimer = 0;
  let bufferFrame = 0;

  function readToggle(key: string, fallback: boolean): boolean {
    try {
      const stored = localStorage.getItem(key);
      return stored === null ? fallback : stored === "1";
    } catch {
      return fallback;
    }
  }

  function writeToggle(key: string, value: boolean): void {
    try {
      localStorage.setItem(key, value ? "1" : "0");
    } catch {
      // A browser that keeps nothing keeps the default.
    }
  }

  const me = $derived(
    session.me?.vaults.find((each) => each.id === vaultId)?.human ?? session.me?.subject ?? "me",
  );
  const shownPath = $derived(live?.path ?? path);
  const title = $derived(
    vault.notes?.find((each) => each.path === shownPath)?.title ?? noteTitle(shownPath),
  );
  const status = $derived(live ? statusLine(live, synced) : null);
  const editable = $derived(
    live !== null &&
      synced &&
      live.mode === "edit" &&
      (live.connection === "synced" || live.connection === "offline" || live.connection === "connecting"),
  );
  const people = $derived(vault.presence[shownPath] ?? []);
  const stale = $derived(
    live?.connection === "stale" ? staleDecision(live.flushed, live.unacked) : null,
  );
  const orphaned = $derived(live?.connection === "synced" && live.reason === "orphaned");
  const overSize = $derived(
    live?.refused?.code === "not_coeditable" ||
      (live?.connection === "closed" && live.closing?.reason === "limit"),
  );

  function start(): void {
    doc = new Y.Doc();
    const awareness = new awarenessProtocol.Awareness(doc);
    // The server overwrites the name and color with the person's own (§8.4).
    awareness.setLocalStateField("user", { name: me });
    synced = false;
    provider = new VulcanProvider({
      doc,
      awareness,
      path,
      url: (target, epoch) => collabUrl(appBase(), vaultId, target, epoch),
      probe: async (target, epoch) =>
        readRefusal(await fetch(probeUrl(appBase(), vaultId, target, epoch), { credentials: "same-origin" })),
    });
    provider.subscribe((next) => {
      live = next;
      if (next.connection === "synced") synced = true;
    });
    const ytext = doc.getText("content");
    buffer = ytext.toString();
    ytext.observe(() => {
      // One read of the text per frame, however many updates arrive.
      if (bufferFrame) return;
      bufferFrame = requestAnimationFrame(() => {
        bufferFrame = 0;
        if (doc) buffer = doc.getText("content").toString();
      });
    });
    if (host) {
      editor = createEditor(host, ytext, awareness, {
        readOnly: true,
        label: t("edit.editor", { title }),
        extensions: [
          assistCompletion((request) => api.editorComplete(vaultId, { path: live?.path ?? path, ...request })),
        ],
      });
    }
    provider.connect();
  }

  function stop(): void {
    cancelAnimationFrame(bufferFrame);
    bufferFrame = 0;
    editor?.destroy();
    editor = null;
    provider?.destroy();
    provider = null;
    doc?.destroy();
    doc = null;
  }

  /** Drops this tab's copy and opens the note's current document. */
  function restart(): void {
    stop();
    notice = null;
    start();
  }

  onMount(() => {
    start();
    window.addEventListener("online", online);
    window.addEventListener("offline", offline);
    window.addEventListener("beforeunload", beforeUnload);
  });

  onDestroy(() => {
    clearInterval(heldTimer);
    window.removeEventListener("online", online);
    window.removeEventListener("offline", offline);
    window.removeEventListener("beforeunload", beforeUnload);
    stop();
  });

  function online(): void {
    provider?.reconnect();
  }

  function offline(): void {
    provider?.offline();
  }

  function beforeUnload(event: BeforeUnloadEvent): void {
    // No copy is kept in the browser (§11): warn before edits the server has not acknowledged are lost.
    if (provider && provider.state.unacked > 0) {
      event.preventDefault();
      event.returnValue = t("edit.leave");
    }
  }

  $effect(() => {
    editor?.setReadOnly(!editable);
  });

  // A stale copy with nothing to lose reloads by itself (§6.5).
  $effect(() => {
    if (stale === "reload") untrack(restart);
  });

  // A detached view connects again once someone opens the note's document
  // (presence), and a held note is asked again now and then.
  $effect(() => {
    const detached = live?.connection === "detached";
    const reason = live?.reason;
    const someone = people.length > 0;
    untrack(() => {
      clearInterval(heldTimer);
      if (!detached) return;
      if (someone && reason === "not_open") provider?.reconnect();
      heldTimer = window.setInterval(() => provider?.reconnect(), 30_000);
    });
  });

  // Without a document, the note is shown rendered, kept current by the live stream.
  $effect(() => {
    void vault.changes;
    const detached = live?.connection === "detached";
    const target = shownPath;
    if (!detached) return;
    api.note(vaultId, vault.site.name, target).then(
      (loaded) => {
        if (target === shownPath) rendered = loaded;
      },
      () => {},
    );
  });

  // The address follows a move (§9.4).
  $effect(() => {
    const moved = live?.path;
    if (moved && moved !== path) untrack(() => go({ view: "edit", vault: vaultId, path: moved }, true));
  });

  // Focus and the page title move here once, when the view opens.
  let settled = false;
  $effect(() => {
    if (heading && !settled) {
      settled = true;
      const target = heading;
      untrack(() => settle(target, t("edit.title", { title }), vault.site.name === ALL_SITE ? vaultId : vault.site.title));
    }
  });

  /** Applies a properties-form edit to the shared text, as one undoable change. */
  function applyChange(change: TextChange): void {
    if (!doc || !editable) return;
    const ytext = doc.getText("content");
    doc.transact(() => {
      if (change.to > change.from) ytext.delete(change.from, change.to - change.from);
      if (change.insert) ytext.insert(change.from, change.insert);
    });
  }

  // The preview follows the text, a moment after typing pauses.
  $effect(() => {
    const text = buffer;
    const target = shownPath;
    // The preview renders the editor's own text, which needs write access (wiki-shell.md §3.5).
    if (!showPreview || !synced || live?.mode !== "edit") return;
    const timer = window.setTimeout(() => {
      api.editorPreview(vaultId, { path: target, text }).then(
        (rendered) => {
          if (text === buffer) {
            preview = rendered;
            previewError = null;
          }
        },
        (caught: unknown) => {
          previewError = message(caught);
        },
      );
    }, 350);
    return () => clearTimeout(timer);
  });

  // The form's types follow the frontmatter, which changes far less often.
  const frontmatterText = $derived.by(() => {
    const parsed = parseFrontmatter(buffer);
    return parsed ? buffer.slice(0, parsed.end) : "";
  });
  $effect(() => {
    const text = frontmatterText;
    const target = shownPath;
    if (!showProperties || !synced || !editable) return;
    const timer = window.setTimeout(() => {
      api.editorProperties(vaultId, { path: target, text }).then(
        (known) => {
          fields = known;
        },
        () => {},
      );
    }, 300);
    return () => clearTimeout(timer);
  });

  function togglePreview(): void {
    showPreview = !showPreview;
    writeToggle("vulcan.edit.preview", showPreview);
  }

  function toggleProperties(): void {
    showProperties = !showProperties;
    writeToggle("vulcan.edit.properties", showProperties);
  }

  const message = (caught: unknown): string => (caught instanceof Error ? caught.message : String(caught));

  async function saveCopy(kind: "offline" | "orphan"): Promise<void> {
    if (!doc || busy) return;
    busy = true;
    const target = copyPath(shownPath, new Date(), kind);
    try {
      const created = await api.createNote(vaultId, { path: target, body: doc.getText("content").toString() });
      notesChanged();
      notice = t("edit.copySaved", { path: created.path });
      if (kind === "offline") restart();
    } catch (caught) {
      notice = t("edit.copyFailed", { message: message(caught) });
    } finally {
      busy = false;
    }
  }

  async function recreate(): Promise<void> {
    if (!doc || busy) return;
    busy = true;
    try {
      await api.createNote(vaultId, { path: shownPath, body: doc.getText("content").toString() });
      notesChanged();
      notice = null;
    } catch (caught) {
      notice = t("edit.recreateFailed", { message: message(caught) });
    } finally {
      busy = false;
    }
  }
</script>

{#if live?.refused?.code === "not_found"}
  <NotFound {vaultId} title={t("note.notFound")} text={t("note.notFoundText", { path })} />
{:else}
  <article class="edit" aria-labelledby="edit-title">
    <header>
      <h1 id="edit-title" tabindex="-1" bind:this={heading}>{t("edit.title", { title })}</h1>
      <div class="bar">
        <p class="status {status?.kind ?? 'busy'}" role="status">{status?.text ?? t("edit.connecting")}</p>
        <div class="toggles">
          <button type="button" aria-pressed={showProperties} onclick={toggleProperties}>{t("edit.properties")}</button>
          <button type="button" aria-pressed={showPreview} onclick={togglePreview}>{t("edit.preview")}</button>
        </div>
        <a class="done" href={href({ view: "note", vault: vaultId, path: shownPath })}>{t("edit.done")}</a>
      </div>
      <section class="people" aria-label={t("edit.people")}>
        <h2 class="sr-only">{t("edit.people")}</h2>
        {#if people.length === 0}
          <span class="muted">{t("edit.peopleNone")}</span>
        {:else}
          <ul>
            {#each people as person, index (`${person.name}/${index}`)}
              <li class="person {peerClass(person.color)}">
                {person.name}{#if person.mode === "read"} <span class="muted">({t("edit.reading")})</span>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>
    </header>

    {#if notice}
      <p class="notice" role="alert">{notice}</p>
    {/if}

    {#if stale === "copy"}
      <section class="dialog" aria-labelledby="stale-title" aria-describedby="stale-text">
        <h2 id="stale-title">{t("edit.staleTitle")}</h2>
        <p id="stale-text">{t("edit.staleText")}</p>
        <div class="actions">
          <button type="button" disabled={busy} onclick={() => saveCopy("offline")}>{t("edit.saveCopy")}</button>
          <button type="button" class="secondary" disabled={busy} onclick={restart}>{t("edit.discard")}</button>
        </div>
      </section>
    {:else if orphaned}
      <section class="dialog" aria-labelledby="orphan-title" aria-describedby="orphan-text">
        <h2 id="orphan-title">{t("edit.orphanTitle")}</h2>
        <p id="orphan-text">{t("edit.orphanText")}</p>
        <div class="actions">
          <button type="button" disabled={busy} onclick={recreate}>{t("edit.recreate")}</button>
          <button type="button" class="secondary" disabled={busy} onclick={() => saveCopy("orphan")}>{t("edit.saveCopy")}</button>
        </div>
      </section>
    {:else if overSize}
      <section class="dialog" role="alert">
        <p>{status?.text}</p>
        {#if synced}
          <div class="actions">
            <button type="button" disabled={busy} onclick={() => saveCopy("offline")}>{t("edit.saveCopy")}</button>
          </div>
        {:else}
          <p><a href={href({ view: "note", vault: vaultId, path: shownPath })}>{t("manage.back")}</a></p>
        {/if}
      </section>
    {:else if live?.connection === "closed"}
      <section class="dialog" role="alert">
        <p>{status?.text}</p>
        <div class="actions">
          {#if synced && live.unacked > 0}
            <button type="button" disabled={busy} onclick={() => saveCopy("offline")}>{t("edit.saveCopy")}</button>
          {/if}
          {#if live.closing?.reason !== "deleted" && live.closing?.reason !== "revoked"}
            <button type="button" class="secondary" onclick={restart}>{t("edit.retry")}</button>
          {/if}
        </div>
      </section>
    {/if}

    {#if live?.connection === "detached"}
      <p class="muted">{readOnlyReason(live)}</p>
      {#if rendered}
        <Article html={rendered.html} title={rendered.title} h1IsTitle={rendered.h1_is_title} />
      {/if}
    {/if}
    {#if showProperties && synced && live?.connection !== "detached"}
      <PropertiesForm text={buffer} {fields} disabled={!editable} onchange={applyChange} />
    {/if}
    <div class="workspace" class:split={showPreview}>
      <div class="editor" class:hidden={live?.connection === "detached"} bind:this={host}></div>
      {#if showPreview && live?.connection !== "detached"}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex (a scrolling region is reachable by keyboard) -->
        <section class="preview" aria-labelledby="preview-title" tabindex="0">
          <h2 id="preview-title" class="sr-only">{t("edit.previewTitle", { title })}</h2>
          {#if previewError}
            <p class="error" role="alert">{t("edit.previewFailed", { message: previewError })}</p>
          {/if}
          {#if preview}
            <Article html={preview.html} {title} h1IsTitle={false} />
          {:else if !previewError}
            <p class="muted">{t("edit.previewEmpty")}</p>
          {/if}
        </section>
      {/if}
    </div>
  </article>
{/if}

<style>
  .edit {
    max-width: 56rem;
  }
  .edit:has(.split) {
    max-width: none;
  }
  .toggles {
    display: flex;
    gap: 6px;
  }
  .toggles button[aria-pressed="true"] {
    background: var(--selected);
  }
  .workspace.split {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: 16px;
    align-items: start;
  }
  @media (max-width: 60rem) {
    .workspace.split {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .preview {
    min-width: 0;
    padding: 0 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
    max-height: 80vh;
    overflow: auto;
  }
  header h1 {
    margin: 0 0 8px;
    font-size: 1.5rem;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .status {
    margin: 0;
    padding: 2px 10px;
    border-radius: 999px;
    border: 1px solid var(--line);
    font-size: 0.875rem;
  }
  .status.ok {
    color: var(--muted);
  }
  .status.offline,
  .status.error {
    border-color: var(--danger);
    color: var(--danger);
  }
  .done {
    margin-left: auto;
  }
  .people {
    margin: 8px 0 12px;
    font-size: 0.875rem;
  }
  .people ul {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .person {
    padding: 1px 8px;
    border-radius: 999px;
    border-left: 4px solid var(--peer);
    background: var(--bg-sunken);
  }
  .dialog {
    margin: 12px 0;
    padding: 12px 16px;
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .dialog h2 {
    margin-top: 0;
    font-size: 1.125rem;
  }
  .actions {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .notice {
    margin: 8px 0;
  }
  .editor {
    border: 1px solid var(--line);
    border-radius: 8px;
    min-height: 60vh;
  }
  .editor.hidden {
    display: none;
  }
</style>
