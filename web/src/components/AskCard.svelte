<script lang="ts">
  // One ask (docs/specs/hub-attention.md §7.3): chrome from the hub's validated fields, the
  // scope whole, the body as text, and inline controls for its type. An answer can be taken
  // back for five seconds.
  import { askBadge, hub, settledLine, typeLabel, undoSeconds, whoToWhom, type Ask } from "../lib/hub";
  import { href } from "../lib/router.svelte";
  import PostBody from "./PostBody.svelte";
  import { t } from "../lib/strings";

  let {
    ask: initial,
    vaultId,
    readOnly = false,
    changed = () => {},
    reader = null,
  }: {
    ask: Ask;
    vaultId: string;
    /** The signed-in person's name, shown as "you". */
    reader?: string | null;
    /** Shows the ask without controls (the all-vaults page). */
    readOnly?: boolean;
    /** Called after the ask was answered or the answer taken back. */
    changed?: () => void;
  } = $props();

  /** The ask as the last answer or Undo returned it, until the list reloads. */
  let updated = $state<Ask | null>(null);
  const ask = $derived(updated ?? initial);
  $effect(() => {
    void initial;
    updated = null;
  });
  let text = $state("");
  let error = $state<string | null>(null);
  let busy = $state(false);
  let now = $state(Date.now());
  const left = $derived(undoSeconds(ask, now));
  $effect(() => {
    if (left <= 0) return;
    const tick = setInterval(() => (now = Date.now()), 250);
    return () => clearInterval(tick);
  });

  const when = (time: string): string => new Date(time).toLocaleString();
  /** Project · Type · starter → audience (docs/specs/hub-rethink.md §4.3); older hubs send none. */
  const where = $derived(
    ask.audience
      ? [ask.thread_project, typeLabel(ask.thread_type), whoToWhom(ask, reader)]
          .filter((part): part is string => Boolean(part))
          .join(" · ")
      : null,
  );
  const label = (choice: string): string =>
    ask.type === "permission" && choice === "Allow"
      ? "✅ Allow"
      : ask.type === "permission" && choice === "Deny"
        ? "⛔ Deny"
        : `→ ${choice}`;

  async function answer(body: { choice?: string; text?: string }): Promise<void> {
    busy = true;
    error = null;
    try {
      updated = (await hub.answerAsk(vaultId, ask.id, body)).ask;
      now = Date.now();
      text = "";
    } catch (caught) {
      error = caught instanceof Error ? caught.message : String(caught);
    } finally {
      busy = false;
    }
  }

  async function undo(): Promise<void> {
    busy = true;
    error = null;
    try {
      updated = await hub.retractAnswer(vaultId, ask.id);
      changed();
    } catch (caught) {
      error = caught instanceof Error ? caught.message : String(caught);
    } finally {
      busy = false;
    }
  }

  // Once the answer stands, the list refreshes without it. A reload inside the window (a live
  // event) brings the ask back answered, with its Undo, so this watches the window itself and
  // fires once when it closes.
  let undoOpen = $state(false);
  $effect(() => {
    if (left > 0) undoOpen = true;
  });
  $effect(() => {
    if (undoOpen && left === 0) {
      undoOpen = false;
      if (ask.state === "answered") changed();
    }
  });

  function submitText(event: SubmitEvent): void {
    event.preventDefault();
    if (text.trim() !== "") void answer({ text: text.trim() });
  }
</script>

<article class="ask" class:urgent={ask.urgency === "urgent"} id="ask-{ask.id}">
  <header>
    <strong>{askBadge(ask.type)}</strong>
    <span>{ask.asker.display}</span>
    <a class="muted" href={href({ view: "hub", vault: vaultId, section: "t", id: ask.thread })}
      >{ask.thread_title}</a
    >
  </header>
  {#if where}<p class="muted where">{where}</p>{/if}
  <p class="title">{ask.title}</p>
  {#if ask.scope}
    <pre class="scope">ACTION  {ask.scope.action}{#if ask.scope.target}
TARGET  {ask.scope.target}{/if}{#if ask.scope.cost}
COST    {ask.scope.cost}{/if}</pre>
  {/if}
  {#if ask.body && ask.body.trim() !== ask.title.trim()}
    <!-- The asker's own words, set apart from the card's chrome: a fenced block in them must
         not pass for the scope above. -->
    <blockquote class="said" aria-label={t("hub.askerWrote", { asker: ask.asker.display })}>
      <PostBody html={ask.body_html} text={ask.body} />
    </blockquote>
  {/if}
  {#if ask.redacted}<p class="muted">Only its asker, its addressee and operators see the whole of this ask.</p>{/if}
  <p class="muted chrome">
    asked {when(ask.created_at)} · {ask.state === "pending" ? (ask.answerable ? "waits for you" : `waits for ${ask.to}`) : settledLine(ask)}
    · until {when(ask.deadline)}
  </p>
  {#if !readOnly}
    {#if ask.state === "answered" && left > 0}
      <p class="answered">
        Answered “{ask.answer?.choice ?? ask.answer?.text}”
        <button type="button" disabled={busy} onclick={undo}>Undo ({left})</button>
      </p>
    {:else if ask.state === "pending" && ask.answerable}
      <div class="controls">
        {#each ask.buttons as choice (choice)}
          <button type="button" disabled={busy} onclick={() => answer({ choice })}>{label(choice)}</button>
        {/each}
        {#if ask.text}
          <form onsubmit={submitText}>
            <input
              aria-label="Answer"
              placeholder={ask.type === "decision" ? "Something else…" : "Answer…"}
              bind:value={text}
            />
            <button type="submit" disabled={busy || text.trim() === ""}>Send</button>
          </form>
        {/if}
      </div>
    {/if}
  {/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
</article>

<style>
  .ask {
    border: 1px solid var(--line);
    border-left: 3px solid var(--accent);
    background: var(--card);
    border-radius: 6px;
    padding: 10px 12px;
    margin: 8px 0;
    max-width: 820px;
  }
  .ask.urgent {
    border-left-color: var(--danger);
  }
  header {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    align-items: baseline;
  }
  .where {
    font-size: 0.9em;
    margin: 2px 0 0;
  }
  .title {
    font-weight: 600;
    margin: 6px 0 0;
    overflow-wrap: anywhere;
  }
  .scope {
    margin: 6px 0 0;
    padding: 6px 8px;
    background: var(--bg, transparent);
    border: 1px solid var(--line);
    border-radius: 4px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .said {
    margin: 6px 0 0;
    padding: 2px 10px 6px;
    border-left: 3px solid var(--muted);
    background: color-mix(in srgb, var(--muted) 8%, transparent);
    border-radius: 0 4px 4px 0;
  }
  .said :global(pre) {
    /* Never the scope's look: dashed, inside the quote. */
    border: 1px dashed var(--line);
    padding: 4px 6px;
  }
  .chrome {
    font-size: 0.9em;
    margin: 6px 0 0;
  }
  .controls {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
    margin-top: 8px;
  }
  .controls form {
    display: flex;
    gap: 6px;
  }
  .answered {
    margin: 8px 0 0;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
</style>
