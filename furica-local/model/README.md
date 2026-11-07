# 本地语音模型

此目录同时存放 VAD 和 ASR 模型。SenseVoice 权重已下载到本机，因体积较大被 Git 忽略；词表和来源清单随代码维护。库在运行时不自动下载模型。

| 文件 | 字节数 | SHA-256 |
| --- | ---: | --- |
| `silero_vad.onnx` | 2327524 | `1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3` |
| `sensevoice-small.int8.onnx` | 239233841 | `c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51` |
| `sensevoice-tokens.txt` | 315894 | `f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc` |

SenseVoice 使用 sherpa-onnx 的 `2024-07-17` INT8 导出，原始模型为 `iic/SenseVoiceSmall`；此导出通过 QUInt8 动态量化生成。导出格式与 FunASR 原始 ONNX 不可互换。

- [发布包](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2)
- [部署文档](https://k2-fsa.github.io/sherpa/onnx/sense-voice/pretrained.html)
- [官方导出源码](https://github.com/k2-fsa/sherpa-onnx/blob/master/scripts/sense-voice/export-onnx.py)
- [原始模型说明与许可入口](https://huggingface.co/FunAudioLLM/SenseVoiceSmall)
- [发布包许可指引](sensevoice-LICENSE)，这是发布包原文件；模型权重不因本项目代码的 MIT 许可而改变许可。
- [Silero v6.2.1 模型来源](https://github.com/snakers4/silero-vad/blob/v6.2.1/src/silero_vad/data/silero_vad.onnx)

重新下载时，从发布包提取 `model.int8.onnx`、`tokens.txt`，分别重命名为本目录的 `sensevoice-small.int8.onnx`、`sensevoice-tokens.txt`，校验上述 SHA-256。

`tests/fixtures/sensevoice-zh.wav` 和 `sensevoice-en.wav` 来自同一发布包的 `test_wavs/`。它们是实现一致性回归样本，不是准确率测试集；期望转写来自独立的 `kaldi-native-fbank 1.21.1` + Python `onnxruntime 1.19.2`。复现脚本为 `tests/fixtures/sensevoice_reference.py`。

Host 内置的 `silero_vad.onnx` 作为编译资源随本地能力打包；对应许可见 [silero-LICENSE](silero-LICENSE)。
