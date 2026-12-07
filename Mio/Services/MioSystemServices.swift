import AlarmKit
import Foundation
import Observation
import SwiftUI
import UserNotifications

struct MioAlarmMetadata: AlarmMetadata {}

enum MioDailyReminder: String, CaseIterable, Identifiable {
    case morning
    case evening

    var id: String { "mio.daily.\(rawValue)" }
    var title: String { self == .morning ? "Morgonöversikt" : "Kvällsöversikt" }
    var defaultHour: Int { self == .morning ? 7 : 20 }
}

/// What the daily texts are built from, read from the app's models when planning (fas 5).
struct MioDailyContentSnapshot {
    var exams: [MioExamPlan] = []
    var items: [MioContentItem] = []
    var sessions: [MioSession] = []
    /// Unfinished reminders for the planning horizon, read from Reminders and never stored.
    var reminders: [MioReminderSummary] = []
    var pendingCount = 0
}

struct MioPendingReminder: Identifiable {
    let id: String
    let title: String
    let nextDate: Date?
    let repeats: Bool
}

/// System services are the source of truth; no private post text is persisted here.
@MainActor
@Observable
final class MioSystemServices {
    static let shared = MioSystemServices()

    private(set) var alarms: [Alarm] = []
    private(set) var reminders: [MioPendingReminder] = []
    private(set) var notificationStatus: UNAuthorizationStatus = .notDetermined
    private(set) var alarmStatus: AlarmManager.AuthorizationState = .notDetermined
    private(set) var isBusy = false
    var errorMessage: String?
    var statusMessage: String?

    @ObservationIgnored private let notificationCenter = UNUserNotificationCenter.current()
    /// The generation behind `refresh()`: only the newest refresh may write, and a closed sheet's
    /// refresh stops before its next daemon call.
    @ObservationIgnored private let healthRefresh = MioHealthRefresh()
    @ObservationIgnored private var notificationDelegate: MioNotificationDelegate?
    @ObservationIgnored private let alarmManager = AlarmManager.shared
    /// Daily planning runs one at a time (review of fas 5). Turning a notification off bumps the
    /// generation at once, so a planning already running adds nothing more and removes what it
    /// added after the change; the next planning in the chain then removes the rest.
    @ObservationIgnored private var dailyTail: Task<Void, Never>?
    @ObservationIgnored private var dailyGeneration: UInt64 = 0
    @ObservationIgnored private var knownAlarmIDs: Set<UUID> = Set(
        (UserDefaults.standard.stringArray(forKey: "mio.alarm.identities") ?? []).compactMap(UUID.init(uuidString:))
    )

    func configureNotificationRouting(_ receive: @escaping @MainActor @Sendable (MioNotificationRoute) -> Void,
                                      stillListening: @escaping @MainActor @Sendable () -> Void = {}) {
        let delegate = MioNotificationDelegate(receive: receive, stillListening: stillListening)
        notificationDelegate = delegate
        notificationCenter.delegate = delegate
        // Ja answers "Lyssnar Mio fortfarande?" from the notification itself, without opening Mio.
        let yes = UNNotificationAction(identifier: Self.stillListeningYesAction, title: "Ja, fortsätt lyssna", options: [])
        notificationCenter.setNotificationCategories([
            UNNotificationCategory(identifier: Self.stillListeningCategory, actions: [yes], intentIdentifiers: [], options: [])
        ])
    }

    var notificationStatusText: String {
        switch notificationStatus {
        case .notDetermined: "Efterfrågas när du sparar en påminnelse"
        case .denied: "Nekad – ändra i Inställningar"
        case .authorized: "Tillåten"
        case .provisional: "Tillåten utan ljud"
        case .ephemeral: "Tillfälligt tillåten"
        @unknown default: "Okänd behörighet"
        }
    }

    var alarmStatusText: String {
        switch alarmStatus {
        case .notDetermined: "Efterfrågas när du sparar ett alarm"
        case .denied: "Nekad – ändra i Inställningar"
        case .authorized: "Tillåten"
        @unknown default: "Okänd behörighet"
        }
    }

    /// One cancellable refresh for the health line and "Kontrollera allt". Every call below reaches a
    /// system daemon, so a sheet that closes mid-check stops the chain instead of leaving it running:
    /// no call starts after the view is gone, and an answer that arrives late is dropped. The reads are
    /// published together at the end, so an interrupted refresh leaves the earlier answer whole instead
    /// of half of a new one (MIO-63).
    func refresh() async {
        guard !Task.isCancelled else { return }
        let token = healthRefresh.begin()
        guard let status = await healthRefresh.read(token: token, {
            await notificationCenter.notificationSettings().authorizationStatus
        }) else { return }
        guard let requests = await healthRefresh.read(token: token, {
            await notificationCenter.pendingNotificationRequests()
        }) else { return }
        let pending = requests.filter { $0.identifier.hasPrefix("mio.") }.map { request in
            let trigger = request.trigger as? UNCalendarNotificationTrigger
            let daily = MioDailyReminder.allCases.first { MioDailyDigest.belongs(request.identifier, to: $0.id) }
            return MioPendingReminder(
                id: request.identifier,
                title: daily?.title ?? "Påminnelse om en Mio-post",
                nextDate: trigger?.nextTriggerDate(),
                repeats: trigger?.repeats ?? false
            )
        }.sorted {
            if $0.nextDate != $1.nextDate {
                return ($0.nextDate ?? .distantFuture) < ($1.nextDate ?? .distantFuture)
            }
            return $0.id < $1.id
        }
        // AlarmKit reads its authorization synchronously on the daemon, so it is one more read in the
        // chain and not a write: the sheet may close while the alarm list is being fetched below.
        guard let state = await healthRefresh.read(token: token, { alarmManager.authorizationState }) else { return }
        var current: [Alarm] = []
        var failure: String?
        if state == .authorized {
            do {
                // The alarm list is a synchronous daemon read; keep it off the main actor.
                current = try await Task.detached(priority: .userInitiated) { try AlarmManager.shared.alarms }.value
                current.sort { $0.id.uuidString < $1.id.uuidString }
            } catch {
                failure = "Kunde inte läsa Mios alarm. \(MioErrorText.action(for: error))"
            }
        }
        // The one write: either every field is the newer answer and the view is still there, or nothing
        // changes, so a view never shows one field from this refresh and another from the previous one.
        guard !Task.isCancelled, healthRefresh.accepts(token) else { return }
        notificationStatus = status
        reminders = pending
        alarmStatus = state
        if let failure {
            // The previous alarm list stays: a failed read keeps what the last good one showed.
            errorMessage = failure
        } else {
            alarms = current
            if state == .authorized {
                rememberAlarmIDs(Set(current.map(\.id)))
            }
        }
    }

    /// Run only while a management view is visible; cancellation stops observation. The update is
    /// newer than anything a refresh already read, so a refresh still waiting on the daemon gives way
    /// instead of overwriting the status with the value it read before this.
    func observeAlarmUpdates() async {
        for await updated in alarmManager.alarmUpdates {
            guard !Task.isCancelled else { return }
            healthRefresh.cancel()
            alarms = updated.sorted { $0.id.uuidString < $1.id.uuidString }
            alarmStatus = alarmManager.authorizationState
        }
    }

    @discardableResult
    func cancelAlarm(id: UUID) async -> Bool {
        guard !isBusy else { return false }
        isBusy = true
        errorMessage = nil
        statusMessage = nil
        defer { isBusy = false }
        do {
            try alarmManager.cancel(id: id)
            rememberAlarmIDs(knownAlarmIDs.subtracting([id]))
            await refresh()
            statusMessage = "Alarmet är borttaget."
            return true
        } catch {
            errorMessage = "Kunde inte ta bort alarmet. \(MioErrorText.action(for: error))"
            return false
        }
    }

    /// Fas 5: saves the chosen time and plans the notification. The morning one repeats with the
    /// generic text unless she turned on "Visa prov och läxor"; the evening one is planned per day
    /// so that today's text can count the proposals (see `MioDailyDigest`).
    @discardableResult
    func scheduleDailyReminder(_ kind: MioDailyReminder, time: Date) async -> Bool {
        // Hour/minute without a fixed timezone follows the device's local day.
        let components = Calendar.current.dateComponents([.hour, .minute], from: time)
        let minutes = (components.hour ?? 0) * 60 + (components.minute ?? 0)
        guard await prepareDailyPermission() else { return false }
        UserDefaults.standard.set(minutes, forKey: MioDailyDigest.timeKey(kind.id))
        await replanDailyNotices()
        statusMessage = "Notisen är sparad. Notiser följer iPhones ljud- och fokusinställningar."
        return true
    }

    /// Turns a daily notification off: its time, the repeating request and every planned day.
    func cancelDailyReminder(_ kind: MioDailyReminder) async {
        UserDefaults.standard.removeObject(forKey: MioDailyDigest.timeKey(kind.id))
        dailyGeneration &+= 1
        await serializedDaily { [weak self] in
            guard let self else { return }
            await self.removeDaily(kind)
            await self.planDailyNotices(now: .now)
        }
        await refresh()
        statusMessage = "Notisen är avstängd."
    }

    /// "Radera all data": the daily settings go first and the generation moves, so a planning
    /// that is running cannot add notifications back after they are removed below.
    private func stopDailyForDeletion() {
        MioDailyDigest.resetSettings(in: .standard)
        dailyGeneration &+= 1
    }

    /// Chains daily work so that planning, turning off and deletion never interleave.
    private func serializedDaily(_ work: @escaping @MainActor @Sendable () async -> Void) async {
        let previous = dailyTail
        let task = Task { @MainActor in
            await previous?.value
            await work()
        }
        dailyTail = task
        await task.value
    }

    /// What today's and the coming days' texts are built from. Supplied by the app, read when planning.
    @ObservationIgnored var dailyContent: (@MainActor () async -> MioDailyContentSnapshot)?

    /// Replans the daily notifications from the stored times. Run when Mio starts, goes to the
    /// background, after the night's backup and when proposals or approved items change. Never asks
    /// for permission and never adds anything without it.
    func replanDailyNotices(now: Date = .now) async {
        await serializedDaily { [weak self] in await self?.planDailyNotices(now: now) }
    }

    /// One planning, only inside `serializedDaily`. Every add is checked against the generation
    /// read at the start; an add that lands after a change is taken back at once.
    private func planDailyNotices(now: Date) async {
        let generation = dailyGeneration
        let status = await notificationCenter.notificationSettings().authorizationStatus
        notificationStatus = status
        let pending = await notificationCenter.pendingNotificationRequests()
        let defaults = UserDefaults.standard
        // Before fas 5 only the repeating request held the time; keep it as the stored time. Never
        // after a change during this planning: `pending` may then still list a request that was
        // turned off, and its time must not come back.
        for kind in MioDailyReminder.allCases where dailyGeneration == generation
            && defaults.object(forKey: MioDailyDigest.timeKey(kind.id)) == nil {
            if let trigger = pending.first(where: { $0.identifier == kind.id })?.trigger as? UNCalendarNotificationTrigger,
               let hour = trigger.dateComponents.hour {
                defaults.set(hour * 60 + (trigger.dateComponents.minute ?? 0), forKey: MioDailyDigest.timeKey(kind.id))
            }
        }
        guard status == .authorized || status == .provisional else { return }
        let snapshot = await dailyContent?() ?? MioDailyContentSnapshot()
        // Turned off or deleted meanwhile: the work queued behind this planning removes the rest.
        guard dailyGeneration == generation else { return }
        let calendar = Calendar.current
        for kind in MioDailyReminder.allCases {
            guard let minutes = defaults.object(forKey: MioDailyDigest.timeKey(kind.id)) as? Int else {
                await removeDaily(kind)
                continue
            }
            let route = kind == .morning ? MioNotificationRoute.morning : .evening
            if kind == .morning && !defaults.bool(forKey: MioDailyDigest.morningDetailKey) {
                // The generic text needs no daily planning; one repeating request is the most robust.
                let stale = pending.map(\.identifier).filter { MioDailyDigest.belongs($0, to: kind.id) && $0 != kind.id }
                notificationCenter.removePendingNotificationRequests(withIdentifiers: stale)
                let content = notificationContent(body: route.notificationBody, route: route)
                let trigger = UNCalendarNotificationTrigger(dateMatching: DateComponents(hour: minutes / 60, minute: minutes % 60),
                                                            repeats: true)
                guard await addDaily(UNNotificationRequest(identifier: kind.id, content: content, trigger: trigger),
                                     generation: generation) else { return }
                continue
            }
            let plan = MioDailyDigest.plan(base: kind.id, minutes: minutes, now: now, calendar: calendar) { day, isToday in
                switch kind {
                case .morning:
                    MioDailyDigest.morningBody(exams: MioDailyDigest.exams(on: day, in: snapshot.exams, calendar: calendar),
                                               homework: MioDailyDigest.homework(on: day, reminders: snapshot.reminders,
                                                                                 items: snapshot.items, sessions: snapshot.sessions,
                                                                                 calendar: calendar))
                case .evening:
                    MioDailyDigest.eveningBody(pendingCount: snapshot.pendingCount, isToday: isToday)
                }
            }
            let planned = Set(plan.map(\.id))
            let stale = pending.map(\.identifier).filter { MioDailyDigest.belongs($0, to: kind.id) && !planned.contains($0) }
            notificationCenter.removePendingNotificationRequests(withIdentifiers: stale)
            for notice in plan {
                let trigger = UNCalendarNotificationTrigger(dateMatching: notice.components, repeats: false)
                // Adding with the same identifier replaces the earlier text for that day.
                guard await addDaily(UNNotificationRequest(identifier: notice.id,
                    content: notificationContent(body: notice.body, route: route), trigger: trigger),
                                     generation: generation) else { return }
            }
        }
        await refresh()
    }

    /// The signing reminder (fas 6): 24 hours before SideStore's signature runs out, with the steps.
    /// Replaced at each launch; removed when the date is unknown or the moment has passed.
    func planSigningReminder(expiration: Date?, now: Date = .now) async {
        notificationCenter.removePendingNotificationRequests(withIdentifiers: [MioSigning.reminderID])
        guard let expiration, let fireAt = MioSigning.reminderDate(expiration: expiration, now: now) else { return }
        let status = await notificationCenter.notificationSettings().authorizationStatus
        guard status == .authorized || status == .provisional else { return }
        let content = UNMutableNotificationContent()
        content.title = MioSigning.reminderTitle
        content.body = MioSigning.reminderBody
        content.sound = .default
        let components = Calendar.current.dateComponents([.year, .month, .day, .hour, .minute], from: fireAt)
        try? await notificationCenter.add(UNNotificationRequest(identifier: MioSigning.reminderID, content: content,
            trigger: UNCalendarNotificationTrigger(dateMatching: components, repeats: false)))
    }

    private func prepareDailyPermission() async -> Bool {
        errorMessage = nil
        statusMessage = nil
        notificationStatus = await notificationCenter.notificationSettings().authorizationStatus
        if notificationStatus == .notDetermined {
            _ = try? await notificationCenter.requestAuthorization(options: [.alert, .sound, .badge])
            notificationStatus = await notificationCenter.notificationSettings().authorizationStatus
        }
        guard notificationStatus == .authorized || notificationStatus == .provisional else {
            errorMessage = "Mio får inte visa notiser. Tillåt dem i iPhones Inställningar → Mio → Notiser."
            return false
        }
        return true
    }

    /// Adds one daily request unless the settings changed since the planning began. Returns false
    /// when the planning must stop; a request that landed after the change is removed again.
    private func addDaily(_ request: UNNotificationRequest, generation: UInt64) async -> Bool {
        guard dailyGeneration == generation else { return false }
        try? await notificationCenter.add(request)
        guard dailyGeneration == generation else {
            notificationCenter.removePendingNotificationRequests(withIdentifiers: [request.identifier])
            return false
        }
        return true
    }

    private func removeDaily(_ kind: MioDailyReminder) async {
        let pending = await notificationCenter.pendingNotificationRequests().map(\.identifier)
        let ids = pending.filter { MioDailyDigest.belongs($0, to: kind.id) }
        notificationCenter.removePendingNotificationRequests(withIdentifiers: ids)
    }

    /// Only the planned text and the route leave the app; nothing else is attached.
    private func notificationContent(body: String, route: MioNotificationRoute) -> UNMutableNotificationContent {
        let content = UNMutableNotificationContent()
        content.title = "Mio"
        content.body = body
        content.userInfo = route.userInfo
        content.sound = .default
        return content
    }

    func cancelReminder(id: String) async {
        guard !isBusy else { return }
        isBusy = true
        errorMessage = nil
        statusMessage = nil
        defer { isBusy = false }
        notificationCenter.removePendingNotificationRequests(withIdentifiers: [id])
        notificationCenter.removeDeliveredNotifications(withIdentifiers: [id])
        await refresh()
        statusMessage = "Påminnelsen är borttagen."
    }

    /// Call before deleting a post, so a failed system cancellation remains visible.
    @discardableResult
    func cancelActions(for itemID: UUID) async -> Bool {
        guard !isBusy else {
            // A stale message from another operation must not explain this failure.
            errorMessage = "En annan alarm- eller påminnelseåtgärd pågår. Vänta tills den är klar och försök igen."
            return false
        }
        isBusy = true
        errorMessage = nil
        statusMessage = nil
        defer { isBusy = false }
        let reminderID = Self.reminderID(for: itemID)
        let hadAlarm = knownAlarmIDs.contains(itemID)
        guard hadAlarm else {
            // Every alarm Mio schedules is remembered, so an unknown item has none. Skipping
            // AlarmKit here keeps completing a task independent of the alarm daemon, which can
            // stall; the simulator UI test never saw a completed task while this path ran.
            notificationCenter.removePendingNotificationRequests(withIdentifiers: [reminderID])
            notificationCenter.removeDeliveredNotifications(withIdentifiers: [reminderID])
            reminders.removeAll { $0.id == reminderID }
            return true
        }
        do {
            // AlarmKit and notification removal are synchronous daemon calls; running them
            // off the main actor keeps "Markera som klar" from freezing the UI.
            let removed = try await Task.detached(priority: .userInitiated) {
                try MioSystemServices.removeSystemEntries(itemID: itemID, reminderID: reminderID, hadAlarm: hadAlarm)
            }.value
            guard removed else {
                errorMessage = "Posten har haft ett Mio-alarm. Tillåt alarm i Inställningar igen så att Mio kan kontrollera och ta bort det innan posten raderas."
                return false
            }
            rememberAlarmIDs(knownAlarmIDs.subtracting([itemID]))
            await refresh()
            return true
        } catch {
            errorMessage = "Kunde inte ta bort postens alarm. Posten har inte raderats. \(MioErrorText.action(for: error))"
            return false
        }
    }

    /// Returns false, without removing anything, when a known Mio alarm cannot be checked
    /// because alarm permission was withdrawn. Uses only Sendable inputs and shared managers.
    nonisolated private static func removeSystemEntries(itemID: UUID, reminderID: String, hadAlarm: Bool) throws -> Bool {
        let manager = AlarmManager.shared
        if manager.authorizationState == .authorized {
            if try manager.alarms.contains(where: { $0.id == itemID }) {
                try manager.cancel(id: itemID)
            }
        } else if hadAlarm {
            return false
        }
        let center = UNUserNotificationCenter.current()
        center.removePendingNotificationRequests(withIdentifiers: [reminderID])
        center.removeDeliveredNotifications(withIdentifiers: [reminderID])
        return true
    }

    /// Calendar copies belong to the user-selected calendar and are not deleted here.
    @discardableResult
    func removeAll() async -> Bool {
        guard !isBusy else {
            // A stale message from another operation must not explain this failure.
            errorMessage = "En annan alarm- eller påminnelseåtgärd pågår. Vänta tills den är klar och försök igen."
            return false
        }
        isBusy = true
        errorMessage = nil
        statusMessage = nil
        defer { isBusy = false }
        // Before anything is removed, so no planning puts the daily notifications back.
        stopDailyForDeletion()
        do {
            if alarmManager.authorizationState == .authorized {
                let currentAlarms = try alarmManager.alarms
                for alarm in currentAlarms {
                    try alarmManager.cancel(id: alarm.id)
                }
                rememberAlarmIDs([])
            } else if !knownAlarmIDs.isEmpty {
                errorMessage = "Tillåt alarm i Inställningar igen så att Mio kan kontrollera tidigare alarm före total radering."
                return false
            }
            notificationCenter.removeAllPendingNotificationRequests()
            notificationCenter.removeAllDeliveredNotifications()
            await refresh()
            statusMessage = "Mios alarm och påminnelser är borttagna."
            return true
        } catch {
            errorMessage = "Alla alarm kunde inte tas bort. Kontrollera listan och försök igen. \(MioErrorText.action(for: error))"
            await refresh()
            return false
        }
    }

    static func reminderID(for itemID: UUID) -> String { "mio.reminder.\(itemID.uuidString)" }

    /// One-time cleanup for 0.9.1 (user decision 2026-10-13): Mio no longer has alarms or post
    /// reminders, so every Mio alarm and every `mio.reminder.*` notification is removed. The
    /// morning and evening notifications and the resume notice stay.
    func removeLegacyActions() async -> Bool {
        guard !isBusy else { return false }
        isBusy = true
        defer { isBusy = false }
        do {
            // Without alarm permission no Mio alarm can ring, so nothing is left to cancel.
            if alarmManager.authorizationState == .authorized {
                for alarm in try alarmManager.alarms { try alarmManager.cancel(id: alarm.id) }
            }
            rememberAlarmIDs([])
        } catch {
            MioLog.error(.storage, "legacy alarm cleanup failed")
            return false
        }
        let pending = await notificationCenter.pendingNotificationRequests().map(\.identifier)
        let delivered = await notificationCenter.deliveredNotifications().map(\.request.identifier)
        let legacy = Array(Set(pending + delivered).filter { $0.hasPrefix("mio.reminder.") })
        notificationCenter.removePendingNotificationRequests(withIdentifiers: legacy)
        notificationCenter.removeDeliveredNotifications(withIdentifiers: legacy)
        await refresh()
        return true
    }

    /// Outside the "mio." prefix so it never appears among the user's reminders.
    static let resumeListeningID = "app.mio.capture.resume-listening"

    /// Fallback when iOS refused a background microphone restart. Generic text only; it is
    /// delivered immediately and replaced rather than stacked. Failures stay silent because
    /// the session's event log already records the interruption.
    func handleResumeNotice(_ notice: MioResumeNotice) async {
        switch notice {
        case .prepare:
            let status = await notificationCenter.notificationSettings().authorizationStatus
            notificationStatus = status
            guard status == .notDetermined else { return }
            _ = try? await notificationCenter.requestAuthorization(options: [.alert, .sound, .badge])
            notificationStatus = await notificationCenter.notificationSettings().authorizationStatus
        case .post:
            let status = await notificationCenter.notificationSettings().authorizationStatus
            guard status == .authorized || status == .provisional else { return }
            let route = MioNotificationRoute.resumeListening
            let content = UNMutableNotificationContent()
            content.title = "Mio"
            content.body = route.notificationBody
            content.userInfo = route.userInfo
            content.sound = .default
            notificationCenter.removeDeliveredNotifications(withIdentifiers: [Self.resumeListeningID])
            try? await notificationCenter.add(UNNotificationRequest(identifier: Self.resumeListeningID,
                                                                   content: content, trigger: nil))
        case .withdraw:
            notificationCenter.removePendingNotificationRequests(withIdentifiers: [Self.resumeListeningID])
            notificationCenter.removeDeliveredNotifications(withIdentifiers: [Self.resumeListeningID])
        }
    }

    nonisolated static let stillListeningID = "app.mio.capture.still-listening"
    nonisolated static let stillListeningCategory = "app.mio.capture.still-listening"
    nonisolated static let stillListeningYesAction = "app.mio.capture.still-listening.yes"

    /// "Lyssnar Mio fortfarande?" after 20 minutes without speech. Generic text only. When
    /// notifications are not allowed nothing is shown and Mio still pauses after 25 minutes.
    func handleSilenceNotice(_ notice: MioSilenceNotice) async {
        switch notice {
        case .post:
            let status = await notificationCenter.notificationSettings().authorizationStatus
            guard status == .authorized || status == .provisional else { return }
            let route = MioNotificationRoute.stillListening
            let content = UNMutableNotificationContent()
            content.title = "Lyssnar Mio fortfarande?"
            content.body = route.notificationBody
            content.userInfo = route.userInfo
            content.categoryIdentifier = Self.stillListeningCategory
            content.sound = .default
            try? await notificationCenter.add(UNNotificationRequest(identifier: Self.stillListeningID,
                                                                   content: content, trigger: nil))
        case .withdraw:
            notificationCenter.removePendingNotificationRequests(withIdentifiers: [Self.stillListeningID])
            notificationCenter.removeDeliveredNotifications(withIdentifiers: [Self.stillListeningID])
        }
    }

    nonisolated static let lessonNotesReadyPrefix = "app.mio.lesson.notes-ready."

    /// "Anteckningarna från lektionen är klara" when the notes finish while Mio is in the
    /// background. Generic text only; the payload is the route and the lesson's opaque UUID.
    /// Without permission nothing is shown, and the sheet opens next time from Lektioner.
    func postLessonNotesReady(sessionID: UUID) async {
        let status = await notificationCenter.notificationSettings().authorizationStatus
        guard status == .authorized || status == .provisional else { return }
        let route = MioNotificationRoute.lessonReview(sessionID)
        let content = UNMutableNotificationContent()
        content.title = "Mio"
        content.body = route.notificationBody
        content.userInfo = route.userInfo
        content.sound = .default
        try? await notificationCenter.add(UNNotificationRequest(identifier: Self.lessonNotesReadyPrefix + sessionID.uuidString,
                                                               content: content, trigger: nil))
    }

    func withdrawLessonNotesReady(sessionID: UUID) {
        let id = Self.lessonNotesReadyPrefix + sessionID.uuidString
        notificationCenter.removePendingNotificationRequests(withIdentifiers: [id])
        notificationCenter.removeDeliveredNotifications(withIdentifiers: [id])
    }

    private func rememberAlarmIDs(_ ids: Set<UUID>) {
        knownAlarmIDs = ids
        if ids.isEmpty {
            UserDefaults.standard.removeObject(forKey: "mio.alarm.identities")
        } else {
            // Only identities are retained, so denied permission cannot silently
            // orphan a known alarm when its source post is deleted.
            UserDefaults.standard.set(ids.map(\.uuidString).sorted(), forKey: "mio.alarm.identities")
        }
    }

    static func alarmDescription(_ alarm: Alarm) -> String {
        guard let schedule = alarm.schedule else { return "Alarm" }
        switch schedule {
        case .fixed(let date):
            return date.formatted(date: .abbreviated, time: .shortened)
        case .relative(let relative):
            let time = String(format: "%02d:%02d", relative.time.hour, relative.time.minute)
            switch relative.repeats {
            case .never: return "\(time), nästa tillfälle"
            case .weekly(let weekdays):
                let names = MioAlarmWeekday.allCases.filter { weekdays.contains($0.value) }.map(\.shortTitle)
                return "\(time), \(names.joined(separator: ", "))"
            @unknown default: return time
            }
        @unknown default: return "Alarm"
        }
    }

    private func saveReminder(id: String, route: MioNotificationRoute, components: DateComponents, repeats: Bool) async -> Bool {
        guard !isBusy else { return false }
        isBusy = true
        errorMessage = nil
        statusMessage = nil
        defer { isBusy = false }
        do {
            notificationStatus = await notificationCenter.notificationSettings().authorizationStatus
            if notificationStatus == .notDetermined {
                _ = try await notificationCenter.requestAuthorization(options: [.alert, .sound, .badge])
                notificationStatus = await notificationCenter.notificationSettings().authorizationStatus
            }
            guard notificationStatus == .authorized || notificationStatus == .provisional else {
                errorMessage = "Notiser är inte tillåtna. Du kan ändra detta i iPhones Inställningar för Mio."
                return false
            }
            // Only generic text leaves the private app UI for notification surfaces.
            let content = UNMutableNotificationContent()
            content.title = "Mio"
            content.body = route.notificationBody
            content.userInfo = route.userInfo
            content.sound = .default
            let trigger = UNCalendarNotificationTrigger(dateMatching: components, repeats: repeats)
            guard trigger.nextTriggerDate() != nil else {
                errorMessage = "Tidpunkten kunde inte schemaläggas. Välj en annan tid."
                return false
            }
            let pending = await notificationCenter.pendingNotificationRequests()
            // Leave room below iOS's pending notification limit; never silently evict.
            guard pending.contains(where: { $0.identifier == id }) || pending.count < 60 else {
                errorMessage = "Du har många kommande påminnelser. Ta bort någon innan du sparar fler."
                return false
            }
            try await notificationCenter.add(UNNotificationRequest(identifier: id, content: content, trigger: trigger))
            await refresh()
            statusMessage = "Påminnelsen är sparad. Notiser följer iPhones ljud- och fokusinställningar."
            return true
        } catch {
            errorMessage = "Kunde inte spara påminnelsen. \(MioErrorText.action(for: error))"
            return false
        }
    }
}

private final class MioNotificationDelegate: NSObject, UNUserNotificationCenterDelegate {
    private let receive: @MainActor @Sendable (MioNotificationRoute) -> Void
    private let stillListening: @MainActor @Sendable () -> Void

    init(receive: @escaping @MainActor @Sendable (MioNotificationRoute) -> Void,
         stillListening: @escaping @MainActor @Sendable () -> Void) {
        self.receive = receive
        self.stillListening = stillListening
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                           withCompletionHandler completionHandler: @escaping @Sendable () -> Void) {
        let action = response.actionIdentifier
        // Dismissal and unknown payloads only finish the native callback. Copy a
        // Sendable ID-only route before crossing to the main actor.
        guard action == UNNotificationDefaultActionIdentifier || action == MioSystemServices.stillListeningYesAction,
              let route = MioNotificationRoute(userInfo: response.notification.request.content.userInfo) else {
            completionHandler()
            return
        }
        Task { @MainActor [receive, stillListening] in
            // Ja, and opening the question, keep listening without restarting the microphone.
            if route == .stillListening { stillListening() }
            if action == UNNotificationDefaultActionIdentifier { receive(route) }
            completionHandler()
        }
    }

    /// Only the silence question is shown while Mio is open, since she may not be looking at
    /// the screen; every other notification keeps iOS's default of not showing in the foreground.
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                           withCompletionHandler completionHandler: @escaping @Sendable (UNNotificationPresentationOptions) -> Void) {
        let isQuestion = notification.request.identifier == MioSystemServices.stillListeningID
        completionHandler(isQuestion ? [.banner, .sound] : [])
    }
}

enum MioAlarmWeekday: Int, CaseIterable, Identifiable {
    case monday, tuesday, wednesday, thursday, friday, saturday, sunday

    var id: Int { rawValue }
    var value: Locale.Weekday {
        switch self {
        case .monday: .monday
        case .tuesday: .tuesday
        case .wednesday: .wednesday
        case .thursday: .thursday
        case .friday: .friday
        case .saturday: .saturday
        case .sunday: .sunday
        }
    }
    var title: String {
        switch self {
        case .monday: "Måndag"
        case .tuesday: "Tisdag"
        case .wednesday: "Onsdag"
        case .thursday: "Torsdag"
        case .friday: "Fredag"
        case .saturday: "Lördag"
        case .sunday: "Söndag"
        }
    }
    var shortTitle: String { String(title.prefix(3)).lowercased() }
}
