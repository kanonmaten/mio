import Foundation
import XCTest
@testable import Mio

/// "Mio, kom ihåg" and "Mio, notera" (grilling 2026-11-19, rule change approved 2026-11-20):
/// the local grammar, saving straight away with Ångra for 24 hours, the vibration outcome and
/// the text-free count of Nej and Ångra.
final class MioDirectNoteTests: XCTestCase {
    private var calendar: Calendar = {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Europe/Stockholm")!
        return calendar
    }()

    /// Wednesday 18 November 2026, 10.00 in Stockholm.
    private var wednesday: Date { date(day: 18, hour: 10) }

    private func date(day: Int, hour: Int = 0, minute: Int = 0) -> Date {
        calendar.date(from: DateComponents(year: 2026, month: 11, day: day, hour: hour, minute: minute))!
    }

    private func command(_ text: String, file: StaticString = #filePath, line: UInt = #line) -> MioDirectCommand? {
        let parses = MioDirectCommandGrammar.parse(text, now: wednesday, calendar: calendar)
        guard parses.count == 1, case .command(let command) = parses[0] else {
            XCTFail("Expected one command in: \(text)", file: file, line: line)
            return nil
        }
        return command
    }

    // MARK: Grammar

    func testKomIhagGoesToRemindersAndNoteraBecomesAMioNote() throws {
        let reminder = try XCTUnwrap(command("Mio, kom ihåg att köpa mjölk."))
        XCTAssertEqual(reminder.phrase, .remember)
        XCTAssertEqual(reminder.destination, .reminders)
        XCTAssertEqual(reminder.text, "Köpa mjölk")
        XCTAssertNil(reminder.date)

        let note = try XCTUnwrap(command("Mio, notera att provet gäller kapitel tre. Det är viktigt."))
        XCTAssertEqual(note.phrase, .note)
        XCTAssertEqual(note.destination, .mioNote)
        XCTAssertEqual(note.text, "Provet gäller kapitel tre. Det är viktigt", "a note keeps every sentence")
        XCTAssertNil(note.date)

        let cut = try XCTUnwrap(command("Mio, kom ihåg att ta med boken. Sen gick vi till bussen."))
        XCTAssertEqual(cut.text, "Ta med boken", "a reminder keeps only the first sentence")
    }

    func testDaysAndClockTimesWithoutAI() throws {
        let friday = try XCTUnwrap(command("Mio, kom ihåg att lämna in uppsatsen på fredag"))
        XCTAssertEqual(friday.destination, .reminders)
        XCTAssertEqual(friday.date, date(day: 20))
        XCTAssertFalse(friday.hasTime)

        let tomorrow = try XCTUnwrap(command("Mio, kom ihåg att ringa mormor i morgon klockan 18"))
        XCTAssertEqual(tomorrow.destination, .reminders, "a time without a place stays a reminder")
        XCTAssertEqual(tomorrow.date, date(day: 19, hour: 18))
        XCTAssertTrue(tomorrow.hasTime)

        XCTAssertEqual(command("Mio, kom ihåg att plugga klockan nio")?.date, date(day: 19, hour: 9), "09.00 has passed, so tomorrow")
        XCTAssertEqual(command("Mio, kom ihåg att träna klockan tre")?.date, date(day: 18, hour: 15), "a bare 3 is the afternoon")
        XCTAssertEqual(command("Mio, kom ihåg att handla kl. 16.30")?.date, date(day: 18, hour: 16, minute: 30))
        XCTAssertEqual(command("Mio, kom ihåg simningen i övermorgon")?.date, date(day: 20))
        XCTAssertEqual(command("Mio, kom ihåg matteläxan på onsdag")?.date, date(day: 25), "today's weekday means next week")
        XCTAssertEqual(command("Mio, kom ihåg att jag har gympa i dag")?.date, date(day: 18))
    }

    /// It is Wednesday 10.00 (MIO-112).
    func testThePartOfTheDayDecidesTheHour() throws {
        XCTAssertEqual(command("Mio, kom ihåg att ringa mormor i kväll klockan åtta")?.date, date(day: 18, hour: 20))
        XCTAssertEqual(command("Mio, kom ihåg att ringa mormor ikväll klockan 8")?.date, date(day: 18, hour: 20))
        XCTAssertEqual(command("Mio, kom ihåg att träna i morgon kväll klockan sju")?.date, date(day: 19, hour: 19))
        XCTAssertEqual(command("Mio, kom ihåg att träna klockan nio på kvällen")?.date, date(day: 18, hour: 21))
        XCTAssertEqual(command("Mio, kom ihåg filmen på fredag kväll klockan åtta")?.date, date(day: 20, hour: 20))
        for (words, day, hour, minute) in [
            ("på fredag kväll 19.30", 20, 19, 30), ("på fredagen 14.30", 20, 14, 30), ("i morgon kväll 19.30", 19, 19, 30),
            ("i morgon bitti 07.30", 19, 7, 30), ("på fredag morgon 07.30", 20, 7, 30), ("i övermorgon 14.30", 20, 14, 30),
            // After a part of the day the second half is never a month.
            ("i morgon bitti 07.05", 19, 7, 5), ("på fredagskväll 19.10", 20, 19, 10), ("på fredag morgon 07.05", 20, 7, 5),
        ] {
            let read = command("Mio, kom ihåg att ringa mormor \(words)")
            XCTAssertEqual(read?.date, date(day: day, hour: hour, minute: minute), words)
            XCTAssertEqual(read?.hasTime, true, words)
            XCTAssertEqual(read?.isTimeUncertain, false, words)
        }
        XCTAssertEqual(command("Mio, kom ihåg att ringa mormor på fredag 14.12")?.isTimeUncertain, true, "could be 14 December")
        XCTAssertEqual(command("Mio, kom ihåg att gå ut med hunden i morgon klockan sex på morgonen")?.date, date(day: 19, hour: 6))
        XCTAssertEqual(command("Mio, kom ihåg medicinen i morgon bitti klockan sex")?.date, date(day: 19, hour: 6))
        XCTAssertEqual(command("Mio, kom ihåg bussen i morgon kl 06.30")?.date, date(day: 19, hour: 6, minute: 30))
        XCTAssertEqual(command("Mio, kom ihåg väskan i natt klockan två")?.date, date(day: 19, hour: 2))
        XCTAssertEqual(command("Mio, kom ihåg att ringa i dag klockan åtta")?.date, date(day: 18, hour: 20), "08.00 has passed, and she said today")
    }

    func testSpokenClockPhrases() throws {
        let expected: [(String, Date)] = [
            ("klockan halv tre", date(day: 18, hour: 14, minute: 30)),
            ("halv tre", date(day: 18, hour: 14, minute: 30)),
            ("halv ett", date(day: 18, hour: 12, minute: 30)),
            ("fem i halv tre", date(day: 18, hour: 14, minute: 25)),
            ("fem över halv tre", date(day: 18, hour: 14, minute: 35)),
            ("kvart i tre", date(day: 18, hour: 14, minute: 45)),
            ("klockan kvart i ett", date(day: 18, hour: 12, minute: 45)),
            ("kvart över elva", date(day: 18, hour: 11, minute: 15)),
            ("tio i tre", date(day: 18, hour: 14, minute: 50)),
            ("tjugo över tre", date(day: 18, hour: 15, minute: 20)),
            ("tio över åtta i kväll", date(day: 18, hour: 20, minute: 10)),
            ("klockan arton trettio", date(day: 18, hour: 18, minute: 30)),
            ("klockan fjorton och trettio", date(day: 18, hour: 14, minute: 30)),
            ("klockan femton över elva", date(day: 18, hour: 11, minute: 15)),
            ("tjugofem i tre", date(day: 18, hour: 14, minute: 35)),
            ("i morgon 14.30", date(day: 19, hour: 14, minute: 30)),
            ("i morgon 14:10", date(day: 19, hour: 14, minute: 10))
        ]
        for (phrase, moment) in expected {
            let parsed = try XCTUnwrap(command("Mio, kom ihåg att ringa \(phrase)"), phrase)
            XCTAssertEqual(parsed.date, moment, phrase)
            XCTAssertTrue(parsed.hasTime, phrase)
            XCTAssertFalse(parsed.isTimeUncertain, phrase)
        }
    }

    func testNumbersThatAreNoClockTime() throws {
        for text in ["läsa kapitel 4.12", "ta med 12.50 till fikat", "provet 14.12", "träna fem i två grupper",
                     "köpa en klocka", "ställa klockan", "vattna en klen växt", "plugga i tre veckor"] {
            let parsed = try XCTUnwrap(command("Mio, kom ihåg att \(text)"), text)
            XCTAssertFalse(parsed.hasTime, text)
            XCTAssertFalse(parsed.isTimeUncertain, text)
            XCTAssertNil(parsed.date, text)
        }
    }

    func testATimeThatPassedOrCannotBeReadIsUncertain() throws {
        for text in ["i förmiddag klockan nio", "i dag kl 08.00", "klockan strax efter tre", "klockan 25", "i kväll klockan tolv",
                     "på fredag 14.12"] {
            XCTAssertTrue(try XCTUnwrap(command("Mio, kom ihåg att ringa \(text)"), text).isTimeUncertain, text)
        }
    }

    func testTimeAndPlaceWaitForCalendar() throws {
        let dentist = try XCTUnwrap(command("Mio, kom ihåg tandläkaren på fredag klockan 14 hos Folktandvården"))
        XCTAssertEqual(dentist.destination, .calendar)
        XCTAssertEqual(dentist.date, date(day: 20, hour: 14))
        XCTAssertTrue(dentist.hasTime)

        XCTAssertEqual(command("Mio, notera att vi ses i biblioteket kl. 15.30")?.destination, .calendar)
        XCTAssertEqual(command("Mio, kom ihåg att vi ska på en fest klockan 20")?.destination, .calendar)
        XCTAssertEqual(command("Mio, kom ihåg biblioteket på torsdag")?.destination, .reminders, "a place without a time is a reminder")
        XCTAssertEqual(command("Mio, kom ihåg att ringa i morgon klockan 17")?.destination, .reminders, "i morgon is a day, not a place")
        for text in ["svara på mejlet klockan 15", "titta på matchen klockan 20", "sätta på ugnen klockan 17",
                     "se på matchen klockan 20", "svara gärna på mejlet klockan 15"] {
            XCTAssertEqual(command("Mio, kom ihåg att \(text)")?.destination, .reminders, text)
        }
        XCTAssertEqual(command("Mio, kom ihåg att svara på mejlet i skolan klockan 15")?.destination, .calendar, "the place still counts")
        XCTAssertEqual(command("Mio, kom ihåg att träna på gymmet klockan 15")?.destination, .calendar)
    }

    /// The button reads sessions that are days old: "i morgon" is the day after she said it.
    func testDaysCountFromWhenTheWordsWereSaid() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let repository = MioAssistantRepository(storageURL: root.appendingPathComponent("assistant.json"))
        let calendar = Calendar.current
        let now = Date.now, spoken = try XCTUnwrap(calendar.date(byAdding: .day, value: -3, to: now))
        func said(_ text: String) -> TranscriptSegment {
            TranscriptSegment(createdAt: spoken, audioStartedAt: spoken, audioEndedAt: spoken, text: text, containsMio: true)
        }
        let session = MioSession(startedAt: spoken, endedAt: spoken.addingTimeInterval(60), transcripts: [
            said("Mio, kom ihåg att ringa mamma i morgon"), said("Mio, kom ihåg att köpa mjölk")])
        let found = try await repository.detectNewSuggestions(in: session, now: now)
        XCTAssertEqual(found.count, 2)
        XCTAssertEqual(found[0].scheduledAt, calendar.date(byAdding: .day, value: 1, to: calendar.startOfDay(for: spoken)))
        XCTAssertEqual(found[0].direct?.isTimeUncertain, true, "the day has passed, so it waits under Förslag")
        XCTAssertNil(found[1].direct?.isTimeUncertain, "no day was said, so nothing has passed")
    }

    func testNothingUsableAfterTheWakePhraseIsNotUnderstood() {
        for text in ["Mio, kom ihåg", "Mio, kom ihåg att.", "Mio, notera det", "Mio notera:"] {
            XCTAssertEqual(MioDirectCommandGrammar.parse(text, now: wednesday, calendar: calendar), [.notUnderstood], text)
        }
        XCTAssertTrue(MioDirectCommandGrammar.parse("Mio, vad är klockan?", now: wednesday, calendar: calendar).isEmpty)
        let mixed = MioDirectCommandGrammar.parse("Mio, kom ihåg. Mio, notera att vi har prov", now: wednesday, calendar: calendar)
        XCTAssertEqual(mixed.count, 2)
        XCTAssertEqual(mixed.first, .notUnderstood)
    }

    func testDirectProposalCarriesItsOriginAndDecodesWithoutIt() throws {
        let segment = TranscriptSegment(text: "Mio, kom ihåg att lämna in uppsatsen på fredag", containsMio: true)
        let suggestion = try XCTUnwrap(MioLocalSuggestionEngine.suggestions(from: segment, sessionID: UUID(), now: wednesday,
                                                                            calendar: calendar).first)
        XCTAssertEqual(suggestion.kind, .task)
        XCTAssertEqual(suggestion.direct, MioDirectOrigin(destination: .reminders, hasDate: true, hasTime: false))
        XCTAssertEqual(suggestion.isAllDay, true)
        XCTAssertEqual(suggestion.scheduledAt, date(day: 20))
        let decoded = try JSONDecoder().decode(MioSuggestion.self, from: JSONEncoder().encode(suggestion))
        XCTAssertEqual(decoded, suggestion)

        var legacy = MioSuggestion(kind: .note, title: "Äldre förslag")
        legacy.direct = nil
        let older = try JSONDecoder().decode(MioSuggestion.self, from: JSONEncoder().encode(legacy))
        XCTAssertNil(older.direct)
        let item = try JSONDecoder().decode(MioContentItem.self, from: JSONEncoder().encode(MioContentItem(kind: .note, title: "Äldre post")))
        XCTAssertNil(item.direct)
    }

    // MARK: Ångra window and the count

    func testUndoIsOfferedForTwentyFourHours() {
        let saved = wednesday
        let record = MioDirectRecord(destination: .reminders, savedAt: saved)
        XCTAssertTrue(record.canUndo(at: saved))
        XCTAssertTrue(record.canUndo(at: saved.addingTimeInterval(24 * 60 * 60 - 1)))
        XCTAssertFalse(record.canUndo(at: saved.addingTimeInterval(24 * 60 * 60)))
    }

    func testTallyCountsWithoutText() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "MioDirectNoteTests-\(UUID())"))
        XCTAssertEqual(MioDirectNoteTally.load(from: defaults), MioDirectNoteTally())
        MioDirectNoteTally.record(.saved, in: defaults)
        MioDirectNoteTally.record(.saved, in: defaults)
        MioDirectNoteTally.record(.undone, in: defaults)
        MioDirectNoteTally.record(.rejected, in: defaults)
        MioDirectNoteTally.record(.waiting, in: defaults)
        XCTAssertEqual(MioDirectNoteTally.load(from: defaults), MioDirectNoteTally(saved: 2, waiting: 1, undone: 1, rejected: 1))
        let stored = try XCTUnwrap(defaults.data(forKey: MioDirectNoteTally.key))
        XCTAssertEqual(Set(try XCTUnwrap(JSONSerialization.jsonObject(with: stored) as? [String: Int]).keys),
                       ["saved", "waiting", "undone", "rejected"], "only numbers are stored")
        MioDirectNoteTally.reset(in: defaults)
        XCTAssertEqual(MioDirectNoteTally.load(from: defaults), MioDirectNoteTally())
    }

    // MARK: Workflow

    @MainActor
    private final class FakeReminders {
        var access: MioReminderAccess = .granted
        var saved: [MioReminderDraft] = []
        var removed: [String] = []
        /// Reminders' current identifiers, as after a full sync; nil keeps every identifier found.
        var known: Set<String>?
        var port: MioReminderPort {
            MioReminderPort(access: { self.access }, requestAccess: { self.access == .granted },
                lists: { [] }, defaultListID: { nil },
                save: { draft in self.saved.append(draft); return "reminder-\(self.saved.count)" }, upcoming: { _ in [] },
                remove: { identifier, _ in
                    if let known = self.known, !known.contains(identifier) { throw MioReminderError.notFound }
                    self.removed.append(identifier)
                })
        }
    }

    @MainActor
    private struct Fixture {
        let root: URL
        let workflow: MioWorkflowCoordinator
        let capture: MioViewModel
        let assistant: MioAssistantRepository
        let content: MioContentRepository
        let defaults: UserDefaults
    }

    @MainActor
    private func makeFixture(_ reminders: FakeReminders) async throws -> Fixture {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("MioDirectNoteTests-\(UUID())")
        let assistant = MioAssistantRepository(storageURL: root.appendingPathComponent("assistant.json"))
        let content = MioContentRepository(storageURL: root.appendingPathComponent("content.json"), exportDirectoryURL: root)
        let capture = MioViewModel(repository: SessionRepository(storageURL: root.appendingPathComponent("sessions.json")))
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "MioDirectNoteTests-\(UUID())"))
        let workflow = MioWorkflowCoordinator(capture: capture, content: MioContentViewModel(repository: content),
            assistant: MioAssistantViewModel(repository: assistant), analysis: MioAnalysisCoordinator(),
            journal: MioDeletionJournal(storageURL: root.appendingPathComponent("operations.json")),
            systemActions: MioSystemActionPort(cancel: { _ in .success }, removeAll: { .success }),
            reminders: reminders.port, pendingLessonDefaults: defaults)
        await workflow.bootstrap()
        return Fixture(root: root, workflow: workflow, capture: capture, assistant: assistant, content: content, defaults: defaults)
    }

    /// Hands a finalized everyday segment to the workflow as capture does, and waits for the result.
    @MainActor
    private func speak(_ text: String, in f: Fixture, until done: @MainActor () async -> Bool) async throws -> MioSession {
        let session = MioSession(startedAt: .now.addingTimeInterval(-60),
                                 transcripts: [TranscriptSegment(text: text, containsMio: true)])
        f.capture.currentSession = session
        f.capture.onFinalizedTranscript?(session)
        for _ in 0..<20_000 {
            if await done() { return session }
            await Task.yield()
        }
        XCTFail("Den direkta anteckningen blev inte klar")
        return session
    }

    @MainActor
    func testKomIhagIsSavedToRemindersAtOnceAndAngraRemovesItCompletely() async throws {
        let reminders = FakeReminders()
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        var feedback: [MioDirectFeedback] = []
        f.capture.directFeedback = { feedback.append($0) }
        let session = try await speak("Mio, kom ihåg att köpa mjölk", in: f) { !feedback.isEmpty }

        XCTAssertEqual(feedback, [.saved], "two short vibrations")
        XCTAssertEqual(reminders.saved.map(\.title), ["Köpa mjölk"])
        XCTAssertNil(reminders.saved.first?.dueDate)
        let items = try await f.content.loadItems()
        let item = try XCTUnwrap(items.first)
        XCTAssertEqual(item.handoff?.destination, .reminders)
        XCTAssertEqual(item.handoff?.externalIdentifier, "reminder-1")
        XCTAssertEqual(item.direct?.destination, .reminders)
        XCTAssertEqual(item.sessionID, session.id)
        let pending = try await f.assistant.loadDocument().suggestions
        XCTAssertTrue(pending.isEmpty, "nothing waits under Förslag")
        XCTAssertEqual(MioDirectNoteTally.load(from: f.defaults).saved, 1)

        // An unfinished deletion refuses the undo before the reminder is touched.
        MioMaintenanceState.shared.setRecoveryBlocked(true)
        let blocked = await f.workflow.undoDirect(id: item.id)
        MioMaintenanceState.shared.setRecoveryBlocked(false)
        XCTAssertFalse(blocked.isSuccess)
        XCTAssertTrue(reminders.removed.isEmpty)

        let undo = await f.workflow.undoDirect(id: item.id)
        XCTAssertEqual(undo, .success)
        XCTAssertEqual(reminders.removed, ["reminder-1"], "the reminder is removed from Reminders")
        let remaining = try await f.content.loadItems()
        XCTAssertTrue(remaining.isEmpty)
        let left = try await f.assistant.loadDocument().suggestions
        XCTAssertTrue(left.isEmpty, "and nothing is left under Förslag")
        XCTAssertEqual(MioDirectNoteTally.load(from: f.defaults).undone, 1)

        // The same segment is never saved again.
        f.capture.onFinalizedTranscript?(session)
        for _ in 0..<2_000 { await Task.yield() }
        XCTAssertEqual(reminders.saved.count, 1)
        XCTAssertEqual(feedback, [.saved])
    }

    /// Parts of one stretch of listening: every part but the last was cut while she kept talking.
    private func cutSpeech(_ texts: [String], pause: TimeInterval = 0.4, lastContinues: Bool = false) -> [TranscriptSegment] {
        var start = Date.now.addingTimeInterval(-60)
        return texts.enumerated().map { index, text in
            var segment = TranscriptSegment(createdAt: start, audioStartedAt: start, audioEndedAt: start.addingTimeInterval(8),
                                            text: text, containsMio: MioWakeWordDetector.containsWakeWord(in: text))
            if index < texts.count - 1 || lastContinues { segment.speechContinues = true }
            start = start.addingTimeInterval(8 + pause)
            return segment
        }
    }

    func testAnInstructionCutByAPauseIsReadAsOne() {
        let read = { (segments: [TranscriptSegment]) in MioDirectCommandGrammar.instructionText(at: 0, in: segments) }
        for (texts, joined) in [
            (["Vi går nu. Mio,", "kom ihåg att köpa mjölk. Ska vi gå?"], "Vi går nu. Mio kom ihåg att köpa mjölk"),
            (["Mio, kom", "ihåg att köpa mjölk."], "Mio, kom ihåg att köpa mjölk"),
            (["Mio, kom ihåg.", "Att köpa mjölk."], "Mio, kom ihåg Att köpa mjölk"),
            (["Mio, kom ihåg att", "köpa mjölk."], "Mio, kom ihåg att köpa mjölk"),
            (["Mio, kom ihåg att lämna in uppsatsen", "på fredag klockan 14. Hej."],
             "Mio, kom ihåg att lämna in uppsatsen på fredag klockan 14"),
        ] {
            XCTAssertEqual(read(cutSpeech(texts)), joined, texts[0])
            XCTAssertNil(read(cutSpeech([texts[0]], lastContinues: true)), "waits for the rest: \(texts[0])")
            XCTAssertEqual(read(cutSpeech([texts[0]])), texts[0], "nothing more was said: \(texts[0])")
            XCTAssertEqual(read(cutSpeech(texts, pause: 5)), texts[0], "too long a pause: \(texts[0])")
        }
        let joined = "Mio, kom ihåg att köpa mjölk Har du gjort läxan till fredag"
        for (first, second, expected) in [(1, 2, "Mio, kom ihåg att köpa mjölk"), (1, 1, joined), (nil, 2, joined),
                                          (1, nil, joined)] as [(Int?, Int?, String)] {
            var segments = cutSpeech(["Mio, kom ihåg att köpa mjölk", "Har du gjort läxan till fredag?"])
            segments[0].speaker = first; segments[1].speaker = second
            XCTAssertEqual(read(segments), expected, "speakers \(first ?? 0) and \(second ?? 0)")
        }
        for texts in [["Mio, kom ihåg att köpa mjölk.", "På fredag ska vi på bio."], ["Jag såg Mio", "kom ihåg det"],
                      ["Vi ses sen", "på fredag"], ["Mio, kom ihåg att", "Mio, kom ihåg att köpa mjölk."]] {
            XCTAssertEqual(read(cutSpeech(texts, lastContinues: true)), texts[0], "left as it was: \(texts[0])")
        }
    }

    @MainActor
    func testAnInstructionCutByAPauseIsSavedWithItsDay() async throws {
        let reminders = FakeReminders()
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        var feedback: [MioDirectFeedback] = []
        f.capture.directFeedback = { feedback.append($0) }
        let parts = cutSpeech(["Mio, kom ihåg att lämna in uppsatsen", "i övermorgon klockan 14."])
        var session = MioSession(startedAt: .now.addingTimeInterval(-60), transcripts: [parts[0]])
        f.capture.currentSession = session
        f.capture.onFinalizedTranscript?(session)
        for _ in 0..<2_000 { await Task.yield() }
        XCTAssertTrue(reminders.saved.isEmpty, "the rest is still being transcribed")
        session.transcripts.append(parts[1])
        f.capture.currentSession = session
        f.capture.onFinalizedTranscript?(session)
        for _ in 0..<20_000 { if !feedback.isEmpty { break }; await Task.yield() }
        XCTAssertEqual(feedback, [.saved])
        XCTAssertEqual(reminders.saved.count, 1)
        XCTAssertEqual(reminders.saved.first?.hasTime, true)
        let due = try XCTUnwrap(reminders.saved.first?.dueDate)
        let days = Calendar.current.dateComponents([.day], from: Calendar.current.startOfDay(for: .now),
                                                   to: Calendar.current.startOfDay(for: due)).day
        XCTAssertEqual(days, 2)
        XCTAssertEqual(Calendar.current.component(.hour, from: due), 14)
    }

    /// The other half can be lost, for example when the PC stops answering. Then the half that
    /// came is read as it is, both from the button and when listening ends.
    @MainActor
    func testAWaitingInstructionIsReadWhenNothingMoreComes() async throws {
        let reminders = FakeReminders()
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        let session = MioSession(startedAt: .now.addingTimeInterval(-60),
                                 transcripts: cutSpeech(["Mio, kom ihåg att köpa mjölk"], lastContinues: true))
        f.capture.currentSession = session
        f.capture.onFinalizedTranscript?(session)
        for _ in 0..<2_000 { await Task.yield() }
        XCTAssertTrue(reminders.saved.isEmpty)
        let outcome = await f.workflow.detectDirectCommands(in: session)
        XCTAssertEqual(outcome, .success)
        XCTAssertEqual(reminders.saved.map(\.title), ["Köpa mjölk"])
        // What the first search saved is not found again, so the button says that nothing is new.
        let again = await f.workflow.findDirectCommands(in: session)
        XCTAssertEqual(again, 0)
    }

    @MainActor
    func testAWaitingInstructionSurvivesAnInterruptionAndIsReadWhenListeningEnds() async throws {
        for (text, saved, expected) in [("Mio, kom ihåg att köpa mjölk", ["Köpa mjölk"], MioDirectFeedback.saved),
                                        ("Mio, kom ihåg att", [], .notUnderstood)] {
            let reminders = FakeReminders()
            let f = try await makeFixture(reminders)
            defer { try? FileManager.default.removeItem(at: f.root) }
            var feedback: [MioDirectFeedback] = []
            f.capture.directFeedback = { feedback.append($0) }
            let session = MioSession(startedAt: .now.addingTimeInterval(-60), transcripts: cutSpeech([text], lastContinues: true))
            f.capture.currentSession = session
            f.capture.onFinalizedTranscript?(session)
            f.capture.onCaptureStateChanged?(.interrupted)
            for _ in 0..<2_000 { await Task.yield() }
            XCTAssertTrue(reminders.saved.isEmpty, "the rest can still arrive: \(text)")
            XCTAssertTrue(feedback.isEmpty, text)
            f.capture.onCaptureStateChanged?(.stopping)
            f.capture.onCaptureStateChanged?(.paused)
            for _ in 0..<20_000 { if !feedback.isEmpty { break }; await Task.yield() }
            f.capture.onCaptureStateChanged?(.off)
            for _ in 0..<2_000 { await Task.yield() }
            XCTAssertEqual(feedback, [expected], "once: \(text)")
            XCTAssertEqual(f.capture.judgedInstructionID, session.transcripts.last?.id, "not judged again after resuming")
            XCTAssertEqual(reminders.saved.map(\.title), saved)
        }
    }

    /// A reminder for a time that has passed would never ring, so it waits for her (MIO-112).
    @MainActor
    func testAnUnreadableTimeWaitsUnderForslag() async throws {
        let reminders = FakeReminders()
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        var feedback: [MioDirectFeedback] = []
        f.capture.directFeedback = { feedback.append($0) }
        _ = try await speak("Mio, kom ihåg att ringa mormor klockan strax efter tre", in: f) { !feedback.isEmpty }
        XCTAssertEqual(feedback, [.notUnderstood])
        XCTAssertTrue(reminders.saved.isEmpty)
        let waiting = try await f.assistant.loadDocument().suggestions
        XCTAssertEqual(waiting.count, 1)
        XCTAssertEqual(waiting.first?.state, .pending)
        XCTAssertEqual(waiting.first?.direct?.isTimeUncertain, true)
    }

    @MainActor
    func testNoteraIsAMioNoteAndCalendarWaitsUnderForslag() async throws {
        let f = try await makeFixture(FakeReminders())
        defer { try? FileManager.default.removeItem(at: f.root) }
        var feedback: [MioDirectFeedback] = []
        f.capture.directFeedback = { feedback.append($0) }
        _ = try await speak("Mio, notera att provet gäller procent. Mio, kom ihåg tandläkaren i morgon klockan 14 hos Folktandvården",
                            in: f) { !feedback.isEmpty }
        XCTAssertEqual(feedback, [.saved])
        let saved = try await f.content.loadItems()
        let note = try XCTUnwrap(saved.first)
        XCTAssertEqual(note.kind, .note)
        XCTAssertEqual(note.title, "Provet gäller procent")
        XCTAssertNil(note.handoff, "a Mio note keeps its text in Mio")
        XCTAssertEqual(note.direct?.destination, .mioNote)

        let waiting = try await f.assistant.loadDocument().suggestions
        XCTAssertEqual(waiting.count, 1)
        XCTAssertEqual(waiting.first?.kind, .plan, "a calendar event is never saved silently")
        XCTAssertEqual(waiting.first?.direct?.destination, .calendar)
        XCTAssertEqual(waiting.first?.state, .pending)
        XCTAssertEqual(MioDirectNoteTally.load(from: f.defaults), MioDirectNoteTally(saved: 1, waiting: 1, undone: 0, rejected: 0))

        let rejected = await f.workflow.rejectSuggestion(id: try XCTUnwrap(waiting.first?.id))
        XCTAssertEqual(rejected, .success)
        XCTAssertEqual(MioDirectNoteTally.load(from: f.defaults).rejected, 1, "Nej on a direct instruction is counted")

        let undo = await f.workflow.undoDirect(id: note.id)
        XCTAssertEqual(undo, .success)
        let afterUndo = try await f.content.loadItems()
        XCTAssertTrue(afterUndo.isEmpty, "Ångra deletes the Mio note")
    }

    @MainActor
    func testWithoutRemindersAccessItWaitsUnderForslagWithOneLongVibration() async throws {
        let reminders = FakeReminders()
        reminders.access = .denied
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        var feedback: [MioDirectFeedback] = []
        f.capture.directFeedback = { feedback.append($0) }
        _ = try await speak("Mio, kom ihåg att köpa gympaskor", in: f) { !feedback.isEmpty }
        XCTAssertEqual(feedback, [.notUnderstood])
        XCTAssertTrue(reminders.saved.isEmpty)
        let items = try await f.content.loadItems()
        XCTAssertTrue(items.isEmpty)
        let waiting = try await f.assistant.loadDocument().suggestions
        XCTAssertEqual(waiting.map(\.title), ["Köpa gympaskor"], "nothing is lost; Ja in Förslag can send it later")
        XCTAssertEqual(MioDirectNoteTally.load(from: f.defaults).waiting, 1)
    }

    @MainActor
    func testAngraEndsAfterTwentyFourHoursButTheItemStays() async throws {
        let reminders = FakeReminders()
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        let savedAt = Date.now.addingTimeInterval(-25 * 60 * 60)
        let item = MioContentItem(kind: .task, title: "Köpa mjölk", createdAt: savedAt,
            handoff: MioHandoff(destination: .reminders, externalIdentifier: "reminder-9", sentAt: savedAt),
            direct: MioDirectRecord(destination: .reminders, savedAt: savedAt))
        _ = try await f.content.upsert(item)
        let late = await f.workflow.undoDirect(id: item.id)
        guard case .conflict = late else { return XCTFail("Ångra after 24 hours must be refused") }
        XCTAssertTrue(reminders.removed.isEmpty)
        let kept = try await f.content.loadItems()
        XCTAssertEqual(kept.map(\.id), [item.id], "the item stays")
    }

    @MainActor
    func testAngraNeverReportsAReminderItCouldNotFindAsRemoved() async throws {
        let reminders = FakeReminders()
        reminders.known = []
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        let savedAt = Date.now.addingTimeInterval(-60)
        let item = MioContentItem(kind: .task, title: "Köpa mjölk", createdAt: savedAt,
            handoff: MioHandoff(destination: .reminders, externalIdentifier: "reminder-1", sentAt: savedAt),
            direct: MioDirectRecord(destination: .reminders, savedAt: savedAt))
        _ = try await f.content.upsert(item)
        let undo = await f.workflow.undoDirect(id: item.id)
        XCTAssertEqual(undo, .failure(MioReminderError.notFound.localizedDescription))
        XCTAssertTrue(reminders.removed.isEmpty)
        let kept = try await f.content.loadItems()
        XCTAssertEqual(kept.map(\.id), [item.id], "not undone: the item stays")
        XCTAssertEqual(MioDirectNoteTally.load(from: f.defaults).undone, 0)
    }

    @MainActor
    func testHittaLokalaMioForslagSavesDirectInstructionsAtOnce() async throws {
        let reminders = FakeReminders()
        let f = try await makeFixture(reminders)
        defer { try? FileManager.default.removeItem(at: f.root) }
        let session = MioSession(startedAt: .now.addingTimeInterval(-600),
                                 transcripts: [TranscriptSegment(text: "Mio, kom ihåg att ringa mormor", containsMio: true)])
        f.capture.currentSession = session
        // The button, without any finalized-transcript callback.
        let found = await f.workflow.findDirectCommands(in: session)
        XCTAssertEqual(found, 1, "saved at once, and still counted as found")
        XCTAssertEqual(reminders.saved.map(\.title), ["Ringa mormor"])
        let items = try await f.content.loadItems()
        XCTAssertEqual(items.first?.direct?.destination, .reminders, "saved with Ångra, not left for a Ja")
        let waiting = try await f.assistant.loadDocument().suggestions
        XCTAssertTrue(waiting.isEmpty)
    }

    @MainActor
    func testOldUpgradeCleanupKeepsMioNotes() async throws {
        let f = try await makeFixture(FakeReminders())
        defer { try? FileManager.default.removeItem(at: f.root) }
        let note = MioContentItem(kind: .note, title: "Provet gäller procent",
                                  direct: MioDirectRecord(destination: .mioNote, savedAt: .now))
        let legacy = MioContentItem(kind: .note, title: "Gammal lokal anteckning")
        _ = try await f.content.upsert(note)
        _ = try await f.content.upsert(legacy)
        await f.workflow.removeLegacyItemsOnce()
        let kept = try await f.content.loadItems()
        XCTAssertEqual(kept.map(\.id), [note.id])
    }

    @MainActor
    func testLessonsTakeNoDirectInstructionsAndNeverVibrate() async throws {
        let f = try await makeFixture(FakeReminders())
        defer { try? FileManager.default.removeItem(at: f.root) }
        var feedback: [MioDirectFeedback] = []
        f.capture.directFeedback = { feedback.append($0) }
        let lesson = MioSession(startedAt: .now.addingTimeInterval(-60),
                                transcripts: [TranscriptSegment(text: "Mio, kom ihåg att plugga", containsMio: true)],
                                captureMode: .lesson)
        f.capture.currentSession = lesson
        f.capture.onFinalizedTranscript?(lesson)
        for _ in 0..<2_000 { await Task.yield() }
        XCTAssertTrue(feedback.isEmpty)
        let suggestions = try await f.assistant.loadDocument().suggestions
        XCTAssertTrue(suggestions.isEmpty)
    }
}
