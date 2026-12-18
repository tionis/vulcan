<script lang="ts">
  // A rendered note: the daemon's sanitized HTML (no inline script reaches
  // it, and the CSP allows none), the title's leading H1 left out and any
  // other H1 made an H2 under the title block's, and the
  // behaviour of `enhance()` attached, undone before the HTML changes.
  import { untrack } from "svelte";
  import { enhance } from "../lib/enhance";
  import { keepSite, router } from "../lib/router.svelte";
  import { demoteHeadings, leadingTitle } from "../lib/titles";

  let {
    html,
    title,
    h1IsTitle,
    onready,
  }: {
    html: string;
    title: string;
    h1IsTitle: boolean;
    /** Called once the HTML is in place, with the article and the hidden title heading's id. */
    onready?: (root: HTMLElement, hiddenId: string | null) => void;
  } = $props();

  let root = $state<HTMLElement | null>(null);

  $effect(() => {
    const element = root;
    if (!element) return;
    void router.site; // links keep the current site
    element.innerHTML = html;
    const hidden = leadingTitle(element, title, h1IsTitle);
    if (hidden) hidden.hidden = true;
    // The title block holds the page's one <h1>.
    demoteHeadings(element, hidden);
    keepSite(element);
    const cleanup = enhance(element);
    untrack(() => onready?.(element, hidden?.id ?? null));
    return cleanup;
  });
</script>

<article class="prose markdown-rendered" bind:this={root}></article>
