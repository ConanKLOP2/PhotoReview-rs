# PhotoReviewRs

Rust rewrite of [PhotoReview](https://github.com/ConanKLOP2/PhotoReview), a Windows photo review app (Explorer order,
fast switching, Compare, recoverable Move/Copy/Delete with Undo, camera RAW). Goal: identical behaviour, at least
equal speed. The C# app stays in use alongside this one; the two never share data (see `docs/adr/R0002`).

**Status:** under construction, not usable yet (Waves 1 to 10 are on master except the conditional W8-12j, but parity is not closed, see `bash tools/dev/parity.sh stats`; attended measurements, the RAW corpus and the release review are open; the two-week trial comes later). Current state: [`task_on_progress.md`](task_on_progress.md). Plan: [`docs/PLAN.md`](docs/PLAN.md).

## Requirements

- Windows 10/11 x64
- Rust (rustup, MSVC toolchain); `rust-toolchain.toml` selects the version
- Visual Studio Build Tools with "Desktop development with C++" (MSVC linker + Windows SDK)

## Build and test

```powershell
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Lightroom-style features (Rust only)

A shortcut or action you bound to one of these keys keeps its own meaning. By default the app does not change a photo file: ratings go to the `.xmp` next to a RAW, everything else to the app's own data. The one exception is a switch you turn on yourself (below).

- **Rating, flags, labels** (off by default, switch at the end of the Tools menu): `0`-`5` stars, `6`-`9` red, yellow, green, blue, `P` pick, `X` reject, `U` no flag; with Shift, then the next photo. "Auto-advance after rating" (Rating panel or right-click Rating menu; off by default) makes every rating key show the next photo, and Shift then stays. With rating off, `P`, `X`, `U`, `0` and `5`-`9` say where to turn it on. Ctrl+Z takes the last change back and shows that photo again. DNG and other formats without a sidecar cannot be rated, and a lone JPEG only with the switch below. While rating is on, the keys `1` to `4` set stars instead of their default zoom commands.
- **Ratings inside JPEG files** (off by default, the switch under the rating one in the Tools menu): rating, flag and label are then written into the JPEG file itself, which changes its size and modified date, and for a RAW+JPEG pair shown as one photo into both the `.xmp` and the JPEG. A lone JPEG can then be rated. If one of the two fails, the status line says which one was saved. A JPEG is left as it is when the app cannot be sure the rest of the file stays right; this includes many camera JPEGs that carry a preview behind the image. A DNG+JPEG pair shown as the DNG saves into the JPEG only and says so.
- **Keywords** (with rating on): Ctrl+K adds words, separated by commas, to the photo or the selected photos; bare `K` stays Keep Zoom. In the workspace the Keywords panel also removes them (click a ticked word) and suggests words already used in the folder, as far as they were read. "Filter and sort" filters by keyword, or by having none. They are written where ratings are: the `.xmp` next to the photo, and with the switch below into the JPEG file. Only the flat keyword list is written; Ctrl+Z takes the last change back.
- **Photo information** (with rating on, workspace only): the Info panel shows the title, caption, creator, copyright, usage terms, city and country of the photo; click one to change it, and leave the box blank to remove it (separate creators with `;`). With photos selected, the value typed is set on all of them after one question, and nothing is removed. Ctrl+Z takes the last change back. They are written where ratings are; values that only the JPEG file holds are shown read-only while writing into JPEG files is off.
- **Metadata template** (needs ratings switched on): under "Template" in the Info panel, set a creator, copyright and usage terms once (blank takes a field out), then press "Apply to this photo" / "Apply to N photos", or choose "Apply metadata template" in the Rating part of the right-click menu (there only while the template holds something; no key). Only the fields the template holds are changed, a selection is asked about once, and Ctrl+Z restores what each photo had. The template is kept in `metadata-settings.json`.
- **Sidecars**: `.xmp` and `.acr` files follow move, copy, delete, rename and undo.
- **Filter and sort**, **Collections**: in the right-click menu; `B` adds the photo to the Quick Collection or takes it out. The window title says how many photos are shown while a filter is on. "Find by file name" takes several parts of names at once, "Keep sort and filter for every folder" carries them to the next folder, and in Classic with rating on Ctrl+L shows only the picks. "Open all (every folder)" shows a whole collection (it switches to the workspace layout).
- **Recent folders**: the last 10 folders, in the right-click menu; the folder picker starts at the last one while nothing is open.
- **Keywords menu**: in the Rating part of the right-click menu, a word of the photo can be removed and a word of the folder added.
- **Show in Explorer**: the photo, or the folder of the last export, from the Export part of the right-click menu.
- **Finishing a culling session** ("More tools" in the right-click menu): "Move rejected photos to Recycle Bin" and "Move rejected photos to folder" act on the rejected photos the list shows, with one question and one Ctrl+Z; those hidden by a filter or a stack stay. The first choice may only read the flags and ask to be chosen again. In the classic layout "Select the shown photos in the grid" (while a filter is on) switches to the workspace grid with them selected. In Survey, "Keep this one, reject the others" flags the photos. "Level the selected photos" sets the straighten angle of those without a crop, angle or perspective. Skip (Space) tells how many listed photos were skipped.
- **Compare** zooms and pans both photos together.
- **Keys**: `F1` lists the keys that work now and Ctrl+`,` opens Settings. The right-click menu has "File actions" (the configured actions, Move to, Copy to), "View" (with "Mark or unmark for survey" and "Survey") and the same list. The Shortcuts page of Settings notes when a key you bound turns a built-in feature off (it does not block Save). In the quick edit of the classic layout Ctrl+Z and Ctrl+Y walk the edit history (never a file action), Ctrl+Shift+C and Ctrl+Shift+V copy and paste the edit, and `\` shows the photo before the edit.
- **Quick edit**: `E` opens it, Up and Down choose a value (exposure, temperature, tint, contrast, highlights, shadows, whites, blacks, vibrance, saturation, three points of the tone curve at 25, 50 and 75 % (shown as "points" and left alone once the curve was drawn in Develop), the hue, saturation and luminance of eight colours, sharpening with its radius and threshold, noise reduction, vignette, crop, straighten; with Shift: the previous or next group), `[` and `]` change it (Shift: large step; Ctrl+Shift: the smallest step, 0.02 EV for exposure and one unit elsewhere), Backspace resets it (Shift: all). Ctrl+`[` and Ctrl+`]` turn the photo by 90 degrees. In the workspace Develop the same keys also walk colour grading (after the colour mix; its tab follows), grain (after the vignette) and perspective (after straighten), and a double click on the tone curve graph resets the curve of the shown tab. Presets and copy/paste are in the right-click menu and never change crop, turn or straighten; a preset can be updated, renamed and deleted there, and "Paste crop and straighten" is a command of its own (the crop ratio is pasted as seen on the copied photo, and a photo without a crop takes the crop away). In workspace Develop, "Apply previous edit" in the Presets panel gives the photo the values of the other photo you changed last in this folder (as one step; with photos selected, all of them). Lightroom does not see these edits.
- **More in workspace Develop**: sliders for local contrast, haze removal, surface detail and lens corrections (distortion, colour edges, corner brightness, purple fringe; "Paste lens correction" copies them), gradient, radial and brush masks with their own values including sharpness and noise, each of which can be limited by brightness or by up to five colours picked on the photo ("Luminance range" and "Colour range" add such a mask of the whole photo; Esc stops picking before it closes the tool), spot removal in the "Retouch" panel (round blemishes; objects have their own tool below) and a grey-spot picker for white balance. "Lens corrections" can also correct distortion, colour edges and corner light automatically from a lens database shipped with the app (a per-photo switch, off by default; data from [Lensfun](assets/lensfun/SOURCE.md), CC BY-SA 3.0), by the camera, lens, focal length and aperture in the photo; leave it off when the camera already corrected the picture. It was not tried on real photos. An older version of the app neither shows nor changes the edit of a photo with masks or spots.
- **Auto** (workspace Develop; Ctrl+U, or "Auto" in the Quick edit menu of Classic): "Auto" sets the light and colour sliders from the photo itself and "Auto white balance" sets temperature and tint only; each is one step. "Auto" also works on all selected photos, "Auto white balance" on the open photo only. It is formulas, not AI: good photos are left nearly as they are, skin keeps its colour and depth, and a strong colour of the scene is not "corrected". It reads 8 bit, so it cannot recover a blown sky, and it takes warm wood or sand for skin.
- **Retouch** (workspace Develop, `Q`): the spot tool with a size you choose before clicking (mouse wheel or `[` `]`, a ring shows it) and up to 256 spots, and four brushes: soften skin, whiten teeth, brighten eyes, remove red eye. They change light and colour only; nothing reshapes a face or a body.
- **Local AI tools** (workspace Develop; these run on your PC and send no photo anywhere; the separate AI analysis below does, and only after you agree): "Select subject" and "Select sky" make a mask; "Remove object" fills what you paint over (at most 16 per photo; large areas get soft; not for small spots); "Reduce noise with AI" for RAW photos (strong noise only; it needs "Develop from sensor data", which it switches on). Each result is one undo step and is saved, so viewing and exporting later need no model. See [how to get the models](#models-for-the-ai-tools).
- **Assistant access (MCP)** (workspace, right side; off by default): `PhotoReviewMcp.exe` lets an AI app on this PC, such as Claude Code or Claude Desktop, list the photos of folders you choose and, only if you allow it, see reduced pictures and stored descriptions or change ratings, keywords and collections, and titles and captions behind a switch of their own; the panel lists its changes and can undo them (Ctrl+Z does not). "Turn off assistant access (MCP)" in the Tools menu switches it off from either layout and in Basic mode. What it reads goes to that app and may go to its provider. See [assistant access](docs/ASSISTANT-ACCESS.md).
- **AI analysis through the Claude API** (workspace, right side; off by default): a Claude model suggests titles, captions, keywords and stars, or ranks a few photos. It asks before every run, then sends reduced pictures to Anthropic, and costs money on your own API account, with a limit per run and per month (20 USD by default; this PC's own count, not the bill). See [photo analysis](docs/PHOTO-ANALYSIS.md).
- **Bursts** (workspace Library, left panel): finds photos taken in a row by camera and capture time (up to 2 s apart), on this PC only; a click selects a run, and nothing is rated, moved or stored.
- **Versions** (workspace Develop): keep up to 16 versions of the edits of a photo, apply one, and export one or all of them.
- **RAW from sensor data** (workspace Develop, the RAW panel; off by default, per photo): "Develop from sensor data" makes the picture from the 16-bit data of the RAW instead of the camera's preview, with its own exposure (±3 EV), temperature, tint and highlight recovery; everything else of the edit works on that picture as before, and an export decodes the RAW in full. It costs a few seconds per photo and, while decoding, about 19 bytes per pixel of memory (some 0.9 GB for 45 MP); the preview stays on screen meanwhile, and neighbouring photos are not decoded ahead. Limits: the later sliders still work on 8 bit; there is no Kelvin scale; an area clipped in all three colours stays grey (it takes a cast with temperature or tint); colours differ from the camera preview, and a lens distortion the camera corrected there comes back. In low-resource mode, or when memory is short, the data is kept at 8 megapixels at most. A thumbnail of a photo not developed in this session shows the preview, marked "RAW…". Without LibRaw, or when the decode fails, the preview is shown with the reason and the export is refused. For a RAW+JPEG pair, show the RAW. An older version of the app neither shows nor changes the edit of such a photo. It has been tested with synthetic data only, not with camera files.
- **Merging photos** (workspace Library, right-click menu under Quick edit): "Blend exposures" joins 2 to 7 shots of one scene, "Make panorama" 2 to 12 photos of one row, all of the same size, taken while turning the camera. Each asks once, then writes a new JPEG (`-blend` or `-pano`) to a `Merged` folder beside the photos; sources are only read, no file is overwritten and Ctrl+Z does not remove the result. A panorama has no flat projection, several rows, full circle or lens correction; near or moving things can show double edges, and its size is known only after the photos are aligned (upper limit: the chosen output size). A panorama of RAW files is made from their embedded previews, at the size of those. It has been tested on synthetic pictures only.
- **Export**: Ctrl+E writes the edited photo (JPEG by default, or PNG or TIFF in 8 or 16 bit; 16 bit is real only for a RAW developed from sensor data with sensor values, a crop and quarter turns, else it holds the same 8-bit levels) to the `Export` folder next to the photo and never overwrites a file. An export keeps title, caption, creator, copyright and usage terms, as XMP inside the new file: each from the photo's `.xmp`, else from the XMP inside a JPEG, and creator and copyright else from the camera data (Artist, Copyright). City and country are left out, and so is GPS unless "Keep location (GPS)" is ticked in the export options: it writes latitude, longitude and altitude, from the `.xmp` first, else from a JPEG or TIFF-based photo (a position that cannot be read refuses the export). The switch is off by default, is saved in a preset only, and is never remembered in the last options across starts. When the `.xmp` cannot be read, the export is refused; an export asked for while the photo's information is being saved waits for it. The options (format, quality, size, watermark, presets) can be chosen in a dialog first: "Export with options…" in the Export submenu, or "Export options…" in the workspace's left panel and Versions panel; the submenu also switches a set up watermark on and off. A watermark (text or a picture) is drawn on exports only. The last options and named presets are kept in `export.json`.
- **Save CPU and RAM** (off by default, a switch in the Tools menu, both layouts): only the photos around the current one are preloaded (at most 8 ahead, up to 16 while a key is held, and 2 behind) with two decodes at once, and the preview cache is held to 1 GiB, instead of loading a folder that fits the budget whole. The cost: a far jump decodes its photo then, and going back further than the cache holds reads the disk cache or decodes again. Browsing every photo still decodes each one.

### Models for the AI tools

The release holds the AI runtime, not the models. The app never downloads a model by itself: it asks, naming the model, its size and its licence. The files come from the release [`ai-models-v1`](https://github.com/ConanKLOP2/PhotoReview-rs/releases/tag/ai-models-v1) of this project. Without a connection use "Install from file" and pick the file. Either way the app accepts it only when its SHA-256 is the one listed in [`assets/ai/models.json`](assets/ai/models.json).

| Tool | File | Size | Licence |
|---|---|---|---|
| Select subject | `birefnet-lite-1024.onnx` | 224 MB | MIT |
| Select sky | `detr-panoptic.onnx` | 172 MB | Apache-2.0 |
| Remove object | `lama.onnx` | 208 MB | Apache-2.0 |
| AI noise reduction | `rawnind-linear.onnx` | 31 MB | CC BY 4.0 |

The sources of the files are in [third-party notices](THIRD-PARTY-NOTICES.md); part of the data these models learned from is for non-commercial use ([ADR](docs/adr/ADR-D-2026-12-26-local-ai.md)). They are kept in `%LOCALAPPDATA%\PhotoReviewRs\ai-models`; the "AI models" panel lists and removes them. You need Windows 10 1903 or newer, the Microsoft Visual C++ 2015-2022 x64 runtime, and free memory: "Select subject" needs about 5 GB. Noise reduction uses the graphics card (a 24 MP RAW took 17 s on an RTX 2080 laptop card and about 120 MB of disk); the other tools run on the processor, in some seconds. Keep `edit-blobs` and `edit-locals` in any backup of your settings.

## Screens, output, video and people (Rust only)

Many of these commands are in the submenu "More tools" at the end of the right-click menu; others are workspace panels or export and merge entries. None of this was tried on real hardware (second monitor, printer, card reader, HDR or wide-gamut screen, camera clips, the face and upscale models); see the [owner checks](docs/RELEASING.md#owner-checks-of-the-second-screen-output-video-and-colour-round).

- **Second screen**: a second window with the current photo, a locked photo, both side by side, or a grid. F12 opens and closes it, Shift+F12 changes the mode, Ctrl+F12 locks a photo.
- **Stacks** (workspace): group photos, also from bursts; a command acts on the shown photo only. Ctrl+G, Ctrl+Shift+G, Shift+G, Shift+S.
- **Slideshow** of the shown or selected photos; Space pauses, Esc stops.
- **Print, photo book, web gallery**: print photos, contact sheets and picture packages to a printer or a PDF, make a PDF book, or write a static web page into a new folder. Nothing is uploaded and no file is overwritten.
- **Import** copies a card or folder into dated folders; the source is only read. **Follow** shows new photos of the open folder as they arrive (videos are not followed).
- **Backup of the app data**: write it to a folder and merge it on another PC (not a live sync).
- **Videos** (off by default, "Show videos"): listed with the photos and played with the codecs of Windows.
- **Places** (workspace Library): where photos were taken, groups and a filter; a button opens OpenStreetMap and so sends the coordinates.
- **People** (workspace Library; off until you agree): finds and names faces on this PC only; the data can be deleted.
- **Colour** (workspace Develop): soft proof with an ICC profile, monitor colour management (off by default), calibration sliders, and experimental camera profiles (`.dcp`) for RAW developed from sensor data.
- **Export and merge**: a RAW as linear 16-bit DNG, a JPEG HDR (gain map), a RAW bracket merged to an HDR DNG, and 2x or 4x enlargement. The enlargement model is not published: it has to be [made and installed from file](tools/models/README.md).

This product includes Gain Map technology under license by Adobe.

## Survey view (Rust only)

Two to four photos side by side. A shortcut or action you bound to one of these keys keeps its own meaning.

| Key | Effect |
|---|---|
| `S` | mark or unmark the photo for the survey (at most four) |
| `N` | open the survey (the marked photos, else this one and the next ones), or close it |
| Left, Right, click | select a photo |
| Backspace | take the selected photo out of the survey (no file changes) |
| Esc | close the survey |
| Rating keys (with rating on) | rate the selected photo; with Shift, then select the next one |

The file actions work on the selected photo. Details: [the ADR](docs/adr/ADR-D-2026-12-22-lightroom-features.md).

## Workspace layout (Rust only)

The last button of the toolbar switches between the Classic layout (the default, unchanged) and a dark workspace: panels at both sides, a filmstrip, and the modules Library and Develop. The choice is kept. Keys, only in the workspace and only where you did not change the binding:

| Key | Effect |
|---|---|
| `G`, `E`, `D` | grid, one photo, Develop |
| Tab | side panels on or off |
| Enter, double click | open the photo from the grid |
| Page Up, Page Down | scroll the grid |
| `\` | filter bar of the grid |
| `R` in Develop | crop with the mouse; `R` or Enter keeps it, Esc takes it back |
| `Q` in Develop | open or close the spot tool |
| `Ctrl+U` | Auto: the photo in Develop, or the selected photos |
| Ctrl+Z, Ctrl+Y in Develop | undo, redo an edit of the photo, never a file action |
| Ctrl+click, Shift+click, Ctrl+A | select several photos in the grid or the filmstrip; Esc clears the selection |
| Ctrl+Shift+V | paste the copied edit on the selected photos |

The right column of Develop has a pinned row of tool buttons (Crop, Spot, Remove, Masks, Neutral, Noise). Sections stay closed or open as you left them (the rarely used ones start closed), Ctrl+click on a header keeps only that one open, the columns scroll smoothly and long jobs show a progress bar.

**Saved filters and collections** (workspace): save the current filter under a name; run it over this folder, chosen library folders or the whole library (a smart collection); conditions include part of the title, caption or creator; "Open all" shows a collection from all its folders as one list, where rename, move, copy, delete and undo work.

**Library folders** (workspace Library, left panel): the folders you add are indexed when you press Update. Moves, renames, undo, ratings, flags, labels and keywords done in the app are written into that index without another update; a folder whose index may not list its files says so in the panel. Files added or changed outside the app show up only after Update. An Update also deletes the index of a folder that is gone (only when the whole library folder could be read) and of folders that are in no library folder.

**What the library index keeps on this PC**: for each indexed photo its file name, size and time (and those of its `.xmp` sidecar), camera, lens, ISO, capture date, rating, flag, label, keywords, title, caption and creator, with the full path of its folder; no GPS position and no picture. It is plain text in `%LOCALAPPDATA%\PhotoReviewRs\library-index`, and the list of library folders is in `library.json` next to it. "Remove" on a folder in the Library folders panel deletes the indexes of that folder and the ones below it, except those another library folder holds; no photo is touched. To delete everything, close the app and delete the `library-index` folder and `library.json`. Saved filters (`searches.json`) and collections (`collections.json`) name folders and files too and are kept until you delete them.

**Several photos.** With two or more photos selected, delete, move, copy, configured actions, rating, flag, label, export, `B` or a collection, paste and presets act on all of them. The app asks once and names the number of photos; it never deletes permanently in a batch and never overwrites a file. Esc stops after the current file. One Ctrl+Z takes back the whole batch while the app is open, except a copy and an export. Rename and the external editor are refused with a selection. The survey mark is only on the key `S`.

Develop has the values of the quick edit as sliders (double click on a slider resets it; double click on its value text types the exact value; the Colour mix, Grading, Sharpness, Effects and Lens panels have "Reset section"), a tone curve drawn with the mouse for all colours or one channel (click adds a point, drag moves it, right click or the button deletes it; up to 16 points; the arrow keys do not walk it), turn and straighten with a grid, a "Perspective" panel (vertical and horizontal angle, aspect, scale and two offsets, with the same grid while a slider is held; presets and copy/paste do not carry these values; "Guided upright" shows the photo without its perspective and straighten, and you draw 2 to 4 lines that should be vertical or horizontal (drag an end to move it, Backspace or the Recycle Bin key removes the last line and never touches the photo, rating keys are off): "Done" or Enter writes the vertical and horizontal angle and the straighten angle as one step, Esc leaves the photo as it was, and the lines are kept until another photo is opened), a "Colour mix" panel (tabs Hue, Saturation and Luminance with a slider for each of eight colours; a dot marks a tab with a change), the panels "Sharpness and noise" (sharpening with radius and threshold, noise reduction of brightness and colour) and "Effects" (vignette with midpoint and softness, film grain with amount, size and roughness), a "Colour grading" panel (tabs Shadows, Midtones, Highlights and Global with hue, saturation and luminance, and blending and balance for all of them; the arrow keys do not walk these sliders or those of the grain and the perspective), a History panel (click a step to go back to it), Before/After (the unedited photo in the same frame: crop, turn, straighten and perspective stay) and presets. These values work on the whole photo; masks and the brush change parts of it. An older version of the app ignores them, on screen and in exports, and does not lose them. Sharpening and noise reduction are best judged at 100 %; while a slider is dragged at 100 % a JPEG shows its preview, so the photo looks softer until the mouse is released. Thumbnails show stored edits, without sharpening and noise reduction. Details: [the ADR](docs/adr/ADR-D-2026-12-24-workspace-panels.md).

**Lens profile of a DNG** (workspace Develop, "Lens corrections"; off by default, per photo): for a DNG developed from sensor data that carries a profile, a switch corrects distortion and dark corners with it. A profile with parts the app does not support is refused with the reason. Tested on self-made files only.

**Correction from the lens database** (workspace Develop, "Lens corrections"; off by default, per photo): the switch "Correct with the lens database" corrects the picture by the profile of its lens, looked up by camera, lens name and focal length in the bundled Lensfun data; the panel names the lens or says why there is none. A camera may already have corrected its JPEG or the preview of a RAW, and the panel says so where the photo is not developed from sensor data. This switch and the lens profile of a DNG exclude each other: switching one on switches the other off. An export of a photo that asks for the correction but has no profile (for example after "Paste lens correction") is refused. The data is by the Lensfun project under CC BY-SA 3.0 and lies in the `Lensfun` folder beside the program (see [third-party notices](THIRD-PARTY-NOTICES.md)).

**Settings for other programs** (menu "Quick edit"; off by default): "Save settings to XMP" writes the exposure (with that of a sensor development), tone, presence, colour mix, colour grading, calibration, sharpening, noise reduction, vignette, grain and tone curves of the current RAW into its `.xmp`, so that a program such as Lightroom Classic starts from a similar, not equal, look. The app names what is left out and asks first. It never touches settings another program wrote there. "Remove saved settings" takes them out again; Ctrl+Z outside Develop undoes either.

This product includes DNG technology under license by Adobe.

## Shared assets

Language catalogs and test fixtures come from the C# repo:

```powershell
./tools/sync-from-csharp.ps1 -CSharpRepo ..\PhotoReview -Commit origin/master
./tools/sync-from-csharp.ps1 -Check
```
