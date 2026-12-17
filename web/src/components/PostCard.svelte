<script lang="ts">
  import { hub, type Post } from "../lib/hub";

  let {
    post,
    vaultId,
    choose = null,
  }: {
    post: Post;
    vaultId: string;
    /** Set when this post's choices can be tapped; answers with the chosen label. */
    choose?: ((choice: string) => void) | null;
  } = $props();

  const when = (time: string): string => new Date(time).toLocaleString();
</script>

<article class="post" class:question={post.expects_reply} class:urgent={post.priority === "urgent" || post.priority === "high"}>
  <header>
    <strong>{post.sender.display}</strong>
    <span class="muted">{post.kind}{post.expects_reply ? " · expects a reply" : ""}{post.priority !== "normal" ? ` · ${post.priority}` : ""}</span>
    <time class="muted" datetime={post.time}>{when(post.time)}</time>
  </header>
  <!-- An agent's text is shown as text, never as markup. -->
  <p class="body">{post.body}</p>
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
  {#if post.answer}<p class="muted">Answered “{post.answer.choice}”.</p>{/if}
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
