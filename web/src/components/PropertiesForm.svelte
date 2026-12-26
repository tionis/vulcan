<script lang="ts">
  // The properties form of the co-editing editor (roadmap 14.1): the
  // note's frontmatter as one control per key, typed by the server
  // (a matched mdbase schema, the vault's property types, else what notes
  // hold) or by the value. Every edit is handed up as the smallest change
  // to the text (lib/collab/frontmatter.ts), which the editor applies to the
  // shared document, so it merges with typing like any keystroke.
  import type { PropertyField } from "../lib/api";
  import {
    inferredType,
    parseFrontmatter,
    removeProperty,
    setProperty,
    type PropertyValue,
    type Scalar,
    type TextChange,
  } from "../lib/collab/frontmatter";
  import { t } from "../lib/strings";

  let {
    text,
    fields,
    disabled,
    onchange,
  }: {
    text: string;
    fields: PropertyField[];
    disabled: boolean;
    onchange: (change: TextChange) => void;
  } = $props();

  const parsed = $derived(parseFrontmatter(text));
  const entries = $derived(parsed?.entries ?? []);
  const typeOf = (key: string, value: PropertyValue | undefined): string => {
    if (value === undefined) return "object";
    return fields.find((field) => field.key === key)?.type ?? inferredType(value);
  };
  const allowed = (key: string): Scalar[] =>
    (fields.find((field) => field.key === key)?.values ?? []).filter(
      (value): value is Scalar =>
        value === null || ["string", "number", "boolean"].includes(typeof value),
    );
  const suggested = $derived(
    fields.filter((field) => field.declared && !entries.some((entry) => entry.key === field.key)),
  );
  const known = $derived(
    fields.map((field) => field.key).filter((key) => !entries.some((entry) => entry.key === key)),
  );

  let newKey = $state("");
  let newItems = $state<Record<string, string>>({});

  function set(key: string, value: PropertyValue): void {
    if (disabled) return;
    const change = setProperty(text, key, value);
    if (change.from !== change.to || change.insert !== "") onchange(change);
  }

  function remove(key: string): void {
    if (disabled) return;
    const change = removeProperty(text, key);
    if (change) onchange(change);
  }

  function blank(type: string): PropertyValue {
    if (type === "list") return [];
    if (type === "checkbox") return false;
    return null;
  }

  function add(key: string): void {
    const name = key.trim();
    if (!name || entries.some((entry) => entry.key === name)) return;
    const type = fields.find((field) => field.key === name)?.type ?? "text";
    set(name, blank(type));
    newKey = "";
  }

  const asList = (value: PropertyValue | undefined): Scalar[] =>
    Array.isArray(value) ? value : value === null || value === undefined ? [] : [value];
  const shown = (value: Scalar): string => (value === null ? "" : String(value));

  function scalarFrom(type: string, input: string): Scalar {
    if (input === "") return null;
    if (type === "number") {
      const number = Number(input);
      return Number.isFinite(number) ? number : input;
    }
    return input;
  }

  function addItem(key: string, value: PropertyValue | undefined): void {
    const item = (newItems[key] ?? "").trim();
    if (!item) return;
    set(key, [...asList(value), item]);
    newItems[key] = "";
  }

  function itemKey(event: KeyboardEvent, key: string, value: PropertyValue | undefined): void {
    if (event.key === "Enter") {
      event.preventDefault();
      addItem(key, value);
    }
  }
</script>

<section class="properties" aria-labelledby="properties-title">
  <h2 id="properties-title">{t("props.title")}</h2>
  {#if entries.length === 0}
    <p class="muted">{t("props.none")}</p>
  {:else}
    <dl>
      {#each entries as entry, index (entry.key)}
        {@const type = typeOf(entry.key, entry.value)}
        {@const id = `prop-${index}`}
        {@const field = fields.find((each) => each.key === entry.key)}
        <div class="row">
          <dt>
            {#if type === "object" || type === "list"}
              <span>{entry.key}</span>
            {:else}
              <label for={id}>{entry.key}</label>
            {/if}
            {#if field?.required}<span class="muted">({t("props.required")})</span>{/if}
          </dt>
          <dd>
            {#if type === "object"}
              <code class="raw">{entry.raw.trimEnd()}</code>
              <span class="muted">{t("props.complex")}</span>
            {:else if type === "checkbox"}
              <input
                {id}
                type="checkbox"
                {disabled}
                checked={entry.value === true}
                onchange={(event) => set(entry.key, event.currentTarget.checked)}
              />
            {:else if type === "list"}
              {@const items = asList(entry.value)}
              <ul class="items" aria-label={entry.key}>
                {#each items as item, at (`${at}/${shown(item)}`)}
                  <li>
                    <span>{shown(item)}</span>
                    <button
                      type="button"
                      class="icon"
                      {disabled}
                      aria-label={t("props.removeItem", { item: shown(item), key: entry.key })}
                      onclick={() => set(entry.key, items.filter((_, other) => other !== at))}>×</button
                    >
                  </li>
                {/each}
                <li>
                  <input
                    type="text"
                    {disabled}
                    aria-label={t("props.addItem", { key: entry.key })}
                    placeholder={t("props.addItemHint")}
                    bind:value={newItems[entry.key]}
                    onkeydown={(event) => itemKey(event, entry.key, entry.value)}
                    onchange={() => addItem(entry.key, entry.value)}
                  />
                </li>
              </ul>
            {:else if allowed(entry.key).length > 0}
              {@const options = allowed(entry.key)}
              {@const current = Array.isArray(entry.value) ? null : (entry.value ?? null)}
              <select
                {id}
                {disabled}
                onchange={(event) => {
                  const index = Number(event.currentTarget.value);
                  set(entry.key, index < 0 ? null : (options[index] ?? null));
                }}
              >
                <option value="-1" selected={current === null}></option>
                {#each options as option, at (at)}
                  <option value={String(at)} selected={option === current}>{shown(option)}</option>
                {/each}
                {#if current !== null && !options.includes(current)}
                  <option value="-2" selected disabled>{shown(current)}</option>
                {/if}
              </select>
            {:else}
              {@const value = Array.isArray(entry.value) ? "" : shown(entry.value ?? null)}
              <input
                {id}
                type={type === "number"
                  ? "number"
                  : type === "date"
                    ? "date"
                    : type === "datetime"
                      ? "datetime-local"
                      : "text"}
                step={type === "number" ? "any" : undefined}
                {disabled}
                value={type === "date" ? value.slice(0, 10) : type === "datetime" ? value.slice(0, 16) : value}
                onchange={(event) => set(entry.key, scalarFrom(type, event.currentTarget.value))}
              />
            {/if}
            <button
              type="button"
              class="icon"
              {disabled}
              aria-label={t("props.remove", { key: entry.key })}
              onclick={() => remove(entry.key)}>×</button
            >
          </dd>
        </div>
      {/each}
    </dl>
  {/if}
  {#if suggested.length > 0}
    <p class="suggested">
      <span class="muted">{t("props.suggested")}</span>
      {#each suggested as field (field.key)}
        <button type="button" class="secondary" {disabled} onclick={() => add(field.key)}>
          {field.key}{#if field.required}*{/if}
        </button>
      {/each}
    </p>
  {/if}
  <form
    class="add"
    onsubmit={(event) => {
      event.preventDefault();
      add(newKey);
    }}
  >
    <input
      type="text"
      list="property-keys"
      {disabled}
      aria-label={t("props.addKey")}
      placeholder={t("props.addKey")}
      bind:value={newKey}
    />
    <datalist id="property-keys">
      {#each known as key (key)}
        <option value={key}></option>
      {/each}
    </datalist>
    <button type="submit" class="secondary" disabled={disabled || !newKey.trim()}>{t("props.add")}</button>
  </form>
</section>

<style>
  .properties {
    margin: 0 0 12px;
    padding: 8px 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  h2 {
    margin: 0 0 8px;
    font-size: 1rem;
  }
  dl {
    display: grid;
    grid-template-columns: minmax(6rem, max-content) 1fr;
    gap: 6px 12px;
    margin: 0 0 8px;
  }
  .row {
    display: contents;
  }
  dt {
    align-self: center;
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  dd {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    min-width: 0;
  }
  dd > input:not([type="checkbox"]),
  dd > select {
    flex: 1;
    min-width: 0;
  }
  .raw {
    flex: 1;
    white-space: pre-wrap;
    font-size: 0.85rem;
  }
  .items {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    flex: 1;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .items li {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 0 0 0 8px;
    border-radius: 999px;
    background: var(--bg-sunken);
  }
  .items li:last-child {
    padding: 0;
    background: none;
  }
  .icon {
    padding: 0 6px;
    border: none;
    background: none;
    color: var(--muted);
    cursor: pointer;
  }
  dd > .icon:last-child {
    margin-left: auto;
  }
  .suggested {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin: 0 0 8px;
  }
  .add {
    display: flex;
    gap: 6px;
  }
</style>
