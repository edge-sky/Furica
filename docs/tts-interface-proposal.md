# TTS 接口与收集契约

状态：2026-10-20 更新。TTS 适配器只返回音频流，Executor 的独立 `tts::synthesize` 方法负责完整收集。语音编排改为主模型显式调用 `speak`，后台排队合成和播放；普通正文与最终回复均不自动触发 TTS。STT 仍为完整语句输入、最终文本输出。

## 接口

定义位于 `furica-executor/src/tts/ports.rs`：

```rust
#[derive(Clone, Debug)]
pub struct SynthesizedAudio {
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

pub type TtsStream =
    Pin<Box<dyn Stream<Item = Result<SynthesizedAudio>> + Send + 'static>>;

#[async_trait]
pub trait Tts: Send + Sync {
    async fn synthesize_stream(
        &self,
        text: String,
        cancel: CancellationToken,
    ) -> Result<TtsStream>;
}
```

复用已有 PCM 对象，未增加供应商事件、通用模型请求或模式枚举。模型、凭证、音色、服务格式与消息解析属于 `furica-adapters`；Executor 只接收标准音频流。

## 输出与资源约定

| 情况 | 约定 |
| --- | --- |
| 输入 | 一次传入完整文本，本次不提供文本增量输入 |
| 音频 | 单声道 PCM16，采样率与链路配置一致；适配器请求服务原生目标采样率，构造时拒绝不支持的采样率 |
| 交付 | 按实际可用音频交付，不在适配器内收集整段；不要求固定块长 |
| 正常结束 | 服务正常完成后返回 `None`，至少有一个非空音频块 |
| 错误 | 打开请求失败使用外层 `Result`，中途失败使用流项 `Err`；首个错误后流结束 |
| 协议完成 | 有完成标志的服务必须确认完成；异常 EOF、未完成的半个 PCM 样本及无音频成功响应均失败 |
| 取消 | 同一令牌覆盖打开和消费；取消等待或释放 future/流时释放本地所持请求，无适配器后台生产任务 |
| 缓冲 | 网络消息解析及音频块有界；累计音频限制由消费者执行 |
| 截止时间 | 独立调用者管理打开与整个消费过程的截止时间；播报队列对每次合成独立应用 `inference_timeout` |

## Executor 当前收集行为

`furica-executor/src/tts/application.rs` 的 `synthesize` 调用 `synthesize_stream` 并在 Executor 内收集；`orchestration/application/cascade/speech.rs` 根据模型显式请求和播放进度安排调用。收集过程：

1. 按顺序读取非空音频块，检查采样率为配置值且位于 8–48 kHz。
2. 按 `CascadeConfig::max_generated_audio` 计算样本数上限，在追加前检查累计长度。
3. 空流、中途错误、格式错误、取消或超限均不返回部分音频。
4. 仅完整成功后交给播报队列，worker 在输出通道有空间时交付音频块；当前请求在编排层确认完整播放前持续占用执行槽位。

因此，本次支持流式供应商与流式能力契约，播放仍等待完整成功。未来边合成边播放需要单独调整轮次与交付流程，并处理已经播放的音频无法撤回这一语义。

## 模型播报工具与队列

- `speak` 只接受 `text`，入队后立即返回 `accepted`、`request_id`，模型可继续推理和调用其他工具。
- 每个语音连接独立维护 1 条执行中请求和最多 5 条等待请求。执行中覆盖合成开始到实际播放结束。
- 等待项 FIFO 执行；满时淘汰最早等待项，新调用结果携带 `dropped_request_id`。容量淘汰不取消执行中项。
- `VoiceCommand::Playback` 复用 `PlaybackPosition`，由 Executor 校验编排层的播放回报后转发。全部音频交付且完整播放后，才合成下一条。
- 打断、结束、静音或关闭会取消正在合成的请求、使播放失效并清空等待项；语音重连不重放队列。
- 非法参数直接作为工具错误回填。合成失败/超时沿用语音错误处理，关闭当前语音连接，保留已记录消息和工具回填。

## 验证

Executor 测试覆盖多块顺序收集、精确时长边界、空流、空块、采样率变化、中途错误和取消。对话行为测试额外验证先收到音频块时不提前播放，完成后按顺序交付，中途失败则丢弃全部已收集音频。

供应商的协议测试和使用方式见 [furica-adapters](../furica-adapters/README.md)。未执行真实账号的付费调用。
