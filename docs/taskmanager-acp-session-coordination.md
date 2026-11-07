# TaskManager：按会话管理 ACP session、执行轮次与提问

> 历史设计记录：数据库边界与交付方式以 [当前数据流](session-data-flow.md) 为准，本文旧快照/存储接口不再适用。

> 历史设计记录。当前 Session 建模、编排层数据边界和公开入口以 [Session 数据流](session-data-flow.md) 为准；ACP 实现已迁至 furica-adapters。

- 日期：2026-10-17
- 状态：已实施
- 范围：`furica-executor::tasks` 与 `orchestration` 的任务集成；不包含具体 ACP agent 实现。

## 1. 三个生命周期

| 概念 | 含义 | 生命周期 |
| --- | --- | --- |
| 会话 | 当前 base model 执行所依赖的上下文 | 上下文创建至结束 |
| ACP session | 外部 agent 的连续工作上下文 | 可跨多轮 prompt 执行 |
| 执行轮次 | 向 ACP session 发送一次 prompt 后的执行过程 | 接受请求至本轮停止 |

```text
会话
 ├─ ACP session A
 │   ├─ 执行轮次 1
 │   └─ 执行轮次 2
 └─ ACP session B
     └─ 执行轮次 1
```

一个会话可以绑定多个 ACP session；一个 ACP session 只属于一个会话。同一 ACP session
内串行执行，不同 session 受 `TaskLimits.max_sessions` 限制。

`conversation_id` 复用 `Actor.epoch`，在 `Actor::end()` 时轮换。它只表示真实上下文的
生命周期；复用旧 ID 不会被当作恢复了 base model 上下文。

## 2. 职责边界

TaskManager 负责：

- 创建、查询和关闭 ACP session，维护与 `conversation_id` 的绑定。
- 向指定 session 提交执行轮次，处理排队、取消和超时。
- 接收 ACP 的进度、轮次结果和问题。
- 保存待回答问题，把答案送回对应的 ACP 请求。
- 持久化 session、轮次和问题；进程重启后标记中断。
- 通过 `TaskEvent` 发布执行事实。

会话编排负责：

- 维护 base model 的上下文（`CascadeWorker` 的 history）。
- 将 ACP 反馈写入所属会话，决定何时触发推理。
- 执行模型工具调用，并把问题转问用户。

上下文只维护一份。`tasks` 不复制完整对话历史，只保存执行事实与绑定关系。

## 3. 双向问答

```text
用户提出需求
    ↓
base model 调用 start_task
    ↓
TaskManager 创建 ACP session 并提交第一轮
    ↓
ACP agent 通过 session/request_permission 或 elicitation/create 提问
    ↓
TaskManager 登记 TaskQuestion，发布 QuestionAsked
    ↓
base model 判断上下文
    ├─ 足够：answer_task_question(action=submit)
    └─ 不足：向用户询问 → 用户回答 → answer_task_question
    ↓
TaskManager 通过原 ACP 请求句柄回传答案
    ↓
ACP agent 继续执行，本轮结束后发布 RunFinished
```

两类返回保持区分：

- **执行中的提问**：保留原 JSON-RPC 请求和响应句柄，答案经 `SessionInput::Answer`
  返回，不额外启动一轮 prompt。
- **一轮结束后的普通消息**：`RunFinished` 写入会话；模型需要继续交互时调用
  `continue_task`，在同一 ACP session 上提交下一轮。

提问只由明确的协议请求识别，不依赖文本中的问号。权限决策与普通信息询问分别用
`TaskQuestionKind::Permission` 和 `TaskQuestionKind::Elicitation` 表达。

## 4. 领域模型

```rust
pub struct AcpSessionRecord {
    pub id: Uuid,                    // 本地 ID
    pub conversation_id: Uuid,
    pub remote_session_id: Option<String>,
    pub state: AcpSessionState,
    pub workspace: PathBuf,
    pub created_at_ms: u64,
    pub last_activity_ms: u64,
    pub error: Option<String>,
}

pub struct TaskRun {
    pub id: Uuid,
    pub acp_session_id: Uuid,        // 本地 session ID
    pub request_key: String,         // "{conversation_id}:{call_id}"
    pub prompt: String,
    pub state: TaskRunState,
    pub summary: String,
    pub error: Option<String>,
    pub stop_reason: Option<String>,
    pub created_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
}

pub enum TaskQuestionKind {
    Permission {
        title: String,
        summary: Option<String>,
        options: Vec<PermissionOption>,
    },
    Elicitation {
        message: String,
        schema: Value,
    },
}

pub struct TaskQuestion {
    pub id: Uuid,
    pub run_id: Uuid,
    pub conversation_id: Uuid,
    pub acp_session_id: Uuid,
    pub kind: TaskQuestionKind,
    pub state: QuestionState,
    pub answer: Option<TaskAnswer>,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub resolved_at_ms: Option<u64>,
}

pub enum TaskAnswer {
    Submit { content: Value },       // 权限选项 ID / elicitation 表单对象
    Decline,
    Cancel,
}
```

`TaskRecord` 已演进为 `TaskRun`；“执行结果”和“长期 session”不再共用一个生命周期。

## 5. 状态与超时

```text
ACP session: Opening -> Ready -> Closing -> Closed
                         \-> Disconnected

执行轮次: Queued -> Running -> Completed / Failed / Cancelled / Interrupted

问题: Pending -> Answered / Declined / Cancelled / Expired
```

不增加“等待用户”和“等待模型”两套执行状态。存在 `Pending` 问题就表示该轮正在等待输入。

超时归属：

| 超时 | 归属 | 默认 |
| --- | --- | --- |
| ACP handshake / session/new | `AcpConfig.handshake_timeout` | 15s |
| 单轮 prompt | `AcpConfig.run_timeout` | 600s |
| 取消/关闭确认 | `AcpConfig.cancel_timeout` | 5s |
| 空闲 session 回收 | `AcpConfig.idle_timeout` | 1800s |
| 等待问题回答 | `TaskLimits.question_timeout` | 300s |

问题超时不消耗 `run_timeout`：问题等待期间 executor 暂停本轮的执行预算，答复或超时后
继续计时。超时由 TaskManager 标记 `Expired`，并通过原请求发送 `Cancel`，不会静默批准。

调度默认值：`TaskLimits.max_sessions = 4`、`max_runs = 32`。一个 ACP session 对应一个
agent 进程；轮次在 session 内串行，跨 session 并行。

## 6. 模型工具

| 工具 | 用途 |
| --- | --- |
| `start_task` | 创建 ACP session，并提交第一轮执行 |
| `continue_task` | 在原 ACP session 提交下一轮 prompt |
| `get_task_status` | 获取 session、轮次和待回答问题 |
| `answer_task_question` | 提交、拒绝或取消指定问题 |
| `cancel_task_run` | 取消当前执行轮次，不关闭 session |
| `close_task` | 结束 ACP session，释放进程 |

`conversation_id` 由编排注入，模型只提供 `session_id` / `question_id` 和内容。
TaskManager 在工具路径上校验对象属于当前会话；跨会话写操作和状态读取返回明确错误。
编排层从 `TaskEvent::QuestionAsked` 看到问题后，也可以用同一个 `TaskManager::answer`
兜底回答。

工具结果只表示“已受理”，不表示“已完成”。模型必须等待 `RunFinished` 或查询状态后
才能陈述结果。

## 7. 事件与上下文

`TaskEvent`：

- `SessionChanged(AcpSessionRecord)`：session 生命周期。
- `RunChanged { conversation_id, run }`：轮次状态；终态进入模型。
- `Progress { conversation_id, run_id, update }`：只给编排层展示，不进入模型。
- `QuestionAsked { conversation_id, question }`：进入所属会话。
- `QuestionResolved { conversation_id, run_id, question_id, state }`：所有终态都清理待投递问题；
  问题已经投递时，将处理结果送入所属会话。
- `Error { ... }`：编排层诊断。

编排按 `conversation_id == epoch` 过滤。旧会话的事件只进编排层和持久化，不进入当前模型。
问题优先于普通结果投递；原始 `SessionUpdate` 永不进入模型，避免 token 膨胀和把 agent
输出提升为指令。

`TaskUpdate` 的 JSON 形状：

```json
{"kind":"run","session_id":"...","run_id":"...","state":"completed","summary":"...","stop_reason":"end_turn"}
{"kind":"question","session_id":"...","run_id":"...","question_id":"...","question":{...}}
{"kind":"question_resolved","run_id":"...","question_id":"...","state":"expired"}
```

连接时用 `recent_runs_for_conversation(conversation_id, 8)` 构造 `TaskContext`；
在存储层先按所属会话过滤，再取最近记录。其他会话及旧版迁移记录不会进入当前上下文。
投递问题前再次检查当前快照，丢弃已处理或过期的问题，避免事件队列处理顺序导致重复询问。

## 8. 生命周期与异常规则

- 取消一轮不等于关闭 session。取消确认后 session 仍为 `Ready`，可继续 `continue_task`；
  取消未确认时该轮标记 `Interrupted`，session 进入 `Disconnected` 并释放连接。
- 等待回答使用独立超时；重复、过期、跨会话回答在接触 ACP 请求前失败。
- 当前会话存在待回答问题时暂停语音空闲关闭，由问题期限决定何时过期；问题处理后
  重新计算语音空闲时间。其他会话的问题不会阻止当前会话关闭，显式结束仍取消待回答问题。
- 没有活跃 base model 通道时，问题只保留在本会话，不转发到其他会话。
- 会话结束（`detach_conversation`）后不再接受新轮次；未处理问题取消；已经接受的
  运行中及排队轮次可以继续到停止，队列清空后释放 ACP session。
- 进程重启后：非终态 session 标记 `Disconnected`，非终态轮次标记 `Interrupted`，
  `Pending` 问题标记 `Cancelled`；不自动重放 prompt。
- 旧版 `tasks` 表在打开存储时一次性迁移为“已关闭 session + 中断/终态 run”，
  `conversation_id = nil`，只作为只读历史出现在 `recent_runs` 中。

## 9. DDD 落点

```text
tasks/
  domain.rs          AcpSessionRecord、TaskRun、TaskQuestion、TaskAnswer 及状态规则
  ports.rs           TaskExecutor、SessionInput、ExecutionEvent
  application/
    mod.rs           TaskLimits、TaskManager 导出
    manager.rs       调度、问答、取消、恢复与会话绑定
  infrastructure/
    acp.rs           ACP 长连接、多轮 prompt、permission/elicitation、超时
    sqlite.rs        session、run、question 快照与旧表迁移

orchestration/
  application/runtime/       会话归属、反馈入上下文、工具调用
  application/runtime/tools.rs
  application/tools.rs       工具声明
```

`tasks` 不依赖 `orchestration`；ACP 类型只出现在 `infrastructure/acp.rs`。

## 10. 实施决策

- **协议超时在 executor，问答超时在 manager。** ACP 的 handshake/run/cancel/idle
  需要直接操作 prompt future 和连接，放在 `AcpExecutor`；问题状态和回答路径归
  TaskManager。
- **已接受轮次继续执行。** 会话结束后拒绝新轮次，但排队的轮次属于结束前已接受的工作，
  会继续执行并在队列清空后关闭 session。
- **权限与 elicitation 统一为问题。** 删除旧的 `PermissionPolicy` / `InteractivePermissions`
  专用通道；编排层通过 `TaskEvent` + `TaskManager::answer` 兜底。权限选项仍按 ACP
  advertised options 校验。
- **未知 stop reason 视为 `Failed`**，保留 `stop_reason`，不把一轮失败升级为连接中断。
- **原始进度不进入模型。** 只有终态 run、问题、超时/取消的问题状态进入上下文。
- **不做跨重启 resume。** `session/load`/`session/resume` 需要 agent 能力和 workspace
  一致性，另行设计。

## 11. 验证

- `tests/behavior/main.rs`：用 fake executor 覆盖多轮复用、问题回答、问题超时、
  取消后继续、会话 detach、幂等与跨会话隔离。
- `tests/behavior/orchestration.rs`：用真实 Executor actor 验证会话历史隔离、问题独立期限、
  所有终态清理、投递前状态检查，以及用户回答经模型工具返回原问题。
- `tests/behavior/acp.rs` 与 `tests/fixtures/scripted_agent.py`：真实 ACP 协议冒烟，
  覆盖 `session/new`、多轮 prompt、`session/request_permission`、`elicitation/create`、
  轮次取消、问题等待期间暂停执行预算，以及 `session/close`。
- `tests/fixtures/v1_agent.py`：严格检查 V1 初始化报文、能力门控、认证顺序、
  stop reason、取消确认、待处理权限取消、超时、进程退出和未实现方法的错误响应。
- 可选真实 agent 冒烟及范围见 [ACP V1 基础兼容](acp-v1-compatibility.md)。
- `tasks::application::manager` 单元测试：重启恢复。
- `tasks::infrastructure::sqlite` 单元测试：旧 `tasks` 表迁移且不重复。
- `cargo test --workspace --locked`、`cargo clippy -p furica-executor --all-targets`。

## 12. 明确不做

- 不在 `tasks` 里复制 base model history，也不新建并行 `TaskSession` 聚合。
- 不把 ACP 原始 `SessionUpdate` 全量送入模型。
- 不复用一个 ACP 进程承载多个 session。
- 不实现跨重启的 ACP session resume。
- 不为 elicitation 引入完整 JSON Schema 校验器；只校验对象、字段大小和扁平值类型。
- 不把 ACP 输出提升为 system instruction。
