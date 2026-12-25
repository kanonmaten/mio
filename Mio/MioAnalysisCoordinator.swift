import Foundation
import Observation

@MainActor @Observable
final class MioAnalysisCoordinator {
    private(set) var enabled = false
    private(set) var isWorking = false
    private(set) var status = "AI-tolkning är av."
    private(set) var errorMessage: String?
    private(set) var sentBatches = 0
    private(set) var pausedUntil: Date?
    /// Capture time of the oldest everyday text waiting in the queue (not in flight).
    private(set) var pendingEverydaySince: Date?
    /// Whether the paired gateway accepts backlog batches; read from each status check.
    @ObservationIgnored private var acceptsBacklogBatches = false
    @ObservationIgnored private var consentStartedAt = Date.distantFuture
    @ObservationIgnored private var connection: MioCloudConnection?
    @ObservationIgnored private var observed: [UUID: Set<UUID>] = [:]
    @ObservationIgnored private var eligible: [UUID: Set<UUID>] = [:]
    @ObservationIgnored private var latestSessions: [UUID: MioSession] = [:]
    @ObservationIgnored private var continuityStarts: [UUID: Date] = [:]
    /// The continuity window that the last pause, stop or interruption closed, per session.
    /// Audio captured inside it can be transcribed after the boundary; it still belongs there.
    @ObservationIgnored private var endedContinuity: [UUID: (start: Date, end: Date)] = [:]
    @ObservationIgnored private var endingSessionIDs: Set<UUID> = []
    @ObservationIgnored private var queue: [Work] = [] {
        didSet { refreshPendingEveryday() }
    }
    @ObservationIgnored private var worker: Task<Void, Never>?
    @ObservationIgnored private var workerMode: MioCaptureMode?
    @ObservationIgnored private var isWaiting = false
    @ObservationIgnored private var generation = UUID()
    @ObservationIgnored private var activeSessionID: UUID?
    @ObservationIgnored private var lastSentAt: Date?
    /// Start of the everyday batch currently being sent; see `MioAnalysisSchedule`.
    @ObservationIgnored private var windowOpenedAt: Date?
    @ObservationIgnored private var isStarting = false
    @ObservationIgnored private var resumeRequested = false
    @ObservationIgnored private let isWanted: @MainActor () -> Bool
    @ObservationIgnored private var lessonInterval: TimeInterval = 60
    /// Rejected answers per lesson part (see `MioLessonRetry`). Kept across pause and re-pairing
    /// so a part cannot be retried forever; a restart of the app starts the count again.
    @ObservationIgnored private var lessonRejections: [String: Int] = [:]
    /// Halvings of the everyday batch size after the provider refused a batch of several excerpts
    /// as too large. It relaxes one step per `shrinkRelaxCalls` successful everyday calls, so a
    /// single refusal does not leave one-excerpt batches (and a growing queue) for the rest of the run.
    @ObservationIgnored private var everydayShrink = 0
    /// Successful everyday calls since `everydayShrink` last changed.
    @ObservationIgnored private var everydaySuccesses = 0
    static let shrinkRelaxCalls = 4
    /// Everyday text whose answer was rejected or that cannot be made small enough. It stays
    /// on the phone and is not queued again, also not by catch-up after a restart.
    @ObservationIgnored private var skippedFragmentIDs: Set<String>
    /// Pauses in a row without a successful call; see `MioAnalysisSchedule.backoff`.
    @ObservationIgnored private var consecutivePauses = 0
    @ObservationIgnored private var deletedSessionIDs: Set<UUID> = []
    @ObservationIgnored private let loadConnection: @MainActor () throws -> MioCloudConnection
    @ObservationIgnored private let configurationMatches: @MainActor (MioCloudConnection) -> Bool
    @ObservationIgnored private let prepareConnection: @MainActor (MioCloudConnection, MioAITaskID) async throws -> MioPreparedConnection
    @ObservationIgnored private var quotaResetAt: Date?
    @ObservationIgnored private let send: @MainActor (MioAnalysisRequest, MioCloudConnection) async throws -> MioAnalysisResult
    @ObservationIgnored private let wait: @MainActor (TimeInterval) async throws -> Void
    @ObservationIgnored private let now: @MainActor () -> Date
    @ObservationIgnored private let credentialsReadable: @MainActor () -> Bool
    @ObservationIgnored private let waitForUnlock: @MainActor () async throws -> Void
    @ObservationIgnored private let consentLog: @MainActor () -> MioAIConsentLog
    @ObservationIgnored private let recordConsent: @MainActor (MioAIConsentLog.Kind, Date, Date?) -> Void
    @ObservationIgnored private let recordSkipped: @MainActor (Set<String>, Date) -> Void
    /// The workflow measures the time to finished notes and opens the review sheet (fas 3).
    @ObservationIgnored var onLessonNotesComplete: (@MainActor (MioSession) -> Void)?

    init(
        loadConnection: @escaping @MainActor () throws -> MioCloudConnection = { try MioCloudSettings.connection() },
        configurationMatches: @escaping @MainActor (MioCloudConnection) -> Bool = {
            guard let current = try? MioCloudSettings.connection() else { return false }
            return $0.hasSameCredentials(as: current)
        },
        prepareConnection: @escaping @MainActor (MioCloudConnection, MioAITaskID) async throws -> MioPreparedConnection = {
            try await MioConnectionDiscovery.shared.prepare(connection: $0, task: $1)
        },
        send: @escaping @MainActor (MioAnalysisRequest, MioCloudConnection) async throws -> MioAnalysisResult = {
            try await MioCloudService.analyze($0, connection: $1)
        },
        wait: @escaping @MainActor (TimeInterval) async throws -> Void = { try await Task.sleep(for: .seconds($0)) },
        now: @escaping @MainActor () -> Date = { .now },
        isWanted: @escaping @MainActor () -> Bool = {
            MioAIPreference.shouldRun(paired: MioCloudSettings.isPaired, defaults: .standard)
        },
        credentialsReadable: @escaping @MainActor () -> Bool = { MioCloudSettings.credentialsReadable },
        waitForUnlock: @escaping @MainActor () async throws -> Void = { try await MioCloudSettings.waitUntilCredentialsReadable() },
        consentLog: @escaping @MainActor () -> MioAIConsentLog = { .load(from: .standard) },
        recordConsent: @escaping @MainActor (MioAIConsentLog.Kind, Date, Date?) -> Void = {
            MioAIConsentLog.record($0, at: $1, until: $2, in: .standard)
        },
        skippedFragments: @escaping @MainActor () -> Set<String> = { MioSkippedFragmentLog.load(from: .standard).ids },
        recordSkipped: @escaping @MainActor (Set<String>, Date) -> Void = {
            MioSkippedFragmentLog.record($0, at: $1, in: .standard)
        }
    ) {
        self.skippedFragmentIDs = skippedFragments()
        self.recordSkipped = recordSkipped
        self.loadConnection = loadConnection
        self.configurationMatches = configurationMatches
        self.prepareConnection = prepareConnection
        self.send = send
        self.wait = wait
        self.now = now
        self.isWanted = isWanted
        self.credentialsReadable = credentialsReadable
        self.waitForUnlock = waitForUnlock
        self.consentLog = consentLog
        self.recordConsent = recordConsent
    }

    private struct Work {
        let session: MioSession
        let request: MioAnalysisRequest
        var enqueuedAt: Date = .now
        var waited: TimeInterval = 0
        var continuityStartedAt: Date = .distantFuture
        var eligibleSegmentIDs: Set<UUID> = []
        var isFinal = false
        /// 1 for a half of a lesson part that was split after rejected answers.
        var lessonDepth = 0
    }

    /// Starts analysis when the PC is paired and AI is not paused: at launch, on return to the
    /// foreground and after re-pairing. Overlapping calls coalesce into one activation, and an
    /// activation superseded by a newer request is retried instead of reported.
    func resumeIfWanted(existingSessions: () -> [MioSession], assistant: MioAssistantViewModel? = nil) async {
        resumeRequested = true
        guard !isStarting else { return }
        isStarting = true
        defer { isStarting = false }
        while resumeRequested {
            resumeRequested = false
            guard !enabled, isWanted() else { continue }
            do { try await enable(existingSessions: existingSessions(), assistant: assistant) }
            catch {
                if resumeRequested || !isWanted() || error is CancellationError { continue }
                errorMessage = MioErrorText.sentence(for: error)
                status = "AI kunde inte starta. Lokal transkription fortsätter; AI provas igen när du öppnar Mio."
            }
        }
    }

    /// Consent follows capture time, including delayed transcription callbacks.
    /// A known server wait (Retry-After) survives re-activation; the worker honours it.
    /// With `assistant`, everyday text captured while AI was on but never analysed (app closed,
    /// phone locked) within the last 12 hours is queued again (user decision 2026-10-12).
    func enable(existingSessions: [MioSession], task: MioAITaskID = .everyday,
                assistant: MioAssistantViewModel? = nil) async throws {
        guard !MioMaintenanceState.shared.blocksWork else { throw MioCloudError.disabled }
        let selected = try loadConnection()
        disable()
        let token = generation
        let prepared = try await prepareConnection(selected, task)
        try Task.checkCancellation()
        guard generation == token, !MioMaintenanceState.shared.blocksWork, configurationMatches(selected) else {
            throw MioCloudError.changedConfiguration
        }
        connection = prepared.connection
        acceptsBacklogBatches = Self.acceptsBacklog(prepared.status)
        quotaResetAt = prepared.status.quota?.resetAt.flatMap(MioAnalysisResult.parseDate)
        if let pausedUntil, pausedUntil <= now() { self.pausedUntil = nil }
        for session in existingSessions { observed[session.id] = Set(session.transcripts.map(\.id)) }
        consentStartedAt = now()
        enabled = true
        MioDiagnosticsRuntime.analysisEnabled = true
        status = pausedUntil.map { "AI fortsätter kl. \($0.formatted(date: .omitted, time: .shortened))." }
            ?? "AI är på: nytt vardagstal skickas samlat högst var femte minut."
        errorMessage = nil
        recordConsent(.on, consentStartedAt, nil)
        if let assistant { catchUp(existingSessions, assistant: assistant) }
    }

    /// Queues unanalysed everyday text from before this activation that was captured inside a
    /// recorded consent interval. Context never crosses that interval's start; the newest text
    /// wins when the backlog would exceed the queue bound.
    private func catchUp(_ sessions: [MioSession], assistant: MioAssistantViewModel) {
        let log = consentLog()
        let oldest = consentStartedAt.addingTimeInterval(-MioAIConsentLog.catchUpWindow)
        struct Backlog { let session: MioSession; let start: Date; var fragments: [MioAnalysisFragment]; let segmentIDs: Set<UUID> }
        var backlog: [Backlog] = []
        for session in sessions where !session.isLesson && !deletedSessionIDs.contains(session.id) {
            let processed = assistant.analyzedFragmentIDs(for: session.id)
            var groups: [Date: [TranscriptSegment]] = [:]
            for segment in session.transcripts where segment.audioStartedAt >= oldest && segment.audioStartedAt < consentStartedAt {
                guard let start = log.consentStart(covering: segment.audioStartedAt), Self.captured(segment, after: start) else { continue }
                groups[start, default: []].append(segment)
            }
            for (start, segments) in groups {
                let fragments = segments.flatMap(MioAnalysisFragment.make).filter { !processed.contains($0.id) && !skippedFragmentIDs.contains($0.id) }
                if !fragments.isEmpty {
                    backlog.append(Backlog(session: session, start: start, fragments: fragments, segmentIDs: Set(segments.map(\.id))))
                }
            }
        }
        var budget = Self.catchUpBatchLimit
        backlog.sort { ($0.fragments.map(\.occurredAt).max() ?? "") > ($1.fragments.map(\.occurredAt).max() ?? "") }
        var kept: [Backlog] = []
        for var item in backlog where budget > 0 {
            let batches = MioEverydayContext.batches(item.fragments, shrink: everydayShrink)
            item.fragments = batches.suffix(budget).flatMap { $0 }
            budget -= min(budget, batches.count)
            kept.append(item)
        }
        for item in kept.sorted(by: { $0.start < $1.start }) {
            eligible[item.session.id, default: []].formUnion(item.segmentIDs)
            latestSessions[item.session.id] = latestSessions[item.session.id] ?? item.session
            enqueueEveryday(session: item.session, fragments: item.fragments, boundary: item.start, assistant: assistant, final: true)
        }
    }

    /// Leaves room under the 100-item queue bound for text captured after the restart.
    static let catchUpBatchLimit = 60

    /// A locked phone cannot read the gateway token. That is not a changed pairing: wait for
    /// unlock and keep the queue, then compare credentials as usual.
    private func connectionStillMatches(_ connection: MioCloudConnection, token: UUID) async throws -> Bool {
        while !credentialsReadable() {
            status = "Väntar på att telefonen låses upp. Väntande text ligger kvar."
            try await waitForUnlock()
            try Task.checkCancellation()
            guard generation == token else { throw CancellationError() }
        }
        return configurationMatches(connection)
    }

    func disable() {
        generation = UUID()
        worker?.cancel(); worker = nil; workerMode = nil; isWaiting = false
        queue.removeAll(); observed.removeAll(); eligible.removeAll(); latestSessions.removeAll()
        continuityStarts.removeAll(); endingSessionIDs.removeAll(); endedContinuity.removeAll()
        connection = nil; activeSessionID = nil
        // A server-imposed wait and the batch window survive disable/re-enable;
        // pausing or re-pairing must not bypass them.
        quotaResetAt = nil
        enabled = false; isWorking = false
        MioDiagnosticsRuntime.analysisEnabled = false
        status = "AI är pausad. Inga fler utdrag skickas."
    }

    func beginEndingEveryday(sessionID: UUID) {
        guard enabled, !deletedSessionIDs.contains(sessionID) else { return }
        endingSessionIDs.insert(sessionID)
    }

    /// Pause, stop, an interruption or a capture failure drains already captured text of the
    /// ending session (nil: only sessions already ending); it is never dropped, and a request
    /// in flight is kept. Future capture begins a new context boundary.
    func finishEveryday(_ session: MioSession?, assistant: MioAssistantViewModel) {
        if let session, !session.isLesson { observe(session, assistant: assistant) }
        let finished = endingSessionIDs.union(session.map { [$0.id] } ?? [])
        for index in queue.indices where queue[index].request.mode == .everyday && finished.contains(queue[index].session.id) {
            queue[index].isFinal = true
        }
        for id in finished {
            endedContinuity[id] = (continuityStarts[id] ?? consentStartedAt, now())
            continuityStarts[id] = now(); eligible[id] = []
        }
        endingSessionIDs.subtract(finished)
        // Wake aggregation/rate waits without interrupting a model request already sent.
        if workerMode == .everyday, isWaiting {
            generation = UUID(); worker?.cancel(); worker = nil; workerMode = nil; isWaiting = false
            isWorking = false; activeSessionID = nil
        }
        startWorker(assistant: assistant)
    }

    func cancel(sessionID: UUID, assistant: MioAssistantViewModel) {
        deletedSessionIDs.insert(sessionID)
        queue.removeAll { $0.session.id == sessionID }
        latestSessions[sessionID] = nil; eligible[sessionID] = nil; observed[sessionID] = nil
        continuityStarts[sessionID] = nil; endingSessionIDs.remove(sessionID); endedContinuity[sessionID] = nil
        if activeSessionID == sessionID || (activeSessionID == nil && queue.isEmpty) {
            generation = UUID(); worker?.cancel(); worker = nil; workerMode = nil; isWaiting = false; isWorking = false; activeSessionID = nil
            startWorker(assistant: assistant)
        }
    }

    /// 30-day retention: forgets an expired, ended everyday session like `cancel`, but leaves the
    /// worker (and with it work and batching for other sessions) alone unless it is busy with
    /// this very session.
    func forgetExpired(sessionID: UUID, assistant: MioAssistantViewModel) {
        guard activeSessionID != sessionID else { cancel(sessionID: sessionID, assistant: assistant); return }
        deletedSessionIDs.insert(sessionID)
        if queue.contains(where: { $0.session.id == sessionID }) { queue.removeAll { $0.session.id == sessionID } }
        latestSessions[sessionID] = nil; eligible[sessionID] = nil; observed[sessionID] = nil
        continuityStarts[sessionID] = nil; endingSessionIDs.remove(sessionID); endedContinuity[sessionID] = nil
    }

    func observe(_ session: MioSession, assistant: MioAssistantViewModel) {
        guard enabled, !session.isLesson, !deletedSessionIDs.contains(session.id) else { return }
        latestSessions[session.id] = session
        let boundary = continuityStarts[session.id] ?? consentStartedAt
        continuityStarts[session.id] = boundary
        let known = observed[session.id] ?? []
        let unseen = session.transcripts.filter { !known.contains($0.id) }
        let fresh = unseen.filter { Self.captured($0, after: max(consentStartedAt, boundary)) }
        // Audio captured before an interruption is often transcribed after it (ultrareview A7).
        // It is sent with the window it was captured in, never as context for later speech.
        let ended = endedContinuity[session.id]
        let late = ended.map { window in
            unseen.filter { segment in
                !fresh.contains { $0.id == segment.id } && segment.audioStartedAt < window.end
                    && Self.captured(segment, after: max(consentStartedAt, window.start))
            }
        } ?? []
        observed[session.id, default: []].formUnion(session.transcripts.map(\.id))
        if let pausedUntil, MioAnalysisSchedule.dropsEverydayWork(pausedUntil: pausedUntil, now: now()) {
            // A long quota pause skips this text; it stays local and is not later used as context.
            continuityStarts[session.id] = now()
            recordConsent(.skipped, now(), pausedUntil)
            return
        }
        let processed = assistant.analyzedFragmentIDs(for: session.id)
        if let ended, !late.isEmpty {
            let fragments = late.flatMap(MioAnalysisFragment.make).filter { !processed.contains($0.id) && !skippedFragmentIDs.contains($0.id) }
            enqueueEveryday(session: session, fragments: fragments, boundary: ended.start, assistant: assistant,
                            final: true, allowed: Set(late.map(\.id)))
        }
        eligible[session.id, default: []].formUnion(fresh.map(\.id))
        guard !fresh.isEmpty else { return }
        let fragments = fresh.flatMap(MioAnalysisFragment.make).filter { !processed.contains($0.id) && !skippedFragmentIDs.contains($0.id) }
        enqueueEveryday(session: session, fragments: fragments, boundary: boundary, assistant: assistant)
    }

    /// Estimated callback time cannot prove that audio was captured after consent or a
    /// continuity boundary. Such audio qualifies only beyond the 60 s RAM bound, where it
    /// cannot predate the boundary; legacy segments keep their stored validity flag.
    nonisolated static func captured(_ segment: TranscriptSegment, after boundary: Date) -> Bool {
        let reliable = segment.timingValidity?.isReliable ?? segment.audioTimingIsValid
        return segment.audioStartedAt >= (reliable ? boundary : boundary.addingTimeInterval(60))
    }

    func summarizeLesson(_ session: MioSession, assistant: MioAssistantViewModel) {
        guard enabled, session.isLesson, session.endedAt != nil, !deletedSessionIDs.contains(session.id), activeSessionID != session.id,
              !queue.contains(where: { $0.session.id == session.id }) else { return }
        let processed = assistant.analyzedFragmentIDs(for: session.id, detailedLesson: true)
        let fragments = MioAnalysisFragment.lessonFragments(in: session).filter { !processed.contains($0.id) }
        // Every part is queued: the queue bound counts everyday text only (MIO-116), since a part
        // left out here would wait for the next app start.
        queue += MioAnalysisRequest.batches(mode: .lesson, fragments: fragments).map { Work(session: session, request: $0) }
        startWorker(assistant: assistant)
    }

    /// True while detailed-note parts for this lesson are queued or a lesson part is in
    /// flight (a part leaves the queue before its connection check, hence the worker mode).
    /// AI should run but has not started: at launch, or while the PC is out of reach. False when she
    /// paused it herself or nothing is paired.
    var isWaitingToStart: Bool { !enabled && isWanted() }

    func hasPendingLessonNotes(sessionID: UUID) -> Bool {
        enabled && (queue.contains { $0.session.id == sessionID && $0.request.mode == .lesson }
            || activeSessionID == sessionID || (worker != nil && workerMode == .lesson))
    }

    /// Stops this lesson's detailed notes without turning AI off, e.g. when iOS ends the
    /// continued-processing task. A part in flight is discarded; saved parts stay and the
    /// rest can be queued again with summarizeLesson.
    func stopLessonNotes(sessionID: UUID, assistant: MioAssistantViewModel) {
        queue.removeAll { $0.session.id == sessionID && $0.request.mode == .lesson }
        if workerMode == .lesson, activeSessionID == sessionID || activeSessionID == nil {
            generation = UUID(); worker?.cancel(); worker = nil; workerMode = nil; isWaiting = false; isWorking = false; activeSessionID = nil
            startWorker(assistant: assistant)
        }
    }

    /// `allowed` overrides the session's eligible context segments for these fragments.
    private func enqueueEveryday(session: MioSession, fragments: [MioAnalysisFragment], boundary: Date,
                                 assistant: MioAssistantViewModel, final: Bool = false, allowed: Set<UUID>? = nil) {
        let waiting = queue.filter { $0.session.id == session.id && $0.request.mode == .everyday }
        queue.removeAll { $0.session.id == session.id && $0.request.mode == .everyday }
        // The live session is not repository-validated; keep the first copy instead of trapping.
        let segments = Dictionary(session.transcripts.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        struct Group {
            var fragments: [MioAnalysisFragment] = []
            var enqueuedAt: Date
            var waited: TimeInterval = 0
            var eligible: Set<UUID> = []
            var isFinal = false
        }
        var groups: [Date: Group] = [:]
        func append(_ source: [MioAnalysisFragment], base: Date, enqueuedAt: Date, waited: TimeInterval, allowed: Set<UUID>, final: Bool) {
            for fragment in source {
                guard let segmentID = fragment.segmentID, let segment = segments[segmentID] else { continue }
                let gapBoundary = session.captureGaps?.filter { $0.endedAt <= segment.audioStartedAt }.map(\.endedAt).max() ?? base
                let start = max(base, gapBoundary)
                var group = groups[start] ?? Group(enqueuedAt: enqueuedAt)
                group.fragments.append(fragment); group.enqueuedAt = min(group.enqueuedAt, enqueuedAt)
                group.waited = max(group.waited, waited); group.eligible.formUnion(allowed)
                group.isFinal = group.isFinal || final
                groups[start] = group
            }
        }
        for work in waiting {
            append(work.request.fragments, base: work.continuityStartedAt, enqueuedAt: work.enqueuedAt,
                   waited: work.waited, allowed: work.eligibleSegmentIDs, final: work.isFinal)
        }
        append(fragments, base: boundary, enqueuedAt: now(), waited: 0, allowed: allowed ?? eligible[session.id] ?? [], final: final)
        for start in groups.keys.sorted() {
            guard let group = groups[start] else { continue }
            // More than one normal batch waiting means AI is behind: send larger batches.
            var batches = MioEverydayContext.batches(group.fragments, shrink: everydayShrink)
            if acceptsBacklogBatches, everydayShrink == 0, batches.count > 1 {
                batches = MioEverydayContext.batches(group.fragments, backlog: true)
            }
            queue += batches.map {
                Work(session: session, request: MioAnalysisRequest(mode: .everyday, timeZone: TimeZone.current.identifier, fragments: $0),
                     enqueuedAt: group.enqueuedAt, waited: group.waited, continuityStartedAt: start,
                     eligibleSegmentIDs: group.eligible, isFinal: group.isFinal)
            }
        }
        // Lesson parts never count: a few long lessons would otherwise turn everyday AI off.
        guard queue.count(where: { $0.request.mode == .everyday }) <= 100 else {
            fail("För mycket väntande text. AI-tolkningen har stoppats; originaltexten finns kvar lokalt."); return
        }
        startWorker(assistant: assistant)
    }

    /// One wait until the schedule allows the head of the queue. Text arriving meanwhile is
    /// merged into queued everyday work, which is what batches it.
    private func waitUntilDue(token: UUID) async throws {
        guard generation == token, let work = queue.first else { return }
        let current = now()
        let delay = sendTime(for: work, now: current).timeIntervalSince(current)
        guard delay > 0 else { return }
        if pausedUntil.map({ $0 <= current }) ?? true {
            status = work.request.mode == .lesson ? "Väntar mellan lektionsdelar för att begränsa förbrukningen …"
                : "Samlar vardagstext. Nästa AI-utskick sker inom fem minuter."
        }
        try await waitFor(delay, token: token)
        try Task.checkCancellation()
    }

    private func sendTime(for work: Work, now current: Date) -> Date {
        MioAnalysisSchedule.nextSendTime(MioAnalysisSchedule.Input(kind: work.request.mode == .lesson ? .lesson : .everyday,
            enqueuedAt: work.enqueuedAt, isFinal: work.isFinal, lastSentAt: lastSentAt, windowOpenedAt: windowOpenedAt,
            lessonInterval: lessonInterval, pausedUntil: pausedUntil), now: current)
    }

    /// Everyday text whose window is over goes before the next lesson part. A long lesson takes an
    /// hour or more to work through, and suggestions from the day should not wait for it.
    private func promoteDueEverydayText() {
        guard queue.first?.request.mode == .lesson else { return }
        let current = now()
        guard let index = queue.firstIndex(where: { $0.request.mode == .everyday && sendTime(for: $0, now: current) <= current })
        else { return }
        queue.insert(queue.remove(at: index), at: 0)
        workerMode = .everyday
    }

    private func pause(until deadline: Date, after error: Error) {
        pausedUntil = deadline
        if MioAnalysisSchedule.dropsEverydayWork(pausedUntil: deadline, now: now()) {
            recordConsent(.skipped, now(), deadline)
            queue.removeAll { $0.request.mode == .everyday }
            eligible.removeAll()
            for id in continuityStarts.keys { continuityStarts[id] = now() }
        }
        let reason = switch error as? MioCloudError {
        case .network?: "Datorn svarar inte."
        case .gatewayRateLimited(.localTokenLimit, _)?: "Dagens AI-token är slut."
        case .gatewayRateLimited?, .rateLimited?: "AI-tjänsten är upptagen."
        default: "AI-tjänsten svarade inte."
        }
        errorMessage = nil
        status = "\(reason) AI fortsätter kl. \(deadline.formatted(date: .omitted, time: .shortened))."
    }

    private func waitFor(_ seconds: TimeInterval, token: UUID) async throws {
        isWaiting = true
        defer { if generation == token { isWaiting = false } }
        try await wait(seconds)
    }

    private func startWorker(assistant: MioAssistantViewModel) {
        guard enabled, worker == nil, !queue.isEmpty else { return }
        let token = generation
        workerMode = queue.first?.request.mode
        isWorking = true
        worker = Task { [weak self, weak assistant] in
            guard let self, let assistant else { return }
            defer {
                if self.generation == token {
                    self.worker = nil; self.workerMode = nil; self.isWorking = false; self.activeSessionID = nil
                }
            }
            // True once everyday text has met a wrong setup on the PC: it then waits for the lessons.
            var everydayGoesLast = false
            do {
                while self.enabled, self.generation == token, !self.queue.isEmpty {
                    try Task.checkCancellation()
                    self.workerMode = self.queue.first?.request.mode
                    try await self.waitUntilDue(token: token)
                    await MioMaintenanceState.shared.waitForExclusive()
                    try Task.checkCancellation()
                    guard self.generation == token, !MioMaintenanceState.shared.blocksWork,
                          let connection = self.connection, try await self.connectionStillMatches(connection, token: token)
                    else { throw MioCloudError.changedConfiguration }
                    guard !self.queue.isEmpty else { break }
                    if !everydayGoesLast { self.promoteDueEverydayText() }
                    let work = self.queue.removeFirst()
                    // Marks the part as taken during the connection check too, so the notes button
                    // cannot queue it a second time.
                    if work.request.mode == .lesson { self.activeSessionID = work.session.id }
                    do {
                        let prepared = try await self.prepareConnection(connection, work.request.mode == .lesson ? .lesson : .everyday)
                        try Task.checkCancellation()
                        guard self.enabled, self.generation == token, try await self.connectionStillMatches(connection, token: token),
                              prepared.connection.observedConfigurationRevision == connection.observedConfigurationRevision else {
                            throw MioCloudError.gateway(409, .configurationChanged)
                        }
                        self.quotaResetAt = prepared.status.quota?.resetAt.flatMap(MioAnalysisResult.parseDate)
                        self.acceptsBacklogBatches = Self.acceptsBacklog(prepared.status)
                        let session = work.request.mode == .everyday ? (self.latestSessions[work.session.id] ?? work.session) : work.session
                        var request = work.request
                        if request.mode == .everyday {
                            request = try MioEverydayContext.request(fragments: request.fragments, session: session,
                                eligibleSegmentIDs: work.eligibleSegmentIDs, continuityStartedAt: work.continuityStartedAt,
                                decisions: assistant.analysisDecisions, shrink: self.everydayShrink)
                            if session.captureGaps?.contains(where: { $0.endedAt == work.continuityStartedAt }) == true {
                                request.contextLimited = true
                            }
                        }
                        if request.mode == .lesson {
                            // Version 2 (exam hints, speaker roles, subject) only where the gateway
                            // offers it; an older gateway keeps getting exactly the v1 request.
                            request.usesLessonNotesV2 = prepared.status.tasks[.lesson].capabilities
                                .contains(Self.lessonNotesV2Capability)
                        }
                        request.queueSize = self.queue.count + 1
                        self.workerMode = request.mode; self.activeSessionID = session.id; self.isWorking = true
                        self.status = request.mode == .lesson ? "AI skriver detaljerade lektionsanteckningar …" : "AI granskar senaste textutdraget …"
                        if request.mode == .everyday, self.windowOpenedAt.map({ work.enqueuedAt > $0 }) ?? true {
                            self.windowOpenedAt = self.now()
                        }
                        self.lastSentAt = self.now()
                        let result: MioAnalysisResult
                        do {
                            // Transport may perform a slow status preflight before model access.
                            // A full minute after completion conservatively spaces actual model calls.
                            defer { self.lastSentAt = self.now() }
                            result = try await self.send(request, prepared.connection)
                        }
                        // A temporary export barrier must queue an already completed result,
                        // then recheck consent/deletion before admitting its local write.
                        await MioMaintenanceState.shared.waitForExclusive()
                        try Task.checkCancellation()
                        guard self.enabled, self.generation == token, !MioMaintenanceState.shared.blocksWork else { return }
                        guard try await self.connectionStillMatches(connection, token: token) else { throw MioCloudError.changedConfiguration }
                        if let metadata = result.metadata { self.lessonInterval = TimeInterval(metadata.lessonIntervalSeconds) }
                        let count = try await assistant.applyAnalysis(result, request: request, session: session)
                        if request.mode == .everyday { self.relaxEverydayShrink() }
                        self.activeSessionID = nil; self.sentBatches += 1
                        self.consecutivePauses = 0
                        self.status = "Senast analyserat \(self.now().formatted(date: .omitted, time: .shortened)). \(count) nya förslag."
                        if request.mode == .lesson {
                            self.status = MioLessonDocument(session: session, records: assistant.analyses).progress
                            self.reportIfLessonNotesComplete(session, assistant: assistant)
                        }
                        self.isWorking = false
                    } catch {
                        // Failures that depend on the batch's content (too large, cut off, refused,
                        // invalid answer) shrink, split or skip that work; they never stop AI and
                        // the same request is never resent unchanged in a loop.
                        let needsSmaller = MioWorkSplit.needsSmallerRequest(error)
                        let refused = MioLessonRetry.isRefusal(error) || MioLessonRetry.isRefusedRequest(error)
                        if MioLessonRetry.isRefusedRequest(error) {
                            MioLog.error(.ai, "Gateway refused an analysis request body; the batch is skipped", value: work.request.fragments.count)
                        }
                        let rejected = refused || MioLessonRetry.isRejectedAnswer(error)
                        if work.request.mode == .lesson, needsSmaller || rejected,
                           self.generation == token, self.enabled {
                            // The same part can never fit or is refused again: go straight to splitting it.
                            if needsSmaller || refused {
                                let key = MioLessonRetry.key(work.request.fragments)
                                self.lessonRejections[key] = max(self.lessonRejections[key] ?? 0, MioLessonRetry.attemptsPerPart - 1)
                            }
                            try await self.handleRejectedLessonPart(work, assistant: assistant, token: token)
                            continue
                        }
                        // The lesson task has its own model on the PC. When that one is set up
                        // wrong the notes wait for the next start and everyday goes on (MIO-44).
                        if work.request.mode == .lesson, case MioCloudError.gateway(_, .taskConfigurationInvalid) = error,
                           self.generation == token, self.enabled {
                            self.queue.removeAll { $0.request.mode == .lesson }
                            self.isWorking = false; self.activeSessionID = nil
                            self.status = "Lektionsanteckningarna väntar: AI för lektioner är fel inställd på datorn. Övrig AI fortsätter."
                            continue
                        }
                        // The other way round: a wrong everyday task must not take the waiting
                        // lesson notes with it. The text stays in the queue behind them, and with no
                        // lesson left it is tried again, or AI stops and says why.
                        if work.request.mode == .everyday, case MioCloudError.gateway(_, .taskConfigurationInvalid) = error,
                           self.generation == token, self.enabled, self.queue.contains(where: { $0.request.mode == .lesson }) {
                            everydayGoesLast = true
                            let everyday = [work] + self.queue.filter { $0.request.mode == .everyday }
                            self.queue = self.queue.filter { $0.request.mode == .lesson } + everyday
                            self.isWorking = false; self.activeSessionID = nil
                            continue
                        }
                        if work.request.mode == .everyday, needsSmaller || rejected,
                           self.generation == token, self.enabled {
                            self.handleRejectedEverydayWork(work, needsSmaller: needsSmaller)
                            continue
                        }
                        // Quota, rate limits and an unreachable PC pause instead of stopping AI.
                        guard self.generation == token, !(error is CancellationError),
                              (try? await self.connectionStillMatches(connection, token: token)) == true,
                              let deadline = MioAnalysisSchedule.retryDeadline(after: error, now: self.now(),
                                                                                quotaResetAt: self.quotaResetAt)
                        else { throw error }
                        MioConnectionDiscovery.shared.handle(error: error)
                        self.queue.insert(work, at: 0)
                        self.isWorking = false; self.activeSessionID = nil
                        self.pause(until: MioAnalysisSchedule.backoff(deadline, now: self.now(),
                                                                       consecutivePauses: self.consecutivePauses), after: error)
                        self.consecutivePauses += 1
                    }
                }
            } catch is CancellationError {
                // Explicit cancellation rejects every late response before persistence.
            } catch {
                if self.generation == token {
                    guard let connection = self.connection, self.configurationMatches(connection) else {
                        MioConnectionDiscovery.shared.invalidate()
                        self.disable()
                        self.errorMessage = "Anslutningen till datorn ändrades. AI startar igen när parningen är klar."
                        self.status = "AI stoppades eftersom anslutningen till datorn ändrades."
                        return
                    }
                    MioConnectionDiscovery.shared.handle(error: error)
                    self.fail(MioErrorText.sentence(for: error))
                }
            }
        }
    }

    /// Retries, splits or marks a lesson part whose answer was rejected; never stops AI, so
    /// everyday analysis keeps running. The lesson interval still spaces every new attempt.
    private func handleRejectedLessonPart(_ work: Work, assistant: MioAssistantViewModel, token: UUID) async throws {
        isWorking = false; activeSessionID = nil
        let key = MioLessonRetry.key(work.request.fragments)
        let failures = (lessonRejections[key] ?? 0) + 1
        lessonRejections[key] = failures
        switch MioLessonRetry.action(failures: failures, depth: work.lessonDepth, fragments: work.request.fragments) {
        case .retry:
            queue.insert(work, at: 0)
            status = "AI gav ett ogiltigt svar för en lektionsdel. Försöker igen."
        case .split(let halves):
            let parts = halves.map {
                Work(session: work.session, request: MioAnalysisRequest(mode: .lesson, timeZone: work.request.timeZone, fragments: $0),
                     lessonDepth: work.lessonDepth + 1)
            }
            queue.insert(contentsOf: parts, at: 0)
            status = "AI gav ogiltiga svar för en lektionsdel. Delar upp den i mindre delar."
        case .markUnprocessed:
            // An export or backup refuses writes while it reads; wait for it like a saved part does.
            await MioMaintenanceState.shared.waitForExclusive()
            try Task.checkCancellation()
            guard enabled, generation == token, !MioMaintenanceState.shared.blocksWork else { throw CancellationError() }
            lessonRejections[key] = nil
            try await assistant.markLessonPartUnprocessed(request: work.request, session: work.session)
            status = MioLessonDocument(session: work.session, records: assistant.analyses).progress
            reportIfLessonNotesComplete(work.session, assistant: assistant)
        }
    }

    /// Everyday text the provider cannot take as sent. Resending it unchanged repeated the same
    /// failure every minute without end (2026-11-15). A too-large or cut-off batch is sent again
    /// in smaller batches; text that still fails, and an answer rejected as invalid, is skipped
    /// so the queue moves on. Never stops AI.
    private func handleRejectedEverydayWork(_ work: Work, needsSmaller: Bool) {
        isWorking = false; activeSessionID = nil
        let fragments = work.request.fragments
        // One excerpt cannot be split further; raising the shrink for it would only make every
        // later batch smaller (ultrareview A4). It is skipped like a rejected answer.
        if needsSmaller, fragments.count > 1 {
            everydayShrink = min(MioWorkSplit.maximumShrink, everydayShrink + 1)
            everydaySuccesses = 0
            let parts = MioEverydayContext.batches(fragments, shrink: everydayShrink).map {
                Work(session: work.session,
                     request: MioAnalysisRequest(mode: .everyday, timeZone: work.request.timeZone, fragments: $0),
                     enqueuedAt: work.enqueuedAt, waited: work.waited, continuityStartedAt: work.continuityStartedAt,
                     eligibleSegmentIDs: work.eligibleSegmentIDs, isFinal: work.isFinal)
            }
            queue.insert(contentsOf: parts, at: 0)
            status = "Textutdraget var för stort för AI-tjänsten. Skickar det i mindre delar."
        } else {
            skippedFragmentIDs.formUnion(fragments.map(\.id))
            recordSkipped(Set(fragments.map(\.id)), now())
            status = "AI kunde inte tolka ett textutdrag. Det hoppades över; texten finns kvar lokalt."
        }
    }

    private func relaxEverydayShrink() {
        guard everydayShrink > 0 else { everydaySuccesses = 0; return }
        everydaySuccesses += 1
        if everydaySuccesses >= Self.shrinkRelaxCalls { everydayShrink -= 1; everydaySuccesses = 0 }
    }

    nonisolated static let lessonNotesV2Capability = "lesson-notes-v2"

    /// Called once the last part of a lesson's notes is saved or marked as unprocessed.
    private func reportIfLessonNotesComplete(_ session: MioSession, assistant: MioAssistantViewModel) {
        guard MioLessonDocument(session: session, records: assistant.analyses).isComplete,
              !queue.contains(where: { $0.session.id == session.id && $0.request.mode == .lesson }) else { return }
        onLessonNotesComplete?(session)
    }

    nonisolated static func acceptsBacklog(_ status: MioGatewayStatusV2) -> Bool {
        status.tasks[.everyday].capabilities.contains(MioEverydayContext.backlogCapability)
    }

    private func refreshPendingEveryday() {
        let oldest = queue.lazy.filter { $0.request.mode == .everyday }
            .flatMap(\.request.fragments).compactMap { MioAnalysisResult.parseDate($0.occurredAt) }.min()
        if oldest != pendingEverydaySince { pendingEverydaySince = oldest }
    }

    private func fail(_ message: String) {
        disable()
        errorMessage = message + " AI startar igen nästa gång du öppnar Mio, eller med Starta AI igen i Inställningar."
        status = "AI stoppad. Lokal transkription fortsätter."
    }
}
