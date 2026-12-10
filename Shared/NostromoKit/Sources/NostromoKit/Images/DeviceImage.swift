// NostromoKit — DeviceImage.swift
//
// The pictures a device may send with a message (phone-send-screen, part 2): what a picture is
// once it is ready to go, the pipeline that makes it from whatever the operator chose, and the
// tray that holds up to three of them until Send.
//
// Pure: ImageIO, CoreGraphics and CryptoKit only (no UIKit, no conditionals), so it runs on the Mac
// under `swift test` and compiles for every platform the Kit does. Nothing here touches the disk,
// the pasteboard or a log: a picture exists in memory only.
//
// What the pipeline guarantees of its output: a JPEG, longest side at most 1568 px (never
// upscaled), upright (EXIF orientation applied), opaque (drawn onto white), and with none of the
// source's metadata: the picture is redrawn into a fresh bitmap and the encoder is given nothing but
// a quality. What ImageIO still writes of its own is a minimal `{Exif}` (the colour space tag,
// sRGB, and the pixel dimensions), a `{JFIF}` block and a 56-byte Photoshop block holding an EMPTY
// IPTC record and its digest. There is no ICC profile: the picture is redrawn in sRGB and the Exif
// colour space tag alone says so (which is why ImageIO reads the name "sRGB IEC61966-2.1" back),
// and the source's own profile does not survive. There is no GPS, camera make or model, date,
// orientation tag or comment (`DeviceImagePipelineTests` reads the output back).

import Foundation
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers

/// Where a picture came from, as the wire and the daemon's activity line say it.
public enum ImageSource: String, Equatable, Sendable {
    case appScreen = "app_screen"
    case photo
    case pasted
}

/// `session_device_gate.images`: what the focus's host takes.
public struct ImageLimitsWire: Equatable, Sendable {
    public let maxImages: Int
    public let maxImageBytes: Int
    public let maxTotalBytes: Int
    public let maxEdgePx: Int

    public init(maxImages: Int, maxImageBytes: Int, maxTotalBytes: Int, maxEdgePx: Int) {
        self.maxImages = maxImages
        self.maxImageBytes = maxImageBytes
        self.maxTotalBytes = maxTotalBytes
        self.maxEdgePx = maxEdgePx
    }
}

/// How many pictures, how big, and how long a side. The Kit's own numbers are the daemon's.
public struct DeviceImageLimits: Equatable, Sendable {
    public var maxImages: Int
    public var maxImageBytes: Int
    public var maxTotalBytes: Int
    public var maxEdgePx: Int

    /// The longest side the pipeline aims for.
    public static let targetEdgePx = 1568
    /// The longest side of the tray's preview.
    public static let thumbnailEdgePx = 168
    /// A picture shrunk so far that its SHORT side is under this is marked "Too narrow to read after
    /// shrinking". Why 400: an iPhone draws 12-pt caption text 36 px tall on a 1,170-px-wide screen;
    /// at 400 px wide that text is about 12 px, the smallest the model reads reliably. A very tall
    /// screenshot (1,170 x 20,000) shrinks to 92 x 1,568, where every line is a smear.
    public static let minReadableShortSidePx = 400

    public init(maxImages: Int = 3, maxImageBytes: Int = 1_048_576, maxTotalBytes: Int = 1_572_864,
                maxEdgePx: Int = 2048) {
        self.maxImages = maxImages
        self.maxImageBytes = maxImageBytes
        self.maxTotalBytes = maxTotalBytes
        self.maxEdgePx = maxEdgePx
    }

    /// The smaller of the gate's numbers and the Kit's own; with no gate, the Kit's own.
    public init(gate: ImageLimitsWire?) {
        let base = DeviceImageLimits()
        guard let gate else { self = base; return }
        self.init(maxImages: min(base.maxImages, gate.maxImages),
                  maxImageBytes: min(base.maxImageBytes, gate.maxImageBytes),
                  maxTotalBytes: min(base.maxTotalBytes, gate.maxTotalBytes),
                  maxEdgePx: min(base.maxEdgePx, gate.maxEdgePx))
    }
}

/// A picture ready to be signed and sent, with the preview the tray draws.
public struct PreparedImage: Equatable {
    /// This picture, as one thing in the tray: two pictures with the same bytes are still two.
    /// Not part of `==`.
    public let id: UUID
    /// The JPEG bytes.
    public let data: Data
    public let mediaType: String
    public let pixelWidth: Int
    public let pixelHeight: Int
    public let byteCount: Int
    /// `base64url(SHA-256(data))`, no padding: what the signature covers.
    public let sha256: String
    public let source: ImageSource
    /// Longest side `DeviceImageLimits.thumbnailEdgePx` (or less for a tiny picture).
    public let thumbnail: CGImage
    /// The pipeline made it smaller than the picture it was given.
    public let scaledDown: Bool
    /// The hosts whose content the screen showed when this picture was captured (`.appScreen` only; empty
    /// for a photo or a pasted picture, whose content the app does not know). Names only. Memory only:
    /// it goes with the picture and is never persisted or logged. `SourceHostLine` reads it.
    public private(set) var shownHosts: Set<ShownHost> = []

    /// Shrunk so far that it cannot be read (`DeviceImageLimits.minReadableShortSidePx`). He may
    /// still send it; the tray says so.
    public var isTooNarrowToRead: Bool {
        scaledDown && min(pixelWidth, pixelHeight) < DeviceImageLimits.minReadableShortSidePx
    }

    init(data: Data, mediaType: String, source: ImageSource, pixelWidth: Int, pixelHeight: Int,
         thumbnail: CGImage, scaledDown: Bool = false) {
        self.id = UUID()
        self.scaledDown = scaledDown
        self.data = data
        self.mediaType = mediaType
        self.pixelWidth = pixelWidth
        self.pixelHeight = pixelHeight
        self.byteCount = data.count
        self.sha256 = ActProof.bodyHash(data)
        self.source = source
        self.thumbnail = thumbnail
    }

    /// This picture, saying which hosts' content its screen showed.
    public func withShownHosts(_ hosts: Set<ShownHost>) -> PreparedImage {
        var copy = self
        copy.shownHosts = hosts
        return copy
    }

    public static func == (a: PreparedImage, b: PreparedImage) -> Bool {
        a.sha256 == b.sha256 && a.source == b.source && a.byteCount == b.byteCount && a.shownHosts == b.shownHosts
    }
}

public enum PrepareError: Error, Equatable {
    /// Not a picture ImageIO can read.
    case unreadable
    /// Still over the per-picture cap after every step down.
    case tooLarge
}

public enum DeviceImagePipeline {
    static let qualities: [Double] = [0.8, 0.7, 0.6, 0.5]
    static let fallbackEdgePx = 1280

    /// A picture's bytes (PNG, JPEG, HEIC, anything ImageIO reads; the first frame only).
    public static func prepare(data: Data, source: ImageSource,
                               limits: DeviceImageLimits = DeviceImageLimits()) throws -> PreparedImage {
        guard let reader = CGImageSourceCreateWithData(data as CFData, nil),
              CGImageSourceGetCount(reader) > 0,
              let properties = CGImageSourceCopyPropertiesAtIndex(reader, 0, nil) as? [CFString: Any],
              let width = (properties[kCGImagePropertyPixelWidth] as? NSNumber)?.intValue,
              let height = (properties[kCGImagePropertyPixelHeight] as? NSNumber)?.intValue,
              width > 0, height > 0 else { throw PrepareError.unreadable }
        // Never upscale: the cap is the target, the limit and the picture's own longest side. (ImageIO
        // does not enlarge a thumbnail past the image anyway; the own-side term says so explicitly.)
        let edge = min(DeviceImageLimits.targetEdgePx, limits.maxEdgePx, max(width, height))
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: edge,
            kCGImageSourceShouldCache: false,
        ]
        guard let scaled = CGImageSourceCreateThumbnailAtIndex(reader, 0, options as CFDictionary) else {
            throw PrepareError.unreadable
        }
        return try finish(scaled, source: source, limits: limits, originalLongest: max(width, height))
    }

    /// A picture already in memory (a capture of the app's own window).
    public static func prepare(image: CGImage, source: ImageSource,
                               limits: DeviceImageLimits = DeviceImageLimits()) throws -> PreparedImage {
        guard image.width > 0, image.height > 0 else { throw PrepareError.unreadable }
        let edge = min(DeviceImageLimits.targetEdgePx, limits.maxEdgePx)
        guard let flat = flatten(image, longestSide: edge) else { throw PrepareError.unreadable }
        return try finish(flat, source: source, limits: limits, originalLongest: max(image.width, image.height))
    }

    // MARK: - Private

    /// Draws `image` onto white at no more than `longestSide`, then encodes it, stepping down.
    private static func finish(_ image: CGImage, source: ImageSource, limits: DeviceImageLimits,
                               originalLongest: Int) throws -> PreparedImage {
        guard let opaque = flatten(image, longestSide: max(image.width, image.height)) else {
            throw PrepareError.unreadable
        }
        var best: (CGImage, Data)?
        for quality in qualities {
            guard let jpeg = encode(opaque, quality: quality) else { throw PrepareError.unreadable }
            if jpeg.count <= limits.maxImageBytes { best = (opaque, jpeg); break }
        }
        if best == nil, max(opaque.width, opaque.height) > fallbackEdgePx,
           let smaller = flatten(opaque, longestSide: fallbackEdgePx),
           let jpeg = encode(smaller, quality: qualities[0]), jpeg.count <= limits.maxImageBytes {
            best = (smaller, jpeg)
        }
        guard let (picture, jpeg) = best else { throw PrepareError.tooLarge }
        guard let thumbnail = flatten(picture, longestSide: DeviceImageLimits.thumbnailEdgePx) else {
            throw PrepareError.unreadable
        }
        return PreparedImage(data: jpeg, mediaType: "image/jpeg", source: source,
                             pixelWidth: picture.width, pixelHeight: picture.height, thumbnail: thumbnail,
                             scaledDown: max(picture.width, picture.height) < originalLongest)
    }

    /// `image` on an opaque white sRGB canvas, scaled down (never up) so its longest side is at most `longestSide`.
    private static func flatten(_ image: CGImage, longestSide: Int) -> CGImage? {
        let longest = max(image.width, image.height)
        let scale = longest > longestSide ? Double(longestSide) / Double(longest) : 1
        let width = max(1, Int((Double(image.width) * scale).rounded()))
        let height = max(1, Int((Double(image.height) * scale).rounded()))
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                      bytesPerRow: 0, space: space,
                                      bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
        let rect = CGRect(x: 0, y: 0, width: width, height: height)
        context.setFillColor(CGColor(red: 1, green: 1, blue: 1, alpha: 1))
        context.fill(rect)
        context.interpolationQuality = .high
        context.draw(image, in: rect)
        return context.makeImage()
    }

    /// JPEG with the quality and nothing else: no metadata dictionary is passed, so none is written.
    private static func encode(_ image: CGImage, quality: Double) -> Data? {
        let out = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(out, UTType.jpeg.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(destination, image,
                                   [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
        guard CGImageDestinationFinalize(destination) else { return nil }
        return out as Data
    }
}

/// Why a picture was not put in the tray.
public enum TrayRefusal: Equatable {
    case tooMany
    case tooLargeTogether
}

/// The pictures waiting for Send in one chat. A value; memory only; never persisted.
public struct ImageTray: Equatable {
    public var limits: DeviceImageLimits
    public private(set) var images: [PreparedImage] = []

    public init(limits: DeviceImageLimits = DeviceImageLimits()) {
        self.limits = limits
    }

    public var totalBytes: Int { images.reduce(0) { $0 + $1.byteCount } }
    public var isEmpty: Bool { images.isEmpty }

    /// Whether what waits still fits the limits (a gate may lower them after pictures were added).
    public var fitsLimits: Bool {
        images.count <= limits.maxImages && totalBytes <= limits.maxTotalBytes
            && images.allSatisfy {
                $0.byteCount <= limits.maxImageBytes && max($0.pixelWidth, $0.pixelHeight) <= limits.maxEdgePx
            }
    }

    @discardableResult
    public mutating func add(_ image: PreparedImage) -> TrayRefusal? {
        if images.count >= limits.maxImages { return .tooMany }
        if totalBytes + image.byteCount > limits.maxTotalBytes { return .tooLargeTogether }
        images.append(image)
        return nil
    }

    public mutating func remove(at index: Int) {
        guard images.indices.contains(index) else { return }
        images.remove(at: index)
    }

    /// Removes these pictures (by identity), wherever they are; any other picture stays.
    public mutating func remove(ids: Set<UUID>) {
        images.removeAll { ids.contains($0.id) }
    }

    public mutating func clear() { images = [] }
}
