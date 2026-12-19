use super::{column, path_text};
use crate::{
    Error, Result,
    configuration::application::{SpeechConfig, SttConfig, TtsConfig, VadSettings},
};
use rusqlite::{Connection, params};

pub(super) fn write(db: &Connection, config: Option<&SpeechConfig>) -> Result<()> {
    let Some(config) = config else {
        return Ok(());
    };
    let vad = &config.vad;
    db.execute(
        "INSERT INTO configuration_speech(id,speech_threshold,silence_threshold,min_speech_ms,min_silence_ms)
        VALUES(1,?1,?2,?3,?4)",
        params![vad.speech_threshold, vad.silence_threshold, vad.min_speech_ms, vad.min_silence_ms],
    ).map_err(|_| Error::storage())?;
    match &config.stt {
        None => {}
        Some(SttConfig::Sensevoice {
            model_path,
            tokens_path,
        }) => {
            db.execute(
                "INSERT INTO configuration_stt(id,provider,model_path,tokens_path) VALUES(1,'sensevoice',?1,?2)",
                params![path_text(model_path)?, path_text(tokens_path)?],
            ).map_err(|_| Error::storage())?;
        }
        Some(SttConfig::Aliyun {
            endpoint,
            model,
            api_key,
        }) => {
            db.execute(
                "INSERT INTO configuration_stt(id,provider,endpoint,model,api_key) VALUES(1,'aliyun',?1,?2,?3)",
                params![endpoint, model, api_key],
            ).map_err(|_| Error::storage())?;
        }
        Some(SttConfig::Volcengine {
            endpoint,
            model,
            api_key,
            resource_id,
        }) => {
            db.execute(
                "INSERT INTO configuration_stt(id,provider,endpoint,model,api_key,resource_id)
                VALUES(1,'volcengine',?1,?2,?3,?4)",
                params![endpoint, model, api_key, resource_id],
            )
            .map_err(|_| Error::storage())?;
        }
    }
    match &config.tts {
        None => {}
        Some(TtsConfig::Aliyun {
            endpoint,
            model,
            voice,
            api_key,
        }) => {
            db.execute(
                "INSERT INTO configuration_tts(id,provider,endpoint,model,voice,api_key)
                VALUES(1,'aliyun',?1,?2,?3,?4)",
                params![endpoint, model, voice, api_key],
            )
            .map_err(|_| Error::storage())?;
        }
        Some(TtsConfig::Volcengine {
            endpoint,
            model,
            voice,
            api_key,
            resource_id,
        }) => {
            db.execute(
                "INSERT INTO configuration_tts(id,provider,endpoint,model,voice,api_key,resource_id)
                VALUES(1,'volcengine',?1,?2,?3,?4,?5)",
                params![endpoint, model, voice, api_key, resource_id],
            ).map_err(|_| Error::storage())?;
        }
    }
    Ok(())
}

pub(super) fn read(db: &Connection) -> Result<Option<SpeechConfig>> {
    let stt = read_stt(db)?;
    let tts = read_tts(db)?;
    let mut statement = db
        .prepare("SELECT * FROM configuration_speech WHERE id=1")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    let Some(row) = rows.next().map_err(|_| Error::storage())? else {
        if stt.is_some() || tts.is_some() {
            return Err(Error::config());
        }
        return Ok(None);
    };
    Ok(Some(SpeechConfig {
        stt,
        tts,
        vad: VadSettings {
            speech_threshold: column(row, "speech_threshold")?,
            silence_threshold: column(row, "silence_threshold")?,
            min_speech_ms: column(row, "min_speech_ms")?,
            min_silence_ms: column(row, "min_silence_ms")?,
        },
    }))
}

fn read_stt(db: &Connection) -> Result<Option<SttConfig>> {
    let mut statement = db
        .prepare("SELECT * FROM configuration_stt WHERE id=1")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    let Some(row) = rows.next().map_err(|_| Error::storage())? else {
        return Ok(None);
    };
    Ok(Some(match column::<String>(row, "provider")?.as_str() {
        "sensevoice" => SttConfig::Sensevoice {
            model_path: column::<String>(row, "model_path")?.into(),
            tokens_path: column::<String>(row, "tokens_path")?.into(),
        },
        "aliyun" => SttConfig::Aliyun {
            endpoint: column(row, "endpoint")?,
            model: column(row, "model")?,
            api_key: column(row, "api_key")?,
        },
        "volcengine" => SttConfig::Volcengine {
            endpoint: column(row, "endpoint")?,
            model: column(row, "model")?,
            api_key: column(row, "api_key")?,
            resource_id: column(row, "resource_id")?,
        },
        _ => return Err(Error::config()),
    }))
}

fn read_tts(db: &Connection) -> Result<Option<TtsConfig>> {
    let mut statement = db
        .prepare("SELECT * FROM configuration_tts WHERE id=1")
        .map_err(|_| Error::storage())?;
    let mut rows = statement.query([]).map_err(|_| Error::storage())?;
    let Some(row) = rows.next().map_err(|_| Error::storage())? else {
        return Ok(None);
    };
    Ok(Some(match column::<String>(row, "provider")?.as_str() {
        "aliyun" => TtsConfig::Aliyun {
            endpoint: column(row, "endpoint")?,
            model: column(row, "model")?,
            voice: column(row, "voice")?,
            api_key: column(row, "api_key")?,
        },
        "volcengine" => TtsConfig::Volcengine {
            endpoint: column(row, "endpoint")?,
            model: column(row, "model")?,
            voice: column(row, "voice")?,
            api_key: column(row, "api_key")?,
            resource_id: column(row, "resource_id")?,
        },
        _ => return Err(Error::config()),
    }))
}
