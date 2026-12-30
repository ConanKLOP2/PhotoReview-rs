# ADR-D-2026-12-25: less CPU and RAM, run as little as possible

Status: Proposed, acted on (2026-12-25; the goal was asked for by the owner, the choices below are not confirmed).

## Context

The owner asked to lower CPU and RAM use and to skip work whose result nobody sees. Every saving below comes from reading the code and counting calls (tests count the calls and reads), not from measurements, except where [Measured](#measured) gives a number. One idea was timed and dropped (rotation, below).

## Decisions a user or a later developer can notice

- **Preload workers on small CPUs** (S-13, P-522): the default 8 runs as min(8, max(4, logical processors)). Another stored value, and `PHOTOREVIEW_RS_DIAG_PRELOAD_WORKERS`, are used as they are. 8 set on purpose cannot be told from the default.
- **Zoom in a key-held burst:** the full decode of the original waits the same pace delay as the viewer preview (at most 100 ms) and is canceled by the next photo. The last photo of a burst may get its full picture that much later.
- **Preview disk cache:** once over its quota it is trimmed to 5 % under it, not to the quota, so a full cache is not listed again for every new preview. `prune_directory` and the thumbnail store are unchanged.
- **Compare:** with the size display on, two files whose lengths differ and are both above zero say "different" without being hashed; an unreadable one among them says "different", not "unknown". A zero length proves nothing (a file symlink reports 0), so that pair is hashed. With the size display off both are hashed as before. The hashes of a pair that was left are canceled.
- **Minimise:** the GPU bitmaps are released and the D3D device flushed and trimmed. The render target and swap chain stay, the preview RAM cache stays for 60 s (then see [the trim](#trim-after-a-long-minimise-p-521-2026-12-29)), and the decode box is kept so that preload does not fill the cache under another key. A restore uploads from RAM again.
- **Second launch:** Explorer is asked for the folder order only after the instance lock is owned, so a launch that only forwards its file asks nothing. C# asks before the lock. Since round two the launch also asks only when the sort mode uses Explorer's order (Name, SizeDescending, SizeAscending).
- **Sidecar lookups:** Windows matches `<name>.*` by name (`FindFirstFileExW`); nothing is cached. The whole folder is read, as before, unless the name part is ASCII, the path is on a fixed or removable drive (also behind links) and the file system is NTFS or ReFS without a case-sensitive folder, or FAT, FAT32 or exFAT. A failed first call falls back; a later error fails the listing, never a partial one. The lister is installed by `ShellStartup::run` only.
- **Superseded renders stop** (Develop and export): a canceled render gives no picture, no full render starts while a slider is held, and the recipe is read for one photo at a time.

Smaller ones:

- Probing a sibling folder stops at the first image, so a listing error behind it is not seen.
- An undo of a group Delete with two or more files uses one Recycle Bin restore session; an item another program adds to the bin meanwhile is not seen by it.
- A read-ahead thumbnail that would push a cell on screen out of the RAM cache is dropped and read when its cell appears.
- A pan of a zoomed photo re-reads only the Navigator and Crop panels. A panel that starts to use the scroll position must be added there.
- Local dev builds keep line tables only and no debug info for dependencies (P-19). The exhaustive `pr-turbojpeg` orientation sweep is `#[ignore]`: `ci.yml` no longer runs it, the release workflow still does.

### Round two (same day)

- **"Save CPU and RAM"** (Tools menu, off by default, takes effect at once; P-525): no whole-folder preload; at most 8 photos ahead (up to 16 while a key is held) and 2 behind, cut to what fits 0.9 of the cap; at most 2 preload decodes at a time; preview RAM cache at most 1 GiB. Kept in `workspace.json` as `saveCpuAndRam`, written only when on; an older build that rewrites the file drops it. Not covered: the source-bytes cache, thumbnails and GPU caches. Other open windows keep their own state and "Reset settings" does not change it. The price: a far jump is decoded on arrival, and photos beyond the cap come from the disk cache or are decoded again.
- **A preload window that does not fit the preview cache** is cut to 90 % of it once the preview size is measured, dropping first the photos a held key has already passed. C# decodes them and evicts them again. The size is a running mean, so in a folder that turns from small to very large previews the cut comes late.
- **Settings:** a folder reload after a change of sort mode, RAW pairing, RAW support or WebP/HEIC keeps the previews in RAM; C# clears them. A change of decoder still clears them.
- **Sidecar backups:** the folder is listed at the first save of a process, after 64 more saves, after a failed listing and when the cap may be reached, and is then trimmed to 5 % under the cap. Several windows writing at once can exceed the cap until the next listing.
- **Thumbnails that arrive on screen** refresh the workspace panels once per frame instead of once each.
- **Export:** a tone or color edit without a crop or turn is painted into the decoded picture when nothing else holds it, and the source bytes are dropped before the render. The output bytes are the same.
- **Edit fingerprints** are hashed with Windows CNG instead of the portable SHA-256; the digests are the same.
- **Ratings:** the filter panel counts once per key; a successful write counts again only when the index reported something in between.

### Round three (2026-12-27, the features added since round two)

- **A look with only spots or removals** is shown as the healed picture the plane cache keeps, not as a copy of it.
- **Noise reduction** is not run again while another slider is dragged: the denoised copy of a picture of at most 4 megapixels is kept (one, at most 16 MB). An export that also crops, turns or warps denoises its own buffer in place.
- **The spot, blemish and range workers** read the kept healed picture through a lease that cannot change the cache.
- **Edits of copied or renamed photos** found by the thumbnails are written once per thumbnail job, before any change of an edit. Their entries appear up to one job later; a failed write leaves the whole group for the next lookup.
- **Marks of a batch from the analysis** are one write of `analysis-results.json`, also when the batch is undone. When that write fails, all marks of the batch are missing in the file.
- **History rows** compute their id once per step; an unchanged panel snapshot is kept.
- **A model** is hashed once when it is loaded; the hash checked by `serve` also names its optimised copy.
- **Saving** a mask or removal picture whose file is intact does not encode and hash it again; the file is still read and checked. A write into a JPEG does not parse the analysis results again when that photo has none and the file kept its length and time.
- **Whether an index asks for an update** is told from its head; only one that asks is read whole.
- **A radial mask** calls `hypot` only near its edges; the blemish finder no longer holds its color planes twice. The results are bit-identical.
- **Less code:** the same helper written many times became one (language pick, panel clicks, batch checks, rating switches, stored-file key, SHA-256), the three test programs of `pr-mcp` are one, and the `score` command of the AI worker is gone (P-590).

Not done: reading the picture once instead of three times for the haze analysis (written, measured, dropped: about 6 % more CPU time at 24 MP); a limit for the undo history (P-591); keeping the full-size denoised picture (96 to 180 MB); keeping blemish finds across sensitivity changes; `opt-level = 2` for `pr-imaging` in dev builds (gain not measured).

## Trim after a long minimise (P-521, 2026-12-29)

Approved by the owner, who asked to optimise RAM. After the main window has stayed minimised for 60 s (a restore before that cancels the timer), the preview RAM cache keeps only the current photo, the two Compare photos, the Survey photos and the preload window around the current photo (on the side of travel, sizes from the settings). The other previews are freed on a worker thread; a pixel buffer is its own heap allocation, so dropping the last reference frees it.

- The preload run is cancelled and no run starts until the restore, which preloads around the current photo again: the cache fills as before, from the disk cache where it can.
- While the second window is open nothing is trimmed: it goes on showing and stepping photos.
- Kept as they are: the source-bytes cache (compressed file bytes, needed to decode again without reading the disk), thumbnails, the disk cache. The GPU bitmaps are released at the minimise, as before.
- A modal dialog open at the moment the timer fires skips the trim until the next minimise. Decodes already running at the trim (at most the preload workers) finish and may stay.

Checked outside the app (Windows 10, the same `HeapAlloc` call the pixel buffers use): 1,000 buffers of 900 x 600 took the working set to 2,073 MB, freeing 950 of them brought it to 114 MB.

Not verified: the real window (minimise, 60 s, restore), and the working set of the app before and after.

## Per-photo preload work (2026-12-29)

- The composition wires no `prefetch_source_bytes` (C# `ServiceFactories.CreateSourcePrefetch`, not ported): the preload decode reads each file through the same source-bytes cache, so the file is still read once. The read is now part of the registered load: a viewer asking for that photo meanwhile joins it.
- The preload decode reads under the identity its cache key holds instead of stating the file again. A file that no longer matches goes through the old stat-ing read. One narrow difference: a file deleted after the key was built whose bytes are still cached ends as "source changed", not "not found".
- A preload worker decodes on its own thread instead of starting one thread per photo and waiting for it. Viewer, original and compare requests start their threads as before.
- A preview persisted while the disk cache is known to be under quota starts no prune thread (C# starts a task that returns at once).

## Deliberately not done

- Changing the local checks `AGENTS.md` asks for before a PR: an owner decision (P-523).
- Rotating outside WIC instead of with its flip rotator: written, measured and dropped. On a GitHub runner (release build, generated JPEGs, two rounds) it was slower: a 24 MP baseline JPEG with EXIF orientation 6 at full size took 169 ms with the rotator and 286 to 296 ms without, 45 MP 328 against 527 to 534 ms; at screen size it was 2 to 8 % slower.
- Releasing the swap chain or render target on minimise; stopping GPU prefetch while the grid is shown (it would delay the photo when the grid is left).
- Reusing Compare originals or an unfinished Develop render: risk of stale or unedited pixels.
- Reducing a preview by blocks before the WIC thumbnail scaler: written, measured and dropped. On a GitHub runner (release build, median of 20) it was slower: 15.6 against 14.4 ms from 3840 x 2560, 7.2 against 4.5 ms from 2208 x 1160.
- Counting the filter panel by differences: the counts could drift on an undo, a failed write or a shared sidecar.
- Renaming preview disk-cache files after a rating is written into a JPEG: a second writer for these files, to save one background decode per photo of an opt-in feature.
- Smaller embedded previews for portrait RAW photos (P-526) and less preload behind the grid (P-527): owner decisions.
- Small gains in code where a mistake costs more: preload threads and the scheduler's rescan, the worker pool wake-ups, the metadata write queue, the Recycle Bin item reads and safety checks, extra start-up listings, the graphics warm-up (needs the measurement below), the CI gate.

## Seen while measuring

The same run showed that the WIC high-quality scaler costs more than the decode: 24 MP to a 3840 x 2160 box took about 248 ms, the full-size decode alone 128 ms (P-524).

## Measured

One Windows 11 PC, release builds, generated JPEGs, three rounds each, window 1500 x 900, other programs running (2026-12-25). "Before" is round one, "after" is round two. CPU time covers opening the folder, stepping through photos and a rest of 4 s.

| Folder | Build | CPU time | Working set |
|---|---|---|---|
| 3,000 photos of 900 x 600 (60 steps) | before | 20.7 to 24.2 s | 6.4 GB |
| | after, switch off | 20.8 to 23.5 s | 6.4 GB |
| | after, "Save CPU and RAM" on | 1.5 to 2.1 s | 0.29 GB |
| 24 photos of 24 MP (23 steps) | before | 3.8 to 4.2 s | 264 to 291 MB |
| | after, switch off | 4.1 to 4.7 s | 264 to 287 MB |
| | after, switch on | 2.7 to 3.3 s | 267 to 268 MB |

With the switch off round two changes neither folder beyond the noise. With it on, stepping through the 24 MP photos cost more CPU time while moving (1.6 to 2.0 s against 0.3 to 1.1 s), because less was decoded ahead; the delay a user sees was not measured.

### Round three

One Windows 11 PC, release builds of the develop code alone, a generated picture, before (f483b0dc) and after in turns, other programs running (2026-12-27).

| Work | Before | After |
|---|---|---|
| Drag of Exposure with noise reduction and clarity, 3.8 MP, median of 24 | 62 to 64 ms | 23 to 24 ms |
| Drag of Exposure with a radial mask, 3.8 MP, median of 24 | 32 ms | 27 to 29 ms |
| Showing 10 spots again, 24 MP | 15 ms and a second full-size buffer | under 0.05 ms, none |
| Healed picture for a source search, 24 MP | 32 ms | under 0.05 ms |
| Export with crop, noise reduction and clarity, 24 MP: peak memory of the process, five runs | 266 MB | 174 MB |
| The same export: CPU time of the run, making the picture included | 10.2 to 10.5 s | 9.2 to 10.3 s |

The whole app opens and rests as before: 1,000 photos with 20 steps took 66.4 s of CPU time before and 65.6 s after (one run each, both 6.1 GB, "Save CPU and RAM" off); four photos took 82 MB before and 84 MB after (mean of nine runs, 78 to 92 and 74 to 92 MB). At rest neither used CPU time worth naming.

## Release measurement (2026-12-30)

One Windows 10 PC (Ryzen 5 3600, 12 threads, 48 GB), release build of `7bd91a57`, default settings (WicDirect), window client 1484x861, warm Windows file cache, generated JPEGs, 3 runs each (min to max). Each run opens the first file, waits for 6 s of quiet and closes; there is no stepping. CPU time and bytes read cover the whole process. "Preload done" is process start to the last `PreloadItem` trace row.

| Folder | Open | Peak working set | CPU time | Disk read | Preload done |
|---|---|---|---|---|---|
| 300 photos of 24 MP (2.06 GB) | first | 1.87 GB | 46.0 to 46.3 s | 2.06 GB | 5.5 to 5.6 s |
| | second | 1.87 GB | 3.5 to 3.7 s | 0.11 GB | 0.64 to 0.67 s |
| 3,000 photos of 900 x 600 | first | 6.15 GB | 27.8 to 28.1 s | 0.50 GB | 3.70 to 3.73 s |
| | second | 6.15 GB | 27.8 to 28.1 s | 0.50 GB | 3.71 to 3.82 s |
| 400 photos of 900 x 600 | first | 0.91 GB | 2.6 to 2.8 s | 0.07 GB | 0.54 to 0.57 s |
| | second | 0.91 GB | 2.4 to 2.6 s | 0.07 GB | 0.54 to 0.57 s |

The small photos are decoded again on the second open. The figures are not comparable with the tables above (other files, window and harness). The build just before #1301 (`ea1e7b3e~1`), alternated with this one in the same harness, gave the same CPU time and working set within about 1 s on the 24 MP and 3,000-photo folders.

400 photos, span from the first to the last `PreloadItem` row, 5 alternating runs each, median (range). This is not the test behind the figures in the body of #1301, and "current" includes every later change too.

| Source-bytes cache | Before #1301 | `7bd91a57` |
|---|---|---|
| On | 246 ms (239 to 253) | 225 ms (213 to 248) |
| Off (default) | 270 ms (259 to 299) | 241 ms (233 to 263) |

The ranges overlap. Not measured: stepping or a held key, time to the first picture, a cold file cache.

## To measure (not measured yet)

Startup with and without the warm-up and for the first instance after the later Explorer query; full decodes started while an arrow key is held zoomed; 4 against 8 preload workers on a 2 to 4 thread machine; one `<name>.*` listing in a folder of about 15 000 files; CPU time of a canceled 45 MP render; CPU time while scrolling and at rest on a 5 000-photo grid on a 4K screen.

## Consequences

Undo by reverting the change in question; file formats, the journal and settings are unchanged.
