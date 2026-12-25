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

- `searches.json`, one level of all or any. An item with anything this build does not know is kept, listed and never run: dropping a rule would widen the result just before a batch delete.
- A photo that was not read is never a hit. A filter without a hit keeps the view.
- A library search picks hits from the index, then lists each hit folder once, reads changed files again and asks the query again. It never writes the index. At most 20,000 results, a RAW+JPEG pair counting as one. A search that needs an unreadable `edits.json` or `collections.json` does not run.
- A result list keeps a photo that stops matching until "Run again".

## Photo lists across folders

- A collection or a library search is a catalog source without session, Explorer order, sibling folders or folder lock; preload covers only the window; at most 20,000 photos.
- Rename, Move, Copy, Delete (one or a selection) and Undo work in a list, with the existing source checks. Relative destinations are taken per photo folder; a moved photo stays a member under its new path; an Undo of a photo the list does not hold opens its folder. Duplicate clean-up stays off. A confirmation names the number of folders.

## Limits

Never tried on network drives or with a large library; no speed was measured.
