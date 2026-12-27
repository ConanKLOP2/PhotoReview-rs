# Assistant access (MCP)

`PhotoReviewMcp.exe`, beside `PhotoReviewRs.exe`, lets an AI app on this PC (for example Claude Code or Claude Desktop)
look at photo folders you choose through the Model Context Protocol. The AI app starts it; it talks over standard input
and output, has no window and makes no network connection of its own. Everything is off until you turn it on.

## What it can do

| Tool | Use | Reads or writes |
|---|---|---|
| `photoreview_status` | What is on and which folders are visible (also answers while access is off) | reads |
| `list_photos` | Photos of one folder with rating, flag, label and keywords; filters | reads |
| `get_photo_info` | The same for named photos, plus camera data and whether a change can be saved | reads |
| `get_photo_preview` | One reduced picture (long edge 256 to 1024 px) with your saved edits | reads, needs pictures on |
| `list_collections` | Collections that have photos in the visible folders | reads |
| `get_collection` | The photo paths of one collection | reads |
| `set_marks` | Rating, flag, colour label | writes `.xmp` files |
| `edit_keywords` | Adds and removes keywords | writes `.xmp` files |
| `add_to_collection` | Adds photos to a collection, or creates one | writes `collections.json` |
| `remove_from_collection` | Takes photos out of a collection | writes `collections.json` |

The four writing tools also need changes to be on. A RAW and JPEG of one shot count as one photo
only when PhotoReview shows them as one (the **JPEG+RAW pairs** setting; by default they are separate).

## Turn it on in the app

In the workspace layout (the last toolbar button), open the section **Assistant access (MCP)** on the right. It starts
closed.

1. **Turn on…** and confirm.
2. **Add folder…** for each folder the assistant may see, with its subfolders (at most 32; not a whole drive).
3. **Give reduced pictures** only if the assistant should look at the photos themselves.
4. **Allow rating and keyword changes** only when you want it to change things; this covers collections too.

A change in the panel applies to the next call; the AI app need not be restarted. The settings are in
`%LOCALAPPDATA%\PhotoReviewRs\mcp-settings.json`, which only the app writes.

## Connect an AI app

The panel can copy both texts below with the real path of the program. If you move the program folder, connect again.

Claude Code:

```powershell
claude mcp add --scope user photoreview -- "C:\path\to\PhotoReviewMcp.exe"
claude mcp list
```

Claude Desktop: open Settings > Developer > Edit Config, add the block below, then quit the app fully (also from the
tray) and start it again.

```json
{
  "mcpServers": {
    "photoreview": {
      "command": "C:\\path\\to\\PhotoReviewMcp.exe",
      "args": []
    }
  }
}
```

No `.mcp.json` is committed to this repository. `PhotoReviewMcp.exe check` in a terminal prints one line ending in `ok`
when the program can start.

## What leaves the PC

- What a tool returns (file names, paths, ratings, keywords, collections, camera data and, if allowed, pictures) goes to
  the connected app, which may send it to its provider. Claude Code can also save returned pictures and long lists in its
  session folder.
- The folder list is a boundary that this server keeps. An AI app that also has file or shell tools can read files
  without the server. Use an app you trust, and keep changes off when you do not need them.
- Text inside photos, metadata and file names can try to instruct the assistant. That is why changes are off by default
  and every changing tool asks you first where the client supports it.

## Limits

- No delete, move, rename, export or Develop edits. Photo files are never changed.
- Ratings, flags, labels and keywords are written only to the `.xmp` of a proprietary RAW. A JPEG with such a RAW of the
  same name can be named; a lone JPEG, a DNG, TIFF, PNG or HEIC cannot be rated this way. Use a collection instead.
- Ratings must be on in the app (the switch at the end of the Tools menu) for `set_marks` and `edit_keywords`.
- The app shows a change when it reads the photo again. Ctrl+Z does not take it back; replaced `.xmp` files are kept in
  `%LOCALAPPDATA%\PhotoReviewRs\xmp-backup`, within its size limit.
- Per 10 minutes and per server process: 60 pictures, and 300 photos written to (marks, keywords and collections). One
  changing call takes at most 50 paths.
- Files that are only in the cloud are not opened.
- Folders on mapped drives work; network paths (`\\server\share`) do not.

## Problems

| Answer | Meaning |
|---|---|
| `access_off` | Turn access on in the panel. Also given when `mcp-settings.json` cannot be read. |
| `pictures_off`, `writes_off` | Tick the matching box in the panel. |
| `ratings_off` | Turn ratings on in the app. |
| `outside_folders` | Add the folder in the panel, or ask for a path inside a listed one. |
| `rate_limited` | Wait for the time named in the message, or ask for less. |

Claude Desktop writes its MCP logs to `%APPDATA%\Claude\logs`. The server writes one line per call to its error output:
tool name, result and time, without paths or values.
