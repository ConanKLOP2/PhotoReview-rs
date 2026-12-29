# Plan: what is still missing compared with Lightroom

Written 2026-12-29 on `master` b95edbb4. Status: **proposed**; W1 to W5 done, W6 was already the behaviour before this plan (P-636), W7 done (P-637 to P-639), X2 done (P-640 to P-642, not judged on real photos). Sources: the "Not planned" list of
[`LIGHTROOM-PLAN.md`](LIGHTROOM-PLAN.md), the `D-*` rows of [`PARITY.md`](PARITY.md), P-624 to P-626, and
`LeftOut` in `pr-core` `metadata`. The rules for every PR in `LIGHTROOM-PLAN.md` still apply.

Sizes are relative (S: one small PR, M: two to four PRs, L: a plan of its own).

## Wave 1: daily work, no owner decision, testable without hardware

In this order.

| Step | Feature | Size | State |
|---|---|---|---|
| W1 | Export: file name pattern and a chosen target folder | M | Done |
| W2 | Export: keywords and rating in the exported file | S | Done |
| W3 | Export: output sharpening (screen, matte, glossy) | S | Done |
| W4 | Search and filter by title, caption and creator | S to M | Done |
| W5 | Perspective in presets, copy and paste and batches | M | Done |
| W6 | Perspective: crop away the empty corners | S | Already present before the plan |
| W7 | Keyboard steps for perspective, grading and grain; double click resets the curve | S | Done |

## Wave 2: needs one decision or one file from the owner

| Step | Feature | Size | Needed from the owner |
|---|---|---|---|
| X1 | XMP: white balance, perspective, spots, lens settings | M | Sidecars written by Lightroom Classic with those settings (P-624) |
| X2 | Automatic upright from detected lines (own detector, no AGPL code) | L | Done; still wanted: test photos of buildings to judge the thresholds |
| X3 | Select a mask by clicking on the photo | L | Approval of a model, its licence and its download |
| X4 | Write GPS and place names into photos | M | Approval: it changes original files (today positions are only read, P-617) |

## Wave 3: large, decide one at a time

| Step | Feature | Notes |
|---|---|---|
| Y1 | 16-bit editing pipeline | Reverses a "not planned" line. Every develop stage and golden changes. Needs real RAW files and a memory budget first. Recommended only if banding is seen in real work |
| Y2 | HDR view on an HDR screen | Needs an HDR screen to check |
| Y3 | Import from a camera or phone without a drive letter (MTP/PTP) | Needs the devices |
| Y4 | Tethered shooting | Needs a camera; vendor SDK licences |

Not recommended: two-way cloud sync (a service to run and private photos leaving the machine), CMYK and PDF/X printing,
video editing.

## Checks only a person can do

These block calling the existing features "as good as Lightroom" more than any missing feature does.

1. Open exported XMP and DNG files in Lightroom Classic.
2. Compare the camera-matched RAW rendering and the DCP profiles with real RAW files of your camera.
3. Judge the strength of grading, grain, denoise and range tolerance on real photos.
4. Look at the HDR JPEG on an HDR screen.
5. Look at every panel, tool and dialog at 100, 150 and 200 % in English and Vietnamese.

## Speed and memory left open

P-524 (scaler on several threads; pixels would differ from the C# app) and P-526 (medium preview for portrait RAW,
after real RAW files are available). Measured on 2026-12-29: TurboJPEG decodes 24 MP JPEGs about three times slower
than WIC here, so WIC stays the default.
