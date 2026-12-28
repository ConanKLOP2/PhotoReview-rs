"""Turns the weights of realesr-general-x4v3 (Real-ESRGAN, BSD-3-Clause) into the ONNX file of the Enlarge option.

Usage: python -I convert_realesrgan.py <realesr-general-x4v3.pth> <out.onnx>

Needs Python, numpy and onnxruntime (only to compare). It downloads nothing and does not run code of the .pth: the
pickle inside may name three harmless types and nothing else. The same input gives the same bytes. An existing file
is not overwritten. Steps and licence: tools/models/README.md.
"""

# The network definition below (build() and reference()) follows realesrgan/archs/srvgg_arch.py of
# https://github.com/xinntao/Real-ESRGAN, under this licence:
#
# BSD 3-Clause License
#
# Copyright (c) 2021, Xintao Wang
# All rights reserved.
#
# Redistribution and use in source and binary forms, with or without
# modification, are permitted provided that the following conditions are met:
#
# 1. Redistributions of source code must retain the above copyright notice, this
#    list of conditions and the following disclaimer.
#
# 2. Redistributions in binary form must reproduce the above copyright notice,
#    this list of conditions and the following disclaimer in the documentation
#    and/or other materials provided with the distribution.
#
# 3. Neither the name of the copyright holder nor the names of its
#    contributors may be used to endorse or promote products derived from
#    this software without specific prior written permission.
#
# THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
# AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
# IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
# DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
# FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
# DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
# SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
# CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
# OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
# OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

import collections
import hashlib
import io
import os
import pickle
import struct
import sys
import zipfile

import numpy as np

SOURCE_SHA256 = "8dc7edb9ac80ccdc30c3a5dca6616509367f05fbc184ad95b731f05bece96292"
SIDE = 320
SCALE = 4


class Weights(pickle.Unpickler):
    """Reads a state dict of float tensors; any other type is refused."""

    def __init__(self, archive):
        self.archive = archive
        self.root = next(n for n in archive.namelist() if n.endswith("data.pkl"))[: -len("data.pkl")]
        super().__init__(io.BytesIO(archive.read(self.root + "data.pkl")))

    def find_class(self, module, name):
        known = {
            ("torch", "FloatStorage"): "float",
            ("torch._utils", "_rebuild_tensor_v2"): self.tensor,
            ("collections", "OrderedDict"): collections.OrderedDict,
        }
        if (module, name) not in known:
            raise pickle.UnpicklingError(f"not allowed: {module}.{name}")
        return known[module, name]

    def persistent_load(self, saved):
        _, kind, key, _, count = saved
        data = np.frombuffer(self.archive.read(f"{self.root}data/{key}"), "<f4")
        if kind != "float" or len(data) != count:
            raise pickle.UnpicklingError("unexpected storage")
        return data

    @staticmethod
    def tensor(storage, offset, size, stride, *_):
        dense = tuple(int(np.prod(size[i + 1 :], dtype=int)) for i in range(len(size)))
        if tuple(stride) != dense:
            raise pickle.UnpicklingError("not a dense tensor")
        return storage[offset : offset + int(np.prod(size, dtype=int))].reshape(size)


def varint(value):
    out = b""
    while value > 127:
        out += bytes([value & 127 | 128])
        value >>= 7
    return out + bytes([value])


def field(number, value):
    """One protobuf field: an int as varint, anything else as bytes."""
    if isinstance(value, int):
        return varint(number << 3) + varint(value)
    value = value.encode() if isinstance(value, str) else value
    return varint(number << 3 | 2) + varint(len(value)) + value


def attribute(name, value):
    if isinstance(value, str):
        return field(5, field(1, name) + field(4, value) + field(20, 3))
    if isinstance(value, int):
        return field(5, field(1, name) + field(3, value) + field(20, 2))
    return field(5, field(1, name) + b"".join(field(8, v) for v in value) + field(20, 7))


def node(kind, inputs, output, **attributes):
    body = b"".join(field(1, i) for i in inputs) + field(2, output) + field(3, output) + field(4, kind)
    return field(1, body + b"".join(attribute(k, v) for k, v in attributes.items()))


def tensor(name, array):
    dims = b"".join(field(1, int(d)) for d in array.shape)
    return field(5, dims + field(2, 1) + field(8, name) + field(9, array.astype("<f4").tobytes()))


def value_info(number, name, shape):
    dims = b"".join(field(1, field(1, d)) for d in shape)
    return field(number, field(1, name) + field(2, field(1, field(1, 1) + field(2, dims))))


def build(weights):
    """SRVGGNetCompact: 3x3 convolutions with PReLU, pixel shuffle, plus the input enlarged by repeating pixels."""
    nodes, constants, last = [], [], "input"
    for layer in range(67):
        name, weight = f"body.{layer}", weights[f"body.{layer}.weight"]
        if weight.ndim == 4:
            constants += [tensor(name + ".weight", weight), tensor(name + ".bias", weights[name + ".bias"])]
            inputs = [last, name + ".weight", name + ".bias"]
            nodes.append(node("Conv", inputs, name, kernel_shape=[3, 3], pads=[1, 1, 1, 1], strides=[1, 1]))
        else:
            constants.append(tensor(name + ".slope", weight.reshape(-1, 1, 1)))
            nodes.append(node("PRelu", [last, name + ".slope"], name))
        last = name
    nodes.append(node("DepthToSpace", [last], "detail", blocksize=SCALE, mode="CRD"))
    constants.append(tensor("scales", np.array([1, 1, SCALE, SCALE])))
    resize = dict(mode="nearest", coordinate_transformation_mode="asymmetric", nearest_mode="floor")
    nodes.append(node("Resize", ["input", "", "scales"], "base", **resize))
    nodes.append(node("Add", ["detail", "base"], "output"))
    graph = b"".join(nodes) + field(2, "realesr-general-x4v3") + b"".join(constants)
    graph += value_info(11, "input", [1, 3, SIDE, SIDE]) + value_info(12, "output", [1, 3, SIDE * SCALE, SIDE * SCALE])
    return field(1, 8) + field(2, "PhotoReviewRs") + field(7, graph) + field(8, field(1, "") + field(2, 17))


def reference(weights, picture):
    """The same network in numpy, straight from its definition, for a small picture (channels, height, width)."""
    x = picture.astype(np.float64)
    for layer in range(67):
        weight = weights[f"body.{layer}.weight"].astype(np.float64)
        if weight.ndim == 4:
            padded = np.pad(x, ((0, 0), (1, 1), (1, 1)))
            windows = np.lib.stride_tricks.sliding_window_view(padded, (3, 3), axis=(1, 2))
            x = np.einsum("chwij,ocij->ohw", windows, weight, optimize=True)
            x += weights[f"body.{layer}.bias"].reshape(-1, 1, 1)
        else:
            x = np.where(x < 0, x * weight.reshape(-1, 1, 1), x)
    channels, height, width = x.shape
    x = x.reshape(3, SCALE, SCALE, height, width).transpose(0, 3, 1, 4, 2).reshape(3, height * SCALE, width * SCALE)
    return x + picture.repeat(SCALE, 1).repeat(SCALE, 2)


def main():
    if sys.argv[1:] in (["-h"], ["--help"]):
        print(__doc__)
        return
    if len(sys.argv) != 3 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    source, target = sys.argv[1:]
    if os.path.exists(target):
        sys.exit(f"{target} exists; it is not overwritten")
    data = open(source, "rb").read()
    if hashlib.sha256(data).hexdigest() != SOURCE_SHA256:
        sys.exit("This is not the realesr-general-x4v3.pth of release v0.2.5.0.")
    state = Weights(zipfile.ZipFile(io.BytesIO(data))).load()
    weights = state.get("params", state)
    model = build(weights)

    import onnxruntime

    session = onnxruntime.InferenceSession(model, providers=["CPUExecutionProvider"])
    ramp = np.linspace(0, 1, SIDE, dtype=np.float32)
    smooth = np.stack([np.tile(ramp, (SIDE, 1)), np.tile(ramp[:, None], (1, SIDE)), np.outer(ramp, ramp)])
    worst = 0.0
    for picture in (np.random.default_rng(1).random((3, SIDE, SIDE), np.float32), smooth.astype(np.float32)):
        got = session.run(None, {"input": picture[None]})[0][0]
        worst = max(worst, float(np.abs(got - reference(weights, picture)).max()))
    if worst > 1e-3:
        sys.exit(f"The model differs from its definition by {worst}.")
    with open(target, "xb") as file:
        file.write(model)
    print(f"bytes {len(model)}\nsha256 {hashlib.sha256(model).hexdigest()}\nlargest difference {worst:.2e}")


if __name__ == "__main__":
    main()
