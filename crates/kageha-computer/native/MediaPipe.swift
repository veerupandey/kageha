import AppKit
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

struct EncodedH264Sample {
  let seq: UInt64
  let keyframe: Bool
  let width: Int
  let height: Int
  let timestampMs: Double
  let sampleBase64: String
  let avccBase64: String?
  let codecString: String
}

/// Hardware VideoToolbox H.264 encoder producing AVCC samples + ISO-BMFF `avcC`
/// configuration descriptions compatible directly with browser WebCodecs `VideoDecoder`.
final class H264StreamEncoder {
  private let lock = NSLock()
  private var session: VTCompressionSession?
  private var width = 0
  private var height = 0
  private var fps = 30
  private var seq: UInt64 = 0
  private var lastAvccBase64: String?
  private var ring: [EncodedH264Sample] = []
  private var ptsCounter: Int64 = 0
  private let maxRing = 32

  func configure(width: Int, height: Int, fps: Int) -> Bool {
    // H.264 encoder requires even positive dimensions.
    let evenW = max(64, width & ~1)
    let evenH = max(64, height & ~1)
    let boundedFps = max(1, min(60, fps))

    lock.lock()
    if self.session != nil && self.width == evenW && self.height == evenH && self.fps == boundedFps {
      lock.unlock()
      return true
    }
    if let old = self.session {
      VTCompressionSessionInvalidate(old)
      self.session = nil
    }
    self.width = evenW
    self.height = evenH
    self.fps = boundedFps
    self.ring.removeAll()
    self.lastAvccBase64 = nil
    self.ptsCounter = 0

    var created: VTCompressionSession?
    let selfPtr = Unmanaged.passUnretained(self).toOpaque()
    let status = VTCompressionSessionCreate(
      allocator: kCFAllocatorDefault,
      width: Int32(evenW),
      height: Int32(evenH),
      codecType: kCMVideoCodecType_H264,
      encoderSpecification: nil,
      imageBufferAttributes: nil,
      compressedDataAllocator: nil,
      outputCallback: vtOutputCallback,
      refcon: selfPtr,
      compressionSessionOut: &created
    )
    guard status == noErr, let vt = created else {
      lock.unlock()
      return false
    }
    VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
    VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
    VTSessionSetProperty(
      vt, key: kVTCompressionPropertyKey_ProfileLevel,
      value: kVTProfileLevel_H264_Baseline_AutoLevel)
    VTSessionSetProperty(
      vt, key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
      value: NSNumber(value: max(15, boundedFps * 2)))
    let bitrate = max(800_000, min(12_000_000, evenW * evenH * 3))
    VTSessionSetProperty(
      vt, key: kVTCompressionPropertyKey_AverageBitRate,
      value: NSNumber(value: bitrate))
    VTCompressionSessionPrepareToEncodeFrames(vt)
    self.session = vt
    lock.unlock()
    return true
  }

  func stop() {
    lock.lock()
    let current = session
    session = nil
    lock.unlock()
    if let current {
      VTCompressionSessionCompleteFrames(current, untilPresentationTimeStamp: .invalid)
      VTCompressionSessionInvalidate(current)
    }
    lock.lock()
    ring.removeAll()
    lastAvccBase64 = nil
    lock.unlock()
  }

  func encode(sampleBuffer: CMSampleBuffer, redactions: [CGRect], windowRect: CGRect) {
    guard let rawPixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
    let w = CVPixelBufferGetWidth(rawPixelBuffer)
    let h = CVPixelBufferGetHeight(rawPixelBuffer)
    lock.lock()
    let currentFps = fps
    lock.unlock()
    guard configure(width: w, height: h, fps: currentFps) else { return }

    let bufferToEncode: CVPixelBuffer
    if redactions.isEmpty {
      bufferToEncode = rawPixelBuffer
    } else if let masked = makeRedactedPixelBuffer(from: rawPixelBuffer, windowRect: windowRect, redactions: redactions) {
      bufferToEncode = masked
    } else {
      return
    }

    lock.lock()
    guard let vt = session else {
      lock.unlock()
      return
    }
    ptsCounter += 1
    let pts = CMTime(value: ptsCounter, timescale: CMTimeScale(max(1, fps)))
    let dur = CMTime(value: 1, timescale: CMTimeScale(max(1, fps)))
    let forceKey = ptsCounter == 1 || seq == 0
    lock.unlock()

    var frameProps: CFDictionary?
    if forceKey {
      frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
    }
    VTCompressionSessionEncodeFrame(
      vt,
      imageBuffer: bufferToEncode,
      presentationTimeStamp: pts,
      duration: dur,
      frameProperties: frameProps,
      sourceFrameRefcon: nil,
      infoFlagsOut: nil
    )
  }

  fileprivate func handleEncodedSample(_ sampleBuffer: CMSampleBuffer) {
    guard CMSampleBufferIsValid(sampleBuffer),
      let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer)
    else { return }

    var isKeyframe = true
    if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]],
      let first = attachments.first,
      let notSync = first[kCMSampleAttachmentKey_NotSync] as? Bool
    {
      isKeyframe = !notSync
    }

    var totalLen = 0
    var dataPtr: UnsafeMutablePointer<Int8>?
    guard CMBlockBufferGetDataPointer(
      dataBuffer, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &dataPtr
    ) == noErr, let ptr = dataPtr, totalLen > 0 else { return }

    let sampleData = Data(bytes: ptr, count: totalLen)
    let avccInfo = isKeyframe ? buildAvccDescription(from: sampleBuffer) : nil

    lock.lock()
    seq &+= 1
    let currentSeq = seq
    if let avccInfo {
      lastAvccBase64 = avccInfo.base64
    }
    let resolvedAvcc = isKeyframe ? (avccInfo?.base64 ?? lastAvccBase64) : nil
    let entry = EncodedH264Sample(
      seq: currentSeq,
      keyframe: isKeyframe,
      width: width,
      height: height,
      timestampMs: Date().timeIntervalSince1970 * 1000.0,
      sampleBase64: sampleData.base64EncodedString(),
      avccBase64: resolvedAvcc,
      codecString: avccInfo?.codec ?? "avc1.42E01F"
    )
    ring.append(entry)
    if ring.count > maxRing {
      ring.removeFirst(ring.count - maxRing)
    }
    lock.unlock()
  }

  func drainFrames(afterSeq: UInt64) -> ([EncodedH264Sample], UInt64) {
    lock.lock()
    defer { lock.unlock() }
    let items = ring.filter { $0.seq > afterSeq }
    return (items, seq)
  }
}

private let vtOutputCallback: VTCompressionOutputCallback = {
  refcon, _, status, _, sampleBuffer in
  guard status == noErr, let refcon, let sampleBuffer else { return }
  let encoder = Unmanaged<H264StreamEncoder>.fromOpaque(refcon).takeUnretainedValue()
  encoder.handleEncodedSample(sampleBuffer)
}

private func buildAvccDescription(from sampleBuffer: CMSampleBuffer) -> (base64: String, codec: String)? {
  guard let desc = CMSampleBufferGetFormatDescription(sampleBuffer) else { return nil }
  var paramCount = 0
  var nalUnitHeaderLen: Int32 = 4
  guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
    desc, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
    parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: &nalUnitHeaderLen
  ) == noErr, paramCount >= 2 else { return nil }

  var spsPtr: UnsafePointer<UInt8>?
  var spsSize = 0
  var ppsPtr: UnsafePointer<UInt8>?
  var ppsSize = 0
  guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
    desc, parameterSetIndex: 0, parameterSetPointerOut: &spsPtr, parameterSetSizeOut: &spsSize,
    parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
  ) == noErr,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
      desc, parameterSetIndex: 1, parameterSetPointerOut: &ppsPtr, parameterSetSizeOut: &ppsSize,
      parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
    ) == noErr,
    let sps = spsPtr, spsSize >= 4, let pps = ppsPtr, ppsSize >= 1
  else { return nil }

  var avcc = Data()
  avcc.append(0x01) // configurationVersion
  avcc.append(sps[1]) // AVCProfileIndication
  avcc.append(sps[2]) // profile_compatibility
  avcc.append(sps[3]) // AVCLevelIndication
  avcc.append(0xFC | UInt8(max(0, min(3, Int(nalUnitHeaderLen) - 1)))) // lengthSizeMinusOne
  avcc.append(0xE1) // numOfSequenceParameterSets = 1
  avcc.append(UInt8((spsSize >> 8) & 0xFF))
  avcc.append(UInt8(spsSize & 0xFF))
  avcc.append(sps, count: spsSize)
  avcc.append(0x01) // numOfPictureParameterSets = 1
  avcc.append(UInt8((ppsSize >> 8) & 0xFF))
  avcc.append(UInt8(ppsSize & 0xFF))
  avcc.append(pps, count: ppsSize)

  let codec = String(format: "avc1.%02X%02X%02X", sps[1], sps[2], sps[3])
  return (avcc.base64EncodedString(), codec)
}

private func makeRedactedPixelBuffer(
  from pixelBuffer: CVPixelBuffer,
  windowRect: CGRect,
  redactions: [CGRect]
) -> CVPixelBuffer? {
  let w = CVPixelBufferGetWidth(pixelBuffer)
  let h = CVPixelBufferGetHeight(pixelBuffer)
  let bpr = CVPixelBufferGetBytesPerRow(pixelBuffer)
  CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
  defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
  guard let src = CVPixelBufferGetBaseAddress(pixelBuffer) else { return nil }
  let raw = Data(bytes: src, count: bpr * h)
  guard let provider = CGDataProvider(data: raw as CFData),
    let rawImage = CGImage(
      width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: bpr,
      space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGBitmapInfo(
        rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue),
      provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent
    )
  else { return nil }

  guard let redacted = redactCGImageIfNeeded(rawImage, windowRect: windowRect, redactions: redactions) else { return nil }
  var outBuffer: CVPixelBuffer?
  let attrs = [
    kCVPixelBufferCGImageCompatibilityKey: kCFBooleanTrue!,
    kCVPixelBufferCGBitmapContextCompatibilityKey: kCFBooleanTrue!,
  ] as CFDictionary
  guard CVPixelBufferCreate(
    kCFAllocatorDefault, w, h, kCVPixelFormatType_32BGRA, attrs, &outBuffer
  ) == kCVReturnSuccess, let dst = outBuffer else { return nil }

  CVPixelBufferLockBaseAddress(dst, [])
  defer { CVPixelBufferUnlockBaseAddress(dst, []) }
  if let dstBase = CVPixelBufferGetBaseAddress(dst),
    let ctx = CGContext(
      data: dstBase, width: w, height: h, bitsPerComponent: 8,
      bytesPerRow: CVPixelBufferGetBytesPerRow(dst), space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
    )
  {
    ctx.draw(redacted, in: CGRect(x: 0, y: 0, width: w, height: h))
  }
  return dst
}

func openMacPermissionPane(_ kind: String) -> Bool {
  let pane: String
  switch kind {
  case "accessibility":
    pane = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
  case "screen_recording":
    pane = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
  case "input_monitoring":
    pane = "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
  default:
    return false
  }
  guard let url = URL(string: pane) else { return false }
  return NSWorkspace.shared.open(url)
}
