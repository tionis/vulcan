<script lang="ts">
  import { appBase } from "../lib/api";
  import { vault } from "../lib/store.svelte";

  const hubPage = new URL("../hub", appBase()).href;

  interface PostEvent {
    post?: { body?: string; sender?: { display?: string } };
    thread_title?: string;
  }
  const recent = $derived(
    vault.hubEvents
      .filter((event) => event.type === "post.created")
      .map((event) => ({ position: event.position, data: event.data as PostEvent }))
      .reverse(),
  );
</script>

<h1>Hub</h1>
<p>
  {#if vault.unread !== null}
    <strong>{vault.unread}</strong> unread.
  {/if}
  The hub's views move into the app next; until then, read and answer in
  <a href={hubPage}>the hub page</a>.
</p>
{#if recent.length > 0}
  <h2>Since you opened the app</h2>
  <ul class="recent">
    {#each recent as event (event.position)}
      <li>
        <strong>{event.data.thread_title ?? "Message"}</strong>
        <span class="muted">{event.data.post?.sender?.display ?? ""}</span>
        <p>{event.data.post?.body ?? ""}</p>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .recent {
    list-style: none;
    padding: 0;
    max-width: 760px;
  }
  .recent li {
    padding: 8px 0;
    border-bottom: 1px solid var(--line);
  }
  .recent p {
    margin: 4px 0 0;
    white-space: pre-wrap;
  }
  .muted {
    color: var(--muted);
    margin-left: 6px;
  }
</style>
