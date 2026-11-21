import AppKit
import ApplicationServices
import Carbon
import CoreMedia
import CoreVideo
// Owned platform bridge using Apple's public APIs only. Rust owns transport,
// framing and helper lifetime. No child process is launched for an operation.
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

struct NativeFailure: Error {
  let message: String
  var executionPhase: String = "unknown"
}
func fail(_ message: String) throws -> Never { throw NativeFailure(message: message) }
func integer(_ args: [String: Any], _ name: String) throws -> Int {
  guard let n = args[name] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(),
    n.doubleValue.isFinite,
    n.doubleValue.rounded() == n.doubleValue
  else { try fail("\(name) must be an integer") }
  let maximum = name == "pid" ? Double(Int32.max) : Double(UInt32.max)
  guard n.doubleValue > 0, n.doubleValue <= maximum else {
    try fail("\(name) is outside the native identifier range")
  }
  return n.intValue
}
func finite(_ args: [String: Any], _ name: String) throws -> Double {
  guard let n = args[name] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(),
    n.doubleValue.isFinite
  else { try fail("\(name) must be finite") }
  return n.doubleValue
}
func string(_ args: [String: Any], _ name: String) throws -> String {
  guard let s = args[name] as? String else { try fail("\(name) must be text") }
  return s
}
func attr(_ e: AXUIElement, _ name: String) -> CFTypeRef? {
  var value: CFTypeRef?
  return AXUIElementCopyAttributeValue(e, name as CFString, &value) == .success ? value : nil
}
func axString(_ e: AXUIElement, _ name: String) -> String { return attr(e, name) as? String ?? "" }
func axPoint(_ e: AXUIElement) -> CGPoint? { return pointValue(attr(e, kAXPositionAttribute)) }
func pointValue(_ value: CFTypeRef?) -> CGPoint? {
  guard let raw = value, CFGetTypeID(raw) == AXValueGetTypeID() else {
    return nil
  }
  var p = CGPoint.zero
  return AXValueGetValue(raw as! AXValue, .cgPoint, &p) ? p : nil
}
func axSize(_ e: AXUIElement) -> CGSize? { return sizeValue(attr(e, kAXSizeAttribute)) }
func sizeValue(_ value: CFTypeRef?) -> CGSize? {
  guard let raw = value, CFGetTypeID(raw) == AXValueGetTypeID() else {
    return nil
  }
  var p = CGSize.zero
  return AXValueGetValue(raw as! AXValue, .cgSize, &p) ? p : nil
}
func bounds(_ r: CGRect) -> [String: Any] {
  return [
    "x": Double(r.minX), "y": Double(r.minY), "width": Double(r.width), "height": Double(r.height),
  ]
}
func windowRows(pid: Int? = nil) -> [[String: Any]] {
  let raw =
    CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements], kCGNullWindowID)
    as? [[String: Any]] ?? []
  return raw.compactMap { row in
    guard let owner = row[kCGWindowOwnerPID as String] as? Int,
      pid == nil || owner == pid,
      row[kCGWindowLayer as String] as? Int == 0,
      let wid = row[kCGWindowNumber as String] as? Int,
      let b = row[kCGWindowBounds as String] as? [String: Any],
      let rect = CGRect(dictionaryRepresentation: b as CFDictionary), rect.width > 1,
      rect.height > 1
    else { return nil }
    let title = row[kCGWindowName as String] as? String ?? ""
    if title.isEmpty && rect.minY == 0 && rect.height <= 38 && rect.width >= 600 {
      return nil
    }
    return [
      "window_id": wid, "pid": owner, "title": title,
      "bounds": bounds(rect), "is_on_screen": row[kCGWindowIsOnscreen as String] as? Bool ?? false,
    ]
  }
}
func windowRect(_ row: [String: Any]) -> CGRect {
  let b = row["bounds"] as! [String: Any]
  return CGRect(
    x: b["x"] as! Double, y: b["y"] as! Double, width: b["width"] as! Double,
    height: b["height"] as! Double)
}
let hardDeniedBundleIDs: Set<String> = [
  "com.apple.loginwindow",
  "com.apple.securityagent",
  "com.apple.passwords",
  "com.apple.keychainaccess",
  "com.apple.screencaptureui",
  "com.apple.usernotificationcenter",
  "com.apple.coreservices.uiagent",
  "com.apple.installer",
  "com.apple.systempreferences",
]
func bundleID(for pid: Int) -> String? {
  return NSRunningApplication(processIdentifier: pid_t(pid))?.bundleIdentifier
}
func requireAllowedBundle(_ bid: String?, _ args: [String: Any]) throws {
  let id = bid ?? ""
  let lower = id.lowercased()
  if hardDeniedBundleIDs.contains(lower) {
    try fail("app_denied: access to restricted system or credential app '\(id)' is blocked")
  }
  if let allowed = args["allowed_bundle_ids"] as? [String], !allowed.isEmpty {
    guard !id.isEmpty, allowed.contains(where: { $0.caseInsensitiveCompare(id) == .orderedSame }) else {
      try fail("app_denied: bundle '\(id)' is outside allowed_bundle_ids")
    }
  }
}
func requireAllowedBundle(pid: Int, _ args: [String: Any]) throws {
  try requireAllowedBundle(bundleID(for: pid), args)
}
func urlHostOrMatch(_ candidate: String, pattern: String) -> Bool {
  let c = candidate.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
  let p = pattern.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
  guard !c.isEmpty, !p.isEmpty else { return false }
  if let u = URL(string: c), let host = u.host?.lowercased() {
    if host == p || host.hasSuffix("." + p) { return true }
  }
  return c.contains(p)
}
@discardableResult
func requireAllowedBrowserURL(_ pid: Int, _ window: AXUIElement?, _ title: String, _ args: [String: Any], requireKnownURL: Bool = false) throws -> [String] {
  guard let blocked = args["blocked_urls"] as? [String], !blocked.isEmpty else { return [] }
  let browser = knownBrowserBundleIDs.contains((bundleID(for: pid) ?? "").lowercased())
  var locations: [String] = []
  var candidates: [String] = []
  if !title.isEmpty { candidates.append(title) }
  if let window = window {
    let doc = axString(window, kAXDocumentAttribute)
    if !doc.isEmpty { locations.append(doc) }
    if let rawUrl = attr(window, "AXURL") {
      if let s = rawUrl as? String, !s.isEmpty { locations.append(s) }
      else if let u = rawUrl as? URL { locations.append(u.absoluteString) }
    }
    if browser {
      let address = findShallowAddressURL(window, maxDepth: 4)
      if !address.isEmpty { locations.append(address) }
    }
  }
  candidates += locations
  for candidate in candidates {
    for pattern in blocked where urlHostOrMatch(candidate, pattern: pattern) {
      try fail("url_denied: target URL or document matches blocked_urls pattern '\(pattern)'")
    }
  }
  if requireKnownURL && browser && locations.isEmpty {
    try fail("url_unverified: the browser window URL could not be checked for capture")
  }
  return locations
}
func displayMetadata(for rect: CGRect) -> [String: Any] {
  var displayID = CGMainDisplayID()
  var displays = [CGDirectDisplayID](repeating: 0, count: 8)
  var count: UInt32 = 0
  if CGGetDisplaysWithRect(rect, 8, &displays, &count) == .success, count > 0 {
    var bestArea: CGFloat = -1
    for i in 0..<Int(count) {
      let candidate = displays[i]
      let intersection = CGDisplayBounds(candidate).intersection(rect)
      let area = intersection.isNull ? 0 : (intersection.width * intersection.height)
      if area > bestArea {
        bestArea = area
        displayID = candidate
      }
    }
  }
  let screen = NSScreen.screens.first(where: {
    ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == displayID
  }) ?? NSScreen.main
  let scale = screen.map { Double($0.backingScaleFactor) } ?? 1.0
  let qBounds = CGDisplayBounds(displayID)
  return [
    "display_id": Int(displayID),
    "scale_factor": scale,
    "bounds": bounds(qBounds),
  ]
}
let deniedSystemHotkeys: Set<String> = [
  "cmd+ctrl+q",
  "alt+cmd+escape",
  "cmd+shift+3",
  "cmd+shift+4",
  "cmd+shift+5",
  "cmd+space",
]
func normalizedModifier(_ raw: String) -> String? {
  switch raw.lowercased() {
  case "cmd", "command", "super", "super_l", "super_r", "meta", "meta_l", "meta_r": return "cmd"
  case "ctrl", "control", "control_l", "control_r": return "ctrl"
  case "alt", "option", "alt_l", "alt_r": return "alt"
  case "shift", "shift_l", "shift_r": return "shift"
  default: return nil
  }
}
func normalizedKeyName(_ raw: String) -> String {
  switch raw.lowercased() {
  case "esc": return "escape"
  case "ret": return "return"
  case "page_up", "prior": return "pageup"
  case "page_down", "next": return "pagedown"
  case "arrowleft", "left": return "left"
  case "arrowright", "right": return "right"
  case "arrowup", "up": return "up"
  case "arrowdown", "down": return "down"
  default: return raw.lowercased()
  }
}
func normalizedHotkey(_ parts: [String]) -> String {
  let mods = Set(parts.dropLast().compactMap(normalizedModifier)).sorted()
  return (mods + [normalizedKeyName(parts.last ?? "")]).joined(separator: "+")
}
func exactWindow(_ pid: Int, _ wid: Int) throws -> [String: Any] {
  guard let row = windowRows(pid: pid).first(where: { $0["window_id"] as? Int == wid }) else {
    try fail("target window no longer belongs to the requested pid")
  }
  return row
}
func axElement(_ e: AXUIElement, _ name: String) -> AXUIElement? {
  guard let value = attr(e, name), CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
  return (value as! AXUIElement)
}
// The JSONL helper does not run an AppKit event loop. NSWorkspace's cached
// frontmost application and NSRunningApplication.isActive can therefore stay
// stale after another app activates. Ask Accessibility for the live owner.
func focusedApplication() -> AXUIElement? {
  guard AXIsProcessTrusted() else { return nil }
  let system = AXUIElementCreateSystemWide()
  AXUIElementSetMessagingTimeout(system, 0.15)
  return axElement(system, kAXFocusedApplicationAttribute)
}
func axPID(_ e: AXUIElement?) -> Int? {
  guard let e = e else { return nil }
  var pid: pid_t = 0
  return AXUIElementGetPid(e, &pid) == .success && pid > 0 ? Int(pid) : nil
}
func operatorMayUseWindow(pid: Int, window: Int) -> Bool {
  guard let app = focusedApplication(), let focusedPID = axPID(app) else { return true }
  guard focusedPID == pid else { return false }
  AXUIElementSetMessagingTimeout(app, 0.1)
  guard let focused = axElement(app, kAXFocusedWindowAttribute), axPID(focused) == pid else { return true }
  AXUIElementSetMessagingTimeout(focused, 0.1)
  let nativeID = (attr(focused, "AXWindowNumber") as? NSNumber)?.intValue ?? 0
  if nativeID == window { return true }
  let rect = axPoint(focused).flatMap { point in axSize(focused).map { CGRect(origin: point, size: $0) } }
  let candidates = windowRows(pid: pid).map {
    WindowIdentity(pid: pid, nativeID: $0["window_id"] as? Int, bounds: windowRect($0))
  }
  let identity = WindowIdentity(pid: pid, nativeID: nativeID > 0 ? nativeID : nil, bounds: rect)
  return focusMayReachWindow(window, focused: identity, candidates: candidates)
}
func containingWindow(_ e: AXUIElement) -> AXUIElement? {
  var current: AXUIElement? = e
  var visited: [AXUIElement] = []
  for _ in 0..<30 {
    guard let node = current, !visited.contains(where: { CFEqual($0, node) }) else { return nil }
    visited.append(node)
    let role = axString(node, kAXRoleAttribute)
    // The nearest container matters: an attached sheet must not be treated
    // as permission to send a key to its underlying application window.
    if role == kAXSheetRole || role == kAXWindowRole { return node }
    if role == kAXApplicationRole { break }
    current = axElement(node, kAXParentAttribute)
  }
  return axElement(e, kAXWindowAttribute)
}
struct LiveFocus {
  let pid: Int?
  let window: AXUIElement?
  let element: AXUIElement?
  init() {
    let app = focusedApplication()
    pid = axPID(app)
    if let app = app {
      AXUIElementSetMessagingTimeout(app, 0.15)
      element = axElement(app, kAXFocusedUIElementAttribute)
      window = element.flatMap { containingWindow($0) } ?? axElement(app, kAXFocusedWindowAttribute)
    } else {
      element = nil
      window = nil
    }
  }
  func matches(_ pid: Int, _ requested: AXUIElement) -> Bool {
    return self.pid == pid && window.map { CFEqual($0, requested) } == true
  }
  func diagnostics(_ pid: Int, _ requested: AXUIElement?) -> [String: Any] {
    var result: [String: Any] = [
      "requested_window_focused": requested.map { matches(pid, $0) } ?? false,
      "focus_available": self.pid != nil && window != nil,
    ]
    if let owner = self.pid { result["focused_pid"] = owner }
    if let window = window {
      result["focused_window_title"] = axString(window, kAXTitleAttribute)
      result["focused_window_role"] = axString(window, kAXRoleAttribute)
    }
    return result
  }
}
func axWindow(_ pid: Int, _ row: [String: Any]) throws -> AXUIElement {
  guard AXIsProcessTrusted() else {
    try fail(
      "Accessibility permission is not granted to this native helper; no prompt was requested")
  }
  let app = AXUIElementCreateApplication(pid_t(pid))
  AXUIElementSetMessagingTimeout(app, 0.15)
  var pending = (attr(app, kAXWindowsAttribute) as? [AXUIElement] ?? []).map { ($0, 0) }
  if let focused = axElement(app, kAXFocusedWindowAttribute) { pending.append((focused, 0)) }
  let deadline = Date().addingTimeInterval(0.5)
  var candidates: [AXUIElement] = []
  // Sheets need not appear in AXWindows. Enumerate only window/sheet edges,
  // not arbitrary controls, with bounded depth, count, time and exact ownership.
  while !pending.isEmpty {
    guard candidates.count < 64, Date() < deadline else {
      try fail("AX window/sheet inventory incomplete; refusing another window")
    }
    let (node, depth) = pending.removeLast()
    if candidates.contains(where: { CFEqual($0, node) }) { continue }
    guard axPID(node) == pid else { continue }
    AXUIElementSetMessagingTimeout(node, 0.1)
    candidates.append(node)
    if depth < 4 {
      let children = attr(node, kAXChildrenAttribute) as? [AXUIElement] ?? []
      guard children.count <= 64 else { try fail("AX window/sheet inventory incomplete") }
      pending += children.filter {
        [kAXSheetRole, kAXWindowRole].contains(axString($0, kAXRoleAttribute))
      }.map { ($0, depth + 1) }
    }
  }
  // An exhausted search cannot establish uniqueness among unseen candidates.
  guard pending.isEmpty else {
    try fail("AX window/sheet inventory incomplete; refusing another window")
  }
  let target = windowRect(row)
  let identities = candidates.map { e in
    let rect = axPoint(e).flatMap { point in axSize(e).map { CGRect(origin: point, size: $0) } }
    // Some applications expose a native number through the public AX attribute
    // query API. Missing attributes fall back to unique process + geometry.
    return WindowIdentity(pid: axPID(e) ?? -1, nativeID: (attr(e, "AXWindowNumber") as? NSNumber)?.intValue, bounds: rect)
  }
  let identity = WindowIdentity(pid: pid, nativeID: row["window_id"] as? Int, bounds: target)
  let matchedIndex = matchingWindow(identity, identities)
    ?? (candidates.count == 1 && axString(candidates[0], kAXRoleAttribute) == kAXWindowRole ? 0 : nil)
  guard let index = matchedIndex else {
    let geometry = candidates.map { e in
      "\(axString(e, kAXRoleAttribute)): \(String(describing: axPoint(e))) / \(String(describing: axSize(e)))"
    }.joined(separator: "; ")
    try fail(
      "exact AX window/sheet is unavailable or ambiguous (candidates: \(candidates.count), requested: \(target), inventory: \(geometry)); refusing another window"
    )
  }
  return candidates[index]
}
struct Snapshot {
  let id: String
  let pid: Int
  let wid: Int
  let elements: [AXUIElement]
  let rows: [[String: Any]]
  let capture: CGSize?
  let rect: CGRect
}
var snapshots: [String: Snapshot] = [:]
var snapshotOrder: [String] = []
var executingBatch = false
var shareable: SCShareableContent?
var shareableAt = Date.distantPast
func key(_ session: String, _ pid: Int, _ wid: Int) -> String { return "\(session):\(pid):\(wid)" }
func session(_ args: [String: Any]) -> String { return args["session"] as? String ?? "default" }
func putSnapshot(_ k: String, _ snap: Snapshot) {
  snapshots[k] = snap
  snapshotOrder.removeAll { $0 == k }
  snapshotOrder.append(k)
  while snapshotOrder.count > 32 { snapshots.removeValue(forKey: snapshotOrder.removeFirst()) }
}
func getContent(force: Bool = false) throws -> SCShareableContent {
  if !force, let cached = shareable, Date().timeIntervalSince(shareableAt) < 2 { return cached }
  let semaphore = DispatchSemaphore(value: 0)
  var result: SCShareableContent?
  var failure: Error?
  SCShareableContent.getExcludingDesktopWindows(true, onScreenWindowsOnly: false) {
    content, error in
    result = content
    failure = error
    semaphore.signal()
  }
  guard semaphore.wait(timeout: .now() + 5) == .success else {
    try fail("ScreenCaptureKit window inventory timed out")
  }
  if let error = failure {
    try fail("ScreenCaptureKit inventory failed: \(error.localizedDescription)")
  }
  guard let content = result else { try fail("ScreenCaptureKit inventory returned no content") }
  shareable = content
  shareableAt = Date()
  return content
}
func captureRedactedWindowCGImage(
  _ pid: Int,
  _ wid: Int,
  maxImageDimension: Int,
  policy: [String: Any]
) throws -> (CGImage, CGRect, Int, Double) {
  guard CGPreflightScreenCaptureAccess() else {
    try fail(
      "Screen Recording permission is not granted to this native helper; no prompt was requested")
  }
  let blockedURLs = policy["blocked_urls"] as? [String] ?? []
  func checkTarget(_ row: [String: Any]) throws -> [String] {
    try requireAllowedBundle(pid: pid, policy)
    guard !blockedURLs.isEmpty else { return [] }
    return try requireAllowedBrowserURL(
      pid, try? axWindow(pid, row), row["title"] as? String ?? "", policy, requireKnownURL: true)
  }
  let row = try exactWindow(pid, wid)
  let liveRect = windowRect(row)
  let before = try checkTarget(row)
  var content = try getContent()
  if !content.windows.contains(where: {
    $0.windowID == CGWindowID(wid) && $0.owningApplication?.processID == pid_t(pid)
      && $0.frame == liveRect
  }) {
    content = try getContent(force: true)
  }
  guard
    let window = content.windows.first(where: {
      $0.windowID == CGWindowID(wid) && $0.owningApplication?.processID == pid_t(pid)
    })
  else { try fail("window absent from ScreenCaptureKit inventory") }
  let filter = SCContentFilter(desktopIndependentWindow: window)
  let config = SCStreamConfiguration()
  let scale = Double(filter.pointPixelScale)
  let maximum =
    maxImageDimension > 0
    ? Double(maxImageDimension) : max(window.frame.width, window.frame.height) * scale
  let ratio = min(1, maximum / max(window.frame.width * scale, window.frame.height * scale))
  config.width = max(1, Int((window.frame.width * scale * ratio).rounded()))
  config.height = max(1, Int((window.frame.height * scale * ratio).rounded()))
  config.showsCursor = false
  config.ignoreShadowsSingleWindow = true
  let semaphore = DispatchSemaphore(value: 0)
  var result: CGImage?
  var failure: Error?
  SCScreenshotManager.captureImage(contentFilter: filter, configuration: config) { image, error in
    result = image
    failure = error
    semaphore.signal()
  }
  guard semaphore.wait(timeout: .now() + 5) == .success else {
    try fail("ScreenCaptureKit screenshot timed out")
  }
  if let error = failure {
    try fail("ScreenCaptureKit screenshot failed: \(error.localizedDescription)")
  }
  guard let rawImage = result else { try fail("ScreenCaptureKit returned no screenshot") }
  guard before == (try checkTarget(exactWindow(pid, wid))) else {
    try fail("url_changed: the browser window changed during capture")
  }
  let redactions = collectPixelRedactionRects(
    targetPID: pid, targetWindowID: wid, windowRect: window.frame, blockedURLs: blockedURLs, isolatedWindow: true)
  guard let image = redactCGImageIfNeeded(rawImage, windowRect: window.frame, redactions: redactions) else {
    try fail("Could not redact this screenshot")
  }
  return (image, window.frame, redactions.count, scale)
}

func encodeCGImageToFile(
  _ image: CGImage,
  outFile: String,
  format: String
) throws {
  guard ["png", "jpeg"].contains(format) else { try fail("image_format must be png or jpeg") }
  let url = URL(fileURLWithPath: outFile)
  try FileManager.default.createDirectory(
    at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
  guard
    let dest = CGImageDestinationCreateWithURL(
      url as CFURL, (format == "jpeg" ? UTType.jpeg : UTType.png).identifier as CFString, 1, nil)
  else { try fail("cannot create screenshot destination") }
  let properties: CFDictionary? =
    format == "jpeg"
    ? [kCGImageDestinationLossyCompressionQuality: 0.9] as CFDictionary : nil
  CGImageDestinationAddImage(dest, image, properties)
  guard CGImageDestinationFinalize(dest) else { try fail("cannot encode screenshot") }
}

func screenshot(
  _ pid: Int, _ wid: Int, _ args: [String: Any], marksRows: [[String: Any]] = []
) throws -> (String, CGSize, Int, [[String: Any]]) {
  let requested = (args["max_image_dimension"] as? Int) ?? 1920
  var (image, windowFrame, redactionCount, _) = try captureRedactedWindowCGImage(
    pid, wid, maxImageDimension: requested, policy: args)
  var marks: [[String: Any]] = []
  if args["include_marks"] as? Bool == true && !marksRows.isEmpty {
    let (annotated, mapped) = drawSetOfMarksOverlay(
      on: image, elements: marksRows, windowRect: windowFrame)
    image = annotated
    marks = mapped
  }
  let format = args["image_format"] as? String ?? "png"
  let output =
    (args["screenshot_out_file"] as? String) ?? NSTemporaryDirectory()
    + "kageha-native-\(getpid())-\(wid).\(format == "jpeg" ? "jpg" : "png")"
  try encodeCGImageToFile(image, outFile: output, format: format)
  return (output, CGSize(width: image.width, height: image.height), redactionCount, marks)
}
struct BaselineSnapshot {
  let id: String
  let rows: [[String: Any]]
}
var baselineRows: [String: BaselineSnapshot] = [:]
var baselineOrder: [String] = []
func putBaseline(_ k: String, _ id: String, _ rows: [[String: Any]]) {
  baselineRows[k] = BaselineSnapshot(id: id, rows: rows)
  baselineOrder.removeAll { $0 == k }
  baselineOrder.append(k)
  while baselineOrder.count > 32 { baselineRows.removeValue(forKey: baselineOrder.removeFirst()) }
}
func rowSignature(_ row: [String: Any]) -> String {
  let role = row["role"] as? String ?? ""
  let label = row["label"] as? String ?? ""
  let depth = row["depth"] as? Int ?? 0
  let menubar = (row["menubar"] as? Bool) == true ? "m" : "w"
  return "\(menubar):\(depth):\(role):\(label)"
}
func rowChanged(_ oldRow: [String: Any], _ newRow: [String: Any]) -> Bool {
  if (oldRow["role"] as? String) != (newRow["role"] as? String) { return true }
  if (oldRow["label"] as? String) != (newRow["label"] as? String) { return true }
  if (oldRow["enabled"] as? Bool) != (newRow["enabled"] as? Bool) { return true }
  if (oldRow["focused"] as? Bool) != (newRow["focused"] as? Bool) { return true }
  if (oldRow["settable"] as? Bool) != (newRow["settable"] as? Bool) { return true }
  if "\(oldRow["value"] ?? "")" != "\(newRow["value"] ?? "")" { return true }
  let oldActions = oldRow["actions"] as? [String] ?? []
  let newActions = newRow["actions"] as? [String] ?? []
  if oldActions != newActions { return true }
  let ob = oldRow["bounds"] as? [String: Double]
  let nb = newRow["bounds"] as? [String: Double]
  if ob?["x"] != nb?["x"] || ob?["y"] != nb?["y"] || ob?["width"] != nb?["width"] || ob?["height"] != nb?["height"] {
    return true
  }
  return false
}
func formatDiffTag(_ row: [String: Any]) -> String {
  let tok = row["element_token"] as? String ?? ""
  let role = row["role"] as? String ?? ""
  let label = row["label"] as? String ?? ""
  let val = row["value"].map { " value=\($0)" } ?? ""
  let focus = (row["focused"] as? Bool == true) ? " [focused]" : ""
  return "[\(tok)] \(role) \"\(label)\"\(val)\(focus)"
}
func computeAxDiff(_ baseline: BaselineSnapshot, _ currentRows: [[String: Any]]) -> ([[String: Any]], [String: Any]) {
  var oldBySig: [String: [[String: Any]]] = [:]
  for r in baseline.rows { oldBySig[rowSignature(r), default: []].append(r) }
  var outElements: [[String: Any]] = []
  var diffLines: [String] = []
  var added = 0
  var updated = 0
  var unchanged = 0
  for r in currentRows {
    let sig = rowSignature(r)
    if var matches = oldBySig[sig], !matches.isEmpty {
      let prev = matches.removeFirst()
      oldBySig[sig] = matches
      if rowChanged(prev, r) {
        updated += 1
        var copy = r
        copy["diff_status"] = "updated"
        outElements.append(copy)
        diffLines.append("~ " + formatDiffTag(r))
      } else {
        unchanged += 1
        let actions = r["actions"] as? [String] ?? []
        let interactive = !actions.isEmpty || (r["settable"] as? Bool == true) || (r["focused"] as? Bool == true)
        if interactive {
          var stub: [String: Any] = [
            "element_index": r["element_index"] ?? 0,
            "element_token": r["element_token"] ?? "",
            "role": r["role"] ?? "",
            "label": r["label"] ?? "",
            "unchanged": true,
          ]
          if let b = r["bounds"] { stub["bounds"] = b }
          outElements.append(stub)
        }
      }
    } else {
      added += 1
      var copy = r
      copy["diff_status"] = "added"
      outElements.append(copy)
      diffLines.append("+ " + formatDiffTag(r))
    }
  }
  var removed = 0
  for (_, leftovers) in oldBySig {
    for r in leftovers {
      removed += 1
      if diffLines.count < 80 {
        diffLines.append("- " + formatDiffTag(r))
      }
    }
  }
  if unchanged > 0 {
    diffLines.append("= \(unchanged) unchanged")
  }
  let meta: [String: Any] = [
    "is_diff": true,
    "baseline_snapshot_id": baseline.id,
    "added": added,
    "updated": updated,
    "removed": removed,
    "unchanged": unchanged,
    "lines": diffLines,
  ]
  return (outElements, meta)
}
func walk(_ roots: [(AXUIElement, Bool)], _ cap: Int, _ deadline: Date, _ sid: String) -> (
  [AXUIElement], [[String: Any]], Bool
) {
  var elements: [AXUIElement] = []
  var rows: [[String: Any]] = []
  var truncated = false
  // Prioritize window chrome/controls over deep document subtrees (e.g. AXWebArea/AXTable)
  // so toolbars and primary actions are indexed even on dense documents.
  var chromePending: [(AXUIElement, Int, Int?, Bool)] = []
  var contentPending: [(AXUIElement, Int, Int?, Bool)] = []
  for (root, fromMenubar) in roots.reversed() {
    chromePending.append((root, 0, nil, fromMenubar))
  }
  var visited: [CFHashCode: [AXUIElement]] = [:]
  let names =
    [
      kAXRoleAttribute, kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute,
      kAXEnabledAttribute, kAXSubroleAttribute, kAXHelpAttribute, kAXFocusedAttribute,
      kAXPositionAttribute, kAXSizeAttribute, kAXChildrenAttribute,
    ] as CFArray
  while !chromePending.isEmpty || !contentPending.isEmpty {
    let (element, depth, parent, fromMenubar) =
      !chromePending.isEmpty ? chromePending.removeLast() : contentPending.removeLast()
    if elements.count >= cap || Date() > deadline {
      truncated = true
      break
    }
    let identity = CFHash(element)
    if (visited[identity] ?? []).contains(where: { CFEqual($0, element) }) { continue }
    visited[identity, default: []].append(element)
    AXUIElementSetMessagingTimeout(element, 0.1)
    var raw: CFArray?
    let success = AXUIElementCopyMultipleAttributeValues(element, names, [], &raw) == .success
    let values = success ? (raw as? [Any] ?? []) : []
    func value(_ index: Int) -> Any? { return values.count > index ? values[index] : nil }
    let role = value(0) as? String ?? axString(element, kAXRoleAttribute)
    let subrole = value(5) as? String ?? ""
    let secure = role.lowercased().contains("secure") || subrole.lowercased().contains("secure")
    let label = (value(1) as? String).flatMap { $0.isEmpty ? nil : $0 } ?? value(2) as? String ?? ""
    let index = elements.count
    var row: [String: Any] = [
      "element_index": index, "element_token": "\(sid):\(index)", "role": role,
      "label": secure ? "[secure control]" : label, "depth": depth,
    ]
    if fromMenubar { row["menubar"] = true }
    if let parent = parent { row["parent_index"] = parent }
    if let enabled = value(4) as? Bool { row["enabled"] = enabled }
    let isFocused = value(7) as? Bool == true
    if let focused = value(7) as? Bool { row["focused"] = focused }
    if shouldFetchSettableAttribute(role: role, focused: isFocused) {
      var settable = DarwinBoolean(false)
      if AXUIElementIsAttributeSettable(element, kAXValueAttribute as CFString, &settable) == .success {
        row["settable"] = settable.boolValue
      }
    }
    if !secure, let value = value(3), value is String || value is NSNumber { row["value"] = value }
    let position = success ? pointValue(value(8) as CFTypeRef?) : axPoint(element)
    let dimensions = success ? sizeValue(value(9) as CFTypeRef?) : axSize(element)
    if let position = position, let dimensions = dimensions {
      row["bounds"] = bounds(CGRect(origin: position, size: dimensions))
    }
    if shouldFetchActionNames(role: role, focused: isFocused) {
      var actions: CFArray?
      if AXUIElementCopyActionNames(element, &actions) == .success {
        row["actions"] = actions as? [String] ?? []
      }
    }
    elements.append(element)
    rows.append(row)
    let skipAppleSubmenu = fromMenubar && depth == 1 && label == "Apple"
    let children =
      skipAppleSubmenu
      ? nil
      : (success
        ? value(10) as? [AXUIElement] : attr(element, kAXChildrenAttribute) as? [AXUIElement])
    let heavySubtree = role == "AXWebArea" || ((role == kAXTableRole || role == kAXOutlineRole || role == kAXListRole) && (children?.count ?? 0) > 24)
    if depth < 25, let children = children {
      for child in children.reversed() {
        let entry = (child, depth + 1, Optional(index), fromMenubar)
        if heavySubtree { contentPending.append(entry) } else { chromePending.append(entry) }
      }
    }
  }
  return (elements, rows, truncated)
}
func state(_ args: [String: Any]) throws -> [String: Any] {
  let started = Date()
  let pid = try integer(args, "pid")
  try requireAllowedBundle(pid: pid, args)
  var wid = try integer(args, "window_id")
  var selectedRow = try? exactWindow(pid, wid)
  let focus = LiveFocus()
  let app = AXUIElementCreateApplication(pid_t(pid))
  let manualAxEnabled = ManualAXManager.shared.ensure(pid: pid, appElement: app)
  WindowEventObserver.shared.ensureObserving(pid: pid)
  let elementWindow = axElement(app, kAXFocusedUIElementAttribute).flatMap { containingWindow($0) }
  let appWindow =
    elementWindow.map { axString($0, kAXRoleAttribute) == kAXSheetRole } == true
    ? elementWindow : (axElement(app, kAXFocusedWindowAttribute) ?? elementWindow)
  if args["follow_focus"] as? Bool == true,
    let focused = appWindow, let point = axPoint(focused), let size = axSize(focused)
  {
    let title = axString(focused, kAXTitleAttribute)
    let matches = windowRows(pid: pid).filter { candidate in
      let rect = windowRect(candidate)
      return abs(rect.minX - point.x) < 2 && abs(rect.minY - point.y) < 2
        && abs(rect.width - size.width) < 2 && abs(rect.height - size.height) < 2
        && ((candidate["title"] as? String ?? "").isEmpty || title.isEmpty
          || candidate["title"] as? String == title)
    }
    if matches.count == 1, let selected = matches.first {
      selectedRow = selected
      wid = selected["window_id"] as! Int
    }
  }
  guard let row = selectedRow else {
    try fail("target window no longer belongs to the requested pid")
  }
  var timings: [String: Double] = ["resolve_ms": Date().timeIntervalSince(started) * 1000]
  let focusStarted = Date()
  let ax = args["include_accessibility_tree"] as? Bool ?? true
  let pixels = (args["include_screenshot"] as? Bool ?? true) || args["screenshot_out_file"] != nil
  guard ax || pixels else { try fail("observation must request AX or pixels") }
  let sid = try string(args, "native_snapshot_id")
  let k = key(session(args), pid, wid)
  if ax { snapshots.removeValue(forKey: k) }
  let rect = windowRect(row)
  var output: [String: Any] = [
    "ok": true, "pid": pid, "window_id": wid, "bundle_id": bundleID(for: pid) ?? "",
    "bounds": row["bounds"]!, "display": displayMetadata(for: rect),
    "window_title": row["title"]!, "snapshot_id": sid,
    "manual_ax_enabled": manualAxEnabled,
  ]
  let axEvents = WindowEventObserver.shared.drainEvents(pid: pid)
  if !axEvents.isEmpty { output["ax_events"] = axEvents }
  var elements: [AXUIElement] = []
  var rawRows: [[String: Any]] = []
  let requestedWindow = ax ? try axWindow(pid, row) : nil
  if let window = requestedWindow, (output["window_title"] as? String ?? "").isEmpty {
    // CGWindow titles may be redacted without Screen Recording permission.
    // We already resolved this exact AX window; its public title is available.
    output["window_title"] = axString(window, kAXTitleAttribute)
  }
  try requireAllowedBrowserURL(pid, requestedWindow, output["window_title"] as? String ?? "", args)
  if ax { output["focus"] = focus.diagnostics(pid, requestedWindow) }
  timings["focus_ms"] = Date().timeIntervalSince(focusStarted) * 1000
  let axStarted = Date()
  var finalRows: [[String: Any]] = []
  if ax, let window = requestedWindow {
    // Omit unsupported attributes: absence must never imply a saved document.
    if let edited = attr(window, kAXEditedAttribute),
      CFGetTypeID(edited) == CFBooleanGetTypeID()
    {
      output["document_edited"] = edited as! Bool
    }
    let cap = max(1, min(2000, (args["max_elements"] as? Int) ?? 400))
    let timeout = max(100, min(5000, (args["timeout_ms"] as? Int) ?? 650))
    var truncated = false
    var roots: [(AXUIElement, Bool)] = [(window, false)]
    if args["include_menubar"] as? Bool == true,
      let menubar = axElement(app, kAXMenuBarAttribute)
    {
      roots.append((menubar, true))
    }
    (elements, rawRows, truncated) = walk(
      roots, cap, Date().addingTimeInterval(Double(timeout) / 1000), sid)
    let shouldCondense = args["condense"] as? Bool != false
    finalRows = shouldCondense ? condenseWalkedRows(rawRows) : rawRows
    let disableDiff = args["disable_diff"] as? Bool == true
    output["valid_element_tokens"] = rawRows.compactMap { $0["element_token"] as? String }
    output["raw_element_count"] = rawRows.count
    output["condensed"] = shouldCondense
    if !disableDiff, let prev = baselineRows[k] {
      let (diffElements, diffMeta) = computeAxDiff(prev, finalRows)
      output["elements"] = diffElements
      output["diff"] = diffMeta
      output["is_diff"] = true
    } else {
      output["elements"] = finalRows
      output["is_diff"] = false
    }
    output["total_elements"] = finalRows.count
    output["truncated"] = truncated
    output["elements_complete"] = !truncated
    putBaseline(k, sid, finalRows)

  }
  timings["ax_ms"] = Date().timeIntervalSince(axStarted) * 1000
  var capture: CGSize?
  let pixelsStarted = Date()
  if pixels {
    let (path, size, redactionCount, marks) = try screenshot(pid, wid, args, marksRows: finalRows)
    output["screenshot_file_path"] = path
    output["screenshot_width"] = size.width
    output["screenshot_height"] = size.height
    output["redacted_regions"] = redactionCount
    if !marks.isEmpty {
      output["marks"] = marks
    }
    capture = size
  }
  timings["pixels_ms"] = Date().timeIntervalSince(pixelsStarted) * 1000
  if ax {
    putSnapshot(
      k,
      Snapshot(
        id: sid, pid: pid, wid: wid, elements: elements, rows: rawRows, capture: capture,
        rect: rect))
  } else if let existing = snapshots[k] {
    putSnapshot(
      k,
      Snapshot(
        id: existing.id, pid: pid, wid: wid, elements: existing.elements, rows: existing.rows,
        capture: capture, rect: rect))
  } else {
    putSnapshot(
      k,
      Snapshot(
        id: sid, pid: pid, wid: wid, elements: [], rows: [], capture: capture, rect: rect
      ))
  }
  timings["native_ms"] = Date().timeIntervalSince(started) * 1000
  output["timing"] = timings
  return output
}
func targetElement(_ args: [String: Any]) throws -> AXUIElement {
  let pid = try integer(args, "pid")
  let wid = try integer(args, "window_id")
  let k = key(session(args), pid, wid)
  guard let snapshot = snapshots[k] else {
    try fail("stale observation: observe this window first")
  }
  var index: Int
  if let token = args["element_token"] as? String {
    let prefix = snapshot.id + ":"
    guard token.hasPrefix(prefix), let parsed = Int(token.dropFirst(prefix.count)) else {
      try fail("stale element token")
    }
    index = parsed
    if let supplied = args["element_index"] as? Int, supplied != index {
      try fail("element token/index mismatch")
    }
  } else {
    try fail("element_token is required for native indexed actions")
  }
  guard snapshot.elements.indices.contains(index) else { try fail("element token is absent") }
  let row = try exactWindow(pid, wid)
  let element = snapshot.elements[index]
  if args["background_only"] as? Bool == true {
    let requested = try axWindow(pid, row)
    guard axPID(element) == pid, let owner = containingWindow(element), CFEqual(owner, requested)
    else { try fail("observed control no longer belongs to the background window") }
  }
  guard attr(element, kAXEnabledAttribute) as? Bool != false else { try fail("observed control is disabled") }
  return element
}
func requireNotSecure(_ e: AXUIElement) throws {
  var current: AXUIElement? = e
  for _ in 0..<30 {
    guard let node = current else { return }
    let role = axString(node, kAXRoleAttribute)
    if role.lowercased().contains("secure")
      || axString(node, kAXSubroleAttribute).lowercased().contains("secure")
    {
      try fail("secure text fields require human input")
    }
    if role == "AXApplication" { return }
    if let parent = attr(node, kAXParentAttribute), CFGetTypeID(parent) == AXUIElementGetTypeID() {
      current = (parent as! AXUIElement)
    } else {
      return
    }
  }
}
func isInsideWebArea(_ e: AXUIElement) -> Bool {
  var current: AXUIElement? = e
  for _ in 0..<30 {
    guard let node = current else { return false }
    let role = axString(node, kAXRoleAttribute)
    if role == "AXWebArea" { return true }
    if role == "AXApplication" { return false }
    if let parent = attr(node, kAXParentAttribute), CFGetTypeID(parent) == AXUIElementGetTypeID() {
      current = (parent as! AXUIElement)
    } else {
      return false
    }
  }
  return false
}
func ensureWindowFocused(_ pid: Int, _ row: [String: Any], backgroundOnly: Bool = false) throws {
  let requested = try axWindow(pid, row)
  if LiveFocus().matches(pid, requested) { return }
  if backgroundOnly {
    try fail("background_only forbids changing window focus")
  }
  guard let app = NSRunningApplication(processIdentifier: pid_t(pid)), !app.isTerminated else {
    try fail("target application no longer runs")
  }
  guard app.activate(options: [.activateIgnoringOtherApps]) else {
    try fail("native activation was refused")
  }
  _ = AXUIElementSetAttributeValue(
    AXUIElementCreateApplication(pid_t(pid)), kAXFrontmostAttribute as CFString, kCFBooleanTrue)
  _ = AXUIElementSetAttributeValue(requested, kAXMainAttribute as CFString, kCFBooleanTrue)
  _ = AXUIElementSetAttributeValue(requested, kAXFocusedAttribute as CFString, kCFBooleanTrue)
  _ = AXUIElementPerformAction(requested, kAXRaiseAction as CFString)
  let deadline = Date().addingTimeInterval(0.6)
  while Date() < deadline && !LiveFocus().matches(pid, requested) {
    RunLoop.current.run(until: Date().addingTimeInterval(0.02))
  }
  guard LiveFocus().matches(pid, requested) else {
    try fail("could not focus target window")
  }
}
func focusElementForTyping(_ e: AXUIElement, pid: Int, wid: Int, row: [String: Any]) throws {
  _ = AXUIElementSetAttributeValue(e, kAXFocusedAttribute as CFString, kCFBooleanTrue)
  let alreadyFocused = LiveFocus().element.map { CFEqual($0, e) } == true
  if !alreadyFocused || isInsideWebArea(e) {
    if let p = axPoint(e), let s = axSize(e), s.width > 0, s.height > 0 {
      let center = CGPoint(x: p.x + s.width / 2, y: p.y + s.height / 2)
      if windowRect(row).contains(center) {
        let evNum = HeldInputTracker.shared.nextMouseEventNumber()
        try postMouse(.mouseMoved, center, pid, wid, .left, 1, true)
        Thread.sleep(forTimeInterval: 0.015)
        try postMouse(.leftMouseDown, center, pid, wid, .left, 1, true, eventNumber: evNum)
        Thread.sleep(forTimeInterval: 0.025)
        try postMouse(.leftMouseUp, center, pid, wid, .left, 1, true, eventNumber: evNum)
        Thread.sleep(forTimeInterval: 0.03)
      }
    }
  }
}
func postSyntheticKey(_ code: CGKeyCode, flags: CGEventFlags = [], pid: Int, foreground: Bool) throws {
  for down in [true, false] {
    if down { try checkIntervention() }
    guard let ev = CGEvent(keyboardEventSource: foreground ? controlledEventSource : nil, virtualKey: code, keyDown: down) else {
      try fail("cannot create keyboard event")
    }
    ev.setIntegerValueField(.eventSourceUnixProcessID, value: Int64(getpid()))
    ev.flags = down ? flags : []
    if foreground { ev.post(tap: .cghidEventTap) } else { ev.postToPid(pid_t(pid)) }
    if down { Thread.sleep(forTimeInterval: 0.012) }
  }
}
func typeUnicodeText(_ text: String, pid: Int, foreground: Bool) throws {
  var buf: [UniChar] = []
  func flushBuf() throws {
    guard !buf.isEmpty else { return }
    var idx = 0
    while idx < buf.count {
      try checkIntervention()
      let end = min(buf.count, idx + 16)
      let slice = Array(buf[idx..<end])
      for down in [true, false] {
        guard let ev = CGEvent(keyboardEventSource: foreground ? controlledEventSource : nil, virtualKey: 0, keyDown: down) else {
          try fail("cannot create unicode keyboard event")
        }
        ev.setIntegerValueField(.eventSourceUnixProcessID, value: Int64(getpid()))
        ev.flags = []
        slice.withUnsafeBufferPointer { ptr in
          if let base = ptr.baseAddress {
            ev.keyboardSetUnicodeString(stringLength: slice.count, unicodeString: base)
          }
        }
        if foreground { ev.post(tap: .cghidEventTap) } else { ev.postToPid(pid_t(pid)) }
      }
      idx = end
      Thread.sleep(forTimeInterval: 0.008)
    }
    buf.removeAll(keepingCapacity: true)
  }
  for scalar in text.unicodeScalars {
    if scalar == "\n" || scalar == "\r" {
      try flushBuf()
      try postSyntheticKey(36, pid: pid, foreground: foreground)
    } else if scalar == "\t" {
      try flushBuf()
      try postSyntheticKey(48, pid: pid, foreground: foreground)
    } else {
      for unit in String(scalar).utf16 { buf.append(unit) }
    }
  }
  try flushBuf()
}
func performed(_ code: AXError) throws {
  guard code == .success else { try fail("accessibility action failed with code \(code.rawValue)") }
}
func performNativeMutation(_ element: AXUIElement, _ send: () -> AXError) throws {
  try checkIntervention()
  // Snapshot traversal uses 100 ms read timeouts. AXPress includes application
  // processing/animation and must not inherit that much shorter read budget.
  // Configure once, send once, and keep any in-flight error uncertain.
  guard AXUIElementSetMessagingTimeout(element, 1.0) == .success else {
    throw NativeFailure(message: "cannot configure native action timeout", executionPhase: "not_dispatched")
  }
  defer { AXUIElementSetMessagingTimeout(element, 0.1) }
  try checkIntervention()
  try performed(send())
}
func coordinate(_ args: [String: Any], _ x: String = "x", _ y: String = "y") throws -> CGPoint {
  let pid = try integer(args, "pid")
  let wid = try integer(args, "window_id")
  let row = try exactWindow(pid, wid)
  let rect = windowRect(row)
  guard row["is_on_screen"] as? Bool == true else {
    try fail("coordinate input requires an on-screen window")
  }
  guard let snap = snapshots[key(session(args), pid, wid)] else {
    try fail("window must be observed before coordinate input")
  }
  let size = snap.capture ?? CGSize(width: rect.width, height: rect.height)
  guard snap.rect == rect else {
    try fail("window geometry changed; observe again before coordinate input")
  }
  let px = try finite(args, x)
  let py = try finite(args, y)
  guard px >= 0, py >= 0, px < Double(size.width), py < Double(size.height) else {
    try fail("coordinates are outside the observed window")
  }
  return CGPoint(
    x: rect.minX + px * rect.width / size.width, y: rect.minY + py * rect.height / size.height)
}
// Keep synthetic foreground modifiers/buttons separate from physical input.
let controlledEventSource = CGEventSource(stateID: .privateState)

// Foreground delivery is an explicit mode. Check exact focus and which
// window would receive a mouse-down at each point.
func requireWindowPoint(_ point: CGPoint, _ pid: Int, _ wid: Int) throws {
  let row = try exactWindow(pid, wid)
  guard row["is_on_screen"] as? Bool == true, windowRect(row).contains(point) else {
    try fail("requested mouse point is not visible")
  }
}
func requireForegroundPoint(_ point: CGPoint, _ pid: Int, _ wid: Int) throws {
  let row = try exactWindow(pid, wid)
  guard row["is_on_screen"] as? Bool == true, windowRect(row).contains(point) else {
    try fail("requested mouse point is not visible")
  }
  // AppKit needs its application singleton on the native helper's main thread.
  guard Thread.isMainThread else { try fail("foreground mouse hit-testing requires the native main thread") }
  try ensureWindowFocused(pid, row)
  // AppKit uses a bottom-left screen origin. Its hit test accounts for
  // click-through overlays and transparent regions in the window stack.
  let screenPoint = NSPoint(x: point.x, y: CGDisplayBounds(CGMainDisplayID()).height - point.y)
  let hit = MainActor.assumeIsolated {
    _ = NSApplication.shared
    return NSWindow.windowNumber(at: screenPoint, belowWindowWithWindowNumber: 0)
  }
  guard hit > 0 else { try fail("requested mouse point is not visible") }
  guard hit == wid else { try fail("another window obscures the requested mouse point") }
}
func postMouse(_ type: CGEventType, _ point: CGPoint, _ pid: Int, _ wid: Int, _ button: CGMouseButton = .left, _ count: Int = 1, _ foreground: Bool = false, eventNumber: Int = 0) throws {
  let releasing = type == .leftMouseUp || type == .rightMouseUp || type == .otherMouseUp
  // Release an already-started foreground gesture even if focus/window changes.
  if !releasing {try checkIntervention()}
  let event: CGEvent
  if foreground {
    if !releasing { try requireForegroundPoint(point, pid, wid) }
    guard let mouse = CGEvent(mouseEventSource: controlledEventSource, mouseType: type,
      mouseCursorPosition: point, mouseButton: button) else { try fail("cannot create foreground mouse event") }
    mouse.flags = []
    event = mouse
  } else {
    let row = try exactWindow(pid, wid)
    let rect = windowRect(row)
    if !releasing, activeIntervention?.target != nil, !rect.contains(point) {
      try fail("background mouse point is outside the observed window")
    }
    var modifiers: NSEvent.ModifierFlags = []
    if type == .leftMouseDown, axPID(focusedApplication()) == pid, !operatorMayUseWindow(pid: pid, window: wid) {
      // AppKit orders an ordinary left down in a non-key window of the
      // active app. Its Command-down gesture suppresses that ordering.
      modifiers = .command
    }
    // The AppKit initializer encodes the actual window number. The public
    // Quartz hit-test fields alone leave the recipient's event window unset.
    // For a window outside this process, AppKit flips Y against the primary
    // display; the target then interprets the result in its window frame.
    let location = CGPoint(x: point.x - rect.minX,
      y: CGDisplayBounds(CGMainDisplayID()).height - (point.y - rect.minY))
    guard let appKitType = NSEvent.EventType(rawValue: UInt(type.rawValue)),
      let mouse = NSEvent.mouseEvent(with: appKitType, location: location, modifierFlags: modifiers,
        timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: wid, context: nil,
        eventNumber: eventNumber, clickCount: count, pressure: releasing || type == .mouseMoved ? 0 : 1)?.cgEvent,
      NSEvent(cgEvent: mouse)?.windowNumber == wid
    else { try fail("cannot encode a mouse event for the exact background window") }
    event = mouse
  }
  event.setIntegerValueField(.mouseEventButtonNumber, value: Int64(button.rawValue))
  event.setIntegerValueField(.eventSourceUnixProcessID,value:Int64(getpid()))
  event.setIntegerValueField(.mouseEventClickState, value: Int64(count))
  event.setIntegerValueField(.eventTargetUnixProcessID, value: Int64(pid))
  event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(wid))
  event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(wid))
  if foreground { event.post(tap:.cghidEventTap) } else { event.postToPid(pid_t(pid)) }
}
// Presentation metadata for the selected-window preview. It never posts input.
func pointerDispatch(_ points: [CGPoint]) -> [String: Any] {
  return [
    "ok": true, "effect": "unverifiable", "verified": false, "status": "dispatched",
    "pointer_points": points.map { ["x": Double($0.x), "y": Double($0.y)] },
  ]
}
let nativeKeyCodes: [String: CGKeyCode] = [
  "return": 36, "enter": 36, "tab": 48, "space": 49, "escape": 53, "backspace": 51,
  "delete": 117, "left": 123, "right": 124, "down": 125, "up": 126, "home": 115, "end": 119,
  "pageup": 116, "pagedown": 121,
  "f1": 122, "f2": 120, "f3": 99, "f4": 118, "f5": 96, "f6": 97, "f7": 98, "f8": 100,
  "f9": 101, "f10": 109, "f11": 103, "f12": 111, "f13": 105, "f14": 107, "f15": 113,
  "f16": 106, "f17": 64, "f18": 79, "f19": 80, "f20": 90,
  "kp_0": 82, "kp_1": 83, "kp_2": 84, "kp_3": 85, "kp_4": 86, "kp_5": 87, "kp_6": 88,
  "kp_7": 89, "kp_8": 91, "kp_9": 92, "numpad_0": 82, "numpad_1": 83, "numpad_2": 84,
  "numpad_3": 85, "numpad_4": 86, "numpad_5": 87, "numpad_6": 88, "numpad_7": 89,
  "numpad_8": 91, "numpad_9": 92,
  "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9,
  "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19,
  "3": 20, "4": 21, "6": 22, "5": 23, "9": 25, "7": 26, "8": 28, "0": 29, "o": 31,
  "u": 32, "i": 34, "p": 35, "l": 37, "j": 38, "k": 40, "n": 45, "m": 46,
  "[": 33, "]": 30, "=": 24, "-": 27, "'": 39, ";": 41, "\\": 42, ",": 43, "/": 44,
  ".": 47, "`": 50, "bracketleft": 33, "bracketright": 30, "equal": 24, "minus": 27,
  "plus": 24, "apostrophe": 39, "semicolon": 41, "backslash": 42, "comma": 43,
  "slash": 44, "period": 47, "grave": 50,
]

func resolveCharacterOnActiveLayout(_ targetChar: Character) -> (CGKeyCode, CGEventFlags)? {
  guard let source = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue(),
    let rawData = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData)
  else { return nil }
  let data = Unmanaged<CFData>.fromOpaque(rawData).takeUnretainedValue() as Data
  let targetString = String(targetChar)
  let candidates: [(UInt32, CGEventFlags)] = [
    (0, []),
    (UInt32(shiftKey >> 8) & 0xFF, [.maskShift]),
    (UInt32(optionKey >> 8) & 0xFF, [.maskAlternate]),
    (UInt32((shiftKey | optionKey) >> 8) & 0xFF, [.maskShift, .maskAlternate]),
  ]
  return data.withUnsafeBytes { rawPtr -> (CGKeyCode, CGEventFlags)? in
    guard let layoutPtr = rawPtr.baseAddress?.assumingMemoryBound(to: UCKeyboardLayout.self) else {
      return nil
    }
    let kbdType = UInt32(LMGetKbdType())
    for (modState, flags) in candidates {
      for keyCode in UInt16(0)..<128 {
        var deadKeyState: UInt32 = 0
        var chars = [UniChar](repeating: 0, count: 4)
        var actualLen = 0
        let err = UCKeyTranslate(
          layoutPtr, keyCode, UInt16(kUCKeyActionDisplay), modState, kbdType,
          OptionBits(kUCKeyTranslateNoDeadKeysBit), &deadKeyState, 4, &actualLen, &chars)
        if err == noErr, actualLen == 1,
          String(utf16CodeUnits: chars, count: actualLen) == targetString
        {
          return (CGKeyCode(keyCode), flags)
        }
      }
    }
    return nil
  }
}

func resolveKeyStroke(_ rawKey: String) throws -> (CGKeyCode, CGEventFlags, String) {
  let parts = nativeKeyParts(rawKey)
  guard let rawLast = parts.last, !rawLast.isEmpty else { try fail("unsupported key or modifier") }
  var flags = CGEventFlags()
  for mod in parts.dropLast() {
    guard let canonical = normalizedModifier(mod) else {
      try fail("unsupported key or modifier")
    }
    switch canonical {
    case "cmd": flags.insert(.maskCommand)
    case "ctrl": flags.insert(.maskControl)
    case "alt": flags.insert(.maskAlternate)
    case "shift": flags.insert(.maskShift)
    default: break
    }
  }
  let normalizedKey = normalizedKeyName(rawLast)
  if normalizedKey == "plus" { flags.insert(.maskShift) }
  if let code = nativeKeyCodes[normalizedKey] {
    return (code, flags, normalizedHotkey(parts))
  }
  if rawLast.count == 1, let ch = rawLast.first, let (code, layoutFlags) = resolveCharacterOnActiveLayout(ch) {
    return (code, flags.union(layoutFlags), normalizedHotkey(parts))
  }
  try fail("unsupported key or modifier")
}

func nativeKeyParts(_ input: String) -> [String] {
  var key = input.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
  if key == "+" {
    key = "plus"
  } else if key.hasSuffix("++") {
    key = String(key.dropLast()) + "plus"
  }
  return key.split(separator: "+").map(String.init)
}

func htmlEscape(_ s: String) -> String {
  s.replacingOccurrences(of: "&", with: "&amp;")
    .replacingOccurrences(of: "<", with: "&lt;")
    .replacingOccurrences(of: ">", with: "&gt;")
    .replacingOccurrences(of: "\"", with: "&quot;")
}

func inlineMarkdownHtml(_ text: String) -> String {
  var out = ""
  var i = text.startIndex
  while i < text.endIndex {
    if text[i...].hasPrefix("`"),
      let end = text[text.index(after: i)...].firstIndex(of: "`")
    {
      let code = String(text[text.index(after: i)..<end])
      out += "<code>\(htmlEscape(code))</code>"
      i = text.index(after: end)
    } else if text[i...].hasPrefix("**"),
      let end = text[text.index(i, offsetBy: 2)...].range(of: "**")?.lowerBound
    {
      let inner = String(text[text.index(i, offsetBy: 2)..<end])
      out += "<strong>\(inlineMarkdownHtml(inner))</strong>"
      i = text.index(end, offsetBy: 2)
    } else if text[i...].hasPrefix("*"),
      let end = text[text.index(after: i)...].firstIndex(of: "*")
    {
      let inner = String(text[text.index(after: i)..<end])
      out += "<em>\(inlineMarkdownHtml(inner))</em>"
      i = text.index(after: end)
    } else if text[i] == "[",
      let closeBracket = text[text.index(after: i)...].firstIndex(of: "]"),
      text.index(after: closeBracket) < text.endIndex,
      text[text.index(after: closeBracket)] == "(",
      let closeParen = text[text.index(closeBracket, offsetBy: 2)...].firstIndex(of: ")")
    {
      let label = String(text[text.index(after: i)..<closeBracket])
      let href = String(text[text.index(closeBracket, offsetBy: 2)..<closeParen]).trimmingCharacters(in: .whitespaces)
      let lowerHref = href.lowercased()
      if lowerHref.hasPrefix("https://") || lowerHref.hasPrefix("http://") || lowerHref.hasPrefix("mailto:") {
        out += "<a href=\"\(htmlEscape(href))\">\(inlineMarkdownHtml(label))</a>"
      } else {
        out += inlineMarkdownHtml(label)
      }
      i = text.index(after: closeParen)
    } else {
      out += htmlEscape(String(text[i]))
      i = text.index(after: i)
    }
  }
  return out
}

func markdownToHtml(_ md: String) -> String {
  var body = ""
  var inCode = false
  var listTag: String?
  func closeList() {
    if let tag = listTag { body += "</\(tag)>\n"; listTag = nil }
  }
  for rawLine in md.components(separatedBy: .newlines) {
    let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
    if trimmed.hasPrefix("```") {
      closeList()
      if inCode { body += "</code></pre>\n"; inCode = false }
      else { body += "<pre><code>"; inCode = true }
      continue
    }
    if inCode { body += htmlEscape(rawLine) + "\n"; continue }
    if trimmed.isEmpty { closeList(); continue }
    let hashes = trimmed.prefix(while: { $0 == "#" }).count
    if hashes >= 1 && hashes <= 6 && trimmed.dropFirst(hashes).first == " " {
      closeList()
      let title = String(trimmed.dropFirst(hashes + 1))
      body += "<h\(hashes)>\(inlineMarkdownHtml(title))</h\(hashes)>\n"
    } else if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") {
      if listTag != "ul" { closeList(); body += "<ul>\n"; listTag = "ul" }
      body += "<li>\(inlineMarkdownHtml(String(trimmed.dropFirst(2))))</li>\n"
    } else if let dotRange = trimmed.range(of: ". "),
      trimmed[..<dotRange.lowerBound].allSatisfy({ $0.isNumber }),
      !trimmed[..<dotRange.lowerBound].isEmpty
    {
      if listTag != "ol" { closeList(); body += "<ol>\n"; listTag = "ol" }
      body += "<li>\(inlineMarkdownHtml(String(trimmed[dotRange.upperBound...])))</li>\n"
    } else if trimmed.hasPrefix("> ") {
      closeList()
      body += "<blockquote>\(inlineMarkdownHtml(String(trimmed.dropFirst(2))))</blockquote>\n"
    } else {
      closeList()
      body += "<p>\(inlineMarkdownHtml(trimmed))</p>\n"
    }
  }
  if inCode { body += "</code></pre>\n" }
  closeList()
  return "<!DOCTYPE html><html><meta charset=\"utf-8\"><body>\n\(body)</body></html>"
}

func rtfEscape(_ text: String) -> String {
  var out = ""
  for scalar in text.unicodeScalars {
    switch scalar.value {
    case 0x5c: out += "\\\\"
    case 0x7b: out += "\\{"
    case 0x7d: out += "\\}"
    case 0x20...0x7e: out += String(scalar)
    case 0x0a: out += "\\line "
    default:
      let signed = Int32(bitPattern: scalar.value)
      if scalar.value <= 0x7fff { out += "\\u\(signed)?" }
      else { out += "{\\uc1\\u\(Int16(truncatingIfNeeded: signed))?}" }
    }
  }
  return out
}

func inlineMarkdownRtf(_ text: String) -> String {
  var out = ""
  var i = text.startIndex
  while i < text.endIndex {
    if text[i...].hasPrefix("`"),
      let end = text[text.index(after: i)...].firstIndex(of: "`")
    {
      out += "{\\f1 \(rtfEscape(String(text[text.index(after: i)..<end])))}"
      i = text.index(after: end)
    } else if text[i...].hasPrefix("**"),
      let end = text[text.index(i, offsetBy: 2)...].range(of: "**")?.lowerBound
    {
      out += "{\\b \(inlineMarkdownRtf(String(text[text.index(i, offsetBy: 2)..<end])))}"
      i = text.index(end, offsetBy: 2)
    } else if text[i...].hasPrefix("*"),
      let end = text[text.index(after: i)...].firstIndex(of: "*")
    {
      out += "{\\i \(inlineMarkdownRtf(String(text[text.index(after: i)..<end])))}"
      i = text.index(after: end)
    } else {
      out += rtfEscape(String(text[i]))
      i = text.index(after: i)
    }
  }
  return out
}

func markdownToRtf(_ md: String) -> String {
  var body = "{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Helvetica;}{\\f1 Menlo;}}\\fs24\n"
  for rawLine in md.components(separatedBy: .newlines) {
    let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
    if trimmed.isEmpty { body += "\\par\n"; continue }
    let hashes = trimmed.prefix(while: { $0 == "#" }).count
    if hashes >= 1 && hashes <= 6 && trimmed.dropFirst(hashes).first == " " {
      let sz = max(24, 44 - (hashes * 4))
      body += "{\\b\\fs\(sz) \(inlineMarkdownRtf(String(trimmed.dropFirst(hashes + 1))))}\\par\n"
    } else if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") {
      body += "\\bullet\\tab \(inlineMarkdownRtf(String(trimmed.dropFirst(2))))\\par\n"
    } else {
      body += "\(inlineMarkdownRtf(trimmed))\\par\n"
    }
  }
  body += "}"
  return body
}
func resolveSelectionRange(_ e: AXUIElement, _ args: [String: Any]) throws -> CFRange {
  let value = axString(e, kAXValueAttribute) as NSString
  let mode = args["mode"] as? String ?? "all"
  guard ["all", "text", "cursor_before", "cursor_after"].contains(mode) else {
    try fail("unsupported text selection mode")
  }
  var range = CFRange(location: 0, length: value.length)
  if mode != "all" {
    let requested = try string(args, "text")
    guard !requested.isEmpty else { try fail("selection text is required") }
    let prefix = args["prefix"] as? String ?? ""
    let suffix = args["suffix"] as? String ?? ""
    let needle = prefix + requested + suffix
    let found = value.range(of: needle)
    guard found.location != NSNotFound else { try fail("selection text was not found") }
    let rest = NSRange(
      location: found.location + found.length,
      length: value.length - found.location - found.length)
    guard value.range(of: needle, options: [], range: rest).location == NSNotFound else {
      try fail("selection text is ambiguous; provide prefix/suffix")
    }
    range = CFRange(
      location: found.location + (prefix as NSString).length,
      length: (requested as NSString).length)
    if mode == "cursor_before" { range.length = 0 }
    if mode == "cursor_after" {
      range.location += range.length
      range.length = 0
    }
  }
  return range
}
func focusableElement(_ args: [String: Any], _ pid: Int, _ row: [String: Any]) throws -> AXUIElement {
  let element = try targetElement(args)
  let requested = try axWindow(pid, row)
  guard let owner = containingWindow(element), CFEqual(owner, requested) else { try fail("observed control no longer belongs to the requested window") }
  return element
}
final class HeldInputTracker {
  static let shared = HeldInputTracker()
  private let lock = NSLock()
  var heldKeys: [(keyCode: CGKeyCode, flags: CGEventFlags, pid: Int, foreground: Bool)] = []
  var activeDrag: (pid: Int, wid: Int, foreground: Bool, point: CGPoint, eventNumber: Int)?
  private var mouseEventNumber: Int32 = 0

  func nextMouseEventNumber() -> Int {
    lock.lock()
    defer { lock.unlock() }
    mouseEventNumber = mouseEventNumber == Int32.max ? 1 : mouseEventNumber + 1
    return Int(mouseEventNumber)
  }

  func recordKeyDown(_ code: CGKeyCode, flags: CGEventFlags, pid: Int, foreground: Bool) {
    lock.lock()
    heldKeys.removeAll { $0.keyCode == code && $0.pid == pid }
    heldKeys.append((code, flags, pid, foreground))
    lock.unlock()
  }

  func recordKeyUp(_ code: CGKeyCode, pid: Int) {
    lock.lock()
    heldKeys.removeAll { $0.keyCode == code && $0.pid == pid }
    lock.unlock()
  }

  func setDrag(pid: Int, wid: Int, foreground: Bool, point: CGPoint?, eventNumber: Int = 0) {
    lock.lock()
    if let point {
      activeDrag = (pid, wid, foreground, point, eventNumber)
    } else {
      activeDrag = nil
    }
    lock.unlock()
  }

  func currentDrag() -> (pid: Int, wid: Int, foreground: Bool, point: CGPoint, eventNumber: Int)? {
    lock.lock()
    defer { lock.unlock() }
    return activeDrag
  }

  func releaseAll() {
    lock.lock()
    let keys = heldKeys
    heldKeys.removeAll()
    let drag = activeDrag
    activeDrag = nil
    lock.unlock()

    for entry in keys.reversed() {
      if let ev = CGEvent(
        keyboardEventSource: entry.foreground ? controlledEventSource : nil,
        virtualKey: entry.keyCode, keyDown: false)
      {
        ev.flags = []
        ev.setIntegerValueField(.eventSourceUnixProcessID, value: Int64(getpid()))
        if entry.foreground {
          ev.post(tap: .cghidEventTap)
        } else {
          ev.postToPid(pid_t(entry.pid))
        }
      }
    }
    if let drag {
      try? postMouse(.leftMouseUp, drag.point, drag.pid, drag.wid, .left, 1, drag.foreground, eventNumber: drag.eventNumber)
    }
  }
}

func dragPathPoints(_ args: [String: Any]) throws -> [CGPoint]? {
  guard let rawPath = args["path"] as? [[String: Any]], rawPath.count >= 2 else { return nil }
  return try rawPath.map { pt in
    guard let x = pt["x"] as? NSNumber, let y = pt["y"] as? NSNumber,
      x.doubleValue.isFinite, y.doubleValue.isFinite
    else { try fail("drag path points require finite x and y") }
    return try coordinate(["pid": args["pid"]!, "window_id": args["window_id"]!, "session": session(args), "x": x, "y": y])
  }
}

func predicateMatches(
  _ element: AXUIElement?,
  _ args: [String: Any],
  pid: Int,
  row: [String: Any]
) -> Bool {
  if let target = element {
    if let expectedVal = args["expected_value"] as? String {
      if axString(target, kAXValueAttribute) != expectedVal { return false }
    }
    if let contains = args["value_contains"] as? String {
      let cur = axString(target, kAXValueAttribute)
      let lbl = axString(target, kAXTitleAttribute)
      if !cur.contains(contains) && !lbl.contains(contains) { return false }
    }
    if let enabled = args["enabled"] as? Bool {
      let actual = (attr(target, kAXEnabledAttribute) as? Bool) ?? true
      if actual != enabled { return false }
    }
    if let focused = args["focused"] as? Bool {
      let actual = (attr(target, kAXFocusedAttribute) as? Bool) ?? false
      if actual != focused { return false }
    }
    return true
  }
  if let role = args["role"] as? String {
    guard let win = try? axWindow(pid, row) else { return false }
    let label = args["label"] as? String
    let valueContains = args["value_contains"] as? String
    let (els, rows, _) = walk([(win, false)], 250, Date().addingTimeInterval(0.25), "probe")
    for (idx, r) in rows.enumerated() where idx < els.count {
      if (r["role"] as? String) != role { continue }
      if let label, (r["label"] as? String) != label { continue }
      if let valueContains {
        let v = "\(r["value"] ?? "")"
        let l = r["label"] as? String ?? ""
        if !v.contains(valueContains) && !l.contains(valueContains) { continue }
      }
      return true
    }
    return false
  }
  return false
}

func validateAction(_ method: String, _ args: [String: Any]) throws {
  guard AXIsProcessTrusted() else {
    try fail("Accessibility permission is not granted to this native helper")
  }
  let pid = try integer(args, "pid")
  try requireAllowedBundle(pid: pid, args)
  let wid = try integer(args, "window_id")
  let background = args["background_only"] as? Bool == true
  if background {
    let windowPointer = ["click", "move", "scroll", "drag", "drag_handle"].contains(method)
    let elementAction = args["element_token"] is String
      && ["set_value", "type_text", "select_text", "perform_secondary_action"].contains(method)
    guard windowPointer || elementAction || ["wait_until", "assert_ax"].contains(method),
      args["delivery_mode"] as? String != "foreground", args["activity_revision"] is String
    else { try fail("background action unavailable") }
  }
  if let expected = args["activity_revision"] as? String {
    try HumanInputMonitor.shared.require(expected, target: background ? (pid, wid) : nil)
  }
  guard snapshots[key(session(args), pid, wid)] != nil else {
    try fail("stale observation: observe this window first")
  }
  let row = try exactWindow(pid, wid)
  try requireAllowedBrowserURL(pid, try? axWindow(pid, row), row["title"] as? String ?? "", args)
  if let settle = args["settle_ms"] as? Int, !(0...2000).contains(settle) {
    try fail("settle_ms must be 0..2000")
  }
  if let mode = args["delivery_mode"] as? String, !["background", "foreground"].contains(mode) {
    try fail("unsupported delivery mode")
  }
  if args["delivery_mode"] as? String == "foreground",
    !["click", "move", "scroll", "drag", "drag_handle", "press_key", "key_down", "key_up", "paste"].contains(method)
  {
    try fail("foreground delivery supports mouse, key, and paste actions only")
  }
  switch method {
  case "focus_element": _ = try focusableElement(args, pid, row)
  case "focus_window":
    let requested = try axWindow(pid, row)
    let app = AXUIElementCreateApplication(pid_t(pid))
    if let element = axElement(app, kAXFocusedUIElementAttribute),
      let container = containingWindow(element),
      axString(container, kAXRoleAttribute) == kAXSheetRole
        || attr(container, kAXModalAttribute) as? Bool == true,
      !CFEqual(container, requested)
    {
      try fail("an attached sheet blocks the requested window; observe the sheet before focusing")
    }
  case "move":
    let foreground = args["delivery_mode"] as? String == "foreground"
    if args["element_token"] != nil {
      let element = try targetElement(args)
      guard let p = axPoint(element), let s = axSize(element), s.width > 0, s.height > 0 else {
        try fail("move element has no bounds")
      }
      if foreground {
        try requireWindowPoint(CGPoint(x: p.x + s.width / 2, y: p.y + s.height / 2), pid, wid)
      }
    } else {
      let point = try coordinate(args)
      if foreground { try requireWindowPoint(point, pid, wid) }
    }
  case "click":
    let button = args["button"] as? String ?? "left"
    guard ["left", "right", "middle"].contains(button) else { try fail("unsupported click button") }
    let count = (args["count"] as? Int) ?? 1
    guard (1...3).contains(count) else { try fail("invalid click count") }
    if let dur = args["duration_ms"] as? Int, !(1...5000).contains(dur) {
      try fail("duration_ms must be 1..5000")
    }
    if args["element_token"] != nil {
      let element = try targetElement(args)
      if args["substring"] != nil || args["location"] != nil {
        _ = try resolveTextRangeBounds(
          element, args: args, windowRect: windowRect(row),
          captureSize: snapshots[key(session(args), pid, wid)]?.capture)
      }
      var names: CFArray?
      _ = AXUIElementCopyActionNames(element, &names)
      let requested = button == "right" ? kAXShowMenuAction : kAXPressAction
      let foreground = args["delivery_mode"] as? String == "foreground"
      let hasTextTarget = args["substring"] != nil || args["location"] != nil
      let hasAxAction = !foreground && !hasTextTarget && button != "middle" && (names as? [String] ?? []).contains(requested)
      if !hasAxAction && !hasTextTarget {
        guard let p = axPoint(element), let s = axSize(element), s.width > 0, s.height > 0 else {
          try fail("requested AX action is absent and element has no bounds for coordinate fallback")
        }
        let center = CGPoint(x: p.x + s.width / 2, y: p.y + s.height / 2)
        if foreground {
          guard row["is_on_screen"] as? Bool == true, windowRect(row).contains(center) else {
            try fail("requested mouse point is not visible")
          }
        }
      }
    } else {
      let point = try coordinate(args)
      if args["delivery_mode"] as? String == "foreground" {
        guard row["is_on_screen"] as? Bool == true, windowRect(row).contains(point) else {
          try fail("requested mouse point is not visible")
        }
      }
    }
  case "set_value":
    let e = try targetElement(args)
    try requireNotSecure(e)
    _ = try string(args, "value")
    if !isInsideWebArea(e) && args["background_only"] as? Bool == true {
      var writable = DarwinBoolean(false)
      guard AXUIElementIsAttributeSettable(e, kAXValueAttribute as CFString, &writable) == .success,
        writable.boolValue
      else { try fail("value is not settable") }
    }
  case "select_text":
    let e = try targetElement(args)
    try requireNotSecure(e)
    var writable = DarwinBoolean(false)
    guard
      AXUIElementIsAttributeSettable(e, kAXSelectedTextRangeAttribute as CFString, &writable)
        == .success,
      writable.boolValue
    else { try fail("text selection is not settable") }
    _ = try resolveSelectionRange(e, args)
  case "type_text":
    _ = try string(args, "text")
    if args["element_token"] != nil {
      try requireNotSecure(targetElement(args))
    } else {
      let app = AXUIElementCreateApplication(pid_t(pid))
      if let focused = attr(app, kAXFocusedUIElementAttribute),
        CFGetTypeID(focused) == AXUIElementGetTypeID()
      {
        try requireNotSecure(focused as! AXUIElement)
      }
    }
  case "press_key", "key_down", "key_up":
    let (_, _, combo) = try resolveKeyStroke(try string(args, "key"))
    if let dur = args["duration_ms"] as? Int, !(1...5000).contains(dur) {
      try fail("duration_ms must be 1..5000")
    }
    if args["allow_system_hotkeys"] as? Bool != true {
      if deniedSystemHotkeys.contains(combo) {
        try fail("KEY_DENIED: system hotkey '\(combo)' is blocked")
      }
    }
    let releasingKeyUp = method == "key_up"
    if !releasingKeyUp && args["background_only"] as? Bool == true {
      guard LiveFocus().matches(pid, try axWindow(pid, row)) else {
        try fail("background_only forbids changing focus for key input")
      }
    }
    if !releasingKeyUp && args["element_token"] != nil {
      _ = try targetElement(args)
    }
  case "paste":
    _ = try string(args, "text")
    let format = args["format"] as? String ?? "text"
    guard ["text", "md", "html"].contains(format) else {
      try fail("unsupported paste format")
    }
    if args["background_only"] as? Bool == true {
      guard LiveFocus().matches(pid, try axWindow(pid, row)) else {
        try fail("background_only forbids changing focus for paste")
      }
    }
    if args["element_token"] != nil {
      try requireNotSecure(targetElement(args))
    }
  case "scroll":
    let direction = args["direction"] as? String ?? "down"
    let amount = (args["amount"] as? Int) ?? 3
    guard ["up", "down", "left", "right"].contains(direction), (1...100).contains(amount),
      row["is_on_screen"] as? Bool == true
    else { try fail("invalid or off-screen scroll") }
    guard ["line", "page"].contains(args["by"] as? String ?? "line") else {
      try fail("unsupported scroll unit")
    }
    if args["element_token"] != nil {
      let e = try targetElement(args)
      guard let point = axPoint(e), let size = axSize(e),
        windowRect(row).contains(CGPoint(x: point.x + size.width / 2, y: point.y + size.height / 2))
      else { try fail("scroll target has no visible center") }
    } else if args["x"] != nil || args["y"] != nil {
      let p = try coordinate(args)
      if args["delivery_mode"] as? String == "foreground" {
        try requireWindowPoint(p, pid, wid)
      }
    }
  case "drag":
    let pts: [CGPoint]
    if let pathPts = try dragPathPoints(args) {
      pts = pathPts
    } else {
      pts = [try coordinate(args, "from_x", "from_y"), try coordinate(args, "to_x", "to_y")]
    }
    if args["delivery_mode"] as? String == "foreground" {
      for i in 0..<(pts.count - 1) {
        let a = pts[i]
        let b = pts[i + 1]
        for n in 0...6 {
          let t = Double(n) / 6.0
          try requireWindowPoint(CGPoint(x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t), pid, wid)
        }
      }
    }
  case "drag_handle":
    let phase = try string(args, "phase")
    guard ["start", "move_to", "end"].contains(phase) else { try fail("invalid drag_handle phase") }
    if phase == "start" {
      guard HeldInputTracker.shared.currentDrag() == nil else {
        try fail("drag_handle is already active")
      }
      let p = try coordinate(args)
      if args["delivery_mode"] as? String == "foreground" {
        try requireWindowPoint(p, pid, wid)
      }
    } else if phase == "move_to" {
      guard let cur = HeldInputTracker.shared.currentDrag(), cur.pid == pid, cur.wid == wid else {
        try fail("drag_handle has not started on this window")
      }
      let p = try coordinate(args)
      if args["delivery_mode"] as? String == "foreground" {
        try requireWindowPoint(p, pid, wid)
      }
    } else {
      guard let cur = HeldInputTracker.shared.currentDrag(), cur.pid == pid, cur.wid == wid else {
        try fail("drag_handle is not active on this window")
      }
      if args["x"] != nil || args["y"] != nil {
        _ = try coordinate(args)
      }
    }
  case "perform_secondary_action":
    let e = try targetElement(args)
    let requested = try string(args, "action")
    var names: CFArray?
    _ = AXUIElementCopyActionNames(e, &names)
    guard (names as? [String] ?? []).contains(requested) else {
      try fail("secondary action is absent")
    }
  case "wait_until":
    if let timeout = args["timeout_ms"] as? Int, !(10...5000).contains(timeout) {
      try fail("timeout_ms must be 10..5000")
    }
    if args["element_token"] != nil { _ = try targetElement(args) }
    else if (args["role"] as? String ?? "").isEmpty {
      try fail("wait_until requires element_token or role")
    }
  case "assert_ax":
    if args["element_token"] != nil { _ = try targetElement(args) }
    else if (args["role"] as? String ?? "").isEmpty {
      try fail("assert_ax requires element_token or role")
    }
  default: try fail("unsupported native action")
  }
}
func prepareAction(_ method: String, _ args: [String: Any]) throws -> (Int, Int, [String: Any]) {
  try validateAction(method, args)
  guard AXIsProcessTrusted() else {
    try fail("Accessibility permission is not granted to this native helper")
  }
  let pid = try integer(args, "pid")
  let wid = try integer(args, "window_id")
  let row = try exactWindow(pid, wid)
  guard snapshots[key(session(args), pid, wid)] != nil else {
    try fail("stale observation: observe this window before input")
  }
  return (pid, wid, row)
}
func applyActionSettle(_ args: [String: Any]) throws {
  if let settleMs = args["settle_ms"] as? Int, settleMs > 0 {
    let clamped = min(2000, settleMs)
    Thread.sleep(forTimeInterval: Double(clamped) / 1000.0)
    try checkIntervention()
  }
}
func action(_ method: String, _ args: [String: Any]) throws -> [String: Any] {
  let prepared: (Int, Int, [String: Any])
  do { prepared = try prepareAction(method, args) }
  catch let failure as NativeFailure {
    // This boundary contains validation and AX reads only. Never tag errors
    // from the actual action switch below as not dispatched.
    throw NativeFailure(message: failure.message, executionPhase: "not_dispatched")
  }
  let (pid, wid, row) = prepared
  let previousActivity = activeIntervention
  activeIntervention = (args["activity_revision"] as? String).map {
    ($0, args["background_only"] as? Bool == true ? (pid, wid) : nil)
  }
  defer { activeIntervention = previousActivity }
  do { try checkIntervention() } catch {
    HeldInputTracker.shared.releaseAll()
    throw error
  }
  defer { if !executingBatch { snapshots.removeValue(forKey: key(session(args), pid, wid)) } }
  switch method {
  case "focus_element":
    let element: AXUIElement
    do { element = try focusableElement(args, pid, row) }
    catch let failure as NativeFailure { throw NativeFailure(message: failure.message, executionPhase: "not_dispatched") }
    try ensureWindowFocused(pid, row, backgroundOnly: args["background_only"] as? Bool == true)
    try focusElementForTyping(element, pid: pid, wid: wid, row: row)
    let requested = try axWindow(pid, row)
    let focus = LiveFocus()
    let verified = focus.matches(pid, requested) && focus.element.map { CFEqual($0, element) } == true
    try applyActionSettle(args)
    return ["ok":true,"verified":verified,"effect":verified ? "confirmed" : "unverifiable","focus":focus.diagnostics(pid, requested)]
  case "focus_window":
    let requested = try axWindow(pid, row)
    if !LiveFocus().matches(pid, requested) {
      guard let app = NSRunningApplication(processIdentifier: pid_t(pid)), !app.isTerminated else {
        try fail("target application no longer runs")
      }
      // Focus is an explicit operation, never a fallback for a failed input.
      guard app.activate(options: [.activateIgnoringOtherApps]) else {
        try fail("native activation was refused; no keyboard input was sent")
      }
      _ = AXUIElementSetAttributeValue(
        AXUIElementCreateApplication(pid_t(pid)), kAXFrontmostAttribute as CFString, kCFBooleanTrue)
      _ = AXUIElementSetAttributeValue(requested, kAXMainAttribute as CFString, kCFBooleanTrue)
      _ = AXUIElementSetAttributeValue(requested, kAXFocusedAttribute as CFString, kCFBooleanTrue)
      _ = AXUIElementPerformAction(requested, kAXRaiseAction as CFString)
      let deadline = Date().addingTimeInterval(0.8)
      while Date() < deadline && !LiveFocus().matches(pid, requested) {
        RunLoop.current.run(until: Date().addingTimeInterval(0.02))
      }
    }
    let focus = LiveFocus()
    let verified = focus.matches(pid, requested)
    try applyActionSettle(args)
    return [
      "ok": verified, "verified": verified,
      "effect": verified ? "confirmed" : "unverifiable",
      "focus": focus.diagnostics(pid, requested),
      "hint": "Observe again before keyboard input; focus may change after this result.",
    ]
  case "move":
    let foreground = args["delivery_mode"] as? String == "foreground"
    let targetPoint: CGPoint
    if args["element_token"] != nil {
      let e = try targetElement(args)
      guard let p = axPoint(e), let s = axSize(e), s.width > 0, s.height > 0 else {
        try fail("move element has no bounds")
      }
      targetPoint = CGPoint(x: p.x + s.width / 2, y: p.y + s.height / 2)
    } else {
      targetPoint = try coordinate(args)
    }
    try postMouse(.mouseMoved, targetPoint, pid, wid, .left, 1, foreground)
    try applyActionSettle(args)
    return pointerDispatch([targetPoint])
  case "click":
    let button = args["button"] as? String ?? "left"
    guard ["left", "right", "middle"].contains(button) else {
      try fail("unsupported click button")
    }
    let count = (args["count"] as? Int) ?? 1
    guard (1...3).contains(count) else { try fail("click count must be 1..3") }
    let durationSec = (args["duration_ms"] as? Double).map { max(0.01, min(5.0, $0 / 1000.0)) }
    var pixelPoint: CGPoint?
    var accessibilityPoint: CGPoint?
    if args["element_token"] != nil {
      let e = try targetElement(args)
      if args["substring"] != nil || args["location"] != nil {
        let rangeInfo = try resolveTextRangeBounds(
          e, args: args, windowRect: windowRect(row),
          captureSize: snapshots[key(session(args), pid, wid)]?.capture)
        let center = rangeInfo["center"] as! [String: Any]
        pixelPoint = CGPoint(x: center["x"] as! Double, y: center["y"] as! Double)
      } else {
        var names: CFArray?
        _ = AXUIElementCopyActionNames(e, &names)
        let requested = button == "right" ? kAXShowMenuAction : kAXPressAction
        let foreground = args["delivery_mode"] as? String == "foreground"
        if !foreground, button != "middle", durationSec == nil, (names as? [String] ?? []).contains(requested) {
          if let p = axPoint(e), let s = axSize(e), s.width > 0, s.height > 0 {
            accessibilityPoint = CGPoint(x: p.x + s.width / 2, y: p.y + s.height / 2)
          }
          for _ in 1...count {
            try performNativeMutation(e) { AXUIElementPerformAction(e, requested as CFString) }
          }
        } else {
          guard let p = axPoint(e), let s = axSize(e), s.width > 0, s.height > 0 else {
            try fail("element has no bounds for coordinate click")
          }
          pixelPoint = CGPoint(x: p.x + s.width / 2, y: p.y + s.height / 2)
        }
      }
    } else {
      pixelPoint = try coordinate(args)
    }
    if let p = pixelPoint {
      let foreground = args["delivery_mode"] as? String == "foreground"
      if foreground {
        try ensureWindowFocused(pid, row, backgroundOnly: args["background_only"] as? Bool == true)
      }
      try postMouse(.mouseMoved, p, pid, wid, .left, 1, foreground)
      if foreground {Thread.sleep(forTimeInterval:0.02)}
      let b: CGMouseButton = button == "right" ? .right : (button == "middle" ? .center : .left)
      let downType: CGEventType = button == "right" ? .rightMouseDown : (button == "middle" ? .otherMouseDown : .leftMouseDown)
      let upType: CGEventType = button == "right" ? .rightMouseUp : (button == "middle" ? .otherMouseUp : .leftMouseUp)
      for n in 1...count {
        let eventNumber = HeldInputTracker.shared.nextMouseEventNumber()
        try postMouse(downType, p, pid, wid, b, n, foreground, eventNumber: eventNumber)
        if let hold = durationSec { Thread.sleep(forTimeInterval: hold) }
        else if foreground { Thread.sleep(forTimeInterval: 0.03) }
        try postMouse(upType, p, pid, wid, b, n, foreground, eventNumber: eventNumber)
        if foreground { Thread.sleep(forTimeInterval: 0.03) }
      }
    }
    try applyActionSettle(args)
    return pointerDispatch((pixelPoint ?? accessibilityPoint).map { [$0] } ?? [])
  case "perform_secondary_action":
    let e = try targetElement(args)
    let requested = try string(args, "action")
    var names: CFArray?
    _ = AXUIElementCopyActionNames(e, &names)
    guard (names as? [String] ?? []).contains(requested) else {
      try fail("secondary action is absent from this element")
    }
    try performNativeMutation(e) { AXUIElementPerformAction(e, requested as CFString) }
    try applyActionSettle(args)
  case "set_value":
    let e = try targetElement(args)
    try requireNotSecure(e)
    let text = try string(args, "value")
    let animated = args["animated"] as? Bool == true
    let allowFallback = args["fallback_type_on_unchanged"] as? Bool == true
    let backgroundOnly = args["background_only"] as? Bool == true
    var usedFallback = false
    var writable = DarwinBoolean(false)
    let nativeWritable = !isInsideWebArea(e)
      && AXUIElementIsAttributeSettable(e, kAXValueAttribute as CFString, &writable) == .success
      && writable.boolValue
    if nativeWritable {
      if !animated {
        try performNativeMutation(e) { AXUIElementSetAttributeValue(e, kAXValueAttribute as CFString, text as CFString) }
      }
      if animated || (allowFallback && axString(e, kAXValueAttribute) != text) {
        usedFallback = !animated
        let priorLen = (axString(e, kAXValueAttribute) as NSString).length
        var fullRange = CFRange(location: 0, length: priorLen)
        if let sel = AXValueCreate(.cfRange, &fullRange) {
          _ = AXUIElementSetAttributeValue(e, kAXSelectedTextRangeAttribute as CFString, sel)
        }
        _ = AXUIElementSetAttributeValue(e, kAXSelectedTextAttribute as CFString, "" as CFString)
        let scalars = Array(text.unicodeScalars)
        var idx = 0
        while idx < scalars.count {
          let end = min(scalars.count, idx + 8)
          let chunk = String(String.UnicodeScalarView(scalars[idx..<end]))
          try performNativeMutation(e) {
            AXUIElementSetAttributeValue(e, kAXSelectedTextAttribute as CFString, chunk as CFString)
          }
          idx = end
          if idx < scalars.count { Thread.sleep(forTimeInterval: 0.012) }
        }
      }
    } else {
      usedFallback = true
      try ensureWindowFocused(pid, row, backgroundOnly: backgroundOnly)
      try focusElementForTyping(e, pid: pid, wid: wid, row: row)
      try postSyntheticKey(0, flags: .maskCommand, pid: pid, foreground: true)
      Thread.sleep(forTimeInterval: 0.02)
      try typeUnicodeText(text, pid: pid, foreground: true)
    }
    try applyActionSettle(args)
    let matched = axString(e, kAXValueAttribute) == text
    return [
      "ok": true, "effect": matched ? "confirmed" : "unverifiable",
      "verified": matched, "fallback_used": usedFallback,
    ]
  case "select_text":
    let e = try targetElement(args)
    var range = try resolveSelectionRange(e, args)
    guard let selection = AXValueCreate(.cfRange, &range) else {
      try fail("cannot create selection range")
    }
    try performNativeMutation(e) {
      AXUIElementSetAttributeValue(e, kAXSelectedTextRangeAttribute as CFString, selection)
    }
    var actual = CFRange()
    let raw = attr(e, kAXSelectedTextRangeAttribute)
    let verified =
      raw != nil && CFGetTypeID(raw!) == AXValueGetTypeID()
      && AXValueGetValue(raw as! AXValue, .cfRange, &actual) && actual.location == range.location
      && actual.length == range.length
    try applyActionSettle(args)
    return ["ok": true, "verified": verified, "effect": verified ? "confirmed" : "unverifiable"]
  case "type_text":
    let text = try string(args, "text")
    let backgroundOnly = args["background_only"] as? Bool == true
    let explicitElement: AXUIElement? = args["element_token"] != nil ? try targetElement(args) : nil
    let resolvedElement: AXUIElement?
    if let explicitElement {
      resolvedElement = explicitElement
    } else {
      let app = AXUIElementCreateApplication(pid_t(pid))
      if let focused = attr(app, kAXFocusedUIElementAttribute),
        CFGetTypeID(focused) == AXUIElementGetTypeID()
      {
        let cand = focused as! AXUIElement
        if let elWin = containingWindow(cand), CFEqual(elWin, try axWindow(pid, row)) {
          resolvedElement = cand
        } else {
          resolvedElement = nil
        }
      } else {
        resolvedElement = nil
      }
    }
    if let e = resolvedElement { try requireNotSecure(e) }
    var axInserted = false
    var verified = false
    if let e = resolvedElement, !isInsideWebArea(e) {
      let prior = axString(e, kAXValueAttribute)
      var writable = DarwinBoolean(false)
      if AXUIElementIsAttributeSettable(e, kAXSelectedTextAttribute as CFString, &writable) == .success,
        writable.boolValue
      {
        try performNativeMutation(e) {
          AXUIElementSetAttributeValue(e, kAXSelectedTextAttribute as CFString, text as CFString)
        }
        try applyActionSettle(args)
        let after = axString(e, kAXValueAttribute)
        axInserted = true
        verified = after != prior && after.contains(text)
      }
    }
    if !axInserted {
      try ensureWindowFocused(pid, row, backgroundOnly: backgroundOnly)
      if let e = explicitElement {
        try focusElementForTyping(e, pid: pid, wid: wid, row: row)
      }
      try typeUnicodeText(text, pid: pid, foreground: !backgroundOnly)
      try applyActionSettle(args)
      if let e = resolvedElement {
        let after = axString(e, kAXValueAttribute)
        verified = !text.isEmpty && after.contains(text)
      }
    }
    return ["ok": true, "effect": verified ? "confirmed" : "unverifiable", "verified": verified]
  case "press_key":
    let backgroundOnly = args["background_only"] as? Bool == true
    try ensureWindowFocused(pid, row, backgroundOnly: backgroundOnly)
    if args["element_token"] != nil {
      try focusElementForTyping(try targetElement(args), pid: pid, wid: wid, row: row)
    }
    let key = try string(args, "key")
    let (code, flags, _) = try resolveKeyStroke(key)
    let holdSec = (args["duration_ms"] as? Double).map { max(0.01, min(5.0, $0 / 1000.0)) }
    let fg = args["delivery_mode"] as? String == "foreground"
    defer { HeldInputTracker.shared.recordKeyUp(code, pid: pid) }
    for down in [true, false] {
      guard let event = CGEvent(keyboardEventSource: fg ? controlledEventSource : nil, virtualKey: code, keyDown: down) else {
        try fail("cannot create keyboard event")
      }
      if down {
        try checkIntervention()
        HeldInputTracker.shared.recordKeyDown(code, flags: flags, pid: pid, foreground: fg)
      }
      event.setIntegerValueField(.eventSourceUnixProcessID,value:Int64(getpid()))
      // Release the chord modifiers too; retaining them on key-up leaves
      // macOS reporting a synthetic Command/Shift key as held indefinitely.
      event.flags = down ? flags : []
      if fg {
        if down {guard LiveFocus().matches(pid,try axWindow(pid,row)) else {try fail("key focus changed before dispatch")}}
        event.post(tap:.cghidEventTap)
        if down { Thread.sleep(forTimeInterval: holdSec ?? 0.03) }
      } else {
        event.postToPid(pid_t(pid))
        if down, let hold = holdSec { Thread.sleep(forTimeInterval: hold) }
      }
    }
    try applyActionSettle(args)
  case "key_down", "key_up":
    let isDown = method == "key_down"
    let key = try string(args, "key")
    let (code, flags, _) = try resolveKeyStroke(key)
    let fg = args["delivery_mode"] as? String == "foreground"
    if isDown {
      try ensureWindowFocused(pid, row, backgroundOnly: args["background_only"] as? Bool == true)
      try checkIntervention()
      HeldInputTracker.shared.recordKeyDown(code, flags: flags, pid: pid, foreground: fg)
    } else {
      HeldInputTracker.shared.recordKeyUp(code, pid: pid)
    }
    guard let event = CGEvent(keyboardEventSource: fg ? controlledEventSource : nil, virtualKey: code, keyDown: isDown) else {
      try fail("cannot create keyboard event")
    }
    event.setIntegerValueField(.eventSourceUnixProcessID, value: Int64(getpid()))
    event.flags = isDown ? flags : []
    if fg {
      event.post(tap: .cghidEventTap)
    } else {
      event.postToPid(pid_t(pid))
    }
    try applyActionSettle(args)
  case "paste":
    try ensureWindowFocused(pid, row, backgroundOnly: args["background_only"] as? Bool == true)
    if args["element_token"] != nil {
      try focusElementForTyping(try targetElement(args), pid: pid, wid: wid, row: row)
    }
    let text = try string(args, "text")
    let format = args["format"] as? String ?? "text"
    let pasteboard = NSPasteboard.general
    let savedItems: [[NSPasteboard.PasteboardType: Data]] = (pasteboard.pasteboardItems ?? []).map { item in
      var map: [NSPasteboard.PasteboardType: Data] = [:]
      for type in item.types {
        if let data = item.data(forType: type) { map[type] = data }
      }
      return map
    }
    pasteboard.clearContents()
    let item = NSPasteboardItem()
    if format == "md" {
      let html = markdownToHtml(text)
      let rtf = markdownToRtf(text)
      if let rtfData = rtf.data(using: .utf8) { item.setData(rtfData, forType: .rtf) }
      if let htmlData = html.data(using: .utf8) { item.setData(htmlData, forType: .html) }
      item.setString(text, forType: .string)
    } else if format == "html" {
      if let htmlData = text.data(using: .utf8) { item.setData(htmlData, forType: .html) }
      item.setString(text, forType: .string)
    } else {
      item.setString(text, forType: .string)
    }
    pasteboard.writeObjects([item])
    let injectedChangeCount = pasteboard.changeCount
    defer {
      if pasteboard.changeCount == injectedChangeCount {
        pasteboard.clearContents()
        let restored = savedItems.compactMap { dict -> NSPasteboardItem? in
          guard !dict.isEmpty else { return nil }
          let restoredItem = NSPasteboardItem()
          for (type, data) in dict { restoredItem.setData(data, forType: type) }
          return restoredItem
        }
        if !restored.isEmpty { pasteboard.writeObjects(restored) }
      }
    }
    let vCode = nativeKeyCodes["v"]!
    let foreground = args["delivery_mode"] as? String == "foreground"
    for down in [true, false] {
      guard let event = CGEvent(keyboardEventSource: foreground ? controlledEventSource : nil, virtualKey: vCode, keyDown: down) else {
        try fail("cannot create paste keyboard event")
      }
      if down { try checkIntervention() }
      event.setIntegerValueField(.eventSourceUnixProcessID, value: Int64(getpid()))
      event.flags = down ? [.maskCommand] : []
      if foreground {
        if down {
          guard LiveFocus().matches(pid, try axWindow(pid, row)) else {
            try fail("paste focus changed before dispatch")
          }
        }
        event.post(tap: .cghidEventTap)
        if down { Thread.sleep(forTimeInterval: 0.03) }
      } else {
        event.postToPid(pid_t(pid))
      }
    }
    Thread.sleep(forTimeInterval: 0.08)
    try applyActionSettle(args)
  case "scroll":
    let direction = args["direction"] as? String ?? "down"
    let amount = (args["amount"] as? Int) ?? 3
    guard ["up", "down", "left", "right"].contains(direction), (1...100).contains(amount) else {
      try fail("invalid scroll direction/amount")
    }
    let vertical = direction == "up" || direction == "down"
    let pages = args["by"] as? String == "page"
    let distance = pages ? (vertical ? windowRect(row).height : windowRect(row).width) : 1
    let delta = Int32(
      max(
        -100000,
        min(100000, Double(amount) * distance * (direction == "up" || direction == "left" ? 1 : -1))
      ))
    guard
      let event = CGEvent(
        scrollWheelEvent2Source: args["delivery_mode"] as? String == "foreground" ? controlledEventSource : nil, units: pages ? .pixel : .line, wheelCount: 2,
        wheel1: vertical ? delta : 0,
        wheel2: vertical ? 0 : delta, wheel3: 0)
    else { try fail("cannot create scroll event") }
    event.location = CGPoint(x: windowRect(row).midX, y: windowRect(row).midY)
    if args["element_token"] != nil {
      let e = try targetElement(args)
      if let point = axPoint(e), let size = axSize(e) {
        event.location = CGPoint(x: point.x + size.width / 2, y: point.y + size.height / 2)
      }
    } else if args["x"] != nil || args["y"] != nil {
      event.location = try coordinate(args)
    }
    let foreground = args["delivery_mode"] as? String == "foreground"
    try postMouse(.mouseMoved, event.location, pid, wid, .left, 1, foreground)
    if foreground {Thread.sleep(forTimeInterval:0.02)}
    event.setIntegerValueField(.eventTargetUnixProcessID, value: Int64(pid))
    event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(wid))
    event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(wid))
    event.flags = []
    try checkIntervention()
    event.setIntegerValueField(.eventSourceUnixProcessID,value:Int64(getpid()))
    if foreground { try requireForegroundPoint(event.location,pid,wid);event.post(tap:.cghidEventTap) } else {event.postToPid(pid_t(pid))}
    try applyActionSettle(args)
  case "drag":
    let pts: [CGPoint]
    if let pathPts = try dragPathPoints(args) {
      pts = pathPts
    } else {
      pts = [try coordinate(args, "from_x", "from_y"), try coordinate(args, "to_x", "to_y")]
    }
    let foreground = args["delivery_mode"] as? String == "foreground"
    let start = pts[0]
    try postMouse(.mouseMoved, start, pid, wid, .left, 1, foreground)
    let eventNumber = HeldInputTracker.shared.nextMouseEventNumber()
    try postMouse(.leftMouseDown, start, pid, wid, .left, 1, foreground, eventNumber: eventNumber)
    var lastPoint = start
    HeldInputTracker.shared.setDrag(pid: pid, wid: wid, foreground: foreground, point: start, eventNumber: eventNumber)
    defer {
      HeldInputTracker.shared.setDrag(pid: pid, wid: wid, foreground: foreground, point: nil)
      try? postMouse(.leftMouseUp, lastPoint, pid, wid, .left, 1, foreground, eventNumber: eventNumber)
    }
    let stepsPerSegment = pts.count == 2 ? 12 : 6
    for i in 0..<(pts.count - 1) {
      let from = pts[i]
      let to = pts[i + 1]
      for n in 1...stepsPerSegment {
        let t = Double(n) / Double(stepsPerSegment)
        let point = CGPoint(x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t)
        try postMouse(.leftMouseDragged, point, pid, wid, .left, 1, foreground, eventNumber: eventNumber)
        lastPoint = point
        HeldInputTracker.shared.setDrag(pid: pid, wid: wid, foreground: foreground, point: point, eventNumber: eventNumber)
        Thread.sleep(forTimeInterval: 0.008)
      }
    }
    try applyActionSettle(args)
    return pointerDispatch(pts)
  case "drag_handle":
    let phase = try string(args, "phase")
    let fg = args["delivery_mode"] as? String == "foreground"
    let pt: CGPoint
    if phase == "start" {
      pt = try coordinate(args)
      try postMouse(.mouseMoved, pt, pid, wid, .left, 1, fg)
      let eventNumber = HeldInputTracker.shared.nextMouseEventNumber()
      try postMouse(.leftMouseDown, pt, pid, wid, .left, 1, fg, eventNumber: eventNumber)
      HeldInputTracker.shared.setDrag(pid: pid, wid: wid, foreground: fg, point: pt, eventNumber: eventNumber)
    } else if phase == "move_to" {
      guard let cur = HeldInputTracker.shared.currentDrag(), cur.pid == pid, cur.wid == wid else {
        try fail("drag_handle has not started on this window")
      }
      pt = try coordinate(args)
      try postMouse(.leftMouseDragged, pt, pid, wid, .left, 1, cur.foreground, eventNumber: cur.eventNumber)
      HeldInputTracker.shared.setDrag(pid: pid, wid: wid, foreground: cur.foreground, point: pt, eventNumber: cur.eventNumber)
    } else {
      let cur = HeldInputTracker.shared.currentDrag()
      pt = (args["x"] != nil && args["y"] != nil) ? (try coordinate(args)) : (cur?.point ?? CGPoint.zero)
      let useFg = cur?.foreground ?? fg
      HeldInputTracker.shared.setDrag(pid: pid, wid: wid, foreground: useFg, point: nil)
      try postMouse(.leftMouseUp, pt, pid, wid, .left, 1, useFg, eventNumber: cur?.eventNumber ?? 0)
    }
    try applyActionSettle(args)
    return pointerDispatch([pt])
  case "wait_until":
    let timeoutMs = max(10, min(5000, (args["timeout_ms"] as? Int) ?? 1000))
    let targetEl = (args["element_token"] != nil) ? (try? targetElement(args)) : nil
    let deadline = Date().addingTimeInterval(Double(timeoutMs) / 1000.0)
    let startedAt = Date()
    var matched = false
    while Date() <= deadline {
      try checkIntervention()
      if predicateMatches(targetEl, args, pid: pid, row: row) {
        matched = true
        break
      }
      Thread.sleep(forTimeInterval: 0.025)
    }
    if !matched {
      try fail("wait_until timed out before predicate matched")
    }
    return [
      "ok": true, "verified": true, "effect": "confirmed",
      "waited_ms": Date().timeIntervalSince(startedAt) * 1000,
    ]
  case "assert_ax":
    let targetEl = (args["element_token"] != nil) ? (try? targetElement(args)) : nil
    guard predicateMatches(targetEl, args, pid: pid, row: row) else {
      try fail("assert_ax predicate failed")
    }
    return ["ok": true, "verified": true, "effect": "confirmed"]
  default: try fail("unsupported native action")
  }
  return ["ok": true, "effect": "unverifiable", "verified": false, "status": "dispatched"]
}
final class PreviewStreamManager: NSObject, SCStreamOutput, SCStreamDelegate {
  static let shared = PreviewStreamManager()
  private let lock = NSLock()
  private let queue = DispatchQueue(label: "kageha.preview.stream", qos: .utility)
  private var stream: SCStream?
  private var active = false
  private var targetPID = 0
  private var targetWID = 0
  private var windowFrame = CGRect.zero
  private var allowedBundles: [String] = []
  private var cachedRedactions: [CGRect] = []
  private var redactionsCheckedAt = Date.distantPast
  private var seq: UInt64 = 0
  private var latestJpegBase64: String?
  private var latestWidth = 0
  private var latestHeight = 0
  private var latestTimestampMs: Double = 0
  private var lastError: String?
  private var codec = "jpeg"
  private var configuredFps = 4
  private let h264Encoder = H264StreamEncoder()

  func start(
    pid: Int, wid: Int, maxDim: Int, fps: Int, codec requestedCodec: String = "jpeg",
    allowed: [String] = []
  ) throws -> [String: Any] {
    guard CGPreflightScreenCaptureAccess() else {
      try fail("Screen Recording permission is not granted to this native helper; no prompt was requested")
    }
    let normalizedCodec = requestedCodec == "h264" ? "h264" : "jpeg"
    let boundedFps = max(1, min(60, fps))
    lock.lock()
    let alreadyRunning =
      active && targetPID == pid && targetWID == wid && stream != nil && codec == normalizedCodec
      && configuredFps == boundedFps && allowedBundles == allowed
    if alreadyRunning {
      lock.unlock()
      return status(afterSeq: 0, drain: false)
    }
    lock.unlock()
    stop()
    let content = try getContent(force: true)
    guard
      let window = content.windows.first(where: {
        $0.windowID == CGWindowID(wid) && $0.owningApplication?.processID == pid_t(pid)
      })
    else { try fail("window absent from ScreenCaptureKit inventory") }
    let filter = SCContentFilter(desktopIndependentWindow: window)
    let config = SCStreamConfiguration()
    let scale = Double(filter.pointPixelScale)
    let clampedMax = Double(max(128, min(1920, maxDim)))
    let ratio = min(1.0, clampedMax / max(1.0, max(window.frame.width * scale, window.frame.height * scale)))
    var targetW = max(64, Int((window.frame.width * scale * ratio).rounded()))
    var targetH = max(64, Int((window.frame.height * scale * ratio).rounded()))
    if normalizedCodec == "h264" {
      targetW &= ~1
      targetH &= ~1
      _ = h264Encoder.configure(width: targetW, height: targetH, fps: boundedFps)
    }
    config.width = targetW
    config.height = targetH
    config.pixelFormat = kCVPixelFormatType_32BGRA
    config.scalesToFit = true
    config.showsCursor = false
    config.queueDepth = normalizedCodec == "h264" ? 4 : 2
    config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(boundedFps))

    let newStream = SCStream(filter: filter, configuration: config, delegate: self)
    try newStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
    let semaphore = DispatchSemaphore(value: 0)
    var startError: Error?
    newStream.startCapture { error in
      startError = error
      semaphore.signal()
    }
    guard semaphore.wait(timeout: .now() + 3) == .success else {
      try fail("ScreenCaptureKit live stream startup timed out")
    }
    if let err = startError {
      try fail("ScreenCaptureKit live stream failed: \(err.localizedDescription)")
    }
    lock.lock()
    stream = newStream
    active = true
    targetPID = pid
    targetWID = wid
    windowFrame = window.frame
    allowedBundles = allowed
    cachedRedactions = []
    redactionsCheckedAt = Date.distantPast
    latestJpegBase64 = nil
    codec = normalizedCodec
    configuredFps = boundedFps
    latestWidth = targetW
    latestHeight = targetH
    lastError = nil
    lock.unlock()
    return status(afterSeq: 0, drain: false)
  }

  func stop() {
    lock.lock()
    let current = stream
    stream = nil
    active = false
    targetPID = 0
    targetWID = 0
    windowFrame = CGRect.zero
    allowedBundles = []
    cachedRedactions = []
    latestJpegBase64 = nil
    lock.unlock()
    if let current = current {
      let sem = DispatchSemaphore(value: 0)
      current.stopCapture { _ in sem.signal() }
      _ = sem.wait(timeout: .now() + 1)
    }
    // Finish any callbacks that had already accepted a frame before stopping the encoder.
    queue.sync {}
    h264Encoder.stop()
  }

  func matches(pid: Int, wid: Int, allowed: [String]) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    return active && targetPID == pid && targetWID == wid && allowedBundles == allowed
  }

  func status(afterSeq: UInt64, drain: Bool = false) -> [String: Any] {
    lock.lock()
    let isActive = active
    let pid = targetPID
    let wid = targetWID
    let activeCodec = codec
    let w = latestWidth
    let h = latestHeight
    let ts = latestTimestampMs
    let jpegSeq = seq
    let jpegData = latestJpegBase64
    let err = lastError
    lock.unlock()

    if activeCodec == "h264" {
      let (samples, headSeq) = h264Encoder.drainFrames(afterSeq: afterSeq)
      let selected: [EncodedH264Sample] = drain ? samples : (samples.last.map { [$0] } ?? [])
      let framesPayload: [[String: Any]] = selected.map { s in
        var item: [String: Any] = [
          "seq": s.seq,
          "keyframe": s.keyframe,
          "width": s.width,
          "height": s.height,
          "timestamp_ms": s.timestampMs,
          "sample_base64": s.sampleBase64,
          "codec": s.codecString,
        ]
        if let avcc = s.avccBase64 {
          item["avcc_base64"] = avcc
        }
        return item
      }
      let latest = selected.last
      var reply: [String: Any] = [
        "ok": true,
        "streaming": isActive,
        "pid": pid,
        "window_id": wid,
        "codec": "h264",
        "mime": "video/h264",
        "seq": headSeq,
        "has_frame": !selected.isEmpty,
        "width": latest?.width ?? w,
        "height": latest?.height ?? h,
        "timestamp_ms": latest?.timestampMs ?? ts,
        "frames": framesPayload,
      ]
      if let err, !err.isEmpty {
        reply["error"] = err
      }
      return reply
    }

    let hasFrame = jpegSeq > afterSeq && jpegData != nil
    var reply: [String: Any] = [
      "ok": true,
      "streaming": isActive,
      "pid": pid,
      "window_id": wid,
      "codec": "jpeg",
      "seq": jpegSeq,
      "has_frame": hasFrame,
      "width": w,
      "height": h,
      "timestamp_ms": ts,
      "mime": "image/jpeg",
      "data_base64": hasFrame ? (jpegData ?? "") : "",
    ]
    if let err, !err.isEmpty {
      reply["error"] = err
    }
    return reply
  }

  func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
    guard type == .screen, CMSampleBufferIsValid(sampleBuffer),
      let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer)
    else { return }
    let width = CVPixelBufferGetWidth(pixelBuffer)
    let height = CVPixelBufferGetHeight(pixelBuffer)
    guard width > 0, height > 0 else { return }

    lock.lock()
    guard active, self.stream === stream else { lock.unlock(); return }
    let pid = targetPID
    let wid = targetWID
    let frame = windowFrame
    let activeCodec = codec
    var redactions = cachedRedactions
    let refreshRedactions = Date().timeIntervalSince(redactionsCheckedAt) > 0.25
    lock.unlock()

    if refreshRedactions && frame.width > 0 {
      redactions = collectPixelRedactionRects(
        targetPID: pid, targetWindowID: wid, windowRect: frame, blockedURLs: [], isolatedWindow: true)
      lock.lock()
      cachedRedactions = redactions
      redactionsCheckedAt = Date()
      lock.unlock()
    }

    if activeCodec == "h264" {
      h264Encoder.encode(sampleBuffer: sampleBuffer, redactions: redactions, windowRect: frame)
      lock.lock()
      latestWidth = width
      latestHeight = height
      latestTimestampMs = Date().timeIntervalSince1970 * 1000
      lastError = nil
      lock.unlock()
      return
    }

    CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
    let bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer)
    guard let baseAddress = CVPixelBufferGetBaseAddress(pixelBuffer) else { return }
    let data = Data(bytes: baseAddress, count: bytesPerRow * height)
    guard let provider = CGDataProvider(data: data as CFData),
      let rawImage = CGImage(
        width: width,
        height: height,
        bitsPerComponent: 8,
        bitsPerPixel: 32,
        bytesPerRow: bytesPerRow,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGBitmapInfo(
          rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue),
        provider: provider,
        decode: nil,
        shouldInterpolate: true,
        intent: .defaultIntent
      )
    else { return }

    guard let image = redactCGImageIfNeeded(rawImage, windowRect: frame, redactions: redactions) else { return }

    let encoded = NSMutableData()
    guard
      let dest = CGImageDestinationCreateWithData(encoded, UTType.jpeg.identifier as CFString, 1, nil)
    else { return }
    CGImageDestinationAddImage(dest, image, [kCGImageDestinationLossyCompressionQuality: 0.72] as CFDictionary)
    guard CGImageDestinationFinalize(dest) else { return }
    let b64 = (encoded as Data).base64EncodedString()
    lock.lock()
    seq &+= 1
    latestJpegBase64 = b64
    latestWidth = width
    latestHeight = height
    latestTimestampMs = Date().timeIntervalSince1970 * 1000
    lastError = nil
    lock.unlock()
  }

  func stream(_ stream: SCStream, didStopWithError error: Error) {
    lock.lock()
    defer { lock.unlock() }
    guard self.stream === stream else { return }
    active = false
    lastError = error.localizedDescription
  }
}

func installedApplicationInventory(excluding runningBundleIDs: Set<String>) -> [[String: Any]] {
  let dirs = [
    "/Applications",
    "/System/Applications",
    "/System/Applications/Utilities",
    (NSHomeDirectory() as NSString).appendingPathComponent("Applications"),
  ]
  var seen = runningBundleIDs
  var rows: [[String: Any]] = []
  let fm = FileManager.default
  for dir in dirs {
    guard let entries = try? fm.contentsOfDirectory(atPath: dir) else { continue }
    for entry in entries.sorted() where entry.lowercased().hasSuffix(".app") {
      let full = (dir as NSString).appendingPathComponent(entry)
      let url = URL(fileURLWithPath: full)
      guard let bundle = Bundle(url: url), let bid = bundle.bundleIdentifier, !bid.isEmpty else { continue }
      let lower = bid.lowercased()
      if seen.contains(lower) || hardDeniedBundleIDs.contains(lower) { continue }
      seen.insert(lower)
      let displayName =
        (bundle.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String)
        ?? (bundle.object(forInfoDictionaryKey: "CFBundleName") as? String)
        ?? url.deletingPathExtension().lastPathComponent
      rows.append([
        "name": displayName,
        "bundle_id": bid,
        "path": full,
        "running": false,
        "active": false,
        "frontmost": false,
        "windows": [],
      ])
    }
  }
  return rows
}

func call(_ request: [String: Any]) throws -> [String: Any] {
  guard let method = request["method"] as? String, let args = request["args"] as? [String: Any]
  else { try fail("invalid platform request") }
  switch method {
  case "request_permission":
    let kind = try string(args, "kind")
    let openSettings = args["open_settings"] as? Bool ?? false
    if kind == "screen_recording" {
      _ = CGRequestScreenCaptureAccess()
    } else if kind == "accessibility" {
      _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
    } else if kind == "input_monitoring" {
      _ = CGRequestListenEventAccess()
    } else { try fail("unsupported permission request") }
    let openedSettings = openSettings ? openMacPermissionPane(kind) : false
    return [
      "ok": true,
      "accessibility": AXIsProcessTrusted(),
      "screen_recording": CGPreflightScreenCaptureAccess(),
      "input_monitoring": CGPreflightListenEventAccess(),
      "opened_settings": openedSettings,
      "restart_may_be_required": true,
    ]
  case "release_held_inputs":
    HeldInputTracker.shared.releaseAll()
    return ["ok": true]
  case "input_activity":
    if args["clear_background"] as? Bool == true {
      HeldInputTracker.shared.releaseAll()
      HumanInputMonitor.shared.clearBackgroundTarget()
      return ["ok": true]
    }
    if args["pid"] != nil || args["window_id"] != nil {
      let pid = try integer(args, "pid")
      let wid = try integer(args, "window_id")
      return HumanInputMonitor.shared.snapshot(target: (pid, wid))
    }
    return HumanInputMonitor.shared.snapshot()
  case "check_permissions":
    return [
      "ok": true, "accessibility": AXIsProcessTrusted(),
      "screen_recording": CGPreflightScreenCaptureAccess(),
      "input_monitoring":CGPreflightListenEventAccess(),
    ]
  case "list_apps":
    let windows = windowRows()
    let frontmostPID = axPID(focusedApplication())
    var runningBundles = Set<String>()
    var apps = NSWorkspace.shared.runningApplications.filter { $0.activationPolicy == .regular }.map
    { app -> [String: Any] in
      let pid = Int(app.processIdentifier)
      let bid = app.bundleIdentifier ?? ""
      if !bid.isEmpty { runningBundles.insert(bid.lowercased()) }
      return [
        "pid": pid, "name": app.localizedName ?? "", "bundle_id": bid,
        "running": true, "active": frontmostPID == pid, "frontmost": frontmostPID == pid,
        "windows": windows.filter { $0["pid"] as? Int == pid },
      ]
    }
    if args["include_installed"] as? Bool != false {
      apps.append(contentsOf: installedApplicationInventory(excluding: runningBundles))
    }
    return ["ok": true, "apps": apps]
  case "list_windows":
    let pid = try integer(args, "pid")
    try requireAllowedBundle(pid: pid, args)
    var rows = windowRows(pid: pid).map { original -> [String: Any] in
      var row = original
      let title = row["title"] as? String ?? ""
      if let element = try? axWindow(pid, row) {
        row["ax_window"] = true
        if title.isEmpty { row["title"] = axString(element, kAXTitleAttribute) }
      } else {
        row["ax_window"] = false
      }
      return row
    }
    if rows.contains(where: { $0["ax_window"] as? Bool == true }) {
      rows.removeAll {
        $0["ax_window"] as? Bool == false && ($0["title"] as? String ?? "").isEmpty
      }
    }
    rows.sort { a, b in
      let aRank = ((a["ax_window"] as? Bool == true) ? 2 : 0) + ((a["is_on_screen"] as? Bool == true) ? 1 : 0)
      let bRank = ((b["ax_window"] as? Bool == true) ? 2 : 0) + ((b["is_on_screen"] as? Bool == true) ? 1 : 0)
      return aRank > bRank
    }
    return ["ok": true, "windows": rows]
  case "capture_window":
    let pid = try integer(args, "pid")
    try requireAllowedBundle(pid: pid, args)
    let wid = try integer(args, "window_id")
    _ = try exactWindow(pid, wid)
    let (path, size, redactions, _) = try screenshot(pid, wid, args)
    return ["ok":true,"pid":pid,"window_id":wid,"screenshot_file_path":path,"width":size.width,"height":size.height,"redacted_regions":redactions]
  case "inspect_region":
    let pid = try integer(args, "pid")
    try requireAllowedBundle(pid: pid, args)
    let wid = try integer(args, "window_id")
    let row = try exactWindow(pid, wid)
    let winRect = windowRect(row)
    let zoom = (args["zoom"] as? Double) ?? 2.0
    let cropRect: CGRect
    if args["element_token"] != nil {
      let element = try targetElement(args)
      guard let origin = axPoint(element), let size = axSize(element) else {
        try fail("target element has no visual bounds for region crop")
      }
      let pad = CGFloat((args["padding"] as? Double) ?? 16.0)
      cropRect = CGRect(
        x: origin.x - winRect.minX - pad,
        y: origin.y - winRect.minY - pad,
        width: size.width + pad * 2,
        height: size.height + pad * 2
      )
    } else {
      guard
        let cx = (args["x"] as? NSNumber)?.doubleValue,
        let cy = (args["y"] as? NSNumber)?.doubleValue,
        let cw = (args["width"] as? NSNumber)?.doubleValue,
        let ch = (args["height"] as? NSNumber)?.doubleValue
      else {
        try fail("inspect_region requires element_token or numeric x, y, width, height")
      }
      cropRect = CGRect(x: cx, y: cy, width: cw, height: ch)
    }
    let (fullImg, frame, redactions, scale) = try captureRedactedWindowCGImage(
      pid, wid, maxImageDimension: 0, policy: args)
    guard let (cropped, resolvedCrop) = cropAndScaleCGImage(fullImg, windowRect: frame, cropRect: cropRect, zoom: zoom) else {
      try fail("failed to crop window region")
    }
    let format = args["image_format"] as? String ?? "png"
    let outPath =
      (args["screenshot_out_file"] as? String) ?? NSTemporaryDirectory()
      + "kageha-region-\(getpid())-\(wid).\(format == "jpeg" ? "jpg" : "png")"
    try encodeCGImageToFile(cropped, outFile: outPath, format: format)
    return [
      "ok": true,
      "pid": pid,
      "window_id": wid,
      "screenshot_file_path": outPath,
      "width": cropped.width,
      "height": cropped.height,
      "redacted_regions": redactions,
      "crop_bounds": [
        "x": Double(resolvedCrop.origin.x),
        "y": Double(resolvedCrop.origin.y),
        "width": Double(resolvedCrop.width),
        "height": Double(resolvedCrop.height),
        "zoom": zoom,
        "point_pixel_scale": scale,
      ],
    ]
  case "acquire_virtual_display":
    #if VIRTUAL_DISPLAY
    let w = (args["width"] as? Int) ?? 1920
    let h = (args["height"] as? Int) ?? 1080
    return VirtualDisplayManager.shared.acquire(width: w, height: h)
    #else
    return [
      "ok": false,
      "error": "Virtual display requires compiling kageha-computer with --features virtual-display",
    ]
    #endif
  case "release_virtual_display":
    #if VIRTUAL_DISPLAY
    VirtualDisplayManager.shared.release()
    #endif
    return ["ok": true]
  case "resolve_text_range":
    let pid = try integer(args, "pid")
    try requireAllowedBundle(pid: pid, args)
    let wid = try integer(args, "window_id")
    let row = try exactWindow(pid, wid)
    try requireAllowedBrowserURL(pid, try? axWindow(pid, row), row["title"] as? String ?? "", args)
    let element = try targetElement(args)
    let capSize = snapshots[key(session(args), pid, wid)]?.capture
    return try resolveTextRangeBounds(
      element, args: args, windowRect: windowRect(row), captureSize: capSize)
  case "start_preview_stream":
    // ScreenCaptureKit frames are asynchronous and carry no browser URL identity.
    // The still-preview path can recheck the exact window around each capture.
    if (args["blocked_urls"] as? [String])?.isEmpty == false {
      try fail("URL restrictions require still preview")
    }
    let pid = try integer(args, "pid")
    try requireAllowedBundle(pid: pid, args)
    let wid = try integer(args, "window_id")
    _ = try exactWindow(pid, wid)
    let maxDim = (args["max_image_dimension"] as? Int) ?? 960
    let fps = (args["fps"] as? Int) ?? 4
    let codec = (args["codec"] as? String) ?? "jpeg"
    let allowed = args["allowed_bundle_ids"] as? [String] ?? []
    return try PreviewStreamManager.shared.start(
      pid: pid, wid: wid, maxDim: maxDim, fps: fps, codec: codec, allowed: allowed)
  case "poll_preview_frame":
    if args["pid"] != nil || args["window_id"] != nil {
      let pid = try integer(args, "pid")
      let wid = try integer(args, "window_id")
      let allowed = args["allowed_bundle_ids"] as? [String] ?? []
      guard (args["blocked_urls"] as? [String])?.isEmpty != false,
        PreviewStreamManager.shared.matches(pid: pid, wid: wid, allowed: allowed)
      else { try fail("Preview stream does not match the current window or capture policy") }
      try requireAllowedBundle(pid: pid, args)
      _ = try exactWindow(pid, wid)
    }
    let afterSeq = UInt64(max(0, (args["after_seq"] as? Int) ?? 0))
    let drain = args["drain"] as? Bool ?? false
    return PreviewStreamManager.shared.status(afterSeq: afterSeq, drain: drain)
  case "stop_preview_stream":
    PreviewStreamManager.shared.stop()
    return ["ok": true, "streaming": false]
  case "get_window_state": return try state(args)
  case "execute_batch":
    let steps: [[String: Any]]
    do {
      guard let rawSteps = args["steps"] as? [[String: Any]], (1...24).contains(rawSteps.count) else {
        try fail("batch requires 1..24 steps")
      }
      steps = rawSteps
      // Preflight the whole plan before any mutation, including native
      // handle ownership and public AX action availability.
      for step in steps {
        guard let method = step["method"] as? String, let input = step["args"] as? [String: Any]
        else { try fail("invalid batch step") }
        try validateAction(method, input)
      }
    } catch let failure as NativeFailure {
      throw NativeFailure(message: failure.message, executionPhase: "not_dispatched")
    }
    executingBatch = true
    defer {
      executingBatch = false
      HeldInputTracker.shared.releaseAll()
      for step in steps {
        if let input = step["args"] as? [String: Any], let pid = input["pid"] as? Int,
          let wid = input["window_id"] as? Int
        {
          snapshots.removeValue(forKey: key(session(input), pid, wid))
        }
      }
    }
    var results: [[String: Any]] = []
    for step in steps {
      let method = step["method"] as! String
      let input = step["args"] as! [String: Any]
      let started = Date()
      do {
        let result = try action(method, input)
        let stepOk = (result["ok"] as? Bool) ?? true
        results.append([
          "method": method, "ok": stepOk, "result": result,
          "wall_ms": Date().timeIntervalSince(started) * 1000,
        ])
        if !stepOk { break }
      } catch let failure as NativeFailure {
        results.append(["method": method, "ok": false, "error": failure.message])
        break
      }
    }
    return [
      "ok": results.count == steps.count && results.allSatisfy { $0["ok"] as? Bool == true },
      "steps": results,
    ]
  case "launch_app":
    // Launching the application is separate from selecting a window.
    let identifier: String
    let url: URL?
    if let bundleID = args["bundle_id"] as? String, !bundleID.isEmpty {
      identifier = bundleID
      url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleID)
    } else if let name = args["name"] as? String, !name.isEmpty {
      identifier = name
      url = NSWorkspace.shared.fullPath(forApplication: name).map { URL(fileURLWithPath: $0) }
    } else {
      try fail("launch_app requires an installed app name or bundle_id")
    }
    guard let url = url, url.pathExtension.lowercased() == "app",
      let resolvedBundleID = Bundle(url: url)?.bundleIdentifier
    else { try fail("installed application was not found: \(identifier)") }
    try requireAllowedBundle(resolvedBundleID, args)
    if let revealPath = args["reveal_path"] as? String, !revealPath.isEmpty {
      guard resolvedBundleID.caseInsensitiveCompare("com.apple.finder") == .orderedSame,
        revealPath.hasPrefix("/"),
        !revealPath.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) })
      else { try fail("reveal_path requires an absolute non-control path with com.apple.finder") }
    }
    let config = NSWorkspace.OpenConfiguration()
    config.activates = args["activate"] as? Bool ?? false
    let semaphore = DispatchSemaphore(value: 0)
    var running: NSRunningApplication?
    var failure: Error?
    NSWorkspace.shared.openApplication(at: url, configuration: config) { app, error in
      running = app
      failure = error
      semaphore.signal()
    }
    guard semaphore.wait(timeout: .now() + 5) == .success, let app = running else {
      try fail("app launch failed: \(failure?.localizedDescription ?? "timeout")")
    }
    if let revealPath = args["reveal_path"] as? String, !revealPath.isEmpty {
      NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: revealPath)])
    }
    return [
      "ok": true, "pid": app.processIdentifier, "name": app.localizedName ?? identifier,
      "bundle_id": app.bundleIdentifier ?? identifier,
      "windows": windowRows(pid: Int(app.processIdentifier)),
    ]
  case "bring_to_front":
    try fail("bring_to_front is unsupported by the background-only native backend")
  default: return try action(method, args)
  }
}
@_cdecl("kageha_platform_call")
public func kagehaPlatformCall(_ input: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
  autoreleasepool {
    let output: [String: Any]
    do {
      guard
        let request = try JSONSerialization.jsonObject(with: Data(String(cString: input).utf8))
          as? [String: Any]
      else { try fail("request must be an object") }
      output = try call(request)
    } catch let failure as NativeFailure { output = ["error": failure.message, "execution_phase": failure.executionPhase] } catch {
      output = ["error": error.localizedDescription]
    }
    guard let data = try? JSONSerialization.data(withJSONObject: output, options: [.sortedKeys]),
      let text = String(data: data, encoding: .utf8)
    else { return strdup("{\"error\":\"platform serialization failed\"}") }
    return strdup(text)
  }
}
@_cdecl("kageha_platform_free")
public func kagehaPlatformFree(_ input: UnsafeMutablePointer<CChar>?) { free(input) }
