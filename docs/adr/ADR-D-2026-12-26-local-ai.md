# ADR-D-2026-12-26: local AI tools

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed, rows P-556..P-563).

Rust-only: C# has no Develop. Workspace layout only; Classic does not change.

## What the tools are

| Tool | Where | Result |
|---|---|---|
| Select subject, Select sky | Masks panel | a picture mask, one undo step |
| Remove object | Remove panel (paint over the object) | a patch, one undo step each, at most 16 per photo |
| AI noise reduction of RAW photos | RAW panel | a denoised picture with a strength (default 85, never turned on by itself); one step also turns on "Develop from sensor data" |

Everything runs on the PC. No picture leaves it. A job only reads: whatever fails, no edit is changed. One job at a time,
with progress and Cancel; exports and merges and AI jobs exclude each other.

## A separate worker process

The models run in `PhotoReviewAi.exe` with ONNX Runtime and DirectML, not in the app:

- A model or a graphics driver can crash the process (seen in the trials: DETR on a graphics card ended in an access
  violation) or run out of memory. The app survives and says so.
- The memory of a model is returned when the process ends: 60 s after the last job, at once with "Save CPU and RAM", on
  window close, and before an export or merge.
- The process is born inside a kill-on-close job object, inherits three pipe handles only, gets a minimal environment with
  `ORT_DISABLE_TELEMETRY=1`, runs below normal priority without a window, and every wait on it is bounded. It opens a
  model only after its SHA-256 matches, and writes no picture data.
- Export enlarge (2x or 4x) also tries the graphics card and redoes the whole picture on the processor if that fails
  (measured 2026-12-28, one 320 pixel tile: 0.054 s on an RTX 2080, 1.25 s on the processor); it never writes
  `ai-state.json` and remembers a lost card only until the program ends.
- Tried again on 2026-12-29, also with DirectML graph fusion off and with a stored optimised graph: no reliable run for
  subject, sky or removal (P-627). Enlarging a 6000x4000 picture 2x took 67 s on the RTX 2080.
- Of the other tools, only noise reduction uses the graphics card; the other models are refused by it or crash on it. A lost device or
  timeout on the card is first asked again in a fresh worker. If the card still fails (lost device, crash, timeout,
  unusable answer), the job is run once on the processor and the card with its driver is noted in `ai-state.json` until
  the driver changes.
- Needs Windows 10 1903 or newer and the Microsoft Visual C++ 2015-2022 x64 runtime, which does not ship with the app
  ([release notes](../RELEASING.md#ai-tools)).

## Models

Listed in [`assets/ai/models.json`](../../assets/ai/models.json) and compiled into the app. Licences are the upstream
statements, read at the sources on 2026-12-27; for RawNIND the authors' README states "dual licensed GPL3 + CC-BY-4.0".

| Model | Task | File, size | Licence of the weights | Training data (open question) |
|---|---|---|---|---|
| BiRefNet (lite) | select subject | `birefnet-lite-1024.onnx`, 224 MB | MIT | DIS5K and other sets, partly for non-commercial use only |
| DETR ResNet-50 panoptic | select sky | `detr-panoptic.onnx`, 172 MB | Apache-2.0 | COCO images, no guarantee of rights |
| LaMa | remove object | `lama.onnx`, 208 MB | Apache-2.0 | Places2, terms for non-commercial use only |
| RawNIND (linear) | noise reduction of RAW | `rawnind-linear.onnx`, 31 MB | CC BY 4.0 | the RawNIND data is CC BY-SA |

Whether the terms of the training data bind the weights has no conclusion. Legal advice is needed before the app is sold.
The authors to credit are in [the third-party notices](../../THIRD-PARTY-NOTICES.md).

## Download on demand and checks of files

- No model ships with the app and none is fetched without the user's click in a question that names the model, the host,
  the size, the licence, the credit and the expected wait.
- The four files are published unchanged in the pre-release `ai-models-v1` of this repository (approved by the owner,
  2026-12-27), with their licence texts in `MODEL-NOTICES.txt`. It stays a pre-release: the update check asks for the
  latest full release and must never take the models for a version of the app. A changed model gets a new tag; files of
  a published tag are never replaced. **Install from file** works without a connection.
- Downloads are HTTPS only, from GitHub hosts only, without cookies, with a size limit and a free-space check, and can
  resume. The SHA-256 is checked before the file gets its final name, on "Install from file", and again by the worker
  before it opens the file.
- Files live in `ai-models` under the app's data folder; the AI models panel lists and removes them (with their optimized
  copies). Edits already made keep working without the model.

## Where results are stored

- Masks, patches and denoised pictures are content-named files of `edit-blobs` beside `edits.json`, written through a
  temporary file and checked against their name on every read. A backup of the settings must include `edit-blobs` with
  `edit-locals`.
- Masks and removals are in the local adjustments (content version 6, see
  [local adjustments](ADR-D-2026-12-26-local-adjustments.md)); noise reduction is `develop.ai_noise` with `process` 7.
  An older build reports such a photo as unreadable instead of drawing it without them.
- A file that nothing names is removed 30 days after it was written, at most 200 per run.
- Stored pixels belong to one photo. A denoised picture carries a mark of the sensor data it was made from and is mixed
  into no other. A patch records the fingerprint of its file and the noise reduction it was made with; the patch of another
  picture is kept but neither drawn nor exported until "Make again".
- A missing or damaged file is never replaced by an empty one: the screen says why and the export is refused.
- Presets, paste, batches and XMP carry none of this. Viewing and exporting stored results need no model and no graphics
  card.

## Memory and time measured

One laptop with a 6-core processor and an RTX 2080 Max-Q; other machines will differ.

| Tool | Time | Peak memory of the worker |
|---|---|---|
| Select subject | 8 to 13 s on the processor (13 s on screen) | about 5.1 GB at the upper end; the app asks for this and a margin first |
| Select sky | 3 to 7 s on the processor | about 2.2 GB, more for wide photos |
| Remove object | 4 to 6 s per window of the picture, plus 10 to 26 s to load the model the first time (an optimized copy is kept); 14 s on screen for one object | 0.7 to 0.9 GB |
| Noise reduction, 24 MP CR3 | 17 s on the graphics card, 118 MB stored; about a minute on the processor (computed from the tile time, not run) | about 0.5 GB |

Masks were judged by eye on CC0 photos, without hand-drawn truth: subject right to the hair on 18 of 20; sky right on 16
of 20, partly right on 3 and wrong on 1, and nothing marked on 8 photos without sky. Noise reduction was compared with the
app's own sliders on five pictures with made-up noise: +0.2 dB on light noise, +1.1 dB on middle noise, +4.9 dB on heavy
noise.

With logging on, each noise reduction and each subject or sky mask writes an `AI timing` line with the duration of its
stages (numbers, model id, device and picture size only; no path or file name).

## Limits

- Select subject needs about 5 GB of free memory. The check cannot cover every case.
- Removal is soft on large areas (over about a third of the model's window), refuses more than 40 % of the picture, and is
  not the tool for small blemishes (that is the spot tool).
- A removal is tied to the file fingerprint. Only for JPEG does the fingerprint skip the metadata. For every other format
  (TIFF-based RAW and TIFF, HEIC, PNG, CR3 and the rest) a program that rewrites only the metadata can change the
  fingerprint, and the removal then needs "Make again".
- Noise reduction is useful on strong noise only; it softens the finest detail. RAW only, and only while "Develop from
  sensor data" is on. There is no "try on this area". Fuji X-Trans gained least.
- A removal of a RAW developed from reduced sensor data ("Save CPU and RAM", low memory) is refused with a message.
- Nothing was judged by the owner; the screens seen are listed in the pull requests. 125 % to 200 % scaling, Vietnamese in
  small windows and a real download were not seen.

## Rejected or not built

- **MI-GAN** (removal): light and fast, but it invented objects on at least 6 of 14 photos.
- **NAFNet** (noise reduction of JPEG): its authors give no separate licence for the weights; the first version is RAW
  only, and it is also the heavier model on the processor.
- **SAM family** (click to select): needs a prompt, and its training data is for research only; not tried.
- **MODNet** (people mask): tried for speed only, not built.
- Shipping the model files inside the installer: several hundred MB more for tools many will not use.
- The models inside the app's own process: a crash or an out-of-memory would take the review session with it.
