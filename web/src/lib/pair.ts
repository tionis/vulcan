// Hub pairing's Pair page (docs/design/hub-pairing.md §3, §6): an operator
// types the code an agent shows, sees what the request asks, and approves
// it, possibly narrower, or rejects it. The server decides who may; these
// only call it and shape what it sends.

import { ApiError, appBase } from "./api";

/** A pairing request as `POST hub/api/pair/claim` shows it. */
export interface PairRequest {
  name: string;
  profile: string;
  vault: string;
  /** An expiry preset such as `90d`. */
  expiry: string;
  /** What the requester says it is: self-declared, shown apart. */
  host_label: string | null;
  /** Where the hub saw the request come from, when known. */
  source: string | null;
  /** It came through a proxy the listener does not trust: no address is known. */
  behind_proxy: boolean;
  /** Unix seconds. */
  requested_at: number;
  expires_at: number;
  /** The grant that confirmed the request; `null`: not sponsored. */
  sponsor: string | null;
}

export interface Claimed {
  request: PairRequest;
  /** The profiles the request may be narrowed to, the asked one included. */
  profiles: string[];
  /** The expiry presets no longer than asked. */
  expiries: string[];
}

/** The address of a pairing route under the hub's web API. */
export function pairUrl(base: URL, action: string): URL {
  return new URL(`../hub/api/pair/${action}`, base);
}

async function call<T>(action: string, body: unknown): Promise<T> {
  const response = await fetch(pairUrl(appBase(), action), {
    method: "POST",
    credentials: "same-origin",
    headers: { accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const parsed: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const error = (parsed as { error?: { code?: string; message?: string } } | null)?.error;
    throw new ApiError(
      response.status,
      error?.code ?? "failed",
      error?.message ?? `${response.status} ${response.statusText}`,
    );
  }
  return parsed as T;
}

export const pair = {
  claim: (code: string) => call<Claimed>("claim", { code }),
  approve: (code: string, profile: string, expiry: string) =>
    call<{ approved: true; profile: string; expiry: string }>("approve", { code, profile, expiry }),
  reject: (code: string) => call<{ rejected: true }>("reject", { code }),
};

/**
 * A code as typed, tidied for showing and sending: capitals, no spaces,
 * and the dash after the fourth character (`wdjb mjht` is `WDJB-MJHT`).
 */
export function tidyCode(typed: string): string {
  const bare = typed.replace(/[\s-]/g, "").toUpperCase();
  return bare.length > 4 ? `${bare.slice(0, 4)}-${bare.slice(4)}` : bare;
}

/** Whether a tidied code has the shape of one: eight characters. */
export const completeCode = (code: string): boolean => code.replace(/-/g, "").length === 8;

const EXPIRY_LABELS: Record<string, string> = {
  "1h": "1 hour",
  "1d": "1 day",
  "7d": "7 days",
  "30d": "30 days",
  "90d": "90 days",
  "365d": "1 year",
};

/** An expiry preset as people read it. */
export const expiryLabel = (preset: string): string => EXPIRY_LABELS[preset] ?? preset;
