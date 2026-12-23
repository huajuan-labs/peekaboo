import Foundation
import CoreGraphics
import AppKit

// Usage: measure_window_visible <binary> <args...>
// Launches binary, polls CGWindowList for an on-screen layer-0 window owned by
// the child pid, prints ms from launch to first visible frame, then kills child.

let args = CommandLine.arguments
guard args.count >= 2 else {
    fputs("usage: measure_window_visible <binary> [args...]\n", stderr)
    exit(2)
}
let binary = args[1]
let childArgs = Array(args.dropFirst(2))

let proc = Process()
proc.executableURL = URL(fileURLWithPath: binary)
proc.arguments = childArgs
proc.standardOutput = FileHandle.nullDevice
proc.standardError = FileHandle.nullDevice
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
var elapsedMs: Double = -1
while DispatchTime.now().uptimeNanoseconds < deadline {
    if let area = visibleArea(pid: pid), area > 10_000 {
        elapsedMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e6
        resultArea = area
        break
    }
    if !proc.isRunning { break }
    usleep(2_000) // 2 ms poll
}

kill(pid, SIGKILL)
proc.waitUntilExit()
if let area = resultArea {
    print(String(format: "{\"ms\": %.1f, \"area\": %.0f}", elapsedMs, area))
} else {
    print("{\"ms\": null, \"area\": 0}")
    exit(3)
}