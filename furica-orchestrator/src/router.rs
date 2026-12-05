//! In-process ownership transfer to a caller-selected channel.

/// Invoke the target once, returning its exact output (including a future or error).
/// The target determines buffering, cancellation and completion semantics.
pub fn deliver<Input, Output>(target: impl FnOnce(Input) -> Output, input: Input) -> Output {
    target(input)
}

#[cfg(test)]
mod tests {
    use super::deliver;
    use std::cell::Cell;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn target_owns_the_reader_and_can_receive_updates_after_handoff() {
        let (writer, reader) = mpsc::channel::<String>(1);
        let consume = |mut reader: mpsc::Receiver<String>| async move {
            let first = reader.recv().await.unwrap();
            let second = reader.recv().await.unwrap();
            (first, second)
        };
        let output = deliver(consume, reader);
        let produce = async {
            writer.send("first".into()).await.unwrap();
            writer.send("second".into()).await.unwrap();
        };
        let (text, ()) = tokio::join!(output, produce);
        assert_eq!(text, ("first".into(), "second".into()));
    }

    #[tokio::test]
    async fn caller_controls_polling_and_receives_the_targets_error() {
        let calls = Cell::new(0);
        let target = async |value: String| -> Result<(), String> {
            calls.set(calls.get() + 1);
            Err(value)
        };
        drop(deliver(&target, "abandoned".to_owned()));
        let result = deliver(target, "rejected".to_owned());
        assert_eq!(calls.get(), 0);
        assert_eq!(result.await, Err("rejected".into()));
        assert_eq!(calls.get(), 1);
    }
}
