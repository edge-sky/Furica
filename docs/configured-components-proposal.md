# 基于配置的实例管理与热更新方案

> 历史设计记录。当前任务入口与模块边界以 [Orchestrator / Executor 任务边界](orchestrator-executor-task-refactor.md) 和根目录 Architecture 为准；文中旧语音运行时和显式 Session 输入接口已移除。

日期：2026-10-26。

状态：用户于本对话确认执行，已按本文职责划分实施。下文保留设计推导；具体入口和已验证行为见第 10 节及 furica-orchestrator README。

## 1. 已确认的方向

- 在 `furica-orchestrator` 的 `infrastructure` 下新增组件，统一管理基于配置实例化的对象。
- `PUT /configuration` 保存配置时自动触发重新实例化。
- 提供显式 reload 入口，供直接修改 SQLite 或提示词文件后调用；不增加数据库轮询和文件监听。
- 更新允许中断正在执行的推理、语音和 ACP 任务，不等待业务自然结束。
- 本轮按已确认方案实施，不修改 Executor 或适配器的能力契约。

## 2. 当前结构与调整原因

| 当前事实 | 代码证据 | 拟调整方式 |
| --- | --- | --- |
| `OrchestratorConfig` 是可序列化配置，负责默认值和校验 | [配置定义](../furica-orchestrator/src/configuration/application/mod.rs)，`OrchestratorConfig` | 保留纯配置数据，不加入模型客户端或运行任务 |
| `bootstrap::assemble` 创建模型、STT/TTS、ACP 和 backend | [启动装配](../furica-orchestrator/src/bootstrap/mod.rs)，`assemble` | 将装配实现迁入新的基础设施组件 |
| `Components` 定义在 facade，只保留 backend、Agent 绑定和语音控制 | [Orchestrator 定义](../furica-orchestrator/src/facade/application/mod.rs)，`Components` | 迁入基础设施组件，显式持有基础能力与对应配置 |
| Orchestrator 分别持有配置、Components 和会话运行状态 | [Orchestrator 定义](../furica-orchestrator/src/facade/application/mod.rs)，`Orchestrator`、`OrchestratorState` | 配置和实例通过同一份资源访问；会话运行状态仍归 Orchestrator |
| Executor 和 SessionManager 已取得自己的 backend、Agent 与限制参数 | [会话运行时](../furica-orchestrator/src/facade/application/lifecycle.rs)，`start_runtime`、`rebuild_sessions` | 更新时停止并重建相关运行状态，不能只替换实例引用 |
| PUT 当前只保存 SQL 并返回需要重启 | [HTTP 接口](../furica-orchestrator/src/facade/http/mod.rs)，`PUT /configuration` 分支 | 改为调用 Orchestrator 的统一更新用例 |

## 3. 职责与文件组织

新增目录建议为 `furica-orchestrator/src/infrastructure/components/`。

```text
infrastructure/components/
  mod.rs       Components、ComponentManager 及当前资源访问
  build.rs     根据 OrchestratorConfig 和数据目录创建整套候选实例
```

| 部分 | 职责 |
| --- | --- |
| `configuration/application` | 配置数据、默认值、配置及派生参数校验 |
| `infrastructure/components` | 实例创建、当前资源持有、替换、取消令牌及资源释放 |
| `infrastructure/sqlite` | 配置和业务记录持久化，保留现有事务实现 |
| `facade/application` | 更新用例编排、暂停业务接入、中断任务、保存状态、重建会话运行时 |
| `facade/http` | 解析请求，调用更新或 reload 用例，返回实际结果 |
| `bootstrap` | 准备目录、锁、配置数据库，调用统一构建入口，启动 Orchestrator 与 HTTP |

新组件依赖现有配置定义、Executor 能力接口和具体 adapters/local 实现，不反向依赖 Orchestrator 或 HTTP。Executor 不依赖新组件。沿用具体类型组合，不增加通用注册表、动态类型容器或新的领域模型。

## 4. 对象扩展建议

### 4.1 Components：同一份配置对应的一组资源

迁移并扩展现有 `Components`，建议持有以下内容；字段默认不对 crate 外公开。

| 内容 | 建议类型 | 用途 |
| --- | --- | --- |
| 对应配置 | `OrchestratorConfig` | 作为本组实例的唯一运行配置来源 |
| 已渲染提示词 | `Option<String>` | 保证一次性调用与 backend 使用同一版提示词 |
| 基础模型客户端 | `Option<Arc<dyn TextModel>>` | 提供单次模型调用，并供 backend 共享 |
| STT、TTS 客户端 | `Option<Arc<dyn Stt>>`、`Option<Arc<dyn Tts>>` | 统一持有并供 backend 共享 |
| 会话 backend | `Option<Arc<dyn VoiceBackend>>` | 保留当前模型、语音及 VAD 组合方式 |
| ACP 绑定 | `Vec<AgentBinding>` | 包含对应执行器与工作区绑定，复用现有类型 |
| 语音控制 | 现有 `Arc<AtomicBool>`、`bool` | 保留 speech_enabled 与 voice_available 语义 |
| 本组资源的取消令牌 | `CancellationToken` | 单次调用使用子令牌；切换时取消本组任务 |

这里的“一组资源”表示配置与实例绑定关系固定，不表示所有内部运行状态都不可变。语音开关、客户端内部锁仍按原有实现工作。

基础能力与 backend 持有相同的 Arc，不重复创建模型客户端。VAD 包含流式分段状态，继续按连接创建，组件管理其配置和构建入口，不在多个连接间共享一份分段状态。依据：[VAD 连接创建](../furica-orchestrator/src/infrastructure/audio/mod.rs)，`VadBackend::connect`。

### 4.2 ComponentManager：整组资源的管理入口

建议只持有两项状态：

- 当前 `Arc<Components>`，通过读写锁访问。
- 串行更新锁，覆盖“读取候选配置、构建、业务切换、持久化、发布”完整流程。

建议提供当前资源读取、候选资源构建、发布候选资源及关闭资源的方法。候选资源复用 `Components`，不再新增 Candidate、Registry、Provider 等包装类型。

Orchestrator 不再单独持有可热更新的 `config`。请求开始时取得一份 Components，整次操作从中读取配置和客户端，避免先取得新配置、后取得旧客户端。

Components 只在 Orchestrator 内部受控使用；对外业务入口必须经过 Orchestrator 的接入检查。仅有 Arc 替换无法阻止持有旧引用的调用方继续启动请求，因此不能把任意资源句柄作为不受限制的公共 API。

### 4.3 Orchestrator：业务状态与切换协调

Orchestrator 持有 ComponentManager；继续持有 SessionManager、Executor 运行任务、语音租约、交付接收器和 SessionStore。

Orchestrator 负责停止业务任务，ComponentManager 负责实例生命周期。组件管理器不调用 Orchestrator 的私有方法、不持有 Orchestrator 引用，也不自行解释业务会话。

## 5. 统一更新流程

建议保留两个外部入口，复用 Orchestrator 内部同一条应用流程：

| 入口 | 候选配置来源 | 是否写入配置表 |
| --- | --- | --- |
| `PUT /configuration` | 请求体 | 成功应用前事务保存 |
| `POST /configuration/reload`，路径待确认 | 当前 SQLite | 不重写配置表 |

显式 reload 即使配置内容相同，也重新读取提示词及当前进程环境中的凭证并构建实例。不以配置相等为由跳过，避免遗漏文件变化。它无法取得其他进程后来设置的环境变量。

步骤建议如下：

1. 获取更新锁，再读取候选配置。并发 PUT/reload 按同一顺序执行。
2. 校验配置及热更新边界，读取提示词和必要凭证，构建完整候选 Components。此时旧任务仍可执行；候选实例构造不主动发起推理或 ACP 业务任务。
3. 在 Orchestrator 的业务接入边界暂停新任务，设置暂不可用状态。健康查询和更新状态查询仍可返回。业务请求启动与更新切换共用同一个串行边界，防止检查后又启动旧任务。
4. 取消旧资源令牌，关闭旧语音通道，停止 Executor 与 ACP 任务。执行有时限的清理；不依靠 Arc 引用计数完成主动取消。
5. 将最终消息、任务和中断状态写入现有会话存储，再释放旧连接。候选资源失败或放弃时也必须清理。
6. 准备新的 SessionManager 等运行状态。首版切换后回到未选中会话状态，不自动重放输入或恢复已中断任务。
7. PUT 事务保存候选配置；reload 跳过保存。在业务接入仍暂停的边界内，发布整组 Components 和已准备好的运行状态，再恢复接入。发布动作本身不再进行文件读取、网络调用或异步构建。
8. 返回实际应用结果。HTTP 成功必须发生在切换完成后，不能在 SQL 保存后提前返回成功。

“允许立即切换”解释为主动中断旧业务，不等待业务自然完成；候选实例加载和任务清理仍需要时间。构建阶段暂时同时持有新旧资源，需接受该阶段本地模型内存占用的增加。

SQL 事务和内存发布不是一个跨介质原子事务。上述顺序将内存发布收敛为无异步 I/O 的替换；若提交 SQL 后进程退出，下次启动从已提交配置重建。若发现中断前准备不足，不能以提前返回成功掩盖。

## 6. 失败与会话语义

| 失败阶段 | 处理建议 |
| --- | --- |
| 校验、提示词读取、凭证读取、本地模型或客户端构建失败 | 清理候选实例；不干扰旧任务；PUT 不保存配置 |
| 旧任务清理或最终状态落库失败 | 不发布新资源，不提交 PUT 配置；已中断任务不恢复；Orchestrator 保持不可接入并报告失败 |
| 新运行状态准备或 PUT 保存失败 | 不发布新资源；已中断任务不恢复；保留旧资源供后续重建，不冒充旧服务一直正常运行 |
| 显式 reload 失败 | 保留当前运行资源；外部已修改的 SQL 保持原样，明确报告“保存配置尚未应用” |
| 旧资源无法确认已停止 | 不向用户报告更新成功，不让新旧 ACP 执行器同时承接业务 |

失败后的重新尝试必须能在“业务已停止但旧资源仍被持有”的状态下重建，不能依赖已取消的 SessionManager 或已 shutdown 的执行器重新工作。

保留已有业务会话及历史，不自动重试被中断的模型或 ACP 操作。旧语音通道失效，客户端需要重新建立通道。

跨模型的历史续接不属于实例替换本身：当前 Executor 会校验 continuation 的来源，来源不兼容会拒绝调用，见 [请求校验](../furica-executor/src/text_model/application.rs)，`validate_request`。首版建议保留该校验，不修改历史或自动转译专有 continuation；不兼容时提示客户端创建新会话。同一模型更新后的历史也仍受新的上下文上限约束。

## 7. 配置生效范围建议

保留当前 JSON 与 SQLite 字段组织，不在本轮迁移配置格式。将“保存配置”和“当前生效配置”在语义上区分，尤其是外部直接修改 SQL 的场景。

| 配置 | 首版建议 |
| --- | --- |
| `model`、`speech`、`acp` | 重建整组实例后生效；支持能力增加和移除 |
| `system-prompt.toml` | 每次应用重新读取、替换变量；未配置模型时沿用不读取的行为 |
| 推理、连接、空闲超时，模型上下文/输出限制，语音时长，ACP 会话/任务/问题限制，心跳和上传重试参数 | 随资源和会话运行状态更新 |
| `http.listen`、`http.token`、`http.allowed_origins`、`workspace` | 首版作为启动参数，变化时拒绝本次在线应用并返回需要重启的字段 |
| `limits.channel_capacity`、`limits.context_max_bytes` | 首版作为启动参数；分别涉及 Orchestrator 公共事件通道、HTTP 并发额度和持久化存储对象 |

启动参数边界依据：[HTTP 持有状态](../furica-orchestrator/src/facade/http/mod.rs)，`Access`、`serve`；[Orchestrator 通道及存储创建](../furica-orchestrator/src/facade/application/mod.rs)，`Orchestrator::new`。这些参数并非理论上不能热更，只是不由本次能力实例替换自动覆盖。

PUT 若混合修改启动项和运行项，建议整体拒绝且不保存，不做部分应用。显式 reload 若发现启动项与当前进程不一致，拒绝应用并报告需要重启；已经发生的外部 SQL 改动不撤销。是否另外提供“仅保存下次启动配置”不在本轮增加。

组件构建成功只证明本地配置、文件与构造过程通过，不证明云端账号有效；成功应用后真实调用仍可能失败。沿用现有调用错误处理，不在 reload 中隐式发送计费请求。

## 8. 对一次性请求的支持

新组件保留独立 TextModel 引用后，Orchestrator 内部可按以下路径复用：

```text
Orchestrator 接入检查
→ 取得当前 Components
→ 用其中的模型、提示词、限制和取消子令牌
→ 调用现有 text_model::generate
→ 返回完整结果
```

业务调用不查询 SQLite、不重新实例化客户端。更新时取消该资源的令牌，旧请求收到取消结果。本文只准备资源访问能力，不顺带增加一次性请求 HTTP 接口或新的请求/响应对象。

## 9. 实施顺序与验证

1. 迁移 Components 与启动装配逻辑到 infrastructure/components，先保持启动行为一致。
2. 增加 ComponentManager，消除 Orchestrator 中独立运行配置与实例的双重来源，接入统一业务启动边界。
3. 实现暂停接入、取消与落库、运行状态准备、资源发布及失败后重试路径。
4. PUT 接入统一应用流程，增加显式 reload，区分数据库配置与运行配置。
5. 更新 Orchestrator README、架构说明和相关现有测试。

验证重点：新模型实例实际接收后续请求；同组配置与实例一致；运行中的模型、语音和 ACP 被取消且不重放；能力添加/移除；提示词同配置 reload；并发更新与业务启动竞态；构建、落库和清理失败；重复 reload 和失败后重试；启动项拒绝；跨模型 continuation 保持既有保护。

使用本地模型替身、回环 HTTP 服务及可控执行器验证，不依赖真实云端账号或发送外部业务请求。本轮实现与运行验证结果以提交时的执行记录为准；真实本地 Silero 与云端账号不在回环测试范围内。

## 10. 已采用的设计与验证

- 目录采用 `infrastructure/components`，包含 Components、ComponentManager 和共享构建入口。
- 首版整体重建，切换后解除会话选择，由客户端重新选择；不自动恢复旧任务。
- 第 7 节启动参数变化时整体拒绝 PUT、不保存；错误码为 `restart_required`，message 指出首先检测到的变化字段。
- 显式入口为 `POST /configuration/reload`，成功返回 `applied:true, restart_required:false`。
- `GET /configuration` 读取 SQL；`GET /configuration/active` 返回最近一次成功发布的配置。
- PUT 成功返回 `saved:true, applied:true, restart_required:false`；失败走现有错误结构。
- ConfigStore 由 Orchestrator 统一持有，HTTP 不再另持一份配置存储。
- Orchestrator 更新工作由独立 Tokio 任务持有，调用方断开不取消正在执行的应用流程。
- 新增 `tests/hot_reload.rs`，验证实际模型请求、提示词、SQL 重载、取消、并发和故障恢复。

自动更新、显式 reload 和允许中断旧任务已经确认，无需再次确认。


本次验证：Orchestrator 库及上述八个集成目标共 43 项通过，1 项真实 Silero 测试沿用忽略设置；
对应目标 Clippy（`-D warnings`）、workspace cargo check、格式及 diff 空白检查通过。
全量测试仍受既有 credentials 目标的未接入接口编译错误阻塞，未在本轮扩展为凭证明文存储改造。
