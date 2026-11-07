//! Field-specific validation shared by configuration entry points.
use super::*;

pub(super) fn ensure(valid: bool, field: impl Into<String>, message: &'static str) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(Error::configuration(field, message))
    }
}

pub(super) fn validate(config: &OrchestratorConfig) -> Result<()> {
    let l = &config.limits;
    ensure(
        config.http.listen.ip().is_loopback(),
        "http.listen",
        "HTTP 监听地址必须是本机回环地址。",
    )?;
    ensure(
        config.http.token.is_empty()
            || (config.http.token.len() >= 32 && credentials::valid(&config.http.token)),
        "http.token",
        "独立 Orchestrator 的 HTTP 访问令牌至少需要 32 字节且不能含非法字符；桌面客户端可留空。",
    )?;
    ensure(
        config.workspace.is_absolute(),
        "workspace",
        "请选择工作区文件夹的绝对路径。",
    )?;
    ensure(
        (1..=4096).contains(&l.channel_capacity),
        "limits.channel_capacity",
        "通道容量须为 1–4096。",
    )?;
    ensure(
        (1..=1024 * 1024 * 1024).contains(&l.context_max_bytes),
        "limits.context_max_bytes",
        "上下文存储上限须为 1 字节至 1 GiB。",
    )?;
    ensure(
        config.http.allowed_origins.len() <= 32,
        "http.allowed_origins",
        "HTTP Origin 最多配置 32 项。",
    )?;
    for (i, origin) in config.http.allowed_origins.iter().enumerate() {
        ensure(
            valid_origin(origin),
            format!("http.allowed_origins[{i}]"),
            "请填写有效的 HTTP/HTTPS Origin，不要包含路径或通配符。",
        )?;
    }
    if let Some(acp) = &config.acp {
        ensure(
            acp.command.is_absolute(),
            "acp.command",
            "请选择 ACP 可执行文件的绝对路径。",
        )?;
        ensure(
            present(&acp.agent_id),
            "acp.agent_id",
            "请填写有效的 ACP Agent ID。",
        )?;
        ensure(
            acp.args.len() <= 128,
            "acp.args",
            "ACP 启动参数最多配置 128 项。",
        )?;
        for (i, arg) in acp.args.iter().enumerate() {
            ensure(
                arg.len() <= 8192,
                format!("acp.args[{i}]"),
                "单项 ACP 参数不能超过 8192 字节。",
            )?;
        }
        ensure(
            acp.auth_method.as_ref().is_none_or(|s| present(s)),
            "acp.auth_method",
            "已启用的 ACP 认证方式不能留空。",
        )?;
        for (field, value) in [
            ("acp.handshake_timeout_ms", acp.handshake_timeout_ms),
            ("acp.run_timeout_ms", acp.run_timeout_ms),
            ("acp.cancel_timeout_ms", acp.cancel_timeout_ms),
            ("acp.idle_timeout_ms", acp.idle_timeout_ms),
        ] {
            ensure(timeout(value), field, "ACP 超时须为 1–86400000 毫秒。")?;
        }
        runtime::validate_session_limits(&config.session_limits())?;
    }
    config.models.validate()?;
    let inference = config.models.enabled()
        || config
            .speech
            .as_ref()
            .is_some_and(|s| s.stt.is_some() || s.tts.is_some());
    if inference {
        ensure(
            timeout(l.inference_timeout_ms),
            "limits.inference_timeout_ms",
            "推理超时须为 1–86400000 毫秒。",
        )?;
        ensure(
            (1..=4 * 1024 * 1024).contains(&l.max_context_bytes),
            "limits.max_context_bytes",
            "推理上下文上限须为 1 字节至 4 MiB。",
        )?;
    }
    if config.models.enabled() {
        ensure(
            (1..=4096).contains(&l.max_history_messages),
            "limits.max_history_messages",
            "历史消息数须为 1–4096。",
        )?;
        ensure(
            l.max_output_tokens > 0,
            "limits.max_output_tokens",
            "最大输出 Token 数必须大于 0。",
        )?;
    }
    if let Some(speech) = &config.speech {
        speech.vad.validate()?;
        if let Some(stt) = &speech.stt {
            ensure(
                (1..=120_000).contains(&l.max_utterance_ms),
                "limits.max_utterance_ms",
                "最长识别音频须为 1–120000 毫秒。",
            )?;
            match stt {
                SttConfig::Sensevoice {
                    model_path,
                    tokens_path,
                } => {
                    ensure(
                        model_path.is_absolute(),
                        "speech.stt.model_path",
                        "请选择 SenseVoice ONNX 模型的绝对路径。",
                    )?;
                    ensure(
                        tokens_path.is_absolute(),
                        "speech.stt.tokens_path",
                        "请选择 SenseVoice 词表的绝对路径。",
                    )?;
                }
                SttConfig::Aliyun {
                    endpoint: url,
                    model,
                    api_key,
                }
                | SttConfig::Volcengine {
                    endpoint: url,
                    model,
                    api_key,
                    ..
                } => {
                    validate_speech("speech.stt", url, model, api_key, false)?;
                }
            }
            if let SttConfig::Volcengine { resource_id, .. } = stt {
                ensure(
                    present(resource_id),
                    "speech.stt.resource_id",
                    "请填写火山引擎 STT 资源 ID。",
                )?;
            }
        }
        if let Some(tts) = &speech.tts {
            ensure(
                (1..=120_000).contains(&l.max_generated_audio_ms),
                "limits.max_generated_audio_ms",
                "最长合成音频须为 1–120000 毫秒。",
            )?;
            let (url, model, voice, key) = match tts {
                TtsConfig::Aliyun {
                    endpoint,
                    model,
                    voice,
                    api_key,
                }
                | TtsConfig::Volcengine {
                    endpoint,
                    model,
                    voice,
                    api_key,
                    ..
                } => (endpoint, model, voice, api_key),
            };
            validate_speech(
                "speech.tts",
                url,
                model,
                key,
                matches!(tts, TtsConfig::Aliyun { .. }),
            )?;
            ensure(present(voice), "speech.tts.voice", "请填写 TTS 音色。")?;
            if let TtsConfig::Volcengine { resource_id, .. } = tts {
                ensure(
                    present(resource_id),
                    "speech.tts.resource_id",
                    "请填写火山引擎 TTS 资源 ID。",
                )?;
            }
        }
        if speech.stt.is_some() && config.models.enabled() {
            ensure(
                (5001..=300_000).contains(&l.heartbeat_timeout_ms),
                "limits.heartbeat_timeout_ms",
                "语音心跳超时须大于 5000 且不超过 300000 毫秒。",
            )?;
            ensure(
                (1..=32).contains(&l.upload_retry_limit),
                "limits.upload_retry_limit",
                "语音上传重试次数须为 1–32。",
            )?;
            ensure(
                (1..=30_000).contains(&l.upload_retry_window_ms),
                "limits.upload_retry_window_ms",
                "语音上传重试窗口须为 1–30000 毫秒。",
            )?;
        }
    }
    Ok(())
}

fn validate_speech(path: &str, url: &str, model: &str, key: &str, websocket: bool) -> Result<()> {
    ensure(
        provider_endpoint(url, websocket),
        format!("{path}.endpoint"),
        if websocket {
            "请填写有效的 WSS 接入地址；WS 仅支持本机回环地址。"
        } else {
            "请填写有效的 HTTPS 接入地址；HTTP 仅支持本机回环地址。"
        },
    )?;
    ensure(
        present(model),
        format!("{path}.model"),
        "请填写语音模型 ID。",
    )?;
    ensure(
        credentials::valid(key),
        format!("{path}.api_key"),
        "请直接填写有效的 API Key，不能留空或包含换行。",
    )
}
