# Third-Party Software Notices and Information

This project incorporates components from the open source software projects listed below.

## Compact ICC Profiles — Adobe-compatible RGB profile

- **Project URL:** https://github.com/saucecontrol/Compact-ICC-Profiles
- **File:** `crates/pr-imaging-raw/assets/AdobeCompat-v2.icc` (374 bytes; SHA-256 `60FB2ADECACF82132DB0B1C09B303316F3BBD9E2823E7BA096D01627D12D57C9`)
- **License:** CC0 1.0 Universal; profile is released to the public domain.
- **Use:** source profile for Adobe RGB tagged embedded RAW JPEG previews, transformed by WIC to sRGB.
- **Profile catalog and license:** https://github.com/saucecontrol/Compact-ICC-Profiles#readme

---

## Little CMS

- **Project URL:** https://www.littlecms.com / https://github.com/mm2/Little-CMS
- **Version:** the sources in the `lcms2-sys` 4.1.0 crate, compiled into the program. The GPL plug-ins (fast_float, threaded) are not used.
- **License:** MIT, Copyright (c) 2023 Marti Maria Saguer
- **Rust bindings:** `lcms2` 6.0.4 and `lcms2-sys` 4.1.0, https://github.com/kornelski/rust-lcms2, MIT, Copyright Kornel Lesiński
- **Use:** ICC profiles for monitor colour management and soft proofing.

### MIT License Text:

```text
Permission is hereby granted, free of charge, to any person obtaining
a copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject
to the following conditions:

The above copyright notice and this permission notice shall be
included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

---

## Lensfun database

- **Project URL:** https://github.com/lensfun/lensfun
- **Files:** `Lensfun/db/` beside the program, `assets/lensfun/db/` in the source (unchanged; the commit is in `SOURCE.md` next to it)
- **License:** Creative Commons Attribution-ShareAlike 3.0 Unported, https://creativecommons.org/licenses/by-sa/3.0/ (text: `COPYING.CC_BY-SA_3.0` in the same folder)
- **Attribution:** lens correction data by the Lensfun project and its contributors.
- **Use:** automatic lens correction, read by the app's own code. No code of the Lensfun library or programs is used.

---

## ONNX Runtime

- **Project URL:** https://github.com/microsoft/onnxruntime
- **Version:** 1.24.4, DirectML build (NuGet package `Microsoft.ML.OnnxRuntime.DirectML`), shipped unmodified as `onnxruntime.dll`.
- **License:** MIT, Copyright (c) Microsoft Corporation. The package's texts ship as `onnxruntime-LICENSE.txt` and `onnxruntime-ThirdPartyNotices.txt`.
- **Use:** runs the local AI models inside `PhotoReviewAi.exe`. It needs the Microsoft Visual C++ 2015-2022 x64 runtime, which does not ship with the app.

---

## DirectML

- **Project URL:** https://github.com/microsoft/DirectML
- **Version:** 1.15.4 (NuGet package `Microsoft.AI.DirectML`), shipped unmodified as `DirectML.dll`.
- **License:** Microsoft Software License Terms, Microsoft DirectX Machine Learning (DirectML): redistributed only as part of this application, not on its own. The package's texts ship as `DirectML-LICENSE.txt`, `DirectML-LICENSE-CODE.txt` and `DirectML-ThirdPartyNotices.txt`.
- **Use:** graphics card acceleration of the AI models.

---

## AI models (not included)

No model file ships with the app. The app downloads one only after the user agrees, and uses it only when its SHA-256 is the one the app lists (`assets/ai/models.json`). The project publishes unchanged copies of the first four as the release `ai-models-v1`, with the licence texts in its `MODEL-NOTICES.txt`; the two face models are downloaded from the OpenCV Zoo itself, at a fixed commit. The enlarge model has no address: the user makes the file with `tools/models/convert_realesrgan.py` and installs it.

| Model | Used for | Licence | Files measured with come from |
|---|---|---|---|
| BiRefNet (lite) | select subject | MIT | https://github.com/ZhengPeng7/BiRefNet (release `v1`) |
| DETR ResNet-50 panoptic | select sky | Apache-2.0 | https://huggingface.co/Xenova/detr-resnet-50-panoptic (ONNX export) |
| LaMa | remove object | Apache-2.0 | https://huggingface.co/Carve/LaMa-ONNX |
| RawNIND (linear) | AI noise reduction | CC BY 4.0 | https://huggingface.co/contactakashagarwal1/afterclick-rawnind-linear-onnx |
| YuNet (2023mar) | find faces | MIT | https://github.com/opencv/opencv_zoo/tree/f12e12798e8314f7c074a6656816c048dcc95b7a/models/face_detection_yunet |
| SFace (2021dec) | compare faces | Apache-2.0 | https://github.com/opencv/opencv_zoo/tree/f12e12798e8314f7c074a6656816c048dcc95b7a/models/face_recognition_sface |
| Real-ESRGAN (realesr-general-x4v3) | enlarge on export | BSD-3-Clause | https://github.com/xinntao/Real-ESRGAN (release `v0.2.5.0`, converted to ONNX) |

Credit (checked at the sources on 2026-12-27; the face models on 2026-12-28):

- **BiRefNet:** Copyright (c) 2024 ZhengPeng. Peng Zheng, Dehong Gao, Deng-Ping Fan, Li Liu, Jorma Laaksonen, Wanli Ouyang, Nicu Sebe.
- **DETR:** Copyright 2020 - present, Facebook, Inc. Nicolas Carion, Francisco Massa, Gabriel Synnaeve, Nicolas Usunier, Alexander Kirillov, Sergey Zagoruyko. Converted to ONNX by Xenova.
- **LaMa:** Copyright 2021 Samsung Research. Roman Suvorov, Elizaveta Logacheva, Anton Mashikhin, Anastasia Remizova, Arsenii Ashukha, Aleksei Silvestrov, Naejin Kong, Harshith Goka, Kiwoong Park, Victor Lempitsky. Converted to ONNX by Carve.
- **RawNIND:** Benoit Brummer and Christophe De Vleeschouwer, https://github.com/trougnouf/rawnind_jddc. The authors license the weights under GPL-3.0 and CC BY 4.0; used here under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Converted to ONNX by the publisher of the file above.
- **YuNet:** Copyright (c) 2020 Shiqi Yu.
- **SFace:** Yaoyao Zhong; converted to ONNX by Chengrui Wang.
- **Real-ESRGAN:** Copyright (c) 2021, Xintao Wang. Xintao Wang, Liangbin Xie, Chao Dong, Ying Shan. Licence text under "Real-ESRGAN" below.

---

## Real-ESRGAN (model conversion script)

- **Project URL:** https://github.com/xinntao/Real-ESRGAN
- **File:** `tools/models/convert_realesrgan.py` in the source; not part of the release.
- **License:** BSD-3-Clause, Copyright (c) 2021, Xintao Wang
- **Use:** the script's network code follows the project's definition, to convert the weights of `realesr-general-x4v3` to ONNX (the model of the AI models table above). No weights ship with the app.

### BSD License Text:

```text
BSD 3-Clause License

Copyright (c) 2021, Xintao Wang
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

---

## DNG technology

This product includes DNG technology under license by Adobe.

- **License:** "Digital Negative (DNG) Specification patent license", https://helpx.adobe.com/camera-raw/desktop/dng-and-file-formats/digital-negative.html
- **Use:** reading the lens profile inside DNG files (`crates/pr-imaging-raw/src/dng_opcodes.rs`) and writing linear DNG files (`crates/pr-platform-win/src/wic/export_dng.rs`), written from the published specification; no Adobe code is used.

---

## libjpeg-turbo

- **Project URL:** https://libjpeg-turbo.org / https://github.com/libjpeg-turbo/libjpeg-turbo
- **Version:** 3.0.0
- **License:** BSD-3-Clause / IJG License / zlib License

### License Summary:

libjpeg-turbo is covered by three compatible licenses:

1. **The Modified (3-clause) BSD License**, which covers the TurboJPEG API library and associated test programs, as well as the build system.
2. **The Independent JPEG Group (IJG) License**, which covers the libjpeg API library and associated programs.
3. **The zlib License**, which covers certain extensions and components.

### Modified BSD License Text:

```text
Copyright (C) 2009-2023 D. R. Commander. All Rights Reserved.
Copyright (C) 2015 Viktor Szathmáry. All Rights Reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

- Redistributions of source code must retain the above copyright notice,
  this list of conditions and the following disclaimer.
- Redistributions in binary form must reproduce the above copyright notice,
  this list of conditions and the following disclaimer in the documentation
  and/or other materials provided with the distribution.
- Neither the name of the libjpeg-turbo Project nor the names of its
  contributors may be used to endorse or promote products derived from this
  software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS",
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDERS OR CONTRIBUTORS BE
LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
POSSIBILITY OF SUCH DAMAGE.
```

---

## LibRaw

- **Project URL:** https://www.libraw.org
- **Version:** 0.22.2 (official Windows x64 release), shipped unmodified as `libraw.dll` and loaded dynamically at runtime.
- **License:** GNU Lesser General Public License v2.1 **or** Common Development and Distribution License v1.0 (dual license, at the recipient's choice). Full texts ship as `LibRaw-LICENSE.LGPL` and `LibRaw-LICENSE.CDDL` (sources: `native/libraw/LICENSE.LGPL`, `native/libraw/LICENSE.CDDL`).
- **Source availability:** the official LibRaw 0.22.2 package, including the complete source code and build files, ships next to the binary as `LibRaw-SOURCE.zip` (SHA-256 pinned in `native/libraw.package.sha256`). A compatible modified `libraw.dll` placed beside `PhotoReviewRs.exe` is loaded in place of the bundled one.
- **Use:** full-resolution RAW demosaic (zoom decode) and embedded-thumbnail extraction.
- **Notice file:** `LibRaw-NOTICE.txt` (source: `native/libraw/NOTICE.txt`).

### Copyright notices (from the `COPYRIGHT` file of the LibRaw 0.22.2 package):

```text
Copyright (C) 2008-2025 LibRaw LLC (http://www.libraw.org, info@libraw.org)

LibRaw uses code from dcraw.c -- Dave Coffin's raw photo decoder,
dcraw.c is copyright 1997-2018 by Dave Coffin, dcoffin a cybercom o net.
LibRaw do not use RESTRICTED code from dcraw.c

LibRaw uses DCB demosaic and FBDD denoise licensed under BSD-like 3-clause license
DCB and FBDD are Copyright (C) 2010,  Jacek Gozdz (cuniek@kft.umcs.lublin.pl)

LibRaw uses X3F library to unpack Foveon Files, licensed BSD-style license
Copyright (c) 2010, Roland Karlsson (roland@proxel.se)
All rights reserved.

LibRaw uses pieces of code from Adobe DNG SDK 1.4,
Copyright (c) 2005 Adobe Systems Incorporated, licensed under MIT license
```


## Gain Map (HDR JPEG)

This product includes Gain Map technology under license by Adobe.

- **Format:** Ultra HDR 1.1 (https://developer.android.com/media/platform/hdr-image-format).
- **Reference:** the Multi-Picture Format index is laid out as in libultrahdr (https://github.com/google/libultrahdr, Apache License 2.0 or MIT); no libultrahdr code is included.

Rust packaging review: adapted read-only from C# 7eaee2a2. Cargo dependency licence audit is separate. The TurboJPEG BSD summary above is not a substitute for the complete upstream IJG/zlib texts; P-55 blocks publication until those are reviewed and staged.
