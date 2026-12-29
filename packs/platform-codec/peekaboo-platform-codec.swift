// Local platform decoder shim for Peekaboo's optional codec host route (M3-05).
// macOS ImageIO route: HEIC/HEIF, AVIF, JPEG XL, camera RAW and other OS-supported
// formats via the same line-JSON protocol as packs/codec (ping / info / decode).
// Uses CGImageSource only: no network access, no model download, no telemetry.
// Built locally with `bash packs/platform-codec/build.sh`.

import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

func emit(_ object: [String: Any]) {
    if let data = try? JSONSerialization.data(withJSONObject: object, options: []) {
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data([0x0A]))
    }
}

func fail(_ message: String) -> Never {
    emit(["schema_version": 1, "error": message])
    exit(1)
}

func fileBytes(_ path: String) -> Int64 {
    let attrs = try? FileManager.default.attributesOfItem(atPath: path)
    return (attrs?[.size] as? NSNumber)?.int64Value ?? 0
}

let declaredUTIs = Set((CGImageSourceCopyTypeIdentifiers() as? [String] ?? []).map { $0.lowercased() })

let formatUTIs: [(String, [String])] = [
    ("HEIC", ["public.heic", "public.heif"]),
    ("AVIF", ["public.avif"]),
    ("JPEG XL", ["public.jxl", "org.jpeg-xl.image"]),
    ("RAW", ["com.adobe.raw-image", "public.camera-raw-image", "com.adobe.dng", "com.nikon.raw-image", "com.canon.raw-image", "com.sony.raw-image"]),
    ("WebP", ["org.webmproject.webp"]),
    ("GIF", ["com.compuserve.gif"]),
    ("TIFF", ["public.tiff"]),
    ("BMP", ["com.microsoft.bmp"]),
    ("ICO", ["com.microsoft.ico"]),
    ("PSD", ["com.adobe.photoshop-image"]),
    ("SVG", ["public.svg-image"]),
]

// Runtime capability probe: only report formats ImageIO actually declares on this OS.
let decoders = formatUTIs
    .filter { _, utis in utis.contains { declaredUTIs.contains($0.lowercased()) } }
    .map { $0.0 }

func headerDimensions(_ source: CGImageSource) -> (Int, Int, Bool)? {
    guard let props = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [String: Any],
          let width = (props[kCGImagePropertyPixelWidth as String] as? NSNumber)?.intValue,
          let height = (props[kCGImagePropertyPixelHeight as String] as? NSNumber)?.intValue,
          width > 0, height > 0
    else { return nil }
    let orientation = (props[kCGImagePropertyOrientation as String] as? NSNumber)?.intValue ?? 1
    let swapped = (5...8).contains(orientation)
    return (swapped ? height : width, swapped ? width : height, swapped)
}

guard let line = readLine(), !line.isEmpty else { fail("empty request") }
guard let data = line.data(using: .utf8),
      let request = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
else { fail("invalid request JSON") }
if let version = request["schema_version"] {
    guard (version as? NSNumber)?.intValue == 1 else { fail("unsupported schema_version") }
}
guard let op = request["op"] as? String else { fail("missing op") }

switch op {
case "ping":
    emit([
        "schema_version": 1,
        "pong": true,
        "pack": "platform-codec",
        "version": "0.1.0",
        "platform": "macos-imageio",
        "decoders": decoders,
    ])
case "info":
    guard let path = request["path"] as? String else { fail("missing path") }
    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let (width, height, _) = headerDimensions(source)
    else { fail("cannot read image header") }
    emit(["schema_version": 1, "op": "info", "width": width, "height": height])
case "decode":
    guard let path = request["path"] as? String,
          let out = request["out"] as? String
    else { fail("decode requires path and out") }
    guard URL(fileURLWithPath: path).standardizedFileURL != URL(fileURLWithPath: out).standardizedFileURL
    else { fail("out must differ from path (the input is never overwritten)") }
    guard !FileManager.default.fileExists(atPath: out)
    else { fail("out already exists; refusing to overwrite") }
    let maxPixels = (request["max_pixels"] as? NSNumber)?.intValue ?? 50_000_000
    guard maxPixels > 0, maxPixels <= 200_000_000 else { fail("max_pixels must be 1...200000000") }

    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let (width, height, _) = headerDimensions(source)
    else { fail("cannot read image header") }
    if Int64(width) * Int64(height) > Int64(maxPixels) {
        fail("image is \(width)x\(height), above max_pixels \(maxPixels)")
    }
    // Always apply EXIF orientation via the thumbnail transform; no max pixel size
    // keeps the full (bounded) resolution.
    let options: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceShouldCacheImmediately: true,
    ]
    guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
    else { fail("ImageIO cannot decode this image (OS codec may be missing)") }
    let outputURL = URL(fileURLWithPath: out)
    guard let destination = CGImageDestinationCreateWithURL(
        outputURL as CFURL,
        UTType.png.identifier as CFString,
        1,
        nil
    ) else { fail("cannot create output PNG") }
    CGImageDestinationAddImage(destination, image, nil)
    guard CGImageDestinationFinalize(destination) else { fail("cannot write output PNG") }
    emit([
        "schema_version": 1,
        "op": "decode",
        "out": out,
        "width": image.width,
        "height": image.height,
        "png_bytes": fileBytes(out),
    ])
default:
    fail("unknown op '\(op)' (expected ping, info or decode)")
}
