import CoreGraphics
import CoreVideo
import Foundation
import Vision

private let maximumDimension = 2_048

/// The caller provides `4 * width * height` upright RGBA bytes and at least
/// `width * height` writable mask bytes. Vision analyzes the RGB channels.
/// Returns zero if Vision cannot separate one foreground instance.
@_cdecl("kageha_product_cutout_mask")
public func productCutoutMask(
    _ input: UnsafePointer<UInt8>?, _ width: Int, _ height: Int,
    _ output: UnsafeMutablePointer<UInt8>?, _ capacity: Int
) -> Int {
    guard let input, let output,
          (1...maximumDimension).contains(width), (1...maximumDimension).contains(height),
          width * height <= capacity else {
        return 0
    }
    if #available(macOS 14.0, *) {
        return autoreleasepool {
            guard let mask = foregroundMask(input, width, height),
                  copyMask(mask, width, height, output) else {
                return 0
            }
            return width * height
        }
    }
    return 0
}

@available(macOS 14.0, *)
private func foregroundMask(_ input: UnsafePointer<UInt8>, _ width: Int, _ height: Int) -> CVPixelBuffer? {
    let stride = width * 4
    let bytes = Data(bytes: input, count: stride * height)
    let format = CGBitmapInfo.byteOrder32Big.union(CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue))
    guard let provider = CGDataProvider(data: bytes as CFData),
          let image = CGImage(
            width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: stride,
            space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: format, provider: provider,
            decode: nil, shouldInterpolate: false, intent: .defaultIntent
          ) else {
        return nil
    }

    let request = VNGenerateForegroundInstanceMaskRequest()
    let handler = VNImageRequestHandler(cgImage: image, orientation: .up)
    do {
        try handler.perform([request])
        guard let results = request.results, results.count == 1,
              let result = results.first, result.allInstances.count == 1 else {
            return nil
        }
        return try result.generateScaledMaskForImage(forInstances: result.allInstances, from: handler)
    } catch {
        return nil
    }
}

private func alphaByte(_ value: Float) -> UInt8 {
    guard value.isFinite else { return 0 }
    return UInt8((max(0, min(1, value)) * 255).rounded())
}

private func copyMask(
    _ mask: CVPixelBuffer, _ width: Int, _ height: Int, _ output: UnsafeMutablePointer<UInt8>
) -> Bool {
    guard !CVPixelBufferIsPlanar(mask),
          CVPixelBufferGetWidth(mask) == width, CVPixelBufferGetHeight(mask) == height else {
        return false
    }
    let format = CVPixelBufferGetPixelFormatType(mask)
    let sampleSize: Int
    switch format {
    case kCVPixelFormatType_OneComponent8: sampleSize = MemoryLayout<UInt8>.stride
    case kCVPixelFormatType_OneComponent16Half: sampleSize = MemoryLayout<Float16>.stride
    case kCVPixelFormatType_OneComponent32Float: sampleSize = MemoryLayout<Float>.stride
    default: return false
    }
    let stride = CVPixelBufferGetBytesPerRow(mask)
    guard stride >= width * sampleSize, stride % sampleSize == 0, stride <= Int.max / height,
          CVPixelBufferLockBaseAddress(mask, .readOnly) == kCVReturnSuccess else {
        return false
    }
    defer { CVPixelBufferUnlockBaseAddress(mask, .readOnly) }
    guard let base = CVPixelBufferGetBaseAddress(mask) else { return false }

    for y in 0..<height {
        let source = base.advanced(by: y * stride)
        let destination = output.advanced(by: y * width)
        if format == kCVPixelFormatType_OneComponent8 {
            destination.update(from: source.assumingMemoryBound(to: UInt8.self), count: width)
        } else if format == kCVPixelFormatType_OneComponent16Half {
            let samples = source.assumingMemoryBound(to: Float16.self)
            for x in 0..<width { destination[x] = alphaByte(Float(samples[x])) }
        } else {
            let samples = source.assumingMemoryBound(to: Float.self)
            for x in 0..<width { destination[x] = alphaByte(samples[x]) }
        }
    }
    return true
}
