# Text Model 契约扩展与协议适配最终方案

日期：2026-10-17。状态：已按本方案实施；离线验收记录见文末，真实服务联调尚未执行。

本文基于已确认的职责边界和对象方案收敛首期行为，保留当前代码证据、协议依据、迁移步骤与验收条件。下文描述确认后的设计；“实施前代码事实”保留迁移起点。新增对象只采用已讨论确认的职责；Rust 字段类型、错误文案和内部辅助结构在实施中据此细化，不扩展本方案的功能范围。

## 方案范围

- 扩展 Executor 的 `text_model` 契约，再在 `furica-adapters` 接入三种协议：OpenAI Compatible / Chat Completions、OpenAI Responses、Anthropic Messages。
- Executor 提供流式契约。适配器只实现一套流式生成逻辑，Executor 提供统一的完整结果收集能力。
- 支持同一 assistant 消息内有序共存的文本、工具调用和供应商公开返回的可选推理摘要。当前阶段不考虑图片、音频、文件等多模态内容。
- `ModelRequest.tools` 改为 `Vec<ToolDefinition>`。工具声明使用统一的强类型外壳，参数 JSON Schema、调用参数和工具结果继续使用 `serde_json::Value`。
- `ModelRequest` 属于 Executor 的 `text_model` 公共能力契约，定位为应用层输入。调用方构造，Executor 校验，适配器转换；会话编排和独立编排层均可调用。
- 本次消息、工具、系统指令及逐次生成要求归请求；端点、鉴权、连接设置和模型绑定归适配器配置。
- 工具参数允许增量传输；片段不构成可执行的工具调用。默认在整个响应有效结束且校验通过后，才交给编排执行工具。
- 续接数据由适配器返回，Executor 随历史保存并在下一次请求中携带；适配器负责解释。数据须标明来源和适用范围，不能直接跨供应商、协议或不兼容配置复用。
- Executor 不将续接数据解释为指令。已有 `TaskContext`、`TaskUpdate` 继续作为数据处理；推理摘要和续接数据不进入普通回复播报。
- 流式能力独立开放。首期语音编排仍收集完整模型结果；混合响应中的文字可在有效结束后作为转录交付，有工具调用时先执行工具并续接，最终无工具回复才进入 TTS。边生成边播报不在首期实施范围。
- 后续增加对象职责或改变上述边界，按 AGENTS.md 先确认；本次沿用已确认职责细化字段和内部辅助结构。

## 架构归属与调用链

| 位置 | 所有权与职责 |
| --- | --- |
| `furica-executor::text_model` | 定义公共消息、请求、响应、工具和流契约；校验输入、流状态及资源上限；收集完整结果 |
| `furica-executor::orchestration` | 构造请求、维护历史、执行工具并回填结果、安排续接和语音交付 |
| 独立编排层调用方 | 可脱离会话编排使用 `text_model`；自行管理历史、工具循环和截止时间 |
| `furica-adapters` | 实现三个协议的编码、鉴权、HTTP/SSE 读取、结束与错误判定及续接转换 |

运行时调用方向：调用方 → Executor 能力用例 → 注入的 `TextModel` 实现 → 远端服务。编译依赖保持 adapters → executor；Executor 不导入具体协议实现。

Executor 功能模块不执行工具、不自行发起下一次模型调用，也不拥有可变的会话历史。适配器保持请求局部的协议状态，可共享 HTTP 客户端，不在内部保存调用方不可见的会话历史。

## 实施前代码事实

| 位置 | 当前行为 | 规划影响 |
| --- | --- | --- |
| [text_model/ports.rs](../furica-executor/src/text_model/ports.rs) | `TextModel::generate` 返回一个完整 `ModelResponse`，携带取消令牌 | 需要迁移适配器端口，并同时覆盖打开和消费流的取消 |
| [text_model/domain.rs](../furica-executor/src/text_model/domain.rs) | `ModelResponse` 为 `Text` 或 `Tools`；历史也将 assistant 文本与工具调用分开 | 当前类型不能在一个响应中表达有序的混合内容及续接数据 |
| [text_model/application.rs](../furica-executor/src/text_model/application.rs) | 检查消息数量、上下文字节及工具批次；工具声明原样传递，字节统计不包含声明 | 改为追加前检查，并将声明、指令及续接数据纳入请求预算 |
| [orchestration/application/tools.rs](../furica-executor/src/orchestration/application/tools.rs) | `task_tools()` 返回 `Vec<Value>`，元素含 `type`、`name`、`description`、`parameters` | 改为 `ToolDefinition`，分别转换为三种协议的工具声明 |
| [cascade/inference.rs](../furica-executor/src/orchestration/application/cascade/inference.rs) | 完整模型调用后，只对 `ModelResponse::Text` 分支进行 TTS | 按混合内容及结束原因决定工具续接或最终回复 TTS |
| [cascade/worker.rs](../furica-executor/src/orchestration/application/cascade/worker.rs) | 保存历史，分支交付文本或工具调用，收齐一批工具结果后续接 | 需要保存完整 assistant 消息及其续接数据，继续由编排拥有工具循环 |
| [tts/ports.rs](../furica-executor/src/tts/ports.rs)、[tts/application.rs](../furica-executor/src/tts/application.rs) | 适配器仅提供流，Executor 负责完整收集和校验 | 可沿用职责划分，无须为文本与音频建立通用流框架 |
| [adapters/lib.rs](../furica-adapters/src/lib.rs)、[adapters/Cargo.toml](../furica-adapters/Cargo.toml) | 当前导出阿里和火山语音适配器，默认 feature 为空 | 新文本协议接入需保持按需启用；尚无文本模型适配器可直接复用 |

## 已确认的对象职责

| 讨论名称 | 职责 |
| --- | --- |
| `AssistantMessage` | 保存有序内容块及可选续接数据；最终响应中的这条消息直接用于历史，避免再维护一套历史输出模型 |
| `ModelRequest` | 包含历史消息、工具声明、可选系统指令和本次生成要求；属于能力调用输入，不拥有历史的可变状态 |
| `ModelContent` | 表达文本、完整工具调用、可选推理摘要；保留同一消息中的相对顺序 |
| `ModelResponse` | 包含最终 assistant 消息、结束原因和可选用量信息 |
| `ModelContinuation` | 携带来源标识及协议续接数据；Executor 负责保存、大小限制与适用范围检查，适配器解释其内容 |
| `ModelEvent` | 表达内容块开始、增量、块结束和整个响应结束 |
| `ToolDefinition` | 包含 `name`、可选 `description` 及 JSON Schema `parameters`；协议特有的声明外壳由适配器生成 |

历史中的 assistant 分支统一承载 `AssistantMessage`，替代分别保存文本和工具的两个分支；完整结果直接复用该消息。保留 User、ToolResult、TaskContext、TaskUpdate 的各自语义。

流事件不再次携带一份完整响应。Executor 根据内容增量组装消息，结束事件补充结束原因、用量和续接数据。最终 `ToolCall` 继续包含调用 ID、名称和解析后的 JSON 参数；参数片段只属于流事件，不以不完整的 `ToolCall` 进入历史。

供应商公开的推理摘要与协议续接数据职责不同。前者供调用方展示，后者供适配器续接；不能用摘要替代完整的协议续接材料。必要的协议原始数据与公共内容可能存在信息重叠，但不得为了去重破坏协议要求的顺序、签名或内容。

### 工具声明

已确认将工具声明从原始 JSON 外壳迁移为 `ToolDefinition`，不自建 JSON Schema 类型体系。Executor 不要求调用方构造某家供应商的完整 tools JSON。

| 字段 | 已确认含义 |
| --- | --- |
| `name` | 工具名称 |
| `description` | 可选说明 |
| `parameters` | 参数的 JSON Schema，使用 `serde_json::Value` |

`task_tools()` 返回统一声明，三个适配器分别完成线协议转换。首期按服务支持的自动工具选择行为接入，不新增强制指定工具和供应商原生工具类型。适配器不能静默改写 schema；对于本期未表达的 strict 语义，采用不额外施加严格约束的协议设置，并仍在本地校验可执行调用。完整 JSON Schema 执行期验证库不在本期隐含引入。

## 协议依据

| 协议 | 接口与语义 | 适配责任 |
| --- | --- | --- |
| Chat Completions | `/v1/chat/completions`，使用 messages、工具调用及流式 delta | 转换工具声明和历史，关联交错的工具参数增量，检查结束状态 |
| Responses | `/v1/responses`，输入输出由类型化 items 构成；流式有文本增量、工具参数增量和响应结束等事件 | 保留内容顺序、调用标识和续接材料，不只提取可见文本 |
| Anthropic Messages | `/v1/messages`，使用 content blocks、`tool_use`、`tool_result`；流包含块开始、增量、块结束和消息结束 | 转换声明和工具结果，区分块结束与整个响应结束，保存需要回传的协议材料 |

官方依据：

- [OpenAI：Chat Completions 与 Responses 的差异](https://developers.openai.com/api/docs/guides/migrate-to-responses)。两者的消息、工具声明、输出及流式事件形状不同，不能仅替换端点。
- [OpenAI：流式消费者迁移](https://developers.openai.com/api/docs/guides/migrate-to-responses#7-update-streaming-consumers)。Responses 提供类型化事件，包括工具参数增量及结束事件。
- [OpenAI：在工具续接中保留 reasoning items](https://developers.openai.com/api/docs/guides/reasoning#keeping-reasoning-items-in-context)。公开摘要不能替代文档要求回传的 items。
- [Anthropic：Messages API](https://platform.claude.com/docs/en/api/messages/create)。工具声明使用 `input_schema`，调用和结果使用内容块。
- [Anthropic：流式 Messages](https://platform.claude.com/docs/en/build-with-claude/streaming)。工具 JSON 参数可能分片，thinking 示例还含签名增量；内容块结束不等于消息结束。
- [Anthropic：结束原因](https://platform.claude.com/docs/en/build-with-claude/handling-stop-reasons)。正常结束、工具调用及输出上限等原因需要分别处理。

这些资料描述协议，不代表所有自称 compatible 的服务都支持全部能力。目标端点、模型及配置组合的实际兼容性需要分别验证。

## 请求与配置边界

| 归属 | 目标内容与规则 |
| --- | --- |
| `ModelRequest` | 消息、`Vec<ToolDefinition>`、可选 `instructions` 及本次生成要求；首期覆盖输出 token 上限和可表达的推理设置 |
| 各协议适配器配置 | 完整服务端点、鉴权、HTTP 连接设置、模型绑定；必要的协议版本及兼容差异也留在适配器 |
| Executor 能力调用和编排 | 本地资源限制、截止时间及取消；服务端 token 上限不能替代本地内存与时间限制 |

生成控制只有请求这一处语义来源，避免适配器默认值和请求覆盖值竞争。输出 token 上限由调用方明确提供；各适配器映射到目标模型支持的字段，并说明服务如何计入推理 token。可选推理设置只表达已定义的公共语义：不同协议的推理强度和预算不强行按数值等同，不支持的设置在发送前明确失败，不静默忽略。不提供任意供应商 JSON 透传口。

`instructions` 是编排层显式提供的可信系统指导，由适配器映射到协议对应位置。任务数据、工具结果和续接数据不能被提升为系统指令。编排持有指导与生成要求，在每次构造请求时提供；独立调用者直接传入。为编排接入这些值时沿用请求语义，不另造与请求重叠的生成选项模型。

模型绑定、端点或其他影响续接兼容性的设置改变时，重建适配器并重新校验已有续接来源，不自动迁移会话。

## 流接口、校验和收集

1. 适配器端口只提供 `TextModel::generate_stream`，打开请求后返回 `ModelStream`。打开失败使用外层错误；读取或解析失败由流返回错误。取消令牌覆盖打开和整个消费阶段，丢弃 future 或流释放其持有的本地资源。
2. Executor 提供 `text_model::generate_stream`，返回经过状态与预算校验的事件流；提供 `text_model::generate`，消费同一条校验路径并收集为 `ModelResponse`。适配器不再实现独立的完整响应方法。
3. 每个内容块有稳定的块标识及最终顺序。不同工具的增量允许交错；工具调用 ID、名称等在协议中可能分片，适配器先稳定必要头信息后再暴露公共块，缓冲同样受限。
4. 块增量按其类型传输文本或工具参数片段。Executor 的同一校验状态机负责参数组装与完整 JSON 解析；块结束时检查可形成的完整内容，整次响应结束时统一检查批次。参数不完整时记录待判定状态，最终为截断则不生成该工具调用，最终为正常完成或等待工具则报协议错误。无需让适配器和收集器各维护一份完整的公共响应。
5. 内容块结束只说明该块关闭；整个响应必须有且仅有一个最终结束事件。未经整体校验的已显示增量属于临时输出，不能据此执行工具或提交成功历史。
6. 普通终止和等待工具续接属于有效完成；输出截断、拒绝需要明确的结束原因。遇到协议不支持的必需内容或无法解释的结束状态应报错，不能默默当成普通文本或正常完成。
7. 工具 ID 在一次批次内非空且唯一，名称非空且对应本次声明，参数必须为完整 JSON 对象。沿用现有批次数量和标识长度约束；校验完整批次后才向编排交付可执行工具。

适配器按服务协议验证结束状态，再转换为 Executor 事件。只收到 EOF 不足以认定成功；服务已明确结束时则不必等待一个保持打开的连接自然关闭。首个错误后立即停止消费并释放流。

## 结束状态、历史和续接

| 结果 | Executor 结果与编排处理 |
| --- | --- |
| 正常完成 | 收集完整消息，保存历史；有最终回复文本时交付转录并合成语音 |
| 等待工具 | 保存整条 assistant 消息及续接数据，交付文本转录及完整工具批次；收齐结果后再次构造请求，不播报工具前说明 |
| 输出截断 | 以明确截断状态返回已完整组装的可展示内容；不执行工具，不自动续写，不作为成功 assistant 消息提交到会话历史 |
| 拒绝 | 返回明确拒绝状态及服务提供的文本；无工具执行，可作为可见回复保留。首期语音编排按普通文本回复交付与播报 |
| 取消、超时、传输或协议错误 | 返回错误，不制造成功响应或提交部分 assistant 历史；此前已展示的增量由消费方标为未完成 |

截断时尚未完成的工具参数不构成最终 `ToolCall`，仅在流消费者已收到的临时事件中存在；即使某个工具块已完整，只要整个响应截断，仍不执行该批工具。结束原因与工具内容冲突时按协议错误处理。

续接数据随对应 assistant 消息保存，携带适配器提供的不含凭证的来源标识。标识覆盖协议、目标服务、模型、必要的账号或租户隔离范围及影响续接解释的配置；相同适配器配置的复用不应依赖对象内存地址。Executor 通过端口取得来源以做通用匹配，适配器进一步校验协议数据；互不兼容时在发请求前失败。

回传历史时，以适配器保存的协议材料恢复必要 items 或 blocks，再结合普通历史和工具结果编码，不能同时重复加入原始内容及其公共投影。公开推理摘要用于展示，原始 reasoning items、签名等用于续接。Executor 不从摘要重建协议材料，也不在默认日志中输出续接载荷。

首期优先使用调用方持有的历史和可回传协议材料，不依赖适配器隐藏的 `previous_response_id` 链。支持该流程的目标模型须在协议测试和真实联调中分别验证。

首期保持现有超限明确失败的历史策略，不增加自动裁剪、摘要或压缩。若编排层主动重建历史，须同时处理关联的 assistant 消息、工具结果及续接材料；不能保留悬空工具结果，或只删除必要续接数据后继续发送。

## 资源与传输约束

- 输入预算包含消息、系统指令、工具声明及续接数据；输出预算包含公开内容、工具参数及保留的续接材料。预算按实际保留内容计算，供应商 token 限制单独校验。
- 协议读取缓冲、单条 SSE 数据、内容块数量、单块和累计内容均有边界；追加前检查，防止先完整分配后才由 Executor 拒绝。具体常量依据现有配置和协议样本确定，不在没有证据时宣称某个服务上限。
- 现有上下文字节上限扩大统计范围后，必须在迁移说明中明确这一行为变化，并覆盖边界回归。
- HTTP 连接可复用，默认按消费速度读取，不引入无界通道或后台持续生产任务。SSE 解析支持跨字节块、多事件、多行 data 和分片 UTF-8，并区分传输边界与模型内容边界。
- 沿用现有 TLS、回环测试、禁止重定向及凭证脱敏原则；保持系统代理行为。释放本地请求不能承诺远端立即停止计算或计费。
- 首期不自动重试生成请求，不在协议失败时切换供应商或猜测另一种参数名称。调用方管理重试和总体截止时间，语音编排继续使用现有整轮超时。

## 协议模块与功能开关

| 目标模块 | 功能开关 | 接入范围 |
| --- | --- | --- |
| `furica_adapters::text_model::openai_compatible` | `openai-compatible` | Chat Completions 协议；具体供应商由端点和模型绑定选择 |
| `furica_adapters::text_model::openai_responses` | `openai-responses` | Responses 协议，含可回传的推理续接材料 |
| `furica_adapters::text_model::anthropic` | `anthropic` | Messages 协议，含文本、工具与推理摘要的内容块转换 |

三个模块统一位于 `furica-adapters/src/text_model/`，从 `furica_adapters::text_model` 导出，不保留根目录旧协议入口。三个模块各自实现 `TextModel`，不按每个兼容供应商品牌再复制一份实现。默认 features 仍为空；单独启用文本协议不引入 WebSocket、Base64 音频封装或语音解码依赖。HTTP 和 SSE 确实重复的部分提取为私有共享代码，不预建公共协议基类、注册中心或配置大枚举。

实施前 `cloud.rs` 混合 HTTP 与音频处理。已提取必要的通用传输机制；DDD 整理后分别位于私有 `infrastructure/http.rs`、`infrastructure/speech.rs` 和 `infrastructure/text/`，协议事件语义继续归各供应商模块。目录说明见 [DDD 组织说明](ddd-organization.md#furica-adapters-的边界与组织)。

Chat Completions 的模型参数名称、支持的推理选项等兼容差异通过显式配置或已验证的映射处理，不以自动重试猜测。兼容说明按目标服务、模型和实际测试组合记录，不能将协议实现宣称为全部供应商兼容。

## 文件职责与迁移

| 位置 | 目标改动 |
| --- | --- |
| `text_model/domain.rs` | 统一 assistant 内容、工具声明与调用、续接等值对象；消息字节统计包含新增内容 |
| `text_model/ports.rs` | 文本能力流端口及请求、响应、事件等公共调用契约；`ModelRequest` 按应用输入职责组织 |
| `text_model/application.rs` | 请求校验、公共事件状态与预算校验、完整响应收集；必要时按真实复杂度拆分内部文件 |
| `text_model/mod.rs` | 从模块入口导出公共 API；调用方不依赖内部文件位置 |
| `orchestration/application/tools.rs` | 返回 `Vec<ToolDefinition>` |
| `cascade/mod.rs`、`cascade/inference.rs`、`cascade/worker.rs` | 接入请求参数，消费完整混合响应，提交历史与续接数据，按结束原因决定工具或 TTS |
| `furica-adapters/src/`、`Cargo.toml` | 三个协议实现、最小共享传输代码和可选依赖 |
| Executor 与 adapters 的 README、行为与协议测试 | 更新调用示例、边界说明及验证记录 |

现有 trait、响应枚举和 assistant 历史分支发生 API 变更；同一批迁移全部仓库内实现、测试替身和示例。Executor 保留完整调用的能力入口，但返回新响应结构，不维持两套内容模型或两套适配器实现。

实施顺序：

1. 完成 Executor 值对象和调用契约迁移，实现校验流及统一收集；用测试替身验证生命周期、预算和工具批次。
2. 迁移编排和现有示例，验证完整结果交付、混合内容历史、工具续接及打断行为。
3. 接入 Chat Completions，建立离线 HTTP/SSE 协议测试；验证最小共享传输边界。
4. 接入 Responses，重点验证类型化 items、reasoning 材料及工具结果续接。
5. 接入 Anthropic Messages，重点验证块生命周期、参数分片、签名材料与工具结果编码。
6. 验证 feature 组合、现有语音回归和 Rust 最低版本，更新文档；分别记录真实凭证联调结果。

## 验收条件

| 范围 | 必须覆盖的行为 |
| --- | --- |
| 内容与事件 | 文本及工具共存、内容顺序、多工具增量交错、跨 HTTP 块及多行 SSE、分片 UTF-8；完整结果与消费同一事件流的结果一致 |
| 生命周期 | 打开失败、块未关闭、重复结束、结束状态与内容冲突、缺少结束标志的 EOF、流内服务错误、截断及拒绝 |
| 工具闭环 | 工具声明转换、完整参数解析、调用 ID 唯一且匹配、未声明工具拒绝、整批校验后执行、结果收齐后续接；失败及截断时工具执行次数为零 |
| 续接 | 下一请求保留并回传必要材料，无重复编码；摘要不能代替协议材料；跨来源误用在网络发送前失败 |
| 资源与取消 | 请求、单事件、块及累计边界；打开和消费阶段取消，丢弃后的本地释放，慢消费者下有界读取 |
| 用量 | 仅映射服务实际提供的字段，缺失表示未知；累计快照不重复相加，缺少细分项不伪装为零 |
| 编排回归 | assistant 消息整体保存，任务数据保持数据语义，工具前说明不进入 TTS，最终回复正常播放；原有整轮超时和打断仍有效 |
| 构建回归 | 默认、单独协议及全部 features；阿里与火山语音行为不回归；Rust 1.88 最低版本检查 |

实施后的基础检查：

```sh
cargo test --locked -p furica-executor
cargo test --locked -p furica-adapters --all-features
cargo check --locked -p furica-adapters --no-default-features
cargo clippy --locked -p furica-executor -p furica-adapters --all-features --all-targets -- -D warnings
cargo +1.88.0 check --locked -p furica-executor -p furica-adapters --all-features
```

另对每个文本协议 feature 独立构建和执行相关测试，避免仅在 all-features 下通过。离线测试验证协议和本地行为，不能替代真实服务的账号权限、模型能力、延迟和费用验证。

实施前仅维护方案文档；本次实现与验证结果记录如下。

## 实施与离线验收记录（2026-10-17）

本次按已确认职责完成 Executor、编排和三个协议模块，未新增供应商注册中心、公共协议基类、任意供应商 JSON 透传或独立的完整响应实现。`ModelRequest` 作为应用输入放在 ports.rs，由 text_model 模块入口统一导出；已有 Assistant 历史分支与响应枚举已迁移。配置、字段与调用示例见 [Executor README](../furica-executor/README.md) 和 [adapters README](../furica-adapters/README.md)。

| 已实施行为 | 代码 / 验收证据 |
| --- | --- |
| 混合内容、有序历史、强类型工具声明、来源受限且 Debug 脱敏的续接、明确结束原因及可选用量 | [domain.rs](../furica-executor/src/text_model/domain.rs)、[ports.rs](../furica-executor/src/text_model/ports.rs) |
| 请求校验、追加前预算、交错块状态、工具完整 JSON 对象解析和批次校验、取消、终止时释放；完整调用复用校验器内的唯一组装结果 | [application.rs](../furica-executor/src/text_model/application.rs)、[Executor 单元测试](../furica-executor/src/text_model/application/tests.rs) |
| 编排层独立调用；整条混合消息保存、整批工具结果收齐后续接、工具前文字只交付转录、最终文字 TTS、截断不执行或提交 assistant 历史、拒绝播报、超时与打断 | [行为测试](../furica-executor/tests/behavior/mod.rs) |
| Chat Completions、Responses、Anthropic 三种请求编码及 SSE 生命周期、UTF-8/多行分片、工具片段、拒绝与截断、原始续接回传且无重复投影、用量快照、错误/EOF、HTTP 状态/重定向、打开与读取取消、drop 释放、来源隔离、推理控制映射 | [文本协议测试](../furica-adapters/src/tests/text.rs) |
| 通用 HTTP 提取后，阿里 HTTP STT、CosyVoice WebSocket TTS、火山 HTTP STT 与 Chunked TTS、WAV 和 PCM 半样本行为 | [语音回归测试](../furica-adapters/src/tests/speech.rs) |

Chat 工具头在协议结束前可能继续分片，因此有界保留头及参数片段，在 finish_reason 出现后发布稳定头并重放交错增量。Responses/Anthropic 按原生块事件传递内容。三种协议均不以单独 EOF 判定成功，也不等待已明确终止的连接自然关闭。

本地资源常量及其含义均已写入 adapters README，属于本实现限制，不宣称供应商服务上限。输入统计增加了工具声明、系统指令和续接材料；原来满足“只统计消息”预算的请求可能明确超限。推理强度与预算保持不同语义，编排层须按目标服务/模型实际能力开启相应配置，不自动猜测或重试参数。

验证结果：

| 检查 | 结果 |
| --- | --- |
| `cargo test --locked -p furica-executor` | 15 项单元测试、4 项行为测试、1 项文档示例通过 |
| `cargo test --locked -p furica-adapters --all-features` | 19 项协议/语音测试、2 项文档示例通过 |
| `cargo test --locked -p furica-adapters --no-default-features --features openai-compatible` | 9 项测试、2 项文档示例通过 |
| `cargo test --locked -p furica-adapters --no-default-features --features openai-responses` | 8 项测试、2 项文档示例通过 |
| `cargo test --locked -p furica-adapters --no-default-features --features anthropic` | 8 项测试、2 项文档示例通过 |
| `cargo check --locked -p furica-adapters --no-default-features` | 通过；默认 features 仍为空 |
| `cargo clippy --locked -p furica-executor -p furica-adapters --all-features --all-targets -- -D warnings` | 通过 |
| `cargo +1.88.0 check --locked -p furica-executor -p furica-adapters --all-features` | 通过 |
| `cargo fmt --all -- --check`、`git diff --check` | 通过 |

协议测试明确绑定本机回环端口；首次沙箱运行因端口权限失败，在获得回环测试运行权限后全部通过，未静默跳过。仓库原 Cargo 配置引用但缺失的 Executor 行为测试入口已补齐。

真实服务联调：按本轮确认仅实施离线验收，三个文本协议及原语音服务均未使用真实凭证调用。上述结果验证协议样本与本地行为，不证明任何特定账号权限、模型能力、compatible 服务组合、质量、延迟或费用；本轮没有将任何具体远端模型组合标为已联调。
