import CoreGraphics
import CoreText
import Foundation
import Vision

enum FixtureError: Error { case image, assertion(Int) }

// Offscreen, fixed-size, one-row synthetic window fragment. No disk images or capture APIs.
func drawFixture(_ label: String) throws -> CGImage {
    guard let context = CGContext(data: nil, width: 920, height: 96, bitsPerComponent: 8,
                                  bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                  bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { throw FixtureError.image }
    context.setFillColor(gray: 1, alpha: 1)
    context.fill(CGRect(x: 0, y: 0, width: 920, height: 96))
    let line = CTLineCreateWithAttributedString(NSAttributedString(string: label, attributes: [
        NSAttributedString.Key(kCTFontAttributeName as String):
            CTFontCreateWithName("HiraginoSans-W5" as CFString, 38, nil),
        NSAttributedString.Key(kCTForegroundColorAttributeName as String): CGColor(gray: 0, alpha: 1)
    ]))
    context.textPosition = CGPoint(x: 24, y: 30)
    CTLineDraw(line, context)
    guard let image = context.makeImage() else { throw FixtureError.image }
    return image
}

// No recognized string leaves this function: only spellings from the supplied dictionary.
// Delimit only on whitespace; never extract identifiers from URLs, email or compound tokens.
func recognize(_ image: CGImage, vocabulary: Set<String>) throws -> Set<String> {
    guard image.width <= 960, image.height <= 144 else { return [] }
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.revision = VNRecognizeTextRequestRevision3
    request.usesLanguageCorrection = false
    request.recognitionLanguages = ["ja-JP", "en-US"]
    try VNImageRequestHandler(cgImage: image).perform([request])
    guard let results = request.results, results.count <= 4 else { return [] }
    var found = Set<String>()
    for observation in results {
        guard let line = observation.topCandidates(1).first, line.confidence >= 0.8,
              line.string.utf8.count <= 256 else { continue }
        for word in line.string.split(whereSeparator: { $0.isWhitespace }) {
            if let known = vocabulary.first(where: { $0 == word }) { found.insert(known) }
        }
    }
    return found
}
