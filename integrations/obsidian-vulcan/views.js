"use strict";

// Read-only calendar views over the daemon's loopback companion protocol:
// the agenda of the vault's calendar sources and a person panel for the
// active note. Nothing here writes to the vault.

const { ItemView } = require("obsidian");
const { groupByDay, staleSources } = require("./core");

const AGENDA_VIEW = "vulcan-agenda";
const PERSON_VIEW = "vulcan-person";

class VulcanCalendarView extends ItemView {
  constructor(leaf, plugin) {
    super(leaf);
    this.plugin = plugin;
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

  async onOpen() { await this.refresh(); }

  async refresh() {
    try {
      const client = await this.plugin.client();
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

  async onOpen() { await this.refresh(); }

  async refresh() {
    const file = this.app.workspace.getActiveFile();
    this.contentEl.empty();
    if (!file || file.extension !== "md") {
      this.contentEl.createEl("p", { text: "Open a note about a person." });
      return;
    }
    try {
      const client = await this.plugin.client();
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
  AGENDA_VIEW,
  PERSON_VIEW,
  VulcanAgendaView,
  VulcanPersonView,
};
