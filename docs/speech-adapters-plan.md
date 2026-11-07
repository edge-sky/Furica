# TTS 与 STT 适配器调研与规划

调研日期：2026-10-16。状态：阿里与火山首批云端适配器已实现，真实账号联调待进行。当前实现及限制见 [适配器说明](../furica-adapters/README.md)。

本文区分已确认需求、当前代码事实、官方协议事实与实施建议。供应商清单用于比较接入方式，不表示市场份额、识别质量或音质排名。未使用真实账号调用，未测量实际时延、质量与费用。

2026-10-17：业务编排与平级能力模块已整理，当前边界见 [Executor 编排说明](executor-orchestration.md)。

## 已确认的范围

- Executor 持有能力契约，具体云端实现位于独立 `furica-adapters` crate。
- STT 保留整句输入与最终文本输出，不在首期加入实时转写。
- TTS 保留完整文本输入，只提供音频流；Executor 按上限收集后交付当前播放链路。
- 首期完成适配器与流接口，边合成边播放的运行链路另行规划。
- 国内服务优先，先完成阿里云、火山引擎，再扩展腾讯云。
- 涉及模型、中间对象定义的设计，先向用户确认。本文不新增请求、响应、事件或配置类型定义。

## 代码边界（已按本轮实现更新）

| 位置 | 已有行为 | 对本次规划的影响 |
| --- | --- | --- |
| [stt/ports.rs](../furica-executor/src/stt/ports.rs)，`Stt` | `Utterance` 输入，返回 `Result<String>`；空白文本表示未识别到语音 | 可直接接入同步短音频识别，不需要为服务内部的流式协议增加核心转写事件 |
| [tts/ports.rs](../furica-executor/src/tts/ports.rs)，`Tts` | 仅保留 `synthesize_stream`，完整音频收集在 Executor 内 | 复用现有契约，后续实现应避免重复两套网络合成逻辑 |
| [tts/domain.rs](../furica-executor/src/tts/domain.rs)，音频契约 | 单声道 PCM16；适配器负责格式转换、重采样 | 服务编码与采样率差异在适配边界处理 |
| [worker.rs](../furica-executor/src/orchestration/application/cascade/worker.rs)，`command` | VAD `Ended` 后组装完整 `Utterance` 并排队 | 首期保持语句边界与调度行为 |
| [tts/application.rs](../furica-executor/src/tts/application.rs)，`synthesize` | 消费 `synthesize_stream`，校验采样率、非空与累计时长后交付完整结果 | 接入流式服务并不会自动实现边合成边播放 |
| [worker.rs](../furica-executor/src/orchestration/application/cascade/worker.rs)，`complete` | 将完整合成音频拆成音频事件 | 首期不修改这条交付路径 |
| [cascade/mod.rs](../furica-executor/src/orchestration/application/cascade/mod.rs)，`CascadeConfig` | 默认 24 kHz、输入上限 30 秒；输入输出时长配置可至 120 秒 | 供应商限制可能比核心上限更小，需要在请求前校验 |
| [Cargo.toml](../furica-executor/Cargo.toml) | Executor 不声明云端传输依赖；HTTP、WebSocket 和 Base64 为适配器的可选依赖 | 在实施时按选定协议补充，不预先加入全部供应商 SDK |

现有 [TTS 接口说明](tts-interface-proposal.md) 仍是输出行为契约；本文补充供应商协议与落地顺序。

## 首批服务与协议

### 阿里云百炼

STT 建议优先评估 Fun-ASR-Realtime 的非实时 HTTP 接口。官方文档支持完整音频的 Base64 Data URI 或 URL 输入，Bearer 鉴权，关闭 SSE 时只返回最终结果；接口目前限北京地域。尽管模型名称含 Realtime，这条调用方式仍适合现有整句 `Stt`。可读取 `output.text`，无需暴露词时间戳或中间句事件。[官方接口](https://help.aliyun.com/zh/model-studio/non-real-time-speech-recognition-for-fun-asr-realtime)

TTS 建议使用 CosyVoice WebSocket：发送 `run-task`，等待 `task-started`，发送完整文本的 `continue-task`，再发送 `finish-task`。官方允许一次发送完整文本，支持 PCM 与 24 kHz 输出。音色与模型组合仍需按具体账号和音色表校验。服务端取消能力随模型与地域变化，本地取消必须独立保证资源释放。[客户端事件与音频参数](https://help.aliyun.com/en/model-studio/cosyvoice-client-events)

Paraformer 可作后续 STT 选项：使用 WebSocket、JSON 任务控制和二进制单声道音频，接收 `result-generated`，在发送结束指令后继续等到 `task-finished`。该协议不要求核心一定提供实时转写，但首期已有 HTTP 候选，暂不重复接入两套 ASR。[官方接入流程](https://help.aliyun.com/zh/model-studio/websocket-for-paraformer-real-time-service)

百炼已引入业务空间专属域名；实施时依据账号地域与 Workspace 配置地址，不将历史公共域名作为唯一地址。阿里云 ISI/NLS 的 Appkey、Token 接口与百炼的 Bearer API Key 属于不同产品协议，不能混用。[百炼地址与鉴权](https://help.aliyun.com/zh/model-studio/non-real-time-speech-recognition-for-fun-asr-realtime)、[NLS 极速识别](https://help.aliyun.com/zh/isi/user-guide/sdk-reference-9)

### 火山引擎豆包语音

STT 建议评估录音文件极速版 HTTP：`/api/v3/auc/bigmodel/recognize/flash`，一次请求返回完整结果，无需提交后轮询。详细接口文档列出 `audio.data` Base64 与 `audio.url` 二选一，支持 WAV；新控制台使用 `X-Api-Key`，另需资源 ID、请求 ID 和序号头。成功与错误还需检查 `X-Api-Status-Code`，不能仅检查 HTTP 状态。[详细官方接口](https://docs.volcengine.com/docs/DoubaoVoice/LargemodelrecordingfileLiterecognitionAPI?lang=zh)

注意：同站另一份简化文档仅列出 URL 输入，未列出 `audio.data`。首批联调必须验证目标账号支持直接提交 Base64；若不支持，再比较一句话 WebSocket 接口。不要为此直接引入对象存储上传链路。[简化文档](https://docs.volcengine.com/docs/DoubaoVoice/recording-file-recognition-lite-http?lang=zh)、[一句话 WebSocket](https://docs.volcengine.com/docs/DoubaoVoice/unidirectional-streaming-automatic-speech-recognition-websocket?lang=zh)

TTS 建议选 V3 HTTP 单向流式：`/api/v3/tts/unidirectional`。完整文本一次提交，持续解析包含 `code`、`message`、`data` 的 JSON 消息，Base64 解码音频。它不是原始 PCM 响应体；官方建议流式场景使用 PCM，避免 WAV 反复出现文件头。另有 SSE 端点，实施时固定一种消息封装并独立验证结束标志。[HTTP Chunked 与 SSE 官方协议](https://docs.volcengine.com/docs/DoubaoVoice/HTTPChunkedSSEUnidirectionalStreaming-V3?lang=zh)

目前完整文本输入不需要首期加入双向文本流 WebSocket，也不需要接入端到端语音对话模型。上述选择基于已确认的调用范围。

### 后续：腾讯云

STT 建议采用 `SentenceRecognition`：HTTP POST、JSON、Base64 音频或 URL、云 API v3 签名。限制为 60 秒、3 MB，必须与核心允许的 120 秒配置分别处理；超限明确报错，不静默切句或截断。[一句话识别官方协议](https://cloud.tencent.com/document/api/1093/35646)

TTS 可使用实时语音合成 `wss://tts.cloud.tencent.com/stream_ws`：签名鉴权，音频为 binary 帧，状态为 JSON text 帧，以 `final=1` 标识合成结束。该接口文档列出的 PCM 采样率为 8/16 kHz；对核心默认 24 kHz，需要适配器转换。实时合成与流式文本合成是不同接口，首期扩展只需完整文本输入版本。[实时合成官方协议](https://cloud.tencent.com/document/api/1073/94308)

腾讯实时 STT WebSocket 文档要求按约 1:1 实时率发送音频。已缓存整句后再按实时速度重放会增加等待时间，因此在目前契约下优先一句话 HTTP。[实时 STT 官方约束](https://intl.cloud.tencent.com/zh/document/api/1118/53937)

## 国内扩展候选

| 服务 | 协议事实 | 扩展时的关注点 |
| --- | --- | --- |
| 讯飞 | 听写使用签名 WebSocket、JSON/Base64 音频；合成也有完整文本一次输入、Base64 音频分次返回的 WebSocket 接口 | STT 动态修正包含追加与替换，不能简单拼接；合成结束消息可能同时携带最后音频；所调研在线合成接口支持 8/16 kHz。参考 [STT](https://www.xfyun.cn/doc/asr/voicedictation/API.html)、[TTS](https://www.xfyun.cn/doc/tts/online_tts/API.html) |
| MiniMax | TTS 提供 HTTP 流式与 WebSocket；HTTP 流式音频字段使用 hex 编码 | 应单独解码音频，不能套用其他服务的 Base64 解析；本次仅作为 TTS 候选，不据此断言其没有 STT。参考 [HTTP](https://platform.minimax.io/docs/api-reference/speech-t2a-http)、[WebSocket](https://platform.minimax.io/docs/api-reference/speech-t2a-websocket)；引用为国际站协议，国内地址及账号可用性需另核对 |
| 硅基流动 | STT 使用 `/v1/audio/transcriptions` multipart，返回 `text`；TTS 使用 `/v1/audio/speech`，支持二进制音频、PCM 和流式参数 | 适合评估 OpenAI 风格接口的复用边界，但模型、参数、限制与错误返回仍须分别验证。参考 [STT](https://docs.siliconflow.cn/docs/api/audio-transcriptions-post)、[TTS](https://docs.siliconflow.cn/docs/api/audio-speech-post) |

## 海外协议参考

不纳入已确认的首批，保留以下协议覆盖参考：

| 服务 | 已核对的协议特征 | 对后续扩展的影响 |
| --- | --- | --- |
| OpenAI | STT 为 multipart 文件转写；TTS 为 JSON 请求与流式音频响应，PCM 为 24 kHz、16 位、小端。参考 [STT](https://developers.openai.com/api/docs/guides/speech-to-text)、[TTS](https://developers.openai.com/api/docs/guides/text-to-speech) | 与现有整句 STT、完整文本 TTS 较吻合；文件转写的流式文本输出与实时音频输入是不同能力 |
| ElevenLabs | TTS 提供 HTTP 音频流，使用 `xi-api-key`；另有实时 STT WebSocket。参考 [TTS](https://elevenlabs.io/docs/api-reference/text-to-speech/stream)、[实时 STT](https://elevenlabs.io/docs/api-reference/speech-to-text/v-1-speech-to-text-realtime) | 可作为海外 TTS 扩展；应按具体端点解析响应，不将普通音频流与带时间戳的事件流混用 |
| Deepgram | 已核对 STT REST 原始音频输入与 WebSocket；流式结果区分 `is_final` 和 `speech_final`。参考 [输入编码](https://developers.deepgram.com/docs/encoding)、[结果语义](https://developers.deepgram.com/docs/understand-endpointing-interim-results) | 分段最终结果与语句结束不同，不能把最后一条返回当作全部文本 |
| Azure Speech | 短音频 REST STT 只返回最终结果；TTS REST 使用 SSML 与 `X-Microsoft-OutputFormat`。参考 [STT](https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-speech-to-text-short)、[TTS](https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-text-to-speech) | 需处理 XML 转义与输出格式选择，不能套用 JSON TTS 请求 |
| Google Cloud | 文档列出 STT gRPC 流式识别、TTS 双向流式合成。参考 [STT](https://docs.cloud.google.com/speech-to-text/docs/v1/transcribe-streaming-audio?hl=en)、[TTS](https://docs.cloud.google.com/text-to-speech/docs/create-audio-text-streaming) | 若接入该流式路径，需要额外的 RPC 客户端；不为首期预先引入 |
| AWS | Transcribe 流式使用 HTTP/2 或 WebSocket、Event Stream 与签名；Polly 另有 HTTP/2 双向合成。参考 [STT](https://docs.aws.amazon.com/transcribe/latest/dg/streaming-setting-up.html)、[TTS](https://docs.aws.amazon.com/polly/latest/APIReference/API_StartSpeechSynthesisStream.html) | AWS Event Stream 属于额外消息编码，不能视为普通 JSON WebSocket |

## 建议的适配边界

以下为实施建议，尚未形成新类型定义。

1. 继续以现有 `Stt`、`Tts` 和 PCM 对象作为核心边界。服务内部请求、状态、时间戳和用量信息不直接进入对话调度。
2. 各服务分别实现鉴权、消息解析、完成与错误判定。HTTP 或 WebSocket 传输相同，不表示应用层协议相同。
3. 仅提取已出现的重复逻辑：PCM 字节转换、必要的 WAV 封装、需要时的音频重采样、取消与请求释放；累计收集留在 Executor。避免先创建覆盖所有厂商的配置大枚举、事件体系、注册中心或能力查询。
4. TTS 适配器只暴露流式方法，不提供完整音频方法；Executor 统一负责累计时长与完整成功后的音频交付。
5. 优先请求供应商直接返回 PCM。仅在采样率不匹配时转换；暂不为未选用的 MP3/Opus 加入通用解码器。转换必须有状态，不能把每个网络片段当作独立音频文件。
6. HTTP 字节块、JSON 消息和 PCM 采样边界不同。解析器负责处理消息跨块、单块多消息与奇数字节 PCM 尾部；只在构成有效音频后向外输出非空块。
7. 有协议结束标志的服务，在确认结束前发生 EOF 应失败。先处理结束消息里携带的最后音频，再结束对外流。控制帧无音频不等于空音频错误。
8. 取消令牌、future 被丢弃与返回流被丢弃，都必须释放所拥有的连接和生产任务。内部缓存有界；超限在追加缓冲区之前检查。释放本地资源不能承诺远端立即停止计算或计费。
9. 默认不自动重试已开始交付音频的 TTS 请求，防止重复音频；请求开始前的有限重试也必须服从取消和截止时间，具体策略留待确认。
10. `furica-executor` 的 trait 与适配器允许独立选择 STT/TTS 服务，避免强制同一厂商成套使用。模块组织在实施时沿现有适配器风格确定，不为规划新建空模块。

## 实施顺序与验收

### 阶段一：确认定义与验证目标接口

- 向用户确认确有必要新增或调整的配置、错误表达及供应商内部请求/响应定义，之后再写类型。
- 明确首批具体服务模型、TTS 音色、账号地域、目标语种及输出采样率。当前核心默认值不等于已确认的产品要求。
- 验证阿里完整音频 HTTP 与 CosyVoice PCM，火山极速 STT Base64 与 V3 PCM 流；记录协议结束、错误与取消行为。
- 真实服务调用留到实施联调；本文没有执行这些调用，也没有把供应商宣传时延作为验收阈值。

### 阶段二：阿里云

- 实现一条整句 STT 与一条 TTS 音频流，接上 Executor 对音频流的统一收集。
- 只加入实际需要的传输、编码与音频依赖，保持配置错误在请求前可识别。
- 用本地 HTTP/WebSocket 服务验证协议，不依赖在线凭证运行常规测试。

### 阶段三：火山引擎

- 实现选定的整句 STT 和单向 HTTP TTS 流。
- 通过第二家服务检验共享工具的必要性；仅把已确认相同的逻辑提取共用。
- 若 Base64 输入的文档差异在联调中无法消除，记录证据并重新选择 STT 传输方式，不擅自增加音频上传与持久化。

### 阶段四：腾讯云

- 增加云 API 签名、一句话识别与实时合成 WebSocket。
- 验证 60 秒输入上限及 16/24 kHz 转换；明确拒绝超过供应商上限的输入。

首批适配器共同验收条件：

| 场景 | 预期结果 |
| --- | --- |
| 正常 STT 与无识别语音 | 返回完整最终文本；确认无语音时返回空文本，不调用后续模型 |
| 原生流式 TTS | 在请求完成前交付首个音频块；没有在内部先缓存整段 |
| Executor 音频收集 | 与同一次流式音频的顺序收集语义一致；仅成功完成时返回完整结果 |
| 格式转换 | PCM16、单声道、目标采样率一致；片段边界不丢样、不重复采样 |
| 协议拆包 | JSON 跨块、多消息同块、Base64/PCM 边界与控制帧正确处理 |
| 服务拒绝、业务错误、中途断连 | 不误报成功；错误含可定位信息，日志不含密钥或完整鉴权 URL |
| 取消与释放 | 建连、上传、等待响应和消费流期间均可取消；Drop 后无遗留生产任务 |
| 资源上限 | 输入大小、供应商时长、收集时长和缓存均受约束，超限不返回部分完整音频 |
| 对话回归 | 沿用现有行为测试验证授权、空转写、打断、关闭及无迟到音频 |

联调记录 STT 完成时延、TTS 首个有效 PCM 时延和总耗时，并记录地域、模型、音色与音频规格；没有统一环境和样本前，不作质量与时延排名。

## 后续单独规划

实时 STT、LLM 文本增量输入 TTS、边合成边播放、连接池与预热、自动切换供应商、音色克隆、说话人分离及时间戳展示，均需各自的需求与证据，再决定是否扩展核心契约。
