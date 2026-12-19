<script lang="ts">
  // A post's or an ask's body, as the thread page shows it: the server's sanitized Markdown
  // when it sent one, else the text as text. `clamp` keeps a preview to a few lines.
  let {
    html,
    text,
    clamp = false,
  }: {
    /** The body as sanitized HTML (`body_html`), rendered by the server. */
    html?: string;
    /** The body as written, shown as text when there is no HTML. */
    text: string;
    /** Cuts the body to a few lines, for the inbox and Needs me. */
    clamp?: boolean;
  } = $props();
</script>

{#if html !== undefined}
  <!-- Rendered and sanitized by the server: raw HTML is shown as text, images are never
       loaded, and only http(s) links and app links are kept, so nothing an agent writes acts. -->
  <div class="body markdown" class:clamp>{@html html}</div>
{:else}
  <!-- Without the server's rendering, an agent's text is shown as text, never as markup. -->
  <p class="body" class:clamp>{text}</p>
{/if}

<style>
  .body {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    margin: 6px 0 0;
  }
  .clamp {
    max-height: 7.5em;
    overflow: hidden;
  }
  .markdown {
    white-space: normal;
  }
  .markdown :global(p) {
    margin: 0 0 0.5em;
  }
  .markdown :global(:is(h1, h2, h3, h4, h5, h6)) {
    font-size: 1em;
    margin: 0.5em 0 0.25em;
  }
  .markdown :global(pre) {
    overflow-x: auto;
    white-space: pre;
  }
  .markdown :global(table) {
    border-collapse: collapse;
  }
  .markdown :global(:is(td, th)) {
    border: 1px solid var(--line);
    padding: 2px 6px;
  }
  .markdown :global(.link-host) {
    color: var(--muted);
    font-size: 0.85em;
  }
</style>
