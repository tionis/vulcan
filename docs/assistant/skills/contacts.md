---
name: contacts
description: Keep contacts as ordinary notes and move them in and out of vCard files. Use when importing a .vcf export from a phone, mail client, or address book into person notes, exporting contact notes as vCard, checking contact notes for broken emails, dates, duplicate UIDs, or missing avatars, or listing contacts; use the configuration workflow to import VCF Contacts plugin settings.
version: 3
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Contacts

Contact notes are ordinary Markdown notes in `[contacts] folder`: details in frontmatter, free text
under a `## Notes` heading. Vulcan reads two key formats, its plain keys (`name`, `email`, `phone`,
`birthday`, `organization`, `uid`, …) and the VCF Contacts plugin's (`FN`, `N.GN`, `EMAIL[HOME]`,
…); `[contacts] format` picks the one new notes get. See `docs/guide/contacts.md`.

## Workflow

- List contact notes with `vulcan --output json contact query`, optionally narrowed by a note query
  (`vulcan contact query 'from notes where organization = "Acme"'`). Ordinary `vulcan query`,
  Bases, and search work on the same notes.
- Before importing a vCard file, run `vulcan --output json contact import-vcf <file.vcf> --dry-run`.
  Each card has an `action` (`create`, `update`, `unchanged`, `skip` with a `reason`), its `path`,
  and `losses`: information the note format cannot hold. Show the user the losses and the notes
  that would be updated before applying.
- Apply with the same command without `--dry-run`. It refuses to write while any card is lossy;
  add `--accept-loss` only after the user agreed to lose what the report lists. New notes in a
  folder whose folder note holds a waypoint make that region stale: the import reports it on
  stderr, or updates it in the same commit with `[navigation] on_change = "reconcile"`.
- Avatar links may take any resolvable form; a move shortens `[[Contacts/Avatars/Ada.png]]` to
  `[[Ada.png]]` when the name is unique, and validation and export still find the file.
- A card whose UID matches a contact note updates that note in place: only its contact keys and its
  notes section change. A card without a matching UID updates the person note it matches by email,
  then name (`matched_by` in the report), including `type: person` notes outside the contacts
  folder and VCF Contacts notes. Several matches skip the card: show the user the paths in its
  `reason` and let them choose (adding the card's UID or address to one note settles it). Use `--no-update` to import only new contacts, and `--on-conflict skip` or
  `fail` instead of the default numbered file name when a name is taken by another note.
- Export with `vulcan contact export-vcf [query] --to <file.vcf>`; avatar attachments are embedded
  unless `--avatars omit`. Losses (a missing avatar) are printed as warnings, or listed per contact
  in JSON.
- Check notes with `vulcan --output json contact validate`: `missing-name`, `invalid-email`,
  `invalid-date`, `duplicate-uid`, `missing-avatar`, `avatar-outside-vault`, `malformed-key`,
  `mixed-formats`, `number-value` (an unquoted phone number YAML turned into a number), and
  `missing-uid` as a warning. `--fail-on-issues` exits 2 on errors.

## Guardrails

- Contact notes stay ordinary notes: edit them with the note commands, not by regenerating them
  from a vCard, so hand-written sections and other properties survive.
- Do not convert notes between the native and VCF Contacts formats unasked: a vault that still uses
  the plugin needs its keys. Existing notes keep their format on update.
- Person notes (`type: person`) are contact notes in native keys: calendar attendees, CardDAV
  contacts (`contact show`), and imports all find them by email, then name. Link to them with
  wikilinks; `integration binding add` is for CardDAV contacts, not for imported ones.
- Address books on a CardDAV server are contact sources (`vulcan contact search|show`), read from a
  replica and never written into the vault by these commands. Never copy a CardDAV credential from
  `.obsidian/plugins/vcf-contacts/data.json` into config or notes.
- Phone numbers belong in quotes in frontmatter; when you write one by hand, quote it.
