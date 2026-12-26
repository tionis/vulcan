"use strict";

const PROTOCOL_VERSION = 1;

class VulcanProtocolError extends Error {
  constructor(kind, detail, status) {
    super(detail);
    this.name = "VulcanProtocolError";
    this.kind = kind;
    this.status = status;
  }
}

function normalizeBaseUrl(value) {
  let url;
  try {
    url = new URL(String(value).trim());
  } catch (_) {
    throw new Error("Vulcan endpoint must be an absolute loopback HTTP URL");
  }
  if (url.protocol !== "http:" || !isLoopbackHost(url.hostname)) {
    throw new Error("Vulcan endpoint must use HTTP on a loopback host");
  }
  if (url.username || url.password || url.pathname !== "/" || url.search || url.hash) {
    throw new Error("Vulcan endpoint must contain only a loopback origin and optional port");
  }
  return url.origin;
}

function isLoopbackHost(hostname) {
  if (hostname === "localhost" || hostname === "[::1]" || hostname === "::1") {
    return true;
  }
  const octets = hostname.split(".");
  return octets.length === 4
    && octets[0] === "127"
    && octets.every((octet) => /^\d{1,3}$/.test(octet) && Number(octet) <= 255);
}

function defaultIdempotencyKey() {
  if (globalThis.crypto && typeof globalThis.crypto.randomUUID === "function") {
    return `obsidian-${globalThis.crypto.randomUUID()}`;
  }
  throw new Error("secure random UUID generation is unavailable");
}

class VulcanCompanionClient {
  constructor({ baseUrl, token, request, WebSocketCtor, idempotencyKey = defaultIdempotencyKey }) {
    this.baseUrl = normalizeBaseUrl(baseUrl);
    this.token = String(token || "");
    if (this.token.length < 40 || /[\x00-\x1f\x7f]/.test(this.token)) {
      throw new Error("Vulcan companion token is missing or malformed");
    }
    if (typeof request !== "function") {
      throw new Error("a companion HTTP transport is required");
    }
    this.transport = request;
    this.WebSocketCtor = WebSocketCtor;
    this.idempotencyKey = idempotencyKey;
  }

  async capabilities() {
    const capabilities = await this.request("GET", "/capabilities");
    if (capabilities.protocol_version !== PROTOCOL_VERSION) {
      throw new Error("unsupported companion protocol version");
    }
    return capabilities;
  }

  listWikis(group) {
    const query = group ? `?group=${encodeURIComponent(group)}` : "";
    return this.request("GET", `/vaults${query}`);
  }

  status(wiki) {
    return this.request("GET", `/${segment(wiki)}/sync/status`);
  }

  sync(wiki) {
    return this.request("POST", `/${segment(wiki)}/sync`, undefined, {
      "Idempotency-Key": this.idempotencyKey(),
    });
  }

  pause(wiki) {
    return this.request("POST", `/${segment(wiki)}/sync/pause`, {});
  }

  resume(wiki) {
    return this.request("POST", `/${segment(wiki)}/sync/resume`, {}, {
      "Idempotency-Key": this.idempotencyKey(),
    });
  }

  conflicts(wiki) {
    return this.request("GET", `/${segment(wiki)}/sync/conflicts`);
  }

  conflict(wiki, conflict) {
    return this.request(
      "GET",
      `/${segment(wiki)}/sync/conflicts/${segment(conflict)}`,
    );
  }

  calendarAgenda(wiki, { from, to } = {}) {
    return this.request("GET", `/${segment(wiki)}/calendar/agenda${query({ from, to })}`);
  }

  calendarGenerations(wiki) {
    return this.request("GET", `/${segment(wiki)}/calendar/generations`);
  }

  personPanel(wiki, path, { from, to } = {}) {
    return this.request(
      "GET",
      `/${segment(wiki)}/contacts/person${query({ path, from, to })}`,
    );
  }

  connectEvents({ onSnapshot, onError, onClose }) {
    if (typeof this.WebSocketCtor !== "function") {
      throw new Error("WebSocket event transport is unavailable");
    }
    const url = new URL(this.baseUrl);
    url.protocol = "ws:";
    url.pathname = "/events";
    const socket = new this.WebSocketCtor(url.toString(), [
      "vulcan.v1",
      `vulcan.bearer.${this.token}`,
    ]);
    socket.onmessage = (event) => {
      try {
        const value = JSON.parse(event.data);
        if (value.version !== PROTOCOL_VERSION || value.event !== "state_snapshot") {
          throw new Error("unsupported Vulcan event payload");
        }
        onSnapshot(value);
      } catch (error) {
        if (onError) onError(error);
      }
    };
    socket.onerror = (event) => {
      if (onError) onError(event);
    };
    socket.onclose = (event) => {
      if (onClose) onClose(event);
    };
    return socket;
  }

  async request(method, path, body, extraHeaders = {}) {
    return exchange(this.transport, `${this.baseUrl}${path}`, method, this.token, body, extraHeaders);
  }
}

/** One JSON request with the bearer and protocol headers; non-2xx throws. */
async function exchange(transport, url, method, token, body, extraHeaders = {}) {
  const headers = {
    Authorization: `Bearer ${token}`,
    "Vulcan-Protocol-Version": String(PROTOCOL_VERSION),
    ...extraHeaders,
  };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  let response;
  try {
    response = await transport({
      url,
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch (error) {
    throw new VulcanProtocolError("offline", error.message || String(error), 0);
  }
  const status = Number(response.status);
  let value = response.json;
  if (value === undefined && response.text) {
    try {
      value = JSON.parse(response.text);
    } catch (_) {
      value = undefined;
    }
  }
  if (status < 200 || status >= 300) {
    throw new VulcanProtocolError(
      value && value.kind ? value.kind : "transport",
      value && value.detail ? value.detail : `Vulcan request failed with HTTP ${status}`,
      status,
    );
  }
  if (value === undefined) {
    throw new VulcanProtocolError("transport", "Vulcan returned no JSON body", status);
  }
  return value;
}

const API_TOKEN_PATTERN = /^vat_[0-9A-HJKMNP-TV-Z]{26}_[A-Za-z0-9_-]{40,}$/;

/**
 * The endpoint of a path-limited HTTPS proxy in front of a daemon on another
 * device: an HTTPS origin with an optional path prefix the proxy serves the
 * daemon's routes under. Plain HTTP is accepted only on loopback hosts.
 */
function normalizeRemoteUrl(value) {
  let url;
  try {
    url = new URL(String(value).trim());
  } catch (_) {
    throw new Error("The remote Vulcan endpoint must be an absolute HTTPS URL");
  }
  if (url.protocol !== "https:" && !(url.protocol === "http:" && isLoopbackHost(url.hostname))) {
    throw new Error("The remote Vulcan endpoint must use HTTPS");
  }
  if (url.username || url.password || url.search || url.hash) {
    throw new Error("The remote Vulcan endpoint must not contain credentials, a query, or a fragment");
  }
  return `${url.origin}${url.pathname.replace(/\/+$/, "")}`;
}

function remoteTokenError() {
  return new Error(
    "Remote views need a read-only API token (vat_…) from `vulcan vault token create <wiki> --read-only`; the companion credential never leaves its device",
  );
}

/**
 * The calendar views' reads from a daemon on another device, through the
 * documented path-limited HTTPS proxy (proxy/Caddyfile) with a read-only
 * `vat_` token. It never sends the companion credential and has no write
 * methods: before its first read it asks `GET /capabilities` what its token
 * is, and refuses one broader than a read token of its wiki.
 */
class VulcanRemoteViewsClient {
  constructor({ baseUrl, token, wiki, request }) {
    this.baseUrl = normalizeRemoteUrl(baseUrl);
    this.token = String(token || "").trim();
    if (!API_TOKEN_PATTERN.test(this.token)) throw remoteTokenError();
    this.wiki = String(wiki || "");
    if (!this.wiki) throw new Error("Configure the registered Vulcan wiki ID first");
    if (typeof request !== "function") {
      throw new Error("a companion HTTP transport is required");
    }
    this.transport = request;
    this.checked = null;
  }

  /** Confirms once that the proxy reaches a daemon that sees a read token. */
  verify() {
    if (!this.checked) {
      this.checked = this.checkCredential().catch((error) => {
        this.checked = null;
        throw error;
      });
    }
    return this.checked;
  }

  async checkCredential() {
    let capabilities;
    try {
      capabilities = await this.get("/capabilities");
    } catch (error) {
      if (error.status === 404 && error.kind !== "not_found") {
        throw new VulcanProtocolError(
          "proxy",
          `The proxy at ${this.baseUrl} does not forward /capabilities; configure it as in the companion's proxy/Caddyfile`,
          404,
        );
      }
      throw error;
    }
    if (capabilities.protocol_version !== PROTOCOL_VERSION) {
      throw new Error(`${this.baseUrl} is not a compatible Vulcan daemon`);
    }
    const credential = capabilities.credential;
    if (!credential || typeof credential.scope !== "string") {
      throw new VulcanProtocolError(
        "too_broad",
        "The remote daemon does not report its token's scope; update Vulcan there before using remote views",
        0,
      );
    }
    if (credential.scope !== "read") {
      throw new VulcanProtocolError(
        "too_broad",
        `The remote token is too broad (scope \`${credential.scope}\`); create a read-only one with \`vulcan vault token create ${this.wiki} --read-only\` and revoke this one`,
        0,
      );
    }
    if (credential.wiki_id !== this.wiki) {
      throw new VulcanProtocolError(
        "wrong_wiki",
        `The remote token belongs to wiki \`${credential.wiki_id}\`, not \`${this.wiki}\``,
        0,
      );
    }
    return capabilities;
  }

  async read(path) {
    await this.verify();
    try {
      return await this.get(`/${segment(this.wiki)}${path}`);
    } catch (error) {
      if (error.status === 404 && error.kind !== "not_found") {
        const route = path.split("?")[0];
        throw new VulcanProtocolError(
          "proxy",
          `The proxy at ${this.baseUrl} does not forward /${this.wiki}${route}; add it to the proxy's allowlist`,
          404,
        );
      }
      throw error;
    }
  }

  async get(path) {
    try {
      return await exchange(this.transport, `${this.baseUrl}${path}`, "GET", this.token);
    } catch (error) {
      if (error.kind === "offline") {
        throw new VulcanProtocolError(
          "offline",
          `Cannot reach the Vulcan proxy at ${this.baseUrl}: ${error.message}`,
          0,
        );
      }
      if (error.status === 401) {
        throw new VulcanProtocolError(
          "permission_denied",
          "The remote daemon refused the read-only token; it may be revoked or belong to another device",
          401,
        );
      }
      throw error;
    }
  }

  async calendarAgenda(wiki, { from, to } = {}) {
    this.sameWiki(wiki);
    return this.read(`/calendar/agenda${query({ from, to })}`);
  }

  async calendarGenerations(wiki) {
    this.sameWiki(wiki);
    return this.read("/calendar/generations");
  }

  async personPanel(wiki, path, { from, to } = {}) {
    this.sameWiki(wiki);
    return this.read(`/contacts/person${query({ path, from, to })}`);
  }

  sameWiki(wiki) {
    if (wiki !== this.wiki) throw new Error(`This remote client reads wiki \`${this.wiki}\` only`);
  }
}

function query(values) {
  const pairs = Object.entries(values)
    .filter(([, value]) => value !== undefined && value !== null && value !== "")
    .map(([key, value]) => `${encodeURIComponent(key)}=${encodeURIComponent(String(value))}`);
  return pairs.length ? `?${pairs.join("&")}` : "";
}

function segment(value) {
  const text = String(value || "");
  if (!text) throw new Error("Vulcan resource identifier is required");
  return encodeURIComponent(text);
}

module.exports = {
  PROTOCOL_VERSION,
  VulcanCompanionClient,
  VulcanProtocolError,
  VulcanRemoteViewsClient,
  isLoopbackHost,
  normalizeBaseUrl,
  normalizeRemoteUrl,
};
