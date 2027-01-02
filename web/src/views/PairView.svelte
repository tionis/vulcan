<script lang="ts">
  // Hub pairing's Pair page (docs/design/hub-pairing.md §3, §6): an operator
  // types the code an agent's `vulcan hub pair` shows, sees the request in
  // the page's own words (what the hub saw, what is asked, and apart from
  // both what the requester says about itself), and approves it, possibly
  // narrower, or rejects it. The server checks everything again and decides
  // who may; wrong codes lock the form for up to an hour.
  import { onDestroy } from "svelte";
  import { ApiError, signInHref } from "../lib/api";
  import { completeCode, expiryLabel, pair, tidyCode, type Claimed } from "../lib/pair";
  import { formatDate, t } from "../lib/strings";

  let code = $state("");
  let checking = $state(false);
  let deciding = $state(false);
  let claimed = $state<Claimed | null>(null);
  let profile = $state("");
  let expiry = $state("");
  let error = $state<string | null>(null);
  let done = $state<string | null>(null);
  let signIn = $state(false);
  // Closes the card when its request expires.
  let timer: ReturnType<typeof setTimeout> | null = null;
  onDestroy(() => {
    if (timer) clearTimeout(timer);
  });

  function close(message: string): void {
    if (timer) clearTimeout(timer);
    timer = null;
    claimed = null;
    code = "";
    error = message;
  }

  const tidy = $derived(tidyCode(code));

  function explain(caught: unknown): string {
    signIn = caught instanceof ApiError && caught.status === 401;
    if (signIn) return t("pair.signIn");
    if (caught instanceof ApiError) {
      if (caught.status === 404) return t("pair.noSuch");
      if (caught.status === 429) return t("pair.locked");
      if (caught.status === 401 || caught.status === 403) return t("pair.forOperators");
    }
    return t("pair.failed", { message: caught instanceof Error ? caught.message : String(caught) });
  }

  async function show(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (!completeCode(tidy) || checking) return;
    checking = true;
    error = null;
    done = null;
    try {
      claimed = await pair.claim(tidy);
      profile = claimed.request.profile;
      expiry = claimed.request.expiry;
      const left = claimed.request.expires_at * 1000 - Date.now();
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => close(t("pair.expired")), Math.max(left, 0));
    } catch (caught) {
      claimed = null;
      error = explain(caught);
    } finally {
      checking = false;
    }
  }

  async function decide(approve: boolean): Promise<void> {
    if (claimed === null || deciding) return;
    deciding = true;
    error = null;
    const name = claimed.request.name;
    try {
      if (approve) {
        const answer = await pair.approve(tidy, profile, expiry);
        done = t("pair.approved", { name, profile: answer.profile, expiry: expiryLabel(answer.expiry) });
      } else {
        await pair.reject(tidy);
        done = t("pair.rejected", { name });
      }
      if (timer) clearTimeout(timer);
      timer = null;
      claimed = null;
      code = "";
    } catch (caught) {
      // A request gone meanwhile (expired, decided elsewhere) closes the card.
      if (caught instanceof ApiError && caught.status === 404) close(t("pair.expired"));
      else error = explain(caught);
    } finally {
      deciding = false;
    }
  }

  const when = (seconds: number): string => formatDate(seconds * 1000);
  const clock = (seconds: number): string =>
    new Date(seconds * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
</script>

<div class="pair-page">
  <h1 tabindex="-1">{t("pair.title")}</h1>
  <p class="muted">{t("pair.about")}</p>

  {#if claimed === null}
    <form class="code" onsubmit={show}>
      <label>
        <span>{t("pair.code")}</span>
        <input
          name="code"
          bind:value={code}
          placeholder="WDJB-MJHT"
          autocomplete="off"
          autocapitalize="characters"
          spellcheck="false"
          maxlength="12"
        />
      </label>
      <button type="submit" class="button primary" disabled={!completeCode(tidy) || checking}>
        {checking ? t("pair.checking") : t("pair.show")}
      </button>
    </form>
  {/if}

  {#if error}
    <p class="error" role="alert">
      {error}
      {#if signIn}<a href={signInHref()}>{t("pair.signInLink")}</a>{/if}
    </p>
  {/if}
  {#if done}
    <p role="status">{done}</p>
  {/if}

  {#if claimed}
    {@const request = claimed.request}
    <section class="request" aria-labelledby="pair-asks">
      <h2 id="pair-asks">{t("pair.asks")}</h2>
      <dl>
        <dt>{t("pair.name")}</dt>
        <dd class="name"><code>{request.name}</code></dd>
        <dt>{t("pair.profile")}</dt>
        <dd class="profile"><code>{request.profile}</code></dd>
        <dt>{t("pair.vault")}</dt>
        <dd>{request.vault}</dd>
        <dt>{t("pair.expiry")}</dt>
        <dd>{expiryLabel(request.expiry)}</dd>
      </dl>

      <h2>{t("pair.saw")}</h2>
      <dl>
        <dt>{t("pair.requested")}</dt>
        <dd>{when(request.requested_at)}</dd>
        <dt>{t("pair.expires")}</dt>
        <dd class="expires">{clock(request.expires_at)}</dd>
        <dt>{t("pair.source")}</dt>
        <dd class="source">
          {request.source ?? (request.behind_proxy ? t("pair.behindProxy") : t("pair.unknownSource"))}
        </dd>
      </dl>

      <div class="declared">
        <h2>{t("pair.says")}</h2>
        <dl>
          <dt>{t("pair.hostLabel")}</dt>
          <dd class="host"><code>{request.host_label ?? t("pair.noLabel")}</code></dd>
        </dl>
      </div>

      {#if request.sponsor}
        <p class="sponsor">{t("pair.sponsored", { sponsor: request.sponsor })}</p>
      {:else}
        <p class="warning" role="note">{t("pair.notSponsored")}</p>
      {/if}

      <fieldset>
        <legend>{t("pair.narrow")}</legend>
        <label>
          <span>{t("pair.profile")}</span>
          <select name="profile" value={profile} onchange={(event) => (profile = event.currentTarget.value)}>
            {#each claimed.profiles as each (each)}
              <option value={each}>{each}</option>
            {/each}
          </select>
        </label>
        <label>
          <span>{t("pair.expiry")}</span>
          <select name="expiry" value={expiry} onchange={(event) => (expiry = event.currentTarget.value)}>
            {#each claimed.expiries as each (each)}
              <option value={each}>{expiryLabel(each)}</option>
            {/each}
          </select>
        </label>
      </fieldset>

      <div class="actions">
        <button type="button" class="button primary approve" disabled={deciding} onclick={() => decide(true)}>
          {t("pair.approve")}
        </button>
        <button type="button" class="button reject" disabled={deciding} onclick={() => decide(false)}>
          {t("pair.reject")}
        </button>
      </div>
    </section>
  {:else if done}
    <p><button type="button" class="button" onclick={() => (done = null)}>{t("pair.another")}</button></p>
  {/if}
</div>

<style>
  .pair-page {
    max-width: 680px;
  }
  .code {
    display: flex;
    gap: 12px;
    align-items: flex-end;
    flex-wrap: wrap;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  label span {
    font-weight: 600;
    font-size: 0.9rem;
  }
  input,
  select {
    font: inherit;
    padding: 6px 8px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
  }
  input[name="code"] {
    font-family: var(--mono, monospace);
    letter-spacing: 0.1em;
    text-transform: uppercase;
  }
  .request h2 {
    font-size: 1rem;
    margin: 20px 0 6px;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 4px 16px;
    margin: 0;
  }
  dt {
    font-weight: 600;
  }
  dd {
    margin: 0;
  }
  /* What the requester says stands apart from the page's own lines. */
  .declared {
    margin-top: 20px;
    padding: 8px 12px;
    border: 1px dashed var(--line);
    border-radius: 6px;
  }
  .declared h2 {
    margin-top: 0;
    font-style: italic;
  }
  .warning {
    margin-top: 16px;
    font-weight: 600;
  }
  fieldset {
    margin-top: 16px;
    display: flex;
    gap: 16px;
    flex-wrap: wrap;
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  .actions {
    margin-top: 16px;
    display: flex;
    gap: 12px;
  }
  .primary {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
  }
  button:disabled {
    opacity: 0.6;
    cursor: default;
  }
</style>
