# Mixed plugin fixture vault

Several plugins in one vault, written by hand for Vulcan's tests (no upstream files are vendored):
malformed settings (truncated Waypoint JSON, QuickAdd settings that are an array, an @ Symbol
Linking flag of the wrong type, a Wikilink Types registry with a duplicate and a keyless type),
legacy settings (Broken Links' pre-1.2 string enums, Local Images Plus's `useMD5ForNewAtt`), and a
folder note mixing @ links, a Wikilink Types annotation, case-variant links, Auto Link Title output,
and a stale Waypoint region.
