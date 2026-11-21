# furica-orchestrator 模块方案

> 历史提案。当前接入方式和配置以 [Orchestrator 文档](../furica-orchestrator/README.md) 为准。

> 历史设计记录。当前任务入口与模块边界以 [Orchestrator / Executor 任务边界](orchestrator-executor-task-refactor.md) 和根目录 Architecture 为准；文中旧语音运行时和显式 Session 输入接口已移除。

> 历史设计记录：数据库边界与交付方式以 [当前数据流](session-data-flow.md) 为准，本文旧快照/存储接口不再适用。

日期：2026-10-21。

状态：需求边界已确认，本文为实现建议；尚未开始编码。新增配置、HTTP 请求/响应、事件和内部状态对象的定义，须先向用户确认。本文只说明职责、行为和接入路径，不定义这些对象的字段或 Rust 类型。

## 1. 目标与工作范围

新增 `furica-orchestrator`，承担 Furica 的编排层功能，通过 HTTP 为外壳提供文字与持续语音交互能力。未来 Web、desktop、mobile 外壳可以复用接入语义；首期网络范围仍只限本机回环。

本轮仅设计和实现新模块，不修改 `furica-executor`、`furica-adapters`、`furica-local` 的源码、公开接口与行为。已有模块是既定依赖。本文中的接口不足通过 Orchestrator 内适配或明确限制处理，不以修改已有模块作为前置条件。

后续若作为根 workspace 成员构建，需要在根 `Cargo.toml` 注册成员并更新锁文件。这属于工程集成改动，不是已有模块改造，但不在当前文档生成阶段执行；实施前应明确允许的文件范围。

### 已确认需求

| 项目 | 已确认行为 |
| --- | --- |
| 名称 | `furica-orchestrator` |
| 服务对象 | 单个用户 |
| 网络 | 仅监听回环地址 |
| 协议 | 首期仅提供 HTTP |
| 文字 | 未开启对外语音通道时，也能独立对话与执行任务 |
| 语音 | 持续交互，支持音频输入、输出及播放反馈 |
| 设备 | 外壳采集和播放；Orchestrator 不操作音频设备 |
| 格式转换 | 外壳完成，Orchestrator 只校验并接入 |
| 语音并发 | 整个 Orchestrator 同时只有一个活跃语音通道 |
| 占用冲突 | 拒绝新开启请求，原通道继续工作 |
| 失联 | 超时释放通道，保留业务会话及历史；重连重新开启，旧音频不补播 |
| 音频上传 | 小批次、连续、按序提交 |
| 上传重试 | 允许重试当前批次，避免重复送入 Executor；有限缓冲和重试，持续失败则结束通道并报告 |
| 配置持久化 | 使用 SQLite，由 Orchestrator 负责读写与迁移 |
| 实现范围 | 仅新增模块，不改造已有模块 |

### 尚未确认的实现建议

以下均不应视为用户已确认的契约：SSE 状态推送、流式音频下载、心跳、具体 PCM 编码及批次时长、会话数据的存储介质、语音门控方案、文字并发范围、按模式控制 `speak` 的方式，以及所有新增对象定义。配置持久化使用 SQLite 已确认。

## 2. 职责与依赖

| 部分 | 职责 |
| --- | --- |
| 外壳 | 界面、设备权限、采集、声道与采样率转换、播放、真实播放进度反馈 |
| `furica-orchestrator` | 配置与凭证加载、组件组装、HTTP 接入、运行资源管理、持久化和错误交付 |
| Executor | 业务会话与消息、模型和工具编排、执行规则、取消、已有播放调度 |
| adapters / local | 云端协议、ACP 执行适配和本地能力实现 |

编译依赖由 Orchestrator 指向 Executor 与所选能力实现，已有模块不反向依赖 Orchestrator。

Executor 已明确将配置、凭证、存储和设备职责交给编排层，见 [Executor 职责说明](../furica-executor/README.md#furica-executor)。Orchestrator 按需要组装能力，不复制 Executor 的主模型工具循环、历史维护、ACP 调度或 TTS 队列，也不新增万能模型管理器或可插拔传输框架。

## 3. 首期功能

### 3.1 启动与退出

- 准备数据目录、初始化或迁移配置 SQLite 数据库，读取配置，再准备绝对工作目录并加载凭证。
- 校验所选模型、采样率和资源限制，构造能力实现与 SessionManager。
- 加载本地数据，执行 Executor 已有的导入校验与中断状态归一化。
- 在回环地址启动 HTTP，提供健康和就绪状态。
- 进程退出时停止接入、关闭语音交付、清理 Executor 与 ACP 资源，并保存最终快照。

配置首期在启动时加载。供应商选择与运行中热切换不是同一个问题；本文建议先采用启动时选择，热更新暂列后续需求。

### 3.2 业务会话与查询

- 创建、列表、查询、重命名和归档业务会话。
- 查询消息、工具结果、ACP 上下文、执行状态与待回答问题。
- 对外返回供界面使用的投影，不直接将完整持久化快照作为 HTTP 响应。

Session、Message、Run 等业务对象直接复用 Executor，不在 Orchestrator 重建一套领域模型。数据库组织或 HTTP 投影不反向影响这些业务对象。

ACP 的准备、继续、回答、取消和关闭仍由现有主模型工具控制。Orchestrator 不增加绕过该约束的直接 ACP 操作接口。依据见 [编排层与执行边界](../furica-executor/README.md#main-model-execution-and-orchestrator-save-acknowledgement)。

### 3.3 文字交互

- 外壳不需要先打开麦克风或占用语音通道。
- Orchestrator 确保对应 Executor 运行实例可接收文字，再提交用户输入。
- 处理结果通过查询与事件交付，HTTP 接收成功不等于整轮模型或任务执行完成。
- 同一业务会话的输入有序进入已有编排，避免为文字和语音创建互相独立的主模型历史。

“文字独立”是外部行为要求，并不要求已有 Executor 内部完全不创建 VoiceSession。当前文字通过 `ExecutorHandle::text` 发送到活跃后端，Orchestrator 可研究复用 `Executor::start`、`wake`、状态订阅和 `text` 的组合。`wake` 成功仅表示控制动作已接收，必须等待实际 Active 或失败后再发送文字。依据见 [文字发送与状态检查](../furica-executor/src/orchestration/application/runtime/mod.rs)、[启动与组装](../furica-executor/src/orchestration/application/runtime/startup.rs)。

这条路径需要在新模块测试中验证连接失败、空闲关闭后重新唤醒、任务继续和切换场景；不能仅凭接口存在就认定整条链路已完成验证。

### 3.4 持续语音

- 开启时绑定一个业务会话和一个负责采集、播放及反馈的外壳。
- 通过 Orchestrator 内串行的占用检查与资源预留，保证并发开启也只有一个请求成功；初始化失败释放预留。
- 校验连续音频批次，并在背压允许时送入已有能力链路。
- 向通道所有者交付音频，接收真实播放进度；普通状态观察者不消费播放队列。
- 提供结束和打断控制；静音、唤醒等控制只在语义与所选 Executor 运行方式一致时提供。
- 正常关闭或失联超时后使旧通道失效，迟到的上传、下载和反馈不能作用于新通道。

通道结束不删除业务会话，不调用全局任务退出代替音频资源释放。通道关闭时是否允许中断正在生成的文字回复，仍须确认，见第 6 节。

## 4. HTTP 接入建议

本节是候选访问方式，不冻结 URL、状态码、请求字段或事件结构。

| 功能 | 建议访问方式 |
| --- | --- |
| 健康、就绪与可用交互能力 | 普通 HTTP 查询 |
| 会话管理与历史查询 | 普通 HTTP 请求 |
| 提交文字、开启/关闭语音、打断 | 普通 HTTP 请求 |
| 音频上行 | 连续的小批次二进制 HTTP 请求 |
| 音频下行 | 可携带播放归属信息的流式 HTTP 响应 |
| 播放进度反馈 | 普通 HTTP 请求 |
| 消息、执行与交互状态通知 | SSE |
| 外壳存活检测 | 周期性 HTTP 心跳 |

SSE 和音频流均属于 HTTP；首期不引入 WebSocket。音频数据使用二进制，避免把持续音频作为 Base64 塞进 JSON 事件。

### 上行

建议上传单声道 PCM16 小端音频，采样率在启动时按所选能力校验，并向外壳告知。建议批次约 100 ms，单请求先对应一个不超过 200 ms 的 Executor 音频帧；这些编码和时长仍待确认。

依据：Executor 要求采样率与配置一致，单帧非空且最长 200 ms，见 [AudioFrame 校验](../furica-executor/src/audio.rs)。Executor 默认 24 kHz，本地 SenseVoice 和 Silero 使用 16 kHz，不能默认把所有能力都当成 24 kHz 兼容，见 [Executor 配置](../furica-executor/src/config.rs)、[本地 ASR](../furica-local/README.md)、[VAD 输入](../furica-local/src/vad/mod.rs)。Orchestrator 不为兼容不同格式自行重采样或解码；不兼容的组装应在启动时拒绝。

同一通道建议一次只有一个上传请求在途。Orchestrator 需要区分已接受重试、未接受重试和冲突请求；同一批次携带不同音频应拒绝。仅在本通道存活期间提供有界去重，不承诺进程重启后重放音频。

接收成功的含义是已进入 Executor 输入队列，不是 VAD、识别或整轮处理成功；后续处理错误仍需通过状态交付。失败时不确认已接受，队列满返回明确背压。不能将“递增序号校验”当成完整去重方案，Executor 目前对重复序号直接报错，见 [Executor 输入入口](../furica-executor/src/orchestration/application/mod.rs)。

重试只针对当前批次；外壳不能无限积压新音频。重试预算耗尽、输入连续性无法确认或积压超限时关闭通道并提示，具体阈值待定。

### 下行与反馈

复用 Executor 的 PlaybackChunk、PlaybackState 与实际播放进度语义。HTTP 下行必须保留音频所属播放版本和播放项，不能只返回无法识别归属的裸字节流。具体封装待对象定义确认后设计；不把 HTTP 网络分块边界作为音频消息边界。

外壳实际播放后才上报进度。播放版本变化时停止并清空旧音频，即使旧数据稍后才到达也不能重新播放。Orchestrator 不把下载完成或丢弃音频伪装成播放完成。依据见 [播放契约](../furica-executor/src/playback.rs)、[播放校验与打断](../furica-executor/src/orchestration/application/runtime/playback.rs)。

下载连接恢复不能自动回放已交付音频。状态断线后可以重新查询；音频链路无法保证连续性时应明确失败并重开，而不是静默补播。

### 状态与失联

SSE 用于通知，不作为可靠事件日志。订阅滞后或重连后重新查询所需状态；不承诺重放完整事件历史。已有 SessionManager 广播也要求在 Lagged 后重读快照，见 [Executor 状态输出](../furica-executor/README.md#main-model-execution-and-orchestrator-save-acknowledgement)。

Orchestrator 建议用独立心跳判断语音所有者是否失联，避免把单次 HTTP 连接关闭等同于外壳退出。连接暂时失败保留占用至失联阈值，超过阈值释放；重新开启使用新的通道归属，旧请求失效。心跳周期与失联时长待确认。

回环服务仍应约束可访问的浏览器来源、Host 头和本机控制权限。建议由本机启动流程建立访问凭据，不引入用户账号系统；具体凭据交付和 CORS 规则随外壳启动方式设计，不开放任意来源。

## 5. 存储与生命周期

### 配置持久化：SQLite（已确认）

配置使用本地 SQLite 持久化，由 `furica-orchestrator` 负责数据库初始化、迁移、读取和写入。Executor 与能力模块继续接收编排层构造并传入的配置，不感知 SQLite。

配置写入通过事务提交，只有提交成功才报告保存成功；失败时返回明确错误。保存配置与运行中应用配置分别处理，写入数据库不自动表示已运行的组件完成热更新。首期仍建议在启动时加载并应用配置。

具体配置模型、表结构、默认值、首次初始化和迁移规则须先确认，本方案不提前定义字段。凭证的存储方式也不因配置使用 SQLite 而自动确定。

### 会话数据存储建议（待确认）

首期建议直接保存 Executor 已有、可序列化的 SessionData，采用本地 JSON 完整快照，避免在需求尚未要求索引查询时新增数据库表结构和映射模型。此存储选型尚待确认；后续数据规模需要数据库时，再在 Orchestrator 内替换存储实现。

保存流程沿用现有契约：

1. 先订阅 `changes()`，再取得初始快照。
2. 串行取得并保存一致快照。
3. 只有保存成功后，才把刚保存的同一快照传给 `acknowledge_saved`。
4. 保存期间的新变更进入下一次保存，不用更新后的快照冒充已保存值。
5. 退出清理完成后保存最终快照。

若会话数据采用上述 JSON 文件方案，保存采用同目录临时文件、写入与同步、替换及目录同步，确保可见性与所承诺的持久化语义一致；具体平台行为须验证。写盘失败不确认执行，限制重试并暴露保存失败状态，不能只记日志后继续声称执行已持久化。配置使用 SQLite 的确认不扩展到会话数据；会话存储方式仍待确认。

完整快照会随历史增长；实施时明确可支持的数据量与读取/保存成本。HTTP 历史查询采用分页投影，不能因为保存使用完整快照就将所有数据推给每个外壳。格式版本与迁移包装如有需要，也须先确认新对象定义。

依据见 [SessionData](../furica-executor/src/sessions/application/data.rs)、[保存确认](../furica-executor/src/sessions/application/manager.rs)、[编排层数据流](session-data-flow.md)。

### 生命周期分层

必须分别管理 Orchestrator 进程、Executor 内部运行、业务 Session 和对外语音通道。它们不以同一个 HTTP 连接作为生命周期。

尤其不能在外壳失联时直接调用 `ExecutorHandle::shutdown`：当前实现会调用共享 SessionManager 的 shutdown，Executor actor 自然退出也会执行相同清理。这还意味着“每个业务会话启动一个 Executor，随意销毁其中一个”不是已验证的安全组装方式，见 [Executor 退出路径](../furica-executor/src/orchestration/application/runtime/mod.rs)。

首期先验证单个受 Orchestrator 管理的交互运行路径。多份 Executor 共用 SessionManager 的退出隔离与多业务会话并发处理，在未有证据前不作为能力承诺。已保存多个业务会话与多个会话同时运行是不同需求。

## 6. 仅用现有模块时的关键适配点

### 6.1 纯文字与 speak

已有级联后端连接时固定注册 `speak`，没有公开的开关，见 [CascadedBackend::connect](../furica-executor/src/orchestration/application/cascade/mod.rs)。因此，文字入口不要求麦克风，并不自动保证后端不会请求播报。

候选方案是在 Orchestrator 内通过公开 TextModel 端口做请求策略适配：纯文字模式限制可用工具，语音模式保留原有播报能力。该方案须另行确认，并验证流校验、非法工具输出、续接材料来源及模式切换，不能仅靠提示词宣称强制禁用播报，更不能篡改工具结果、静默丢弃音频或伪造播放反馈。

在这个策略未确认和验证前，不把“纯文字模式完整可用”写成已解决，也不新增另一套模型历史与工具调度绕过 Executor。依据见 [公开 TextModel 端口](../furica-executor/src/text_model/ports.rs)与 [Executor 内部工具注册](../furica-executor/src/orchestration/application/tools/mod.rs)。

### 6.2 持续 PCM 与 VAD 边界

已有 CascadedBackend 拒绝裸 `VoiceCommand::Audio`，要求携带 SpeechActivity 的 InputAudio；Silero 是同步、有状态的推理实现，而 Executor 的 Vad 端口要求有界非阻塞。二者不能直接连接，见 [级联输入处理](../furica-executor/src/orchestration/application/cascade/worker.rs)、[Executor Vad 端口](../furica-executor/src/input/ports.rs)、[Silero 执行方式](../furica-local/src/vad/mod.rs)。

候选路径是在 Orchestrator 内组合已有公开 VoiceBackend / VoiceSession 接口：由有界、按序的输入工作过程执行 Silero，再把边界转换为级联后端已有输入，并交付现有 SpeechStarted / SpeechStopped 语义。这里的分帧与边界关联属于输入适配，不改变采样率、声道或编码。

这是需要先做能力验证的适配方案，不是已有功能。必须明确边界唯一来源、回溯音频保留、跨上传批次的 512 样本分帧、打断顺序、取消、尾部不足帧处理及状态重置。不能用上一帧推理结果冒充当前帧结果，不能在 Executor ingress actor 或 HTTP 执行线程直接做阻塞推理。

语音是否使用现有声纹授权门控尚未确认；人工激活和现有门控模式具有不同约束。采用 Orchestrator 内组合方案前应确认门控要求，不能无声绕过已有授权策略。若指定门控方式无法通过现有公开接口满足，应明确该组合不支持，不修改已有模块补洞。

### 6.3 通道结束与正在进行的文字

Executor 的结束、静音和打断有各自语义。结束会丢弃当前内部后端，打断会取消当前生成及等待输入；它们都不等价于仅断开外壳音频设备，见 [运行结束与命令处理](../furica-executor/src/orchestration/application/runtime/mod.rs)、[级联取消](../furica-executor/src/orchestration/application/cascade/worker.rs)。

因此需要确认：语音关闭或失联时，能否中断当前主模型回复，后续文字再恢复运行；还是必须保持当前文字生成不中断。后一要求不能在未验证接口能力前承诺。无论采用哪种策略，都保留已经保存的会话和历史，不补播旧音频。

## 7. DDD 目录建议

先按职责组织，不为目录对称新增领域对象、仓储 trait 或通用服务框架。候选目录如下，具体文件按对象确认与实现需要增设：

```text
furica-orchestrator/
  Cargo.toml
  README.md
  src/
    main.rs                         进程入口
    bootstrap/                      启动协调、凭证与组件组装、进程退出
    configuration/
      application/                  配置加载、校验与保存协调
      infrastructure/
        sqlite/                     配置数据库初始化、迁移与事务读写
    sessions/
      application/                  调用 Executor 会话用例、查询投影、保存协调
      infrastructure/
        http/                       会话与历史访问
        storage/                    已有 SessionData 的本地保存与加载
    interaction/
      application/                  文字接入、Executor 运行协调、事件分发
      infrastructure/
        http/                       文字、状态与控制访问
        executor/                       已有公开端口的编排层侧策略适配
    voice/
      application/                  占用、上传顺序与去重、交付、反馈及失联处理
      infrastructure/
        http/                       音频上传、下载、反馈与心跳访问
        input/                      候选 VAD 组合与有界工作执行
    infrastructure/
      http/                         监听、路由组装、共用访问校验和错误映射
  tests/                            本模块的行为与接入验证
```

业务 Session 仍归 Executor。Orchestrator 对语音占用和交付资源的规则，只有确有独立状态模型并经确认后才提取到相应 domain；此时不提前定义类型。

Orchestrator 的共用机制不反向依赖具体 HTTP 处理函数。HTTP 处理函数调用应用协调，Executor 与能力实现通过公开接口接入。测试与代码均放在新模块，不移动已有文件或测试。

## 8. 实施顺序与验收

1. **确认设计决策**：先解决第 6 节的文字播报、VAD/门控、通道结束策略和运行并发范围，再确认新增对象。
2. **验证公开接口组装**：仅在 Orchestrator 内验证文字激活、任务循环、输入边界、真实播放反馈和安全退出；发现不足时记录限制，不改既有模块。
3. **建立最小编排层**：SQLite 配置持久化、启动配置加载、单用户回环 HTTP、组件组装、会话查询和完整保存确认链路。
4. **接入文字**：完成无对外语音通道时的文字闭环及状态交付。
5. **接入持续语音**：唯一通道、小批次上传、有限重试与去重、VAD 输入适配、下行和反馈。
6. **完善恢复与退出**：失联回收、旧请求隔离、订阅滞后恢复、存储失败和最终清理。

验收关注实际行为，而不是仅检查路由存在：

- 并发开启语音只有一个成功；失败初始化和超时关闭能够释放占用。
- 未开启对外语音通道时，可以完成文字对话和主模型任务工具流程。
- 同一批音频重试不会重复送入 Executor，内容冲突被拒绝；断序和背压不被静默吞掉。
- HTTP 输入批次与 VAD 分帧边界不同时，语音边界仍保持正确顺序。
- 外壳按实际进度反馈；打断后旧音频与旧反馈不能影响后续播放。
- SSE 滞后后可查询恢复；断线不回放旧音频。
- 配置成功保存到 SQLite 后，重启可读取；事务失败不会报告保存成功，配置持久化不被误报为运行配置已更新。
- 保存失败不确认启动 Prepared Run，成功确认使用同一份已保存快照。
- 关闭音频通道不会误调用全局 shutdown，进程退出能完成最终清理和保存。
- 校验不改采样率、不操作音频设备、不新增直接 ACP 控制入口。
- 差异检查确认已有模块源码与公开接口未修改。

使用现有 trait 的测试替身和回环 HTTP 验证接入；本地模型只在相应能力验证中加载。真实模型效果、云端账号可用性与实际时延另行验收，不能由本机协议测试代替。
