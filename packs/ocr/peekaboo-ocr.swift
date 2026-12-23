// Local OCR sidecar for Peekaboo (macOS 13+, Apple Vision framework).
//
// This executable is an optional sidecar: it is never linked into peekaboo-core,
// peekaboo-gui or peekaboo-mcp, needs no model download and works fully offline.
//
// Two invocation modes share the same recognition engine:
//   * `peekaboo-ocr <IMAGE>` — prints one JSON object (MCP `ocr` tool protocol).
//   * `peekaboo-ocr` (no args) — reads one JSON object per line on stdin and writes
//     one JSON object per line on stdout (`peekaboo-packs` line-JSON protocol):
//       {"op":"ping"}                 -> {"ok":true,"schema_version":1}
//       {"op":"ocr","path":"..."}     -> {"schema_version":1,"text":...,"blocks":[...]}
//     Also accepts {"path":"..."} without "op". Errors are returned as
//     {"schema_version":1,"error":"..."} so the supervisor stays alive.

import Foundation
import ImageIO
import Vision

private struct Block: Encodable {
    let text: String
    let confidence: Double
    let bbox: [Int] // [x, y, width, height] in source pixels, top-left origin
}

private struct Recognition: Encodable {
    let schema_version: Int = 1
    let text: String
    let blocks: [Block]
    let languages: [String]
}

private struct ErrorReply: Encodable {
    let schema_version: Int = 1
    let error: String
}

private struct PingReply: Encodable {
    let schema_version: Int = 1
    let ok: Bool = true
}

private enum OCRError: LocalizedError {
    case missingPath
    case cannotOpen(String)
    case cannotDecode(String)
    case vision(String)

    var errorDescription: String? {
        switch self {
        case .missingPath:
            return "missing image path"
        case .cannotOpen(let path):
            return "cannot read image '\(path)'"
        case .cannotDecode(let path):
            return "cannot decode image '\(path)'"
        case .vision(let detail):
            return "Vision OCR failed: \(detail)"
        }
    }
}

private let encoder: JSONEncoder = {
    let enc = JSONEncoder()
    enc.outputFormatting = [.sortedKeys]
    return enc
}()

private func encodeLine(_ value: some Encodable) throws -> String {
    let data = try encoder.encode(value)
    return String(decoding: data, as: UTF8.self)
}

private func languages() -> [String] {
    let raw = ProcessInfo.processInfo.environment["PEEKABOO_OCR_LANGUAGES"]?
        .split(separator: ",")
        .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        .filter { !$0.isEmpty } ?? []
    return raw.isEmpty ? ["zh-Hans", "en-US"] : raw
}

private func recognize(path: String) throws -> Recognition {
    guard !path.isEmpty else { throw OCRError.missingPath }
    let url = URL(fileURLWithPath: path)
    guard let source = CGImageSourceCreateWithURL(url as CFURL, nil) else {
        throw OCRError.cannotOpen(path)
    }
    let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
    let orientation = (properties?[kCGImagePropertyOrientation] as? NSNumber)
        .flatMap { CGImagePropertyOrientation(rawValue: $0.uint32Value) } ?? .up
    guard let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
        throw OCRError.cannotDecode(path)
    }
    let width = cgImage.width
    let height = cgImage.height
    let langs = languages()

    let handler = VNImageRequestHandler(cgImage: cgImage, orientation: orientation, options: [:])
    // Vision's E5RT runtime can fail once during cold start on macOS; retry once.
    var observations: [VNRecognizedTextObservation] = []
    var lastError: Error?
    for attempt in 0..<2 {
        let request = VNRecognizeTextRequest()
        request.recognitionLevel = .accurate
        request.usesLanguageCorrection = true
        request.recognitionLanguages = langs
        do {
            try handler.perform([request])
            observations = request.results ?? []
            lastError = nil
            break
        } catch {
            lastError = error
            if attempt == 0 {
                Thread.sleep(forTimeInterval: 0.2)
            }
        }
    }
    if let lastError {
        throw OCRError.vision("\(lastError)")
    }
    var blocks: [Block] = []
    blocks.reserveCapacity(observations.count)
    for observation in observations {
        guard let candidate = observation.topCandidates(1).first else { continue }
        let box = observation.boundingBox
        let x = Int((box.minX * Double(width)).rounded())
        let y = Int(((1.0 - box.maxY) * Double(height)).rounded())
        let w = Int((box.width * Double(width)).rounded())
        let h = Int((box.height * Double(height)).rounded())
        blocks.append(Block(
            text: candidate.string,
            confidence: Double(candidate.confidence),
            bbox: [x, y, w, h]
        ))
    }
    // Reading order: top-to-bottom, then left-to-right (top-left origin).
    blocks.sort { a, b in
        if a.bbox[1] != b.bbox[1] { return a.bbox[1] < b.bbox[1] }
        return a.bbox[0] < b.bbox[0]
    }
    return Recognition(
        text: blocks.map(\.text).joined(separator: "\n"),
        blocks: blocks,
        languages: langs
    )
}

private func writeLine(_ line: String) {
    FileHandle.standardOutput.write(Data((line + "\n").utf8))
}

private func runLineJSON() {
    while let line = readLine(strippingNewline: true) {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { continue }
        let reply: String
        do {
            guard let data = trimmed.data(using: .utf8),
                  let object = try JSONSerialization.jsonObject(with: data) as? [String: Any]
            else {
                throw OCRError.vision("request must be a JSON object")
            }
            let op = object["op"] as? String ?? "ocr"
            if op == "ping" {
                reply = try encodeLine(PingReply())
            } else if op == "ocr" || op == "recognize" {
                guard let path = object["path"] as? String else { throw OCRError.missingPath }
                reply = try encodeLine(recognize(path: path))
            } else {
                throw OCRError.vision("unsupported op '\(op)'")
            }
        } catch let err as OCRError {
            reply = (try? encodeLine(ErrorReply(error: err.localizedDescription)))
                ?? "{\"schema_version\":1,\"error\":\"ocr failed\"}"
        } catch {
            reply = (try? encodeLine(ErrorReply(error: "\(error)")))
                ?? "{\"schema_version\":1,\"error\":\"ocr failed\"}"
        }
        writeLine(reply)
    }
}

let args = Array(CommandLine.arguments.dropFirst())
switch args.count {
case 0:
    runLineJSON()
case 1:
    do {
        writeLine(try encodeLine(recognize(path: args[0])))
    } catch {
        FileHandle.standardError.write(Data("peekaboo-ocr: \(error.localizedDescription)\n".utf8))
        exit(1)
    }
default:
    FileHandle.standardError.write(Data("usage: peekaboo-ocr [IMAGE_PATH]\n".utf8))
    exit(2)
}
