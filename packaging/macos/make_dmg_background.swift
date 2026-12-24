#!/usr/bin/env swift
// Generates the 660x400 (and optional 2x) DMG background image used by make_dmg.sh.
//
// Usage:
//   swift packaging/macos/make_dmg_background.swift [OUTPUT.png] [WIDTH] [HEIGHT]
//
// Only AppKit from the system SDK is used, so there are no third-party
// dependencies. The rendered PNG/TIFF files are committed next to this source
// so the DMG build does not need to run Swift at packaging time.
//
// Icon centers expected by DS_Store: Peekaboo.app at (165, 195), Applications
// at (495, 195) in 660x400 points (measured from the top).

import AppKit

let args = CommandLine.arguments
let outputPath = args.count > 1 ? args[1] : "packaging/macos/dmg-background.png"
let width = args.count > 2 ? (Int(args[2]) ?? 660) : 660
let height = args.count > 3 ? (Int(args[3]) ?? 400) : 400
let scale = CGFloat(width) / 660.0

func color(_ hex: UInt32, alpha: CGFloat = 1.0) -> NSColor {
    let r = CGFloat((hex >> 16) & 0xff) / 255.0
    let g = CGFloat((hex >> 8) & 0xff) / 255.0
    let b = CGFloat(hex & 0xff) / 255.0
    return NSColor(deviceRed: r, green: g, blue: b, alpha: alpha)
}

guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil,
    pixelsWide: width,
    pixelsHigh: height,
    bitsPerSample: 8,
    samplesPerPixel: 4,
    hasAlpha: true,
    isPlanar: false,
    colorSpaceName: .deviceRGB,
    bytesPerRow: 0,
    bitsPerPixel: 0
) else {
    fputs("failed to allocate bitmap\n", stderr)
    exit(1)
}

NSGraphicsContext.saveGraphicsState()
guard let context = NSGraphicsContext(bitmapImageRep: rep) else {
    fputs("failed to create graphics context\n", stderr)
    exit(1)
}
NSGraphicsContext.current = context
let cg = context.cgContext
cg.setShouldAntialias(true)

// Soft vertical gradient background.
let bounds = NSRect(x: 0, y: 0, width: width, height: height)
NSGradient(
    starting: color(0xFAFBFD),
    ending: color(0xE7EDF5)
)?.draw(in: bounds, angle: -90)

// Subtle hairline border inset from the window edge.
let borderRect = NSRect(
    x: 8 * scale,
    y: 8 * scale,
    width: CGFloat(width) - 16 * scale,
    height: CGFloat(height) - 16 * scale
)
let borderPath = NSBezierPath(roundedRect: borderRect, xRadius: 14 * scale, yRadius: 14 * scale)
borderPath.lineWidth = 1 * scale
color(0xD9E0EA).setStroke()
borderPath.stroke()

// Title block near the top.
let title = "Peekaboo"
let titleAttributes: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 22 * scale, weight: .semibold),
    .foregroundColor: color(0x1F2937),
]
let titleText = NSAttributedString(string: title, attributes: titleAttributes)
let titleSize = titleText.size()
titleText.draw(at: NSPoint(
    x: (CGFloat(width) - titleSize.width) / 2.0,
    y: CGFloat(height) - 46 * scale - titleSize.height
))

let subtitle = "秒看 · 拖到 Applications 即可安装"
let subtitleAttributes: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 12 * scale, weight: .regular),
    .foregroundColor: color(0x7B8494),
]
let subtitleText = NSAttributedString(string: subtitle, attributes: subtitleAttributes)
let subtitleSize = subtitleText.size()
subtitleText.draw(at: NSPoint(
    x: (CGFloat(width) - subtitleSize.width) / 2.0,
    y: CGFloat(height) - 76 * scale - subtitleSize.height
))

// Arrow between the app icon (left, x=165) and Applications (right, x=495).
// Finder icon y positions are measured from the top, so convert to AppKit's
// bottom-left origin for the arrow centre line.
let iconCenterY = CGFloat(195) * scale
let arrowY = CGFloat(height) - iconCenterY
let arrowStart = 272 * scale
let arrowEnd = 388 * scale
let arrowColor = color(0x8FA0B6)
arrowColor.setStroke()
let shaft = NSBezierPath()
shaft.move(to: NSPoint(x: arrowStart, y: arrowY))
shaft.line(to: NSPoint(x: arrowEnd, y: arrowY))
shaft.lineWidth = 4 * scale
shaft.lineCapStyle = .round
shaft.stroke()

let head = NSBezierPath()
head.move(to: NSPoint(x: arrowEnd - 14 * scale, y: arrowY + 10 * scale))
head.line(to: NSPoint(x: arrowEnd, y: arrowY))
head.line(to: NSPoint(x: arrowEnd - 14 * scale, y: arrowY - 10 * scale))
head.lineWidth = 4 * scale
head.lineCapStyle = .round
head.lineJoinStyle = .round
head.stroke()

NSGraphicsContext.restoreGraphicsState()

guard let png = rep.representation(using: .png, properties: [:]) else {
    fputs("failed to encode PNG\n", stderr)
    exit(1)
}
let url = URL(fileURLWithPath: outputPath)
try FileManager.default.createDirectory(
    at: url.deletingLastPathComponent(),
    withIntermediateDirectories: true
)
try png.write(to: url)
print("wrote \(outputPath) (\(width)x\(height), \(png.count) bytes)")
