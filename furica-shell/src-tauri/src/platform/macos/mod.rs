mod files;
pub use files::select_path;

use furica_executor::playback::{PlaybackChunk, PlaybackPosition};
use serde_json::Value;
use std::ffi::{CString, c_char};

unsafe extern "C" {
    fn furica_audio_start(diagnostic: *mut u8, capacity: i32) -> i32;
    fn furica_audio_stop();
    fn furica_audio_pause_capture(paused: i32) -> i32;
    fn furica_audio_capture_paused() -> i32;
    fn furica_audio_generation(generation: u64);
    fn furica_audio_read(output: *mut u8, capacity: i32) -> i32;
    fn furica_audio_report(output: *mut u8, capacity: i32) -> i32;
    fn furica_audio_play(
        samples: *const i16,
        count: i32,
        rate: u32,
        generation: u64,
        item: *const c_char,
        index: u32,
        played: u32,
    ) -> i32;
}

/// Unique owner of the native engine. Constructed only under ShellState's gate.
/// All FFI buffers remain alive for the synchronous call; Swift copies scheduled PCM.
pub struct MacAudio;

impl MacAudio {
    pub fn pause_capture(paused: bool) -> Result<(), String> {
        if unsafe { furica_audio_pause_capture(i32::from(paused)) } == 0 {
            Ok(())
        } else {
            Err("语音采集不可用，请重新开启语音".into())
        }
    }

    pub fn capture_paused() -> bool {
        unsafe { furica_audio_capture_paused() != 0 }
    }

    pub fn start() -> Result<Self, String> {
        let mut diagnostic = [0_u8; 8192];
        match unsafe { furica_audio_start(diagnostic.as_mut_ptr(), diagnostic.len() as i32) } {
            0 => Ok(Self),
            code => {
                let end = diagnostic
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(diagnostic.len());
                if end > 0 {
                    return Err(String::from_utf8_lossy(&diagnostic[..end]).into_owned());
                }
                Err(format!(
                    "音频启动失败，原生层未返回诊断信息（状态码 {code}）"
                ))
            }
        }
    }

    pub fn generation(&self, generation: u64) {
        unsafe { furica_audio_generation(generation) }
    }

    pub fn capture(&self) -> Result<Vec<u8>, String> {
        let mut bytes = vec![0; 3200];
        let count = unsafe { furica_audio_read(bytes.as_mut_ptr(), bytes.len() as i32) };
        if count < 0 {
            return Err("音频设备变更、系统休眠或采集队列溢出，请重新开启语音".into());
        }
        bytes.truncate(count as usize);
        Ok(bytes)
    }

    pub fn play(&self, chunk: &PlaybackChunk) -> Result<(), String> {
        if chunk.samples.is_empty() {
            return Ok(());
        }
        let item = CString::new(chunk.position.item_id.as_str()).map_err(|_| "无效的音频条目")?;
        let count = i32::try_from(chunk.samples.len()).map_err(|_| "音频过长")?;
        let result = unsafe {
            furica_audio_play(
                chunk.samples.as_ptr(),
                count,
                chunk.sample_rate,
                chunk.generation,
                item.as_ptr(),
                chunk.position.content_index,
                chunk.position.played_ms,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err("音频播放失败或播放队列溢出".into())
        }
    }

    pub fn report(&self) -> Result<Option<(u64, PlaybackPosition)>, String> {
        let mut bytes = vec![0; 8192];
        let count = unsafe { furica_audio_report(bytes.as_mut_ptr(), bytes.len() as i32) };
        if count < 0 {
            return Err("音频设备不可用".into());
        }
        if count == 0 {
            return Ok(None);
        }
        let value: Value =
            serde_json::from_slice(&bytes[..count as usize]).map_err(|_| "无效的播放反馈")?;
        let invalid = || "无效的播放反馈".to_owned();
        Ok(Some((
            value["generation"].as_u64().ok_or_else(invalid)?,
            PlaybackPosition {
                item_id: value["item_id"].as_str().ok_or_else(invalid)?.into(),
                content_index: value["content_index"]
                    .as_u64()
                    .and_then(|v| v.try_into().ok())
                    .ok_or_else(invalid)?,
                played_ms: value["played_ms"]
                    .as_u64()
                    .and_then(|v| v.try_into().ok())
                    .ok_or_else(invalid)?,
            },
        )))
    }
}

impl Drop for MacAudio {
    fn drop(&mut self) {
        unsafe { furica_audio_stop() }
    }
}
