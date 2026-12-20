# Furica

Furica 是一款 macOS 桌面 AI 助手。在同一段对话里，你可以用语音描述需求，用文字补充代码或文件名，再把任务交给 Agent。

![Furica 开启语音输入时的对话界面，使用示例消息](assets/conversation.png)

## 架构

![Furica 架构图。上层为用户输入与事件，中层为 Router，下层为 Executor 与 UI。](assets/architecture.png)

## 主要功能

- **随时接话**。开启语音后，Furica 会在你停顿时识别语音。你可以直接开口打断朗读，也可以随时暂停收音。
- **与 Agent 协作**。从官方目录接入 ACP Agent，或手动添加本地程序。Agent 请求权限或需要补充信息时，你可以在对话中直接答复。
- **事件驱动**。Router 根据用户输入、任务状态变化和播放反馈，调度任务并更新对话界面。

## 从源码启动

在 macOS 13 或更高版本上安装 Xcode 命令行工具、Rust、Node.js 和 npm。在仓库根目录运行以下命令。

```sh
cd furica-shell
npm ci
npm run dev
```

首次启动后，打开「设置」，添加文本供应商和模型，在「模型选择」中指定默认文本模型，点击「保存并应用」。如需语音输入，在「语音能力」中配置语音识别。


