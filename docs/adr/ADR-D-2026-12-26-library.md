# ADR-D-2026-12-26: library folders, saved filters and photo lists

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

Rust-only, workspace layout only.

## Index

- `library.json` holds the folders; `library-index\<16 hex of SHA-256 of the folder>.json` holds the photos of one folder, without GPS. A shard is a cache (a damaged one is rebuilt); `library.json` is user data (a damaged or newer one is never written).
- Folders are scanned only on request. Without `library.json` nothing is read and no worker starts. A failed read is "unread", never "unrated"; an interrupted listing removes nothing.
- Skipped below a root: `Export`, `Merged`, hidden and system folders, folders already walked. Limits: 50,000 photos per folder, depth 16, 20,000 folders.
- The index follows moves, renames, their Undo and written ratings and keywords of the app, marking a folder "needs update" before it writes. Copy and Recycle are not followed. Changes made outside the app appear only after an update.
- "Find folder again" needs 80 % of up to 20 samples by name and size, and rewrites collections and folder rules before `library.json`.

## Saved filters (smart collections)

- Title, caption and creator: the conditions "contains" (OrdinalIgnoreCase, for the creator in one name), also over the open folder. Values come from where the rating does: the sidecar, else XMP inside a JPEG while that switch is on; the Info panel's per-field fallback to the JPEG is not followed. Kept and searched: the first 384 bytes of the title, 768 of the caption and 256 of all creators together (UTF-8), so at most 1,408 bytes a photo in memory and in the index (twice that on disk if every character is escaped; 8 bytes for a photo without texts), and the size limit of an index file is 192 MiB. A record made before (no `tx`) has unknown texts: a text condition counts it as "texts not indexed" instead of answering, and the next update of the folder reads it again (P-633, P-634). The MCP server does not read the index or the saved filters.

- `searches.json`, one level of all or any. An item with anything this build does not know is kept, listed and never run: dropping a rule would widen the result just before a batch delete.
- A photo that was not read is never a hit. A filter without a hit keeps the view.
- A library search picks hits from the index, then lists each hit folder once, reads changed files again and asks the query again. It never writes the index. At most 20,000 results, a RAW+JPEG pair counting as one. A search that needs an unreadable `edits.json` or `collections.json` does not run.
- A result list keeps a photo that stops matching until "Run again".

## Photo lists across folders

- A collection or a library search is a catalog source without session, Explorer order, sibling folders or folder lock; preload covers only the window; at most 20,000 photos.
- Rename, Move, Copy, Delete (one or a selection) and Undo work in a list, with the existing source checks. Relative destinations are taken per photo folder; a moved photo stays a member under its new path; an Undo of a photo the list does not hold opens its folder. Duplicate clean-up stays off. A confirmation names the number of folders.

## Limits

Never tried on network drives or with a real large library.

Clean-up: an update ends by deleting the indexes nothing needs: those of folders in no library folder, and those of folders that are gone below the updated one, the latter only when every folder was listed, every index was written and the library folders holding them are there. A stopped update deletes nothing. "Find folder again" writes its indexes a second time after it changed `library.json`, because another window may clean up in between.

Measured on one PC with synthetic records and a warm file cache (`library_measure` in `pr-shell`, release): an index takes about 190 bytes per photo (19 MB for 100,000). A search up to the point where the hit folders are listed again takes 0.12 s for 10,000 photos in 100 folders and 0.4 to 1.2 s for 100,000 photos in 100 or 1,000 folders; the number of folders counts more than the number of photos. Peak working set of the process: 18 MB. For a header 128 KiB of a RAW and 64 KiB of a TIFF are read; HEIC was not measured.
