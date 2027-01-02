import Foundation

// Fail with the source line, not the transcript, OCR string, image or OS error payload.
private func check(_ value: Bool, line: Int = #line) throws {
    if !value { throw FixtureError.assertion(line) }
}
private let allowed = Focus(optedInForThisWindow: true, secureInput: false, field: .ordinaryEditable)
private let dictionary = LocalDictionary(entries: [
    Entry(reading: "クバネティス", spelling: "Kubernetes"),
    Entry(reading: "スウィフトユーアイ", spelling: "SwiftUI"),
    Entry(reading: "ラスト", spelling: "Rust"),
    Entry(reading: "ドッカー", spelling: "Docker"),
    Entry(reading: "ドッカー", spelling: "docker"),
    Entry(reading: "エスキューライト", spelling: "SQLite"),
    Entry(reading: "コアエムエル", spelling: "CoreML"),
])

private func policyTests() throws -> Int {
    var checks = 0
    func expect(_ value: Bool, line: Int = #line) throws {
        try check(value, line: line)
        checks += 1
    }
    var variants = [Focus]()
    func variant(_ change: (inout Focus) -> Void) {
        var value = allowed; change(&value); variants.append(value)
    }
    variant { $0.secureInput = nil }; variant { $0.secureInput = true }
    variant { $0.field = .password }; variant { $0.field = .unknown }
    variant { $0.optedInForThisWindow = false }; variant { $0.window = 0 }
    variant { $0.pid = 0 }; variant { $0.processInstance = 0 }; variant { $0.fieldInstance = 0 }
    for invalid in variants {
        try expect(OneShot(explicitAction: true, target: invalid, now: 0) == nil)
    }
    try expect(OneShot(explicitAction: false, target: allowed, now: 0) == nil)
    variant { $0.epoch += 1 }; variant { $0.pid += 1 }; variant { $0.processInstance += 1 }
    variant { $0.window += 1 }; variant { $0.fieldInstance += 1 }

    for mismatch in variants.map(Optional.some) + [nil] {
        for stage in 0..<3 {
            var reads = 0, captures = 0, scans = 0
            let action = OneShot(explicitAction: true, target: allowed, now: 0)
            let candidate = action?.suggest(span: "ドッカー", dictionary: dictionary, clock: { 1 },
                current: { defer { reads += 1 }; return reads == stage ? mismatch : allowed },
                capture: { captures += 1; return AttributedFrame(origin: allowed, image: ()) },
                recognize: { _, _ in scans += 1; return ["Docker"] })
            try expect(candidate == nil && captures == (stage > 0 ? 1 : 0) &&
                       scans == (stage > 1 ? 1 : 0))
        }
    }
    for badOrigin in variants {
        let action = OneShot(explicitAction: true, target: allowed, now: 0)
        let candidate = action?.suggest(span: "ドッカー", dictionary: dictionary, clock: { 1 },
            current: { allowed }, capture: { AttributedFrame(origin: badOrigin, image: ()) },
            recognize: { _, _ in fatalError("foreign frame reached OCR") })
        try expect(candidate == nil)
    }

    for t in [Double.nan, -1, 9] {
        let action = OneShot(explicitAction: true, target: allowed, now: 0)
        try expect(action?.suggest(span: "ドッカー", dictionary: dictionary, clock: { t },
            current: { allowed }, capture: { () -> AttributedFrame<Void> in fatalError("late capture") },
            recognize: { _, _ in [] }) == nil)
    }
    // Expiring during recognition also prevents publication. OCR failures consume the grant.
    var timeReads = 0
    let expires = OneShot(explicitAction: true, target: allowed, now: 0)
    try expect(expires?.suggest(span: "ドッカー", dictionary: dictionary,
        clock: { defer { timeReads += 1 }; return timeReads == 2 ? 9 : 1 }, current: { allowed },
        capture: { AttributedFrame(origin: allowed, image: ()) }, recognize: { _, _ in ["Docker"] }) == nil)
    let failed = OneShot(explicitAction: true, target: allowed, now: 0)
    do {
        _ = try failed?.suggest(span: "ドッカー", dictionary: dictionary, clock: { 1 }, current: { allowed },
            capture: { AttributedFrame(origin: allowed, image: ()) },
            recognize: { _, _ in throw FixtureError.image })
        throw FixtureError.assertion(#line)
    } catch FixtureError.image {}
    try expect(failed?.suggest(span: "ドッカー", dictionary: dictionary, clock: { 1 }, current: { allowed },
        capture: { () -> AttributedFrame<Void> in fatalError("spent ticket captured") },
        recognize: { _, _ in [] }) == nil)
    let ticket = OneShot(explicitAction: true, target: allowed, now: 0)
    func once() -> String? {
        ticket?.suggest(span: "ドッカー", dictionary: dictionary, clock: { 1 }, current: { allowed },
            capture: { AttributedFrame(origin: allowed, image: 1) }, recognize: { _, _ in ["Docker"] })
    }
    try expect(once() == "Docker"); try expect(once() == nil)
    func suggest(for span: String, visible: Set<String>) -> String? {
        OneShot(explicitAction: true, target: allowed, now: 0)?.suggest(span: span,
            dictionary: dictionary, clock: { 1 }, current: { allowed },
            capture: { AttributedFrame(origin: allowed, image: ()) }, recognize: { _, _ in visible })
    }
    try expect(suggest(for: "ドッカー", visible: ["docker", "Docker"]) == nil)
    try expect(suggest(for: "ドッカー", visible: ["unregistered"]) == nil)
    try expect(suggest(for: "myDocker", visible: ["Docker"]) == nil)
    try expect(suggest(for: "ここはドッカーです", visible: ["Docker"]) == nil)
    for (span, words) in [
        ("Docker", dictionary), ("未登録", dictionary), ("", dictionary),
        ("ドッカー", LocalDictionary(entries: Set((0..<9).map { Entry(reading: "ドッカー", spelling: "term" + String($0)) }))),
    ] {
        let action = OneShot(explicitAction: true, target: allowed, now: 0)
        try expect(action?.suggest(span: span, dictionary: words, clock: { 1 }, current: { allowed },
            capture: { () -> AttributedFrame<Void> in fatalError("ineligible span captured") },
            recognize: { _, _ in [] }) == nil)
    }
    let scoped = OneShot(explicitAction: true, target: allowed, now: 0)
    var offered: Set<String> = []
    let scopedResult = scoped?.suggest(span: "ドッカー", dictionary: dictionary, clock: { 1 },
        current: { allowed }, capture: { AttributedFrame(origin: allowed, image: ()) },
        recognize: { _, spellings in offered = spellings; return ["Rust"] })
    try expect(offered == ["docker", "Docker"] && scopedResult == nil)
    return checks
}

private struct Case {
    let row: String
    let span: String
    let intended: String
    init(_ row: String, _ span: String, _ intended: String? = nil) {
        self.row = row; self.span = span; self.intended = intended ?? span
    }
}
// Hand-authored spans, not an ASR model or audio. The last negative has an exact, plausible
// foreground distractor. The OCR pipeline must not use the intended spelling as input.
private let cases = [
    Case("Kubernetes", "クバネティス", "Kubernetes"),
    Case("SwiftUI", "スウィフトユーアイ", "SwiftUI"),
    Case("Rust", "ラスト", "Rust"),
    Case("Docker", "ドッカー", "Docker"),
    Case("docker", "ドッカー", "docker"),
    Case("SQLite", "エスキューライト", "SQLite"),
    Case("CoreML", "コアエムエル", "CoreML"),
    Case("設定    Docker    実行", "ドッカー", "Docker"),
    Case("Docker", "Docker"), Case("SwiftUI", "mySwiftUI"),
    Case("Docker", "ドッカーについて"), Case("Docker docker", "ドッカー"),
    Case("SwiftUI", "ラスト"), Case("確認", "ドッカー"),
    Case("example.test/Docker", "ドッカー"), Case("my_Docker", "ドッカー"),
    Case("Docker", "新しい識別子"), Case("Rust", "ラスト"),
]

private func bench() throws {
    let now = { ProcessInfo.processInfo.systemUptime }
    // Render all inputs once outside timing. The cold request is reported separately.
    let images = try cases.map { try drawFixture($0.row) }
    var totals = [Double](), baselines = [Double]()
    var baseExact = 0, candidateExact = 0, helped = 0, hurt = 0, offers = 0
    let cold = now()
    _ = try recognize(images[0], vocabulary: dictionary.candidates(for: cases[0].span))
    let coldMs = (now() - cold) * 1000
    for _ in 0..<3 {
        for (fixture, image) in zip(cases, images) {
            try autoreleasepool {
                let startBase = now()
                let before = fixture.span == fixture.intended
                if before { baseExact += 1 }
                baselines.append((now() - startBase) * 1000)
                let start = now()
                let proposed = try OneShot(explicitAction: true, target: allowed, now: start)?
                    .suggest(span: fixture.span, dictionary: dictionary, clock: now, current: { allowed },
                             capture: { AttributedFrame(origin: allowed, image: image) },
                             recognize: recognize)
                let after = (proposed ?? fixture.span) == fixture.intended
                totals.append((now() - start) * 1000)
                if proposed != nil { offers += 1 }
                if after { candidateExact += 1 }
                if after && !before { helped += 1 }
                if !after && before { hurt += 1 }
            }
        }
    }
    // A silent OCR no-op must not pass. Exact counts and performance may vary by host.
    try check(helped > 0 && totals.count == cases.count * 3)
    func percentile(_ data: [Double], _ fraction: Double) -> Double {
        data.sorted()[Int(ceil(Double(data.count) * fraction)) - 1]
    }
    print("cases=\(cases.count) passes=3 scored=\(totals.count) base_exact=\(baseExact) ranked_exact=\(candidateExact) suggested=\(offers) helped=\(helped) harmed=\(hurt)")
    print(String(format: "base_p50_ms=%.6f warm_p50_ms=%.2f warm_p95_ms=%.2f first_ocr_ms=%.2f",
                 percentile(baselines, 0.50), percentile(totals, 0.50), percentile(totals, 0.95), coldMs))
}

do {
    print("policy_assertions=\(try policyTests())")
    try bench()
} catch FixtureError.assertion(let line) {
    print("policy_failure_at_line=\(line)"); exit(1)
} catch {
    print("synthetic_probe_failed"); exit(1)
}
