import Foundation

// A fixture models a broker that can attest to the *same* explicit target across all stages.
// Presence of a PID, permission, or an AX text role alone is not an attestation.
struct Focus: Equatable {
    enum Field { case ordinaryEditable, password, unknown }
    var processInstance: UInt64 = 1
    var pid: UInt32 = 123
    var window: UInt32 = 4
    var fieldInstance: UInt64 = 5
    // Advance on every focus/consent change, even when returning to the original target.
    var epoch: UInt64 = 1
    var optedInForThisWindow = false
    var secureInput: Bool? = nil
    var field: Field = .unknown

    var allowed: Bool {
        optedInForThisWindow && secureInput == false && field == .ordinaryEditable &&
            pid != 0 && processInstance != 0 && window != 0 && fieldInstance != 0
    }
}

struct Entry: Hashable {
    let reading: String
    let spelling: String
}

// Only synthetic fixtures supply dictionary entries. OCR cannot introduce an identifier.
// Ranking produces a review candidate for one complete dictation span, never a replacement.
struct LocalDictionary {
    let entries: Set<Entry>
    var vocabulary: Set<String> { Set(entries.map(\.spelling)) }

    func suggestion(for span: String, visible: Set<String>) -> String? {
        guard span.utf8.count <= 128,
              span.unicodeScalars.allSatisfy({ (0x30A1...0x30FA).contains($0.value) ||
                  $0.value == 0x30FC }) else { return nil }
        let matches = Set(entries.lazy.filter {
            $0.reading == span && visible.contains($0.spelling)
        }.map(\.spelling))
        return matches.count == 1 ? matches.first : nil
    }
}

struct AttributedFrame<Image> {
    let origin: Focus
    let image: Image
}

// Invocation token is consumed even on refusal or error. There is deliberately no real OS
// snapshot provider or screen source. The serial fixture controls origin and monotonic time.
final class OneShot {
    private var armed: Focus?
    private let start: Double

    init?(explicitAction: Bool, target: Focus, now: Double) {
        guard explicitAction, target.allowed, now.isFinite else { return nil }
        armed = target
        start = now
    }

    func suggest<Image>(span: String, dictionary: LocalDictionary, clock: () -> Double,
                        current: () -> Focus?,
                        capture: () throws -> AttributedFrame<Image>,
                        recognize: (Image, Set<String>) throws -> Set<String>) rethrows -> String? {
        guard let target = armed else { return nil }
        armed = nil
        func valid() -> Bool {
            let elapsed = clock() - start
            return (0...8).contains(elapsed) && current() == target
        }
        guard valid() else { return nil }
        let frame = try capture()
        guard frame.origin == target, valid() else { return nil }
        let visible = try recognize(frame.image, dictionary.vocabulary)
        let result = dictionary.suggestion(for: span, visible: visible)
        return valid() ? result : nil
    }
}
