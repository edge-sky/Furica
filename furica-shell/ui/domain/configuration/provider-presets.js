// Creation defaults only; saved providers keep their own editable configuration.
// Official endpoint references: docs/model-configuration.md#供应商预设
export const providerPresets = {
  openai: { name: "OpenAI", base_url: "https://api.openai.com/v1", protocol: "openai_responses" },
  anthropic: { name: "Anthropic", base_url: "https://api.anthropic.com/v1", protocol: "anthropic", version: "2023-06-01" },
  gemini: { name: "Gemini", base_url: "https://generativelanguage.googleapis.com/v1beta/openai", protocol: "openai_compatible" },
  deepseek: { name: "DeepSeek", base_url: "https://api.deepseek.com", protocol: "openai_compatible" },
  qwen: { name: "通义千问（北京）", base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1", protocol: "openai_compatible" },
  moonshot: { name: "Moonshot", base_url: "https://api.moonshot.cn/v1", protocol: "openai_compatible" },
  zhipu: { name: "智谱", base_url: "https://open.bigmodel.cn/api/paas/v4", protocol: "openai_compatible" },
  siliconflow: { name: "硅基流动", base_url: "https://api.siliconflow.cn/v1", protocol: "openai_compatible" },
};
