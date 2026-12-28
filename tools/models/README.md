# Model conversion

Scripts that make model files the authors do not publish. They are run by hand; neither CI nor the app runs them, and
they download nothing. No model file is committed.

## realesr-general-x4v3 (enlarge 2x/4x on export)

Real-ESRGAN publishes this model only as PyTorch weights; the app needs ONNX.

### Steps

1. Download `realesr-general-x4v3.pth` (4,885,111 bytes, SHA-256
   `8dc7edb9ac80ccdc30c3a5dca6616509367f05fbc184ad95b731f05bece96292`) from release `v0.2.5.0` of
   <https://github.com/xinntao/Real-ESRGAN> into a folder outside the repository.
2. Have Python with `numpy` and `onnxruntime`. PyTorch and the `onnx` package are not needed.
3. Run `python -I tools/models/convert_realesrgan.py <folder>/realesr-general-x4v3.pth <folder>/realesr-general-x4v3.onnx`.
4. The script refuses any other source file, writes the ONNX graph itself, compares ONNX Runtime with the network
   computed in numpy on a random and on a smooth picture (largest difference allowed 1e-3) and prints the size and
   SHA-256 of the new file. It does not overwrite a file.

The result has one input `input` (1x3x320x320, RGB from 0 to 1) and one output `output` of 1x3x1280x1280, opset 17.
The same input gives the same bytes. Measured with the published weights (2026-12-28):

- 4,862,382 bytes
- SHA-256 `5f0e8d4d154cba9ae431d845cb4291930329549b46d1c280f9b39b4a717b8503`
- largest difference 1e-5

### In the app

`assets/ai/models.json` lists this file as `realesr-general-x4v3` (feature `upscale`) without an address: the app does
not download it, the user installs the file made above. An address (in a new pre-release) may be added only after the
owner agreed to publish the file.

### Licence and credit

The repository is BSD-3-Clause, Copyright (c) 2021 Xintao Wang; the full text is in the header of
`convert_realesrgan.py`, whose network definition follows the repository's. Credit: Real-ESRGAN, Xintao Wang, Liangbin
Xie, Chao Dong, Ying Shan.

### Open question: training data

The authors train their models on the DIV2K, Flickr2K and OutdoorSceneTraining data sets. Some of these are offered for
academic research only (DIV2K says so), while the authors publish code and weights under BSD-3-Clause and state no
separate terms for the weights. Whether the data terms limit the weights is not settled; the owner decides before the
file is published.
