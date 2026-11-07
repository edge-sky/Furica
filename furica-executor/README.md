# furica-executor

Session-independent task execution and provider capability contracts. Orchestrator owns
routing, context assembly, model selection, persistence and audio coordination.
Shell owns audio devices, capture and playback.
Executor contains no database or device implementation and depends on no adapter crate.

## Complete requests

`tasks::TaskScheduler::submit` accepts a `TaskRequest` and `Arc<dyn TaskCallback>`
and returns its task ID. Requests select one of three capabilities:

- `Generate`: an Orchestrator-assembled `ModelRequest`, `TextModel`, optional `TaskTools` and execution limits.
- `Transcribe`: a bounded `Utterance`, `Stt` and recognition limits.
- `Synthesize`: text, `Tts`, output sample rate and synthesis limits.

Generate owns the entire model/tool loop. Every complete assistant or tool record
is delivered as `TaskEvent::Record`; the caller saves the record and acknowledges
its sequence before execution continues. Provisional model events and native TTS
audio chunks are delivered through the same callback. Synthesis waits for actual
playback progress after producing its last chunk.

Tasks execute concurrently and support `query`, `subscribe`, `cancel`, `steer`,
`acknowledge` and `playback`. Steering enters the same task after its current model
call and complete tool exchange. Terminal tasks reject Steering. Scheduler capacity
bounds active tasks and retained snapshots; admission may evict the oldest terminal
snapshot. Orchestrator persists historical task results independently.

## Orchestrator-held records and ACP capability

`sessions` supplies the existing Session, Message, AcpSession, Run, ToolCall and
Question records, their validation and the ACP execution capability. Orchestrator holds a
`SessionManager` for each business context; the task scheduler never receives it.
Orchestrator tools bind ACP preparation, cancellation and question answers to the correct
owner. Prepared ACP runs start only after Orchestrator saves and acknowledges their records.

`pending_messages()` returns the oldest `(sequence, events)` group. Orchestrator commits
complete records with the stream receipt in one transaction, then calls
`acknowledge_messages(sequence)`. Imported incomplete work becomes Interrupted;
import does not replay external effects. ACP sessions retain independent context,
serial prompt rounds, cancellation confirmation and question deadlines.

## Organization

- `tasks/domain.rs`: task state and snapshots.
- `tasks/ports.rs`: requests, results, callbacks and supplied tool execution.
- `tasks/application/`: concurrent execution and controls.
- `text_model/`, `stt/`, `tts/`: provider-independent contracts and validated calls.
- `sessions/`: Orchestrator-held records and ACP execution capability.
- `audio.rs`, `playback.rs`: PCM frames and actual playback feedback contracts.

The session-bound voice runtime, legacy handles, VoiceBackend, cascade assembly, wake
gating and connection buffers have been removed. All model execution uses task
requests; no compatibility aliases are exported.

See [Orchestrator / Executor task boundary](../docs/orchestrator-executor-task-refactor.md) for Orchestrator routing,
HTTP entry points and persistence responsibilities.
