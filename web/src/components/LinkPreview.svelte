<script lang="ts">
  // Hover previews for links to notes inside `root`: after a short pause
  // over a link (or focusing it), a card with the start of the note it
  // points at, fetched once and kept until the vault changes.
  import { untrack } from "svelte";
  import { api, appBase, type NotePreview } from "../lib/api";
  import { PreviewCache, previewTarget } from "../lib/preview";
  import { vault } from "../lib/store.svelte";

  let { root, vaultId }: { root: HTMLElement | null; vaultId: string } = $props();

  const OPEN_DELAY = 350;
  const CLOSE_DELAY = 200;

  const cache = $derived(
    new PreviewCache((target) => api.preview(vaultId, vault.site.name, target.path, target.heading)),
  );
  let shown = $state<{ preview: NotePreview; top: number; left: number; above: boolean } | null>(
    null,
  );
  let failed = $state<string | null>(null);
  let anchor: HTMLAnchorElement | null = null;
  let openTimer: ReturnType<typeof setTimeout> | undefined;
  let closeTimer: ReturnType<typeof setTimeout> | undefined;

  // Previews go stale when the vault changes.
  $effect(() => {
    void vault.changes;
    untrack(() => cache.clear());
  });

  function linkOf(event: Event): HTMLAnchorElement | null {
    const found = (event.target as Element | null)?.closest?.("a");
    return found instanceof HTMLAnchorElement ? found : null;
  }

  function enter(event: Event): void {
    const link = linkOf(event);
    if (!link || link === anchor) {
      if (link) clearTimeout(closeTimer);
      return;
    }
    const target = previewTarget(link.href, appBase(), vaultId);
    if (!target) return;
    clearTimeout(openTimer);
    clearTimeout(closeTimer);
    anchor = link;
    openTimer = setTimeout(() => {
      cache.get(target).then(
        (preview) => {
          if (anchor !== link) return;
          const rect = link.getBoundingClientRect();
          const above = rect.bottom + 320 > window.innerHeight && rect.top > 320;
          shown = {
            preview,
            top: above ? rect.top - 6 : rect.bottom + 6,
            left: Math.max(8, Math.min(rect.left, window.innerWidth - 440)),
            above,
          };
          failed = null;
        },
        (error: unknown) => {
          if (anchor === link) failed = error instanceof Error ? error.message : String(error);
        },
      );
    }, OPEN_DELAY);
  }

  function leave(event: Event): void {
    if (!linkOf(event) || linkOf(event) !== anchor) return;
    clearTimeout(openTimer);
    closeTimer = setTimeout(close, CLOSE_DELAY);
  }

  function close(): void {
    clearTimeout(openTimer);
    anchor = null;
    shown = null;
    failed = null;
  }

  $effect(() => {
    const element = root;
    if (!element) return;
    element.addEventListener("mouseover", enter);
    element.addEventListener("mouseout", leave);
    element.addEventListener("focusin", enter);
    element.addEventListener("focusout", leave);
    element.addEventListener("click", close);
    document.addEventListener("scroll", close, true);
    return () => {
      document.removeEventListener("scroll", close, true);
      element.removeEventListener("mouseover", enter);
      element.removeEventListener("mouseout", leave);
      element.removeEventListener("focusin", enter);
      element.removeEventListener("focusout", leave);
      element.removeEventListener("click", close);
      close();
    };
  });
</script>

<svelte:window onkeydown={(event) => event.key === "Escape" && close()} />

{#if shown && !failed}
  <div
    class="preview"
    class:above={shown.above}
    style:top="{shown.top}px"
    style:left="{shown.left}px"
    role="tooltip"
    onmouseenter={() => clearTimeout(closeTimer)}
    onmouseleave={() => (closeTimer = setTimeout(close, CLOSE_DELAY))}
  >
    <!-- Rendered and sanitized by the daemon's renderer, like the note itself. -->
    <div class="prose">{@html shown.preview.html}</div>
    {#if shown.preview.truncated}<p class="more">…</p>{/if}
  </div>
{/if}

<style>
  .preview {
    position: fixed;
    z-index: 10;
    width: min(420px, calc(100vw - 16px));
    max-height: 300px;
    overflow: auto;
    padding: 4px 14px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--card);
    box-shadow: 0 6px 24px rgb(0 0 0 / 18%);
    font-size: 0.88rem;
  }
  .preview.above {
    transform: translateY(-100%);
  }
  .more {
    margin: 0 0 6px;
    color: var(--muted);
  }
</style>
