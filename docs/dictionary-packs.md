# Transfer a vocabulary

Open **Dictionary → Transfer vocabulary…**. Nothing is imported or written just by opening
the screen. This is local vocabulary transfer, not a backup of settings, history, audio,
application profiles or accounts.

- **Review file…** opens a native file picker. Review the words, their readings and language,
  then choose **Add new words**. Cancel makes no change. Existing words are never replaced.
- **Undo last import** removes only unchanged entries from the most recent successful import
  in this running window. Entries subsequently edited, removed, or separately added stay as-is.
- **Export all words…** asks where to write the entire dictionary, not just visible search
  results. Pick a new filename; even a confirmed replacement in the OS panel is refused.
  If the dictionary changes or contains an unsaved edit while the Save panel is open, no file
  is created. Review the current words and choose Export again. The exported copy contains
  the committed vocabulary at the confirmed export's snapshot; later edits cannot revoke it.
  Files are not encrypted. A shared or synced destination shares the vocabulary you export.

## File format

A `.murmurwords` file is a UTF-8 JSON object. Unlike a one-column list, it can preserve
multiple readings and per-entry language scope. It is **not** a Hex or CSV file.

```json
{
  "format": "murmur.dictionary",
  "version": 1,
  "terms": [
    {"written": "Murmur", "readings": ["マーマー"], "scope": "ja"},
    {"written": "Project A", "readings": ["project ay"], "scope": "en"},
    {"written": "OpenCode", "readings": [], "scope": "both"}
  ]
}
```

All three fields of each term are required. No entry IDs, extra fields, repeated keys,
unknown versions, invalid UTF-8, empty forms, surrounding whitespace, control or
bidirectional formatting characters. The file may contain at most 256 KiB, 256 terms,
16 readings per term and 128 Unicode scalar values per spelling or reading. If a file is
invalid, nothing is added. Export refuses the same limits rather than silently truncating.

Spelling and readings collide only in overlapping languages. Checks use the same ASCII
case folding as replacement and include each term's implied written form. Equivalent
definitions are duplicates (the spelling, scope and set of readings agree); competing
definitions are conflicts and are skipped, including conflicts within the incoming file.
An import does not choose a winner by row order or change existing replacement priority.
If the dictionary changes after preview, review the file again before adding.
