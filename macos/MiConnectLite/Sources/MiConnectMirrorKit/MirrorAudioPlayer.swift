import AVFoundation
import Foundation
import MiConnectCore

// Core Audio and the playback state are accessed on the serial audio queue.
final class MirrorAudioPlayer: @unchecked Sendable {
    private final class Output {
        let id = UUID()
        let engine = AVAudioEngine()
        let player = AVAudioPlayerNode()
        let pcmFormat: AVAudioFormat
        let converter: AVAudioConverter?
        let codec: MirrorAudioPacket.Codec
        var queuedFrames: AVAudioFrameCount = 0
        var consecutiveDrops = 0
        var generation = 0

        init?(packet: MirrorAudioPacket) {
            let sampleRate = Double(packet.sampleRate)
            let channels = AVAudioChannelCount(packet.channels)
            guard (1...2).contains(channels), (7_350...96_000).contains(sampleRate),
                  let pcmFormat = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: channels)
            else { return nil }
            self.pcmFormat = pcmFormat
            codec = packet.codec
            switch packet.codec {
            case .aacLC:
                var description = AudioStreamBasicDescription(
                    mSampleRate: sampleRate,
                    mFormatID: kAudioFormatMPEG4AAC,
                    mFormatFlags: 0,
                    mBytesPerPacket: 0,
                    mFramesPerPacket: 1024,
                    mBytesPerFrame: 0,
                    mChannelsPerFrame: channels,
                    mBitsPerChannel: 0,
                    mReserved: 0
                )
                guard let aac = AVAudioFormat(streamDescription: &description),
                      let decoder = AVAudioConverter(from: aac, to: pcmFormat)
                else { return nil }
                converter = decoder
            case .pcmS16LE:
                converter = nil
            }
            engine.attach(player)
            engine.connect(player, to: engine.mainMixerNode, format: pcmFormat)
            engine.prepare()
        }

        func matches(_ packet: MirrorAudioPacket) -> Bool {
            codec == packet.codec && pcmFormat.sampleRate == Double(packet.sampleRate)
                && pcmFormat.channelCount == AVAudioChannelCount(packet.channels)
        }

        func decode(_ packet: MirrorAudioPacket) -> AVAudioPCMBuffer? {
            guard (1...16_384).contains(packet.frameCount),
                  let buffer = AVAudioPCMBuffer(pcmFormat: pcmFormat, frameCapacity: packet.frameCount)
            else { return nil }
            if let converter {
                return decodeAAC(packet, into: buffer, using: converter)
            }

            let channels = Int(packet.channels)
            let frames = Int(packet.frameCount)
            guard packet.data.count == frames * channels * 2,
                  let destinations = buffer.floatChannelData else { return nil }
            buffer.frameLength = packet.frameCount
            packet.data.withUnsafeBytes { raw in
                for channel in 0..<channels {
                    let destination = destinations[channel]
                    for frame in 0..<frames {
                        let offset = (frame * channels + channel) * 2
                        let sample = raw.loadUnaligned(fromByteOffset: offset, as: Int16.self)
                        destination[frame] = Float(Int16(littleEndian: sample)) / 32768
                    }
                }
            }
            return buffer
        }

        private func decodeAAC(
            _ packet: MirrorAudioPacket,
            into buffer: AVAudioPCMBuffer,
            using converter: AVAudioConverter
        ) -> AVAudioPCMBuffer? {
            guard !packet.data.isEmpty, packet.data.count < 8_192 else { return nil }
            let input = AVAudioCompressedBuffer(
                format: converter.inputFormat, packetCapacity: 1, maximumPacketSize: packet.data.count
            )
            packet.data.copyBytes(to: input.data.assumingMemoryBound(to: UInt8.self), count: packet.data.count)
            input.packetCount = 1
            input.byteLength = UInt32(packet.data.count)
            input.packetDescriptions?[0] = AudioStreamPacketDescription(
                mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: input.byteLength
            )
            var suppliedInput = false
            let status = converter.convert(to: buffer, error: nil) { _, inputStatus in
                guard !suppliedInput else {
                    inputStatus.pointee = .noDataNow
                    return nil
                }
                suppliedInput = true
                inputStatus.pointee = .haveData
                return input
            }
            return status != .error && buffer.frameLength > 0 ? buffer : nil
        }
    }

    private let queue = DispatchQueue(label: "mcl.mirror.audio", qos: .userInitiated)
    private let intake = NSLock()
    private var submissions = 0
    private var streamID: UUID?
    private var output: Output?
    private var volume: Float = 0

    func setVolume(_ value: Float) {
        queue.async {
            self.volume = min(1, max(0, value))
            self.output?.player.volume = self.volume
            if self.volume == 0 { self.stopOutput() }
        }
    }

    private var warned = false

    func begin(streamID: UUID) {
        queue.async {
            self.stopOutput()
            self.streamID = streamID
            self.warned = false
        }
    }

    func enqueue(_ packet: MirrorAudioPacket, streamID: UUID) {
        let maxSubmissions = MirrorAudioPolicy.maxSubmissions
        guard intake.withLock({
            guard submissions < maxSubmissions else { return false }
            submissions += 1
            return true
        }) else { return }
        queue.async {
            defer { self.intake.withLock { self.submissions -= 1 } }
            guard self.volume > 0, self.streamID == streamID else { return }
            self.play(packet)
        }
    }

    func reset() {
        queue.async {
            self.streamID = nil
            self.stopOutput()
        }
    }

    private func stopOutput() {
        output?.player.stop()
        output?.engine.stop()
        output = nil
    }

    private func play(_ packet: MirrorAudioPacket) {
        if output?.matches(packet) != true {
            stopOutput()
            output = Output(packet: packet)
            output?.player.volume = volume
        }
        guard let output, let buffer = output.decode(packet) else { return }
        if let channels = buffer.floatChannelData {
            let count = Int(buffer.frameLength)
            for channel in 0..<Int(buffer.format.channelCount) {
                MirrorAudioPolicy.softLimit(channels[channel], count: count)
            }
        }
        if !output.engine.isRunning {
            do {
                try output.engine.start()
                print("WFD audio playback started at \(packet.sampleRate) Hz")
            } catch {
                if !warned {
                    warned = true
                    print("WFD audio output unavailable: \(error.localizedDescription)")
                }
                return
            }
        }
        let frames = buffer.frameLength
        let maxQueuedFrames = MirrorAudioPolicy.maxQueuedFrames(sampleRate: packet.sampleRate)
        if output.queuedFrames + frames > maxQueuedFrames {
            // Prefer dropping only the incoming packet over tearing down buffered audio on jitter.
            output.consecutiveDrops += 1
            if output.consecutiveDrops < MirrorAudioPolicy.maxSubmissions {
                return
            }
            // Only hard-reset if the queue stopped draining completely.
            output.consecutiveDrops = 0
            output.generation += 1
            output.player.stop()
            output.queuedFrames = 0
        } else {
            output.consecutiveDrops = 0
        }
        let generation = output.generation
        let outputID = output.id
        output.queuedFrames += frames
        output.player.scheduleBuffer(buffer, completionCallbackType: .dataConsumed) { [weak self] _ in
            self?.queue.async { [weak self] in
                guard let current = self?.output, current.id == outputID,
                      current.generation == generation else { return }
                current.queuedFrames -= min(frames, current.queuedFrames)
            }
        }
        if !output.player.isPlaying {
            output.player.play()
        }
    }
}
