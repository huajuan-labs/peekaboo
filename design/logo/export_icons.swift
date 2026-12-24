// Exports all Peekaboo icon assets directly from vector master design/logo/peekaboo.svg.
// Run from the repository root on macOS:
//   swift design/logo/export_icons.swift
import AppKit
import Foundation

let root = FileManager.default.currentDirectoryPath
let masterSVG = "\(root)/design/logo/peekaboo.svg"
guard let master = NSImage(contentsOfFile: masterSVG) else {
    fatalError("Cannot load \(masterSVG)")
}

func renderPNG(size: Int) throws -> Data {
    let px = CGFloat(size)
    guard let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: size,
        pixelsHigh: size,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .deviceRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    ) else { fatalError("NSBitmapImageRep alloc failed") }
    rep.size = NSSize(width: px, height: px)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    NSGraphicsContext.current?.imageInterpolation = .high
    master.draw(in: NSRect(x: 0, y: 0, width: px, height: px))
    NSGraphicsContext.restoreGraphicsState()
    guard let data = rep.representation(using: .png, properties: [:]) else {
        fatalError("PNG encode failed for \(size)px")
    }
    return data
}

func writeFile(_ path: String, data: Data) throws {
    try data.write(to: URL(fileURLWithPath: path))
    print("wrote \(path.replacingOccurrences(of: root + "/", with: "")) (\(data.count) bytes)")
}

// 1. Master 1024px PNG and Linux 256px icon (AppImage top-level icon).
try writeFile("\(root)/design/logo/peekaboo.png", data: renderPNG(size: 1024))
try writeFile("\(root)/packaging/linux/peekaboo.png", data: renderPNG(size: 256))

// 2. macOS .icns via iconutil from natively rendered sizes (no 256px upscale).
let tmp = "\(root)/target/icon-export-\(ProcessInfo.processInfo.processIdentifier)"
try FileManager.default.createDirectory(atPath: tmp, withIntermediateDirectories: true)
defer { try? FileManager.default.removeItem(atPath: tmp) }
let iconset = "\(tmp)/Peekaboo.iconset"
try FileManager.default.createDirectory(atPath: iconset, withIntermediateDirectories: true)
let iconsetFiles: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]
for (name, size) in iconsetFiles {
    try writeFile("\(iconset)/\(name)", data: renderPNG(size: size))
}
let task = Process()
task.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
task.arguments = ["-c", "icns", iconset, "-o", "\(root)/packaging/macos/Peekaboo.icns"]
try task.run()
task.waitUntilExit()
guard task.terminationStatus == 0 else { fatalError("iconutil failed") }
print("wrote packaging/macos/Peekaboo.icns")

// 3. Windows multi-resolution .ico (PNG-compressed frames, Vista+ standard).
let icoSizes = [16, 24, 32, 48, 64, 128, 256]
var frames: [Data] = []
for s in icoSizes { frames.append(try renderPNG(size: s)) }
var ico = Data()
func appendU16(_ v: UInt16) {
    var le = v.littleEndian
    withUnsafeBytes(of: &le) { ico.append(contentsOf: $0) }
}
func appendU32(_ v: UInt32) {
    var le = v.littleEndian
    withUnsafeBytes(of: &le) { ico.append(contentsOf: $0) }
}
appendU16(0)
appendU16(1)
appendU16(UInt16(icoSizes.count))
let dataStart = 6 + 16 * icoSizes.count
var offset = dataStart
for (i, frame) in frames.enumerated() {
    let s = icoSizes[i]
    ico.append(UInt8(s == 256 ? 0 : s))
    ico.append(UInt8(s == 256 ? 0 : s))
    ico.append(0)
    ico.append(0)
    appendU16(1)
    appendU16(32)
    appendU32(UInt32(frame.count))
    appendU32(UInt32(offset))
    offset += frame.count
}
for frame in frames { ico.append(frame) }
try writeFile("\(root)/packaging/windows/peekaboo.ico", data: ico)

// 4. GitHub social preview 1280x640 (native AppKit drawing, zero external credits).
let W = 1280, H = 640
guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: W, pixelsHigh: H, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
) else { fatalError("social rep alloc failed") }
rep.size = NSSize(width: W, height: H)
NSGraphicsContext.saveGraphicsState()
let ctx = NSGraphicsContext(bitmapImageRep: rep)!
NSGraphicsContext.current = ctx

NSColor(calibratedRed: 1.0, green: 0.914, blue: 0.722, alpha: 1).setFill()
NSRect(x: 0, y: 0, width: W, height: H).fill()

// Decorative soft circles in background.
NSColor(calibratedRed: 1.0, green: 0.95, blue: 0.84, alpha: 1).setFill()
NSBezierPath(ovalIn: NSRect(x: 980, y: 380, width: 420, height: 420)).fill()
NSBezierPath(ovalIn: NSRect(x: -90, y: -140, width: 360, height: 360)).fill()

// Left mascot (vector master already includes the butter squircle background).
master.draw(in: NSRect(x: 105, y: 135, width: 370, height: 370))

// Right typography.
let cocoa = NSColor(calibratedRed: 0.290, green: 0.204, blue: 0.157, alpha: 1)
let titleAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 104, weight: .heavy),
    .foregroundColor: cocoa,
    .kern: -1.5,
]
"Peekaboo".draw(at: NSPoint(x: 545, y: 330), withAttributes: titleAttrs)

let subAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 34, weight: .semibold),
    .foregroundColor: cocoa,
]
"秒看大图，零广告零弹窗".draw(at: NSPoint(x: 552, y: 272), withAttributes: subAttrs)

let enAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 24, weight: .medium),
    .foregroundColor: NSColor(calibratedRed: 0.42, green: 0.33, blue: 0.26, alpha: 1),
]
"A tiny, fast, agent-native image viewer in Rust.".draw(at: NSPoint(x: 554, y: 222), withAttributes: enAttrs)

// Small cute tags.
let tags = ["Rust", "MCP native", "0 ads"]
var tx: CGFloat = 554
for tag in tags {
    let attrs: [NSAttributedString.Key: Any] = [
        .font: NSFont.systemFont(ofSize: 20, weight: .semibold),
        .foregroundColor: cocoa,
    ]
    let tw = tag.size(withAttributes: attrs).width
    let pill = NSRect(x: tx - 14, y: 152, width: tw + 28, height: 42)
    NSColor(calibratedRed: 1.0, green: 0.984, blue: 0.949, alpha: 1).setFill()
    NSBezierPath(roundedRect: pill, xRadius: 21, yRadius: 21).fill()
    tag.draw(at: NSPoint(x: tx, y: 161), withAttributes: attrs)
    tx += tw + 48
}

NSGraphicsContext.restoreGraphicsState()
guard let socialPNG = rep.representation(using: .png, properties: [:]) else { fatalError("social PNG encode failed") }
try writeFile("\(root)/design/logo/social-preview.png", data: socialPNG)
