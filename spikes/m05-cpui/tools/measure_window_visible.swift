import Foundation
import CoreGraphics
import AppKit

// Usage: measure_window_visible <binary> <args...>
// Launches binary, polls CGWindowList for an on-screen layer-0 window owned by
// the child pid, prints ms from launch to window visible plus in-app startup
// milestones parsed from the child's stderr (`peekaboo-startup <json>`), then kills child.
//
// Set PEEKABOO_BENCH_WAIT_PIXELS=1 to keep polling after the window becomes visible
// until the child's `peekaboo-startup` report has milestone_complete=true (or the
// 4 s deadline). Without it, behaviour matches the historical tool (stops at window visible).

let args = CommandLine.arguments
guard args.count >= 2 else {
    fputs("usage: measure_window_visible <binary> [args...]\n", stderr)
    exit(2)
}
let binary = args[1]
let childArgs = Array(args.dropFirst(2))
let waitPixels = ProcessInfo.processInfo.environment["PEEKABOO_BENCH_WAIT_PIXELS"] == "1"

final class StderrBuffer {
    private let lock = NSLock()
    private var text = ""

    func append(_ data: Data) {
        guard !data.isEmpty else { return }
        lock.lock()
        text += String(decoding: data, as: UTF8.self)
        lock.unlock()
    }

    func snapshot() -> String {
        lock.lock()
        defer { lock.unlock() }
        return text
    }
}

func parseStartupReport(from text: String) -> [String: Any]? {
    for line in text.split(separator: "\n", omittingEmptySubsequences: true) {
        let prefix = "peekaboo-startup "
        guard line.hasPrefix(prefix) else { continue }
        let payload = Data(line.dropFirst(prefix.count).utf8)
        if let obj = try? JSONSerialization.jsonObject(with: payload) as? [String: Any] {
            return obj
        }
    }
    return nil
}

let stderrBuffer = StderrBuffer()
let stderrPipe = Pipe()

let proc = Process()
proc.executableURL = URL(fileURLWithPath: binary)
proc.arguments = childArgs
proc.standardOutput = FileHandle.nullDevice
proc.standardError = stderrPipe
stderrPipe.fileHandleForReading.readabilityHandler = { handle in
    stderrBuffer.append(handle.availableData)
}

let t0 = DispatchTime.now().uptimeNanoseconds
do {
    try proc.run()
} catch {
    fputs("launch failed: \(error)\n", stderr)
    exit(1)
}
let pid = proc.processIdentifier

func visibleArea(pid: Int32) -> Double? {
    guard let infoList = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
        return nil
    }
    var best = 0.0
    for info in infoList {
        guard let owner = info[kCGWindowOwnerPID as String] as? Int32, owner == pid else { continue }
        let layer = (info[kCGWindowLayer as String] as? Int) ?? 0
        if layer != 0 { continue }
        let alpha = (info[kCGWindowAlpha as String] as? Double) ?? 1.0
        if alpha <= 0.01 { continue }
        guard let boundsDict = info[kCGWindowBounds as String] as? [String: Any],
              let w = boundsDict["Width"] as? Double,
              let h = boundsDict["Height"] as? Double else { continue }
        let area = w * h
        if area > best { best = area }
    }
    return best > 0 ? best : nil
}

let deadline = DispatchTime.now().uptimeNanoseconds + 4_000_000_000
var resultArea: Double? = nil
var elapsedMs: Double? = nil
while DispatchTime.now().uptimeNanoseconds < deadline {
    if elapsedMs == nil, let area = visibleArea(pid: pid), area > 10_000 {
        elapsedMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e6
        resultArea = area
    }
    let complete = parseStartupReport(from: stderrBuffer.snapshot())?["milestone_complete"] as? Bool ?? false
    if elapsedMs != nil && (!waitPixels || complete) {
        break
    }
    if !proc.isRunning { break }
    usleep(2_000) // 2 ms poll
}

stderrPipe.fileHandleForReading.readabilityHandler = nil
if proc.isRunning {
    kill(pid, SIGKILL)
}
proc.waitUntilExit()

var out: [String: Any] = [
    "ms": NSNull(),
    "area": 0,
    "window_created_ms": NSNull(),
    "first_pixel_ms": NSNull(),
    "first_render_ms": NSNull(),
    "first_image_pixel_ms": NSNull(),
    "prepared_ready_ms": NSNull(),
    "milestone_complete": false,
]
if let area = resultArea, let ms = elapsedMs {
    out["ms"] = ms
    out["area"] = area
}
if let report = parseStartupReport(from: stderrBuffer.snapshot()) {
    for key in ["window_created_ms", "first_render_ms", "first_pixel_ms", "first_image_pixel_ms", "prepared_ready_ms", "milestone_complete"] {
        if let value = report[key] {
            out[key] = value
        }
    }
}
if let data = try? JSONSerialization.data(withJSONObject: out, options: [.sortedKeys]),
   let line = String(data: data, encoding: .utf8) {
    print(line)
} else {
    print("{\"ms\":null,\"area\":0}")
}
exit(resultArea != nil ? 0 : 3)
