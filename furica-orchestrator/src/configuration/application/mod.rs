pub mod credentials;
pub mod models;
mod validation;
pub use models::{ModelConfig, ModelProtocol, ModelReference, ModelsConfig, ProviderConfig};
pub mod prompts;
pub mod runtime;
mod voice;
pub use voice::VadSettings;

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::PathBuf, time::Duration};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorConfig {
    pub http: HttpConfig,
    pub workspace: PathBuf,
    #[serde(default)]
    pub models: ModelsConfig,
    pub speech: Option<SpeechConfig>,
    pub acp: Option<AcpConfig>,
    #[serde(default)]
    pub limits: RuntimeLimits,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConfig {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub allowed_origins: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechConfig {
    pub stt: Option<SttConfig>,
    pub tts: Option<TtsConfig>,
    #[serde(default)]
    pub vad: VadSettings,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum SttConfig {
    Sensevoice {
        model_path: PathBuf,
        tokens_path: PathBuf,
    },
    Aliyun {
        endpoint: String,
        model: String,
        #[serde(default)]
        api_key: String,
    },
    Volcengine {
        endpoint: String,
        model: String,
        #[serde(default)]
        api_key: String,
        resource_id: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum TtsConfig {
    Aliyun {
        endpoint: String,
        model: String,
        voice: String,
        #[serde(default)]
        api_key: String,
    },
    Volcengine {
        endpoint: String,
        model: String,
        voice: String,
        #[serde(default)]
        api_key: String,
        resource_id: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpConfig {
    pub command: PathBuf,
    pub agent_id: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub auth_method: Option<String>,
    #[serde(default = "fifteen_seconds")]
    pub handshake_timeout_ms: u64,
    #[serde(default = "ten_minutes")]
    pub run_timeout_ms: u64,
    #[serde(default = "five_seconds")]
    pub cancel_timeout_ms: u64,
    #[serde(default = "thirty_minutes")]
    pub idle_timeout_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeLimits {
    pub channel_capacity: usize,
    pub inference_timeout_ms: u64,
    pub max_history_messages: usize,
    pub max_context_bytes: usize,
    pub max_output_tokens: u32,
    pub max_utterance_ms: u64,
    pub max_generated_audio_ms: u64,
    pub max_acp_sessions: usize,
    pub max_runs: usize,
    pub question_timeout_ms: u64,
    pub heartbeat_timeout_ms: u64,
    pub upload_retry_limit: u32,
    pub upload_retry_window_ms: u64,
    pub context_max_bytes: u64,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            channel_capacity: 128,
            inference_timeout_ms: 60_000,
            max_history_messages: 128,
            max_context_bytes: 256 * 1024,
            max_output_tokens: 4096,
            max_utterance_ms: 30_000,
            max_generated_audio_ms: 60_000,
            max_acp_sessions: 4,
            max_runs: 32,
            question_timeout_ms: 300_000,
            heartbeat_timeout_ms: 15_000,
            upload_retry_limit: 3,
            upload_retry_window_ms: 2000,
            context_max_bytes: 64 * 1024 * 1024,
        }
    }
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8765))
}
fn default_token_field() -> String {
    "max_completion_tokens".into()
}
fn default_anthropic_version() -> String {
    "2023-06-01".into()
}
fn five_seconds() -> u64 {
    5000
}
fn ten_seconds() -> u64 {
    10000
}
fn fifteen_seconds() -> u64 {
    15000
}
fn ten_minutes() -> u64 {
    600_000
}
fn thirty_minutes() -> u64 {
    1_800_000
}

fn present(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 8192 && !value.chars().any(char::is_control)
}
fn endpoint(value: &str) -> bool {
    provider_endpoint(value, false)
}
fn provider_endpoint(value: &str, websocket: bool) -> bool {
    if !present(value) || value.contains('#') {
        return false;
    }
    let Ok(uri) = value.parse::<hyper::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return false;
    }
    let host = authority.host().trim_matches(['[', ']']);
    let local = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let (secure, insecure) = if websocket {
        ("wss", "ws")
    } else {
        ("https", "http")
    };
    uri.scheme_str() == Some(secure) || (local && uri.scheme_str() == Some(insecure))
}

impl OrchestratorConfig {
    pub fn validate(&self) -> Result<()> {
        validation::validate(self)
    }
    pub fn session_limits(&self) -> furica_executor::sessions::SessionLimits {
        furica_executor::sessions::SessionLimits {
            max_acp_sessions: self.limits.max_acp_sessions,
            max_runs: self.limits.max_runs,
            question_timeout: Duration::from_millis(self.limits.question_timeout_ms),
        }
    }
}

fn valid_origin(value: &str) -> bool {
    let Some((scheme, authority)) = value.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https")
        && !authority.is_empty()
        && authority.len() <= 512
        && !authority
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@' | '*'))
}

fn timeout(value: u64) -> bool {
    value > 0 && value <= 86_400_000
}
