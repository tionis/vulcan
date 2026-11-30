# Vendor-style fixtures

These files are **synthetic**. They are modelled on the export formats of Google Calendar,
Apple iCloud, Microsoft Outlook/Exchange, a modern CalDAV server, and the contact exports of
Apple and Google, reproducing the quirks that break naive parsers:

- vendor `PRODID`s and `X-` properties;
- `VTIMEZONE` blocks with `X-LIC-LOCATION`, and Outlook's `16010101` observance starts with
  Windows zone names;
- folded `X-APPLE-STRUCTURED-LOCATION` parameters;
- alarms with `X-WR-ALARMUID`, and attendees with vendor parameters;
- `item1.` groups with `X-ABLabel`, and folded base64 `PHOTO` values.

No real person, event or address is in them. Real captured exports belong in this directory once
someone contributes them with consent, scrubbed of personal data. Roadmap 15.11.1 keeps that item
open until then.
