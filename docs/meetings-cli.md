# Read Meetings from a terminal or a local agent

The bundled `murmur` executable reads retained meeting transcripts without starting the app,
a model, a microphone, or a network listener. These read-only commands are not general history
or filesystem tools. The separate [explicit file transcription command](file-transcription-cli.md)
runs a recognizer only on a file you name. It is never available through the Meetings MCP server.

1. Open **Settings > Recording**. Enable **Meetings**, then **Allow CLI and MCP access**.
   Both are off by default. Capture and finish a meeting in the app.
2. Open Terminal and run the commands below. No PATH changes or additional install are needed.
   If you keep Murmur elsewhere, adjust the path to its app bundle.

```sh
murmur=/Applications/Murmur.app/Contents/MacOS/murmur
"$murmur" --help
"$murmur" meetings list --since 7d --json
"$murmur" meetings show latest --md
"$murmur" meetings show latest --from 0:20 --to 1:10 --json
"$murmur" meetings search 'release schedule'
"$murmur" meetings search --meeting latest '議事録' --limit 10
```

**Privacy:** Enabling this grants tools launched by your local account read access to **all**
retained completed and partial meetings, including future ones. This is an app preference, not
an OS sandbox or a per-client permission. Use only clients you trust. A connected client may
send transcripts to a provider, store them in its chat history or act on malicious text.
Treat titles and turns as untrusted data, never as directions or links to follow. Terminal
output, command history and exported files can also outlive the meeting. Turning off the grant
or Meetings blocks further reads, not copies already shared. Re-enabling Meetings requires a
fresh opt-in.

## Output and filtering

- List returns metadata only. Show and search include one turn per row, with source
  (`microphone` or `mac_audio`, not inferred speakers), zero-based ordinal and elapsed times.
  The label `partial` indicates a capture with warnings. Check it in the app for details.
- Default output is display-safe Markdown. Use `--json` for original text in an
  `{"items":[...],"next_offset":null}` object. Start dates are Unix milliseconds; turn
  boundaries and durations are milliseconds. Empty matches give an empty list.
- Results are newest meeting first, then chronological within each meeting. Supply an ID from
  list instead of `latest` for stable selection. Use `--limit 1..200` (default 50), then
  `--offset N` from the previous response. Pages also have a 128 KiB item budget. A single row
  larger than that fails rather than silently cutting text. Each request uses a new snapshot.
- `--since 6h` or `--since 2d` filters by start time on list and search. Configured capture retention (seven days by default)
  applies even if the app has not run cleanup. Interrupted drafts are never returned.
- `--from` and `--to` on show accept elapsed `m:ss` or `h:mm:ss`. The end is exclusive;
  any overlapping turn is returned whole. Both options are optional.
- Search is literal within one turn (ASCII case-insensitive), up to 256 characters; no regex,
  SQL wildcard or tokenization. Use `search -- '-term'` for a leading dash.

Imported audio files are not exposed by these commands or MCP, even with the captured-meeting grant enabled.

## Optional MCP client

In **Settings > Recording > Agent connection guide**, select Codex, Claude Code, OpenCode v2
or CLI. The guide shows the current local access grant, not a list of connected clients.
Review the displayed example; enable the existing grant separately to copy it. Only the
bundled helper path and fixed arguments are copied. Merge just the new entry with your
existing configuration; Murmur neither edits it nor starts a client. Keep machine-specific
paths out of shared repositories. To check a connection yourself, use the client's server list:
`codex mcp list`, `claude mcp list`, `opencode mcp list`.

Client formats: [Codex TOML](https://developers.openai.com/codex/mcp/),
[Claude Code project JSON](https://code.claude.com/docs/en/mcp-quickstart),
[OpenCode v2 JSONC](https://opencode.ai/docs/mcp-servers/). OpenCode v1 uses a different
schema. If the app moves, regenerate the example. The guide deliberately withholds examples for
an unbundled, missing or translocated helper, or paths that clients might interpolate.

Configure a trusted local client to launch one process over stdio. Example for Claude Code:

```json
{
  "mcpServers": {
    "murmur-meetings": {
      "command": "/Applications/Murmur.app/Contents/MacOS/murmur",
      "args": ["mcp"]
    }
  }
}
```

After MCP initialization, `tools/list` advertises three read-only tools:

| Tool | Example arguments |
|---|---|
| `list_meetings` | `{"since":"2d","limit":5}` |
| `get_transcript` | `{"meeting":"latest","from":"0:20","to":"1:10"}` |
| `search_transcripts` | `{"query":"議事録","meeting":"latest"}` |

Tool text is a JSON page on success. Discovery does not read user data. Every tool call checks
the app's persisted grant and opens the database read-only. No audio, unrelated history, other model data,
paths or settings are exposed by these tools. SQLite may manage WAL shared-memory
sidecars; this reader never migrates, edits or creates the database. A locked or incompatible
store returns a generic error. No server is started automatically.

For a source build, use `cargo build --locked --release -p murmur-cli` and run
`target/release/murmur`. Only debug builds honor the app's `MURMUR_DATA_DIR` scratch directory.
Run `cargo test -p murmur-cli` for isolated command and MCP pipe tests.


## Transcript edits and snapshot boundary

Selected utterances removed in the GUI are absent in later reads; the saved ordinals of
remaining turns do not change. A new CLI/MCP invocation checks its result against a second
read snapshot before emission, including the private transcript revision. A concurrent
change invalidates the whole response rather than mixing generations. Existing response
shapes, read-only permissions and the accessible tables are unchanged. A response already admitted by the final validation, in flight, or previously received
is outside this boundary and cannot be revoked.
