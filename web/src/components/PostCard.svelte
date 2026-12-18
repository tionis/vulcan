<script lang="ts">
  import { askBadge, hub, settledLine, type Post } from "../lib/hub";
  import { href } from "../lib/router.svelte";

  let {
    post,
    vaultId,
    choose = null,
    focused = false,
  }: {
    post: Post;
    vaultId: string;
    /** Marks the post a `post/<id>` address named. */
    focused?: boolean;
    /** Set when this post's choices can be tapped; answers with the chosen label. */
    choose?: ((choice: string) => void) | null;
  } = $props();

  const when = (time: string): string => new Date(time).toLocaleString();
</script>

<article id="post-{post.id}" class="post" class:focused class:question={post.expects_reply} class:urgent={post.priority === "urgent" || post.priority === "high"}>
  <header>
    <strong>{post.sender.display}</strong>
    <span class="muted">{post.kind}{post.expects_reply ? " · expects a reply" : ""}{post.priority !== "normal" ? ` · ${post.priority}` : ""}</span>
    <time class="muted" datetime={post.time}>{when(post.time)}</time>
  </header>
  {#if post.body_html !== undefined}
    <!-- Rendered and sanitized by the server: raw HTML is shown as text, images are never
         loaded, and only http(s) links and app links are kept, so nothing an agent writes acts. -->
    <div class="body markdown">{@html post.body_html}</div>
  {:else}
    <!-- Without the server's rendering, an agent's text is shown as text, never as markup. -->
    <p class="body">{post.body}</p>
  {/if}
  {#if post.attachments?.length}
    <ul class="files">
      {#each post.attachments as file (file.sha256)}
        <li>
          <a href={hub.blobUrl(vaultId, file.sha256)} download={file.name ?? file.sha256}
            >📎 {file.name ?? file.sha256.slice(0, 12)}</a
          >
          <span class="muted">{file.type}, {file.size} bytes</span>
        </li>
      {/each}
    </ul>
  {/if}
  {#if post.choices?.length}
    <div class="choices">
      {#each post.choices as choice (choice)}
        <button type="button" disabled={choose === null} onclick={() => choose?.(choice)}>→ {choice}</button>
      {/each}
    </div>
  {/if}
  {#if post.ask}
    <p class="muted">
      {askBadge(post.ask.type)} ·
      {post.ask.state === "pending" ? `waits for ${post.ask.to}` : settledLine(post.ask)} ·
      <a href={href({ view: "hub", vault: vaultId, section: "ask", id: post.ask.id })}>open the ask</a>
    </p>
  {/if}
  {#if post.answer}<p class="muted">Answered “{post.answer.choice}”.</p>{/if}
  {#if post.answer_retracted}<p class="muted">This answer was taken back.</p>{/if}
  {#if post.resolve === true}<p class="muted">Resolved the thread.</p>{/if}
  {#if post.resolve === false}<p class="muted">Reopened the thread.</p>{/if}
</article>

<style>
  .post {
    border: 1px solid var(--line);
    background: var(--card);
    border-radius: 6px;
    padding: 10px 12px;
    margin: 8px 0;
  }
  .post.focused {
    outline: 2px solid var(--accent);
  }
  .post.question {
    border-left: 3px solid var(--accent);
  }
  .post.urgent header strong {
    color: var(--danger);
  }
  header {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    align-items: baseline;
  }
  time {
    margin-left: auto;
    font-size: 0.85em;
  }
  .body {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    margin: 6px 0 0;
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
  .choices {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
    margin-top: 8px;
  }
  .files {
    list-style: none;
    padding: 0;
    margin: 6px 0 0;
  }
  .muted {
    color: var(--muted);
  }
</style>
