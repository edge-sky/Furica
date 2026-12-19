#![cfg(feature = "sensevoice")]

use std::path::Path;

use furica_executor::{
    audio::AudioFrame,
    stt::{Stt, Utterance},
};
use furica_local::{SileroVad, VadConfig, VadEvent, asr::SenseVoiceStt};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

fn pcm(path: impl AsRef<Path>) -> Vec<i16> {
    let mut wav = hound::WavReader::open(path).unwrap();
    assert_eq!(wav.spec().sample_rate, 16_000);
    assert_eq!(wav.spec().channels, 1);
    assert_eq!(wav.spec().bits_per_sample, 16);
    wav.samples().collect::<Result<_, _>>().unwrap()
}

fn utterance(pcm: &[i16]) -> Utterance {
    Utterance {
        sample_rate: 16_000,
        frames: pcm
            .chunks(512)
            .enumerate()
            .map(|(i, samples)| AudioFrame {
                sample_rate: 16_000,
                sequence: i as u64,
                samples: samples.to_vec(),
            })
            .collect(),
    }
}

fn model() -> SenseVoiceStt {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("model");
    for (name, hash) in [
        (
            "sensevoice-small.int8.onnx",
            "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
        ),
        (
            "sensevoice-tokens.txt",
            "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
        ),
    ] {
        assert_eq!(
            format!(
                "{:x}",
                Sha256::digest(std::fs::read(root.join(name)).unwrap())
            ),
            hash
        );
    }
    SenseVoiceStt::from_files(
        root.join("sensevoice-small.int8.onnx"),
        root.join("sensevoice-tokens.txt"),
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "requires the pinned local SenseVoice model downloaded per model/README.md"]
async fn official_int8_matches_independent_native_fbank_onnx_reference() {
    let model = model();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for (file, text) in [
        ("sensevoice-zh.wav", "开饭时间早上9点至下午5点。"),
        (
            "sensevoice-en.wav",
            "The tribal chieftain called for the boy and presented him with 50 pieces of code.",
        ),
        ("sensevoice-zh.wav", "开饭时间早上9点至下午5点。"),
    ] {
        assert_eq!(
            model
                .transcribe(utterance(&pcm(root.join(file))), CancellationToken::new())
                .await
                .unwrap(),
            text
        );
    }
}

#[tokio::test]
#[ignore = "requires both pinned Silero and SenseVoice models"]
async fn real_vad_segments_speech_before_final_recognition_and_ignores_silence() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut vad =
        SileroVad::from_file(root.join("model/silero_vad.onnx"), VadConfig::default()).unwrap();
    for _ in 0..50 {
        assert!(vad.process(&[0; 512]).unwrap().event.is_none());
    }
    vad.reset();
    let mut wave = vec![0; 16_000];
    wave.extend(pcm(root.join("tests/fixtures/sensevoice-zh.wav")));
    wave.extend(vec![0; 16_000]);
    let mut start = None;
    let mut segments = Vec::new();
    for frame in wave.as_chunks::<512>().0 {
        match vad.process(frame).unwrap().event {
            Some(VadEvent::SpeechStarted { start_sample }) => start = Some(start_sample),
            Some(VadEvent::SpeechEnded { end_sample }) => {
                segments.push(wave[start.take().unwrap() as usize..end_sample as usize].to_vec())
            }
            None => {}
        }
    }
    assert_eq!(segments.len(), 1);
    assert_eq!(
        model()
            .transcribe(utterance(&segments[0]), CancellationToken::new())
            .await
            .unwrap(),
        "开饭时间早上9点至下午5点。"
    );
}
