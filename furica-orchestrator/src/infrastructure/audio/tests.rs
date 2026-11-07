use super::*;
use std::time::Duration;

fn detector(config: VadConfig, max_samples: usize) -> Segmenter {
    let mut segmenter = Segmenter::new(max_samples, config.clone()).unwrap();
    // Deterministic recurrent model: input amplitude controls probability.
    segmenter.vad = SileroVad::from_file(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../furica-local/tests/fixtures/mean.onnx"),
        config,
    )
    .unwrap();
    segmenter
}

#[test]
fn long_onset_confirmation_keeps_its_first_audio_frame() {
    let config = VadConfig {
        min_speech: Duration::from_millis(320),
        ..Default::default()
    };
    let mut segmenter = detector(config, 16_000);
    let speech = vec![i16::MAX; 12 * FRAME_SAMPLES];
    let boundaries = segmenter.process(&speech).unwrap();
    assert_eq!(
        boundaries
            .iter()
            .filter(|b| matches!(b, Boundary::Started))
            .count(),
        1
    );
    let boundaries = segmenter.process(&vec![0; 20 * FRAME_SAMPLES]).unwrap();
    let Boundary::Ended(pcm) = &boundaries[0] else {
        panic!("missing segment")
    };
    assert_eq!(&pcm[..speech.len()], speech);
}

#[test]
fn long_endpoint_wait_uses_its_configured_buffer_and_empty_input_cannot_advance_it() {
    let config = VadConfig {
        min_silence: Duration::from_millis(5000),
        ..Default::default()
    };
    let mut segmenter = detector(config, 2 * FRAME_SAMPLES);
    assert!(matches!(
        &segmenter
            .process(&vec![i16::MAX; 2 * FRAME_SAMPLES])
            .unwrap()[0],
        Boundary::Started
    ));
    for _ in 0..200 {
        assert!(segmenter.process(&[]).unwrap().is_empty());
    }
    assert!(
        segmenter
            .process(&vec![0; 100 * FRAME_SAMPLES])
            .unwrap()
            .is_empty()
    );
    let events = segmenter.process(&vec![0; 70 * FRAME_SAMPLES]).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|b| matches!(b, Boundary::Ended(_)))
            .count(),
        1
    );
}

#[test]
fn onset_probability_and_confirmation_are_independently_tunable() {
    let mut default = detector(VadConfig::default(), 16_000);
    let mut sensitive = detector(
        VadConfig {
            speech_threshold: 0.4,
            silence_threshold: 0.2,
            ..Default::default()
        },
        16_000,
    );
    let quiet = vec![16000; 2 * FRAME_SAMPLES];
    assert!(default.process(&quiet).unwrap().is_empty());
    assert!(matches!(
        &sensitive.process(&quiet).unwrap()[0],
        Boundary::Started
    ));
    let mut confirmed = detector(
        VadConfig {
            min_speech: Duration::from_millis(128),
            ..Default::default()
        },
        16_000,
    );
    assert!(
        confirmed
            .process(&vec![i16::MAX; 2 * FRAME_SAMPLES])
            .unwrap()
            .is_empty()
    );
}
