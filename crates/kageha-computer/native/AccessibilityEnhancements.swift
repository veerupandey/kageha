import AppKit
import ApplicationServices
import Foundation
final class ManualAXManager {
  static let shared = ManualAXManager()
  private let lock = NSLock()
  private var enabledPIDs: Set<Int> = []
  private let knownBrowserOrElectronBundles: Set<String> = knownBrowserBundleIDs.union([
    "com.microsoft.vscode", "com.microsoft.vscodeinsiders", "com.tinyspeck.slackmacgap",
    "com.hnc.discord", "notion.id", "md.obsidian", "com.linear", "com.figma.desktop",
  ])
  func isElectronOrChromium(pid: Int) -> Bool {
    guard let app = NSRunningApplication(processIdentifier: pid_t(pid)) else { return false }
    if let bid = app.bundleIdentifier?.lowercased(), knownBrowserOrElectronBundles.contains(bid) { return true }
    guard let fw = app.bundleURL?.appendingPathComponent("Contents/Frameworks") else { return false }
    return ["Electron Framework.framework", "Chromium Embedded Framework.framework", "Google Chrome Framework.framework"]
      .contains { FileManager.default.fileExists(atPath: fw.appendingPathComponent($0).path) }
  }
  func ensure(pid: Int, appElement: AXUIElement) -> Bool {
    if lock.withLock({ enabledPIDs.contains(pid) }) { return true }
    guard isElectronOrChromium(pid: pid),
          AXUIElementSetAttributeValue(appElement, "AXManualAccessibility" as CFString, kCFBooleanTrue) == .success
    else { return false }
    lock.withLock { _ = enabledPIDs.insert(pid) }
    return true
  }
}
final class WindowEventObserver {
  static let shared = WindowEventObserver()
  private let lock = NSLock()
  private var observerRunLoop: CFRunLoop?
  private var observers: [Int: AXObserver] = [:]
  private var observerOrder: [Int] = []
  private var pendingPIDs: Set<Int> = []
  private var eventsByPID: [Int: [[String: Any]]] = [:]
  private var changes: [Int: (revision: UInt64, uptime: TimeInterval)] = [:]
  private init() {
    let sem = DispatchSemaphore(value: 0)
    Thread.detachNewThread {
      let rl = CFRunLoopGetCurrent()
      self.lock.withLock { self.observerRunLoop = rl }
      let timer = CFRunLoopTimerCreate(kCFAllocatorDefault, CFAbsoluteTimeGetCurrent() + 31_536_000, 31_536_000, 0, 0, { _, _ in }, nil)
      CFRunLoopAddTimer(rl, timer, .commonModes); sem.signal(); CFRunLoopRun()
    }
    _ = sem.wait(timeout: .now() + 2)
  }
  func ensureObserving(pid: Int) {
    guard let rl = lock.withLock({ () -> CFRunLoop? in
      guard observers[pid] == nil && !pendingPIDs.contains(pid), let rl = observerRunLoop else { return nil }
      pendingPIDs.insert(pid); return rl
    }) else { return }
    var obs: AXObserver?
    let err = AXObserverCreateWithInfoCallback(pid_t(pid), { _, element, notif, _, context in
      guard let context else { return }
      Unmanaged<WindowEventObserver>.fromOpaque(context).takeUnretainedValue().record(element: element, notification: notif as String)
    }, &obs)
    guard err == .success, let observer = obs else { lock.withLock { _ = pendingPIDs.remove(pid) }; return }
    let app = AXUIElementCreateApplication(pid_t(pid)), selfPtr = Unmanaged.passUnretained(self).toOpaque()
    let notifs = [
      kAXWindowCreatedNotification, kAXSheetCreatedNotification, kAXFocusedWindowChangedNotification,
      kAXFocusedUIElementChangedNotification, kAXUIElementDestroyedNotification,
      "AXElementBusyChanged", "AXRowCountChanged", "AXSelectedChildrenChanged",
    ]
    guard notifs.filter({ AXObserverAddNotification(observer, app, $0 as CFString, selfPtr) == .success }).count > 0 else {
      lock.withLock { _ = pendingPIDs.remove(pid) }; return
    }
    CFRunLoopAddSource(rl, AXObserverGetRunLoopSource(observer), .defaultMode)
    let evicted: AXObserver? = lock.withLock {
      pendingPIDs.remove(pid); observers[pid] = observer; observerOrder.append(pid)
      if changes[pid] == nil { changes[pid] = (0, ProcessInfo.processInfo.systemUptime) }
      guard observers.count > 16, let oldestPID = observerOrder.first else { return nil }
      observerOrder.removeFirst(); changes.removeValue(forKey: oldestPID); eventsByPID.removeValue(forKey: oldestPID)
      return observers.removeValue(forKey: oldestPID)
    }
    if let old = evicted { CFRunLoopRemoveSource(rl, AXObserverGetRunLoopSource(old), .defaultMode) }
  }
  func waitForSettle(pid: Int, quietSeconds: Double = 0.05, maxSeconds: Double = 0.35, shouldAbort: () -> Bool) -> Bool {
    if shouldAbort() { return false }
    ensureObserving(pid: pid)
    let start = ProcessInfo.processInfo.systemUptime
    while !shouldAbort() {
      let now = ProcessInfo.processInfo.systemUptime
      let (change, attached) = lock.withLock { (changes[pid], observers[pid] != nil) }
      if !attached { return false }
      if now - max(start, change?.uptime ?? start) >= max(0, quietSeconds) || now - start >= max(0, maxSeconds) { return true }
      let slice = min(0.01, max(0, maxSeconds - (now - start)))
      if Thread.isMainThread { _ = RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: slice)) }
      else { Thread.sleep(forTimeInterval: slice) }
    }
    return false
  }
  private func record(element: AXUIElement, notification: String) {
    var owner: pid_t = 0
    _ = AXUIElementGetPid(element, &owner)
    guard owner > 0 else { return }
    let pid = Int(owner)
    lock.withLock { changes[pid] = ((changes[pid]?.revision ?? 0) &+ 1, ProcessInfo.processInfo.systemUptime) }
    if notification == kAXFocusedWindowChangedNotification { HumanInputMonitor.shared.windowFocusChanged(pid: pid) }
    let kindMap = [
      kAXWindowCreatedNotification: "window_opened", kAXSheetCreatedNotification: "sheet_opened",
      kAXFocusedWindowChangedNotification: "window_focus_changed",
      kAXFocusedUIElementChangedNotification: "element_focus_changed",
      kAXUIElementDestroyedNotification: "element_destroyed",
    ]
    let entry: [String: Any] = [
      "type": kindMap[notification] ?? notification, "pid": pid,
      "role": axString(element, kAXRoleAttribute), "title": axString(element, kAXTitleAttribute),
      "timestamp_ms": Int64(Date().timeIntervalSince1970 * 1000),
    ]
    lock.withLock {
      var list = eventsByPID[pid] ?? []
      list.append(entry)
      if list.count > 64 { list.removeFirst(list.count - 64) }
      eventsByPID[pid] = list
    }
  }
  func drainEvents(pid: Int) -> [[String: Any]] {
    lock.withLock { let items = eventsByPID[pid] ?? []; eventsByPID[pid] = []; return items }
  }
}
private let potentiallySettableRoles: Set<String> = [
  kAXTextFieldRole, kAXTextAreaRole, "AXSearchField", kAXComboBoxRole, kAXCheckBoxRole,
  kAXRadioButtonRole, kAXSliderRole, kAXPopUpButtonRole, "AXDateField", "AXColorWell", "AXIncrementor",
]
func shouldFetchSettableAttribute(role: String, focused: Bool) -> Bool { focused || potentiallySettableRoles.contains(role) }
func shouldFetchActionNames(role: String, focused: Bool) -> Bool {
  focused || ![kAXStaticTextRole, kAXSplitterRole, kAXScrollBarRole].contains(role)
}
/// Structurally condenses walked AX rows while preserving exact element_index and element_token on every surviving row.
func condenseWalkedRows(_ rows: [[String: Any]]) -> [[String: Any]] {
  guard rows.count > 1 else { return rows }
  let parents = rows.map { $0["parent_index"] as? Int }
  var children = [[Int]](repeating: [], count: rows.count)
  for i in rows.indices {
    if let parent = parents[i] { children[parent].append(i) }
  }
  func isContainerRole(_ role: String) -> Bool {
    return [
      kAXGroupRole, kAXScrollAreaRole, kAXSplitGroupRole,
      "AXLayoutArea", "AXGenericElement", "AXUnknown",
    ].contains(role)
  }
  func trimmed(_ value: Any?) -> String {
    (value as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
  }
  func isInteractive(_ row: [String: Any]) -> Bool {
    let role = row["role"] as? String ?? ""
    if (row["focused"] as? Bool) == true || (row["settable"] as? Bool) == true { return true }
    let actions = row["actions"] as? [String] ?? []
    if actions.contains(where: { $0 != "AXScrollToVisible" && $0 != "AXShowMenu" }) { return true }
    if row["enabled"] as? Bool == false && !isContainerRole(role) && role != kAXStaticTextRole {
      return !trimmed(row["label"]).isEmpty || !trimmed(row["value"]).isEmpty
    }
    return [
      kAXWindowRole, kAXSheetRole, kAXButtonRole, kAXTextFieldRole, kAXTextAreaRole,
      kAXCheckBoxRole, kAXRadioButtonRole, kAXPopUpButtonRole, kAXComboBoxRole,
      kAXMenuItemRole, kAXMenuBarItemRole, kAXSliderRole, "AXTab", "AXLink",
      "AXSearchField", kAXDisclosureTriangleRole, kAXOutlineRole, kAXTableRole,
    ].contains(role)
  }
  var dropped: Set<Int> = []
  var merged: [Int: String] = [:]
  for parent in rows.indices where !children[parent].isEmpty {
    let label = trimmed(rows[parent]["label"]), value = trimmed(rows[parent]["value"])
    var previous: Int?
    var previousText = ""
    for i in children[parent] {
      let row = rows[i]
      guard row["role"] as? String == kAXStaticTextRole, children[i].isEmpty, !isInteractive(row) else {
        previous = nil
        continue
      }
      let text = trimmed((row["value"] as? String) ?? (row["label"] as? String))
      if text.isEmpty || text == label || text == value {
        dropped.insert(i)
      } else if let first = previous {
        if text == previousText { dropped.insert(i); continue }
        let original = rows[first]["value"] as? String ?? rows[first]["label"] as? String ?? ""
        merged[first, default: original] += " " + text
        previousText = text
        dropped.insert(i)
      } else {
        previous = i
        previousText = text
      }
    }
  }
  var counts = [Int](repeating: 0, count: rows.count)
  for i in rows.indices.reversed() where !dropped.contains(i) {
    let row = rows[i]
    let menuRoot = row["menubar"] as? Bool == true && (row["depth"] as? Int ?? 0) == 0
    let unwrap = i != 0 && !menuRoot && counts[i] <= 1 && isContainerRole(row["role"] as? String ?? "")
      && !isInteractive(row) && trimmed(row["label"]).isEmpty && trimmed(row["value"]).isEmpty
      && !(row["value"] is NSNumber)
    let prune = i != 0 && !menuRoot && counts[i] == 0 && row["enabled"] as? Bool == false
      && !isInteractive(row) && trimmed(row["label"]).isEmpty && trimmed(row["value"]).isEmpty
      && !(row["value"] is NSNumber)
    if unwrap || prune { dropped.insert(i) }
    if let parent = parents[i] { counts[parent] += unwrap ? counts[i] : (prune ? 0 : 1) }
  }
  return rows.indices.compactMap { i in
    guard !dropped.contains(i) else { return nil }
    var out = rows[i]
    var parent = parents[i]
    while let p = parent, dropped.contains(p) { parent = parents[p] }
    out["parent_index"] = parent
    if let text = merged[i] {
      out["label"] = text
      out["merged_siblings"] = true
    }
    if let actions = out["actions"] as? [String], !actions.isEmpty {
      let filtered = actions.filter { $0 != "AXScrollToVisible" }
      out["actions"] = filtered.isEmpty ? nil : filtered
    }
    return out
  }
}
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
  let clipped = cropRect.intersection(CGRect(origin: .zero, size: windowRect.size))
  guard !clipped.isNull, clipped.width >= 1, clipped.height >= 1 else { return nil }
  let pixelRect = CGRect(
    x: (clipped.minX * sx).rounded(.down),
    y: (clipped.minY * sy).rounded(.down),
    width: max(4, (clipped.width * sx).rounded()),
    height: max(4, (clipped.height * sy).rounded())
  ).intersection(CGRect(x: 0, y: 0, width: image.width, height: image.height))
  guard !pixelRect.isNull, pixelRect.width >= 1, pixelRect.height >= 1,
        let cropped = image.cropping(to: pixelRect) else { return nil }
  let clampedZoom = max(1.0, min(4.0, zoom))
  let maxSide: CGFloat = 1568
  let effScale = min(CGFloat(clampedZoom), maxSide / CGFloat(cropped.width), maxSide / CGFloat(cropped.height))
  if cropped.width <= Int(maxSide) && cropped.height <= Int(maxSide) && abs(effScale - 1.0) <= 0.01 {
    return (cropped, clipped)
  }
  let outW = max(1, Int((CGFloat(cropped.width) * effScale).rounded()))
  let outH = max(1, Int((CGFloat(cropped.height) * effScale).rounded()))
  guard let ctx = CGContext(
    data: nil, width: outW, height: outH, bitsPerComponent: 8, bytesPerRow: 0,
    space: CGColorSpaceCreateDeviceRGB(),
    bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
  ) else { return nil }
  ctx.interpolationQuality = .high
  ctx.draw(cropped, in: CGRect(x: 0, y: 0, width: outW, height: outH))
  guard let scaled = ctx.makeImage() else { return nil }
  return (scaled, clipped)
}
