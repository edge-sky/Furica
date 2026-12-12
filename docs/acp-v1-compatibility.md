# ACP V1 基础兼容

> 历史设计记录。当前 Session 建模、编排层数据边界和公开入口以 [Session 数据流](session-data-flow.md) 为准；ACP 实现已迁至 furica-adapters。

验证日期：2026-10-18。范围为 Furica 作为 ACP client 的基础执行链路，使用 stdio 接入外部 agent。
`Cargo.lock` 锁定 `agent-client-protocol 3.3.0`、`agent-client-protocol-schema 1.11.0`；SDK 版本号与线上 `protocolVersion: 1` 分别表示库版本和协议版本。

## 支持范围

| 协议能力 | 当前行为 | 验证入口 |
| --- | --- | --- |
| `initialize` | 请求 V1，发送 `clientInfo`；拒绝不支持的返回版本；未声明的可选能力按不支持处理 | `v1_negotiation_rejects_unsupported_versions_and_authentication_before_opening` |
| 能力声明 | 文件读写、终端执行、终端认证均关闭；只声明 form elicitation，不声明 URL elicitation 或 session 扩展 | `v1_agent.py` 检查真实初始化报文 |
| `authenticate` | 仅调用配置指定且 agent 已公布的 agent 类型认证；无 `type` 按 agent 类型处理；拒绝终端认证，不自动选择登录方式 | 认证成功、未知 ID、终端类型和 `auth_required` 场景 |
| `session/new` | 传绝对路径 `cwd` 和空 `mcpServers`；保存远端 ID；支持关闭的连接可以复用 | 严格协议夹具及 OpenCode 接入冒烟 |
| `session/prompt` | 文本输入；同一 session 多轮串行；接收流式输出并汇总文本 | 原有多轮测试及 stop reason 场景 |
| `session/request_permission` | 按原请求返回选项；未知 session 返回 cancelled；取消时主动回答待处理权限请求 | permission、foreign-permission、cancel-permission 场景 |
| `elicitation/create` | 仅支持活动轮次、session 范围的 form；通过原请求返回答案 | 原有 permission + elicitation 多轮测试 |
| `session/cancel` | 发通知并等待原 prompt 结束；继续接收取消期间输出；保留实际 stop reason；未确认则中断连接 | cancel、cancel-end-turn、ignore-cancel 场景 |
| `session/close` | 只有 agent 公布 close 能力时才发送；未支持时通过释放专属进程结束连接 | 两种能力组合 × 显式关闭、shutdown、输入断开、idle、活动轮次关闭与 shutdown |
| 超时和异常 | 限制握手、建会话、执行与取消等待；提问等待暂停执行预算；不把进程崩溃报告为成功 | 超时、崩溃及原有问题等待预算测试 |
| 未实现请求 | 处理链末尾返回 JSON-RPC `-32601`，避免 SDK 为动态 session handler 暂存请求而一直等待 | unsupported 文件请求后继续完成原 prompt |

所有协议转换继续位于 `furica-executor/src/tasks/infrastructure/acp.rs`；此次未修改领域对象、执行端口和 SQLite 格式。

## 本轮修正

1. 将所有关闭出口的 capability 判断收拢到 `close_remote_session`，修复建会话后取消及空闲 shutdown 路径越过能力检查的问题。
2. 区分 agent 和 terminal 认证，避免把 terminal 方法 ID 交给 `authenticate`。
3. 为未实现请求增加明确错误响应，避免 SDK 的 session 消息重试队列无限等待。
4. 初始化补充客户端名称与版本。
5. 修正原 Python 夹具混用缓冲 `readline` 和 `select` 导致的取消竞态，并检查 permission/elicitation 的实际返回值。

## 验证命令

```sh
cargo test -p furica-executor --locked
cargo test --workspace --locked
cargo clippy -p furica-executor --all-targets --locked -- -D warnings
```

默认测试使用 Python 3 夹具，不调用外部模型服务。`v1_agent.py` 保存客户端往返记录，测试检查发送顺序、参数和禁止调用的方法。

真实 agent 冒烟单独启用，经过生产 `AcpExecutor`，只执行初始化、建会话和关闭，不发送模型 prompt：

```sh
FURICA_ACP_COMMAND=opencode FURICA_ACP_ARGS='["acp","--pure"]' \
  cargo test -p furica-executor --locked --test behavior \
  acp::external_v1_agent_opens_and_closes -- --ignored --nocapture
```

若需要协议认证，可另设 `FURICA_ACP_AUTH_METHOD`，值必须是 agent 公布的 agent 类型认证 ID。

本次已在 OpenCode **1.18.21** 上通过上述会话接入检查；测试运行时将 XDG 配置、数据、缓存、状态目录放入临时目录，关闭自动更新、模型列表拉取、外部插件和 LSP 下载。OpenCode 启动需要监听本机端口，须在允许 loopback 监听的环境运行。

这项结果只覆盖该版本的握手、会话建立和进程释放；不等同于真实模型执行、多轮工具调用或其他 agent 的兼容保证。

## 尚未接入的可选能力

文件系统和终端 client 方法、富内容 prompt、MCP server 配置、`session/resume` / `session/list`、模式和配置操作、URL elicitation、终端登录均未在本轮扩展。进度保留现有规则：只转发活动轮次内的更新，忽略 thought，只将文本追加到摘要；不保存完整会话展示状态。Executor 重启将未完成运行标为 Interrupted。当前版本按需通过 `session/load` 读取详情，见 [ACP 生命周期](acp-lifecycle.md)。

此处“基础兼容”表示上述明确范围，不表示实现全部 V1 可选能力或通过官方完整一致性认证。

## 协议依据

- [V1 初始化与能力协商](https://agentclientprotocol.com/protocol/v1/initialization)：未声明能力视为不支持，初始化建议提供客户端信息。
- [V1 认证](https://agentclientprotocol.com/protocol/v1/authentication)：无类型默认 agent；禁止把 terminal 方法用于 `authenticate`。
- [V1 会话建立与关闭](https://agentclientprotocol.com/protocol/v1/session-setup)：调用 close 前必须检查 agent 能力。
- [V1 执行轮次](https://agentclientprotocol.com/protocol/v1/prompt-turn)：取消后等待原 prompt 结束，并处理待回答权限请求。
- [OpenCode ACP 接入方式](https://opencode.ai/docs/acp/)及 [CLI 环境配置](https://opencode.ai/docs/cli/)：stdio 启动参数及测试隔离设置。
