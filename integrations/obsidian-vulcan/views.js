"use strict";

// Read-only calendar views over the daemon's loopback companion protocol,
// or a daemon elsewhere through a path-limited proxy with a read-only token:
// the agenda of the vault's calendar sources and a person panel for the
// active note. Nothing here writes to the vault. Open views stay live: they
// poll the sources' generations and refetch when one moves, whether the
// daemon's source watcher, a CLI read or a webhook refreshed the source.

const { ItemView } = require("obsidian");
const { GenerationWatcher, groupByDay, staleSources } = require("./core");

const AGENDA_VIEW = "vulcan-agenda";
const PERSON_VIEW = "vulcan-person";
const LIVE_POLL_MS = 15_000;

class VulcanCalendarView extends ItemView {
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
      // An older daemon without the route: the view stays as it is.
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
      // Offline or not configured: keep what is shown until the next poll.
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
        item.createSpan({ cls: "vulcan-calendar-source", text: ` · ${row.source}` });
        if (row.location) item.createSpan({ cls: "vulcan-calendar-location", text: ` · ${row.location}` });
      }
    }
  }
}

class VulcanAgendaView extends VulcanCalendarView {
  getViewType() { return AGENDA_VIEW; }
  getDisplayText() { return "Vulcan agenda"; }
  getIcon() { return "calendar-days"; }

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
          text: `Not yet refreshed on this device: ${stale.join(", ")}`,
        });
      }
      this.renderOccurrences(this.contentEl, agenda.occurrences);
    } catch (error) {
      this.renderError(error);
    }
  }
}

class VulcanPersonView extends VulcanCalendarView {
  getViewType() { return PERSON_VIEW; }
  getDisplayText() { return "Vulcan person"; }
  getIcon() { return "contact"; }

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
        box.createSpan({ cls: "vulcan-calendar-source", text: ` · ${contact.source}` });
        const lines = [
          ...(contact.emails || []).map((email) => email.value),
          ...(contact.phones || []).map((phone) => phone.value),
          ...(contact.organization || []),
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
}

module.exports = {
  LIVE_POLL_MS,
  AGENDA_VIEW,
  PERSON_VIEW,
  VulcanAgendaView,
  VulcanPersonView,
};
