import Foundation

/// The only two ways to address Mio directly (user decision 2026-11-19): "Mio, kom ihåg …" and
/// "Mio, notera …". A lone "Mio" is no longer direct address, so a name said in conversation
/// never saves anything or vibrates. The grammar is local and uses no AI.
enum MioWakePhrase: String, Codable, Hashable, Sendable {
    /// "Mio, kom ihåg …"
    case remember
    /// "Mio, notera …"
    case note
}

/// Where a direct instruction ends up, decided by its words (user decision 2026-11-19).
enum MioDirectDestination: String, Codable, Hashable, Sendable {
    /// "kom ihåg" without a time and a place: saved straight to Reminders.
    case reminders
    /// "notera" without a time and a place: saved straight in Mio.
    case mioNote
    /// A clock time and a place: never saved silently. It waits under Förslag and Ja opens
    /// Calendar's own sheet (rule changed with the user's approval 2026-11-20).
    case calendar

    var title: String {
        switch self {
        case .reminders: "Påminnelser"
        case .mioNote: "Mio-anteckning"
        case .calendar: "Kalender"
        }
    }
}

/// Stored on a proposal that came from a direct instruction. Additive and optional, so older
/// assistant documents decode unchanged.
struct MioDirectOrigin: Codable, Hashable, Sendable {
    var destination: MioDirectDestination
    /// The words named a day; without one a reminder has no due date.
    var hasDate: Bool
    /// The words named a clock time; a reminder then also alerts at that time.
    var hasTime: Bool
    /// True when the words named a time Mio could not read or that has already passed, so the
    /// proposal waits for her instead of being saved. Nil otherwise and in older documents.
    var isTimeUncertain: Bool?
}

/// Stored on a content item saved straight from a direct instruction. A direct instruction
/// counts as Yes, and Ångra undoes it for 24 hours; after that the item stays and only the
/// button goes away (rule changed with the user's approval 2026-11-20).
struct MioDirectRecord: Codable, Hashable, Sendable {
    static let undoWindow: TimeInterval = 24 * 60 * 60

    var destination: MioDirectDestination
    var savedAt: Date

    /// A clock set backwards (negative age) still allows undo rather than hiding it.
    func canUndo(at now: Date) -> Bool { now.timeIntervalSince(savedAt) < Self.undoWindow }
}

/// What the phone tells her after a direct instruction, only after direct address: two short
/// vibrations when it was saved (or put under Förslag for Calendar), one long when it was not
/// understood or could not be saved. Proposals AI picks up in the background never vibrate.
enum MioDirectFeedback: Equatable, Sendable {
    case saved
    case notUnderstood
}

struct MioDirectCommand: Equatable, Sendable {
    let phrase: MioWakePhrase
    /// Her words after the wake phrase, without a leading "att". Reminders and calendar events
    /// keep only the first sentence; a note keeps everything up to the next address.
    let text: String
    let destination: MioDirectDestination
    let date: Date?
    let hasTime: Bool
    /// The time could not be read or has already passed; the instruction waits under Förslag.
    var isTimeUncertain = false
}

enum MioDirectParse: Equatable, Sendable {
    case command(MioDirectCommand)
    /// The wake phrase was heard but nothing usable followed it.
    case notUnderstood
}

/// A narrow Swedish grammar on purpose: only an address at the start of a sentence counts, so
/// "Jag sa Mio, kom ihåg det" in a conversation is not an instruction.
enum MioDirectCommandGrammar {
    static let maximumTextLength = 10_000
    private static var swedish: Locale { Locale(identifier: "sv-SE") }

    // `[.!?\n]` before the address is a sentence boundary; "Mio" must be a whole word.
    // Quotes, brackets and dashes may stand between the boundary and "Mio" ("—Mio—kom ihåg").
    // After the phrase a full stop is left alone: it may be the boundary of the next address.
    private static let addressPattern = #"(?:^|[.!?\n])[\s"'“”«»(—–-]*mio\b[\s,.:;!)–—-]*(kom\s*ih[åa]g|notera)(?!\p{L})[\s,:;–—-]*"#
    private static let leadingFillerPattern = #"^(?:om att|att|om)\s+"#
    // "kl." is a clock abbreviation, not the end of a sentence.
    private static let sentenceEndPattern = #"(?<![Kk]l)[.!?](?=\s|$)"#

    static func containsWakePhrase(_ text: String) -> Bool { !addresses(in: text).isEmpty }

    static func parse(_ text: String, now: Date = .now, calendar: Calendar = .current) -> [MioDirectParse] {
        let found = addresses(in: text)
        return found.enumerated().map { index, address in
            let end = index + 1 < found.count ? found[index + 1].range.lowerBound : text.endIndex
            return parseCommand(String(text[address.range.upperBound..<end]), phrase: address.phrase, now: now, calendar: calendar)
        }
    }

    // "Mio", "Hej. Mio," or "Mio, kom" with nothing after it: the phrase itself was cut in two.
    private static let cutAddressPattern = #"(?:^|[.!?\n])[\s"'“”«»(—–-]*mio\b[\s,.:;!)–—-]*(?:kom\b)?[\s,.:;!–—-]*$"#

    /// Whether the text ends inside a direct instruction: in the wake phrase, right after it, or in
    /// a sentence that has not ended.
    static func endsInsideInstruction(_ text: String) -> Bool {
        if matches(cutAddressPattern, text.lowercased(with: swedish)) { return true }
        guard let last = addresses(in: text).last else { return false }
        let tail = String(text[last.range.upperBound...])
        return parseCommand(tail, phrase: last.phrase, now: .now, calendar: .current) == .notUnderstood
            || firstSentence(of: tail) == tail
    }

    /// The text in which the instructions of `segments[index]` are read, or nil while the part that
    /// completes the last one is still on its way. Audio is cut at a pause after eight seconds of
    /// listening, so a pause inside "Mio, kom ihåg …" leaves the end of it in the next part.
    static func instructionText(at index: Int, in segments: [TranscriptSegment]) -> String? {
        let segment = segments[index]
        let text = segment.displayText
        guard segment.speechContinues == true, endsInsideInstruction(text) else { return text }
        guard index + 1 < segments.count else { return nil }
        let next = segments[index + 1]
        // Another person's answer is not the end of her instruction.
        if let speaker = segment.speaker, let answering = next.speaker, speaker != answering { return text }
        let rest = next.displayText.trimmingCharacters(in: .whitespacesAndNewlines)
        // Speech began within a second after the cut; anything later is another sentence. She may
        // also start over, and then the next part holds the whole instruction.
        guard next.audioStartedAt.timeIntervalSince(segment.audioEndedAt) <= maximumPause,
              addresses(in: firstSentence(of: rest)).isEmpty else { return text }
        return trimmedEnd(text) + " " + firstSentence(of: rest)
    }

    private static let maximumPause: TimeInterval = 2

    /// Whether Mio was addressed in the texts without anything in them that could be used.
    static func understandsNothing(in texts: [String]) -> Bool {
        let parses = texts.flatMap { parse($0) }
        return !parses.isEmpty && parses.allSatisfy { $0 == .notUnderstood }
    }

    private static func addresses(in text: String) -> [(phrase: MioWakePhrase, range: Range<String.Index>)] {
        guard let address = try? NSRegularExpression(pattern: addressPattern, options: [.caseInsensitive]) else { return [] }
        return address.matches(in: text, range: NSRange(text.startIndex..., in: text)).compactMap { match in
            guard let range = Range(match.range, in: text), let word = Range(match.range(at: 1), in: text) else { return nil }
            let phrase: MioWakePhrase = text[word].lowercased(with: swedish).hasPrefix("kom") ? .remember : .note
            return (phrase, range)
        }
    }

    private static func parseCommand(_ raw: String, phrase: MioWakePhrase, now: Date, calendar: Calendar) -> MioDirectParse {
        var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if let leadingFiller = try? NSRegularExpression(pattern: leadingFillerPattern, options: [.caseInsensitive]),
           let filler = leadingFiller.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
           let range = Range(filler.range, in: text) {
            text = String(text[range.upperBound...])
        }
        let full = trimmedEnd(text)
        let first = trimmedEnd(firstSentence(of: full))
        let fillers: Set<String> = ["att", "om", "det", "den", "detta", "för", "och"]
        guard !first.isEmpty, !fillers.contains(first.lowercased(with: swedish)), full.count <= maximumTextLength else {
            return .notUnderstood
        }
        let when = spokenWhen(in: first, now: now, calendar: calendar)
        let destination: MioDirectDestination
        if when?.hasTime == true, namesPlace(first) {
            destination = .calendar
        } else {
            destination = phrase == .remember ? .reminders : .mioNote
        }
        switch destination {
        case .mioNote:
            return .command(MioDirectCommand(phrase: phrase, text: capitalized(full), destination: .mioNote, date: nil, hasTime: false))
        case .reminders, .calendar:
            return .command(MioDirectCommand(phrase: phrase, text: capitalized(first), destination: destination,
                                             date: when?.date, hasTime: when?.hasTime ?? false,
                                             isTimeUncertain: when?.isUncertain ?? false))
        }
    }

    private static func firstSentence(of text: String) -> String {
        guard let sentenceEnd = try? NSRegularExpression(pattern: sentenceEndPattern),
              let match = sentenceEnd.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
              let range = Range(match.range, in: text) else { return text }
        return String(text[..<range.lowerBound])
    }

    private static func trimmedEnd(_ text: String) -> String {
        var result = text.trimmingCharacters(in: .whitespacesAndNewlines)
        while let last = result.last, ".,;:!?–—-".contains(last) || last.isWhitespace { result.removeLast() }
        return result
    }

    private static func capitalized(_ text: String) -> String {
        guard let first = text.first else { return text }
        return String(first).uppercased(with: swedish) + text.dropFirst()
    }

    // MARK: Day and clock time, without AI

    struct SpokenWhen: Equatable, Sendable {
        /// Nil when a time was said that could not be read and no day was named.
        let date: Date?
        let hasTime: Bool
        /// A time was said but could not be read, or it has already passed on the day she named.
        /// Such an instruction waits under Förslag instead of becoming a wrong reminder.
        var isUncertain = false
    }

    static let hourWords: [String: Int] = [
        "ett": 1, "en": 1, "två": 2, "tre": 3, "fyra": 4, "fem": 5, "sex": 6, "sju": 7, "åtta": 8, "nio": 9,
        "tio": 10, "elva": 11, "tolv": 12, "tretton": 13, "fjorton": 14, "femton": 15, "sexton": 16,
        "sjutton": 17, "arton": 18, "nitton": 19, "tjugo": 20, "tjugoett": 21, "tjugoen": 21,
        "tjugotvå": 22, "tjugotre": 23
    ]
    private static let weekdays: [String: Int] = [
        "söndag": 1, "måndag": 2, "tisdag": 3, "onsdag": 4, "torsdag": 5, "fredag": 6, "lördag": 7
    ]

    /// "i dag", "i morgon", "i övermorgon" or a weekday, and a clock time (see `clockReading`).
    /// A weekday that is today means next week. A time already passed today means tomorrow, unless
    /// she said today: "i dag klockan åtta" at ten is this evening, and a time that cannot lie
    /// ahead is uncertain. Nil when neither a day nor a time was said.
    static func spokenWhen(in text: String, now: Date, calendar: Calendar) -> SpokenWhen? {
        let lower = text.lowercased(with: swedish)
        var dayOffset: Int?
        if matches(#"\bi\s?övermorgon\b"#, lower) { dayOffset = 2 }
        else if matches(#"\bi\s?morgon\b"#, lower) { dayOffset = 1 }
        else if matches(#"\bi\s?(?:dag|kväll|eftermiddag|förmiddag)\b"#, lower) { dayOffset = 0 }
        else if let name = firstCapture(#"\b(måndag|tisdag|onsdag|torsdag|fredag|lördag|söndag)(?:en|s?kväll(?:en)?|s?morgon(?:en)?)?\b"#, lower),
                let target = weekdays[name] {
            let today = calendar.component(.weekday, from: now)
            let offset = (target - today + 7) % 7
            dayOffset = offset == 0 ? 7 : offset
        }
        let reading = clockReading(in: lower)
        if dayOffset == nil, reading == .none { return nil }
        let today = calendar.startOfDay(for: now)
        guard let day = calendar.date(byAdding: .day, value: dayOffset ?? 0, to: today) else { return nil }
        let time: ClockTime
        switch reading {
        case .none: return SpokenWhen(date: day, hasTime: false)
        case .unreadable: return SpokenWhen(date: dayOffset == nil ? nil : day, hasTime: false, isUncertain: true)
        case .time(let read): time = read
        }
        func moment(_ hour: Int, on day: Date) -> Date? {
            calendar.date(bySettingHour: hour, minute: time.minute, second: 0, of: day)
        }
        guard let date = moment(time.hour, on: day) else { return nil }
        guard date <= now else { return SpokenWhen(date: date, hasTime: true) }
        if dayOffset == nil, let tomorrow = calendar.date(byAdding: .day, value: 1, to: day),
           let later = moment(time.hour, on: tomorrow) {
            return SpokenWhen(date: later, hasTime: true)
        }
        if time.couldBeEvening, let evening = moment(time.hour + 12, on: day), evening > now {
            return SpokenWhen(date: evening, hasTime: true)
        }
        return SpokenWhen(date: date, hasTime: true, isUncertain: true)
    }

    struct ClockTime: Equatable, Sendable {
        let hour: Int
        let minute: Int
        /// An hour before noon said without a part of the day: "klockan åtta" can also be 20.00.
        var couldBeEvening = false
    }

    enum ClockReading: Equatable, Sendable {
        case none
        /// A time was clearly said, but not in a form the grammar knows.
        case unreadable
        case time(ClockTime)
    }

    private static let minuteWords: [String: Int] = [
        "fem": 5, "tio": 10, "kvart": 15, "femton": 15, "tjugo": 20, "tjugofem": 25,
        "trettio": 30, "fyrtio": 40, "fyrtiofem": 45, "femtio": 50
    ]
    /// Longest first, so "tjugotvå" is not read as "tjugo".
    private static let hourPattern = (hourWords.keys.filter { $0 != "en" }.sorted { $0.count > $1.count }).joined(separator: "|") + #"|\d{1,2}"#
    private static let clockPattern = #"\b(?:klockan|kl\.?)\s*"#
    /// What may follow a time said without "klockan": the end or a new part of the sentence, so
    /// "fem i tre veckor" is no time.
    private static let phraseEnd = #"(?=\s*(?:$|[.,;:!?]|(?:i|på|och|hos|vid|till|från|med|så|att|för|innan|imorgon|ikväll|idag)(?!\p{L})))"#

    /// "klockan 14", "kl. 14.30", "14:30", "klockan tre", "klockan arton (och) trettio", "halv tre",
    /// "fem i halv tre", "kvart i tre" and "tio över åtta". The part of the day decides between
    /// morning and evening; without one an hour from 1 to 6 means the afternoon, since she is at
    /// school in the morning. A written leading zero ("06.30") is always the morning.
    static func clockReading(in lower: String) -> ClockReading {
        if let groups = captures(#"\b(?:(fem|5)\s+(?:minuter\s+)?(i|över)\s+)?halv\s+("# + hourPattern + #")(?![\p{L}\d])"#, lower),
           let next = groups[2].flatMap(number) {
            let shift = groups[0] == nil ? 0 : groups[1] == "i" ? -5 : 5
            return resolved(hour: next == 1 ? 12 : next - 1, minute: 30 + shift, in: lower)
        }
        for (prefix, end) in [(clockPattern, #"(?![\p{L}\d])"#), (#"\b"#, phraseEnd)] {
            let pattern = prefix + #"(?:en\s+)?(femton|fem|tio|kvart|tjugofem|tjugo|5|10|15|20|25)\s+(?:minuter\s+)?(i|över)\s+("# + hourPattern + ")" + end
            guard let groups = captures(pattern, lower), let hour = groups[2].flatMap(number),
                  let minutes = groups[0].flatMap({ minuteWords[$0] ?? Int($0) }) else { continue }
            if groups[1] == "över" { return resolved(hour: hour, minute: minutes, in: lower) }
            return resolved(hour: hour == 1 ? 12 : hour == 0 ? 23 : hour - 1, minute: 60 - minutes, in: lower)
        }
        if let groups = captures(clockPattern + #"(\d{1,2})(?:[.:](\d{2}))?(?!\d)"#, lower)
            ?? captures(#"(?<![\d.:])(\d{1,2}):(\d{2})(?!\d)"#, lower), let digits = groups[0], let hour = Int(digits) {
            return resolved(hour: hour, minute: groups[1].flatMap { Int($0) } ?? 0, isExact: digits.hasPrefix("0"), in: lower)
        }
        // A bare dot is also how prices, chapters and dates are written, so it counts only right
        // after a day, a part of a day or "vid". Right after a day the second half could also be a
        // month ("fredag 14.12"); after "bitti" or "kväll" it is always a time.
        if let groups = captures(#"\b(?:(bitti|\p{L}*(?:för|efter)middag(?:en)?|\p{L}*kväll(?:en)?|morgonen|(?:mån|tis|ons|tors|fre|lör|sön)dags?\s?morgon(?:en)?)|vid|i\s?dag|i\s?(?:över)?morgon|(?:mån|tis|ons|tors|fre|lör|sön)dag(?:en)?)\s+(\d{1,2})\.(\d{2})(?![\d.]|\s*(?:kr|kronor|procent|%))"#, lower),
           let digits = groups[1], let hour = Int(digits), let minute = groups[2].flatMap({ Int($0) }) {
            guard groups[0] != nil || minute == 0 || minute > 12 else { return .unreadable }
            return resolved(hour: hour, minute: minute, isExact: digits.hasPrefix("0"), in: lower)
        }
        if let groups = captures(#"\b(?:klockan|kl\.?)\s+(\p{L}+)(?:\s+(?:och\s+)?(noll\s+noll|femton|tjugo|trettio|fyrtio|fyrtiofem|femtio)"# + phraseEnd + ")?", lower),
           let word = groups[0] {
            if let hour = hourWords[word] {
                return resolved(hour: hour, minute: groups[1].flatMap { minuteWords[$0] } ?? 0, in: lower)
            }
            let startsATime: Set<String> = ["halv", "kvart", "prick", "runt", "ungefär", "cirka", "ca", "strax", "före", "efter", "noll"]
            if startsATime.contains(word) || minuteWords[word] != nil { return .unreadable }
        }
        return .none
    }

    private static func number(_ text: String) -> Int? { hourWords[text] ?? Int(text) }

    private static func resolved(hour: Int, minute: Int, isExact: Bool = false, in lower: String) -> ClockReading {
        guard (0...23).contains(hour), (0...59).contains(minute) else { return .unreadable }
        guard !isExact, (1...12).contains(hour) else { return .time(ClockTime(hour: hour, minute: minute)) }
        if matches(#"\b(?:på\s+morgonen|bitti|(?:i\s?)?förmiddag(?:en)?|(?:mån|tis|ons|tors|fre|lör|sön)dag(?:s|en)?\s?morgon(?:en)?)\b"#, lower) {
            return .time(ClockTime(hour: hour, minute: minute))
        }
        if matches(#"\b(?:i\s?natt|på\s+natten)\b"#, lower) {
            return .time(ClockTime(hour: hour == 12 ? 0 : hour >= 10 ? hour + 12 : hour, minute: minute))
        }
        let isEvening = matches(#"\bi?kväll(?:en)?\b|dags?kväll(?:en)?\b"#, lower)
        if isEvening || matches(#"\bi?eftermiddag(?:en)?\b"#, lower) {
            // "tolv i kväll" is midnight, which belongs to the next day; better to ask her.
            if hour == 12, isEvening { return .unreadable }
            return .time(ClockTime(hour: hour == 12 ? 12 : hour + 12, minute: minute))
        }
        if hour <= 6 { return .time(ClockTime(hour: hour + 12, minute: minute)) }
        return .time(ClockTime(hour: hour, minute: minute, couldBeEvening: hour < 12))
    }

    /// "hos tandläkaren", "på gymmet", "i skolan", "vid stationen": a preposition followed by a
    /// word that is not a day, a time or a number. "Svara på mejlet" and the like name what is done.
    static func namesPlace(_ text: String) -> Bool {
        let lower = text.lowercased(with: swedish)
        let pattern = #"\b(hos|på|i|vid)\s+(?:(?:en|ett|min|mitt|mina|din|ditt|hans|hennes|deras|vårt|den|det)\s+)?(\p{L}+)"#
        guard let expression = try? NSRegularExpression(pattern: pattern) else { return false }
        let timeStems = ["dag", "morgon", "övermorgon", "kväll", "eftermiddag", "förmiddag", "natt", "helg", "veck",
                         "måndag", "tisdag", "onsdag", "torsdag", "fredag", "lördag", "söndag", "klock", "tid",
                         "lunch", "månad", "år", "minut", "timm", "sekund", "kvart", "halv", "början", "slutet"]
        let other: Set<String> = ["kl", "att", "nästa", "morgon", "så", "fall", "alla", "stället", "vår", "sommar",
                                  "höst", "vinter"]
        // "Svara gärna på": the verb may have a small word after it.
        let smallWords: Set<String> = ["gärna", "också", "bara", "snabbt", "snart", "genast", "direkt", "sedan", "sen", "då"]
        let verbsWithOn: Set<String> = ["se", "ser", "kika", "kikar", "svara", "svarar", "titta", "tittar", "kolla", "kollar", "lyssna", "lyssnar",
                                        "vänta", "väntar", "tänka", "tänker", "tänk", "sätta", "sätter", "sätt",
                                        "slå", "slår", "trycka", "tryck", "plugga", "pluggar", "öva", "övar"]
        return expression.matches(in: lower, range: NSRange(lower.startIndex..., in: lower)).contains { match in
            func part(_ index: Int) -> String? { Range(match.range(at: index), in: lower).map { String(lower[$0]) } }
            guard let word = part(2), let start = Range(match.range, in: lower)?.lowerBound else { return false }
            let before = lower[..<start].split { !$0.isLetter }.map(String.init).last { !smallWords.contains($0) }
            if part(1) == "på", let before, verbsWithOn.contains(before) { return false }
            return !other.contains(word) && hourWords[word] == nil && !timeStems.contains { word.hasPrefix($0) }
        }
    }

    private static func matches(_ pattern: String, _ text: String) -> Bool {
        text.range(of: pattern, options: .regularExpression) != nil
    }

    private static func captures(_ pattern: String, _ text: String) -> [String?]? {
        guard let expression = try? NSRegularExpression(pattern: pattern),
              let match = expression.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) else { return nil }
        return (1..<match.numberOfRanges).map { index in
            Range(match.range(at: index), in: text).map { String(text[$0]) }
        }
    }

    private static func firstCapture(_ pattern: String, _ text: String) -> String? {
        captures(pattern, text)?.first ?? nil
    }
}

/// Local, text-free count of how often she undoes or rejects a direct instruction, to see
/// whether the wake phrases fire by mistake. Only numbers; cleared with all local data.
struct MioDirectNoteTally: Codable, Equatable, Sendable {
    static let key = "mio.direct.tally.v1"

    enum Event: Sendable { case saved, waiting, undone, rejected }

    /// Saved straight to Reminders or as a Mio note.
    var saved = 0
    /// Calendar events put under Förslag, and instructions that could not be saved.
    var waiting = 0
    /// Ångra within 24 hours.
    var undone = 0
    /// Nej on a proposal that came from a direct instruction.
    var rejected = 0

    static func load(from defaults: UserDefaults) -> Self {
        guard let data = defaults.data(forKey: key),
              let tally = try? JSONDecoder().decode(Self.self, from: data) else { return Self() }
        return tally
    }

    static func record(_ event: Event, in defaults: UserDefaults) {
        var tally = load(from: defaults)
        switch event {
        case .saved: tally.saved += 1
        case .waiting: tally.waiting += 1
        case .undone: tally.undone += 1
        case .rejected: tally.rejected += 1
        }
        if let data = try? JSONEncoder().encode(tally) { defaults.set(data, forKey: key) }
    }

    static func reset(in defaults: UserDefaults) { defaults.removeObject(forKey: key) }
}

extension MioSession {
    /// The session as it is read once no more speech is on its way, so an instruction that was
    /// waiting for its second half is read as far as it got.
    var withNoSpeechToCome: MioSession {
        guard transcripts.last?.speechContinues == true else { return self }
        var session = self
        session.transcripts[session.transcripts.count - 1].speechContinues = nil
        return session
    }
}
