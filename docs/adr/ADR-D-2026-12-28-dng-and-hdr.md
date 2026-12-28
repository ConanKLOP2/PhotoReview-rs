# DNG export, HDR JPEG and HDR merge

Status: Proposed, acted on (2026-12-28, choices not confirmed by the owner). Rows P-613, P-614.

## Decision

- A RAW exports as a **linear DNG**: the demosaiced sensor data as 3 x 16-bit integers, uncompressed, with a JPEG preview. Exposure and white balance of the sensor development are values of the file, quarter turns its orientation, a crop its default crop (unless the picture is also straightened or corrected for perspective). The rest of the edit is only in the preview and the app says so. A camera profile is not in the samples.
- An **HDR JPEG** is the normal JPEG export plus a gain map (Ultra HDR 1.1 layout, not ISO 21496-1). The gain comes from the linear sensor data and follows only the geometry of the look; it is cleared under the watermark. A photo with nothing above white is written as the normal JPEG.
- An **HDR merge** adds the linear frames of a RAW bracket and writes a linear DNG whose `BaselineExposure` carries the range above the reference frame.
- The app itself has no HDR view.

## Consequences

The DNG is not the original mosaic. Floating-point DNG was not used because reading it back was not proven. Nothing was opened in Lightroom Classic, darktable or RawTherapee, and no HDR screen showed a result. A person has to read the Adobe Gain Map licence before the app is sold.

This product includes DNG technology and Gain Map technology under license by Adobe.
