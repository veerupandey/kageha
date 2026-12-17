import AppKit
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

struct EncodedH264Sample {
  let seq: UInt64, keyframe: Bool, width: Int, height: Int, timestampMs: Double
  let sampleBase64: String, avccBase64: String?, codecString: String
}

/// Hardware VideoToolbox H.264 encoder producing AVCC samples + ISO-BMFF `avcC`
/// configuration descriptions compatible directly with browser WebCodecs `VideoDecoder`.
final class H264StreamEncoder {
  private let lock = NSLock(), maxRing = 32
  private var session: VTCompressionSession?, width = 0, height = 0, fps = 30
  private var seq: UInt64 = 0, lastAvccBase64: String?, ring: [EncodedH264Sample] = [], ptsCounter: Int64 = 0

  func configure(width: Int, height: Int, fps: Int) -> Bool {
    // H.264 encoder requires even positive dimensions.
    let evenW = max(64, width & ~1), evenH = max(64, height & ~1), boundedFps = max(1, min(60, fps))
    return lock.withLock {
      if self.session != nil && self.width == evenW && self.height == evenH && self.fps == boundedFps { return true }
      if let old = self.session { VTCompressionSessionInvalidate(old); self.session = nil }
      self.width = evenW; self.height = evenH; self.fps = boundedFps
      self.ring.removeAll(); self.lastAvccBase64 = nil; self.ptsCounter = 0
      var created: VTCompressionSession?
      let status = VTCompressionSessionCreate(
        allocator: kCFAllocatorDefault, width: Int32(evenW), height: Int32(evenH), codecType: kCMVideoCodecType_H264,
        encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil,
        outputCallback: vtOutputCallback, refcon: Unmanaged.passUnretained(self).toOpaque(), compressionSessionOut: &created)
      guard status == noErr, let vt = created else { return false }
      let bitrate = max(800_000, min(12_000_000, evenW * evenH * 3))
      let props: [(CFString, CFTypeRef)] = [
        (kVTCompressionPropertyKey_RealTime, kCFBooleanTrue),
        (kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse),
        (kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Baseline_AutoLevel),
        (kVTCompressionPropertyKey_MaxKeyFrameInterval, NSNumber(value: max(15, boundedFps * 2))),
        (kVTCompressionPropertyKey_AverageBitRate, NSNumber(value: bitrate)),
      ]
      for (k, v) in props { VTSessionSetProperty(vt, key: k, value: v) }
      VTCompressionSessionPrepareToEncodeFrames(vt)
      self.session = vt
      return true
    }
  }

  func stop() {
    let current = lock.withLock { let s = session; session = nil; return s }
    if let current {
      VTCompressionSessionCompleteFrames(current, untilPresentationTimeStamp: .invalid)
      VTCompressionSessionInvalidate(current)
    }
    lock.withLock { ring.removeAll(); lastAvccBase64 = nil }
  }

  func encode(sampleBuffer: CMSampleBuffer) {
    guard let rawPixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
    let w = CVPixelBufferGetWidth(rawPixelBuffer), h = CVPixelBufferGetHeight(rawPixelBuffer)
    guard configure(width: w, height: h, fps: lock.withLock { fps }) else { return }
    guard let (vt, pts, dur, forceKey) = lock.withLock({ () -> (VTCompressionSession, CMTime, CMTime, Bool)? in
      guard let vt = session else { return nil }
      ptsCounter += 1
      let scale = CMTimeScale(max(1, fps))
      return (vt, CMTime(value: ptsCounter, timescale: scale), CMTime(value: 1, timescale: scale), ptsCounter == 1 || seq == 0)
    }) else { return }
    let frameProps = forceKey ? ([kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary) : nil
    VTCompressionSessionEncodeFrame(vt, imageBuffer: rawPixelBuffer, presentationTimeStamp: pts, duration: dur,
                                    frameProperties: frameProps, sourceFrameRefcon: nil, infoFlagsOut: nil)
  }

  fileprivate func handleEncodedSample(_ sampleBuffer: CMSampleBuffer) {
    guard CMSampleBufferIsValid(sampleBuffer), let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }
    var isKeyframe = true
    if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]],
       let notSync = attachments.first?[kCMSampleAttachmentKey_NotSync] as? Bool { isKeyframe = !notSync }
    let totalLen = CMBlockBufferGetDataLength(dataBuffer)
    guard totalLen > 0 else { return }
    var sampleData = Data(count: totalLen)
    let copied = sampleData.withUnsafeMutableBytes { raw in
      guard let base = raw.baseAddress else { return OSStatus(-1) }
      return CMBlockBufferCopyDataBytes(dataBuffer, atOffset: 0, dataLength: totalLen, destination: base)
    }
    guard copied == kCMBlockBufferNoErr else { return }
    let sampleB64 = sampleData.base64EncodedString()
    let avccInfo = isKeyframe ? buildAvccDescription(from: sampleBuffer) : nil
    lock.withLock {
      seq &+= 1
      if let avccInfo { lastAvccBase64 = avccInfo.base64 }
      ring.append(EncodedH264Sample(
        seq: seq, keyframe: isKeyframe, width: width, height: height, timestampMs: Date().timeIntervalSince1970 * 1000.0,
        sampleBase64: sampleB64, avccBase64: isKeyframe ? (avccInfo?.base64 ?? lastAvccBase64) : nil,
        codecString: avccInfo?.codec ?? "avc1.42E01F"))
      if ring.count > maxRing { ring.removeFirst(ring.count - maxRing) }
    }
  }

  func drainFrames(afterSeq: UInt64) -> ([EncodedH264Sample], UInt64) {
    lock.withLock { (ring.filter { $0.seq > afterSeq }, seq) }
  }
}

private let vtOutputCallback: VTCompressionOutputCallback = { refcon, _, status, _, sampleBuffer in
  guard status == noErr, let refcon, let sampleBuffer else { return }
  Unmanaged<H264StreamEncoder>.fromOpaque(refcon).takeUnretainedValue().handleEncodedSample(sampleBuffer)
}

private func buildAvccDescription(from sampleBuffer: CMSampleBuffer) -> (base64: String, codec: String)? {
  guard let desc = CMSampleBufferGetFormatDescription(sampleBuffer) else { return nil }
  var paramCount = 0, nalUnitHeaderLen: Int32 = 4, spsPtr: UnsafePointer<UInt8>?, ppsPtr: UnsafePointer<UInt8>?
  var spsSize = 0, ppsSize = 0
  guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: &nalUnitHeaderLen) == noErr,
        paramCount >= 2,
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc, parameterSetIndex: 0, parameterSetPointerOut: &spsPtr, parameterSetSizeOut: &spsSize, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr,
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc, parameterSetIndex: 1, parameterSetPointerOut: &ppsPtr, parameterSetSizeOut: &ppsSize, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr,
        let sps = spsPtr, spsSize >= 4, let pps = ppsPtr, ppsSize >= 1 else { return nil }
  var avcc = Data([0x01, sps[1], sps[2], sps[3], 0xFC | UInt8(max(0, min(3, Int(nalUnitHeaderLen) - 1))),
                   0xE1, UInt8((spsSize >> 8) & 0xFF), UInt8(spsSize & 0xFF)])
  avcc.append(sps, count: spsSize)
  avcc.append(contentsOf: [0x01, UInt8((ppsSize >> 8) & 0xFF), UInt8(ppsSize & 0xFF)])
  avcc.append(pps, count: ppsSize)
  return (avcc.base64EncodedString(), String(format: "avc1.%02X%02X%02X", sps[1], sps[2], sps[3]))
}

func openMacPermissionPane(_ kind: String) -> Bool {
  let panes = [
    "accessibility": "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
    "screen_recording": "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
    "input_monitoring": "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
  ]
  return panes[kind].flatMap(URL.init(string:)).map(NSWorkspace.shared.open) ?? false
}
