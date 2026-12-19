use furica_local::{FRAME_SAMPLES, SileroVad, VadConfig};
use sha2::{Digest, Sha256};

#[test]
#[ignore = "requires the pinned local Silero model; set SILERO_VAD_MODEL and run --ignored"]
fn official_model_matches_reference_and_reset_replays_the_same_stream() {
    let path = std::env::var_os("SILERO_VAD_MODEL")
        .expect("set SILERO_VAD_MODEL to the pinned v6.2.1 ONNX file");
    let data = std::fs::read(&path).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(data)),
        "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3"
    );
    let mut vad = SileroVad::from_file(path, VadConfig::default()).unwrap();
    let reference: Vec<f32> = include_str!("fixtures/silero-v6.2.1-probabilities.txt")
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    assert_eq!(reference.len(), 24);
    let mut previous = Vec::new();
    for replay in 0..2 {
        for (index, &expected) in reference.iter().enumerate() {
            let mut frame = [0_i16; FRAME_SAMPLES];
            if (3..15).contains(&index) {
                for (offset, sample) in frame.iter_mut().enumerate() {
                    let n = (index * FRAME_SAMPLES + offset) as i32;
                    *sample = ((n * 73 + (n % 97) * 111) % 60001 - 30000) as i16;
                }
            }
            let actual = vad.process(&frame).unwrap();
            assert!(
                (actual.speech_probability - expected).abs() <= 1e-6,
                "frame {index}: Rust {}, reference {expected}",
                actual.speech_probability
            );
            if replay == 0 {
                previous.push(actual);
            } else {
                assert_eq!(actual, previous[index]);
            }
        }
        vad.reset();
    }
    for _ in 0..50 {
        let output = vad.process(&[0; FRAME_SAMPLES]).unwrap();
        assert!(output.speech_probability < 0.5);
        assert_eq!(output.event, None);
    }
    assert_eq!(vad.finish().unwrap(), None);
}
