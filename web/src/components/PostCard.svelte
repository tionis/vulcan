<script lang="ts">
  import { askBadge, hub, settledLine, threadHeader, type Post, type Thread } from "../lib/hub";
  import { href } from "../lib/router.svelte";
  import PostBody from "./PostBody.svelte";

  let {
    post,
    vaultId,
    choose = null,
    focused = false,
    thread = null,
    reader = null,
  }: {
    post: Post;
    vaultId: string;
    /** The post's thread, when the card stands outside it: its header is shown. */
    thread?: Thread | null;
    /** The signed-in person's name, shown as "you". */
    reader?: string | null;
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
  {#if thread}<p class="muted where">{threadHeader(thread, reader)}</p>{/if}
  <PostBody html={post.body_html} text={post.body} />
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
  .where {
    font-size: 0.9em;
    margin: 2px 0 0;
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
