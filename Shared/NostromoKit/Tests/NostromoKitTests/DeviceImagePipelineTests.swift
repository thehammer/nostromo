// NostromoKit — DeviceImagePipelineTests.swift
//
// What a picture becomes before it can leave the phone (the Act send's pictures): one small upright
// JPEG with nothing about where or when it was taken, and a tray that holds at most what the host
// takes. Every image here is made in code (no binary fixtures). What these guard:
//   * size: the longest side is the smaller of 1568, the host's limit and the picture's own (never
//     upscaled), and the result is never over the per-picture byte limit (it is refused as too large
//     when no quality or size gets it under);
//   * privacy: no GPS, no camera or date metadata and no orientation tag survives, from a JPEG or a
//     HEIC; the picture is turned upright by its EXIF orientation first, and transparency is flattened
//     onto white (a screenshot with a clear background is not black);
//     the colour profile's name does not survive either; a picture shrunk so far that its short side
//     is under 400 px is flagged "too narrow to read" (never one that was not shrunk);
//   * what comes back: JPEG bytes, their size and SHA-256 (base64url, no padding), the source it
//     came from and a thumbnail whose longest side is 168 px (never larger than the picture);
//   * garbage is unreadable, never a crash;
//   * the tray refuses a fourth picture and a set over the total, in that order, and does not keep a
//     refused picture;
//   * the host's limits: the smaller of each number of the gate's and the Kit's own.

import XCTest
import CoreGraphics
import CryptoKit
import ImageIO
import UniformTypeIdentifiers
@testable import NostromoKit

// MARK: - Images made in code (shared by the other picture tests)

enum ImageFixtures {
    static let sRGB = CGColorSpace(name: CGColorSpace.sRGB)!

    /// A bitmap drawn by `draw`. Opaque unless `transparent` (then it starts fully clear).
    static func render(width: Int, height: Int, transparent: Bool = false, _ draw: (CGContext) -> Void) -> CGImage {
        let info = transparent ? CGImageAlphaInfo.premultipliedLast.rawValue : CGImageAlphaInfo.noneSkipLast.rawValue
        let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                                space: sRGB, bitmapInfo: info)!
        draw(context)
        return context.makeImage()!
    }

    static func fill(_ context: CGContext, _ rgb: (CGFloat, CGFloat, CGFloat), _ rect: CGRect) {
        context.setFillColor(red: rgb.0, green: rgb.1, blue: rgb.2, alpha: 1)
        context.fill(rect)
    }

    /// Top-left red, top-right green, bottom-left blue, bottom-right yellow.
    static func quadrants(width: Int, height: Int) -> CGImage {
        render(width: width, height: height) { context in
            let w = CGFloat(width) / 2, h = CGFloat(height) / 2
            fill(context, (1, 0, 0), CGRect(x: 0, y: h, width: w, height: h))
            fill(context, (0, 1, 0), CGRect(x: w, y: h, width: w, height: h))
            fill(context, (0, 0, 1), CGRect(x: 0, y: 0, width: w, height: h))
            fill(context, (1, 1, 0), CGRect(x: w, y: 0, width: w, height: h))
        }
    }

    /// The left half red, the right half blue.
    static func leftRedRightBlue(width: Int, height: Int) -> CGImage {
        render(width: width, height: height) { context in
            let w = CGFloat(width) / 2
            fill(context, (1, 0, 0), CGRect(x: 0, y: 0, width: w, height: CGFloat(height)))
            fill(context, (0, 0, 1), CGRect(x: w, y: 0, width: w, height: CGFloat(height)))
        }
    }

    /// A clear bitmap with an opaque red square in the middle.
    static func transparentWithRedSquare(width: Int, height: Int) -> CGImage {
        render(width: width, height: height, transparent: true) { context in
            fill(context, (1, 0, 0), CGRect(x: width / 3, y: height / 3, width: width / 3, height: height / 3))
        }
    }

    /// Random pixels (the same ones every run): the worst case for a JPEG.
    static func noise(width: Int, height: Int) -> CGImage {
        var state: UInt64 = 0x9E37_79B9_7F4A_7C15
        let words = width * height / 2
        var buffer = [UInt64](repeating: 0, count: words)
        for i in 0..<words {
            state ^= state << 13
            state ^= state >> 7
            state ^= state << 17
            buffer[i] = state
        }
        let data = buffer.withUnsafeBytes { Data($0) }
        let provider = CGDataProvider(data: data as CFData)!
        return CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
                       space: sRGB, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                       provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)!
    }

    /// `image` encoded as `type`, with `properties` as the file's metadata. Nil when this machine cannot.
    static func encode(_ image: CGImage, as type: UTType, properties: [CFString: Any]? = nil) -> Data? {
        let data = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(data, type.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(destination, image, properties as CFDictionary?)
        guard CGImageDestinationFinalize(destination) else { return nil }
        return data as Data
    }

    static func png(_ image: CGImage) -> Data { encode(image, as: .png)! }

    static func jpeg(_ image: CGImage, quality: Double) -> Data {
        encode(image, as: .jpeg, properties: [kCGImageDestinationLossyCompressionQuality: quality])!
    }

    // MARK: Reading what came out

    static func decode(_ data: Data) -> CGImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        return CGImageSourceCreateImageAtIndex(source, 0, nil)
    }

    static func properties(of data: Data) -> [String: Any]? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        return CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [String: Any]
    }

    static func size(of data: Data) -> (width: Int, height: Int)? {
        guard let properties = properties(of: data),
              let width = properties[kCGImagePropertyPixelWidth as String] as? Int,
              let height = properties[kCGImagePropertyPixelHeight as String] as? Int else { return nil }
        return (width, height)
    }

    /// The colour of the pixel at (`x`, `y`), counted from the top left.
    static func pixel(_ image: CGImage, x: Int, y: Int) -> (r: Int, g: Int, b: Int) {
        var bytes = [UInt8](repeating: 0, count: 4)
        bytes.withUnsafeMutableBytes { raw in
            let context = CGContext(data: raw.baseAddress, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
                                    space: sRGB, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
            context.interpolationQuality = .none
            context.draw(image, in: CGRect(x: -x, y: -(image.height - 1 - y), width: image.width, height: image.height))
        }
        return (Int(bytes[0]), Int(bytes[1]), Int(bytes[2]))
    }

    static func isRed(_ p: (r: Int, g: Int, b: Int)) -> Bool { p.r > 200 && p.g < 70 && p.b < 70 }
    static func isBlue(_ p: (r: Int, g: Int, b: Int)) -> Bool { p.b > 200 && p.r < 70 && p.g < 70 }
    static func isWhite(_ p: (r: Int, g: Int, b: Int)) -> Bool { p.r > 245 && p.g > 245 && p.b > 245 }

    static func sha256(_ data: Data) -> String {
        Data(SHA256.hash(data: data)).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    /// A one-pixel image, for a thumbnail that is not looked at.
    static func pixelImage() -> CGImage { render(width: 1, height: 1) { fill($0, (0.5, 0.5, 0.5), CGRect(x: 0, y: 0, width: 1, height: 1)) } }

    /// A picture the tray or the send can hold without a real JPEG behind it: `bytes` bytes, each
    /// picture's content set by `fill` so two of them differ.
    static func prepared(bytes: Int, fill: UInt8 = 1, source: ImageSource = .photo) -> PreparedImage {
        PreparedImage(data: Data(repeating: fill, count: bytes), mediaType: "image/jpeg", source: source,
                      pixelWidth: 10, pixelHeight: 10, thumbnail: pixelImage())
    }
}

// MARK: - The pipeline

final class DeviceImagePipelineTests: XCTestCase {

    private func prepare(_ data: Data, source: ImageSource = .photo,
                         limits: DeviceImageLimits = DeviceImageLimits()) throws -> PreparedImage {
        try DeviceImagePipeline.prepare(data: data, source: source, limits: limits)
    }

    private func longest(_ image: PreparedImage) -> Int { max(image.pixelWidth, image.pixelHeight) }

    // MARK: Size

    func testAPhoneSizedScreenshotComesOutAsAJPEGWhoseLongestSideIs1568() throws {
        let screenshot = ImageFixtures.png(ImageFixtures.quadrants(width: 1179, height: 2556))

        let out = try prepare(screenshot, source: .appScreen)

        XCTAssertEqual(out.pixelHeight, 1568)
        XCTAssertTrue((722...724).contains(out.pixelWidth), "the shape is kept: \(out.pixelWidth)")
        XCTAssertEqual(out.mediaType, "image/jpeg")
        XCTAssertEqual(out.source, .appScreen)
        XCTAssertEqual(Array(out.data.prefix(2)), [0xFF, 0xD8], "a JPEG")
        let size = try XCTUnwrap(ImageFixtures.size(of: out.data))
        XCTAssertEqual(size.width, out.pixelWidth, "the size it says is the size it is")
        XCTAssertEqual(size.height, out.pixelHeight)
    }

    func testASmallPictureIsNeverUpscaled() throws {
        let small = ImageFixtures.png(ImageFixtures.quadrants(width: 400, height: 300))

        let out = try prepare(small)

        XCTAssertEqual(out.pixelWidth, 400)
        XCTAssertEqual(out.pixelHeight, 300)
    }

    func testThePictureCannotBeLongerThanWhatTheHostTakes() throws {
        let wide = ImageFixtures.png(ImageFixtures.quadrants(width: 3000, height: 2000))

        let capped = try prepare(wide, limits: DeviceImageLimits(maxEdgePx: 1000))
        XCTAssertEqual(capped.pixelWidth, 1000)
        XCTAssertTrue((666...668).contains(capped.pixelHeight), "\(capped.pixelHeight)")

        let generous = try prepare(wide, limits: DeviceImageLimits(maxEdgePx: 4096))
        XCTAssertEqual(generous.pixelWidth, 1568, "a host that takes more does not make the picture bigger than the target")
    }

    func testThePictureOfAnyShapeIsUnderTheHostsLongestSide() throws {
        for (width, height) in [(5000, 100), (100, 5000), (2049, 2049), (1568, 1568), (1569, 10)] {
            let out = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: width, height: height)))
            XCTAssertLessThanOrEqual(longest(out), 1568, "\(width)x\(height)")
            XCTAssertGreaterThanOrEqual(out.pixelWidth, 1, "\(width)x\(height)")
            XCTAssertGreaterThanOrEqual(out.pixelHeight, 1, "\(width)x\(height)")
        }
    }

    // MARK: The byte limit

    func testTheResultIsNeverOverTheByteLimitWhateverIsGivenAndIsRefusedWhenNothingFits() throws {
        let inputs: [(String, Data)] = [
            ("a large smooth picture", ImageFixtures.png(ImageFixtures.quadrants(width: 3024, height: 4032))),
            ("a screenshot", ImageFixtures.png(ImageFixtures.quadrants(width: 1179, height: 2556))),
            ("noise", ImageFixtures.png(ImageFixtures.noise(width: 900, height: 900))),
            ("a small picture", ImageFixtures.png(ImageFixtures.quadrants(width: 64, height: 64))),
        ]
        for limit in [1_048_576, 300_000, 60_000, 8_000] {
            for (name, data) in inputs {
                let limits = DeviceImageLimits(maxImageBytes: limit)
                do {
                    let out = try prepare(data, limits: limits)
                    XCTAssertLessThanOrEqual(out.data.count, limit, "\(name) at \(limit)")
                    XCTAssertEqual(out.byteCount, out.data.count, "\(name) at \(limit)")
                } catch {
                    XCTAssertEqual(error as? PrepareError, .tooLarge, "\(name) at \(limit): nothing else may be thrown")
                }
            }
        }
    }

    func testALimitBetweenTwoQualitiesIsMetByTheLowerOne() throws {
        let noise = ImageFixtures.noise(width: 700, height: 700)
        let atBest = ImageFixtures.jpeg(noise, quality: 0.8).count
        let atWorst = ImageFixtures.jpeg(noise, quality: 0.5).count
        XCTAssertGreaterThan(atBest, atWorst + 1_000, "the premise: quality moves the size")
        let limit = (atBest + atWorst) / 2

        let out = try prepare(ImageFixtures.png(noise), limits: DeviceImageLimits(maxImageBytes: limit))

        XCTAssertLessThanOrEqual(out.byteCount, limit)
        XCTAssertLessThan(out.byteCount, atBest, "it took the quality down to fit, not the first try")
    }

    func testAPictureThatCannotFitIsTooLarge() {
        let noise = ImageFixtures.png(ImageFixtures.noise(width: 1600, height: 1600))

        XCTAssertThrowsError(try prepare(noise, limits: DeviceImageLimits(maxImageBytes: 20_000))) {
            XCTAssertEqual($0 as? PrepareError, .tooLarge)
        }
    }

    // MARK: Unreadable

    func testBytesThatAreNotAPictureAreUnreadable() {
        let garbage = Data((0..<2_000).map { UInt8(($0 * 31 + 7) % 251) })
        for (name, data) in [("garbage", garbage), ("empty", Data()), ("text", Data("not an image".utf8))] {
            XCTAssertThrowsError(try prepare(data), name) {
                XCTAssertEqual($0 as? PrepareError, .unreadable, name)
            }
        }
    }

    func testAPictureCutOffInTheMiddleOfItsHeaderIsUnreadable() {
        let png = ImageFixtures.png(ImageFixtures.quadrants(width: 50, height: 50))

        XCTAssertThrowsError(try prepare(png.prefix(12))) {
            XCTAssertEqual($0 as? PrepareError, .unreadable)
        }
    }

    // MARK: Orientation

    func testAPictureWithAnExifRotationComesOutUpright() throws {
        // Stored 400x200: red on the left, blue on the right. Orientation 6 says "turn it a quarter clockwise
        // to see it", so shown upright it is 200x400 with the red half on top.
        let stored = ImageFixtures.leftRedRightBlue(width: 400, height: 200)
        let rotated = try XCTUnwrap(ImageFixtures.encode(stored, as: .jpeg, properties: [
            kCGImagePropertyOrientation: 6,
            kCGImageDestinationLossyCompressionQuality: 0.95,
        ]))
        let tag = ImageFixtures.properties(of: rotated)?[kCGImagePropertyOrientation as String] as? Int
        XCTAssertEqual(tag, 6, "the premise: the input carries the rotation")

        let out = try prepare(rotated)

        XCTAssertEqual(out.pixelWidth, 200, "the sides are swapped")
        XCTAssertEqual(out.pixelHeight, 400)
        let image = try XCTUnwrap(ImageFixtures.decode(out.data))
        XCTAssertTrue(ImageFixtures.isRed(ImageFixtures.pixel(image, x: 100, y: 60)), "red is on top")
        XCTAssertTrue(ImageFixtures.isBlue(ImageFixtures.pixel(image, x: 100, y: 340)), "blue is below")
    }

    // MARK: Too narrow to read

    func testAVeryTallPictureShrunkToFitIsFlaggedTooNarrowToRead() throws {
        let tall = ImageFixtures.png(ImageFixtures.quadrants(width: 1170, height: 20_000))

        let out = try prepare(tall)

        XCTAssertTrue(out.scaledDown)
        XCTAssertLessThan(min(out.pixelWidth, out.pixelHeight), DeviceImageLimits.minReadableShortSidePx)
        XCTAssertTrue((88...96).contains(min(out.pixelWidth, out.pixelHeight)), "about 92: \(out.pixelWidth)")
        XCTAssertTrue(out.isTooNarrowToRead)
    }

    func testAPhoneSizedScreenshotShrunkToFitIsNotFlagged() throws {
        let screenshot = ImageFixtures.png(ImageFixtures.quadrants(width: 1179, height: 2556))

        let out = try prepare(screenshot, source: .appScreen)

        XCTAssertTrue(out.scaledDown, "it was shrunk")
        XCTAssertFalse(out.isTooNarrowToRead, "but its short side is still about 723")
    }

    func testASmallPictureThatWasNotShrunkIsNotFlaggedHoweverSmall() throws {
        let small = ImageFixtures.png(ImageFixtures.quadrants(width: 300, height: 200))

        let out = try prepare(small)

        XCTAssertFalse(out.scaledDown)
        XCTAssertFalse(out.isTooNarrowToRead, "narrow by its own nature, not by shrinking")
    }

    func testTheFlagTurnsOnBelowFourHundredPixelsOfShortSideAndNotAtOrAboveIt() throws {
        XCTAssertEqual(DeviceImageLimits.minReadableShortSidePx, 400)
        // 1568 is the long side the pipeline aims for, so a 4:1 source is shrunk to ~392 x 1568 and a
        // 3.5:1 one to ~448 x 1568.
        let narrow = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: 780, height: 3_136)))
        let wider = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: 900, height: 3_136)))

        XCTAssertLessThan(narrow.pixelWidth, 400)
        XCTAssertTrue(narrow.isTooNarrowToRead)
        XCTAssertGreaterThanOrEqual(wider.pixelWidth, 400)
        XCTAssertFalse(wider.isTooNarrowToRead)
    }

    func testAScreenCaptureOfAVeryTallPageIsFlaggedToo() throws {
        let image = ImageFixtures.quadrants(width: 1170, height: 20_000)

        let out = try DeviceImagePipeline.prepare(image: image, source: .appScreen)

        XCTAssertTrue(out.scaledDown)
        XCTAssertTrue(out.isTooNarrowToRead)
    }

    func testTheFlagIsNotPartOfAPicturesIdentity() throws {
        let a = ImageFixtures.prepared(bytes: 100, fill: 3)
        let b = ImageFixtures.prepared(bytes: 100, fill: 3)

        XCTAssertEqual(a, b, "equality ignores the id")
        XCTAssertNotEqual(a.id, b.id, "each prepared picture has its own id")
    }

    // MARK: Metadata

    private let place: [CFString: Any] = [
        kCGImagePropertyGPSDictionary: [
            kCGImagePropertyGPSLatitude: 41.8781, kCGImagePropertyGPSLatitudeRef: "N",
            kCGImagePropertyGPSLongitude: 87.6298, kCGImagePropertyGPSLongitudeRef: "W",
        ] as [CFString: Any],
        kCGImagePropertyExifDictionary: [
            kCGImagePropertyExifUserComment: "secret-comment-4f9a",
            kCGImagePropertyExifDateTimeOriginal: "2026:12:08 10:00:00",
            kCGImagePropertyExifDateTimeDigitized: "2026:12:08 10:00:00",
        ] as [CFString: Any],
        kCGImagePropertyTIFFDictionary: [
            kCGImagePropertyTIFFMake: "AcmeCameraMake", kCGImagePropertyTIFFModel: "AcmeCameraModel",
            kCGImagePropertyTIFFDateTime: "2026:12:08 10:00:00", kCGImagePropertyTIFFSoftware: "AcmeSoftware",
        ] as [CFString: Any],
    ]

    private func assertNoMetadata(in data: Data, file: StaticString = #filePath, line: UInt = #line) throws {
        let properties = try XCTUnwrap(ImageFixtures.properties(of: data), file: file, line: line)
        XCTAssertNil(properties[kCGImagePropertyGPSDictionary as String], "no GPS", file: file, line: line)
        if let tiff = properties[kCGImagePropertyTIFFDictionary as String] as? [String: Any] {
            for key in [kCGImagePropertyTIFFMake, kCGImagePropertyTIFFModel, kCGImagePropertyTIFFDateTime,
                        kCGImagePropertyTIFFSoftware, kCGImagePropertyTIFFOrientation] {
                XCTAssertNil(tiff[key as String], "no TIFF \(key)", file: file, line: line)
            }
        }
        if let exif = properties[kCGImagePropertyExifDictionary as String] as? [String: Any] {
            for key in [kCGImagePropertyExifUserComment, kCGImagePropertyExifDateTimeOriginal,
                        kCGImagePropertyExifDateTimeDigitized] {
                XCTAssertNil(exif[key as String], "no Exif \(key)", file: file, line: line)
            }
        }
        // The picture is redrawn in sRGB and no ICC profile is written: ImageIO reads the name back
        // from the Exif colour space tag alone. No profile of the source survives.
        let profile = properties[kCGImagePropertyProfileName as String] as? String
        XCTAssertTrue(profile == nil || profile == "sRGB IEC61966-2.1",
                      "no profile but the standard sRGB one: \(String(describing: profile))", file: file, line: line)
        let orientation = properties[kCGImagePropertyOrientation as String] as? Int
        XCTAssertTrue(orientation == nil || orientation == 1, "no orientation survives: \(String(describing: orientation))",
                      file: file, line: line)
        for secret in ["secret-comment-4f9a", "AcmeCameraMake", "AcmeCameraModel", "AcmeSoftware"] {
            XCTAssertNil(data.range(of: Data(secret.utf8)), "\(secret) is in the bytes", file: file, line: line)
        }
    }

    func testAJPEGThatCarriesWhereAndWhenItWasTakenComesOutWithNoneOfIt() throws {
        let image = ImageFixtures.quadrants(width: 800, height: 600)
        var properties = place
        properties[kCGImageDestinationLossyCompressionQuality] = 0.9
        let tagged = try XCTUnwrap(ImageFixtures.encode(image, as: .jpeg, properties: properties))
        let before = try XCTUnwrap(ImageFixtures.properties(of: tagged))
        XCTAssertNotNil(before[kCGImagePropertyGPSDictionary as String], "the premise: the input has a location")

        let out = try prepare(tagged)

        try assertNoMetadata(in: out.data)
    }

    /// A Display P3 bitmap, so the file it is written to carries a colour profile of its own.
    private func profiled(width: Int, height: Int) -> CGImage {
        let p3 = CGColorSpace(name: CGColorSpace.displayP3)!
        let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                                space: p3, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
        ImageFixtures.fill(context, (1, 0, 0), CGRect(x: 0, y: 0, width: width / 2, height: height))
        ImageFixtures.fill(context, (0, 0, 1), CGRect(x: width / 2, y: 0, width: width / 2, height: height))
        return context.makeImage()!
    }

    func testAJPEGWithItsOwnColourProfileAndEveryTagComesOutInStandardSRGBWithNoTags() throws {
        var properties = place
        properties[kCGImageDestinationLossyCompressionQuality] = 0.9
        let tagged = try XCTUnwrap(ImageFixtures.encode(profiled(width: 800, height: 600), as: .jpeg,
                                                        properties: properties))
        let before = try XCTUnwrap(ImageFixtures.properties(of: tagged))
        XCTAssertEqual(before[kCGImagePropertyProfileName as String] as? String, "Display P3",
                       "the premise: the input carries its own profile")
        XCTAssertNotNil(before[kCGImagePropertyGPSDictionary as String], "the premise: the input has a location")

        let out = try prepare(tagged)

        try assertNoMetadata(in: out.data)
        XCTAssertNotEqual(try XCTUnwrap(ImageFixtures.properties(of: out.data))[kCGImagePropertyProfileName as String]
                            as? String, "Display P3", "the source's profile does not survive")
        // Only what describes the pixels may remain: at most a minimal {Exif} (colour space, pixel
        // dimensions) and a {JFIF} block; assertNoMetadata has checked none of the identifying tags.
        let after = try XCTUnwrap(ImageFixtures.properties(of: out.data))
        XCTAssertNil(after[kCGImagePropertyIPTCDictionary as String])
    }

    func testAHEICThatCarriesWhereAndWhenItWasTakenComesOutWithNoneOfIt() throws {
        let image = ImageFixtures.quadrants(width: 800, height: 600)
        guard let tagged = ImageFixtures.encode(image, as: .heic, properties: place) else {
            throw XCTSkip("this machine cannot write HEIC")
        }
        let before = try XCTUnwrap(ImageFixtures.properties(of: tagged))
        guard before[kCGImagePropertyGPSDictionary as String] != nil else {
            throw XCTSkip("this machine's HEIC writer drops the location, so there is nothing to strip")
        }

        let out = try prepare(tagged)

        XCTAssertEqual(out.mediaType, "image/jpeg")
        try assertNoMetadata(in: out.data)
    }

    // MARK: Transparency

    func testATransparentPictureIsFlattenedOntoWhite() throws {
        let clear = ImageFixtures.png(ImageFixtures.transparentWithRedSquare(width: 300, height: 300))

        let out = try prepare(clear)

        let image = try XCTUnwrap(ImageFixtures.decode(out.data))
        XCTAssertTrue([CGImageAlphaInfo.none, .noneSkipFirst, .noneSkipLast].contains(image.alphaInfo),
                      "no alpha channel: \(image.alphaInfo.rawValue)")
        for (x, y) in [(2, 2), (297, 2), (2, 297), (297, 297)] {
            XCTAssertTrue(ImageFixtures.isWhite(ImageFixtures.pixel(image, x: x, y: y)), "the corner at \(x),\(y) is white, not black")
        }
        XCTAssertTrue(ImageFixtures.isRed(ImageFixtures.pixel(image, x: 150, y: 150)), "what was opaque is kept")
    }

    // MARK: The CGImage way in

    func testAPictureAlreadyDecodedComesOutTheSameShape() throws {
        let image = ImageFixtures.quadrants(width: 1179, height: 2556)
        let fromBytes = try prepare(ImageFixtures.png(image))

        let fromImage = try DeviceImagePipeline.prepare(image: image, source: .appScreen)

        XCTAssertEqual(fromImage.pixelHeight, 1568)
        XCTAssertEqual(fromImage.pixelWidth, fromBytes.pixelWidth)
        XCTAssertEqual(fromImage.mediaType, "image/jpeg")
        XCTAssertEqual(fromImage.source, .appScreen)
        XCTAssertEqual(Array(fromImage.data.prefix(2)), [0xFF, 0xD8])
        try assertNoMetadata(in: fromImage.data)
    }

    func testAnAlreadyDecodedSmallTransparentPictureIsNotUpscaledAndIsOpaque() throws {
        let image = ImageFixtures.transparentWithRedSquare(width: 120, height: 80)

        let out = try DeviceImagePipeline.prepare(image: image, source: .pasted)

        XCTAssertEqual(out.pixelWidth, 120)
        XCTAssertEqual(out.pixelHeight, 80)
        let decoded = try XCTUnwrap(ImageFixtures.decode(out.data))
        XCTAssertTrue(ImageFixtures.isWhite(ImageFixtures.pixel(decoded, x: 1, y: 1)))
    }

    func testAnAlreadyDecodedPictureHeldToTheByteLimitIsTooLargeWhenItCannotFit() {
        let image = ImageFixtures.noise(width: 1600, height: 1600)

        XCTAssertThrowsError(try DeviceImagePipeline.prepare(image: image, source: .photo,
                                                             limits: DeviceImageLimits(maxImageBytes: 20_000))) {
            XCTAssertEqual($0 as? PrepareError, .tooLarge)
        }
    }

    // MARK: What comes back

    func testTheSizeAndTheDigestAreOfTheBytesThatGo() throws {
        let out = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: 900, height: 700)), source: .pasted)

        XCTAssertEqual(out.byteCount, out.data.count)
        XCTAssertEqual(out.sha256, ImageFixtures.sha256(out.data), "base64url of SHA-256, no padding")
        XCTAssertFalse(out.sha256.contains("="))
        XCTAssertFalse(out.sha256.contains("+"))
        XCTAssertFalse(out.sha256.contains("/"))
        XCTAssertEqual(out.sha256.count, 43)
        XCTAssertEqual(out.source, .pasted)
    }

    func testTwoDifferentPicturesHaveDifferentDigests() throws {
        let one = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: 300, height: 300)))
        let other = try prepare(ImageFixtures.png(ImageFixtures.leftRedRightBlue(width: 300, height: 300)))

        XCTAssertNotEqual(one.sha256, other.sha256)
    }

    // MARK: Thumbnail

    func testTheThumbnailOfABigPictureIs168OnItsLongestSide() throws {
        let out = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: 1179, height: 2556)))

        XCTAssertEqual(max(out.thumbnail.width, out.thumbnail.height), 168)
        XCTAssertEqual(out.thumbnail.height, 168, "the long side is the height here")
        XCTAssertLessThan(out.thumbnail.width, 168)

        let wide = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: 2000, height: 1000)))
        XCTAssertEqual(wide.thumbnail.width, 168)
        XCTAssertTrue((83...85).contains(wide.thumbnail.height), "\(wide.thumbnail.height)")
    }

    func testTheThumbnailOfATinyPictureIsNotUpscaled() throws {
        let out = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: 100, height: 50)))

        XCTAssertEqual(out.thumbnail.width, 100)
        XCTAssertEqual(out.thumbnail.height, 50)
    }

    func testTheThumbnailIsNeverLargerThan168ForAnyShape() throws {
        for (width, height) in [(168, 168), (169, 10), (4000, 3000), (300, 3000)] {
            let out = try prepare(ImageFixtures.png(ImageFixtures.quadrants(width: width, height: height)))
            XCTAssertLessThanOrEqual(max(out.thumbnail.width, out.thumbnail.height), 168, "\(width)x\(height)")
        }
    }

    // MARK: The host's limits

    func testTheKitsOwnLimitsAreTheDaemonsAndAGateOfNothingIsTheKitsOwn() {
        XCTAssertEqual(DeviceImageLimits.targetEdgePx, 1568)
        let defaults = DeviceImageLimits()
        XCTAssertEqual(defaults.maxImages, 3)
        XCTAssertEqual(defaults.maxImageBytes, 1_048_576)
        XCTAssertEqual(defaults.maxTotalBytes, 1_572_864)
        XCTAssertEqual(defaults.maxEdgePx, 2048)
        XCTAssertEqual(DeviceImageLimits(gate: nil), defaults)
    }

    func testAGateThatTakesMoreThanTheKitDoesNotRaiseTheKitsLimits() {
        let gate = ImageLimitsWire(maxImages: 9, maxImageBytes: 9_000_000, maxTotalBytes: 20_000_000, maxEdgePx: 8192)

        XCTAssertEqual(DeviceImageLimits(gate: gate), DeviceImageLimits())
    }

    func testAGateThatTakesLessLowersEachLimitItNames() {
        let gate = ImageLimitsWire(maxImages: 2, maxImageBytes: 500_000, maxTotalBytes: 800_000, maxEdgePx: 1024)

        let limits = DeviceImageLimits(gate: gate)

        XCTAssertEqual(limits.maxImages, 2)
        XCTAssertEqual(limits.maxImageBytes, 500_000)
        XCTAssertEqual(limits.maxTotalBytes, 800_000)
        XCTAssertEqual(limits.maxEdgePx, 1024)
    }

    func testEachLimitOfAMixedGateIsTheSmallerOfTheTwo() {
        let gate = ImageLimitsWire(maxImages: 1, maxImageBytes: 5_000_000, maxTotalBytes: 100_000, maxEdgePx: 4096)

        let limits = DeviceImageLimits(gate: gate)

        XCTAssertEqual(limits.maxImages, 1, "the gate's")
        XCTAssertEqual(limits.maxImageBytes, 1_048_576, "the Kit's")
        XCTAssertEqual(limits.maxTotalBytes, 100_000, "the gate's")
        XCTAssertEqual(limits.maxEdgePx, 2048, "the Kit's")
    }
}

// MARK: - The tray

final class ImageTrayTests: XCTestCase {

    private func picture(_ bytes: Int, _ fill: UInt8 = 1, source: ImageSource = .photo) -> PreparedImage {
        ImageFixtures.prepared(bytes: bytes, fill: fill, source: source)
    }

    func testANewTrayIsEmptyAndHoldsTheLimitsItWasGiven() {
        let tray = ImageTray()

        XCTAssertTrue(tray.isEmpty)
        XCTAssertEqual(tray.images, [])
        XCTAssertEqual(tray.totalBytes, 0)
        XCTAssertEqual(tray.limits, DeviceImageLimits())
        XCTAssertEqual(ImageTray(limits: DeviceImageLimits(maxImages: 1)).limits.maxImages, 1)
    }

    func testPicturesAreHeldInTheOrderTheyWereAddedWithTheirTotalSize() {
        var tray = ImageTray()

        XCTAssertNil(tray.add(picture(100_000, 1)))
        XCTAssertNil(tray.add(picture(200_000, 2)))
        XCTAssertNil(tray.add(picture(300_000, 3)))

        XCTAssertEqual(tray.images.map(\.byteCount), [100_000, 200_000, 300_000])
        XCTAssertEqual(tray.totalBytes, 600_000)
        XCTAssertFalse(tray.isEmpty)
    }

    func testAFourthPictureIsRefusedAsTooManyAndNotKept() {
        var tray = ImageTray()
        for fill in 1...3 { XCTAssertNil(tray.add(picture(1_000, UInt8(fill)))) }

        XCTAssertEqual(tray.add(picture(1_000, 4)), .tooMany)

        XCTAssertEqual(tray.images.count, 3)
        XCTAssertEqual(tray.totalBytes, 3_000)
    }

    func testTooManyIsSaidBeforeTooLargeTogether() {
        var tray = ImageTray()
        for fill in 1...3 { XCTAssertNil(tray.add(picture(400_000, UInt8(fill)))) }

        XCTAssertEqual(tray.add(picture(1_000_000, 4)), .tooMany, "a fourth that is also too big is a fourth")
    }

    func testAPictureThatTakesTheSetOverTheTotalIsRefusedAndNotKept() {
        var tray = ImageTray()
        XCTAssertNil(tray.add(picture(1_000_000, 1)))

        XCTAssertEqual(tray.add(picture(600_000, 2)), .tooLargeTogether)

        XCTAssertEqual(tray.images.map(\.byteCount), [1_000_000])
        XCTAssertEqual(tray.totalBytes, 1_000_000)
    }

    func testASetExactlyAtTheTotalIsAccepted() {
        var tray = ImageTray()
        XCTAssertNil(tray.add(picture(1_000_000, 1)))

        XCTAssertNil(tray.add(picture(1_572_864 - 1_000_000, 2)))

        XCTAssertEqual(tray.totalBytes, 1_572_864)
        XCTAssertEqual(tray.add(picture(1, 3)), .tooLargeTogether, "and not a byte more")
    }

    func testARefusedPictureCanBeAddedLaterOnceThereIsRoom() {
        var tray = ImageTray()
        XCTAssertNil(tray.add(picture(1_000_000, 1)))
        let big = picture(600_000, 2)
        XCTAssertEqual(tray.add(big), .tooLargeTogether)

        tray.remove(at: 0)

        XCTAssertNil(tray.add(big))
        XCTAssertEqual(tray.images.map(\.byteCount), [600_000])
    }

    func testRemovingAPictureTakesThatOneOutAndItsSizeWithIt() {
        var tray = ImageTray()
        _ = tray.add(picture(100_000, 1))
        _ = tray.add(picture(200_000, 2))
        _ = tray.add(picture(300_000, 3))

        tray.remove(at: 1)

        XCTAssertEqual(tray.images.map(\.byteCount), [100_000, 300_000])
        XCTAssertEqual(tray.totalBytes, 400_000)
    }

    func testClearingEmptiesTheTrayAndItTakesPicturesAgain() {
        var tray = ImageTray()
        for fill in 1...3 { _ = tray.add(picture(1_000, UInt8(fill))) }

        tray.clear()

        XCTAssertTrue(tray.isEmpty)
        XCTAssertEqual(tray.totalBytes, 0)
        XCTAssertNil(tray.add(picture(1_000, 9)))
    }

    func testATrayHoldsOnlyWhatTheHostsLimitsAllow() {
        var tray = ImageTray(limits: DeviceImageLimits(gate: ImageLimitsWire(
            maxImages: 2, maxImageBytes: 1_048_576, maxTotalBytes: 500_000, maxEdgePx: 2048)))

        XCTAssertNil(tray.add(picture(200_000, 1)))
        XCTAssertEqual(tray.add(picture(400_000, 2)), .tooLargeTogether)
        XCTAssertNil(tray.add(picture(100_000, 3)))
        XCTAssertEqual(tray.add(picture(1, 4)), .tooMany)
    }

    // MARK: Fits the limits

    private func sized(_ bytes: Int, width: Int, height: Int, _ fill: UInt8 = 1) -> PreparedImage {
        PreparedImage(data: Data(repeating: fill, count: bytes), mediaType: "image/jpeg", source: .photo,
                      pixelWidth: width, pixelHeight: height, thumbnail: ImageFixtures.pixelImage())
    }

    func testAnEmptyTrayFitsAnyLimits() {
        XCTAssertTrue(ImageTray().fitsLimits)
        XCTAssertTrue(ImageTray(limits: DeviceImageLimits(maxImages: 0, maxImageBytes: 0, maxTotalBytes: 0,
                                                          maxEdgePx: 0)).fitsLimits)
    }

    func testATrayThatWasFilledWithinItsLimitsFits() {
        var tray = ImageTray()
        XCTAssertNil(tray.add(sized(500_000, width: 1568, height: 700, 1)))
        XCTAssertNil(tray.add(sized(500_000, width: 700, height: 2048, 2)))

        XCTAssertTrue(tray.fitsLimits)
    }

    func testATrayNoLongerFitsWhenTheCountLimitDropsBelowWhatWaits() {
        var tray = ImageTray()
        _ = tray.add(picture(1_000, 1)); _ = tray.add(picture(1_000, 2))

        tray.limits = DeviceImageLimits(maxImages: 1)

        XCTAssertFalse(tray.fitsLimits)
        tray.remove(at: 0)
        XCTAssertTrue(tray.fitsLimits)
    }

    func testATrayNoLongerFitsWhenOnePictureIsOverTheNewPerPictureLimit() {
        var tray = ImageTray()
        _ = tray.add(picture(900_000, 1))

        tray.limits = DeviceImageLimits(maxImageBytes: 899_999)
        XCTAssertFalse(tray.fitsLimits)

        tray.limits = DeviceImageLimits(maxImageBytes: 900_000)
        XCTAssertTrue(tray.fitsLimits, "exactly at the limit fits")
    }

    func testATrayNoLongerFitsWhenTheTotalLimitDropsBelowWhatWaits() {
        var tray = ImageTray()
        _ = tray.add(picture(400_000, 1)); _ = tray.add(picture(400_000, 2))

        tray.limits = DeviceImageLimits(maxTotalBytes: 799_999)
        XCTAssertFalse(tray.fitsLimits)

        tray.limits = DeviceImageLimits(maxTotalBytes: 800_000)
        XCTAssertTrue(tray.fitsLimits)
    }

    func testATrayNoLongerFitsWhenAPicturesLongestSideIsOverTheNewEdgeLimit() {
        var tray = ImageTray()
        _ = tray.add(sized(1_000, width: 600, height: 1500))

        tray.limits = DeviceImageLimits(maxEdgePx: 1499)
        XCTAssertFalse(tray.fitsLimits, "the height counts as much as the width")

        tray.limits = DeviceImageLimits(maxEdgePx: 1500)
        XCTAssertTrue(tray.fitsLimits)
    }
}
