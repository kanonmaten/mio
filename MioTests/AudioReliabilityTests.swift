import Foundation
import XCTest
#if canImport(AVFoundation)
import AVFoundation
#endif
@testable import Mio

final class AudioReliabilityTests: XCTestCase {
    /// The phone cannot be put to sleep in a test, so the sum is checked with the durations a sleep
    /// produces: `now()` must add the sleep to the uptime the pipeline reads, not only subtract the
    /// two clocks correctly.
    func testAudioClockCountsTheTimeThePhoneSleeps() {
        XCTAssertEqual(AudioUptime.slept(elapsed: .seconds(900), awake: .seconds(60)), 840, accuracy: 1e-9)
        XCTAssertEqual(AudioUptime.slept(elapsed: .seconds(60), awake: .seconds(60.001)), 0)
        // Fifteen minutes of continuous time, one minute awake: fourteen minutes of sleep reach the clock.
        XCTAssertEqual(AudioUptime.now(systemUptime: 100, elapsed: .seconds(900), awake: .seconds(60)), 940, accuracy: 1e-9)
        // No sleep: the clock is the uptime the system reports.
        XCTAssertEqual(AudioUptime.now(systemUptime: 100, elapsed: .seconds(60), awake: .seconds(60)), 100, accuracy: 1e-9)
        let before = ProcessInfo.processInfo.systemUptime
        let first = AudioPipelineClock().uptime()
        XCTAssertGreaterThanOrEqual(first, before)
        XCTAssertGreaterThanOrEqual(AudioPipelineClock().uptime(), first - 0.001)
    }

    /// The shape a phone sleep leaves behind: the tap captured before it is still queued when the
    /// tap after it arrives at an uptime fifteen minutes later. The 60-second rule reads that clock,
    /// so the old tap is expired instead of converted, and never reaches the transport.
    func testATapQueuedThroughASleepPastSixtySecondsIsNeverConverted() async throws {
        let epoch = UUID()
        let stamps = [
            AudioCaptureStamp(epoch: epoch, sequence: 1, hostUptime: 9.5, sampleTime: 0,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 10),
            AudioCaptureStamp(epoch: epoch, sequence: 2, hostUptime: 910, sampleTime: 16_000,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 910)
        ]
        let fixture = AudioPipelineFixture(now: 910, capturedAt: 910, stamps: stamps)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        // Both, since the tap after the sleep is converted later and on its own turn.
        await waitUntil { fixture.diagnostics.expired.count == 1 && !fixture.diagnostics.conversions.isEmpty }
        await settle()
        XCTAssertTrue(fixture.events.gaps.contains { $0.reason.contains("löpa ut") },
                      "the tap from before the sleep becomes a visible gap")
        XCTAssertEqual(fixture.transport.requestCount, 0, "nothing is sent before a chunk is complete")
        XCTAssertEqual(fixture.diagnostics.conversions.count, 1, "only the tap from after the sleep is converted")
        await pipeline.stop(discard: true)
    }

    func testRepeatedCaptureFormatDoesNotProduceDiagnosticPerTap() async throws {
        let epoch = UUID()
        let stamps: [AudioCaptureStamp] = (0..<23).map { (index: Int) -> AudioCaptureStamp in
            let hostTime = 10.0 + Double(index)
            let sampleTime = Int64(index * 16_000)
            return AudioCaptureStamp(epoch: epoch, sequence: UInt64(index + 1), hostUptime: hostTime,
                sampleTime: sampleTime, sampleRate: 16_000, frames: 16_000, callbackUptime: 34)
        }
        let fixture = AudioPipelineFixture(now: 34, capturedAt: 10, stamps: stamps)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await waitUntil { fixture.transport.requestCount == 1 }
        await settle()
        await pipeline.stop(discard: true)
        XCTAssertEqual(fixture.diagnostics.conversions.count, 1)
        XCTAssertEqual(fixture.diagnostics.conversions.first?.sampleRate, 16_000)
    }

    func testChangedCaptureFormatIsReportedWithoutRepeatedTapDiagnostics() async throws {
        let epoch = UUID()
        var stamps: [AudioCaptureStamp] = (0..<23).map { (index: Int) -> AudioCaptureStamp in
            let hostTime = 10.0 + Double(index)
            let sampleTime = Int64(index * 16_000)
            return AudioCaptureStamp(epoch: epoch, sequence: UInt64(index + 1), hostUptime: hostTime,
                sampleTime: sampleTime, sampleRate: 16_000, frames: 16_000, callbackUptime: 34)
        }
        stamps.append(.init(epoch: epoch, sequence: 24, hostUptime: 33, sampleTime: 0,
                            sampleRate: 48_000, frames: 48_000, callbackUptime: 34))
        let fixture = AudioPipelineFixture(now: 34, capturedAt: 10, stamps: stamps)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await waitUntil { fixture.diagnostics.conversions.contains { $0.sampleRate == 48_000 } }
        await settle()
        await pipeline.stop(discard: true)
        XCTAssertEqual(fixture.diagnostics.conversions.count, 2)
        XCTAssertEqual(fixture.diagnostics.conversions.compactMap(\.sampleRate).sorted(), [16_000, 48_000])
    }

    func testExpiredQueuedCaptureHasVisibleGapAndNeverReachesConversionOrTransport() async throws {
        let fixture = AudioPipelineFixture(now: 100, capturedAt: 1, callbackAt: 2)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await settle()
        await pipeline.stop(discard: true)
        // Same race as above: wait until a gap and an expiry exist, then let the assertions below
        // check that there is exactly one of each.
        await waitUntil { !fixture.events.gaps.isEmpty && !fixture.diagnostics.expired.isEmpty }
        await settle()
        XCTAssertEqual(fixture.events.gaps.count, 1)
        let gap = try XCTUnwrap(fixture.events.gaps.first)
        XCTAssertEqual(gap.startedAt, Date(timeIntervalSince1970: 1_001))
        XCTAssertEqual(gap.endedAt, Date(timeIntervalSince1970: 1_002))
        XCTAssertEqual(fixture.diagnostics.expired.count, 1)
        XCTAssertTrue(fixture.diagnostics.conversions.isEmpty)
        XCTAssertEqual(fixture.transport.requestCount, 0)
    }

    func testOldReliableSampleExpiresBeforeConversionEvenWhenCallbackIsRecent() async throws {
        let fixture = AudioPipelineFixture(now: 100, capturedAt: 1)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        // The queued audio is expired by the capture path, which runs on another thread: wait for
        // that path's diagnostic before stopping, or a slow simulator stops first and the ingest
        // never happens, so no gap exists and the wait below times out for no real reason.
        await waitUntil { !fixture.diagnostics.expired.isEmpty }
        await pipeline.stop(discard: true)
        await waitUntil { !fixture.events.gaps.isEmpty }
        await settle()
        XCTAssertEqual(fixture.events.gaps.count, 1)
        XCTAssertTrue(fixture.diagnostics.conversions.isEmpty)
        XCTAssertEqual(fixture.transport.requestCount, 0)
    }

    func testFreshCaptureAfterExpiredQueueKeepsRecoveryIntervalVisible() async throws {
        let epoch = UUID()
        let stamps = [
            AudioCaptureStamp(epoch: epoch, sequence: 1, hostUptime: 1, sampleTime: 0,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 2),
            AudioCaptureStamp(epoch: epoch, sequence: 2, hostUptime: 100, sampleTime: 16_000,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 100)
        ]
        let fixture = AudioPipelineFixture(now: 100, capturedAt: 1, stamps: stamps)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await waitUntil { fixture.diagnostics.conversions.count == 1 }
        await settle()
        XCTAssertTrue(fixture.events.gaps.contains {
            $0.startedAt == Date(timeIntervalSince1970: 1_002) && $0.endedAt == Date(timeIntervalSince1970: 1_100)
        })
        XCTAssertEqual(fixture.diagnostics.expired.count, 1)
        await pipeline.stop(discard: true)
    }

    func testAssemblerPreservesFiftyMillisecondLossAndShortTail() throws {
        let date = Date(timeIntervalSince1970: 1_000)
        var assembler = AudioChunkAssembler(sessionID: UUID())
        _ = assembler.append(Data(count: 32_000), at: date, uptime: 0)
        let preceding = assembler.append(Data(count: 3_200), at: date.addingTimeInterval(1.05), uptime: 1.05)
        XCTAssertEqual(preceding.count, 1)
        XCTAssertEqual(preceding.first?.endedAt, date.addingTimeInterval(1))
        let tail = try XCTUnwrap(assembler.finish())
        XCTAssertEqual(tail.startedAt, date.addingTimeInterval(1.05))
        XCTAssertEqual(tail.endedAt, date.addingTimeInterval(1.15))
        XCTAssertEqual(tail.sequence, 1)
    }

    func testAssemblerEarliestExpiryIncludesRetainedOverlapAndDiscardReleasesIt() {
        var assembler = AudioChunkAssembler(sessionID: UUID())
        _ = assembler.append(Data(count: 23 * 32_000), at: .now, uptime: 10)
        XCTAssertEqual(assembler.expiresAt, 91)
        XCTAssertEqual(assembler.retainedSamples, 2 * 16_000)
        assembler.discard()
        XCTAssertNil(assembler.expiresAt)
        XCTAssertEqual(assembler.retainedSamples, 0)
        XCTAssertNil(assembler.finish())
    }

    func testSampleAnchorSurvivesMissingHostTimeWithoutInventingAnAnchor() {
        let epoch = UUID()
        var timeline = AudioCaptureTimeline()
        _ = timeline.resolve(stamp(epoch: epoch, sequence: 0, sample: 0, host: 10))
        let anchored = timeline.resolve(stamp(epoch: epoch, sequence: 1, sample: 16_000, host: nil))
        XCTAssertEqual(anchored.uptime, 11)
        XCTAssertEqual(anchored.validity, .sampleTime)
        timeline.reset()
        let unanchored = timeline.resolve(stamp(epoch: epoch, sequence: 0, sample: 0, host: nil))
        XCTAssertEqual(unanchored.validity, .estimated)
        XCTAssertFalse(unanchored.validity.isReliable)
        let noSample = timeline.resolve(stamp(epoch: epoch, sequence: 1, sample: nil, host: nil))
        XCTAssertFalse(noSample.validity.isReliable)
    }

    func testSampleContinuityIgnoresHostJitterAndDetectsOneAndTwoLostTaps() {
        let epoch = UUID()
        var timeline = AudioCaptureTimeline()
        _ = timeline.resolve(stamp(epoch: epoch, sequence: 0, sample: 0, host: 10))
        let jitter = timeline.resolve(stamp(epoch: epoch, sequence: 1, sample: 16_000, host: 11.01))
        XCTAssertEqual(jitter.uptime, 11)
        XCTAssertFalse(jitter.discontinuity)
        let one = timeline.resolve(stamp(epoch: epoch, sequence: 3, sample: 48_000, host: 13))
        XCTAssertTrue(one.discontinuity)
        XCTAssertEqual(one.missingDuration, 1)
        XCTAssertEqual(one.droppedBuffers, 1)
        let two = timeline.resolve(stamp(epoch: epoch, sequence: 6, sample: 96_000, host: 16))
        XCTAssertEqual(two.missingDuration, 2)
        XCTAssertEqual(two.droppedBuffers, 2)
        let reset = timeline.resolve(stamp(epoch: UUID(), sequence: 7, sample: 0, host: 30))
        XCTAssertTrue(reset.discontinuity)
        XCTAssertEqual(reset.uptime, 30)
    }

    func testSourceSampleLossBelowQuarterSecondResetsContinuity() {
        let epoch = UUID()
        var timeline = AudioCaptureTimeline()
        _ = timeline.resolve(stamp(epoch: epoch, sequence: 0, sample: 0, host: 10))
        let loss = timeline.resolve(stamp(epoch: epoch, sequence: 1, sample: 16_800, host: 11.05))
        XCTAssertTrue(loss.discontinuity)
        XCTAssertEqual(loss.missingDuration, 0.05, accuracy: 0.000001)
        XCTAssertEqual(loss.droppedBuffers, 0)
    }

    func testTimingValidityIsCarriedIntoOwnedChunk() throws {
        var assembler = AudioChunkAssembler(sessionID: UUID())
        let epoch = UUID()
        _ = assembler.append(Data(count: 32_000), at: .now, uptime: 10,
                             timingValidity: .estimated, captureEpoch: epoch)
        let chunk = try XCTUnwrap(assembler.finish())
        XCTAssertEqual(chunk.timingValidity, .estimated)
        XCTAssertEqual(chunk.captureEpoch, epoch)
    }

    func testSecondStopWaitsForTheSameDelivery() async throws {
        let fixture = AudioPipelineFixture(now: 59, capturedAt: 1, slowGaps: true)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        let first = Task { await pipeline.stop(); fixture.order.append("first") }
        await waitUntil { fixture.transport.requestCount == 1 }
        fixture.time.advance(to: 61)
        // The expiry gap has reached the blocked callback, so the first stop() is in delivery.
        await waitUntil { fixture.events.gaps.count == 1 }
        // A flag, not an order entry: the assertion below requires an empty order, and this only
        // proves the second caller has entered stop() before that assertion runs.
        let secondEntered = AudioTestFlag()
        let second = Task { secondEntered.set(); await pipeline.stop(); fixture.order.append("second") }
        await waitUntil { secondEntered.isSet }
        // A second caller that finds the pipeline stopping sleeps on the test clock, so move
        // it past that sleep; nothing else in the pipeline needs the time.
        fixture.time.advance(to: 62)
        await settle()
        // A caller that finds the pipeline already stopping must wait for the same ordered
        // delivery: otherwise it finalizes the session while the last gap is still in flight.
        XCTAssertEqual(fixture.order.values, [], "stop() returned while the gap callback was blocked")
        fixture.gapGate.open()
        await advanceUntil({ fixture.order.values.contains("second") }, fixture.time)
        await first.value
        await second.value
        // The gap reaches the application before either caller returns, and only once.
        let order = fixture.order.values
        XCTAssertEqual(order.filter { $0 == "gap" }.count, 1)
        let gapIndex = try XCTUnwrap(order.firstIndex(of: "gap"))
        XCTAssertEqual(Set(order[(gapIndex + 1)...]), ["first", "second"], "both callers return after the gap")
        XCTAssertEqual(fixture.events.gaps.count, 1)
    }

    func testGracefulStopExpiresOriginalAudioBeforeSlowGapCallbackCompletes() async throws {
        let fixture = AudioPipelineFixture(now: 59, capturedAt: 1, slowGaps: true)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        let stop = Task { await pipeline.stop(); fixture.order.append("stopped") }
        await waitUntil { fixture.transport.requestCount == 1 }
        await settle()
        XCTAssertEqual(fixture.transport.requestCount, 1)
        fixture.time.advance(to: 61)
        // The expiry runs on another thread; settle() is only yields, so wait for the cancel itself.
        await waitUntil { fixture.transport.cancelledCount == 1 }
        XCTAssertEqual(fixture.results.count, 0)
        // The released audio is a gap whose callback is still blocked. stop() waits for that
        // ordered delivery, so it cannot have returned while the callback is blocked (MIO-60).
        XCTAssertEqual(fixture.order.values, [], "stop() returned while the gap callback was blocked")
        fixture.gapGate.open()
        await advanceUntil({ fixture.order.values.contains("stopped") }, fixture.time)
        await stop.value
        XCTAssertEqual(fixture.order.values, ["gap", "stopped"])
        XCTAssertEqual(fixture.events.gaps.count, 1)
    }

    func testStopDeliversGapEmittedDuringDrainBeforeReturning() async throws {
        let fixture = AudioPipelineFixture(now: 59, capturedAt: 1, slowGaps: true)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        let stop = Task { await pipeline.stop(); fixture.order.append("stopped") }
        await settle()
        fixture.time.advance(to: 61)
        await settle()
        XCTAssertEqual(fixture.order.values, [], "stop() returned before the expiry gap was delivered")
        fixture.gapGate.open()
        await advanceUntil({ fixture.order.values.contains("stopped") }, fixture.time)
        await stop.value
        XCTAssertEqual(fixture.order.values, ["gap", "stopped"])
    }

    func testStopWaitsForClaimedFinalResultDelivery() async throws {
        let fixture = AudioPipelineFixture(now: 30, capturedAt: 29, replies: true, slowResults: true)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        let stop = Task { await pipeline.stop(); fixture.order.append("stopped") }
        await waitUntil { fixture.transport.requestCount == 1 }
        await settle()
        // Wake the drain loop after the reply was claimed; only delivery is outstanding.
        fixture.time.advance(to: 30.2)
        await settle()
        XCTAssertEqual(fixture.order.values, [], "stop() returned while the final result was still being delivered")
        fixture.resultGate.open()
        await advanceUntil({ fixture.order.values.contains("stopped") }, fixture.time)
        await stop.value
        XCTAssertEqual(fixture.order.values, ["result", "stopped"])
        XCTAssertEqual(fixture.results.count, 1)
    }

    func testEstimatedEpochOriginIsNeverRelabelledAsHostTime() async throws {
        let epoch = UUID()
        let stamps = [
            // No host or sample time: the tap is placed at its callback estimate (31 s).
            AudioCaptureStamp(epoch: epoch, sequence: 1, hostUptime: nil, sampleTime: nil,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 32),
            // A valid host/sample anchor 9 s later must start a re-anchored chunk.
            AudioCaptureStamp(epoch: epoch, sequence: 2, hostUptime: 40, sampleTime: 16_000,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 41)
        ]
        let fixture = AudioPipelineFixture(now: 41, capturedAt: 31, stamps: stamps, replies: true)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await waitUntil { fixture.results.count == 1 }
        let stop = Task { await pipeline.stop(); fixture.order.append("stopped") }
        await waitUntil { fixture.results.count == 2 }
        fixture.time.advance(to: 41.2)
        await advanceUntil({ fixture.order.values.contains("stopped") }, fixture.time)
        await stop.value
        let chunks = fixture.results.chunks
        XCTAssertEqual(chunks.count, 2)
        for chunk in chunks where chunk.timingValidity.isReliable {
            XCTAssertEqual(chunk.startedAt, Date(timeIntervalSince1970: 1_040),
                           "a reliable label must come with its own host-time origin")
        }
        XCTAssertEqual(chunks.map(\.timingValidity), [.estimated, .hostTime])
    }

    func testWeakerTimingDowngradesTheRestOfAnEpoch() async throws {
        let epoch = UUID()
        let stamps = [
            AudioCaptureStamp(epoch: epoch, sequence: 1, hostUptime: 30, sampleTime: nil,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 31),
            AudioCaptureStamp(epoch: epoch, sequence: 2, hostUptime: nil, sampleTime: nil,
                sampleRate: 16_000, frames: 16_000, callbackUptime: 32)
        ]
        let fixture = AudioPipelineFixture(now: 32, capturedAt: 30, stamps: stamps, replies: true)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await waitUntil { fixture.results.count == 1 }
        let stop = Task { await pipeline.stop(); fixture.order.append("stopped") }
        await waitUntil { fixture.results.count == 2 }
        fixture.time.advance(to: 32.2)
        await advanceUntil({ fixture.order.values.contains("stopped") }, fixture.time)
        await stop.value
        XCTAssertEqual(fixture.results.chunks.map(\.timingValidity), [.hostTime, .estimated])
    }

    func testUnchunkedAssemblerExpiresWhileCaptureIsStillActive() async throws {
        let fixture = AudioPipelineFixture(now: 59, capturedAt: 1)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await settle()
        fixture.time.advance(to: 61)
        await settle()
        await pipeline.stop()
        XCTAssertEqual(fixture.transport.requestCount, 0)
        XCTAssertEqual(fixture.events.gaps.count, 1)
    }

    func testGracefulDrainCancelsAtFifteenSecondsEvenWhenAudioIsFresh() async throws {
        let fixture = AudioPipelineFixture(now: 59, capturedAt: 59)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        let stop = Task { await pipeline.stop(); fixture.order.append("stopped") }
        // Conversion runs on real threads; the drain deadline only means something once
        // the chunk is actually in flight, so wait for that instead of a yield count.
        await waitUntil { fixture.transport.requestCount == 1 }
        await settle()
        fixture.time.advance(to: 74)
        // The cancel and the gap happen on other threads; wait for both without moving the clock,
        // so the audio cannot expire at 119 and stand in for the fifteen-second limit. Without the
        // limit nothing happens at 74, this wait times out, and the assertions below report it.
        await waitUntil { fixture.transport.cancelledCount == 1 && fixture.events.gaps.count == 1 }
        await settle()
        XCTAssertEqual(fixture.transport.cancelledCount, 1, "the drain deadline cancels the request")
        XCTAssertEqual(fixture.events.gaps.count, 1)
        await advanceUntil({ fixture.order.values.contains("stopped") }, fixture.time)
        await stop.value
    }

    func testRetryPreservesChunkIdentityAndOriginalExpiry() async throws {
        let fixture = AudioPipelineFixture(now: 30, capturedAt: 10, frames: 23 * 16_000, retryOnce: true)
        let pipeline = fixture.pipeline()
        _ = try await pipeline.start()
        await waitUntil { fixture.events.offline }
        fixture.time.advance(to: 32)
        // The retry is sent from conversion on other threads; a fixed yield count lost that race
        // on a loaded CI container (Linux run 44725701475), so wait for the second request itself.
        await waitUntil { fixture.transport.identities.count == 2 }
        XCTAssertEqual(fixture.transport.identities.count, 2)
        XCTAssertEqual(fixture.transport.identities.first, fixture.transport.identities.last)
        XCTAssertEqual(fixture.transport.expiries, [70, 70])
        await pipeline.stop(discard: true)
        XCTAssertEqual(fixture.results.count, 0)
    }

    private func stamp(epoch: UUID, sequence: UInt64, sample: Int64?, host: Double?) -> AudioCaptureStamp {
        .init(epoch: epoch, sequence: sequence, hostUptime: host, sampleTime: sample,
              sampleRate: 16_000, frames: 16_000, callbackUptime: (host ?? 10) + 1)
    }
}

private func settle() async { for _ in 0..<200 { await Task.yield() } }
/// Moves the injected clock until `condition` holds. `stop()` awaits the worker, and the worker
/// backs off on sleeps that only end when the test clock moves; without this a loaded machine
/// leaves `stop()` waiting on the worker forever (MIO-55, MIO-60).
private func advanceUntil(_ condition: @Sendable () -> Bool, _ time: AudioTestTime,
                         function: StaticString = #function) async {
    for _ in 0..<400 {
        if condition() { return }
        time.advance(to: time.uptime + 0.2)
        await settle()
    }
    XCTFail("Timed out while waiting for a stop to finish in \(function)", file: #filePath, line: #line)
}
private func waitUntil(_ condition: @escaping @Sendable () -> Bool) async {
    // Bounded by wall time, not yields: on a loaded simulator, audio conversion on other
    // threads can outlast any fixed number of cooperative yields.
    let deadline = ContinuousClock.now + .seconds(10)
    var spins = 0
    while ContinuousClock.now < deadline {
        if condition() { return }
        spins += 1
        if spins % 100 == 0 { try? await Task.sleep(for: .milliseconds(1)) } else { await Task.yield() }
    }
    XCTFail("Expected deterministic pipeline event did not arrive")
}
private final class AudioTestGate: @unchecked Sendable {
    private let lock = NSLock()
    private var isOpen = false
    private var continuations: [CheckedContinuation<Void, Never>] = []
    func wait() async {
        await withCheckedContinuation { continuation in
            let ready = lock.withLock {
                if isOpen { return true }
                continuations.append(continuation); return false
            }
            if ready { continuation.resume() }
        }
    }
    func open() {
        let waiting = lock.withLock { isOpen = true; let result = continuations; continuations.removeAll(); return result }
        waiting.forEach { $0.resume() }
    }
}

private final class AudioTestTime: @unchecked Sendable {
    private let lock = NSLock()
    private var now: Double
    private var sleepers: [UUID: (Double, CheckedContinuation<Void, Error>)] = [:]
    private var cancelled: Set<UUID> = []
    init(_ now: Double) { self.now = now }
    var uptime: Double { lock.withLock { now } }
    var clock: AudioPipelineClock {
        .init(uptime: { self.uptime }, date: { Date(timeIntervalSince1970: 1_000 + self.uptime) },
              sleep: { try await self.sleep($0) })
    }
    func sleep(_ seconds: Double) async throws {
        let id = UUID()
        let deadline = uptime + seconds
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
                let result: Result<Void, Error>? = lock.withLock {
                    if cancelled.remove(id) != nil { return .failure(CancellationError()) }
                    if now >= deadline { return .success(()) }
                    sleepers[id] = (deadline, continuation); return nil
                }
                if let result { continuation.resume(with: result) }
            }
        } onCancel: {
            let continuation: CheckedContinuation<Void, Error>? = self.lock.withLock {
                if let sleeper = self.sleepers.removeValue(forKey: id) { return sleeper.1 }
                self.cancelled.insert(id); return nil
            }
            continuation?.resume(throwing: CancellationError())
        }
    }
    func advance(to value: Double) {
        let ready: [CheckedContinuation<Void, Error>] = lock.withLock {
            now = value
            let ids = sleepers.filter { $0.value.0 <= value }.map(\.key)
            return ids.compactMap { sleepers.removeValue(forKey: $0)?.1 }
        }
        ready.forEach { $0.resume() }
    }
}

private final class AudioTestEvents: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: [CaptureGap] = []
    private var isOffline = false
    var offline: Bool { lock.withLock { isOffline } }
    var gaps: [CaptureGap] { lock.withLock { stored } }
    func receive(_ event: PipelineEvent) {
        if case let .captureGap(gap) = event { lock.withLock { stored.append(gap) } }
        if case .connection(.offline, _) = event { lock.withLock { isOffline = true } }
    }
}
private final class AudioTestResults: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: [AudioChunk] = []
    var count: Int { lock.withLock { stored.count } }
    var chunks: [AudioChunk] { lock.withLock { stored } }
    func receive(_ chunk: AudioChunk) { lock.withLock { stored.append(chunk) } }
}
private final class AudioTestFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var raised = false
    var isSet: Bool { lock.withLock { raised } }
    func set() { lock.withLock { raised = true } }
}

private final class AudioTestOrder: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: [String] = []
    var values: [String] { lock.withLock { stored } }
    func append(_ value: String) { lock.withLock { stored.append(value) } }
}

private final class AudioTestDiagnostics: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [STTDiagnostic] = []
    var conversions: [STTDiagnostic] { lock.withLock { values.filter { $0.kind == .conversion } } }
    var expired: [STTDiagnostic] { lock.withLock { values.filter { $0.kind == .expired } } }
    func receive(_ diagnostic: STTDiagnostic) { lock.withLock { values.append(diagnostic) } }
}

private final class AudioTestTransport: TranscriptionTransport, @unchecked Sendable {
    private let lock = NSLock()
    private let time: AudioTestTime
    private let retryOnce: Bool
    private let replies: Bool
    private var ids: [UUID] = []
    private var deadlines: [Double] = []
    private var cancelled = 0
    init(time: AudioTestTime, retryOnce: Bool, replies: Bool) {
        self.time = time; self.retryOnce = retryOnce; self.replies = replies
    }
    var requestCount: Int { lock.withLock { ids.count } }
    var cancelledCount: Int { lock.withLock { cancelled } }
    var identities: [UUID] { lock.withLock { ids } }
    var expiries: [Double] { lock.withLock { deadlines } }
    func health() async throws -> TranscriptionHealth {
        .init(apiVersion: 1, serverVersion: "test", status: "ready",
              metadata: .init(model: "synthetic", revision: "test", backend: "fixture"),
              sampleRate: 16_000, channels: 1, encoding: "pcm_s16le_wav", maxSeconds: 24, maxBytes: 1_048_576)
    }
    func startTranscription(_ chunk: AudioChunk) -> Task<TranscriptionReply, Error> {
        let retry = lock.withLock {
            ids.append(chunk.id); deadlines.append(chunk.expiresAt)
            return retryOnce && ids.count == 1
        }
        let replies = self.replies
        return Task {
            if retry { throw URLError(.networkConnectionLost) }
            if replies {
                return TranscriptionReply(apiVersion: 1, sessionID: chunk.sessionID, chunkID: chunk.id,
                    sequence: chunk.sequence, startSample: chunk.startSample, words: [],
                    metadata: .init(model: "synthetic", revision: "test", backend: "fixture"))
            }
            do { try await time.sleep(1_000) }
            catch { lock.withLock { cancelled += 1 }; throw error }
            throw CancellationError()
        }
    }
    func cancel() {}
}

private final class AudioTestCapture: AudioCapturing, @unchecked Sendable {
    private let continuation: AsyncStream<CapturedPCMBuffer>.Continuation
    private let stamps: [AudioCaptureStamp]
    var lastBufferUptime: Double { stamps.last?.callbackUptime ?? 0 }
    init(_ continuation: AsyncStream<CapturedPCMBuffer>.Continuation, stamps: [AudioCaptureStamp]) {
        self.continuation = continuation; self.stamps = stamps
    }
    func start() async throws {
        for stamp in stamps {
        #if canImport(AVFoundation)
        let format = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: stamp.sampleRate,
                                  channels: AVAudioChannelCount(stamp.channels), interleaved: true)!
        let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(stamp.frames))!
        buffer.frameLength = AVAudioFrameCount(stamp.frames)
        memset(buffer.int16ChannelData![0], 0, stamp.frames * stamp.channels * 2)
        #else
        let buffer = Data(count: stamp.frames * 2)
        #endif
        continuation.yield(.init(buffer: buffer, stamp: stamp))
        }
    }
    func stop() async { continuation.finish() }
    func checkAfterForeground() {}
}

private final class AudioPipelineFixture: @unchecked Sendable {
    let time: AudioTestTime
    let transport: AudioTestTransport
    let events = AudioTestEvents()
    let gapGate = AudioTestGate()
    let resultGate = AudioTestGate()
    let slowGaps: Bool
    let slowResults: Bool
    let results = AudioTestResults()
    let order = AudioTestOrder()
    let diagnostics = AudioTestDiagnostics()
    let stamps: [AudioCaptureStamp]
    init(now: Double, capturedAt: Double, frames: Int = 16_000, retryOnce: Bool = false, slowGaps: Bool = false,
         callbackAt: Double? = nil, stamps: [AudioCaptureStamp]? = nil, replies: Bool = false, slowResults: Bool = false) {
        self.slowGaps = slowGaps; self.slowResults = slowResults
        time = AudioTestTime(now); transport = AudioTestTransport(time: time, retryOnce: retryOnce, replies: replies)
        self.stamps = stamps ?? [.init(epoch: UUID(), sequence: 1, hostUptime: capturedAt, sampleTime: 0,
                      sampleRate: 16_000, frames: frames, callbackUptime: callbackAt ?? now)]
    }
    func pipeline() -> LiveTranscriptionPipeline {
        LiveTranscriptionPipeline(sessionID: UUID(), handlers: .init(
            result: { [results, resultGate, slowResults, order] chunk, _, _ in
                if slowResults { await resultGate.wait() }
                results.receive(chunk); order.append("result")
            }, status: { _ in },
            event: { [events, gapGate, slowGaps, order] event in
                events.receive(event)
                if case .captureGap = event {
                    if slowGaps { await gapGate.wait() }
                    order.append("gap")
                }
            }, failure: { _ in }, diagnostic: { [diagnostics] value in diagnostics.receive(value) }),
            transport: transport, clock: time.clock,
            captureFactory: { [stamps] continuation, _ in AudioTestCapture(continuation, stamps: stamps) })
    }
}
