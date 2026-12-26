"use strict";

// Bundled into main.js for Obsidian desktop and mobile.

const {
  Modal,
  Notice,
  Plugin,
  PluginSettingTab,
  Setting,
  requestUrl,
} = require("obsidian");
const { VulcanCompanionClient, VulcanRemoteViewsClient } = require("./protocol");
const {
  AGENDA_VIEW,
  PERSON_VIEW,
  VulcanAgendaView,
  VulcanPersonView,
} = require("./views");
const {
  DEFAULT_SETTINGS,
  SaveSyncCoordinator,
  SyncFailureAlertTracker,
  sanitizeSettings,
  statusPresentation,
} = require("./core");

const TOKEN_SECRET_ID = "vulcan-companion-token";
const REMOTE_VIEWS_TOKEN_SECRET_ID = "vulcan-remote-views-token";
const EVENT_RECONNECT_MS = 5000;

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
      callback: () => void this.syncNow(),
    });
    this.addCommand({
      id: "show-status",
      name: "Show synchronization status",
      callback: () => void this.showStatus(),
    });
    this.addCommand({
      id: "review-conflicts",
      name: "Review synchronization conflicts",
      callback: () => void this.reviewConflicts(),
    });
    this.addCommand({
      id: "pause-sync",
      name: "Pause automatic synchronization",
      callback: () => void this.pauseSync(),
    });
    this.addCommand({
      id: "resume-sync",
      name: "Resume automatic synchronization",
      callback: () => void this.resumeSync(),
    });
    this.addSettingTab(new VulcanSettingTab(this.app, this));

    this.registerView(AGENDA_VIEW, (leaf) => new VulcanAgendaView(leaf, this));
    this.registerView(PERSON_VIEW, (leaf) => new VulcanPersonView(leaf, this));
    this.addCommand({
      id: "open-agenda",
      name: "Open calendar agenda",
      callback: () => void this.openView(AGENDA_VIEW),
    });
    this.addCommand({
      id: "open-person",
      name: "Open person panel",
      callback: () => void this.openView(PERSON_VIEW),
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
    this.registerInterval(window.setInterval(() => void this.refreshStatus(false), 30_000));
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
      WebSocketCtor: globalThis.WebSocket,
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
    const key = `${this.settings.remoteViewsUrl}\n${this.settings.wikiId}\n${token}`;
    if (!this.remoteViews || this.remoteViews.key !== key) {
      this.remoteViews = {
        key,
        client: new VulcanRemoteViewsClient({
          baseUrl: this.settings.remoteViewsUrl,
          token,
          wiki: this.settings.wikiId,
          request: obsidianRequest,
        }),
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
      onError: (error) => this.handleError(error, false),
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
        onError: () => {},
        onClose: () => {
          this.eventSocket = null;
          this.scheduleEventReconnect();
        },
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

class VulcanSettingTab extends PluginSettingTab {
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
      text: "Only non-secret preferences are stored in plugin data. The bearer token uses Obsidian's device-local SecretStorage.",
    });

    new Setting(containerEl)
      .setName("Daemon endpoint")
      .setDesc("Loopback origin returned by `vulcan daemon companion --output json`.")
      .addText((text) => text
        .setPlaceholder(DEFAULT_SETTINGS.baseUrl)
        .setValue(this.plugin.settings.baseUrl)
        .onChange(async (value) => {
          this.plugin.settings.baseUrl = value.trim();
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Wiki ID")
      .setDesc("The device-local registered wiki ID to control.")
      .addText((text) => text
        .setPlaceholder("personal")
        .setValue(this.plugin.settings.wikiId)
        .onChange(async (value) => {
          this.plugin.settings.wikiId = value.trim();
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Companion token")
      .setDesc("Paste the token from `vulcan daemon companion --reveal-token --output json`.")
      .addText((text) => {
        text.inputEl.type = "password";
        text.setPlaceholder(this.app.secretStorage.getSecret(TOKEN_SECRET_ID) ? "Token stored" : "Paste token");
        text.onChange((value) => { this.pendingToken = value; });
      })
      .addButton((button) => button.setButtonText("Store on device").onClick(async () => {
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
      }))
      .addButton((button) => button.setButtonText("Clear").setWarning().onClick(() => {
        this.app.secretStorage.setSecret(TOKEN_SECRET_ID, "");
        this.pendingToken = "";
        this.plugin.closeEvents();
        new Notice("Vulcan token cleared");
        this.display();
      }));

    new Setting(containerEl)
      .setName("Synchronize after saves")
      .setDesc("Debounce completed vault writes and enqueue the daemon's ordinary finite sync transaction.")
      .addToggle((toggle) => toggle
        .setValue(this.plugin.settings.syncOnSave)
        .onChange(async (value) => {
          this.plugin.settings.syncOnSave = value;
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Save debounce (milliseconds)")
      .setDesc("Wait between 250 and 60000 ms after the last saved vault change.")
      .addText((text) => text
        .setValue(String(this.plugin.settings.saveDebounceMs))
        .onChange(async (value) => {
          this.plugin.settings.saveDebounceMs = Number(value);
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Live status events")
      .setDesc("Use the authenticated Vulcan WebSocket snapshot stream; periodic status refresh remains enabled.")
      .addToggle((toggle) => toggle
        .setValue(this.plugin.settings.eventStream)
        .onChange(async (value) => {
          this.plugin.settings.eventStream = value;
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Notify on failed synchronization")
      .setDesc("Show notices for failed daemon jobs and retained failed transactions. The status dialog always retains failure details.")
      .addToggle((toggle) => toggle
        .setValue(this.plugin.settings.notifyOnFailure)
        .onChange(async (value) => {
          this.plugin.settings.notifyOnFailure = value;
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Network failure notices")
      .setDesc("Choose when repeated network failures warrant a notice. Other sync failures are shown immediately.")
      .addDropdown((dropdown) => dropdown
        .addOption("immediate", "Every failed job")
        .addOption("ignore", "Never")
        .addOption("count", "After a failure count")
        .addOption("duration", "After a duration")
        .setValue(this.plugin.settings.networkFailureNotifications)
        .onChange(async (value) => {
          this.plugin.settings.networkFailureNotifications = value;
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Network failure count")
      .setDesc("Show one notice after this many distinct consecutive failed network jobs (2–100).")
      .addText((text) => text
        .setValue(String(this.plugin.settings.networkFailureCount))
        .onChange(async (value) => {
          this.plugin.settings.networkFailureCount = value;
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Network failure duration (minutes)")
      .setDesc("Show one notice after a network failure remains unresolved this long (1–1440 minutes).")
      .addText((text) => text
        .setValue(String(this.plugin.settings.networkFailureMinutes))
        .onChange(async (value) => {
          this.plugin.settings.networkFailureMinutes = value;
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Test connection")
      .addButton((button) => button.setButtonText("Test").onClick(async () => {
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
      text: "To show the agenda and person panel from a daemon on another device, put the path-limited HTTPS proxy from the companion's proxy/Caddyfile in front of it and store a read-only API token here. Leave the endpoint empty to use the loopback daemon above.",
    });

    new Setting(containerEl)
      .setName("Remote endpoint")
      .setDesc("HTTPS URL of the proxy, optionally with the path prefix it serves Vulcan under.")
      .addText((text) => text
        .setPlaceholder("https://vulcan.example.com")
        .setValue(this.plugin.settings.remoteViewsUrl)
        .onChange(async (value) => {
          this.plugin.settings.remoteViewsUrl = value.trim();
          await this.plugin.saveSettings();
        }));

    new Setting(containerEl)
      .setName("Read-only API token")
      .setDesc("Paste the token from `vulcan vault token create <wiki> --read-only` on the daemon's device. Never the companion token.")
      .addText((text) => {
        text.inputEl.type = "password";
        text.setPlaceholder(this.app.secretStorage.getSecret(REMOTE_VIEWS_TOKEN_SECRET_ID) ? "Token stored" : "Paste token");
        text.onChange((value) => { this.pendingRemoteToken = value; });
      })
      .addButton((button) => button.setButtonText("Store on device").onClick(() => {
        const token = (this.pendingRemoteToken || "").trim();
        if (!token.startsWith("vat_")) {
          new Notice("Paste a read-only API token (vat_…), not the companion token");
          return;
        }
        this.app.secretStorage.setSecret(REMOTE_VIEWS_TOKEN_SECRET_ID, token);
        this.pendingRemoteToken = "";
        new Notice("Read-only token stored in Obsidian SecretStorage");
        this.display();
      }))
      .addButton((button) => button.setButtonText("Clear").setWarning().onClick(() => {
        this.app.secretStorage.setSecret(REMOTE_VIEWS_TOKEN_SECRET_ID, "");
        this.pendingRemoteToken = "";
        new Notice("Read-only token cleared");
        this.display();
      }));

    new Setting(containerEl)
      .setName("Test remote views")
      .addButton((button) => button.setButtonText("Test").onClick(async () => {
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
}

class StatusModal extends Modal {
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

  onClose() { this.contentEl.empty(); }
}

class ConflictListModal extends Modal {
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
      new Setting(this.contentEl)
        .setName(conflict.paths.join(", "))
        .setDesc(`Conflict ${conflict.id}`)
        .addButton((button) => button.setButtonText("Review").onClick(async () => {
          try {
            const detailReport = await this.client.conflict(this.plugin.settings.wikiId, conflict.id);
            new ConflictDetailModal(this.app, this.plugin, this.client, detailReport).open();
          } catch (error) {
            this.plugin.handleError(error, true);
          }
        }));
    }
  }

  onClose() { this.contentEl.empty(); }
}

class ConflictDetailModal extends Modal {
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
      cls: "mod-warning",
    });
  }

  onClose() { this.contentEl.empty(); }
}

async function obsidianRequest(request) {
  const response = await requestUrl({
    url: request.url,
    method: request.method,
    headers: request.headers,
    body: request.body,
    throw: false,
  });
  return { status: response.status, json: response.json, text: response.text };
}

function detail(container, name, value) {
  if (value === undefined || value === null) return;
  container.createEl("dt", { text: name });
  container.createEl("dd", { text: String(value) });
}

function jobSuffix(report) {
  const id = report && report.job && report.job.id;
  return id ? ` (${id})` : "";
}
