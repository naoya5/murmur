import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

// Only the user-launched QA binary presents a window. --self-test uses generated fixtures; neither mode
// requests TCC, samples another app, changes settings, writes speech/history or uses a pasteboard.
@MainActor final class Demo: NSObject, NSApplicationDelegate, NSWindowDelegate {
    lazy var window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 680, height: 430),
                          styleMask: [.titled, .closable, .miniaturizable], backing: .buffered, defer: false)
    let picker = NSPopUpButton()
    let picture = NSImageView()
    let source = NSTextField(labelWithString: "")
    let status = NSTextField(wrappingLabelWithString: "")
    let run = NSButton(), keep = NSButton(), accept = NSButton()
    var review = Review()
    var busy = false
    func applicationDidFinishLaunching(_ note: Notification) {
        window.title = "Murmur · 表記確認ラボ"; window.delegate = self
        window.isReleasedWhenClosed = false; window.isRestorable = false
        window.contentView = content()
        loadSample(); window.center(); window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }
    func content() -> NSView {
        let stack = NSStackView(); stack.orientation = .vertical; stack.alignment = .leading; stack.spacing = 12
        stack.edgeInsets = NSEdgeInsets(top: 24, left: 24, bottom: 24, right: 24)
        let title = NSTextField(labelWithString: "画像1枚で表記を確認"); title.font = .boldSystemFont(ofSize: 21)
        let help = NSTextField(wrappingLabelWithString: "公開してよいテスト画像のみ。サンプルを選ぶか、切り抜き済みPNGを選んで目視してから読み取ります。画面の撮影・自動訂正・コピー・保存はしません。")
        help.preferredMaxLayoutWidth = 620
        [title, help].forEach(stack.addArrangedSubview)
        picker.addItems(withTitles: Sample.allCases.map(\.title)); picker.target = self; picker.action = #selector(loadSample)
        let load = NSButton(title: "サンプルを表示", target: self, action: #selector(loadSample))
        let file = NSButton(title: "手元のPNGを選ぶ…", target: self, action: #selector(selectImage))
        stack.addArrangedSubview(NSStackView(views: [picker, load, file]))
        picture.imageScaling = .scaleProportionallyDown; picture.imageAlignment = .alignLeft
        picture.widthAnchor.constraint(equalToConstant: 620).isActive = true
        picture.heightAnchor.constraint(equalToConstant: 76).isActive = true
        picture.setAccessibilityLabel("今回だけ読み取る画像")
        stack.addArrangedSubview(picture)
        stack.addArrangedSubview(source)
        let clear = NSButton(title: "画像と結果を消す", target: self, action: #selector(reset))
        for (button, title, action) in [(run, "この画像だけOCR", #selector(readImage)), (keep, "原文を残す", #selector(keepOriginal)), (accept, "候補を試す", #selector(useCandidate))] {
            button.title = title; button.bezelStyle = .rounded; button.target = self; button.action = action
        }
        stack.addArrangedSubview(NSStackView(views: [run, keep, accept, clear]))
        status.preferredMaxLayoutWidth = 620; stack.addArrangedSubview(status)
        return stack
    }
    func applicationDidResignActive(_ note: Notification) { reset() }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
    @objc func reset() { review.set(nil); sync() }
    @objc func loadSample() {
        guard let sample = Sample(rawValue: picker.indexOfSelectedItem) else { reset(); return }
        review.set(try? drawFixture(sample.printed), sample: sample); sync()
    }
    @objc func selectImage() {
        reset()
        let panel = NSOpenPanel()
        panel.title = "公開してよい、切り抜き済みのPNGのみ"
        panel.message = "最大960 × 144 px、1 MiB。選んだ画像はまだOCRしません。"
        panel.allowedContentTypes = [.png]; panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false; panel.resolvesAliases = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        guard let sample = Sample(rawValue: picker.indexOfSelectedItem), let image = Strip.openSelected(url) else {
            status.stringValue = "読み込めません。静止PNGの形式・サイズ・ローカル保存を確認してください。"; return
        }
        review.set(image, sample: sample); sync()
    }
    @objc func readImage() {
        guard !busy, let (ticket,image,words) = review.start() else { return }
        busy = true; sync()
        DispatchQueue.global(qos: .userInitiated).async {
            let found = try? recognize(image, vocabulary: words)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.busy = false; self.review.finish(ticket, found); self.sync()
            }
        }
    }
    @objc func keepOriginal() { review.decide(use: false); sync() }
    @objc func useCandidate() { review.decide(use: true); sync() }
    func sync() {
        picture.image = review.image.map { NSImage(cgImage: $0, size: NSSize(width: $0.width, height: $0.height)) }
        source.stringValue = review.image == nil ? "原文: 未選択" : "原文（不変）: " + review.original
        run.isEnabled = !busy && review.verdict == .preview
        if case .offered = review.verdict { keep.isEnabled = true; accept.isEnabled = true }
        else { keep.isEnabled = false; accept.isEnabled = false }
        switch review.verdict {
        case .empty: status.stringValue = "画像と結果は表示されていません。"
        case .preview: status.stringValue = "未読取。この読みと画像の組み合わせでよければOCRしてください。"
        case .reading: status.stringValue = "この画像のみを照合中…"
        case .noMatch: status.stringValue = "一意の辞書候補なし。原文を残します。"
        case .offered(let word): status.stringValue = "辞書候補: " + word + "。意味が違えば原文を残してください。"
        case .kept: status.stringValue = "原文を残しました: " + review.original
        case .accepted(let word): status.stringValue = "選択結果（このプレビューのみ）: " + word
        case .failed: status.stringValue = "読み取りに失敗しました。原文は変わりません。"
        }
    }
}

func selfTest() throws {
    func check(_ ok: Bool, _ line: Int = #line) throws { if !ok { throw FixtureError.assertion(line) } }
    let img = try drawFixture("Rust")
    let bytes = NSMutableData()
    guard let dst = CGImageDestinationCreateWithData(bytes, UTType.png.identifier as CFString, 1, nil) else { throw FixtureError.image }
    CGImageDestinationAddImage(dst, img, nil); try check(CGImageDestinationFinalize(dst))
    let snapshot = Strip.decode(bytes as Data); try check(snapshot != nil)
    try check(Strip.decode(Data()) == nil && Strip.decode(Data(repeating: 1, count: Strip.maxBytes+1)) == nil)
    // Only test-owned scratch files go through the same descriptor path as an explicit pick.
    let fm = FileManager.default, dir = FileManager.default.temporaryDirectory.appendingPathComponent("murmur-ocr-" + UUID().uuidString)
    try fm.createDirectory(at: dir, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    defer { try? fm.removeItem(at: dir) }
    let file = dir.appendingPathComponent("fixture.png"), link = dir.appendingPathComponent("alias.png")
    try (bytes as Data).write(to: file)
    try check(Strip.openSelected(file) != nil && Strip.openSelected(dir) == nil)
    try fm.createSymbolicLink(at: link, withDestinationURL: file)
    try check(Strip.openSelected(link) == nil)
    try Data([0x50,0x4e,0x47]).write(to: file); try check(Strip.openSelected(file) == nil)
    try Data(repeating: 0, count: Strip.maxBytes + 1).write(to: file); try check(Strip.openSelected(file) == nil)
    for (w,h) in [(961,1),(1,145)] {
        let ctx = CGContext(data: nil,width: w,height: h,bitsPerComponent: 8,bytesPerRow: 0,
                            space: CGColorSpaceCreateDeviceRGB(),bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        let big = NSMutableData()
        guard let image = ctx?.makeImage(), let out = CGImageDestinationCreateWithData(big, UTType.png.identifier as CFString, 1, nil) else { throw FixtureError.image }
        CGImageDestinationAddImage(out,image,nil); try check(CGImageDestinationFinalize(out))
        try (big as Data).write(to: file); try check(Strip.openSelected(file) == nil)
    }
    var r = Review()
    r.set(snapshot, sample: .last)
    try check(r.verdict == .preview && r.original == "ラスト")
    guard let (id, image, words) = r.start() else { throw FixtureError.image }
    try check(r.start() == nil)
    r.finish(id, try recognize(image,vocabulary: words))
    try check(r.verdict == .offered("Rust") && r.original == "ラスト")
    r.decide(use: false); try check(r.verdict == .kept && r.original == "ラスト")
    r.decide(use: true); try check(r.verdict == .kept)
    r.set(snapshot, sample: .last)
    guard let (newID,_,_) = r.start() else { throw FixtureError.image }
    r.finish(id, ["Rust"]); try check(r.verdict == .reading)
    r.finish(newID, ["Rust"]); r.decide(use: true)
    try check(r.verdict == .accepted("Rust") && r.original == "ラスト")
    r.set(snapshot, sample: .ambiguous)
    guard let (both,_,_) = r.start() else { throw FixtureError.image }
    r.finish(both, ["Docker","docker"]); try check(r.verdict == .noMatch)
    r.set(nil); r.finish(both, ["Docker"]); try check(r.image == nil && r.original.isEmpty && r.verdict == .empty)
    // Exercise the actual AppKit controls detached from a window. Never order a window,
    // activate an app, open the chooser or write to the pasteboard in this path.
    try MainActor.assumeIsolated {
        _ = NSApplication.shared
        let demo = Demo()
        let tree = demo.content()
        try check(!tree.subviews.isEmpty)
        demo.picker.selectItem(at: Sample.last.rawValue)
        demo.loadSample()
        try check(demo.source.stringValue.contains("ラスト") && demo.run.isEnabled && !demo.accept.isEnabled)
        guard let (ticket, _, _) = demo.review.start() else { throw FixtureError.image }
        demo.review.finish(ticket, ["Rust"]); demo.sync()
        try check(demo.keep.isEnabled && demo.accept.isEnabled && !demo.run.isEnabled)
        demo.keepOriginal()
        try check(demo.status.stringValue.contains("原文を残しました") && demo.review.original == "ラスト")
        demo.reset()
        try check(demo.picture.image == nil && !demo.accept.isEnabled && !demo.run.isEnabled)
    }
    print("native_appkit_controls=pass")
    print("review_lab=pass real_vision_png=1 wrong_candidate_never_applied_implicitly=1 stale_result_dropped=1")
}
if CommandLine.arguments.dropFirst() == ["--self-test"] {
    do { try selfTest() } catch FixtureError.assertion(let line) { print("review_failure_at_line=\(line)"); exit(1) }
    catch { print("review_lab_failed"); exit(1) }
} else if CommandLine.arguments.count == 1 {
    MainActor.assumeIsolated {
        let app = NSApplication.shared
        let delegate = Demo(); app.delegate = delegate
        app.setActivationPolicy(.regular); withExtendedLifetime(delegate) { app.run() }
    }
} else { exit(2) }
