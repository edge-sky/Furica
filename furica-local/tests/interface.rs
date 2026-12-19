use std::{error::Error, path::PathBuf, time::Duration};

use furica_local::{FRAME_SAMPLES, SileroVad, VadConfig, VadError, VadEvent};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn detector() -> SileroVad {
    SileroVad::from_file(fixture("mean.onnx"), VadConfig::default()).unwrap()
}

#[test]
fn validates_configuration_before_loading_a_model() {
    assert!(matches!(
        SileroVad::from_file(
            "missing-model.onnx",
            VadConfig {
                min_speech: Duration::ZERO,
                ..VadConfig::default()
            }
        ),
        Err(VadError::Config(_))
    ));
}

#[test]
fn rejects_missing_invalid_and_incompatible_models() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-a-model.onnx");
    let missing = SileroVad::from_file(&path, VadConfig::default())
        .err()
        .unwrap();
    assert!(matches!(missing, VadError::Model { .. }));
    assert!(missing.source().is_some());
    std::fs::write(&path, b"this is not an ONNX graph").unwrap();
    let invalid = SileroVad::from_file(&path, VadConfig::default())
        .err()
        .unwrap();
    assert!(matches!(invalid, VadError::Model { .. }));
    assert!(invalid.source().is_some());
    assert!(matches!(
        SileroVad::from_file(fixture("wrong-signature.onnx"), VadConfig::default()),
        Err(VadError::ModelContract(_))
    ));
    // Signature is valid, but warm-up rejects a non-finite recurrent state.
    let bad_state = SileroVad::from_file(fixture("invalid-state.onnx"), VadConfig::default())
        .err()
        .unwrap();
    assert!(matches!(bad_state, VadError::Model { .. }));
    assert!(matches!(
        bad_state.source().unwrap().downcast_ref::<VadError>(),
        Some(VadError::InvalidOutput(_))
    ));
}

#[test]
fn invalid_frames_preserve_context_and_events_and_finish_resets_everything() {
    let mut vad = detector();
    let high = [i16::MAX; FRAME_SAMPLES];
    let first = vad.process(&high).unwrap();
    assert!(first.speech_probability > 0.8 && first.speech_probability < 0.9);
    assert_eq!(first.event, None);
    for samples in [&[][..], &high[..511], &[0; 513][..]] {
        assert!(matches!(
            vad.process(samples),
            Err(VadError::InvalidFrame { .. })
        ));
    }
    let second = vad.process(&high).unwrap();
    assert!(second.speech_probability > 0.99); // Context from the first frame survived.
    assert_eq!(
        second.event,
        Some(VadEvent::SpeechStarted { start_sample: 0 })
    );
    assert_eq!(vad.process(&[0; FRAME_SAMPLES]).unwrap().event, None);
    assert_eq!(
        vad.finish().unwrap(),
        Some(VadEvent::SpeechEnded { end_sample: 1024 })
    );
    assert_eq!(vad.finish().unwrap(), None);
    assert_eq!(vad.process(&high).unwrap(), first);
    assert_eq!(vad.process(&high).unwrap(), second);
    assert_eq!(
        vad.finish().unwrap(),
        Some(VadEvent::SpeechEnded { end_sample: 1024 })
    );
    assert_eq!(
        vad.process(&[0; FRAME_SAMPLES]).unwrap().speech_probability,
        0.0
    );
}

#[test]
fn inference_output_failure_requires_explicit_reset_and_does_not_reactivate_old_speech() {
    let mut vad = detector();
    let high = [i16::MAX; FRAME_SAMPLES];
    vad.process(&high).unwrap();
    vad.process(&high).unwrap();
    assert!(matches!(
        vad.process(&[i16::MIN; FRAME_SAMPLES]),
        Err(VadError::InvalidOutput(_))
    ));
    assert!(matches!(vad.process(&high), Err(VadError::NeedsReset)));
    assert!(matches!(vad.finish(), Err(VadError::NeedsReset)));
    vad.reset();
    assert_eq!(vad.finish().unwrap(), None);
    assert_eq!(vad.process(&high).unwrap().event, None);
    assert_eq!(
        vad.process(&high).unwrap().event,
        Some(VadEvent::SpeechStarted { start_sample: 0 })
    );
}

#[test]
fn runtime_failure_preserves_its_source_and_requires_reset() {
    let mut vad =
        SileroVad::from_file(fixture("inference-error.onnx"), VadConfig::default()).unwrap();
    let error = vad.process(&[i16::MAX; FRAME_SAMPLES]).unwrap_err();
    assert!(matches!(error, VadError::Inference { .. }));
    assert!(error.source().is_some());
    assert!(matches!(
        vad.process(&[0; FRAME_SAMPLES]),
        Err(VadError::NeedsReset)
    ));
    assert!(matches!(vad.finish(), Err(VadError::NeedsReset)));
    vad.reset();
    assert_eq!(
        vad.process(&[0; FRAME_SAMPLES]).unwrap().speech_probability,
        0.0
    );
}
