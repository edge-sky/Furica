# 独立 Silero VAD 触发接口提案

状态：用户已确认本提案并授权实现。独立 crate 已完成，公开接口保持下文定义；测试、模型和发布信息见 [furica-local 使用说明](../furica-local/README.md)。

## 已确认需求

- 基于 Silero VAD 实现本地触发，首版运行环境以 macOS 桌面为主。
- 提供语音开始、结束事件，以及每帧语音概率。
- 暂不接入现有业务模块，只向外提供调用接口。

## 建议交付边界

新增独立 Rust crate：`furica-local`，包名 `furica-local`，调用路径为 `furica_local`。将其加入仓库 workspace，现有 `furica-executor` 不依赖它。这样 ONNX 推理依赖不会进入现有 Executor 的依赖链，编排层可以单独选择该库。

该库负责本地 ONNX 模型加载、PCM16 归一化、连续音频的模型状态维护、语音概率和开始/结束事件生成。外部负责音频采集、AEC、重采样、分帧、PCM 保存及业务响应。

不实现 `input::Vad`，不依赖 `AudioFrame`、`VadActivity` 或 Executor 错误类型。首版只有一种推理实现，不新增通用 VAD trait、提供者工厂、后台任务或事件通道。

## 建议公开接口

以下为已确认签名，实现位于 `furica-local/src/lib.rs`。

```rust
use std::{path::Path, time::Duration};

pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME_SAMPLES: usize = 512;

pub struct SileroVad { /* 私有推理状态和触发状态 */ }

pub struct VadConfig {
    pub speech_threshold: f32,
    pub silence_threshold: f32,
    pub min_speech: Duration,
    pub min_silence: Duration,
}

pub struct VadOutput {
    pub speech_probability: f32,
    pub event: Option<VadEvent>,
}

pub enum VadEvent {
    SpeechStarted { start_sample: u64 },
    SpeechEnded { end_sample: u64 },
}

impl SileroVad {
    pub fn from_file(
        model_path: impl AsRef<Path>,
        config: VadConfig,
    ) -> Result<Self, VadError>;

    pub fn process(&mut self, pcm: &[i16]) -> Result<VadOutput, VadError>;

    pub fn finish(&mut self) -> Result<Option<VadEvent>, VadError>;

    pub fn reset(&mut self);
}
```

`VadConfig` 提供 `Default`。`VadError` 为该 crate 自有错误枚举，区分配置错误、模型加载或契约不匹配、帧长度错误、推理失败、以及推理失败后需要重置的状态错误；保留可追踪的底层错误来源，不向消费者暴露 ONNX tensor 类型。

| 定义 | 必要性 |
| --- | --- |
| `SileroVad` | 单个连续音频流的模型上下文与触发状态；通过 `&mut self` 保证按顺序使用。 |
| `VadConfig` | 控制触发灵敏度和开始/结束确认时长；不加入采样率或设备配置。 |
| `VadOutput` | 同一次推理返回概率及可选事件，避免外部重复执行模型。 |
| `VadEvent` | 表达状态转换；采样点位置支持外部从自己的音频缓冲区提取语音段。 |
| `finish` | 输入停止时显式结束尚未结束的语音段；不依赖未来静音帧。 |
| `reset` | 采集重启、音频不连续或推理失败后清除状态，不重新加载模型。 |

## 输入、输出与触发语义

- 输入固定为 **16 kHz、单声道 PCM16、每次 512 样本（32 ms）**，由外部保证采样率与声道数。切片只包含样本，库无法检查调用方是否把其他采样率误当成 16 kHz。
- 长度不等于 512 时，在推理前报错，不推进时间轴或模型状态。库不缓存残余音频、不补齐输入，也不做重采样。
- PCM16 在库内转换为模型需要的浮点输入；依据选定版本的官方实现维护上下文和循环状态，不能逐帧清空模型状态。
- 每次成功调用都返回该帧的原始模型概率，范围为 `[0, 1]`；不是平滑后的分数。非有限值或越界模型输出视为推理错误。
- 采样点位置以当前输入流起点为 0，单位为 16 kHz 样本，结束位置为排他边界。它们描述音频边界，不是事件回调时刻，也不是系统时钟。
- 待机时，概率连续达到 `speech_threshold`，累计到 `min_speech` 后，仅发出一次 `SpeechStarted`。`start_sample` 回溯至这段连续候选语音的第一帧起点；确认前任意一帧低于阈值都重新累计。
- 已开始时，概率连续低于 `silence_threshold`，累计到 `min_silence` 后，仅发出一次 `SpeechEnded`。`end_sample` 为这段连续静音的第一帧起点；概率达到或超过结束阈值时清除静音累计。
- 开始后，介于两个阈值之间的帧维持当前语音状态。每帧最多一个事件；开始与结束事件按顺序交替。
- `finish` 不执行推理。若正在说话，则返回结束事件：存在尚未确认的尾部静音时，以其起点为结束边界；否则以已成功处理样本的末尾为边界。未确认的候选语音不生成开始或结束事件。成功后重置全部流状态，下一次输入从采样点 0 开始。
- `reset` 直接清除模型上下文、候选计数、语音状态和采样点位置，不生成事件。它表示丢弃旧流；正常结束旧流应先调用 `finish`。
- 模型推理或输出校验失败后，实例进入需要重置的状态；后续 `process`、`finish` 返回状态错误，直至调用 `reset`。避免使用可能已部分推进的模型状态继续处理。
- 库不保存整段 PCM。由于开始事件有确认延迟，外部需要保留至少覆盖开始确认窗口的音频，才能使用回溯的 `start_sample`。额外句首、句尾留白也由外部决定。

## 建议首版默认参数

| 参数 | 建议值 | 说明 |
| --- | --- | --- |
| `speech_threshold` | `0.5` | 开始候选阈值。 |
| `silence_threshold` | `0.35` | 结束候选阈值，形成滞回。 |
| `min_speech` | `64 ms` | 连续 2 帧才触发开始。 |
| `min_silence` | `300 ms` | 按完整帧向上取整，实际连续 10 帧，即 320 ms 后确认结束。 |

以上是本提案的工程初值，不代表 Silero 官方推荐的完整触发策略，也不代表已验证准确率。配置要求两个阈值有限，且 `0 < silence_threshold < speech_threshold < 1`；两个时长大于零，换算样本及累计位置必须检查溢出。

## 推理、模型和发布

- 使用 `ort = 2.0.0-rc.10`（ONNX Runtime 1.22 绑定），在 CPU 上执行；已通过 Rust 1.88.0 的新库测试及真实模型测试。
- `from_file` 和 `process` 是同步阻塞调用。调用方应在自己的工作线程执行；库不创建 Tokio runtime，不声称满足现有 Actor 的非阻塞 `Vad::detect` 契约。
- 模型由调用方提供本地路径，运行期不自动联网下载。首版验证使用官方 Silero v6.2.1 流式 ONNX 模型，来源及 SHA-256 记录于新库使用说明；支持该版本的输入输出契约，不承诺兼容任意名为 Silero 的 ONNX 文件。
- 真实模型验证使用同一固定模型。已验证 macOS ARM64 上的 ONNX Runtime 静态链接，模型大小为 2,327,524 字节；产品运行不依赖 Python。

## 实现与验证范围

1. 创建独立 crate、实现上述接口，并提供读取本地模型和连续 PCM 帧的最小示例。
2. 用受控概率验证触发状态机：短噪声不触发、起点回溯、阈值边界、静音中断、事件交替、结束流及重置。
3. 用固定版本真实 ONNX 模型验证静音输入、连续帧推理、重置后结果可复现及错误模型拒绝；记录命令、模型校验值与实测环境。
4. 执行新 crate 的测试、格式和 lint 检查，并运行现有 Executor 检查，确认 workspace 调整没有引入回归。

真实语音准确率、AEC 后的播放误触发和端到端触发延迟需要后续设备录音评测；单元测试和模型冒烟测试不作为这些效果的证明。

## 依据

- 用户已明确选择 Silero VAD、独立对外接口，以及“开始和结束事件，并附每帧语音概率”。
- [Silero 官方 ONNX 包装及流式状态实现](https://github.com/snakers4/silero-vad/blob/master/src/silero_vad/utils_vad.py)：16 kHz 下 512 样本窗口、PCM 浮点输入、上下文及模型状态维护。
- [Silero 官方项目](https://github.com/snakers4/silero-vad)：本地 ONNX 支持及 MIT 许可。
- [Rust ONNX Runtime 绑定项目](https://github.com/pykeio/ort)：推理依赖候选；版本与原生库发布方式需在实现时验证。
- 现有 `src/input/ports.rs` 定义了业务输入层 VAD 契约；本提案不修改或实现该接口。
