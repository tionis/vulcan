# Contacts

A contact is an ordinary Markdown note about a person, an organization, a group, or a place. Its
details live in frontmatter, its free-text notes under a `## Notes` heading, and everything else in
the note is yours. Query, Bases, Dataview, search, export, and the graph see contact notes like any
other note; nothing about them needs a special runtime or plugin.

Vulcan reads and writes vCard files (`.vcf`, vCard 3.0 and 4.0 in, vCard 4.0 out) to move contacts
between the vault and address books, phones, and mail clients. Address books on a CardDAV server are
a different thing: they are read as reference sources (`vulcan contact search`, see
`docs/specs/calendars-and-contacts.md`) and never written into the vault implicitly.

## Note formats

Two frontmatter layouts carry the same contact record. `[contacts] format` picks the one new and
imported notes use; reading accepts either, deciding per note.

### Native keys (`format = "native"`, the default)

```yaml
---
name: Ada Lovelace
name_prefix: Countess
given_name: Ada
family_name: Lovelace
nickname: Enchantress
email:
  - ada@example.com
  - value: countess@example.org
    type: work
    pref: 1
phone:
  value: "+44 20 7946 0000"
  type: cell
address:
  street: 12 St James's Square
  locality: London
  country: United Kingdom
  type: home
birthday: 1815-12-10
organization: Analytical Engines Ltd
department: Research
title: Countess
categories: [Mathematics, Computing]
avatar: "[[Contacts/Avatars/Ada Lovelace.png]]"
uid: urn:uuid:0b8e2a6e-6f3f-4c43-9d5c-2f1a1e0d9a11
vcard:
  - "X-SOCIALPROFILE;TYPE=twitter:https://x.com/ada"
tags: [contact]
---
## Notes

Wrote the first published algorithm.
```

| Key | vCard | Value |
|---|---|---|
| `name` | `FN` | text |
| `name_prefix`, `given_name`, `additional_names`, `family_name`, `name_suffix` | `N` | text, or a list when a part has several values |
| `nickname` | `NICKNAME` | text or list |
| `kind` | `KIND` | `individual` (the default when absent), `org`, `group`, `location` |
| `email`, `phone`, `url` | `EMAIL`, `TEL`, `URL` | text, or an object `{value, type, pref, label, params}`, or a list of either |
| `address` | `ADR` | an object `{street, extended, po_box, locality, region, postal_code, country, type, pref, label, params}`, or a list of them |
| `birthday`, `anniversary` | `BDAY`, `ANNIVERSARY` | `YYYY-MM-DD`, `--MM-DD` without a year, a date-time as written, or `{text: …}` for free text |
| `organization`, `department` | `ORG` | the organization, then its units (text or list); a link (`"[[Acme]]"`) is exported as its alias or the note's name, and that text imported back keeps the link |
| `title`, `role` | `TITLE`, `ROLE` | text |
| `categories` | `CATEGORIES` | list |
| `members` | `MEMBER` | list of URIs, for `kind: group` |
| `avatar` | `PHOTO` | an attachment link or path, a URL, or a `data:` URI |
| `uid` | `UID` | text, normally `urn:uuid:…` |
| `vcard` | any other property | list of unfolded vCard content lines, escapes and parameters as written |
| body section `## Notes` | `NOTE` | text |

`type` is a lower-cased vCard `TYPE` (`home`, `work`, `cell`, …), `pref` the preference from 1
(most preferred) to 100, `label` a custom label (Apple's grouped `X-ABLabel`), and `params` any
other parameter by name, such as `VALUE: uri` on a `tel:` phone number. Quote phone numbers:
unquoted, YAML reads `0301234` as a number and drops the leading zero (validation warns).

### VCF Contacts keys (`format = "vcf-contacts"`)

The persisted format of the [VCF Contacts](https://github.com/broekema41/obsidian-vcf-contacts)
Obsidian plugin, pinned at 2.4.2 (`2046d284`): one frontmatter key per vCard value, named
`KEY[index:TYPE].SUBKEY`.

| vCard | Keys |
|---|---|
| `N` | `N.PREFIX`, `N.GN` (given), `N.MN` (additional), `N.FN` (**family**), `N.SUFFIX` |
| `ADR` | `ADR[TYPE].PO`, `.EXT`, `.STREET`, `.LOCALITY`, `.REGION`, `.POSTAL`, `.COUNTRY` |
| typed values | `EMAIL[HOME]`, `TEL[CELL]`, `URL[WORK]`; `TYPE=pref` or `PREF=1` adds `PREF` to the type list |
| repeats | the plugin's rule: a key already present gets the lowest free index, `TEL[1:CELL]`, `EMAIL[1:]`, `ADR[1:HOME].STREET` |
| others | `FN`, `ORG` (`Org;Unit`), `BDAY` (`YYYY-MM-DD`), `UID`, `KIND`, `NICKNAME`, `CATEGORIES` (comma-separated), `TITLE`, `ROLE`, `MEMBER`, `PHOTO` (URL or `data:` URI), `X-…`, and any other property by name; `VERSION: "4.0"` |
| `NOTE` | the body section `#### Notes`, followed by the contact tag and the categories as hashtags |

Values are kept vCard-escaped (`Doe\, John`), as the plugin does, so its own export stays correct.
These keys cannot carry custom labels, preferences other than 1, parameters other than `TYPE`, vCard
groups, or avatars that are vault attachments (the plugin shows only URLs and `data:` URIs): writing
a contact that has them in this format reports each as a loss first.

## Commands

```sh
vulcan contact import-vcf ~/Downloads/contacts.vcf --dry-run   # plan: create, update, unchanged, skip, losses
vulcan contact import-vcf ~/Downloads/contacts.vcf             # write; add --accept-loss when the plan is lossy
vulcan contact export-vcf --to contacts.vcf                    # every contact note as vCard 4.0
vulcan contact export-vcf 'from notes where organization = "Acme"' --to acme.vcf
vulcan contact validate --fail-on-issues
vulcan contact query
```

`vulcan contacts` is an alias of `vulcan contact`.

**Importing** plans the whole import before writing anything. A card whose `UID` matches a contact
note updates that note: only its contact keys and its notes section change, everything else
(other properties, other sections, key order) stays, and the note keeps its format. A note that
already says what the card says is left untouched, even when its keys are spelled differently.
A card whose `UID` no note has looks for its person note the way calendar attendees and CardDAV
contacts do (see [Person notes](#person-notes)): by email address, then by name. One match is
updated like a `UID` match and reported with `matched_by` (`email` or `name`); several matches skip
the card with the paths in its `reason`, and nothing is chosen for you. A note with a `UID` of its
own is never matched by a card that brings a different one: they are two contacts.
Other cards become new notes in `[contacts] folder`; when the file name is taken by another note,
`--on-conflict suffix` (the default) uses the next free name (`Ada Lovelace 2.md`), `skip` leaves
the card out, and `fail` refuses the import. A repeated `UID` within one import is skipped.
`--no-update` imports only new contacts. Malformed lines and cards are reported as diagnostics
and do not stop the other cards.

Each card lists its `losses`: what the target format cannot hold, such as an Apple label in the
VCF Contacts format or a value in an unsupported character set. The import refuses to write while
any card is lossy until `--accept-loss` is given, so review them with `--dry-run` first.

**Avatars** are ordinary attachments. `--avatars extract` (the default `[contacts] avatars`) writes
an inline photo to `[contacts] avatar_folder` as `<note name>.<ext>`, reusing a file with the same
bytes and numbering a different one, and links it from `avatar`; `keep` keeps the URL or `data:`
URI; `omit` leaves the photo out (an updated note keeps its avatar). Since the link is an ordinary
frontmatter link, moves, exports, and publication treat it like any other attachment.
`export-vcf` embeds avatar attachments as `data:` URIs (`--avatars omit` leaves them out);
`validate` reports avatars that do not exist or point outside the vault.

**Validation** reports, per note, `missing-name`, `invalid-email`, `invalid-date`, `duplicate-uid`
(against every readable contact), `missing-avatar`, `avatar-outside-vault`, `unreadable-avatar`,
`malformed-key` (a VCF Contacts key with an unclosed bracket), `unknown-subkey`, `mixed-formats`
(both key formats in one note), `number-value`, `unknown-kind`, `members-without-group`,
`invalid-extension`, and the warning `missing-uid`.

## Person notes

A person note is a contact note. The starter `person` mdbase type (`vulcan calendar types install`)
uses the native keys above, with `type: person` as its marker, so the same note is what calendar
attendees, CardDAV contacts, and vCard imports link to:

- Any note with `type: person` is a contact note, wherever it is, so `export-vcf` exports it,
  `validate` checks it, and `import-vcf` updates it. New individuals imported in native keys get
  `type: person` unless the contact template sets a `type`; organizations and groups do not.
- The person schema's `emails` (further addresses) are read after `email`. An import that updates
  the note writes every address under `email` and drops `emails`.
- `title` is the job title (vCard `TITLE`) and `name` the formatted name (`FN`).

Person matching (`contact show`, the person panel, meeting notes, and imports) compares email
addresses first, from `email`, `emails`, `mail`, and VCF Contacts' `EMAIL[…]` keys, in any case and
without `mailto:`. Only when no address matches does it compare names: the file name, `title`,
aliases, and a contact's formatted name (`name`, `FN`) and structured name (with and without prefix
and suffix). More than one match is reported as ambiguous, never resolved by guessing. VCF Contacts
notes take part exactly like native ones.

vCard files are not CardDAV address books, and the two differ where identity comes from:

- **Identity.** A CardDAV contact is identified by its source and `UID`, and a note links to it with
  a `reference` binding. A contact imported from a `.vcf` file becomes vault content, so notes link
  to its note with ordinary wikilinks, and the note's `uid` ties it to its card.
- **Cards without a `UID`.** Many exports have none. The derived `UID` (`assign_uids`) changes when
  the card's content does, so a re-exported, edited card finds its note again by email or name, and
  the note keeps the `UID` it already has.
- **Moves and renames.** Notes are found by `UID`, email, and name, never by path, so a renamed or
  moved contact note is still updated. Outside `[contacts] folder`, a note stays a contact through
  `type: person`, VCF Contacts keys, or the contact tag. The `.vcf` file's own name and location
  carry no identity; a report names it only as the card's `source`.
- **Vanished contacts.** A vCard file is an export, not a collection whose membership Vulcan
  mirrors: a card missing from a later file leaves its note as it is, and nothing is deleted.
  Links to a contact note that is deleted become broken links that `vulcan doctor` reports. A
  `reference` binding to a CardDAV contact that vanished is what `integration binding validate`
  warns about.

## Configuration

```toml
[contacts]
folder = "Contacts"          # empty for the whole vault
format = "native"            # native | vcf-contacts
filename = "{{name}}"        # {{name}} {{given_name}} {{family_name}} {{organization}} {{uid}}
template = "Templates/Person.md"
avatar_folder = "Contacts/Avatars"
avatars = "extract"          # extract | keep | omit
tag = "contact"
default_fields = []          # keys written empty into new notes
notes_heading = "Notes"
assign_uids = true
```

The file name follows VCF Contacts: the structured name of a person (prefix, given, additional,
family, suffix), else `FN`, with characters that are not file-name safe turned into spaces.

A note counts as a contact when it is in `folder` and carries contact keys of either format or the
tag, or, anywhere in the vault, when it says `type: person`, carries VCF Contacts keys, or carries
native contact keys together with the tag.

`vulcan config import vcf-contacts` seeds this section from the plugin's
`.obsidian/plugins/vcf-contacts/data.json`: `contactsFolder`, the first `defaultHashtag`,
`createFieldsKeys` as `default_fields`, and `processors.UidProcessor` as `assign_uids`. It sets
`format = "vcf-contacts"` and `avatars = "keep"`, so the notes Vulcan writes stay readable by the
plugin. The plugin's CardDAV settings are reported as skipped and its `CardDAV.authKey` is never
imported; read the address book as a contact source instead.

## vCard interchange

Reading keeps what the record can represent and reports the rest as losses before anything is
written:

- vCard 3.0 and 4.0, folded lines, CRLF or LF, several cards per file, and Unicode.
- Text escapes (`\,`, `\;`, `\n`, `\\`) and RFC 6868 parameter escapes.
- `QUOTED-PRINTABLE` values in UTF-8, US-ASCII, or ISO-8859-1. Other character sets keep the line
  undecoded among the extensions and report a loss. vCard 2.1's soft line breaks are not supported.
- Inline base64 photos (`PHOTO;ENCODING=b;TYPE=JPEG:` in 3.0, `data:` URIs in 4.0) and photo URLs.
- Apple's grouped labels (`item1.EMAIL` with `item1.X-ABLabel`), `X-ADDRESSBOOKSERVER-KIND` and
  `-MEMBER`, `X-ANNIVERSARY`, and `X-APPLE-OMIT-YEAR` birthdays.
- Partial dates (`--1210`), date-times, and `VALUE=text` dates, each kept as the kind it is.
- Every other property, `X-` or not, as an extension line with its parameters, group, and escapes.
- Malformed lines and unclosed cards are diagnostics; the rest of the card is still read.

Writing produces vCard 4.0 with CRLF line breaks, folded at 75 octets without splitting a
character, in a fixed property order, so the same contacts always give the same file. `FN` is
always written (from the name parts, the organization's text, the first email address, or the note
name).
A card without a `UID` gets a stable one derived from its content on import (`[contacts]
assign_uids`), so importing the same file twice matches the same notes.
