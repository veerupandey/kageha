import Foundation
import Vision

@_cdecl("kageha_classify_recall_image")
public func classifyRecallImage(
    _ input: UnsafePointer<UInt8>?, _ size: Int,
    _ output: UnsafeMutablePointer<UInt8>?, _ capacity: Int
) -> Int {
    guard let input, let output, size > 0, size <= 2 * 1024 * 1024, capacity > 0 else { return 0 }
    let request = VNClassifyImageRequest()
    do {
        try VNImageRequestHandler(data: Data(bytes: input, count: size)).perform([request])
        let observations = request.results ?? []
        let labels = observations.filter { $0.confidence >= 0.075 }.prefix(12).map { $0.identifier }
        let bytes = Array(labels.joined(separator: "\n").utf8)
        guard bytes.count <= capacity else { return 0 }
        for (index, byte) in bytes.enumerated() { output[index] = byte }
        return bytes.count
    } catch {
        return 0
    }
}
