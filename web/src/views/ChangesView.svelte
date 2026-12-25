<script lang="ts">
  // The changes not committed yet (roadmap 14.3, docs/specs/web-app.md
  // §8): the readable files that differ from the last commit, each note
  // linking to its history, where its pending diff shows. Files the
  // reader may not read are neither listed nor counted.
  import { onMount } from "svelte";
  import { api, type PendingFiles } from "../lib/api";
  import { href } from "../lib/router.svelte";
  import { t } from "../lib/strings";

  let { vaultId }: { vaultId: string } = $props();

  let pending = $state<PendingFiles | null>(null);
  let loadError = $state<string | null>(null);

  onMount(() => {
    api.pending(vaultId).then(
      (loaded) => (pending = loaded),
      (caught: unknown) => (loadError = caught instanceof Error ? caught.message : String(caught)),
    );
  });
</script>

<div class="changes-page">
  <h1 tabindex="-1">{t("changes.title")}</h1>
  {#if loadError}
    <p class="error" role="alert">{t("history.failed", { message: loadError })}</p>
  {:else if !pending}
    <p class="muted">{t("app.loading")}</p>
  {:else if pending.unavailable}
    <p class="muted">
      {pending.unavailable === "git_not_permitted" ? t("history.unavailableGit") : t("history.unavailableRepo")}
    </p>
  {:else if pending.files.length === 0}
    <p class="muted">{t("changes.none")}</p>
  {:else}
    <ul>
      {#each pending.files as file (file.path)}
        <li>
          {#if file.exists && file.path.endsWith(".md")}
            <a href={href({ view: "history", vault: vaultId, path: file.path })}>{file.path}</a>
          {:else}
            <code>{file.path}</code>
          {/if}
          {#if !file.exists}
            <span class="muted">· {t("changes.gone")}</span>
          {:else if file.untracked}
            <span class="muted">· {t("changes.new")}</span>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</div>

<style>
  .changes-page {
    max-width: 760px;
  }
  li {
    margin: 4px 0;
  }
</style>
