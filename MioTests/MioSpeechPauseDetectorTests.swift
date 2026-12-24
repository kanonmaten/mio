import Foundation
import XCTest
@testable import Mio

final class MioSpeechPauseDetectorTests: XCTestCase {
    private let detector = SpeechPauseDetector()
    private let speech = 1_000_000.0
    private let quiet = 100.0

    func testFrameEnergiesAreMeanSquarePerCompleteTwentyMillisecondFrame() {
        var pcm = Self.pcm(seconds: 0.02, amplitude: 1_000, constant: true)
        pcm += Self.pcm(seconds: 0.02, amplitude: 0, constant: true)
        pcm += Data(count: 100)  // An incomplete frame waits for more audio.
        XCTAssertEqual(SpeechPauseDetector.frameEnergies(pcm), [1_000_000, 0])
        XCTAssertEqual(SpeechPauseDetector.frameEnergies(pcm, from: 1), [0])
        XCTAssertEqual(SpeechPauseDetector.frameEnergies(pcm, from: 2), [])
    }

    func testFirstClearPauseAfterEightSecondsIsCutInItsMiddle() {
        var energies = Array(repeating: speech, count: 700)
        for frame in 600..<640 { energies[frame] = quiet }
        XCTAssertEqual(detector.coreEnd(energies: energies, coreStart: 0), 607)
    }

    func testCoreStartOffsetsEveryLimit() {
        var energies = Array(repeating: speech, count: 750)
        for frame in 650..<690 { energies[frame] = quiet }
        XCTAssertEqual(detector.coreEnd(energies: energies, coreStart: 50), 657)
    }

    func testPausesBeforeEightSecondsAndShortDipsDoNotCut() {
        var early = Array(repeating: speech, count: 700)
        for frame in 200..<240 { early[frame] = quiet }
        XCTAssertNil(detector.coreEnd(energies: early, coreStart: 0))
        var short = Array(repeating: speech, count: 700)
        for frame in 600..<610 { short[frame] = quiet }
        XCTAssertNil(detector.coreEnd(energies: short, coreStart: 0))
    }

    /// Speech that ends at 5 s, or at 7.5 s with more speech at 10.5 s: the pause began before the
    /// earliest cut but lasts past it, so the text must not wait for the forced cut.
    func testPauseThatBeginsBeforeEightSecondsCutsAtTheMinimum() {
        var ended = Array(repeating: speech, count: 450)
        for frame in 250..<450 { ended[frame] = quiet }
        XCTAssertNil(detector.coreEnd(energies: Array(ended[0..<449]), coreStart: 0), "a second of right context is missing")
        XCTAssertEqual(detector.coreEnd(energies: ended, coreStart: 0), 400)
        var resumed = Array(repeating: speech, count: 700)
        for frame in 375..<525 { resumed[frame] = quiet }
        XCTAssertEqual(detector.coreEnd(energies: resumed, coreStart: 0), 400)
        XCTAssertEqual(detector.coreEnd(energies: Array(repeating: speech, count: 50) + resumed, coreStart: 50), 450)
    }

    func testCutWaitsForOneSecondOfRightContext() {
        var energies = Array(repeating: speech, count: 640)
        for frame in 600..<640 { energies[frame] = quiet }
        XCTAssertNil(detector.coreEnd(energies: energies, coreStart: 0))
        energies += Array(repeating: speech, count: 17)
        XCTAssertEqual(detector.coreEnd(energies: energies, coreStart: 0), 607)
    }

    func testWithoutAPauseTheQuietestWindowIsForcedAtTheMaximum() {
        var energies = Array(repeating: speech, count: 1_149)
        XCTAssertNil(detector.coreEnd(energies: energies, coreStart: 0), "22 s core plus 1 s context is not buffered yet")
        energies.append(speech)
        for frame in 900..<905 { energies[frame] = 10_000 }
        // Every window holding the whole dip ties; the latest keeps requests long.
        XCTAssertEqual(detector.coreEnd(energies: energies, coreStart: 0), 907)
        XCTAssertEqual(detector.coreEnd(energies: Array(repeating: 0, count: 1_150), coreStart: 0), 1_100)
    }

    func testAssemblerCutsInsideARealPauseAndKeepsContext() throws {
        let origin = Date(timeIntervalSince1970: 1_000)
        var assembler = AudioChunkAssembler(sessionID: UUID())
        let audio = Self.pcm(seconds: 10, amplitude: 3_000) + Self.pcm(seconds: 0.5, amplitude: 0)
            + Self.pcm(seconds: 3, amplitude: 3_000)
        let chunks = Self.feed(audio, to: &assembler, origin: origin)
        let first = try XCTUnwrap(chunks.first)
        XCTAssertEqual(chunks.count, 1)
        XCTAssertEqual(first.coreStart, 0)
        XCTAssertEqual(first.coreEnd, 507 * 320, "cut in the middle of the 300 ms that confirmed the pause")
        XCTAssertEqual(first.pcm.count, (507 + 50) * 320 * 2)
        let tail = try XCTUnwrap(assembler.finish())
        XCTAssertEqual(tail.startedAt.timeIntervalSince1970, first.endedAt.timeIntervalSince1970, accuracy: 1e-6)
        XCTAssertEqual(tail.coreStart, 16_000)
        XCTAssertEqual(tail.endedAt.timeIntervalSince1970, 1_013.5, accuracy: 1e-6)
    }

    /// A steady hum that never goes away, and a speaker whose level moves around it. The room
    /// tone has to be the room next to the pause: measured over the whole window, the soft words
    /// set it and the pause disappears behind it.
    func testSteadyHumRoomUsesThePauseInsteadOfWaitingForTheForcedCut() {
        var energies = Array(repeating: 30_000.0, count: 900)      // soft, distant speech
        for phrase in stride(from: 0, to: 900, by: 60) {
            for frame in phrase..<min(900, phrase + 40) { energies[frame] = 110_000 }
        }
        for frame in 825..<840 { energies[frame] = 5_000 }          // 300 ms of the room alone
        XCTAssertNil(detector.coreEnd(energies: Array(energies[0..<881]), coreStart: 0),
                     "the pause at 16.5 s needs its second of right context")
        XCTAssertEqual(detector.coreEnd(energies: energies, coreStart: 0), 832,
                       "cut in the middle of the pause instead of at the forced 22 s cut")
    }

    /// The same room as actual sound: a 50 Hz mains hum under the speech, and a pause where only
    /// the hum is left. A steady tone has the same energy in every frame, so it must read as the
    /// room that the assembler cuts through, never as something to cut at.
    func testAssemblerCutsInsideThePauseAboveAFiftyHertzHum() throws {
        let hum = Self.pcm(seconds: 0.5, amplitude: 100, frequency: 50)
        let speech = Self.mix(Self.pcm(seconds: 12, amplitude: 300),
                              Self.pcm(seconds: 12, amplitude: 100, frequency: 50))
        let rest = Self.mix(Self.pcm(seconds: 3, amplitude: 300),
                            Self.pcm(seconds: 3, amplitude: 100, frequency: 50))
        var assembler = AudioChunkAssembler(sessionID: UUID())
        let chunks = Self.feed(speech + hum + rest, to: &assembler, origin: Date(timeIntervalSince1970: 1_000))
        let first = try XCTUnwrap(chunks.first)
        XCTAssertEqual(chunks.count, 1)
        XCTAssertEqual(first.coreEnd, 607 * 320, "cut in the middle of the 300 ms that confirmed the pause")
        XCTAssertEqual(first.pcm.count, (607 + 50) * 320 * 2)
    }

    /// Speech without a single 300 ms gap keeps every frame above the room tone around it, so no
    /// run opens and the request runs into the forced cut, which stops at 22 s.
    func testContinuousSpeechOverTheHumIsForcedToTheTwentyTwoSecondCut() {
        let energies = Array(repeating: 65_000.0, count: 1_150)     // 60 000 speech over 5 000 room
        XCTAssertNil(detector.coreEnd(energies: Array(energies[0..<1_149]), coreStart: 0),
                     "22 s core plus 1 s of right context is not buffered yet")
        XCTAssertEqual(detector.coreEnd(energies: energies, coreStart: 0), 1_100,
                       "every 300 ms window ties, and the latest one keeps requests long")
    }

    /// One very loud frame — a chair, a cough — right before the pause must not lift the room
    /// tone: only the quiet quarter of the short window is the room, while a mean would have
    /// followed the loud frame and lost the pause.
    func testOneLoudFrameDoesNotRaiseTheRoomToneOfThePause() {
        var energies = Array(repeating: 22_000.0, count: 700)   // a quiet room: the hum is 5 000
        energies[636] = 4_000_000                               // one frame of a chair
        for frame in 640..<660 { energies[frame] = 5_000 }       // 300 ms of the room alone
        XCTAssertNil(detector.coreEnd(energies: Array(energies[0..<696]), coreStart: 0))
        XCTAssertEqual(detector.coreEnd(energies: energies, coreStart: 0), 647)
    }

    func testEveryRequestStaysWithinApiLimitsAndCoresWithinEightToTwentyTwoSeconds() {
        // Speech with pauses every 3 s, then continuous speech, then silence.
        var audio = Data()
        for _ in 0..<12 { audio += Self.pcm(seconds: 2.6, amplitude: 2_500) + Self.pcm(seconds: 0.4, amplitude: 0) }
        audio += Self.pcm(seconds: 50, amplitude: 2_500) + Self.pcm(seconds: 30, amplitude: 0)
        var assembler = AudioChunkAssembler(sessionID: UUID())
        let chunks = Self.feed(audio, to: &assembler, origin: Date(timeIntervalSince1970: 0))
        XCTAssertGreaterThan(chunks.count, 5)
        for chunk in chunks {
            let core = Double(chunk.coreEnd - chunk.coreStart) / 16_000
            XCTAssertGreaterThanOrEqual(core, 8)
            XCTAssertLessThanOrEqual(core, 22)
            XCTAssertLessThanOrEqual(chunk.pcm.count / 2, 24 * 16_000)
            XCTAssertLessThanOrEqual(chunk.wave.count, TranscriptionHealth.requiredBytes)
        }
        let cores = zip(chunks, chunks.dropFirst()).map { abs($0.endedAt.timeIntervalSince($1.startedAt)) < 1e-6 }
        XCTAssertTrue(cores.allSatisfy { $0 }, "owned cores must tile the timeline without gaps or overlap")
        XCTAssertLessThan(assembler.retainedSamples, 24 * 16_000, "at most 23 s plus one tap stays in RAM")
    }

    func testHealthRequiresTwentyFourSecondCapacity() throws {
        func health(_ seconds: Int, _ bytes: Int) -> TranscriptionHealth {
            TranscriptionHealth(apiVersion: 1, serverVersion: "1", status: "ready",
                metadata: .init(model: "m", revision: "r", backend: "b"), sampleRate: 16_000, channels: 1,
                encoding: "pcm_s16le_wav", maxSeconds: seconds, maxBytes: bytes)
        }
        XCTAssertNoThrow(try health(24, 768_044).validate())
        XCTAssertThrowsError(try health(22, 1_048_576).validate())
        XCTAssertThrowsError(try health(24, 704_044).validate())
    }

    /// Feeds the assembler like the capture does: about 85 ms of converted PCM per tap.
    private static func feed(_ audio: Data, to assembler: inout AudioChunkAssembler, origin: Date) -> [AudioChunk] {
        var chunks: [AudioChunk] = []
        var offset = 0
        let step = 1_365 * 2
        while offset < audio.count {
            let end = min(audio.count, offset + step)
            let seconds = Double(offset / 2) / 16_000
            chunks += assembler.append(audio.subdata(in: offset..<end), at: origin.addingTimeInterval(seconds), uptime: seconds)
            offset = end
        }
        return chunks
    }

    private static func pcm(seconds: Double, amplitude: Double, frequency: Double = 440,
                            constant: Bool = false) -> Data {
        let count = Int((seconds * 16_000).rounded())
        var data = Data(capacity: count * 2)
        for index in 0..<count {
            let value = constant ? amplitude : amplitude * sin(2 * Double.pi * frequency * Double(index) / 16_000)
            var sample = Int16(value.rounded()).littleEndian
            withUnsafeBytes(of: &sample) { data.append(contentsOf: $0) }
        }
        return data
    }

    /// Adds two signals sample by sample, the way one microphone hears a room at once.
    private static func mix(_ first: Data, _ second: Data) -> Data {
        let count = min(first.count, second.count) / 2
        var data = Data(capacity: count * 2)
        for index in 0..<count {
            let sum = sample(first, index) + sample(second, index)
            var value = Int16(clamping: sum).littleEndian
            withUnsafeBytes(of: &value) { data.append(contentsOf: $0) }
        }
        return data
    }

    private static func sample(_ pcm: Data, _ index: Int) -> Int {
        Int(Int16(littleEndian: pcm.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: index * 2, as: Int16.self) }))
    }
}
