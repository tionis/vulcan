<script lang="ts">
  // The 404 page: what was asked for is not here (or not readable, which a
  // reader cannot tell apart).
  import { onMount } from "svelte";
  import { href } from "../lib/router.svelte";
  import { settle } from "../lib/navigation";
  import { vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";

  let {
    vaultId,
    title = t("missing.title"),
    text = t("missing.text"),
  }: { vaultId: string | null; title?: string; text?: string } = $props();

  let heading = $state<HTMLElement | null>(null);
  onMount(() => settle(heading, title, vault.site.title));
</script>

<section class="not-found">
  <p class="code" aria-hidden="true">404</p>
  <h1 tabindex="-1" bind:this={heading}>{title}</h1>
  <p>{text}</p>
  {#if vaultId}
    <p><a href={href({ view: "home", vault: vaultId })}>{t("missing.back")}</a></p>
  {/if}
</section>

<style>
  .not-found {
    max-width: var(--measure);
    padding-top: 8vh;
  }
  .code {
    margin: 0;
    font-size: 3rem;
    font-weight: 700;
    color: var(--line-strong);
    line-height: 1;
  }
  h1 {
    margin: 8px 0;
  }
</style>
