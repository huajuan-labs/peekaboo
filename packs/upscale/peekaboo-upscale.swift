// Local on-demand enhancement sidecar (M4-02): denoise, upscale or deblur.
// Speaks one line-JSON request on stdin and line-JSON progress/result on stdout.
// Uses Core Image on the CPU (gpu: false) and writes a new PNG only; the source
// image is opened read-only and never modified. No network access or telemetry.

import CoreImage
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
    emit(["schema_version": 1, "event": "error", "error": message])
    exit(1)
}

func fileBytes(_ path: String) -> Int64 {
    let attrs = try? FileManager.default.attributesOfItem(atPath: path)
    return (attrs?[.size] as? NSNumber)?.int64Value ?? 0
}

guard let line = readLine(), !line.isEmpty else { fail("empty request") }
guard let data = line.data(using: .utf8),
      let request = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
else { fail("invalid request JSON") }
guard (request["schema_version"] as? NSNumber)?.intValue == 1 else { fail("unsupported schema_version") }
guard request["op"] as? String == "enhance" else { fail("unsupported op") }
guard let mode = request["mode"] as? String, ["denoise", "upscale", "deblur"].contains(mode)
else { fail("mode must be denoise, upscale or deblur") }
guard let sourcePath = request["image"] as? String,
      let outputPath = request["output"] as? String
else { fail("image and output must be strings") }
guard URL(fileURLWithPath: sourcePath).standardizedFileURL != URL(fileURLWithPath: outputPath).standardizedFileURL
else { fail("output must never be the source image") }
guard (outputPath as NSString).pathExtension.lowercased() == "png"
else { fail("output must be a .png file") }
guard !FileManager.default.fileExists(atPath: outputPath)
else { fail("output already exists; refusing to overwrite") }

let scale = (request["scale"] as? NSNumber)?.intValue ?? 1
if mode == "upscale" && !(1...4).contains(scale) { fail("upscale factor must be 1..=4") }

let started = Date()
emit(["schema_version": 1, "event": "progress", "progress": 15, "stage": "load"])
let sourceURL = URL(fileURLWithPath: sourcePath)
guard let imageSource = CGImageSourceCreateWithURL(sourceURL as CFURL, nil),
      let cgImage = CGImageSourceCreateImageAtIndex(imageSource, 0, nil)
else { fail("cannot decode source image") }

let inputImage = CIImage(cgImage: cgImage)
let filterName: String
switch mode {
case "denoise": filterName = "CINoiseReduction"
case "upscale": filterName = "CILanczosScaleTransform"
default: filterName = "CISharpenLuminance"
}
guard let filter = CIFilter(name: filterName) else { fail("Core Image filter '\(filterName)' unavailable") }
filter.setValue(inputImage, forKey: kCIInputImageKey)
switch mode {
case "denoise":
    filter.setValue(0.02, forKey: "inputNoiseLevel")
    filter.setValue(0.4, forKey: "inputSharpness")
case "upscale":
    filter.setValue(Double(scale), forKey: kCIInputScaleKey)
    filter.setValue(1.0, forKey: kCIInputAspectRatioKey)
default:
    filter.setValue(0.6, forKey: "inputSharpness")
}
guard let filtered = filter.outputImage else { fail("Core Image filter returned no output") }

emit(["schema_version": 1, "event": "progress", "progress": 60, "stage": mode])
// Always CPU-rendered so footprint and behaviour are predictable on CI and desktops.
let context = CIContext(options: [.useSoftwareRenderer: true])
guard let rendered = context.createCGImage(filtered, from: filtered.extent)
else { fail("cannot render enhanced image") }

let outputURL = URL(fileURLWithPath: outputPath)
guard let destination = CGImageDestinationCreateWithURL(
    outputURL as CFURL,
    UTType.png.identifier as CFString,
    1,
    nil
) else { fail("cannot create output PNG") }
CGImageDestinationAddImage(destination, rendered, nil)
guard CGImageDestinationFinalize(destination) else { fail("cannot write output PNG") }

let wallMs = Int(Date().timeIntervalSince(started) * 1000)
emit(["schema_version": 1, "event": "progress", "progress": 95, "stage": "verify"])
emit([
    "schema_version": 1,
    "event": "result",
    "output": outputPath,
    "wall_ms": wallMs,
    "gpu": false,
    "input_bytes": fileBytes(sourcePath),
    "output_bytes": fileBytes(outputPath),
])
