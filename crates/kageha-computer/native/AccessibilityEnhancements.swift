import AppKit
import ApplicationServices
import Foundation

/// Activates Chromium/Electron `AXManualAccessibility` on demand without setting
/// global `AXEnhancedUserInterface`, preventing third-party window manager hangs.
final class ManualAXManager {
  static let shared = ManualAXManager()
  private let lock = NSLock()
  private var enabledPIDs: Set<Int> = []

  private let knownBrowserOrElectronBundles: Set<String> = [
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
    "com.microsoft.vscode",
    "com.microsoft.vscodeinsiders",
    "com.tinyspeck.slackmacgap",
    "com.hnc.discord",
    "notion.id",
    "md.obsidian",
    "com.linear",
    "com.figma.desktop",
    "com.openai.chat",
    "com.anthropic.claudefordesktop",
  ]

  func isElectronOrChromium(pid: Int) -> Bool {
    guard let app = NSRunningApplication(processIdentifier: pid_t(pid)) else { return false }
    if let bid = app.bundleIdentifier?.lowercased(), knownBrowserOrElectronBundles.contains(bid) {
      return true
    }
    if let bundleURL = app.bundleURL {
      let frameworks = bundleURL.appendingPathComponent("Contents/Frameworks")
      let fm = FileManager.default
      for name in [
        "Electron Framework.framework",
        "Chromium Embedded Framework.framework",
        "Google Chrome Framework.framework",
      ] {
        if fm.fileExists(atPath: frameworks.appendingPathComponent(name).path) {
          return true
        }
      }
    }
    return false
  }

  func ensure(pid: Int, appElement: AXUIElement) -> Bool {
    lock.lock()
    let already = enabledPIDs.contains(pid)
    lock.unlock()
    if already { return true }
    guard isElectronOrChromium(pid: pid) else { return false }
    let status = AXUIElementSetAttributeValue(
      appElement, "AXManualAccessibility" as CFString, kCFBooleanTrue)
    if status == .success {
      lock.lock()
      enabledPIDs.insert(pid)
      lock.unlock()
      return true
    }
    return false
  }
}

/// Asynchronous Accessibility notification observer per PID using `AXObserverCreateWithInfoCallback`.
final class WindowEventObserver {
  static let shared = WindowEventObserver()
  private let lock = NSLock()
  private var observerRunLoop: CFRunLoop?
  private var observers: [Int: AXObserver] = [:]
  private var eventsByPID: [Int: [[String: Any]]] = [:]
  private let maxEventsPerPID = 64

  private init() {
    let sem = DispatchSemaphore(value: 0)
    Thread.detachNewThread {
      let rl = CFRunLoopGetCurrent()
      self.lock.lock()
      self.observerRunLoop = rl
      self.lock.unlock()
      // Keep the RunLoop alive indefinitely with a distant-future timer.
      let timer = CFRunLoopTimerCreate(
        kCFAllocatorDefault, CFAbsoluteTimeGetCurrent() + 31_536_000, 31_536_000, 0, 0,
        { _, _ in }, nil)
      CFRunLoopAddTimer(rl, timer, .commonModes)
      sem.signal()
      CFRunLoopRun()
    }
    _ = sem.wait(timeout: .now() + 2)
  }

  func ensureObserving(pid: Int) {
    lock.lock()
    if observers[pid] != nil {
      lock.unlock()
      return
    }
    let rl = observerRunLoop
    lock.unlock()
    guard let rl else { return }

    var obs: AXObserver?
    let err = AXObserverCreateWithInfoCallback(pid_t(pid), { _, element, notif, _, context in
      guard let context else { return }
      let me = Unmanaged<WindowEventObserver>.fromOpaque(context).takeUnretainedValue()
      me.record(element: element, notification: notif as String)
    }, &obs)
    guard err == .success, let observer = obs else { return }

    let app = AXUIElementCreateApplication(pid_t(pid))
    let notifications = [
      kAXWindowCreatedNotification,
      kAXSheetCreatedNotification,
      kAXFocusedWindowChangedNotification,
      kAXFocusedUIElementChangedNotification,
      kAXUIElementDestroyedNotification,
    ]
    let selfPtr = Unmanaged.passUnretained(self).toOpaque()
    for notif in notifications {
      _ = AXObserverAddNotification(observer, app, notif as CFString, selfPtr)
    }
    CFRunLoopAddSource(rl, AXObserverGetRunLoopSource(observer), .defaultMode)

    lock.lock()
    if observers.count > 16 {
      if let oldestPID = observers.keys.first, let old = observers.removeValue(forKey: oldestPID) {
        CFRunLoopRemoveSource(rl, AXObserverGetRunLoopSource(old), .defaultMode)
      }
    }
    observers[pid] = observer
    lock.unlock()
  }

  private func record(element: AXUIElement, notification: String) {
    var owner: pid_t = 0
    _ = AXUIElementGetPid(element, &owner)
    guard owner > 0 else { return }
    if notification == kAXFocusedWindowChangedNotification {
      HumanInputMonitor.shared.windowFocusChanged(pid: Int(owner))
    }
    var rawRole: CFTypeRef?
    _ = AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &rawRole)
    var rawTitle: CFTypeRef?
    _ = AXUIElementCopyAttributeValue(element, kAXTitleAttribute as CFString, &rawTitle)

    let kind: String
    switch notification {
    case kAXWindowCreatedNotification: kind = "window_opened"
    case kAXSheetCreatedNotification: kind = "sheet_opened"
    case kAXFocusedWindowChangedNotification: kind = "window_focus_changed"
    case kAXFocusedUIElementChangedNotification: kind = "element_focus_changed"
    case kAXUIElementDestroyedNotification: kind = "element_destroyed"
    default: kind = notification
    }

    let entry: [String: Any] = [
      "type": kind,
      "pid": Int(owner),
      "role": (rawRole as? String) ?? "",
      "title": (rawTitle as? String) ?? "",
      "timestamp_ms": Int64(Date().timeIntervalSince1970 * 1000),
    ]
    lock.lock()
    var list = eventsByPID[Int(owner)] ?? []
    list.append(entry)
    if list.count > maxEventsPerPID {
      list.removeFirst(list.count - maxEventsPerPID)
    }
    eventsByPID[Int(owner)] = list
    lock.unlock()
  }

  func drainEvents(pid: Int) -> [[String: Any]] {
    lock.lock()
    let items = eventsByPID[pid] ?? []
    eventsByPID[pid] = []
    lock.unlock()
    return items
  }
}

private let passiveLayoutRoles: Set<String> = [
  kAXStaticTextRole,
  kAXGroupRole,
  kAXScrollAreaRole,
  kAXSplitGroupRole,
  kAXSplitterRole,
  kAXImageRole,
  kAXScrollBarRole,
  kAXListRole,
  kAXTableRole,
  kAXColumnRole,
  kAXOutlineRole,
  "AXWebArea",
  "AXLayoutArea",
  "AXGenericElement",
]

private let potentiallySettableRoles: Set<String> = [
  kAXTextFieldRole,
  kAXTextAreaRole,
  "AXSearchField",
  kAXComboBoxRole,
  kAXCheckBoxRole,
  kAXRadioButtonRole,
  kAXSliderRole,
  kAXPopUpButtonRole,
  "AXDateField",
  "AXColorWell",
  "AXIncrementor",
]

func shouldFetchSettableAttribute(role: String, focused: Bool) -> Bool {
  return focused || potentiallySettableRoles.contains(role)
}

func shouldFetchActionNames(role: String, focused: Bool) -> Bool {
  if focused { return true }
  return ![kAXStaticTextRole, kAXSplitterRole, kAXScrollBarRole].contains(role)
}

/// Structurally condenses an walked AX row list while preserving exact `element_index`
/// and `element_token` values on every surviving row so O(1) snapshot element lookup
/// remains unchanged.
func condenseWalkedRows(_ rows: [[String: Any]]) -> [[String: Any]] {
  guard rows.count > 1 else { return rows }

  var byIndex: [Int: [String: Any]] = [:]
  var childrenMap: [Int: [Int]] = [:]
  var roots: [Int] = []

  for row in rows {
    guard let idx = row["element_index"] as? Int else { continue }
    byIndex[idx] = row
    if let parent = row["parent_index"] as? Int {
      childrenMap[parent, default: []].append(idx)
    } else {
      roots.append(idx)
    }
  }

  func isContainerRole(_ role: String) -> Bool {
    return [
      kAXGroupRole, kAXScrollAreaRole, kAXSplitGroupRole,
      "AXLayoutArea", "AXGenericElement", "AXUnknown",
    ].contains(role)
  }

  func isTextRole(_ role: String) -> Bool {
    return role == kAXStaticTextRole
  }

  func hasSemanticInfo(_ row: [String: Any]) -> Bool {
    let label = (row["label"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    if !label.isEmpty { return true }
    if let val = row["value"] as? String, !val.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
      return true
    }
    if row["value"] is NSNumber { return true }
    return (row["role"] as? String) == kAXImageRole
  }

  func isInteractive(_ row: [String: Any]) -> Bool {
    let role = row["role"] as? String ?? ""
    if (row["focused"] as? Bool) == true || (row["settable"] as? Bool) == true { return true }
    let actions = row["actions"] as? [String] ?? []
    let meaningfulActions = actions.filter {
      !["AXScrollToVisible", "AXShowMenu"].contains($0)
    }
    if !meaningfulActions.isEmpty { return true }
    if (row["enabled"] as? Bool) == false && !isContainerRole(role) && !isTextRole(role) {
      return true
    }
    return [
      kAXWindowRole, kAXSheetRole, kAXButtonRole, kAXTextFieldRole, kAXTextAreaRole,
      kAXCheckBoxRole, kAXRadioButtonRole, kAXPopUpButtonRole, kAXComboBoxRole,
      kAXMenuItemRole, kAXMenuBarItemRole, kAXSliderRole, "AXTab", "AXLink",
      "AXSearchField", kAXDisclosureTriangleRole, kAXOutlineRole, kAXTableRole,
    ].contains(role)
  }

  // Bottom-up structural filtering and unwrapping of redundant empty containers.
  var dropped: Set<Int> = []
  var reparentedParent: [Int: Int?] = [:]
  var mergedTextInto: [Int: String] = [:]

  // Pre-seed parent pointers
  for row in rows {
    if let idx = row["element_index"] as? Int {
      reparentedParent[idx] = row["parent_index"] as? Int
    }
  }

  // Helper to resolve surviving ancestor index
  func survivingParent(of idx: Int) -> Int? {
    var cur = reparentedParent[idx] ?? nil
    while let p = cur, dropped.contains(p) {
      cur = reparentedParent[p] ?? nil
    }
    return cur
  }

  // First pass: merge duplicate child passive static texts and coalesce adjacent passive text siblings
  for (parentIdx, childIndices) in childrenMap {
    guard let parentRow = byIndex[parentIdx] else { continue }
    let parentLabel = (parentRow["label"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    let parentVal = (parentRow["value"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)

    var prevPassiveTextIdx: Int?
    for cIdx in childIndices {
      guard let child = byIndex[cIdx] else { continue }
      let cRole = child["role"] as? String ?? ""
      let cChildren = childrenMap[cIdx] ?? []
      if isTextRole(cRole), !isInteractive(child), cChildren.isEmpty {
        let text = ((child["value"] as? String) ?? (child["label"] as? String) ?? "")
          .trimmingCharacters(in: .whitespacesAndNewlines)
        if text.isEmpty {
          dropped.insert(cIdx)
          continue
        }
        // Drop redundant static label repeating its parent button/cell text
        if (!parentLabel.isEmpty && parentLabel == text) || (!parentVal.isEmpty && parentVal == text) {
          dropped.insert(cIdx)
          continue
        }
        if let runIdx = prevPassiveTextIdx {
          let existing = mergedTextInto[runIdx]
            ?? (byIndex[runIdx]?["value"] as? String)
            ?? (byIndex[runIdx]?["label"] as? String)
            ?? ""
          mergedTextInto[runIdx] = existing + " " + text
          dropped.insert(cIdx)
          continue
        }
        prevPassiveTextIdx = cIdx
      } else {
        prevPassiveTextIdx = nil
      }
    }
  }

  // Second pass (bottom-up): drop empty non-interactive containers and unwrap single-child wrappers
  func processSubtree(_ idx: Int) -> [Int] {
    let rawChildren = childrenMap[idx] ?? []
    var keptChildren: [Int] = []
    for c in rawChildren {
      keptChildren.append(contentsOf: processSubtree(c))
    }
    if dropped.contains(idx) {
      return keptChildren
    }
    guard let row = byIndex[idx] else { return keptChildren }
    let role = row["role"] as? String ?? ""
    if idx == roots.first || (row["menubar"] as? Bool == true && (row["depth"] as? Int ?? 0) == 0) {
      return [idx]
    }
    let interactive = isInteractive(row)
    let semantic = hasSemanticInfo(row)
    if isContainerRole(role) && !interactive {
      if keptChildren.isEmpty && !semantic {
        dropped.insert(idx)
        return []
      }
      if keptChildren.count == 1 && !semantic {
        dropped.insert(idx)
        let sole = keptChildren[0]
        reparentedParent[sole] = reparentedParent[idx] ?? nil
        return [sole]
      }
    }
    return [idx]
  }

  for r in roots {
    _ = processSubtree(r)
  }

  var condensed: [[String: Any]] = []
  condensed.reserveCapacity(rows.count)
  for row in rows {
    guard let idx = row["element_index"] as? Int, !dropped.contains(idx) else { continue }
    var out = row
    if let p = survivingParent(of: idx) {
      out["parent_index"] = p
    } else {
      out.removeValue(forKey: "parent_index")
    }
    if let merged = mergedTextInto[idx] {
      out["label"] = merged
      out["merged_siblings"] = true
    }
    // Strip noise-only default AXScrollToVisible action if that is the only action
    if let actions = out["actions"] as? [String], !actions.isEmpty {
      let filtered = actions.filter { $0 != "AXScrollToVisible" }
      if filtered.isEmpty {
        out.removeValue(forKey: "actions")
      } else {
        out["actions"] = filtered
      }
    }
    condensed.append(out)
  }
  return condensed
}

/// Resolve exact text bounds using `kAXBoundsForRangeParameterizedAttribute` for precise
/// sub-control link/word/substring targeting without guessing coordinates.
func resolveTextRangeBounds(
  _ element: AXUIElement,
  args: [String: Any],
  windowRect: CGRect,
  captureSize: CGSize?
) throws -> [String: Any] {
  var range: CFRange
  var resolvedText = ""
  if let sub = args["substring"] as? String, !sub.isEmpty {
    let full = (attr(element, kAXValueAttribute) as? String)
      ?? (attr(element, kAXTitleAttribute) as? String)
      ?? ""
    let occ = max(0, (args["occurrence"] as? Int) ?? 0)
    var searchStart = full.startIndex
    var found: Range<String.Index>?
    for i in 0...occ {
      guard let match = full.range(of: sub, range: searchStart..<full.endIndex) else {
        found = nil
        break
      }
      if i == occ { found = match; break }
      searchStart = match.upperBound
    }
    guard let match = found else {
      throw NativeFailure(message: "substring not found in element text", executionPhase: "not_dispatched")
    }
    let nsRange = NSRange(match, in: full)
    range = CFRange(location: nsRange.location, length: nsRange.length)
    resolvedText = sub
  } else if let loc = args["location"] as? Int, let len = args["length"] as? Int, loc >= 0, len > 0 {
    range = CFRange(location: loc, length: len)
  } else {
    throw NativeFailure(message: "resolve_text_range requires substring or non-empty location/length", executionPhase: "not_dispatched")
  }

  guard let rangeVal = AXValueCreate(.cfRange, &range) else {
    throw NativeFailure(message: "cannot encode text CFRange", executionPhase: "not_dispatched")
  }
  var rawBounds: CFTypeRef?
  let err = AXUIElementCopyParameterizedAttributeValue(
    element, kAXBoundsForRangeParameterizedAttribute as CFString, rangeVal, &rawBounds)
  guard err == .success, let rawBounds, CFGetTypeID(rawBounds) == AXValueGetTypeID() else {
    throw NativeFailure(message: "element does not expose AXBoundsForRange", executionPhase: "not_dispatched")
  }
  var screenRect = CGRect.zero
  guard AXValueGetValue(rawBounds as! AXValue, .cgRect, &screenRect), screenRect.width > 0, screenRect.height > 0 else {
    throw NativeFailure(message: "empty AXBoundsForRange rectangle", executionPhase: "not_dispatched")
  }

  var result: [String: Any] = [
    "ok": true,
    "range": ["location": range.location, "length": range.length],
    "text": resolvedText,
    "screen_bounds": bounds(screenRect),
    "center": ["x": Double(screenRect.midX), "y": Double(screenRect.midY)],
  ]
  if let cap = captureSize, windowRect.width > 0, windowRect.height > 0 {
    let sx = cap.width / windowRect.width
    let sy = cap.height / windowRect.height
    let lx = (screenRect.minX - windowRect.minX) * sx
    let ly = (screenRect.minY - windowRect.minY) * sy
    let lw = screenRect.width * sx
    let lh = screenRect.height * sy
    result["capture_bounds"] = ["x": Double(lx), "y": Double(ly), "width": Double(lw), "height": Double(lh)]
    result["capture_center"] = ["x": Double(lx + lw / 2), "y": Double(ly + lh / 2)]
  }
  return result
}

/// Draw Set-of-Marks `[N]` badges over interactive/labeled AX elements directly on
/// the captured image using crisp top-left coordinates, returning the annotated image
/// and a deterministic coordinate lookup map.
func drawSetOfMarksOverlay(
  on image: CGImage,
  elements: [[String: Any]],
  windowRect: CGRect
) -> (CGImage, [[String: Any]]) {
  let w = image.width
  let h = image.height
  guard w > 0, h > 0, windowRect.width > 0, windowRect.height > 0 else {
    return (image, [])
  }
  let interactiveSet: Set<String> = [
    kAXButtonRole, kAXTextFieldRole, kAXTextAreaRole, kAXCheckBoxRole,
    kAXRadioButtonRole, kAXPopUpButtonRole, kAXComboBoxRole, kAXMenuItemRole,
    kAXSliderRole, "AXTab", "AXLink", "AXSearchField", kAXDisclosureTriangleRole,
  ]
  let candidates = elements.filter { row in
    guard let b = row["bounds"] as? [String: Any],
      let bw = b["width"] as? Double, let bh = b["height"] as? Double,
      bw >= 6, bh >= 6
    else { return false }
    let role = row["role"] as? String ?? ""
    let actions = row["actions"] as? [String] ?? []
    let label = (row["label"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    return interactiveSet.contains(role) || !actions.isEmpty || !label.isEmpty
  }.prefix(64)

  guard !candidates.isEmpty else { return (image, []) }
  guard let ctx = CGContext(
    data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0,
    space: CGColorSpaceCreateDeviceRGB(),
    bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
  ) else { return (image, []) }

  ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
  // Flip context so (0, 0) matches window/screen top-left coordinates.
  ctx.translateBy(x: 0, y: CGFloat(h))
  ctx.scaleBy(x: 1, y: -1)

  let sx = CGFloat(w) / windowRect.width
  let sy = CGFloat(h) / windowRect.height
  var marks: [[String: Any]] = []
  let font = NSFont.monospacedSystemFont(ofSize: 11, weight: .bold)

  NSGraphicsContext.saveGraphicsState()
  NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: true)
  for (i, row) in candidates.enumerated() {
    let idx = i + 1
    guard let b = row["bounds"] as? [String: Any],
      let x = b["x"] as? Double, let y = b["y"] as? Double,
      let bw = b["width"] as? Double, let bh = b["height"] as? Double
    else { continue }
    let imgRect = CGRect(x: CGFloat(x) * sx, y: CGFloat(y) * sy, width: CGFloat(bw) * sx, height: CGFloat(bh) * sy)
    ctx.setStrokeColor(NSColor.systemGreen.withAlphaComponent(0.85).cgColor)
    ctx.setLineWidth(1.5)
    ctx.stroke(imgRect)

    let tag = "[\(idx)]" as NSString
    let attrs: [NSAttributedString.Key: Any] = [
      .font: font,
      .foregroundColor: NSColor.white,
    ]
    let textSize = tag.size(withAttributes: attrs)
    let pillRect = CGRect(
      x: max(1, min(CGFloat(w) - textSize.width - 8, imgRect.minX)),
      y: max(1, min(CGFloat(h) - textSize.height - 4, imgRect.minY)),
      width: textSize.width + 6,
      height: textSize.height + 2
    )
    ctx.setFillColor(NSColor(calibratedRed: 0.05, green: 0.25, blue: 0.14, alpha: 0.92).cgColor)
    ctx.fill(pillRect)
    tag.draw(in: pillRect.offsetBy(dx: 3, dy: 1), withAttributes: attrs)

    var markEntry: [String: Any] = [
      "mark": idx,
      "role": row["role"] as? String ?? "",
      "label": row["label"] as? String ?? "",
      "x": x,
      "y": y,
      "width": bw,
      "height": bh,
    ]
    if let tok = row["element_token"] as? String {
      markEntry["element_token"] = tok
    }
    marks.append(markEntry)
  }
  NSGraphicsContext.restoreGraphicsState()

  return (ctx.makeImage() ?? image, marks)
}

/// Crop a Retina CGImage to a window-relative sub-rectangle and optionally scale up
/// (capped cleanly at 2048px) for fine visual inspection without altering target state.
func cropAndScaleCGImage(
  _ image: CGImage,
  windowRect: CGRect,
  cropRect: CGRect,
  zoom: Double
) -> (CGImage, CGRect)? {
  guard windowRect.width > 0, windowRect.height > 0, image.width > 0, image.height > 0 else {
    return nil
  }
  let sx = CGFloat(image.width) / windowRect.width
  let sy = CGFloat(image.height) / windowRect.height
  let clampedCrop = CGRect(
    x: max(0, min(windowRect.width - 8, cropRect.origin.x)),
    y: max(0, min(windowRect.height - 8, cropRect.origin.y)),
    width: max(8, min(windowRect.width - max(0, cropRect.origin.x), cropRect.width)),
    height: max(8, min(windowRect.height - max(0, cropRect.origin.y), cropRect.height))
  )
  let pixelRect = CGRect(
    x: (clampedCrop.minX * sx).rounded(.down),
    y: (clampedCrop.minY * sy).rounded(.down),
    width: max(4, (clampedCrop.width * sx).rounded()),
    height: max(4, (clampedCrop.height * sy).rounded())
  ).intersection(CGRect(x: 0, y: 0, width: image.width, height: image.height))

  guard let cropped = image.cropping(to: pixelRect) else { return nil }
  let clampedZoom = max(1.0, min(4.0, zoom))
  if clampedZoom <= 1.01 {
    return (cropped, clampedCrop)
  }
  let outW = min(2048, max(8, Int((CGFloat(cropped.width) * CGFloat(clampedZoom)).rounded())))
  let outH = min(2048, max(8, Int((CGFloat(cropped.height) * CGFloat(clampedZoom)).rounded())))
  guard let ctx = CGContext(
    data: nil, width: outW, height: outH, bitsPerComponent: 8, bytesPerRow: 0,
    space: CGColorSpaceCreateDeviceRGB(),
    bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
  ) else { return (cropped, clampedCrop) }
  ctx.interpolationQuality = .high
  ctx.draw(cropped, in: CGRect(x: 0, y: 0, width: outW, height: outH))
  return (ctx.makeImage() ?? cropped, clampedCrop)
}
