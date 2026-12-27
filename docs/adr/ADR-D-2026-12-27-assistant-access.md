# ADR-D-2026-12-27: access for an AI assistant (MCP)

Status: Proposed, acted on (2026-12-27, standing instruction; the choices below are not confirmed, rows P-573..P-577,
P-584, P-586, P-587, P-594..P-600 and P-602..P-604).

Rust-only: C# has no twin. User guide: [assistant access](../ASSISTANT-ACCESS.md).

## Decision

- A separate process, `PhotoReviewMcp.exe` (crate `pr-mcp`), serves the assistant over stdio; the app does not host a
  server.
- JSON-RPC is written by hand, for the handshake of MCP 2025-11-25 and 2025-06-18; `server/discover` answers
  "method not found". The `rmcp` crate is not used: it brings tokio and needs Rust 1.88, above the declared 1.86.
- The app owns `mcp-settings.json`. Access, pictures and changes are three switches, all off, and the folder list comes
  only from that file, read at every call. There is no folder argument on the command line.
- Titles and captions have a fourth switch, `allowTexts`, default off: consent given to access and changes did not name
  them. It gates reading them (`get_photo_info` with `include_text`, at most 10 photos) and `set_text`, which also needs
  changes on.
- `set_text` writes a field only while it is empty, or while it holds exactly the text the call names
  (`TextEdit::only_if`, checked at the write). It cannot remove a text and refuses a value that cleaning would change.
- The server writes `.xmp` sidecars and `collections.json` only, never a JPEG; it cannot delete, move or rename a photo.
  Its changes are not in the app's Ctrl+Z.
- What a changing call replaces is recorded in `assistant-changes`, one JSON file per call, so that a damaged or newer
  file spoils only its own entry. The entry exists before the first write and each photo's old values are saved before
  the next photo is written; without the record nothing is changed. The newest 200 are kept, never removing a call that
  is still open and younger than a day. The app lists the newest 20 records in the workspace panel and takes one back on request.
- A server with a package identity (`GetCurrentPackageFullName` answers anything but `APPMODEL_ERROR_NO_PACKAGE`) reads
  but changes nothing: its new files under `AppData` could be private to the package (Microsoft Learn, "Understanding how
  packaged desktop apps run on Windows - MSIX").
- Previews carry the saved edits and are refused when the edit cannot be read or drawn. They are encoded from pixels,
  without metadata.
- The server code makes no network call and reads no API key. It does link `winhttp.dll` through the shared libraries.
- Limits per process: 60 pictures and 300 photos written to per 10 minutes, at most 50 paths in a changing call.
- The app and the server hold one lock file, `metadata-write.lock`, around each sidecar or JPEG metadata write; after
  5 s the write fails as busy. A collection without any member can be added to. After rewriting a JPEG with another
  write waiting, the app pauses 20 ms so that the other process gets the lock.
- One spelling per file: below a listed folder, 8.3 short names and junctions or symbolic links are refused, because
  saved edits, collection members and sidecar names go by the spelling the app browses. A path with hidden characters
  is left out or refused, never altered.
- A collection member in a folder whose links lead outside the listed folders does not exist for the client. Each parent
  folder is resolved once per call.

- **Undo:** marks go back as sidecar writes made only while the file holds the recorded new value, members through the collection store. A value is undone only when no newer record that is not undone touched it.
- **Stored descriptions:** `get_analysis_results` hands a connected assistant the stored photo descriptions; it needs the pictures switch, and a user who allowed pictures earlier is not asked again.
- **Prompts:** `cull_folder`, `add_keywords` and `write_captions`, with English bodies and titles in the app's language. A prompt reads nothing and grants nothing.

## Known limits and accepted risks

- A record left open can be undone and marked after ten minutes; a call that still runs after that takes the marks away
  again with its next update.
- Text in titles and captions can carry instructions meant for the assistant. The switch, the client's question before
  a write and the fill-or-named-replace rule limit what such text can cause; they do not prevent it.
- A change made by the assistant cannot be taken back with Ctrl+Z, titles and captions included, and the Classic layout
  has no list of the changes. Each reply and the record of the call hold the
  previous values, and replaced `.xmp` files are backed up within the size limit of the backup folder.
- A process ended between a write and its record leaves that photo marked as being written: its result is unknown.
- Package identity is taken as the sign of redirected files. A package without redirection is refused too, and whether
  a server started by Claude Desktop, or from a packaged terminal, has an identity was not checked.
- The app shows a change only when it reads the photo again.
- A rename or move in the app while the server writes can leave an orphan `.xmp`.
- Another program does not know the lock. A process killed during a swap can leave a `.tmp` or `<sidecar>.<hex>.old`.
- What a tool returns goes to the connected app, which may send it to its provider and may save it.
- The folder list is a boundary this server keeps, not a sandbox for the AI app.
- A link below a listed folder cannot be opened under its own name, also when it points inside. `list_photos` still
  names a linked or hidden-character subfolder, the latter under a cleaned name that does not open.
- The path repeated in a refusal is cleaned, so a refused path with hidden characters can read like another one.
- A member that is itself a file link is still listed by name in its collection.
- The real program was driven over stdio by a small test client on temporary photos (2026-12-27), and the panel looked
  at in Vietnamese at 1400x860 and 100 %. No Claude client has been connected.
