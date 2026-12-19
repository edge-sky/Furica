# furica-executor

Session-independent task execution and provider capability contracts. Orchestrator owns
routing, context assembly, model selection, persistence and audio coordination.
Shell owns audio devices, capture and playback.
Executor contains no database or device implementation and depends on no adapter crate.

## Complete requests

`tasks::TaskScheduler::submit` accepts a `TaskRequest` and `Arc<dyn TaskCallback>`
and returns its task ID.

- `Generate` accepts a `ModelRequest`, a `TextModel` and execution limits.
- `Transcribe` accepts a bounded `Utterance`, an `Stt` and recognition limits.
- `Synthesize` takes text, a `Tts`, an output sample rate and synthesis limits.
- `Acp` runs an Agent or queries its status or history.

Generate forwards each tool request to `TaskCallback::tool_request` with the task ID and
call ID. The next model turn receives that tool result. Speak, ACP and subtask results are
acceptance receipts or rejections; synchronous tools return their outcome in the same exchange.
Each complete assistant or tool record is delivered as `TaskEvent::Record`. The Router saves it and acknowledges
its sequence before execution continues. Provisional model events and native TTS
audio chunks are delivered through the same callback. Synthesis waits for actual
playback progress after producing its last chunk. The scheduler calls `settled` once
with the final snapshot after terminal delivery.

Tasks execute concurrently and support `query`, `subscribe`, `cancel`, `steer`,
`acknowledge` and `playback`. Steering enters the same task after its current model
call and complete tool exchange. Terminal tasks reject Steering. Scheduler capacity
bounds active tasks and retained snapshots. Admission may evict the oldest terminal
snapshot. Orchestrator persists historical task results independently.

## Orchestrator-held records and ACP capability

The `conversation` journal stores main messages, main tool calls and agent invocation metadata.
Each invocation records the actual agent, its `sessionId` and the calling task’s tags.
History is read on demand from that agent via ACP `session/load`.
Messages have a global sequence and a set of topic tags. Each ACP run accepts one prompt,
opens a fresh protocol context and closes it on completion. Status and cancellation use
the run ID, which is also the task ID. Answers target both the run and question IDs.

`pending_messages()` returns the oldest outstanding group. Orchestrator commits the
records and receipt in one transaction before calling `acknowledge_messages(sequence)`.
The scheduled ACP task waits for this acknowledgement before opening the Agent. On restart, unfinished runs become
interrupted. Pending questions exist only in memory while the original request is active.

## Organization

- `tasks/domain.rs`: task state and snapshots.
- `tasks/ports.rs`: requests, results and callbacks.
- `tasks/application/`: concurrent execution and controls.
- `text_model/`, `stt/`, `tts/`: provider-independent contracts and validated calls.
- `conversation/`: Orchestrator-held records and ACP execution capability.
- `audio.rs`, `playback.rs`: PCM frames and actual playback feedback contracts.

The session-bound voice runtime, legacy handles, VoiceBackend, cascade assembly, wake
gating and connection buffers have been removed. All model execution uses task
requests; no compatibility aliases are exported.

See [Orchestrator / Executor task boundary](../docs/orchestrator-executor-task-refactor.md) for Orchestrator routing,
embedded calls and persistence responsibilities.
