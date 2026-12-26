// What the editor view shows and asks for (docs/design/web-coediting.md
// §6.5, §9.3, §9.4, §11), kept apart from the component so it can be tested.

import { t } from "../strings";
import type { ProviderState, Refusal } from "./provider";

/** The co-editing socket's address for `path` in `vault`, below the app's base. */
export function collabUrl(base: URL, vault: string, path: string, epoch: string | null): string {
  const url = new URL(`collab?${new URLSearchParams({ vault, path, ...(epoch ? { epoch } : {}) })}`, base);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return url.toString();
}

/** The plain (not upgraded) address of the same request, which answers a refusal as JSON. */
export function probeUrl(base: URL, vault: string, path: string, epoch: string | null): string {
  return new URL(`collab?${new URLSearchParams({ vault, path, ...(epoch ? { epoch } : {}) })}`, base).toString();
}

/** Reads a refusal from the plain answer; `null` when the server would have upgraded (426). */
export async function readRefusal(response: Response): Promise<Refusal | null> {
  if (response.status === 426) return null;
  const parsed = (await response.json().catch(() => null)) as { error?: { code?: string; message?: string } } | null;
  return {
    status: response.status,
    code: parsed?.error?.code ?? "failed",
    message: parsed?.error?.message ?? `${response.status} ${response.statusText}`,
  };
}

const pad = (value: number): string => String(value).padStart(2, "0");

/**
 * Where "Save my version as a copy" puts the text: `<name> (offline copy
 * <date> <time>).md` beside the note (§6.5). The time keeps two copies of
 * one day apart.
 */
export function copyPath(path: string, when: Date, kind: "offline" | "orphan" = "offline"): string {
  const slash = path.lastIndexOf("/");
  const folder = slash < 0 ? "" : path.slice(0, slash + 1);
  const name = path.slice(slash + 1).replace(/\.md$/i, "");
  const stamp = `${when.getFullYear()}-${pad(when.getMonth() + 1)}-${pad(when.getDate())} ${pad(when.getHours())}${pad(when.getMinutes())}`;
  const label = kind === "offline" ? "offline copy" : "copy";
  return `${folder}${name} (${label} ${stamp}).md`;
}

/** Why a connection only reads, in words. */
export function readOnlyReason(state: Pick<ProviderState, "reason" | "holder">): string {
  switch (state.reason) {
    case "held":
      return state.holder?.connector === "app"
        ? t("edit.heldApp")
        : t("edit.held", { connector: connectorName(state.holder?.connector ?? "") });
    case "not_open":
      return t("edit.notOpen");
    case "orphaned":
      return t("edit.orphaned");
    case "log_failed":
      return t("edit.logFailed");
    case "not_coeditable":
      return t("edit.notCoeditable");
    default:
      return t("edit.readOnly");
  }
}

function connectorName(connector: string): string {
  return connector === "hedgedoc" ? "HedgeDoc" : connector || "another editor";
}

export type StatusKind = "ok" | "busy" | "offline" | "read" | "error";

/** The status line: saved, saving, offline with unsaved changes, read only and why, or a refused flush. */
export function statusLine(state: ProviderState, synced: boolean): { kind: StatusKind; text: string } {
  switch (state.connection) {
    case "connecting":
    case "syncing":
      return synced
        ? { kind: "offline", text: offlineText(state.unacked) }
        : { kind: "busy", text: t("edit.connecting") };
    case "offline":
      return { kind: "offline", text: offlineText(state.unacked) };
    case "detached":
      return { kind: "read", text: readOnlyReason(state) };
    case "stale":
      return { kind: "error", text: t("edit.staleStatus") };
    case "closed":
      return { kind: "error", text: closedText(state) };
    case "synced":
      break;
  }
  if (state.mode === "read") return { kind: "read", text: readOnlyReason(state) };
  if (state.error) return { kind: "error", text: t("edit.notSaved", { error: state.error }) };
  if (state.unacked > 0 || !state.saved) return { kind: "busy", text: t("edit.saving") };
  return { kind: "ok", text: t("edit.saved") };
}

function offlineText(unacked: number): string {
  if (unacked === 0) return t("edit.offline");
  return unacked === 1 ? t("edit.offlineOne") : t("edit.offlineMany", { count: unacked });
}

/** Why a connection ended for good. */
export function closedText(state: Pick<ProviderState, "closing" | "refused">): string {
  if (state.refused) return refusalText(state.refused);
  switch (state.closing?.reason) {
    case "deleted":
      return t("edit.deleted");
    case "revoked":
      return t("edit.revoked");
    case "limit":
      return t("edit.limit");
    case "invalid_update":
      return t("edit.invalid");
    case "orphaned":
      return t("edit.orphaned");
    default:
      return t("edit.closed");
  }
}

export function refusalText(refusal: Refusal): string {
  switch (refusal.code) {
    case "not_coeditable":
      return t("edit.tooLarge", { message: refusal.message });
    case "not_found":
      return t("edit.missing");
    case "unauthorized":
      return t("edit.signedOut");
    default:
      return refusal.message;
  }
}

