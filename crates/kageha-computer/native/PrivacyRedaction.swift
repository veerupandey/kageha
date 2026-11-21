import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

let knownBrowserBundleIDs: Set<String> = [
  "com.apple.safari",
  "com.apple.safari.technologypreview",
  "com.google.chrome",
  "com.google.chrome.canary",
  "org.chromium.chromium",
  "com.microsoft.edgemac",
  "com.brave.browser",
  "company.thebrowser.browser",
  "com.vivaldi.vivaldi",
  "com.operasoftware.opera",
  "ai.perplexity.comet",
  "com.perplexity.comet",
  "org.mozilla.firefox",
]

/// Collects overlapping screen rectangles in target-window local points (`0..windowRect.width`)
/// belonging to hard-denied system/credential windows or browser windows matching `blocked_urls`
/// that sit above `targetWindowID`. Isolated `desktopIndependentWindow` captures only include the
/// target window's own backing surface, so sibling/overlapping windows cannot leak into them.
func collectPixelRedactionRects(
  targetPID: Int,
  targetWindowID: Int,
  windowRect: CGRect,
  blockedURLs: [String],
  isolatedWindow: Bool = false
) -> [CGRect] {
  if isolatedWindow { return [] }
  guard windowRect.width > 0, windowRect.height > 0 else { return [] }
  guard let rows = CGWindowListCopyWindowInfo(
    [.optionOnScreenAboveWindow, .excludeDesktopElements], CGWindowID(targetWindowID)
  ) as? [[String: Any]] else {
    return []
  }

  var bundleCache: [Int: String] = [:]
  var redactions: [CGRect] = []

  for row in rows {
    guard let ownerPID = row[kCGWindowOwnerPID as String] as? Int,
      let wid = row[kCGWindowNumber as String] as? Int,
      let rawBounds = row[kCGWindowBounds as String] as? [String: Any],
      let candidateRect = CGRect(dictionaryRepresentation: rawBounds as CFDictionary)
    else { continue }

    // Skip the target window itself (its policy check already fails closed before capture).
    if ownerPID == targetPID && wid == targetWindowID { continue }
    let alpha = row[kCGWindowAlpha as String] as? Double ?? 1.0
    if alpha <= 0 { continue }

    let intersection = windowRect.intersection(candidateRect)
    if intersection.isNull || intersection.width < 2 || intersection.height < 2 { continue }

    let bid: String
    if let cached = bundleCache[ownerPID] {
      bid = cached
    } else {
      bid = (bundleID(for: ownerPID) ?? "").lowercased()
      bundleCache[ownerPID] = bid
    }

    var shouldRedact = hardDeniedBundleIDs.contains(bid)

    if !shouldRedact && !blockedURLs.isEmpty && knownBrowserBundleIDs.contains(bid) {
      let title = row[kCGWindowName as String] as? String ?? ""
      if blockedURLs.contains(where: { urlHostOrMatch(title, pattern: $0) }) {
        shouldRedact = true
      } else if AXIsProcessTrusted() {
        let app = AXUIElementCreateApplication(pid_t(ownerPID))
        AXUIElementSetMessagingTimeout(app, 0.05)
        if let focusedWin = axElement(app, kAXFocusedWindowAttribute) {
          let axTitle = axString(focusedWin, kAXTitleAttribute)
          let axDoc = axString(focusedWin, kAXDocumentAttribute)
          let rawUrl = (attr(focusedWin, "AXURL") as? String)
            ?? ((attr(focusedWin, "AXURL") as? URL)?.absoluteString ?? "")
          let omnibox = findShallowAddressURL(focusedWin, maxDepth: 4)
          for text in [axTitle, axDoc, rawUrl, omnibox] where !text.isEmpty {
            if blockedURLs.contains(where: { urlHostOrMatch(text, pattern: $0) }) {
              shouldRedact = true
              break
            }
          }
        }
      }
    }

    if shouldRedact {
      let local = CGRect(
        x: intersection.minX - windowRect.minX,
        y: intersection.minY - windowRect.minY,
        width: intersection.width,
        height: intersection.height
      )
      redactions.append(local)
    }
  }
  return redactions
}

func findShallowAddressURL(_ root: AXUIElement, maxDepth: Int) -> String {
  var queue: [(AXUIElement, Int)] = [(root, 0)]
  var seen = 0
  while !queue.isEmpty && seen < 64 {
    let (node, depth) = queue.removeFirst()
    seen += 1
    AXUIElementSetMessagingTimeout(node, 0.03)
    let role = axString(node, kAXRoleAttribute)
    if role == kAXTextFieldRole || role == "AXComboBox" {
      let label = (axString(node, kAXTitleAttribute) + " " + axString(node, kAXDescriptionAttribute)).lowercased()
      if label.contains("address") || label.contains("search") || label.contains("url") || label.contains("location") {
        let val = axString(node, kAXValueAttribute)
        if !val.isEmpty { return val }
      }
    }
    if depth < maxDepth, let children = attr(node, kAXChildrenAttribute) as? [AXUIElement] {
      for child in children.prefix(16) {
        queue.append((child, depth + 1))
      }
    }
  }
  return ""
}

/// Paints opaque privacy masks over `redactions` in target-window local points.
func redactCGImageIfNeeded(_ image: CGImage, windowRect: CGRect, redactions: [CGRect]) -> CGImage? {
  guard !redactions.isEmpty, windowRect.width > 0, windowRect.height > 0 else { return image }
  let w = image.width
  let h = image.height
  guard let cs = CGColorSpace(name: CGColorSpace.sRGB) ?? Optional(CGColorSpaceCreateDeviceRGB()),
    let ctx = CGContext(
      data: nil,
      width: w,
      height: h,
      bitsPerComponent: 8,
      bytesPerRow: 0,
      space: cs,
      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    )
  else {
    return nil
  }
  ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))

  let sx = CGFloat(w) / windowRect.width
  let sy = CGFloat(h) / windowRect.height
  let maskColor = CGColor(red: 0.04, green: 0.04, blue: 0.06, alpha: 1.0)
  let borderColor = CGColor(red: 0.90, green: 0.25, blue: 0.25, alpha: 0.85)

  for local in redactions {
    let px = CGRect(
      x: (local.minX * sx).rounded(.down),
      y: (CGFloat(h) - local.maxY * sy).rounded(.down),
      width: max(2, (local.width * sx).rounded(.up)),
      height: max(2, (local.height * sy).rounded(.up))
    )
    ctx.setFillColor(maskColor)
    ctx.fill(px)
    ctx.setStrokeColor(borderColor)
    ctx.setLineWidth(2)
    ctx.stroke(px.insetBy(dx: 1, dy: 1))
  }
  return ctx.makeImage()
}
