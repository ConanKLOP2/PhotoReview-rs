# ADR-D-2026-12-25: less CPU and RAM, run as little as possible

Status: Proposed, acted on (2026-12-25; the goal was asked for by the owner, the choices below are not confirmed).

## Context

The owner asked to lower CPU and RAM use and to skip work whose result nobody sees. Every saving below comes from reading the code and counting calls (tests count the calls and reads), **not from measurements**: no CPU, RAM or time figure was measured on the app. One idea was timed and dropped (rotation, below).

## Decisions a user or a later developer can notice

- **Preload workers on small CPUs** (S-13, P-522): the default 8 runs as min(8, max(4, logical processors)). Another stored value, and `PHOTOREVIEW_RS_DIAG_PRELOAD_WORKERS`, are used as they are. 8 set on purpose cannot be told from the default.
- **Zoom in a key-held burst:** the full decode of the original waits the same pace delay as the viewer preview (at most 100 ms) and is canceled by the next photo. The last photo of a burst may get its full picture that much later.
- **Preview disk cache:** once over its quota it is trimmed to 5 % under it, not to the quota, so a full cache is not listed again for every new preview. `prune_directory` and the thumbnail store are unchanged.
- **Compare:** with the size display on, two files whose lengths differ and are both above zero say "different" without being hashed; an unreadable one among them says "different", not "unknown". A zero length proves nothing (a file symlink reports 0), so that pair is hashed. With the size display off both are hashed as before. The hashes of a pair that was left are canceled.
- **Minimise:** the GPU bitmaps are released and the D3D device flushed and trimmed. The render target and swap chain stay, the preview RAM cache stays (P-521), and the decode box is kept so that preload does not fill the cache under another key. A restore uploads from RAM again.
- **Second launch:** Explorer is asked for the folder order only after the instance lock is owned, so a launch that only forwards its file asks nothing. C# asks before the lock.
- **Sidecar lookups:** Windows matches `<name>.*` by name (`FindFirstFileExW`); nothing is cached. The whole folder is read, as before, unless the name part is ASCII, the path is on a fixed or removable drive (also behind links) and the file system is NTFS or ReFS without a case-sensitive folder, or FAT, FAT32 or exFAT. A failed first call falls back; a later error fails the listing, never a partial one. The lister is installed by `ShellStartup::run` only.
- **Superseded renders stop** (Develop and export): a canceled render gives no picture, no full render starts while a slider is held, and the recipe is read for one photo at a time.

Smaller ones:

- Probing a sibling folder stops at the first image, so a listing error behind it is not seen.
- An undo of a group Delete with two or more files uses one Recycle Bin restore session; an item another program adds to the bin meanwhile is not seen by it.
- A read-ahead thumbnail that would push a cell on screen out of the RAM cache is dropped and read when its cell appears.
- A pan of a zoomed photo re-reads only the Navigator and Crop panels. A panel that starts to use the scroll position must be added there.
- Local dev builds keep line tables only and no debug info for dependencies (P-19). The exhaustive `pr-turbojpeg` orientation sweep is `#[ignore]`: `ci.yml` no longer runs it, the release workflow still does.

## Deliberately not done

- Trimming the preview RAM cache after a long minimise: an owner decision (P-521).
- Changing the local checks `AGENTS.md` asks for before a PR: an owner decision (P-523).
- Rotating outside WIC instead of with its flip rotator: written, measured and dropped. On a GitHub runner (release build, generated JPEGs, two rounds) it was slower: a 24 MP baseline JPEG with EXIF orientation 6 at full size took 169 ms with the rotator and 286 to 296 ms without, 45 MP 328 against 527 to 534 ms; at screen size it was 2 to 8 % slower.
- Releasing the swap chain or render target on minimise; stopping GPU prefetch while the grid is shown (it would delay the photo when the grid is left).
- Reusing Compare originals or an unfinished Develop render: risk of stale or unedited pixels.
- Small gains in code where a mistake costs more: preload threads and the scheduler's rescan, the worker pool wake-ups, the metadata write queue, the Recycle Bin item reads and safety checks, extra start-up listings, the graphics warm-up (needs the measurement below), the CI gate.

## Seen while measuring

The same run showed that the WIC high-quality scaler costs more than the decode: 24 MP to a 3840 x 2160 box took about 248 ms, the full-size decode alone 128 ms (P-524).

## To measure (none measured)

Startup with and without the warm-up and for the first instance after the later Explorer query; GPU memory and private bytes before, during and after a minimise; full decodes started while an arrow key is held zoomed; 4 against 8 preload workers on a 2 to 4 thread machine; one `<name>.*` listing in a folder of about 15 000 files; CPU time of a canceled 45 MP render; CPU time while scrolling and at rest on a 5 000-photo grid on a 4K screen.

## Consequences

Undo by reverting the change in question; file formats, the journal and settings are unchanged.
