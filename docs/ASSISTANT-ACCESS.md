# Assistant access (MCP)

`PhotoReviewMcp.exe`, beside `PhotoReviewRs.exe`, lets an AI app on this PC (for example Claude Code or Claude Desktop)
look at photo folders you choose through the Model Context Protocol. The AI app starts it; it talks over standard input
and output, has no window and makes no network connection of its own. Everything is off until you turn it on.

## What it can do

| Tool | Use | Reads or writes |
|---|---|---|
| `photoreview_status` | What is on and which folders are visible (also answers while access is off) | reads |
| `list_photos` | Photos of one folder with rating, flag, label and keywords; filters | reads |
| `get_photo_info` | The same for named photos, plus camera data and whether a change can be saved; with `include_text` also title and caption | reads, texts need titles and captions on |
| `get_photo_preview` | One reduced picture (long edge 256 to 1024 px) with your saved edits | reads, needs pictures on |
| `get_analysis_results` | Descriptions PhotoReview already stored from its [photo analysis](PHOTO-ANALYSIS.md), for up to 20 photos or the photos of one folder | reads, needs pictures on |
| `list_collections` | Collections that have photos in the visible folders | reads |
| `get_collection` | The photo paths of one collection | reads |
| `set_marks` | Rating, flag, colour label | writes `.xmp` files |
| `edit_keywords` | Adds and removes keywords | writes `.xmp` files |
| `set_text` | Writes a title and/or caption of its own per photo | writes `.xmp` files, needs titles and captions on |
| `add_to_collection` | Adds photos to a collection, or creates one | writes `collections.json` |
| `remove_from_collection` | Takes photos out of a collection | writes `collections.json` |

The five writing tools also need changes to be on. A RAW and JPEG of one shot count as one photo
only when PhotoReview shows them as one (the **JPEG+RAW pairs** setting; by default they are separate).

## Ready-made prompts

Three prompts can be started from the AI app (in Claude Code as slash commands; where they appear depends on the app).
Each asks for a folder and sends one message that says which tools to use, to propose first and to wait for your yes.

| Prompt | Arguments | What it asks for |
|---|---|---|
| `cull_folder` | `folder` | Stars and flags; a collection for photos that cannot be rated |
| `add_keywords` | `folder`, `language` (`en` or `vi`, optional) | Keywords, from stored descriptions first |
| `write_captions` | `folder`, `language` (`en` or `vi`, optional) | Titles and captions for photos without one |

Their titles and descriptions (also those of the arguments) are in the language of the app; the names are fixed. The
message asks for answers in that language; the message itself is English. `language` is the language of the keywords
or texts to write. A prompt reads no photo or folder and allows nothing: the switches, the folder list and the limits
above and below hold as for any request. The instruction to wait is a request to the model, not a lock.

## Turn it on in the app

In the workspace layout (the last toolbar button), open the section **Assistant access (MCP)** on the right. It starts
closed.

1. **Turn on…** and confirm.
2. **Add folder…** for each folder the assistant may see, with its subfolders (at most 32; not a whole drive).
3. **Give pictures and descriptions** only if the assistant should know what is in the photos.
4. **Allow rating and keyword changes** only when you want it to change things; this covers collections too. While
   ratings are off in the app, the panel says that marks and keywords cannot be changed yet.
5. **Titles and captions too** only if the assistant should read them, and with changes allowed write them. It is off
   also for someone who allowed everything else before.

The listed folders and their **Remove** buttons are shown while access is off too, so a folder can be taken out without
turning access on. A change in the panel applies to the next call; the AI app need not be restarted. The settings are in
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

## Paths and collections

- A path is a plain absolute path on a drive. Below a listed folder it must use the real names: a short (8.3) name, or
  a junction or symbolic link below the folder, is answered with `bad_path`, even when it points inside the folder. The
  listed folder itself may be a link.
- A path with hidden characters (control characters, text-direction overrides and isolates, tag characters other than
  the England, Scotland and Wales flags, or a variation selector with nothing to vary) is not given out. `list_photos`
  and `get_collection` leave it out and say how many in `left_out`; a request that names it gets `bad_path`; a listed
  folder of this kind is not named by `photoreview_status`.
- A collection shows only members in the listed folders whose folder does not lead outside them through a link. A
  collection with no such member does not exist for the assistant, also when it asks to add or remove photos. Creating
  one under its name answers `name_taken`, only when the call names a usable photo and counts against the write limit.

## Titles and captions

- `get_photo_info` with `include_text` gives `title` and `caption` (or `null`) for at most 10 photos per call. They are
  cleaned of control and invisible characters and cut at 256 and 2000 characters. `title_exact` and `caption_exact` are
  true only when the text shown is exactly the stored one; for an `.xmp`, or XMP inside a JPEG, that PhotoReview cannot
  read both texts are `null` and not exact. `list_photos` never gives them.
- `set_text` takes 1 to 50 `photos`, each a `path` with `title`, `caption` or both. A field is written only while it is
  empty. To replace a text the call names it in `expected_title` or `expected_caption`; the field is written only while
  the file holds exactly that text, checked at the write. Otherwise the answer is `text_there` and nothing changes.
- A text is never removed. A value that cleaning would change is refused: empty, control, invisible or direction
  characters (the joiners of emoji and of some scripts between two visible characters stay), a line break in a title,
  tabs or blank lines in a caption, spaces at the ends, or too long. A CRLF in a caption is stored as a line feed.
- Two photos of one call that share an `.xmp` (a RAW and its JPEG) get one title and caption: the second is answered
  with `same_sidecar`.
- A field the `.xmp` does not hold counts as there when the JPEG of the photo (itself, or the one beside a RAW) holds a
  text for it, also while writing into JPEG files is off: `get_photo_info` gives that field as `null` and not exact, and
  `set_text` answers `text_there`. The same when that JPEG cannot be read or is only in the cloud (it is not downloaded).
  While writing into JPEG files is on, RAW and JPEG shown as separate photos let you read the text from the JPEG; a pair
  shown as its RAW does not give it.

## Stored descriptions

`get_analysis_results` hands over what the photo analysis of the app already got, so that the photos are not sent and
paid for again. It analyses nothing, sends nothing to the Claude API, needs no key and changes no stored result.

- Ask with `paths` (1 to 20) or with `folder` (only the photos directly in it; `limit` 1 to 20, default 10, and
  `cursor` for the next page), not both.
- Each item is `stored`, `changed` (the file has another size or time than the one described, so no texts are given),
  `none` or `error`. A stored one has title, caption, keywords, technical and aesthetic notes, suggested rating, model,
  language and time. Cost and whether the app applied keywords or rating are not given: `get_photo_info` shows what the
  photo holds.
- When the app shows a RAW and JPEG as one photo, the description of the other file is used if the named one has none,
  and `result_path` says which file it belongs to.
- A folder lists only the stored ones and says in `changed` how many no longer match.
- Comparisons of photos are not stored, so they cannot be read.

## What a change replaced

Before a changing call writes anything, the server records it in `%LOCALAPPDATA%\PhotoReviewRs\assistant-changes`,
one file per call, and it adds the old and new values photo by photo, before the next photo is written.

- A file holds the time, the tool, the photo paths, the old and new ratings, flags, labels, keywords, titles and
  captions, and for collections the name and the members added or removed. Nothing else, and it stays on this PC.
- The newest 200 calls are kept. A call that changed nothing leaves no file.
- A record left open (the program ended or failed during the call) means that its result is not fully known. For a
  collection it then names the photos the call asked for, not necessarily those that changed.
- If the record cannot be written, nothing is changed. If it fails during a call, no further photo is written.
- The app lists these records and can take a change back, see below.

## Take a change back in the app

The end of the panel section **Assistant access (MCP)** lists the newest 20 records under **Changes by the assistant**,
also while access is off: local time, folder, number of photos and each field with its old and new value (`several
values` when the photos differ), or a collection's name with the members added and removed. The list is read when the
section comes on screen and after an Undo.

- **Undo…** asks first. It is your own command, so it needs neither the switches nor the folder list; for ratings,
  flags, labels, keywords, titles and captions ratings must be on, and no batch or file action may run.
- A value goes back only while the file still holds what the assistant wrote; what you changed since stays. Only `.xmp`
  files are written, never a JPEG, and a sidecar the assistant created stays.
- When a newer record that is not undone touched the same field of the same photo (a RAW and its JPEG count as one) or
  the same member of a collection, you are asked to undo the newer one first.
- A newer call that ended without recording what it left in a photo holds back the older records of that photo for
  good: nothing can tell which values it wrote. An Undo of such a record leaves that photo as it is and takes back the
  others.
- A photo that an Undo did not find no longer holds back the other photos of older records, until PhotoReview is closed.
  It is not written by those older records while it has a newer change.
- Added members are taken out and removed ones put back. A collection the assistant created stays, maybe empty; one that
  is gone or was renamed is skipped.
- The status line says how many values were taken back, left as they are and failed, and how many photos were not found
  (those stay on offer). A value whose old value was not recorded is left as it is. A closing window waits for the
  writes.
- **Result unknown** marks a call that did not tell how it ended. From ten minutes after the call it can be undone for
  the photos whose values were recorded; its collection members cannot.
- **Clear list…** asks, then removes the records that have ended. Photos and collections stay as they are. Unreadable
  and unfinished records stay, and so do the ended ones that hold back the Undo of an unfinished one.
- Ctrl+Z does not undo the assistant's changes, and its Undo here does not change what Ctrl+Z takes back. The Classic
  layout has no such list.

## What leaves the PC

- What a tool returns (file names, paths, ratings, keywords, collections, camera data and, if allowed, pictures,
  stored descriptions, titles and captions, which can hold names and places) goes to the connected app, which may send it to its provider. Claude Code can also save returned
  pictures and long lists in its session folder.
- The folder list is a boundary that this server keeps. An AI app that also has file or shell tools can read files
  without the server. Use an app you trust, and keep changes off when you do not need them.
- Text inside photos, metadata (titles and captions included), file names and stored descriptions can try to instruct the assistant. That is why changes are off by default
  and every changing tool asks you first where the client supports it.

## Limits

- No delete, move, rename, export or Develop edits. Photo files are never changed.
- Ratings, flags, labels, keywords, titles and captions are written only to the `.xmp` of a proprietary RAW. A JPEG with such a RAW of the
  same name can be named; a lone JPEG, a DNG, TIFF, PNG or HEIC cannot be rated this way. Use a collection instead.
- Ratings must be on in the app (the switch at the end of the Tools menu) for `set_marks`, `edit_keywords` and
  `set_text`.
- The app shows a change when it reads the photo again. Ctrl+Z does not take it back (the panel's **Undo…** does); replaced `.xmp` files are kept in
  `%LOCALAPPDATA%\PhotoReviewRs\xmp-backup`, within its size limit, and the old values in `assistant-changes`.
- An AI app that runs the server inside its own app package (MSIX) can read but not change. Microsoft Learn,
  "Understanding how packaged desktop apps run on Windows - MSIX", says that for virtualized apps new files under
  `AppData` are written to a private per-user, per-app location; such a record, collection list or lock file might
  never reach PhotoReview. Whether a server started by Claude Desktop is affected is not known.
- Per 10 minutes and per server process: 60 pictures, and 300 photos written to (marks, keywords, texts and collections). One
  changing call takes at most 50 paths.
- Files that are only in the cloud are not opened.
- One `get_analysis_results` call gives at most 20 items.
- Folders on mapped drives work; network paths (`\\server\share`) do not.
- The app and the server take turns on metadata files; other programs do not, and a move or rename in the app during a
  change can leave an `.xmp` behind.
- Names are cleaned of hidden characters for display. So a subfolder with such a name is listed by `list_photos` under a
  name that does not open, and the path repeated in a refusal can look like the path of another file.
- A photo that is itself a link to another name is listed by `list_photos`, but its values cannot be read and it cannot
  be opened.

## Problems

| Answer | Meaning |
|---|---|
| `access_off` | Turn access on in the panel. Also given when `mcp-settings.json` cannot be read. |
| `pictures_off`, `writes_off`, `texts_off` | Tick the matching box in the panel. |
| `text_there` | The photo has another title or caption, or its JPEG cannot be checked. Read the text with `get_photo_info` and name it to replace it; when none is given, change it in PhotoReview. |
| `same_sidecar` | Another photo of the call uses the same `.xmp`; give the file one title and caption. |
| `results_unreadable` | The stored descriptions are damaged or from a newer version; the file is left as it is. |
| `listing_changed` | The list changed between two pages; start again without a cursor. |
| `ratings_off` | Turn ratings on in the app. |
| `outside_folders` | Add the folder in the panel, or ask for a path inside a listed one. |
| `bad_path` | Give the real path: no short name, link below the folder or hidden character. |
| `name_taken` | Choose another collection name. |
| `rate_limited` | Wait for the time named in the message, or ask for less. |
| `no_sidecar` | The server has no `.xmp` it may write for this photo. A JPEG without a RAW can be rated in PhotoReview with writing into JPEG files on. PhotoReview cannot rate a DNG, TIFF, PNG or HEIC either (except a DNG shown as one photo with its JPEG: saved into the JPEG, same switch); use a collection. |
| `value_in_jpeg` | The value to remove is inside the JPEG, which the server never changes; change it in PhotoReview. |
| `busy` | Another program is writing or reading the file; try again. |
| `log_unavailable` | What a change replaces cannot be recorded in `assistant-changes`, so nothing (more) was changed. Try again when it says so; else check that the folder can be written. |
| `packaged_client` | The AI app runs the server inside its own app package. Use Claude Code or another client for changes; reading works. |
| `stranded` | An `.xmp` was not saved safely; look for a copy under a temporary name beside the photo before retrying. |

Claude Desktop writes its MCP logs to `%APPDATA%\Claude\logs`. The server writes one line per call to its error output:
tool name, result and time, without paths or values.

## What has been tried

On 2026-12-27 the real `PhotoReviewMcp.exe` was driven over stdio by a small test client on temporary photos: status,
list, filter, a preview without EXIF, marks and Vietnamese keywords on a RAW, a collection, and the refusals outside the
folders and with each switch off. The panel was looked at in Vietnamese at 1400x860 and 100 % scaling. Claude Code
2.1.332 was then connected with a temporary configuration: it reported the server as connected and listed its ten tools.
No tool was called by it then, because its sign-in had expired. Claude Desktop has not been tried.
Later that day the program with titles, stored descriptions and the change record was driven the same way, and the list of
its changes was looked at in the app (1400x1000, 100 % scaling): five changes were listed, and an Undo put a rating back
in the `.xmp`.
With a sign-in, Claude Code 2.1.332 (Sonnet) then used the server on temporary photos. It listed 12 tools and 3 prompts.
Reading, previews and the refusals `outside_folders`, `bad_path`, `pictures_off` and `texts_off` came out as described.
Each prompt ended with a proposal and wrote nothing. In print mode (`claude -p`) Claude Code answered every changing
call with `MCPTool requires permission`, also with the server in `--allowedTools`. In an interactive session the user
allowed the five changing tools one by one: marks, keywords, title and caption were in the `.xmp`, the collection was
right, the change record held all five calls and the photo files were unchanged. An interactive session can take the
first message before the server is connected; the assistant then says that it has no tools, and asking again is enough.
Design: [ADR](adr/ADR-D-2026-12-27-assistant-access.md).
