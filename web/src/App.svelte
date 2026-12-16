<script lang="ts">
  import { router } from "./lib/router.svelte";
</script>

<header>
  <strong>Vulcan</strong>
</header>
<main>
  <p class="muted">The new web app is being built (docs/specs/web-app.md).</p>
  <pre>{JSON.stringify(router.route, null, 2)}</pre>
</main>

<style>
  header {
    padding: 10px 16px;
    border-bottom: 1px solid var(--line);
  }
  main {
    padding: 16px;
  }
  .muted {
    color: var(--muted);
  }
</style>
