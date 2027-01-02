import Foundation
import EventKit

struct CalendarOption { let id: String; let label: String }
struct OccurrenceRow { let series: String; let start, end: Int64; let eligible: Bool }

// One serial queue per source. An epoch may be invalidated by a store callback even
// while EventKit is returning rows. Results are never published from this queue.
final class Fence: @unchecked Sendable {
    private let lock = NSLock()
    private var alive = true
    func cancel() { lock.lock(); alive = false; lock.unlock() }
    var open: Bool { lock.lock(); defer { lock.unlock() }; return alive }
}

protocol Source: AnyObject {
    var granted: Bool { get }
    func calendars(_ allowed: @escaping () -> Bool) -> [CalendarOption]?
    func rows(_ id: String, first: Int64, last: Int64, _ allowed: @escaping () -> Bool) -> [OccurrenceRow]?
}

struct Window {
    let utc, first, last: Int64
    let tick: UInt64
    func fresh(_ wall: Int64, _ mono: UInt64) -> Bool {
        wall >= utc && wall - utc <= 5 && mono >= tick && mono - tick <= 5
    }
}

func collect(_ source: Source, id: String, window: Window, now: @escaping () -> (Int64, UInt64),
             session: Fence, operation: Fence) -> [OccurrenceRow]? {
    func allowed() -> Bool {
        let (wall, mono) = now()
        return session.open && operation.open && window.fresh(wall, mono) && source.granted
    }
    guard !id.isEmpty, window.first <= window.last, window.last - window.first <= 330, allowed(),
          let rows = source.rows(id, first: window.first, last: window.last, allowed),
          rows.count <= 128, allowed() else { return nil }
    return rows
}

func sampleClocks() -> (Int64, UInt64) {
    (Int64(Date().timeIntervalSince1970), UInt64(ProcessInfo.processInfo.systemUptime))
}

final class Fixture: Source {
    var granted = true
    let start: Int64
    init(_ start: Int64) { self.start = start }
    func calendars(_ allowed: @escaping () -> Bool) -> [CalendarOption]? {
        allowed() ? [.init(id: "sample", label: "テスト用カレンダー")] : nil
    }
    func rows(_ id: String, first: Int64, last: Int64, _ allowed: @escaping () -> Bool) -> [OccurrenceRow]? {
        guard allowed(), id == "sample" else { return nil }
        return [OccurrenceRow(series: "demo", start: start, end: start + 900, eligible: true)]
    }
}

final class NativeSource: Source {
    let store = EKEventStore() // constructed only after the full-access disclosure
    var granted: Bool { EKEventStore.authorizationStatus(for: .event) == .fullAccess }

    func calendars(_ allowed: @escaping () -> Bool) -> [CalendarOption]? {
        guard allowed(), granted else { return nil }
        let calendars = store.calendars(for: .event)
        guard calendars.count <= 128, allowed(), granted else { return nil }
        // Names are only for the explicit picker, never part of policy, logging, or notices.
        let options = calendars.map { CalendarOption(id: $0.calendarIdentifier, label: $0.title) }
        let counts = Dictionary(grouping: options, by: { $0.label }).mapValues(\.count)
        // Identical labels can't identify a positive selection; don't offer either.
        return options.filter { !$0.id.isEmpty && !$0.label.isEmpty && counts[$0.label] == 1 }
    }

    func rows(_ id: String, first: Int64, last: Int64, _ allowed: @escaping () -> Bool) -> [OccurrenceRow]? {
        guard !id.isEmpty, allowed(), let calendar = store.calendar(withIdentifier: id),
              calendar.calendarIdentifier == id, allowed() else { return nil }
        let predicate = store.predicateForEvents(withStart: Date(timeIntervalSince1970: Double(first)),
            end: Date(timeIntervalSince1970: Double(last + 1)), calendars: [calendar])
        var rows = [OccurrenceRow](), seen = 0, complete = true
        guard allowed() else { return nil }
        store.enumerateEvents(matching: predicate) { event, stop in
            seen += 1
            guard seen <= 128, allowed(), event.calendar?.calendarIdentifier == id else {
                complete = false; stop.pointee = true; return
            }
            guard let start = event.startDate, let end = event.endDate else { return }
            let utc = Int64(start.timeIntervalSince1970)
            guard utc >= first, utc <= last else { return }
            let series = event.calendarItemIdentifier
            guard !series.isEmpty else { complete = false; stop.pointee = true; return }
            var eligible = false
            if !event.isAllDay && event.status == .confirmed, let people = event.attendees, people.count <= 128 {
                // Never use name/email/URL. Only look at self/response flags in EventKit's array.
                let me = people.filter { $0.isCurrentUser }
                let other = people.contains { !$0.isCurrentUser }
                eligible = other && ((me.count == 1 && me[0].participantStatus == .accepted)
                    || (me.isEmpty && event.organizer?.isCurrentUser == true))
            }
            rows.append(OccurrenceRow(series: series, start: utc, end: Int64(end.timeIntervalSince1970), eligible: eligible))
        }
        return complete && allowed() ? rows : nil
    }
}
