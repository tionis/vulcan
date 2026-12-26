"use strict";
var __getOwnPropNames = Object.getOwnPropertyNames;
var __commonJS = (cb, mod) => function __require() {
  try {
    return mod || (0, cb[__getOwnPropNames(cb)[0]])((mod = { exports: {} }).exports, mod), mod.exports;
  } catch (e) {
    throw mod = 0, e;
  }
};

// protocol.js
var require_protocol = __commonJS({
  "protocol.js"(exports2, module2) {
    "use strict";
    var PROTOCOL_VERSION = 1;
    var VulcanProtocolError = class extends Error {
      constructor(kind, detail2, status) {
        super(detail2);
        this.name = "VulcanProtocolError";
        this.kind = kind;
        this.status = status;
      }
    };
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
      return octets.length === 4 && octets[0] === "127" && octets.every((octet) => /^\d{1,3}$/.test(octet) && Number(octet) <= 255);
    }
    function defaultIdempotencyKey() {
      if (globalThis.crypto && typeof globalThis.crypto.randomUUID === "function") {
        return `obsidian-${globalThis.crypto.randomUUID()}`;
      }
      throw new Error("secure random UUID generation is unavailable");
    }
    var VulcanCompanionClient2 = class {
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
        const query2 = group ? `?group=${encodeURIComponent(group)}` : "";
        return this.request("GET", `/vaults${query2}`);
      }
      status(wiki) {
        return this.request("GET", `/${segment(wiki)}/sync/status`);
      }
      sync(wiki) {
        return this.request("POST", `/${segment(wiki)}/sync`, void 0, {
          "Idempotency-Key": this.idempotencyKey()
        });
      }
      pause(wiki) {
        return this.request("POST", `/${segment(wiki)}/sync/pause`, {});
      }
      resume(wiki) {
        return this.request("POST", `/${segment(wiki)}/sync/resume`, {}, {
          "Idempotency-Key": this.idempotencyKey()
        });
      }
      conflicts(wiki) {
        return this.request("GET", `/${segment(wiki)}/sync/conflicts`);
      }
      conflict(wiki, conflict) {
        return this.request(
          "GET",
          `/${segment(wiki)}/sync/conflicts/${segment(conflict)}`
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
          `/${segment(wiki)}/contacts/person${query({ path, from, to })}`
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
          `vulcan.bearer.${this.token}`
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
    };
    async function exchange(transport, url, method, token, body, extraHeaders = {}) {
      const headers = {
        Authorization: `Bearer ${token}`,
        "Vulcan-Protocol-Version": String(PROTOCOL_VERSION),
        ...extraHeaders
      };
      if (body !== void 0) headers["Content-Type"] = "application/json";
      let response;
      try {
        response = await transport({
          url,
          method,
          headers,
          body: body === void 0 ? void 0 : JSON.stringify(body)
        });
      } catch (error) {
        throw new VulcanProtocolError("offline", error.message || String(error), 0);
      }
      const status = Number(response.status);
      let value = response.json;
      if (value === void 0 && response.text) {
        try {
          value = JSON.parse(response.text);
        } catch (_) {
          value = void 0;
        }
      }
      if (status < 200 || status >= 300) {
        throw new VulcanProtocolError(
          value && value.kind ? value.kind : "transport",
          value && value.detail ? value.detail : `Vulcan request failed with HTTP ${status}`,
          status
        );
      }
      if (value === void 0) {
        throw new VulcanProtocolError("transport", "Vulcan returned no JSON body", status);
      }
      return value;
    }
    var API_TOKEN_PATTERN = /^vat_[0-9A-HJKMNP-TV-Z]{26}_[A-Za-z0-9_-]{40,}$/;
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
        "Remote views need a read-only API token (vat_\u2026) from `vulcan vault token create <wiki> --read-only`; the companion credential never leaves its device"
      );
    }
    var VulcanRemoteViewsClient2 = class {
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
              404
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
            0
          );
        }
        if (credential.scope !== "read") {
          throw new VulcanProtocolError(
            "too_broad",
            `The remote token is too broad (scope \`${credential.scope}\`); create a read-only one with \`vulcan vault token create ${this.wiki} --read-only\` and revoke this one`,
            0
          );
        }
        if (credential.wiki_id !== this.wiki) {
          throw new VulcanProtocolError(
            "wrong_wiki",
            `The remote token belongs to wiki \`${credential.wiki_id}\`, not \`${this.wiki}\``,
            0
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
              404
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
              0
            );
          }
          if (error.status === 401) {
            throw new VulcanProtocolError(
              "permission_denied",
              "The remote daemon refused the read-only token; it may be revoked or belong to another device",
              401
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
    };
    function query(values) {
      const pairs = Object.entries(values).filter(([, value]) => value !== void 0 && value !== null && value !== "").map(([key, value]) => `${encodeURIComponent(key)}=${encodeURIComponent(String(value))}`);
      return pairs.length ? `?${pairs.join("&")}` : "";
    }
    function segment(value) {
      const text = String(value || "");
      if (!text) throw new Error("Vulcan resource identifier is required");
      return encodeURIComponent(text);
    }
    module2.exports = {
      PROTOCOL_VERSION,
      VulcanCompanionClient: VulcanCompanionClient2,
      VulcanProtocolError,
      VulcanRemoteViewsClient: VulcanRemoteViewsClient2,
      isLoopbackHost,
      normalizeBaseUrl,
      normalizeRemoteUrl
    };
  }
});

// core.js
var require_core = __commonJS({
  "core.js"(exports2, module2) {
    "use strict";
    var DEFAULT_SETTINGS2 = Object.freeze({
      baseUrl: "http://127.0.0.1:3210",
      wikiId: "",
      remoteViewsUrl: "",
      syncOnSave: false,
      saveDebounceMs: 1500,
      eventStream: true,
      notifyOnFailure: true,
      networkFailureNotifications: "immediate",
      networkFailureCount: 3,
      networkFailureMinutes: 15
    });
    var MAX_FAILURE_DETAIL_CHARS = 240;
    var BUSY_STATES = /* @__PURE__ */ new Set([
      "capture_pending",
      "capturing",
      "captured_unpushed",
      "fetching",
      "fetched",
      "merging",
      "pushing",
      "applying"
    ]);
    function sanitizeSettings2(value) {
      const input = value && typeof value === "object" ? value : {};
      const debounce = Number(input.saveDebounceMs);
      return {
        baseUrl: typeof input.baseUrl === "string" ? input.baseUrl : DEFAULT_SETTINGS2.baseUrl,
        wikiId: typeof input.wikiId === "string" ? input.wikiId : "",
        remoteViewsUrl: typeof input.remoteViewsUrl === "string" ? input.remoteViewsUrl.trim() : "",
        syncOnSave: input.syncOnSave === true,
        saveDebounceMs: Number.isFinite(debounce) ? Math.min(6e4, Math.max(250, Math.round(debounce))) : DEFAULT_SETTINGS2.saveDebounceMs,
        eventStream: input.eventStream !== false,
        notifyOnFailure: input.notifyOnFailure !== false,
        networkFailureNotifications: ["immediate", "ignore", "count", "duration"].includes(input.networkFailureNotifications) ? input.networkFailureNotifications : DEFAULT_SETTINGS2.networkFailureNotifications,
        networkFailureCount: boundedInteger(input.networkFailureCount, 2, 100, DEFAULT_SETTINGS2.networkFailureCount),
        networkFailureMinutes: boundedInteger(input.networkFailureMinutes, 1, 1440, DEFAULT_SETTINGS2.networkFailureMinutes)
      };
    }
    function boundedInteger(value, minimum, maximum, fallback) {
      if (value === "" || value === null || value === void 0) return fallback;
      const number = Number(value);
      return Number.isFinite(number) ? Math.min(maximum, Math.max(minimum, Math.round(number))) : fallback;
    }
    function boundedFailureDetail(value) {
      const detail2 = typeof value === "string" ? value.replace(/\s+/g, " ").trim() : "";
      if (!detail2) return "Open synchronization status for details.";
      if (detail2.length <= MAX_FAILURE_DETAIL_CHARS) return detail2;
      return `${detail2.slice(0, MAX_FAILURE_DETAIL_CHARS - 1)}\u2026`;
    }
    function syncFailureAlert(status) {
      if (!status || typeof status !== "object") return null;
      const job = status.job;
      if (job && typeof job === "object" && job.state === "failed" && typeof job.id === "string" && job.id) {
        const error = job.error && typeof job.error === "object" ? job.error : {};
        const category = typeof error.category === "string" && error.category ? ` (${error.category.replaceAll("_", " ")})` : "";
        return {
          key: `job:${job.id}`,
          network: error.category === "network",
          message: `Vulcan sync failed${category}${error.retryable ? " (retryable)" : ""}: ${boundedFailureDetail(error.message || status.detail)}`
        };
      }
      if (job && typeof job === "object") return null;
      if (status.state !== "error") return null;
      const transactionId = typeof status.transaction_id === "string" && status.transaction_id ? status.transaction_id : `${status.wiki_id || "unknown"}:${boundedFailureDetail(status.detail)}`;
      return {
        key: `transaction:${transactionId}`,
        network: false,
        message: `Vulcan synchronization failed: ${boundedFailureDetail(status.detail)}`
      };
    }
    var SyncFailureAlertTracker2 = class {
      constructor(limit = 64, now = Date.now) {
        this.limit = Math.max(1, limit);
        this.now = now;
        this.seen = /* @__PURE__ */ new Set();
        this.order = [];
        this.networkKeys = /* @__PURE__ */ new Set();
        this.networkSince = null;
        this.networkNotified = false;
        this.policy = null;
      }
      observe(status, settings = DEFAULT_SETTINGS2) {
        const policy = `${settings.notifyOnFailure}:${settings.networkFailureNotifications}:${settings.networkFailureCount}:${settings.networkFailureMinutes}`;
        if (policy !== this.policy) {
          this.resetNetwork();
          this.policy = policy;
        }
        const alert = syncFailureAlert(status);
        if (!alert) {
          if (!status || !status.job || ["succeeded", "conflicted", "paused", "cancelled"].includes(status.job.state)) {
            this.resetNetwork();
          }
          return null;
        }
        if (!alert.network) this.resetNetwork();
        if (!settings.notifyOnFailure) return null;
        const alreadySeen = this.seen.has(alert.key);
        if (alreadySeen && (!alert.network || settings.networkFailureNotifications !== "duration")) return null;
        if (!alreadySeen) {
          this.seen.add(alert.key);
          this.order.push(alert.key);
          if (this.order.length > this.limit) this.seen.delete(this.order.shift());
        }
        if (alert.network) {
          if (this.networkSince === null) this.networkSince = this.now();
          if (settings.networkFailureNotifications === "count" && !this.networkNotified) {
            this.networkKeys.add(alert.key);
          }
          switch (settings.networkFailureNotifications) {
            case "ignore":
              return null;
            case "count":
              if (this.networkNotified || this.networkKeys.size < settings.networkFailureCount) return null;
              break;
            case "duration":
              if (this.networkNotified || this.now() - this.networkSince < settings.networkFailureMinutes * 6e4) return null;
              break;
            default:
              return alreadySeen ? null : alert;
          }
          this.networkNotified = true;
          const context = settings.networkFailureNotifications === "count" ? ` after ${this.networkKeys.size} consecutive network failures` : ` for at least ${settings.networkFailureMinutes} minute${settings.networkFailureMinutes === 1 ? "" : "s"}`;
          return { ...alert, message: `${alert.message}${context}` };
        }
        return alert;
      }
      resetNetwork() {
        this.networkKeys.clear();
        this.networkSince = null;
        this.networkNotified = false;
      }
    };
    function statusPresentation2(status) {
      const state = status && typeof status.state === "string" ? status.state : "unknown";
      const conflicts = Number(status && status.unresolved_conflicts) || 0;
      const labels = {
        clean: "Vulcan: synced",
        dirty: "Vulcan: changes pending",
        paused: "Vulcan: paused",
        offline: "Vulcan: offline",
        conflicted: `Vulcan: ${conflicts || ""} conflict${conflicts === 1 ? "" : "s"}`.replace("  ", " "),
        error: "Vulcan: error",
        unknown: "Vulcan: not configured"
      };
      return {
        state,
        busy: BUSY_STATES.has(state),
        label: labels[state] || `Vulcan: ${state.replaceAll("_", " ")}`
      };
    }
    var SaveSyncCoordinator2 = class {
      constructor({ delayMs, status, sync, onError, setTimer = setTimeout, clearTimer = clearTimeout }) {
        this.delayMs = delayMs;
        this.status = status;
        this.sync = sync;
        this.onError = onError || (() => {
        });
        this.setTimer = setTimer;
        this.clearTimer = clearTimer;
        this.timer = null;
        this.running = false;
        this.pending = false;
        this.disposed = false;
      }
      notifySave() {
        if (this.disposed) return;
        this.pending = true;
        if (this.timer !== null) this.clearTimer(this.timer);
        this.timer = this.setTimer(() => {
          this.timer = null;
          void this.flush();
        }, this.delayMs);
      }
      async flush() {
        if (this.disposed || this.running || !this.pending) return false;
        this.pending = false;
        this.running = true;
        try {
          const status = await this.status();
          const state = statusPresentation2(status).state;
          if (BUSY_STATES.has(state) || state === "paused" || state === "conflicted") {
            return false;
          }
          await this.sync();
          return true;
        } catch (error) {
          this.onError(error);
          return false;
        } finally {
          this.running = false;
          if (this.pending && !this.disposed) this.notifySave();
        }
      }
      dispose() {
        this.disposed = true;
        this.pending = false;
        if (this.timer !== null) this.clearTimer(this.timer);
        this.timer = null;
      }
    };
    function describeTime(time) {
      if (!time) return "";
      if (time.kind === "date") return time.value;
      const local = time.local || time.value || "";
      return local.replace("T", " ").slice(0, 16);
    }
    function groupByDay(occurrences) {
      const days = /* @__PURE__ */ new Map();
      for (const row of occurrences || []) {
        const start = describeTime(row.start);
        const day = start.slice(0, 10);
        if (!days.has(day)) days.set(day, []);
        days.get(day).push({
          time: row.all_day ? "all day" : start.slice(11, 16),
          title: row.summary || "(untitled event)",
          source: row.source,
          location: row.location || ""
        });
      }
      return [...days.entries()];
    }
    function staleSources(agenda) {
      return (agenda.sources || []).filter((source) => source.refreshed_unix_seconds === null || source.refreshed_unix_seconds === void 0).map((source) => source.source);
    }
    var GenerationWatcher = class {
      constructor() {
        this.key = null;
      }
      observe(response) {
        const key = (response && response.sources || []).map((source) => `${source.source}:${source.generation}`).sort().join("\n");
        const changed = this.key !== null && this.key !== key;
        this.key = key;
        return changed;
      }
      reset() {
        this.key = null;
      }
    };
    module2.exports = {
      GenerationWatcher,
      describeTime,
      groupByDay,
      staleSources,
      BUSY_STATES,
      DEFAULT_SETTINGS: DEFAULT_SETTINGS2,
      SaveSyncCoordinator: SaveSyncCoordinator2,
      SyncFailureAlertTracker: SyncFailureAlertTracker2,
      sanitizeSettings: sanitizeSettings2,
      syncFailureAlert,
      statusPresentation: statusPresentation2
    };
  }
});

// views.js
var require_views = __commonJS({
  "views.js"(exports2, module2) {
    "use strict";
    var { ItemView } = require("obsidian");
    var { GenerationWatcher, groupByDay, staleSources } = require_core();
    var AGENDA_VIEW2 = "vulcan-agenda";
    var PERSON_VIEW2 = "vulcan-person";
    var LIVE_POLL_MS = 15e3;
    var VulcanCalendarView = class extends ItemView {
      constructor(leaf, plugin) {
        super(leaf);
        this.plugin = plugin;
        this.generations = new GenerationWatcher();
      }
      async onOpen() {
        this.registerInterval(window.setInterval(() => void this.poll(), LIVE_POLL_MS));
        await this.refresh();
      }
      /** Records the generations the next render reads, before reading it. */
      async seedGenerations(client) {
        this.generations.reset();
        try {
          this.generations.observe(await client.calendarGenerations(this.plugin.settings.wikiId));
        } catch (_) {
        }
      }
      async poll() {
        if (this.polling) return;
        this.polling = true;
        try {
          const client = await this.plugin.viewClient();
          const response = await client.calendarGenerations(this.plugin.settings.wikiId);
          if (this.generations.observe(response)) await this.refresh();
        } catch (_) {
        } finally {
          this.polling = false;
        }
      }
      renderError(error) {
        this.contentEl.empty();
        this.contentEl.createEl("p", { text: `Vulcan: ${error.message || error}` });
      }
      renderOccurrences(container, occurrences) {
        const days = groupByDay(occurrences);
        if (!days.length) {
          container.createEl("p", { text: "No events." });
          return;
        }
        for (const [day, rows] of days) {
          container.createEl("h4", { text: day });
          const list = container.createEl("ul");
          for (const row of rows) {
            const item = list.createEl("li");
            item.createSpan({ text: `${row.time} ${row.title}` });
            item.createSpan({ cls: "vulcan-calendar-source", text: ` \xB7 ${row.source}` });
            if (row.location) item.createSpan({ cls: "vulcan-calendar-location", text: ` \xB7 ${row.location}` });
          }
        }
      }
    };
    var VulcanAgendaView2 = class extends VulcanCalendarView {
      getViewType() {
        return AGENDA_VIEW2;
      }
      getDisplayText() {
        return "Vulcan agenda";
      }
      getIcon() {
        return "calendar-days";
      }
      async refresh() {
        try {
          const client = await this.plugin.viewClient();
          await this.seedGenerations(client);
          const agenda = await client.calendarAgenda(this.plugin.settings.wikiId);
          this.contentEl.empty();
          this.contentEl.createEl("h3", { text: "Agenda" });
          const stale = staleSources(agenda);
          if (stale.length) {
            this.contentEl.createEl("p", {
              cls: "vulcan-calendar-note",
              text: `Not yet refreshed on this device: ${stale.join(", ")}`
            });
          }
          this.renderOccurrences(this.contentEl, agenda.occurrences);
        } catch (error) {
          this.renderError(error);
        }
      }
    };
    var VulcanPersonView2 = class extends VulcanCalendarView {
      getViewType() {
        return PERSON_VIEW2;
      }
      getDisplayText() {
        return "Vulcan person";
      }
      getIcon() {
        return "contact";
      }
      async refresh() {
        const file = this.app.workspace.getActiveFile();
        this.contentEl.empty();
        if (!file || file.extension !== "md") {
          this.contentEl.createEl("p", { text: "Open a note about a person." });
          return;
        }
        try {
          const client = await this.plugin.viewClient();
          await this.seedGenerations(client);
          const panel = await client.personPanel(this.plugin.settings.wikiId, file.path);
          this.contentEl.empty();
          this.contentEl.createEl("h3", { text: file.basename });
          if (!panel.contacts.length) {
            this.contentEl.createEl("p", { text: "No matching contact in the vault's address books." });
          }
          for (const contact of panel.contacts) {
            const box = this.contentEl.createDiv({ cls: "vulcan-person-contact" });
            box.createEl("strong", { text: contact.formatted_name || contact.uid || "Contact" });
            box.createSpan({ cls: "vulcan-calendar-source", text: ` \xB7 ${contact.source}` });
            const lines = [
              ...(contact.emails || []).map((email) => email.value),
              ...(contact.phones || []).map((phone) => phone.value),
              ...contact.organization || []
            ];
            const list = box.createEl("ul");
            for (const line of lines) list.createEl("li", { text: line });
          }
          this.contentEl.createEl("h4", { text: "Upcoming" });
          this.renderOccurrences(this.contentEl, panel.events);
        } catch (error) {
          this.renderError(error);
        }
      }
    };
    module2.exports = {
      LIVE_POLL_MS,
      AGENDA_VIEW: AGENDA_VIEW2,
      PERSON_VIEW: PERSON_VIEW2,
      VulcanAgendaView: VulcanAgendaView2,
      VulcanPersonView: VulcanPersonView2
    };
  }
});

// plugin.js
var {
  Modal,
  Notice,
  Plugin,
  PluginSettingTab,
  Setting,
  requestUrl
} = require("obsidian");
var { VulcanCompanionClient, VulcanRemoteViewsClient } = require_protocol();
var {
  AGENDA_VIEW,
  PERSON_VIEW,
  VulcanAgendaView,
  VulcanPersonView
} = require_views();
var {
  DEFAULT_SETTINGS,
  SaveSyncCoordinator,
  SyncFailureAlertTracker,
  sanitizeSettings,
  statusPresentation
} = require_core();
var TOKEN_SECRET_ID = "vulcan-companion-token";
var REMOTE_VIEWS_TOKEN_SECRET_ID = "vulcan-remote-views-token";
var EVENT_RECONNECT_MS = 5e3;
module.exports = class VulcanCompanionPlugin extends Plugin {
  async onload() {
    this.settings = sanitizeSettings(await this.loadData());
    this.failureAlerts = new SyncFailureAlertTracker();
    this.status = null;
    this.eventSocket = null;
    this.eventReconnectTimer = null;
    this.statusEl = this.addStatusBarItem();
    this.statusEl.addClass("vulcan-companion-status");
    this.statusEl.onClickEvent(() => void this.showStatus());
    this.renderStatus();
    this.addRibbonIcon("refresh-cw", "Synchronize with Vulcan", () => void this.syncNow());
    this.addCommand({
      id: "sync-now",
      name: "Synchronize now",
      callback: () => void this.syncNow()
    });
    this.addCommand({
      id: "show-status",
      name: "Show synchronization status",
      callback: () => void this.showStatus()
    });
    this.addCommand({
      id: "review-conflicts",
      name: "Review synchronization conflicts",
      callback: () => void this.reviewConflicts()
    });
    this.addCommand({
      id: "pause-sync",
      name: "Pause automatic synchronization",
      callback: () => void this.pauseSync()
    });
    this.addCommand({
      id: "resume-sync",
      name: "Resume automatic synchronization",
      callback: () => void this.resumeSync()
    });
    this.addSettingTab(new VulcanSettingTab(this.app, this));
    this.registerView(AGENDA_VIEW, (leaf) => new VulcanAgendaView(leaf, this));
    this.registerView(PERSON_VIEW, (leaf) => new VulcanPersonView(leaf, this));
    this.addCommand({
      id: "open-agenda",
      name: "Open calendar agenda",
      callback: () => void this.openView(AGENDA_VIEW)
    });
    this.addCommand({
      id: "open-person",
      name: "Open person panel",
      callback: () => void this.openView(PERSON_VIEW)
    });
    this.registerEvent(this.app.workspace.on("active-leaf-change", () => {
      for (const leaf of this.app.workspace.getLeavesOfType(PERSON_VIEW)) {
        void leaf.view.refresh();
      }
    }));
    this.rebuildSaveCoordinator();
    this.registerEvent(this.app.vault.on("modify", () => {
      if (this.settings.syncOnSave) this.saveCoordinator.notifySave();
    }));
    this.registerInterval(window.setInterval(() => void this.refreshStatus(false), 3e4));
    this.app.workspace.onLayoutReady(() => {
      void this.refreshStatus(false);
      this.reconnectEvents();
    });
  }
  async openView(type) {
    const existing = this.app.workspace.getLeavesOfType(type)[0];
    const leaf = existing || this.app.workspace.getRightLeaf(false);
    if (!existing) await leaf.setViewState({ type, active: true });
    this.app.workspace.revealLeaf(leaf);
    if (leaf.view && typeof leaf.view.refresh === "function") await leaf.view.refresh();
  }
  onunload() {
    if (this.saveCoordinator) this.saveCoordinator.dispose();
    this.closeEvents();
  }
  async saveSettings() {
    this.settings = sanitizeSettings(this.settings);
    await this.saveData(this.settings);
    this.rebuildSaveCoordinator();
    this.closeEvents();
    this.reconnectEvents();
    await this.refreshStatus(false);
  }
  async client() {
    const token = this.app.secretStorage.getSecret(TOKEN_SECRET_ID);
    if (!token) {
      throw new Error("Configure the device-local Vulcan companion token first");
    }
    if (!this.settings.wikiId) {
      throw new Error("Configure the registered Vulcan wiki ID first");
    }
    return new VulcanCompanionClient({
      baseUrl: this.settings.baseUrl,
      token,
      request: obsidianRequest,
      WebSocketCtor: globalThis.WebSocket
    });
  }
  /**
   * The client the calendar views read through: the loopback daemon, or,
   * with a remote endpoint configured, the path-limited proxy in front of a
   * daemon elsewhere with the read-only token. The remote client is kept
   * while its settings stay the same, so it checks its token once.
   */
  async viewClient() {
    if (!this.settings.remoteViewsUrl) return this.client();
    const token = this.app.secretStorage.getSecret(REMOTE_VIEWS_TOKEN_SECRET_ID);
    if (!token) {
      throw new Error("Store a read-only API token for the remote endpoint first");
    }
    const key = `${this.settings.remoteViewsUrl}
${this.settings.wikiId}
${token}`;
    if (!this.remoteViews || this.remoteViews.key !== key) {
      this.remoteViews = {
        key,
        client: new VulcanRemoteViewsClient({
          baseUrl: this.settings.remoteViewsUrl,
          token,
          wiki: this.settings.wikiId,
          request: obsidianRequest
        })
      };
    }
    return this.remoteViews.client;
  }
  rebuildSaveCoordinator() {
    if (this.saveCoordinator) this.saveCoordinator.dispose();
    this.saveCoordinator = new SaveSyncCoordinator({
      delayMs: this.settings.saveDebounceMs,
      status: async () => {
        const client = await this.client();
        return client.status(this.settings.wikiId);
      },
      sync: async () => {
        const client = await this.client();
        await client.sync(this.settings.wikiId);
        await this.refreshStatus(false);
      },
      onError: (error) => this.handleError(error, false)
    });
  }
  async requestEditorSave() {
    this.app.commands.executeCommandById("editor:save-file");
    await new Promise((resolve) => window.setTimeout(resolve, 75));
  }
  async syncNow() {
    try {
      await this.requestEditorSave();
      const client = await this.client();
      const report = await client.sync(this.settings.wikiId);
      new Notice(`Vulcan synchronization queued${jobSuffix(report)}`);
      await this.refreshStatus(false);
    } catch (error) {
      this.handleError(error, true);
    }
  }
  async pauseSync() {
    try {
      const client = await this.client();
      await client.pause(this.settings.wikiId);
      new Notice("Vulcan automatic synchronization paused");
      await this.refreshStatus(false);
    } catch (error) {
      this.handleError(error, true);
    }
  }
  async resumeSync() {
    try {
      const client = await this.client();
      const report = await client.resume(this.settings.wikiId);
      new Notice(`Vulcan synchronization resumed${jobSuffix(report)}`);
      await this.refreshStatus(false);
    } catch (error) {
      this.handleError(error, true);
    }
  }
  async refreshStatus(notify) {
    try {
      const client = await this.client();
      this.applyStatus(await client.status(this.settings.wikiId));
      if (notify) new StatusModal(this.app, this.status).open();
      return this.status;
    } catch (error) {
      this.status = { state: "offline", detail: error.message || String(error) };
      this.renderStatus();
      if (notify) this.handleError(error, true);
      return null;
    }
  }
  async showStatus() {
    await this.refreshStatus(true);
  }
  async reviewConflicts() {
    try {
      const client = await this.client();
      const report = await client.conflicts(this.settings.wikiId);
      new ConflictListModal(this.app, this, client, report).open();
    } catch (error) {
      this.handleError(error, true);
    }
  }
  renderStatus() {
    const presentation = statusPresentation(this.status);
    this.statusEl.setText(presentation.label);
    this.statusEl.setAttr("data-state", presentation.state);
    this.statusEl.setAttr("aria-label", "Open Vulcan synchronization status");
  }
  applyStatus(status) {
    this.status = status;
    this.renderStatus();
    const alert = this.failureAlerts.observe(status, this.settings);
    if (alert) new Notice(alert.message);
  }
  reconnectEvents() {
    if (!this.settings.eventStream || this.eventSocket || this.eventReconnectTimer) return;
    void this.client().then((client) => {
      if (!this.settings.eventStream || this.eventSocket) return;
      this.eventSocket = client.connectEvents({
        onSnapshot: (snapshot) => {
          const status = snapshot.statuses.find((entry) => entry.wiki_id === this.settings.wikiId);
          if (status) this.applyStatus(status);
        },
        onError: () => {
        },
        onClose: () => {
          this.eventSocket = null;
          this.scheduleEventReconnect();
        }
      });
    }).catch(() => this.scheduleEventReconnect());
  }
  scheduleEventReconnect() {
    if (!this.settings.eventStream || this.eventReconnectTimer) return;
    this.eventReconnectTimer = window.setTimeout(() => {
      this.eventReconnectTimer = null;
      this.reconnectEvents();
    }, EVENT_RECONNECT_MS);
  }
  closeEvents() {
    if (this.eventReconnectTimer) window.clearTimeout(this.eventReconnectTimer);
    this.eventReconnectTimer = null;
    const socket = this.eventSocket;
    this.eventSocket = null;
    if (socket) {
      socket.onclose = null;
      socket.close();
    }
  }
  handleError(error, notify) {
    console.error("Vulcan companion operation failed", error);
    if (notify) new Notice(`Vulcan: ${error.message || String(error)}`);
  }
};
var VulcanSettingTab = class extends PluginSettingTab {
  constructor(app, plugin) {
    super(app, plugin);
    this.plugin = plugin;
    this.pendingToken = "";
    this.pendingRemoteToken = "";
  }
  display() {
    const { containerEl } = this;
    containerEl.empty();
    containerEl.createEl("h2", { text: "Vulcan companion" });
    containerEl.createEl("p", {
      text: "Only non-secret preferences are stored in plugin data. The bearer token uses Obsidian's device-local SecretStorage."
    });
    new Setting(containerEl).setName("Daemon endpoint").setDesc("Loopback origin returned by `vulcan daemon companion --output json`.").addText((text) => text.setPlaceholder(DEFAULT_SETTINGS.baseUrl).setValue(this.plugin.settings.baseUrl).onChange(async (value) => {
      this.plugin.settings.baseUrl = value.trim();
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Wiki ID").setDesc("The device-local registered wiki ID to control.").addText((text) => text.setPlaceholder("personal").setValue(this.plugin.settings.wikiId).onChange(async (value) => {
      this.plugin.settings.wikiId = value.trim();
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Companion token").setDesc("Paste the token from `vulcan daemon companion --reveal-token --output json`.").addText((text) => {
      text.inputEl.type = "password";
      text.setPlaceholder(this.app.secretStorage.getSecret(TOKEN_SECRET_ID) ? "Token stored" : "Paste token");
      text.onChange((value) => {
        this.pendingToken = value;
      });
    }).addButton((button) => button.setButtonText("Store on device").onClick(async () => {
      if (!this.pendingToken) {
        new Notice("Paste a token before storing it");
        return;
      }
      this.app.secretStorage.setSecret(TOKEN_SECRET_ID, this.pendingToken.trim());
      this.pendingToken = "";
      new Notice("Vulcan token stored in Obsidian SecretStorage");
      this.plugin.closeEvents();
      this.plugin.reconnectEvents();
      this.display();
    })).addButton((button) => button.setButtonText("Clear").setWarning().onClick(() => {
      this.app.secretStorage.setSecret(TOKEN_SECRET_ID, "");
      this.pendingToken = "";
      this.plugin.closeEvents();
      new Notice("Vulcan token cleared");
      this.display();
    }));
    new Setting(containerEl).setName("Synchronize after saves").setDesc("Debounce completed vault writes and enqueue the daemon's ordinary finite sync transaction.").addToggle((toggle) => toggle.setValue(this.plugin.settings.syncOnSave).onChange(async (value) => {
      this.plugin.settings.syncOnSave = value;
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Save debounce (milliseconds)").setDesc("Wait between 250 and 60000 ms after the last saved vault change.").addText((text) => text.setValue(String(this.plugin.settings.saveDebounceMs)).onChange(async (value) => {
      this.plugin.settings.saveDebounceMs = Number(value);
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Live status events").setDesc("Use the authenticated Vulcan WebSocket snapshot stream; periodic status refresh remains enabled.").addToggle((toggle) => toggle.setValue(this.plugin.settings.eventStream).onChange(async (value) => {
      this.plugin.settings.eventStream = value;
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Notify on failed synchronization").setDesc("Show notices for failed daemon jobs and retained failed transactions. The status dialog always retains failure details.").addToggle((toggle) => toggle.setValue(this.plugin.settings.notifyOnFailure).onChange(async (value) => {
      this.plugin.settings.notifyOnFailure = value;
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Network failure notices").setDesc("Choose when repeated network failures warrant a notice. Other sync failures are shown immediately.").addDropdown((dropdown) => dropdown.addOption("immediate", "Every failed job").addOption("ignore", "Never").addOption("count", "After a failure count").addOption("duration", "After a duration").setValue(this.plugin.settings.networkFailureNotifications).onChange(async (value) => {
      this.plugin.settings.networkFailureNotifications = value;
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Network failure count").setDesc("Show one notice after this many distinct consecutive failed network jobs (2\u2013100).").addText((text) => text.setValue(String(this.plugin.settings.networkFailureCount)).onChange(async (value) => {
      this.plugin.settings.networkFailureCount = value;
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Network failure duration (minutes)").setDesc("Show one notice after a network failure remains unresolved this long (1\u20131440 minutes).").addText((text) => text.setValue(String(this.plugin.settings.networkFailureMinutes)).onChange(async (value) => {
      this.plugin.settings.networkFailureMinutes = value;
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Test connection").addButton((button) => button.setButtonText("Test").onClick(async () => {
      try {
        const client = await this.plugin.client();
        await client.capabilities();
        await this.plugin.refreshStatus(false);
        new Notice("Connected to the Vulcan daemon");
      } catch (error) {
        this.plugin.handleError(error, true);
      }
    }));
    containerEl.createEl("h3", { text: "Remote calendar views" });
    containerEl.createEl("p", {
      text: "To show the agenda and person panel from a daemon on another device, put the path-limited HTTPS proxy from the companion's proxy/Caddyfile in front of it and store a read-only API token here. Leave the endpoint empty to use the loopback daemon above."
    });
    new Setting(containerEl).setName("Remote endpoint").setDesc("HTTPS URL of the proxy, optionally with the path prefix it serves Vulcan under.").addText((text) => text.setPlaceholder("https://vulcan.example.com").setValue(this.plugin.settings.remoteViewsUrl).onChange(async (value) => {
      this.plugin.settings.remoteViewsUrl = value.trim();
      await this.plugin.saveSettings();
    }));
    new Setting(containerEl).setName("Read-only API token").setDesc("Paste the token from `vulcan vault token create <wiki> --read-only` on the daemon's device. Never the companion token.").addText((text) => {
      text.inputEl.type = "password";
      text.setPlaceholder(this.app.secretStorage.getSecret(REMOTE_VIEWS_TOKEN_SECRET_ID) ? "Token stored" : "Paste token");
      text.onChange((value) => {
        this.pendingRemoteToken = value;
      });
    }).addButton((button) => button.setButtonText("Store on device").onClick(() => {
      const token = (this.pendingRemoteToken || "").trim();
      if (!token.startsWith("vat_")) {
        new Notice("Paste a read-only API token (vat_\u2026), not the companion token");
        return;
      }
      this.app.secretStorage.setSecret(REMOTE_VIEWS_TOKEN_SECRET_ID, token);
      this.pendingRemoteToken = "";
      new Notice("Read-only token stored in Obsidian SecretStorage");
      this.display();
    })).addButton((button) => button.setButtonText("Clear").setWarning().onClick(() => {
      this.app.secretStorage.setSecret(REMOTE_VIEWS_TOKEN_SECRET_ID, "");
      this.pendingRemoteToken = "";
      new Notice("Read-only token cleared");
      this.display();
    }));
    new Setting(containerEl).setName("Test remote views").addButton((button) => button.setButtonText("Test").onClick(async () => {
      try {
        if (!this.plugin.settings.remoteViewsUrl) throw new Error("Configure the remote endpoint first");
        const client = await this.plugin.viewClient();
        await client.verify();
        await client.calendarGenerations(this.plugin.settings.wikiId);
        new Notice("Remote calendar views are reachable with a read-only token");
      } catch (error) {
        this.plugin.handleError(error, true);
      }
    }));
  }
};
var StatusModal = class extends Modal {
  constructor(app, status) {
    super(app);
    this.status = status;
  }
  onOpen() {
    this.contentEl.createEl("h2", { text: "Vulcan synchronization" });
    const presentation = statusPresentation(this.status);
    this.contentEl.createEl("p", { text: presentation.label });
    const details = this.contentEl.createEl("dl", { cls: "vulcan-companion-details" });
    detail(details, "Wiki", this.status.wiki_id);
    detail(details, "Backend", this.status.backend);
    detail(details, "Source", this.status.source);
    detail(details, "Conflicts", String(this.status.unresolved_conflicts || 0));
    if (this.status.detail) detail(details, "Detail", this.status.detail);
    const job = this.status.job;
    if (job && job.state === "failed") {
      detail(details, "Failed job", job.id);
      if (job.error) {
        detail(details, "Error category", job.error.category);
        detail(details, "Retryable", job.error.retryable ? "Yes" : "No");
        detail(details, "Error", job.error.message);
      }
    }
  }
  onClose() {
    this.contentEl.empty();
  }
};
var ConflictListModal = class extends Modal {
  constructor(app, plugin, client, report) {
    super(app);
    this.plugin = plugin;
    this.client = client;
    this.report = report;
  }
  onOpen() {
    this.contentEl.createEl("h2", { text: "Vulcan conflicts" });
    const conflicts = Array.isArray(this.report.conflicts) ? this.report.conflicts : [];
    if (conflicts.length === 0) {
      this.contentEl.createEl("p", { text: "No unresolved conflicts." });
      return;
    }
    for (const conflict of conflicts) {
      new Setting(this.contentEl).setName(conflict.paths.join(", ")).setDesc(`Conflict ${conflict.id}`).addButton((button) => button.setButtonText("Review").onClick(async () => {
        try {
          const detailReport = await this.client.conflict(this.plugin.settings.wikiId, conflict.id);
          new ConflictDetailModal(this.app, this.plugin, this.client, detailReport).open();
        } catch (error) {
          this.plugin.handleError(error, true);
        }
      }));
    }
  }
  onClose() {
    this.contentEl.empty();
  }
};
var ConflictDetailModal = class extends Modal {
  constructor(app, plugin, client, report) {
    super(app);
    this.plugin = plugin;
    this.client = client;
    this.report = report;
  }
  onOpen() {
    this.contentEl.createEl("h2", { text: "Review preserved conflict" });
    const record = this.report.record || this.report.conflict || this.report;
    this.contentEl.createEl("p", { text: `Conflict ${record.id}` });
    const paths = Array.isArray(record.paths) ? record.paths : [];
    const list = this.contentEl.createEl("ul");
    for (const entry of paths) {
      list.createEl("li", { text: typeof entry === "string" ? entry : entry.path });
    }
    this.contentEl.createEl("p", {
      text: "This record was kept from Vulcan's removed whole-worktree sync and can no longer be resolved. Its preserved sides stay readable with `vulcan sync conflicts " + record.id + "`; restore anything you need with Git, then archive the record with `vulcan sync conflicts-archive --include-open`.",
      cls: "mod-warning"
    });
  }
  onClose() {
    this.contentEl.empty();
  }
};
async function obsidianRequest(request) {
  const response = await requestUrl({
    url: request.url,
    method: request.method,
    headers: request.headers,
    body: request.body,
    throw: false
  });
  return { status: response.status, json: response.json, text: response.text };
}
function detail(container, name, value) {
  if (value === void 0 || value === null) return;
  container.createEl("dt", { text: name });
  container.createEl("dd", { text: String(value) });
}
function jobSuffix(report) {
  const id = report && report.job && report.job.id;
  return id ? ` (${id})` : "";
}
