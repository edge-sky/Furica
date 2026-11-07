use furica_local::onnx::{self, Session, ort};
use ort::value::TensorRef;

fn probability(session: &mut Session) -> f32 {
    let input = [0.25_f32; 576];
    let state = [0.0_f32; 256];
    let rate = [16000_i64];
    let outputs = session
        .run(ort::inputs! {
            "input" => TensorRef::from_array_view(([1,576], &input[..])).unwrap(),
            "state" => TensorRef::from_array_view(([2,1,128], &state[..])).unwrap(),
            "sr" => TensorRef::from_array_view(([0_usize;0], &rate[..])).unwrap(),
        })
        .unwrap();
    outputs["output"].try_extract_tensor::<f32>().unwrap().1[0]
}

#[test]
fn file_and_memory_sessions_execute_the_same_model_and_validate_threads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mean.onnx");
    let mut file = onnx::load_file(&path, 1).unwrap();
    let mut memory = {
        let bytes = std::fs::read(&path).unwrap();
        onnx::load_bytes(&bytes, 2).unwrap()
    };
    assert_eq!(probability(&mut file), 0.25);
    assert_eq!(probability(&mut memory), 0.25);
    assert!(onnx::load_file(&path, 0).is_err());
    assert!(onnx::load_file(&path, 65).is_err());
    assert!(onnx::load_bytes(b"not an onnx model", 1).is_err());
}

#[test]
fn bundled_vad_needs_no_external_model_path() {
    use sha2::{Digest, Sha256};
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(include_bytes!("../model/silero_vad.onnx"))
        ),
        "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3"
    );
    let mut vad = furica_local::SileroVad::builtin(Default::default()).unwrap();
    let frame = vad.process(&[0; furica_local::FRAME_SAMPLES]).unwrap();
    assert!((0.0..=1.0).contains(&frame.speech_probability));
    assert!(frame.event.is_none());
}
