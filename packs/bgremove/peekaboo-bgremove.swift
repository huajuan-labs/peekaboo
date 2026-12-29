// Local on-demand background removal sidecar (M4-03).
// Speaks one line-JSON request on stdin and line-JSON progress/result on stdout.
// Uses Apple Vision person segmentation on the CPU (usesCPUOnly = true, gpu: false)
// and writes a new PNG only; the source image is opened read-only and never
// modified. No network access, no downloaded weights and no telemetry.

import CoreGraphics
import CoreVideo
import Foundation
import ImageIO
import UniformTypeIdentifiers
import Vision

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

@available(macOS 11.0, *)
func personMask(_ image: CGImage) -> CVPixelBuffer? {
    let request = VNGeneratePersonSegmentationRequest()
    request.qualityLevel = .balanced
    request.outputPixelFormat = kCVPixelFormatType_OneComponent8
    request.usesCPUOnly = true
    let handler = VNImageRequestHandler(cgImage: image, options: [:])
    do {
        try handler.perform([request])
    } catch {
        fputs("person segmentation failed: \(error)\n", stderr)
        return nil
    }
    return request.results?.first?.pixelBuffer
}

guard let line = readLine(), !line.isEmpty else { fail("empty request") }
guard let data = line.data(using: .utf8),
      let request = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
else { fail("invalid request JSON") }
guard (request["schema_version"] as? NSNumber)?.intValue == 1 else { fail("unsupported schema_version") }
guard request["op"] as? String == "remove_bg" else { fail("unsupported op") }
guard let background = request["background"] as? String,
      ["transparent", "white", "black"].contains(background)
else { fail("background must be transparent, white or black") }
guard let sourcePath = request["image"] as? String,
      let outputPath = request["output"] as? String
else { fail("image and output must be strings") }
guard URL(fileURLWithPath: sourcePath).standardizedFileURL != URL(fileURLWithPath: outputPath).standardizedFileURL
else { fail("output must never be the source image") }
guard (outputPath as NSString).pathExtension.lowercased() == "png"
else { fail("output must be a .png file") }
guard !FileManager.default.fileExists(atPath: outputPath)
else { fail("output already exists; refusing to overwrite") }

let started = Date()
emit(["schema_version": 1, "event": "progress", "progress": 15, "stage": "load"])
let sourceURL = URL(fileURLWithPath: sourcePath)
guard let imageSource = CGImageSourceCreateWithURL(sourceURL as CFURL, nil),
      let cgImage = CGImageSourceCreateImageAtIndex(imageSource, 0, nil)
else { fail("cannot decode source image") }

let width = cgImage.width
let height = cgImage.height
guard width > 0, height > 0 else { fail("source image has empty dimensions") }

emit(["schema_version": 1, "event": "progress", "progress": 35, "stage": "segment"])
guard #available(macOS 11.0, *) else { fail("Vision person segmentation requires macOS 11 or newer") }
guard let maskBuffer = personMask(cgImage) else { fail("person segmentation returned no mask") }

emit(["schema_version": 1, "event": "progress", "progress": 70, "stage": "composite"])
let colorSpace = CGColorSpaceCreateDeviceRGB()
let bitmapInfo = CGImageAlphaInfo.premultipliedLast.rawValue | CGBitmapInfo.byteOrder32Big.rawValue
let bytesPerRow = width * 4
guard let srcContext = CGContext(
    data: nil,
    width: width,
    height: height,
    bitsPerComponent: 8,
    bytesPerRow: bytesPerRow,
    space: colorSpace,
    bitmapInfo: bitmapInfo
) else { fail("cannot create source bitmap context") }
srcContext.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
guard let srcData = srcContext.data else { fail("source bitmap has no data") }

guard let outContext = CGContext(
    data: nil,
    width: width,
    height: height,
    bitsPerComponent: 8,
    bytesPerRow: bytesPerRow,
    space: colorSpace,
    bitmapInfo: bitmapInfo
) else { fail("cannot create output bitmap context") }
guard let outData = outContext.data else { fail("output bitmap has no data") }

let maskWidth = CVPixelBufferGetWidth(maskBuffer)
let maskHeight = CVPixelBufferGetHeight(maskBuffer)
guard maskWidth > 0, maskHeight > 0 else { fail("segmentation mask has empty dimensions") }
let maskLock = CVPixelBufferLockBaseAddress(maskBuffer, .readOnly)
guard maskLock == kCVReturnSuccess else { fail("cannot lock segmentation mask") }
let maskBase = CVPixelBufferGetBaseAddress(maskBuffer)
let maskStride = CVPixelBufferGetBytesPerRow(maskBuffer)
guard let maskBase else {
    CVPixelBufferUnlockBaseAddress(maskBuffer, .readOnly)
    fail("segmentation mask has no data")
}

let srcPtr = srcData.assumingMemoryBound(to: UInt8.self)
let outPtr = outData.assumingMemoryBound(to: UInt8.self)
let maskPtr = maskBase.assumingMemoryBound(to: UInt8.self)

for y in 0..<height {
    let my = min(maskHeight - 1, y * maskHeight / height)
    for x in 0..<width {
        let mx = min(maskWidth - 1, x * maskWidth / width)
        let alpha = Int(maskPtr[my * maskStride + mx])
        let srcIndex = (y * bytesPerRow) + (x * 4)
        let sr = Int(srcPtr[srcIndex])
        let sg = Int(srcPtr[srcIndex + 1])
        let sb = Int(srcPtr[srcIndex + 2])
        let sa = Int(srcPtr[srcIndex + 3])
        // Source bitmap is premultiplied; scale its premultiplied RGB by the mask.
        let pr = (sr * alpha) / 255
        let pg = (sg * alpha) / 255
        let pb = (sb * alpha) / 255
        if background == "transparent" {
            // Keep foreground alpha proportional to the source alpha as well.
            let pa = (sa * alpha) / 255
            outPtr[srcIndex] = UInt8(min(255, pr))
            outPtr[srcIndex + 1] = UInt8(min(255, pg))
            outPtr[srcIndex + 2] = UInt8(min(255, pb))
            outPtr[srcIndex + 3] = UInt8(pa)
        } else {
            let br = background == "white" ? 255 : 0
            let inverse = 255 - alpha
            outPtr[srcIndex] = UInt8(min(255, pr + (br * inverse) / 255))
            outPtr[srcIndex + 1] = UInt8(min(255, pg + (br * inverse) / 255))
            outPtr[srcIndex + 2] = UInt8(min(255, pb + (br * inverse) / 255))
            outPtr[srcIndex + 3] = 255
        }
    }
}
CVPixelBufferUnlockBaseAddress(maskBuffer, .readOnly)

guard let cutout = outContext.makeImage() else { fail("cannot build cutout image") }
let outputURL = URL(fileURLWithPath: outputPath)
guard let destination = CGImageDestinationCreateWithURL(
    outputURL as CFURL,
    UTType.png.identifier as CFString,
    1,
    nil
) else { fail("cannot create output PNG") }
CGImageDestinationAddImage(destination, cutout, nil)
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
