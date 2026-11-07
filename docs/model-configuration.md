# 模型配置

文本配置使用供应商 1:n 模型目录，默认激活模型独立选择；STT/TTS 各自保留一个独立配置，VAD 固定使用内置 Silero。
配置定义与校验见 [models.rs](../furica-orchestrator/src/configuration/application/models.rs)，装配见 [components](../furica-orchestrator/src/infrastructure/components/build.rs)。

```json
{
  "models": {
    "providers": [
      {
        "id": "main",
        "name": "主供应商",
        "base_url": "https://provider.example/v1",
        "protocol": "openai_compatible",
        "api_key": "your-provider-api-key",
        "models": [
          { "id": "general" },
          { "id": "fast", "max_tokens_field": "max_tokens" }
        ]
      }
    ],
    "default": { "provider": "main", "model": "general" },
    "overrides": {
      "route": { "provider": "main", "model": "fast" }
    }
  },
  "speech": {
    "stt": {
      "provider": "sensevoice",
      "model_path": "/models/sensevoice.onnx",
      "tokens_path": "/models/tokens.txt"
    },
    "tts": null
  }
}
```

供应商 `id` 是稳定引用，名称可改；Shell 自动分配 ID。模型 `id` 是发送给服务端的模型标识，在同一供应商内唯一。
同品牌的不同账号、地址或协议可建立多条供应商配置。明文 API Key 和连接超时属于供应商，模型只保存 ID 与能力参数。
`base_url` 包含 API 版本前缀，结尾斜杠可省略；Orchestrator 分别追加 `chat/completions`、`responses` 或 `messages`。
保留自定义网关路径，不自动添加第二个 `/v1`；不接受 URL 内嵌凭证、query 或 fragment。

| 协议 | 模型能力参数 |
| --- | --- |
| `openai_compatible` | `max_tokens_field`（默认 `max_completion_tokens`，也可为 `max_tokens`）、`supports_reasoning_effort` |
| `openai_responses` | `supports_reasoning` |
| `anthropic` | `supports_adaptive_thinking`、`supports_thinking_budget`；供应商 `version` 默认 `2023-06-01` |

能力开关默认关闭；它们表示已知协议能力，不会主动发起探测请求。供应商 `connect_timeout_ms` 默认 10000。

`default: null` 表示不激活文本模型。可以先保存供应商和模型，稍后单独选择默认模型；不因目录顺序自动激活。
存在用途覆盖时必须同时设置默认模型。默认和覆盖必须引用目录中存在的供应商和模型。
用途键为 `reply`、`route`、`clarify`、`summary`、`description_judgment`、`description`；缺省时使用全局默认。
所有已添加的供应商须填写自己的 API Key；只装配当前默认和用途覆盖引用的模型，不从环境变量读取凭证。

仅修改 `models` 并保存时，先校验、构建、读取提示词，再事务保存和发布；旧任务持有原模型直到结束，后续任务使用新选择。
保存失败不发布候选，也不改变旧任务或就绪状态。模型和选择在任务提交时固定，任务内部多轮调用不切换模型，执行记录也使用提交时的来源。
STT/TTS、ACP 或其他运行参数变更，以及显式 reload，仍走整体重建流程并停止原有任务。

`isolation_scope` 已取消。Orchestrator 从供应商 ID、协议、地址、模型和协议设置自动形成续接来源；密钥不进入来源标识。
历史通用消息保留，跨模型时移除不兼容的协议专属续接数据及依赖它的推理摘要。Executor 和适配器继续校验来源。

配置持久化使用结构化 SQLite 表，直接映射现有配置类型。版本 4 的 JSON 字段配置在首次打开时事务迁移为版本 5；
仅接受 `models.providers`、明文 `api_key` 和 HTTP `token` 结构，更早的单模型或环境变量引用配置不兼容。会话与任务表不迁移、不删除。

本地能力通过 `furica_local::onnx::load_file/load_bytes` 共用 CPU Session 加载。VAD 和 SenseVoice 已接入；本地 TTS 预留此入口，当前没有可激活的具体实现。

## 供应商预设

Shell 的“供应商预设”用于初始化下一次“添加供应商”的草稿，默认选项为“自定义”。预设目录位于
`furica-shell/ui/domain/configuration/provider-presets.js`，仅填写现有供应商字段，不增加持久化字段。
选择预设不修改已有供应商；添加后名称、地址、协议及 API 版本均可继续编辑。同一预设可以多次添加，每条配置有独立 ID。
API Key、模型 ID 与模型能力参数仍须手动填写，不自动激活模型；保存继续使用现有字段校验与 Orchestrator 配置流程。

以下地址与协议依据厂商官方文档核对（2026-11-07），Base URL 不含最终请求路径：

| 供应商 | Base URL | 默认协议 | 官方依据 |
| --- | --- | --- | --- |
| OpenAI | `https://api.openai.com/v1` | `openai_responses` | [Developer quickstart](https://developers.openai.com/api/docs/quickstart) |
| Anthropic | `https://api.anthropic.com/v1` | `anthropic`，版本 `2023-06-01` | [API overview](https://platform.claude.com/docs/en/api/overview) |
| Gemini | `https://generativelanguage.googleapis.com/v1beta/openai` | `openai_compatible` | [OpenAI compatibility](https://ai.google.dev/gemini-api/docs/openai) |
| DeepSeek | `https://api.deepseek.com` | `openai_compatible` | [首次调用 API](https://api-docs.deepseek.com/zh-cn/) |
| 通义千问（北京） | `https://dashscope.aliyuncs.com/compatible-mode/v1` | `openai_compatible` | [Base URL 总览](https://help.aliyun.com/zh/model-studio/base-url) |
| Moonshot | `https://api.moonshot.cn/v1` | `openai_compatible` | [快速开始](https://platform.kimi.com/docs/overview) |
| 智谱 | `https://open.bigmodel.cn/api/paas/v4` | `openai_compatible` | [OpenAI API 兼容](https://docs.bigmodel.cn/cn/guide/develop/openai/introduction) |
| 硅基流动 | `https://api.siliconflow.cn/v1` | `openai_compatible` | [快速上手](https://docs.siliconflow.cn/cn/userguide/quickstart) |

OpenAI 如需 Chat Completions，可在添加后修改协议。Gemini 使用厂商提供的 OpenAI 兼容入口。
通义千问预设采用北京地域仍可使用的 DashScope 通用域名；其他地域或业务空间专属域名须按账号修改 Base URL，并使用匹配地域的 API Key。
