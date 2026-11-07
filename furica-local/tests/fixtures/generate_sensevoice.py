"""Test-only graphs and an independent feature reference.

Run with onnx==1.17.0, numpy==2.0.2, kaldi-native-fbank==1.21.1.
The tiny graph is not SenseVoice. Real model tests run separately.
"""
from pathlib import Path
import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper
import kaldi_native_fbank as knf

ROOT = Path(__file__).resolve().parent
TOKENS = ["<unk>", "<|zh|>", "<|NEUTRAL|>", "<|Speech|>",
          "<|withitn|>", "你", "好", "▁"]
(ROOT / "sensevoice-tokens.txt").write_text(
    "".join(f"{token} {i}\n" for i, token in enumerate(TOKENS)), encoding="utf-8"
)
logits = np.full((1, 6, len(TOKENS)), -10.0, dtype=np.float32)
for i, token in enumerate([1, 2, 3, 4, 5, 6]):
    logits[0, i, token] = 10.0
inputs = [
    helper.make_tensor_value_info("x", TensorProto.FLOAT, ["N", "T", 560]),
    *[helper.make_tensor_value_info(name, TensorProto.INT32, ["N"])
      for name in ("x_length", "language", "text_norm")],
]
outputs = [helper.make_tensor_value_info("logits", TensorProto.FLOAT, ["N", "T", 8])]
graph = helper.make_graph(
    [
        helper.make_node("Squeeze", ["x_length", "axis0"], ["length"]),
        helper.make_node("Cast", ["length"], ["length64"], to=TensorProto.INT64),
        helper.make_node("Add", ["length64", "four"], ["count"]),
        helper.make_node("Range", ["zero", "count", "one"], ["indices"]),
        helper.make_node("Gather", ["constant", "indices"], ["rows"], axis=0),
        helper.make_node("Unsqueeze", ["rows", "axis0"], ["logits"]),
    ],
    "test-only-sensevoice", inputs, outputs,
    [
        numpy_helper.from_array(logits[0], name="constant"),
        numpy_helper.from_array(np.array([0], dtype=np.int64), name="axis0"),
        *[numpy_helper.from_array(np.array(value, dtype=np.int64), name=name)
          for name, value in [("zero", 0), ("one", 1), ("four", 4)]],
    ],
)
model = helper.make_model(graph, opset_imports=[helper.make_opsetid("", 13)])
metadata = {
    "model_type": "sense_voice_ctc", "lfr_window_size": "7",
    "lfr_window_shift": "6", "normalize_samples": "0",
    "lang_auto": "0", "with_itn": "14", "vocab_size": "8",
    "neg_mean": ",".join(["0"] * 560), "inv_stddev": ",".join(["1"] * 560),
}
helper.set_model_props(model, metadata)
onnx.checker.check_model(model)
onnx.save(model, ROOT / "sensevoice-ctc.onnx")

opts = knf.FbankOptions()
opts.frame_opts.dither = 0
opts.frame_opts.window_type = "hamming"
opts.frame_opts.snip_edges = True
opts.mel_opts.num_bins = 80
opts.mel_opts.high_freq = 0
fbank = knf.OnlineFbank(opts)
pcm = [((n * 73 + (n % 97) * 111) % 60001 - 30000) for n in range(3200)]
fbank.accept_waveform(16000, pcm)
fbank.input_finished()
frames = np.stack([fbank.get_frame(i) for i in range(fbank.num_frames_ready)])
np.savetxt(ROOT / "sensevoice-fbank.txt", frames.reshape(-1), fmt="%.9g")
print("Generated", frames.shape, "native FBank values and a test-only graph")
