import CoreML
import Darwin
import Foundation
import HaasCoreML

private struct Word: Decodable {
    let written: String
    let readings: [String]
}

private struct Request: Decodable {
    let op: String
    let model: String?
    let computeUnits: String?
    let mode: String?
    let method: String?
    let chunk: Int?
    let right: Int?
    let voiceprint: [Float]?
    let words: [Word]?
    let alpha: Float?
    let pcm: Data?

    // The protocol uses a bounded float32 little-endian block, never file or microphone access.
    func audio(maxSeconds: Int) throws -> [Float] {
        guard let pcm, !pcm.isEmpty, pcm.count % 4 == 0, pcm.count <= 64_000 * maxSeconds else {
            throw BridgeError.invalid
        }
        return try pcm.withUnsafeBytes { bytes in
            try stride(from: 0, to: bytes.count, by: 4).map { offset in
                let sample = Float(bitPattern: UInt32(littleEndian: bytes.loadUnaligned(fromByteOffset: offset, as: UInt32.self)))
                guard sample.isFinite, abs(sample) <= 1 else { throw BridgeError.invalid }
                return sample
            }
        }
    }

    func vocabulary() throws -> Vocabulary? {
        guard let words, !words.isEmpty else {
            guard alpha == nil else { throw BridgeError.invalid }
            return nil
        }
        guard words.count <= 500,
              words.allSatisfy({ !$0.written.isEmpty && $0.written.utf8.count <= 256 &&
                  $0.readings.count <= 16 && $0.readings.allSatisfy({ $0.utf8.count <= 256 }) }),
              alpha.map({ $0.isFinite && $0 > 0 && $0 <= 5 }) ?? true else {
            throw BridgeError.invalid
        }
        return try Vocabulary(words.map { ($0.written, $0.readings) }, alpha: alpha)
    }

    func modeOption() throws -> String? {
        guard mode == nil || mode == "verbatim" || mode == "intended" else { throw BridgeError.invalid }
        return mode
    }
}

private enum BridgeError: String, Error { case invalid, state, unsupported }

private struct Response: Encodable {
    let ok: Bool
    var error: String? = nil
    var text: String? = nil
    var preview: String? = nil
    var voiceprint: [Float]? = nil
    var modes: [String]? = nil
    var enrollment: Bool? = nil
    var streaming: Bool? = nil
    var vocabulary: Bool? = nil
}

private final class Bridge {
    var model: HaasTranscriber?
    var live: LiveSession?
    var liveCount = 0

    func handle(_ r: Request) async throws -> Response {
        switch r.op {
        case "load":
            guard let path = r.model, path.hasPrefix("/"), live == nil else { throw BridgeError.state }
            model = nil
            let units = try HaasTranscriber.computeUnits(named: r.computeUnits ?? "cpuAndGPU")
            let next = try await HaasTranscriber.load(directory: URL(fileURLWithPath: path, isDirectory: true), computeUnits: units)
            guard next.modes.contains("verbatim"), next.modes.contains("intended"), next.supportsStreaming
            else { throw BridgeError.unsupported }
            model = next
            return Response(ok: true, modes: next.modes, enrollment: next.hasSpeakerNetwork,
                            streaming: next.supportsStreaming, vocabulary: next.supportsVocabulary)
        case "reset":
            live = nil
            liveCount = 0
            model = nil
            return Response(ok: true)
        default:
            break
        }

        guard let model else { throw BridgeError.state }
        switch r.op {
        case "transcribe":
            guard live == nil else { throw BridgeError.state }
            return Response(ok: true, text: try await model.transcribe(r.audio(maxSeconds: 30),
                              mode: r.modeOption(), speakerEmbedding: r.voiceprint, vocabulary: r.vocabulary()))
        case "enroll":
            guard live == nil, model.hasSpeakerNetwork else { throw BridgeError.state }
            return Response(ok: true, voiceprint: try await model.voiceprint(enrollment: r.audio(maxSeconds: 60)))
        case "start":
            guard live == nil, let name = r.method, let method = LiveMethod(rawValue: name) else {
                throw BridgeError.state
            }
            liveCount = 0
            live = try LiveSession(transcriber: model, method: method, chunk: r.chunk, right: r.right,
                                   mode: r.modeOption(), speakerEmbedding: r.voiceprint, vocabulary: r.vocabulary())
            return Response(ok: true)
        case "push":
            guard let live else { throw BridgeError.state }
            let samples = try r.audio(maxSeconds: 2)
            // A caller must end/cancel before the one-hour session limit.
            guard liveCount + samples.count <= 57_600_000 else { throw BridgeError.invalid }
            liveCount += samples.count
            try live.push(samples)
            while try await live.step() {}
            return Response(ok: true, text: live.text, preview: live.openText)
        case "finish":
            guard let session = live else { throw BridgeError.state }
            live = nil
            return Response(ok: true, text: try await session.flush())
        case "cancel":
            live = nil
            liveCount = 0
            return Response(ok: true)
        default:
            throw BridgeError.invalid
        }
    }
}

private let bridge = Bridge()
private let decoder = JSONDecoder()
private let encoder = JSONEncoder()
private let lineLimit = 5_200_000
private let output = FileHandle.standardOutput
var pending = Data()
var overflow = false
// Foundation's read(upToCount:) can wait for the full requested size on an open pipe.
var input = [UInt8](repeating: 0, count: 65_536)
while true {
    let count = input.withUnsafeMutableBytes { Darwin.read(STDIN_FILENO, $0.baseAddress, $0.count) }
    if count == 0 { break }
    if count < 0 {
        if errno == EINTR { continue }
        throw BridgeError.state
    }
    let data = input[..<count]
    var index = data.startIndex
    while index < data.endIndex {
        let end = data[index...].firstIndex(of: 10) ?? data.endIndex
        if !overflow, pending.count + end - index <= lineLimit {
            pending.append(contentsOf: data[index..<end])
        } else {
            overflow = true
            pending.removeAll(keepingCapacity: true)
        }
        if end == data.endIndex { break }
        let response: Response
        do {
            guard !overflow else { throw BridgeError.invalid }
            response = try await bridge.handle(decoder.decode(Request.self, from: pending))
        } catch let error as BridgeError {
            response = Response(ok: false, error: error.rawValue)
        } catch is DecodingError {
            response = Response(ok: false, error: "invalid")
        } catch {
            // Do not echo user text, paths, PCM or voiceprints in errors.
            response = Response(ok: false, error: "engine")
        }
        try output.write(contentsOf: encoder.encode(response) + Data([10]))
        pending.removeAll(keepingCapacity: true)
        overflow = false
        index = end + 1
    }
}
