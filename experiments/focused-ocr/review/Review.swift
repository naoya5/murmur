import CoreGraphics
import Darwin
import Foundation
import ImageIO
import UniformTypeIdentifiers

// The file lab has no OS focus/capture token: the reviewed input is precisely the immutable
// image shown to the participant. Never pretend that this establishes live AX provenance.
enum Sample: Int, CaseIterable {
    case product, last, ambiguous
    var reading: String { ["スウィフトユーアイ", "ラスト", "ドッカー"][rawValue] }
    var printed: String { ["SwiftUI", "Rust", "Docker docker"][rawValue] }
    var words: Set<String> { [Set(["SwiftUI"]), ["Rust"], ["Docker", "docker"]][rawValue] }
    var title: String { ["製品名: SwiftUI", "誤候補: 最後の意味の「ラスト」", "同音: Docker / docker"][rawValue] }
}

enum Verdict: Equatable {
    case empty, preview, reading, noMatch, offered(String), kept, accepted(String), failed
}

struct Review {
    private(set) var id = UUID()
    private(set) var image: CGImage?
    private(set) var sample: Sample = .product
    private(set) var verdict = Verdict.empty
    var original: String { image == nil ? "" : sample.reading }

    mutating func set(_ image: CGImage?, sample: Sample = .product) {
        self.image = image; self.sample = sample; id = UUID()
        verdict = image == nil ? .empty : .preview
    }
    mutating func start() -> (UUID, CGImage, Set<String>)? {
        guard verdict == .preview, let image else { return nil }
        verdict = .reading
        return (id, image, sample.words)
    }
    mutating func finish(_ ticket: UUID, _ found: Set<String>?) {
        guard ticket == id, verdict == .reading else { return }
        guard let found else { verdict = .failed; return }
        let eligible = sample.words.intersection(found)
        verdict = eligible.count == 1 ? .offered(eligible.first!) : .noMatch
    }
    mutating func decide(use: Bool) {
        guard case let .offered(word) = verdict else { return }
        verdict = use ? .accepted(word) : .kept
    }
}

enum Strip {
    static let maxBytes = 1_048_576
    static func decode(_ data: Data) -> CGImage? {
        guard !data.isEmpty, data.count <= maxBytes,
              let src = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary),
              CGImageSourceGetType(src) as String? == UTType.png.identifier,
              CGImageSourceGetCount(src) == 1,
              let properties = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int,
              let height = properties[kCGImagePropertyPixelHeight] as? Int,
              (1...960).contains(width), (1...144).contains(height),
              let image = CGImageSourceCreateImageAtIndex(src, 0, [kCGImageSourceShouldCacheImmediately: true] as CFDictionary),
              image.width == width, image.height == height else { return nil }
        return image
    }
    static func openSelected(_ url: URL) -> CGImage? {
        guard url.isFileURL else { return nil }
        let fd = url.withUnsafeFileSystemRepresentation {
            path -> Int32 in
            guard let path else { return -1 }
            return Darwin.open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        }
        guard fd >= 0 else { return nil }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? handle.close() }
        var st = stat(), fs = statfs()
        guard fstat(fd, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG, (1...Int64(maxBytes)).contains(st.st_size),
              fstatfs(fd, &fs) == 0, fs.f_flags & UInt32(MNT_LOCAL) != 0,
              let data = try? handle.read(upToCount: maxBytes + 1), data.count == st.st_size else { return nil }
        return decode(data)
    }
}
