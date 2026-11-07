//! Provider catalog and model selection owned by Orchestrator configuration.
use super::{endpoint, present, ten_seconds, timeout};
use crate::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const PURPOSES: [&str; 6] = [
    "reply",
    "route",
    "clarify",
    "summary",
    "description_judgment",
    "description",
];

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsConfig {
    pub providers: Vec<ProviderConfig>,
    pub default: Option<ModelReference>,
    pub overrides: BTreeMap<String, ModelReference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelReference {
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelProtocol {
    OpenaiCompatible,
    OpenaiResponses,
    Anthropic,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: ModelProtocol,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "ten_seconds")]
    pub connect_timeout_ms: u64,
    #[serde(default = "super::default_anthropic_version")]
    pub version: String,
    pub models: Vec<ModelConfig>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub id: String,
    #[serde(default = "super::default_token_field")]
    pub max_tokens_field: String,
    #[serde(default)]
    pub supports_reasoning_effort: bool,
    #[serde(default)]
    pub supports_reasoning: bool,
    #[serde(default)]
    pub supports_adaptive_thinking: bool,
    #[serde(default)]
    pub supports_thinking_budget: bool,
}

impl ProviderConfig {
    pub fn endpoint(&self) -> String {
        let path = match self.protocol {
            ModelProtocol::OpenaiCompatible => "chat/completions",
            ModelProtocol::OpenaiResponses => "responses",
            ModelProtocol::Anthropic => "messages",
        };
        format!("{}/{path}", self.base_url.trim_end_matches('/'))
    }
}

impl ModelsConfig {
    pub fn selected(&self, purpose: &str) -> Option<&ModelReference> {
        self.overrides.get(purpose).or(self.default.as_ref())
    }

    pub fn resolve(&self, reference: &ModelReference) -> Option<(&ProviderConfig, &ModelConfig)> {
        let provider = self.providers.iter().find(|p| p.id == reference.provider)?;
        let model = provider.models.iter().find(|m| m.id == reference.model)?;
        Some((provider, model))
    }

    pub fn enabled(&self) -> bool {
        self.default.is_some()
    }

    pub fn validate(&self) -> Result<()> {
        use super::validation::ensure;
        ensure(
            self.providers.len() <= 128,
            "models.providers",
            "供应商数量不能超过 128 个。",
        )?;
        ensure(
            self.overrides.is_empty() || self.default.is_some(),
            "models.default",
            "请先选择默认文本模型，再设置用途模型。",
        )?;
        let mut providers = HashSet::new();
        for (i, p) in self.providers.iter().enumerate() {
            let path = format!("models.providers[{i}]");
            ensure(
                present(&p.id) && providers.insert(&p.id),
                format!("{path}.id"),
                "供应商 ID 必须填写且不能重复。",
            )?;
            ensure(
                present(&p.name),
                format!("{path}.name"),
                "请填写供应商名称，且不要包含控制字符。",
            )?;
            ensure(
                endpoint(&p.base_url) && !p.base_url.contains('?'),
                format!("{path}.base_url"),
                "请填写有效的 HTTPS Base URL；HTTP 仅支持本机回环地址，地址不能含用户信息、查询参数或片段。",
            )?;
            ensure(
                super::credentials::valid(&p.api_key),
                format!("{path}.api_key"),
                "请直接填写有效的 API Key，不能留空或包含换行。",
            )?;
            ensure(
                timeout(p.connect_timeout_ms),
                format!("{path}.connect_timeout_ms"),
                "连接超时须为 1–86400000 毫秒。",
            )?;
            ensure(
                present(&p.version),
                format!("{path}.version"),
                "请填写有效的 API 版本。",
            )?;
            ensure(
                p.models.len() <= 256,
                format!("{path}.models"),
                "每个供应商最多配置 256 个模型。",
            )?;
            let mut models = HashSet::new();
            for (j, m) in p.models.iter().enumerate() {
                let path = format!("{path}.models[{j}]");
                ensure(
                    present(&m.id) && models.insert(&m.id),
                    format!("{path}.id"),
                    "请填写模型 ID，同一供应商内不能重复。",
                )?;
                ensure(
                    matches!(
                        m.max_tokens_field.as_str(),
                        "max_tokens" | "max_completion_tokens"
                    ) && (p.protocol == ModelProtocol::OpenaiCompatible
                        || m.max_tokens_field == "max_completion_tokens"),
                    format!("{path}.max_tokens_field"),
                    "输出 Token 字段与当前协议不匹配。",
                )?;
                for (valid, field) in [
                    (
                        !m.supports_reasoning_effort
                            || p.protocol == ModelProtocol::OpenaiCompatible,
                        "supports_reasoning_effort",
                    ),
                    (
                        !m.supports_reasoning || p.protocol == ModelProtocol::OpenaiResponses,
                        "supports_reasoning",
                    ),
                    (
                        !m.supports_adaptive_thinking || p.protocol == ModelProtocol::Anthropic,
                        "supports_adaptive_thinking",
                    ),
                    (
                        !m.supports_thinking_budget || p.protocol == ModelProtocol::Anthropic,
                        "supports_thinking_budget",
                    ),
                ] {
                    ensure(
                        valid,
                        format!("{path}.{field}"),
                        "此模型能力不适用于当前响应协议。",
                    )?;
                }
            }
        }
        if let Some(reference) = &self.default {
            ensure(
                self.resolve(reference).is_some(),
                "models.default",
                "默认模型已不存在，请重新选择。",
            )?;
        }
        for (purpose, reference) in &self.overrides {
            let path = format!("models.overrides.{purpose}");
            ensure(
                PURPOSES.contains(&purpose.as_str()),
                &path,
                "不支持此文本模型用途。",
            )?;
            ensure(
                self.resolve(reference).is_some(),
                path,
                "用途模型已不存在，请重新选择。",
            )?;
        }
        Ok(())
    }
}
