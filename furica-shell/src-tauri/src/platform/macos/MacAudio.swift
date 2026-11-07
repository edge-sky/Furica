import AppKit
import AVFoundation
import Foundation

// The Rust voice owner is unique. Engine mutations are serialized; callbacks only
// touch bounded queues under lock and never call Orchestrator or block on its runtime.
private final class MacAudio {
    static let shared = MacAudio()
    private let queue = DispatchQueue(label: "app.furica.audio")
    private let lock = NSLock()
    private var engine: AVAudioEngine?
    private var player: AVAudioPlayerNode?
    private var observers: [NSObjectProtocol] = []
    private var capture = Data()
    private var reports: [Data] = []
    private var failed = false
    private var running = false
    private var epoch: UInt64 = 0
    private var generation: UInt64 = 0
    private var queuedSeconds = 0.0
    private var lastItem: String?
    private var lastIndex: UInt32 = 0
    private var submittedSamples: UInt64 = 0
    private var tapped = false
    private var capturePaused = false
    private var captureGeneration: UInt64 = 0

    func start() -> Int32 {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: break
        case .notDetermined:
            let done = DispatchSemaphore(value: 0)
            AVCaptureDevice.requestAccess(for: .audio) { _ in done.signal() }
            guard done.wait(timeout: .now() + 60) == .success,
                  AVCaptureDevice.authorizationStatus(for: .audio) == .authorized else { return 1 }
        default: return 1
        }
        return queue.sync {
            stopLocked()
            let engine = AVAudioEngine()
            let player = AVAudioPlayerNode()
            self.engine = engine
            self.player = player
            do {
                // VoiceProcessingIO supplies AEC using this engine's output reference.
                try engine.inputNode.setVoiceProcessingEnabled(true)
                let source = engine.inputNode.outputFormat(forBus: 0)
                guard source.sampleRate > 0, source.channelCount > 0,
                      let pcm = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000,
                                             channels: 1, interleaved: true),
                      let converter = AVAudioConverter(from: source, to: pcm) else {
                    stopLocked(); return 2
                }
                engine.attach(player)
                let output = AVAudioFormat(standardFormatWithSampleRate: 16000, channels: 1)!
                engine.connect(player, to: engine.mainMixerNode, format: output)
                lock.lock()
                running = true
                let current = epoch
                lock.unlock()
                engine.inputNode.installTap(onBus: 0, bufferSize: 1024, format: source) { [weak self] buffer, _ in
                    guard let self else { return }
                    self.lock.lock()
                    let inputGeneration = self.captureGeneration
                    let accept = self.running && self.epoch == current && !self.capturePaused
                    self.lock.unlock()
                    guard accept else { return }
                    let capacity = AVAudioFrameCount(ceil(Double(buffer.frameLength) * 16000 / source.sampleRate) + 32)
                    guard let converted = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: capacity) else {
                        self.fault(); return
                    }
                    var supplied = false
                    var error: NSError?
                    let status = converter.convert(to: converted, error: &error) { _, inputStatus in
                        if supplied { inputStatus.pointee = .noDataNow; return nil }
                        supplied = true
                        inputStatus.pointee = .haveData
                        return buffer
                    }
                    guard error == nil, status != .error,
                          let samples = converted.int16ChannelData?[0] else { self.fault(); return }
                    self.lock.lock()
                    defer { self.lock.unlock() }
                    guard self.running, self.epoch == current, !self.capturePaused,
                          self.captureGeneration == inputGeneration else { return }
                    let count = Int(converted.frameLength) * 2
                    guard self.capture.count + count <= 32000 else { self.failed = true; return }
                    self.capture.append(UnsafeRawPointer(samples).assumingMemoryBound(to: UInt8.self), count: count)
                }
                tapped = true
                engine.prepare()
                try engine.start()
                player.play()
                observers.append(NotificationCenter.default.addObserver(
                    forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
                ) { [weak self] _ in self?.fault() })
                observers.append(NSWorkspace.shared.notificationCenter.addObserver(
                    forName: NSWorkspace.willSleepNotification, object: nil, queue: nil
                ) { [weak self] _ in self?.fault() })
                return 0
            } catch {
                stopLocked()
                return 2
            }
        }
    }

    private func fault() {
        lock.lock(); failed = true; lock.unlock()
        queue.async { [weak self] in self?.player?.stop() }
    }

    private func stopLocked() {
        lock.lock()
        running = false
        capturePaused = false
        captureGeneration &+= 1
        epoch &+= 1
        generation = 0
        capture.removeAll(keepingCapacity: false)
        reports.removeAll(keepingCapacity: false)
        queuedSeconds = 0
        lastItem = nil
        submittedSamples = 0
        failed = false
        lock.unlock()
        for observer in observers {
            NotificationCenter.default.removeObserver(observer)
            NSWorkspace.shared.notificationCenter.removeObserver(observer)
        }
        observers.removeAll()
        player?.stop()
        if let engine {
            engine.stop()
            // A tap may not have been installed if preparation failed.
            if tapped { engine.inputNode.removeTap(onBus: 0) }
            engine.reset()
        }
        engine = nil
        player = nil
        tapped = false
    }

    func stop() { queue.sync { stopLocked() } }

    // Muting is physical input control. Keep pre-pause PCM, playback and the
    // engine alive; reject new buffers captured during/across mute transitions.
    func pauseCapture(_ paused: Bool) -> Int32 {
        lock.lock(); defer { lock.unlock() }
        guard running, !failed else { return -1 }
        if capturePaused != paused {
            capturePaused = paused
            captureGeneration &+= 1
        }
        return 0
    }

    func isCapturePaused() -> Bool {
        lock.lock(); defer { lock.unlock() }
        return running && capturePaused
    }

    func read(_ destination: UnsafeMutablePointer<UInt8>, _ capacity: Int) -> Int32 {
        lock.lock(); defer { lock.unlock() }
        guard running, !failed else { return -1 }
        let count = min(capture.count, capacity) / 2 * 2
        guard count > 0 else { return 0 }
        capture.copyBytes(to: destination, count: count)
        capture.removeFirst(count)
        return Int32(count)
    }

    func setGeneration(_ value: UInt64) {
        queue.sync {
            lock.lock()
            let changed = value != generation
            generation = value
            if changed { reports.removeAll(); queuedSeconds = 0; lastItem = nil; submittedSamples = 0 }
            lock.unlock()
            if changed { player?.stop(); player?.play() }
        }
    }

    func play(_ samples: UnsafePointer<Int16>, _ count: Int, _ rate: UInt32,
              _ value: UInt64, _ item: String, _ index: UInt32, _ played: UInt32) -> Int32 {
        queue.sync {
            lock.lock()
            guard running, !failed else { lock.unlock(); return 2 }
            guard value == generation else { lock.unlock(); return 0 }
            let duration = Double(count) / Double(rate)
            guard rate == 16000, count > 0, count <= 16000, queuedSeconds + duration <= 3 else {
                failed = true; lock.unlock(); return 3
            }
            queuedSeconds += duration
            if lastItem != item || lastIndex != index {
                lastItem = item; lastIndex = index; submittedSamples = 0
            }
            submittedSamples += UInt64(count)
            let completedMs = UInt32(min(UInt64(UInt32.max), submittedSamples * 1000 / UInt64(rate)))
            let current = epoch
            lock.unlock()
            let format = AVAudioFormat(standardFormatWithSampleRate: Double(rate), channels: 1)!
            guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count)),
                  let data = buffer.floatChannelData?[0], let player else { fault(); return 2 }
            buffer.frameLength = AVAudioFrameCount(count)
            for i in 0..<count { data[i] = Float(samples[i]) / 32768 }
            player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
                guard let self else { return }
                self.lock.lock(); defer { self.lock.unlock() }
                guard self.running, self.epoch == current, self.generation == value else { return }
                self.queuedSeconds = max(0, self.queuedSeconds - duration)
                guard self.reports.count < 128,
                      let report = try? JSONSerialization.data(withJSONObject: [
                        "generation": value, "item_id": item, "content_index": index, "played_ms": completedMs
                      ]) else { self.failed = true; return }
                self.reports.append(report)
            }
            return 0
        }
    }

    func report(_ destination: UnsafeMutablePointer<UInt8>, _ capacity: Int) -> Int32 {
        lock.lock(); defer { lock.unlock() }
        guard running, !failed else { return -1 }
        guard let data = reports.first else { return 0 }
        guard data.count <= capacity else { failed = true; return -1 }
        data.copyBytes(to: destination, count: data.count)
        reports.removeFirst()
        return Int32(data.count)
    }
}

@_cdecl("furica_audio_start") public func audioStart() -> Int32 { MacAudio.shared.start() }
@_cdecl("furica_audio_stop") public func audioStop() { MacAudio.shared.stop() }
@_cdecl("furica_audio_pause_capture") public func audioPauseCapture(_ paused: Int32) -> Int32 {
    MacAudio.shared.pauseCapture(paused != 0)
}
@_cdecl("furica_audio_capture_paused") public func audioCapturePaused() -> Int32 {
    MacAudio.shared.isCapturePaused() ? 1 : 0
}
@_cdecl("furica_audio_generation") public func audioGeneration(_ generation: UInt64) {
    MacAudio.shared.setGeneration(generation)
}
@_cdecl("furica_audio_read") public func audioRead(_ output: UnsafeMutablePointer<UInt8>, _ capacity: Int32) -> Int32 {
    MacAudio.shared.read(output, Int(capacity))
}
@_cdecl("furica_audio_report") public func audioReport(_ output: UnsafeMutablePointer<UInt8>, _ capacity: Int32) -> Int32 {
    MacAudio.shared.report(output, Int(capacity))
}
@_cdecl("furica_audio_play") public func audioPlay(
    _ samples: UnsafePointer<Int16>, _ count: Int32, _ rate: UInt32, _ generation: UInt64,
    _ item: UnsafePointer<CChar>, _ index: UInt32, _ played: UInt32
) -> Int32 {
    MacAudio.shared.play(samples, Int(count), rate, generation, String(cString: item), index, played)
}
