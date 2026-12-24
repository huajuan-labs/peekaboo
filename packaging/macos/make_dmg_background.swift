#!/usr/bin/env swift
// Generates the flat 660x400 DMG background image used by make_dmg.sh.
//
// Usage:
//   swift packaging/macos/make_dmg_background.swift [OUTPUT.png] [WIDTH] [HEIGHT]
//
// Only AppKit from the system SDK is used, so there are no third-party
// dependencies. The rendered PNG is committed next to this source so the DMG
// build does not need to run Swift at packaging time.

import AppKit

let args = CommandLine.arguments
let outputPath = args.count > 1 ? args[1] : "packaging/macos/dmg-background.png"
let width = args.count > 2 ? (Int(args[2]) ?? 660) : 660
let height = args.count > 3 ? (Int(args[3]) ?? 400) : 400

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

// Flat background.
color(0xF6F7F9).setFill()
NSRect(x: 0, y: 0, width: width, height: height).fill()

// Subtle hairline border.
let borderRect = NSRect(x: 8, y: 8, width: width - 16, height: height - 16)
let borderPath = NSBezierPath(roundedRect: borderRect, xRadius: 14, yRadius: 14)
borderPath.lineWidth = 1
color(0xE2E5EA).setStroke()
borderPath.stroke()

// Arrow between the app icon (left, x=165) and Applications (right, x=495).
// Finder icon y positions are measured from the top, so convert to AppKit's
// bottom-left origin for the arrow centre line.
let iconCenterY = CGFloat(195)
let arrowY = CGFloat(height) - iconCenterY
let arrowStart = CGFloat(270)
let arrowEnd = CGFloat(390)
let arrowColor = color(0xA8B0BC)
arrowColor.setStroke()
let shaft = NSBezierPath()
shaft.move(to: NSPoint(x: arrowStart, y: arrowY))
shaft.line(to: NSPoint(x: arrowEnd, y: arrowY))
shaft.lineWidth = 4
shaft.lineCapStyle = .round
shaft.stroke()

let head = NSBezierPath()
head.move(to: NSPoint(x: arrowEnd - 14, y: arrowY + 10))
head.line(to: NSPoint(x: arrowEnd, y: arrowY))
head.line(to: NSPoint(x: arrowEnd - 14, y: arrowY - 10))
head.lineWidth = 4
head.lineCapStyle = .round
head.lineJoinStyle = .round
head.stroke()

// Caption near the bottom of the window.
let caption = "Drag Peekaboo to Applications to install"
let attributes: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 15, weight: .medium),
    .foregroundColor: color(0x6B7280),
]
let text = NSAttributedString(string: caption, attributes: attributes)
let textSize = text.size()
let textOrigin = NSPoint(
    x: (CGFloat(width) - textSize.width) / 2.0,
    y: 44
)
text.draw(at: textOrigin)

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
