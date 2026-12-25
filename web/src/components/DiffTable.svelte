<script lang="ts">
  // A side-by-side diff of two texts (roadmap 14.3): the old text on the
  // left, the new on the right, line numbers beside each, unchanged
  // stretches folded down to the lines around a change.
  import { diffLines, sideBySide } from "../lib/diff";
  import { t } from "../lib/strings";

  let {
    before,
    after,
    beforeLabel,
    afterLabel,
    caption,
  }: { before: string; after: string; beforeLabel: string; afterLabel: string; caption: string } = $props();

  const rows = $derived(sideBySide(diffLines(before, after)));
</script>

{#if rows.length === 0}
  <p class="muted" role="status">{t("history.same")}</p>
{:else}
  <div class="diff-scroll">
    <table class="diff">
      <caption class="sr-only">{caption}</caption>
      <colgroup>
        <col class="number-column" />
        <col />
        <col class="number-column" />
        <col />
      </colgroup>
      <thead>
        <tr>
          <th scope="col" colspan="2">{beforeLabel}</th>
          <th scope="col" colspan="2">{afterLabel}</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as row, index (index)}
          {#if row.kind === "fold"}
            <tr class="fold">
              <td colspan="4">{row.count === 1 ? t("history.foldOne") : t("history.fold", { count: row.count })}</td>
            </tr>
          {:else}
            <tr class={row.kind}>
              <td class="number">{row.left?.number ?? ""}</td>
              <td class="text left">
                {#if row.left && row.kind !== "same"}
                  <del><span class="sr-only">{t("history.removed", { number: row.left.number })}: </span>{row.left.text}</del>
                {:else if row.left}
                  {row.left.text}
                {/if}
              </td>
              <td class="number">{row.right?.number ?? ""}</td>
              <td class="text right">
                {#if row.right && row.kind !== "same"}
                  <ins><span class="sr-only">{t("history.added", { number: row.right.number })}: </span>{row.right.text}</ins>
                {:else if row.right}
                  {row.right.text}
                {/if}
              </td>
            </tr>
          {/if}
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<style>
  .diff-scroll {
    overflow-x: auto;
    border: 1px solid var(--line);
    border-radius: var(--radius);
  }
  .diff {
    width: 100%;
    border-collapse: collapse;
    table-layout: fixed;
    font-family: var(--font-mono);
    font-size: 0.85rem;
  }
  th {
    text-align: left;
    padding: 6px 8px;
    border-bottom: 1px solid var(--line);
    font-family: var(--font-text);
    font-weight: 600;
  }
  td {
    padding: 1px 8px;
    vertical-align: top;
  }
  .number-column {
    width: 3.5em;
  }
  .number {
    text-align: right;
    color: var(--muted);
    user-select: none;
  }
  .text {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  del,
  ins {
    text-decoration: none;
  }
  .change .left,
  .del .left {
    background: color-mix(in srgb, var(--danger) 14%, transparent);
  }
  .change .right,
  .add .right {
    background: color-mix(in srgb, var(--ok) 16%, transparent);
  }
  .fold td {
    text-align: center;
    color: var(--muted);
    background: var(--bg-raised);
    font-family: var(--font-text);
    padding: 4px;
  }
</style>
