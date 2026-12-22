import VideoToolbox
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
  guard n.doubleValue > 0, n.doubleValue <= maximum else { try fail("\(name) is outside the native identifier range") }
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
  guard let raw = value, CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
  var p = CGPoint.zero
  return AXValueGetValue(raw as! AXValue, .cgPoint, &p) ? p : nil
}
func axSize(_ e: AXUIElement) -> CGSize? { return sizeValue(attr(e, kAXSizeAttribute)) }
func sizeValue(_ value: CFTypeRef?) -> CGSize? {
  guard let raw = value, CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
  var p = CGSize.zero
  return AXValueGetValue(raw as! AXValue, .cgSize, &p) ? p : nil
}
func bounds(_ r: CGRect) -> [String: Any] {
  return [
    "x": Double(r.minX), "y": Double(r.minY), "width": Double(r.width), "height": Double(r.height),
  ]
}
struct DesktopWindow {
  let id: Int, pid: Int, frame: CGRect, layer: Int, alpha: Double, onScreen: Bool, title: String
}
private let excludedElevatedBundles: Set<String> = [
  "com.apple.dock", "com.apple.notificationcenterui", "com.apple.controlcenter",
  "com.apple.windowmanager", "com.apple.wallpaper.agent", "com.apple.screencaptureui",
  "com.apple.systemuiserver", "com.apple.loginwindow", "com.apple.universalaccessauthwarn",
]
func desktopWindowsRaw(onScreenOnly: Bool = false) -> [DesktopWindow]? {
  let opts: CGWindowListOption = onScreenOnly ? [.optionOnScreenOnly, .excludeDesktopElements] : [.optionAll, .excludeDesktopElements]
  guard let raw = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] else { return nil }
  return raw.compactMap { row in
    guard let owner = row[kCGWindowOwnerPID as String] as? Int, owner > 0,
      let wid = row[kCGWindowNumber as String] as? Int, wid > 0,
      let b = row[kCGWindowBounds as String] as? [String: Any],
      let rect = CGRect(dictionaryRepresentation: b as CFDictionary),
      rect.origin.x.isFinite, rect.origin.y.isFinite, rect.width.isFinite, rect.height.isFinite,
      rect.width > 1, rect.height > 1
    else { return nil }
    return DesktopWindow(
      id: wid, pid: owner, frame: rect,
      layer: row[kCGWindowLayer as String] as? Int ?? 0,
      alpha: row[kCGWindowAlpha as String] as? Double ?? 1.0,
      onScreen: row[kCGWindowIsOnscreen as String] as? Bool ?? false,
      title: row[kCGWindowName as String] as? String ?? ""
    )
  }
}
func desktopWindows(onScreenOnly: Bool = false) -> [DesktopWindow] {
  desktopWindowsRaw(onScreenOnly: onScreenOnly) ?? []
}
func isElevatedWindowEligible(_ w: DesktopWindow, screens: [CGRect], overlays: Set<CGWindowID>, selfPID: Int, appCache: inout [Int: NSRunningApplication?]) -> Bool {
  let upperLayer = Int(CGWindowLevelForKey(.helpWindow))
  guard w.layer > 0, w.layer < upperLayer, w.onScreen, w.alpha > 0.01,
    w.pid != selfPID, !overlays.contains(CGWindowID(w.id)),
    w.frame.width >= 24, w.frame.height >= 16,
    screens.contains(where: { $0.intersects(w.frame) })
  else { return false }
  let app: NSRunningApplication?
  if let cached = appCache[w.pid] { app = cached } else {
    let found = NSRunningApplication(processIdentifier: pid_t(w.pid))
    appCache[w.pid] = found; app = found
  }
  guard let running = app, running.activationPolicy == .regular || running.activationPolicy == .accessory,
    let bid = running.bundleIdentifier?.lowercased(), !bid.isEmpty,
    !excludedElevatedBundles.contains(bid), !hardDeniedBundleIDs.contains(bid)
  else { return false }
  return true
}
func windowRows(pid: Int? = nil) -> [[String: Any]] {
  let overlays = AnnotationOverlay.windowIDs, selfPID = Int(getpid())
  let screens = NSScreen.screens.map { CGRect(x: $0.frame.minX, y: CGDisplayBounds(CGMainDisplayID()).height - $0.frame.maxY, width: $0.frame.width, height: $0.frame.height) }
  var appCache: [Int: NSRunningApplication?] = [:]
  return desktopWindows(onScreenOnly: false).compactMap { w in
    guard pid == nil || w.pid == pid else { return nil }
    if w.layer == 0 {
      if w.title.isEmpty && w.frame.minY == 0 && w.frame.height <= 38 && w.frame.width >= 600 { return nil }
      return ["window_id": w.id, "pid": w.pid, "title": w.title, "bounds": bounds(w.frame), "is_on_screen": w.onScreen, "layer": 0, "kind": "standard"]
    }
    guard isElevatedWindowEligible(w, screens: screens, overlays: overlays, selfPID: selfPID, appCache: &appCache) else { return nil }
    return ["window_id": w.id, "pid": w.pid, "title": w.title, "bounds": bounds(w.frame), "is_on_screen": true, "layer": w.layer, "kind": "floating"]
  }
}
func windowRect(_ row: [String: Any]) -> CGRect {
  let b = row["bounds"] as! [String: Any]
  return CGRect(
    x: b["x"] as! Double, y: b["y"] as! Double, width: b["width"] as! Double,
    height: b["height"] as! Double)
}
let hardDeniedBundleIDs: Set<String> = [
  "com.apple.loginwindow", "com.apple.securityagent", "com.apple.localauthenticationremoteservice",
  "com.apple.screencontinuity", "com.apple.passwords", "com.apple.keychainaccess",
  "com.1password.1password", "com.1password.safari", "com.agilebits.onepassword7",
  "com.bitwarden.desktop", "org.keepassxc.keepassxc", "com.dashlane.dashlanephonefinal",
  "com.lastpass.lastpass", "com.nordsec.nordpass", "me.proton.pass.electron", "me.proton.pass.catalyst",
]
let terminalBundleIDs: Set<String> = [
  "com.apple.terminal", "com.googlecode.iterm2", "dev.warp.warp-stable", "net.kovidgoyal.kitty",
  "com.github.wez.wezterm", "com.mitchellh.ghostty", "com.raphaelamorim.rio", "dev.commandline.waveterm",
]
func terminalsAllowed(_ args: [String: Any] = [:]) -> Bool {
  (args["allow_terminals"] as? Bool) ?? (ProcessInfo.processInfo.environment["KAGEHA_COMPUTER_ALLOW_TERMINALS"] == "1")
}
func effectiveDeniedBundleIDs(allowTerminals: Bool, allowed: [String] = []) -> Set<String> {
  allowTerminals ? hardDeniedBundleIDs : hardDeniedBundleIDs.union(terminalBundleIDs.subtracting(Set(allowed.map { $0.lowercased() })))
}
private let axCopyActionNamesCrashBundles: Set<String> = ["com.apple.freeform"]
func safeActionNames(_ element: AXUIElement, pid: Int? = nil) -> [String] {
  var elemPid: pid_t = 0
  let resolvedPid = pid ?? (AXUIElementGetPid(element, &elemPid) == .success ? Int(elemPid) : 0)
  if resolvedPid > 0, let bid = bundleID(for: resolvedPid)?.lowercased(), axCopyActionNamesCrashBundles.contains(bid) { return [] }
  var names: CFArray?
  return AXUIElementCopyActionNames(element, &names) == .success ? (names as? [String] ?? []) : []
}
func bundleID(for pid: Int) -> String? { NSRunningApplication(processIdentifier: pid_t(pid))?.bundleIdentifier }
enum ScreenPointHit { case window(pid: Int, wid: Int), desktop, unresolved }
func screenPointHit(at point: CGPoint) -> ScreenPointHit {
  guard Thread.isMainThread, let visible = desktopWindowsRaw(onScreenOnly: true) else { return .unresolved }
  let overlays = AnnotationOverlay.windowIDs, selfPID = Int(getpid())
  let mainHeight = CGDisplayBounds(CGMainDisplayID()).height
  let appKitPt = NSPoint(x: point.x, y: mainHeight - point.y)
  var hitNum = 0
  var below = 0
  for _ in 0..<8 {
    let candidate = MainActor.assumeIsolated {
      _ = NSApplication.shared
      return NSWindow.windowNumber(at: appKitPt, belowWindowWithWindowNumber: below)
    }
    if candidate <= 0 { hitNum = 0; break }
    if overlays.contains(CGWindowID(candidate)) { below = candidate; continue }
    hitNum = candidate; break
  }
  if hitNum > 0 {
    guard let w = visible.first(where: { $0.id == hitNum }), w.pid != selfPID else { return .unresolved }
    return .window(pid: w.pid, wid: w.id)
  }
  // AppKit reported no window at this point. If WindowServer still reports a visible
  // non-overlay window covering this point, ownership is contradictory: fail closed.
  for w in visible {
    if overlays.contains(CGWindowID(w.id)) || w.pid == selfPID || w.alpha <= 0.01 { continue }
    if w.frame.contains(point) { return .unresolved }
  }
  let onDisplay = NSScreen.screens.contains {
    CGRect(x: $0.frame.minX, y: mainHeight - $0.frame.maxY, width: $0.frame.width, height: $0.frame.height).contains(point)
  }
  return onDisplay ? .desktop : .unresolved
}
func requireAllowedScreenPoint(_ point: CGPoint, _ args: [String: Any]) throws {
  switch screenPointHit(at: point) {
  case let .window(pid, _):
    guard let bid = bundleID(for: pid), !bid.isEmpty else {
      try fail("screen_space_target_unresolved: cannot verify target application at point")
    }
    try requireAllowedBundle(bid, args)
  case .desktop:
    if !(args["allowed_bundle_ids"] as? [String] ?? []).isEmpty {
      try requireAllowedBundle(nil, args)
    }
  case .unresolved:
    try fail("screen_space_target_unresolved: cannot verify target window at point")
  }
}
func requireAllowedBundle(_ bid: String?, _ args: [String: Any]) throws {
  let id = bid ?? "", lower = id.lowercased()
  if hardDeniedBundleIDs.contains(lower) { try fail("app_denied: access to restricted system or credential app '\(id)' is blocked") }
  let allowed = args["allowed_bundle_ids"] as? [String] ?? []
  let explicitlyAllowed = !id.isEmpty && allowed.contains { $0.caseInsensitiveCompare(id) == .orderedSame }
  if terminalBundleIDs.contains(lower) && !terminalsAllowed(args) && !explicitlyAllowed { try fail("app_denied: terminal app '\(id)' is blocked by default; use the sandboxed shell tool or set KAGEHA_COMPUTER_ALLOW_TERMINALS=1") }
  if !allowed.isEmpty && !explicitlyAllowed { try fail("app_denied: bundle '\(id)' is outside allowed_bundle_ids") }
}
func attachmentPolicyOK(wid: CGWindowID, pid: Int, layer: Int, onScreen: Bool, alpha: Double, frame: CGRect, title: String,
                        args: [String: Any], screens: [CGRect], appCache: inout [Int: NSRunningApplication?]) -> Bool {
  let selfPID = Int(getpid()), overlays = AnnotationOverlay.windowIDs
  guard pid > 0, pid != selfPID, !overlays.contains(wid), frame.width > 0, frame.height > 0 else { return false }
  if layer == 0 && title.isEmpty && frame.minY == 0 && frame.height <= 38 && frame.width >= 600 { return false }
  if layer != 0 {
    let w = DesktopWindow(id: Int(wid), pid: pid, frame: frame, layer: layer, alpha: alpha, onScreen: onScreen, title: title)
    guard isElevatedWindowEligible(w, screens: screens, overlays: overlays, selfPID: selfPID, appCache: &appCache) else { return false }
  }
  guard let bid = bundleID(for: pid), !bid.isEmpty, (try? requireAllowedBundle(bid, args)) != nil else { return false }
  if (args["blocked_urls"] as? [String])?.isEmpty == false {
    let row: [String: Any] = ["window_id": Int(wid), "pid": pid, "title": title, "bounds": bounds(frame), "is_on_screen": onScreen, "layer": layer]
    if (try? requireAllowedBrowserURL(pid, try? axWindow(pid, row), title, args, requireKnownURL: true)) == nil { return false }
  }
  return true
}
func eligibleAttachmentWindow(_ wid: CGWindowID, _ args: [String: Any]) -> (pid: pid_t, frame: CGRect)? {
  let target = Int(wid), mainH = CGDisplayBounds(CGMainDisplayID()).height
  let screens = NSScreen.screens.map { CGRect(x: $0.frame.minX, y: mainH - $0.frame.maxY, width: $0.frame.width, height: $0.frame.height) }
  var appCache: [Int: NSRunningApplication?] = [:]
  guard let w = desktopWindows().first(where: { $0.id == target }),
        attachmentPolicyOK(wid: wid, pid: w.pid, layer: w.layer, onScreen: w.onScreen, alpha: w.alpha,
                           frame: w.frame, title: w.title, args: args, screens: screens, appCache: &appCache) else { return nil }
  return (pid_t(w.pid), w.frame)
}
func requireAllowedBundle(pid: Int, _ args: [String: Any]) throws { try requireAllowedBundle(bundleID(for: pid), args) }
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
  if requireKnownURL && browser && locations.isEmpty { try fail("url_unverified: the browser window URL could not be checked for capture") }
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
  guard let row = windowRows(pid: pid).first(where: { $0["window_id"] as? Int == wid }) else { try fail("target window no longer belongs to the requested pid") }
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
  if let main = axElement(app, kAXMainWindowAttribute) { pending.append((main, 0)) }
  if let focusedEl = axElement(app, kAXFocusedUIElementAttribute), let cw = containingWindow(focusedEl) {
    pending.append((cw, 0))
  }
  let deadline = Date().addingTimeInterval(0.5)
  var candidates: [AXUIElement] = []
  // Sheets need not appear in AXWindows. Enumerate only window/sheet edges,
  // not arbitrary controls, with bounded depth, count, time and exact ownership.
  while !pending.isEmpty {
    guard candidates.count < 64, Date() < deadline else { try fail("AX window/sheet inventory incomplete; refusing another window") }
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
  guard pending.isEmpty else { try fail("AX window/sheet inventory incomplete; refusing another window") }
  let target = windowRect(row)
  let identities = candidates.map { e in
    let rect = axPoint(e).flatMap { point in axSize(e).map { CGRect(origin: point, size: $0) } }
    // Some applications expose a native number through the public AX attribute
    // query API. Missing attributes fall back to unique process + geometry.
    return WindowIdentity(pid: axPID(e) ?? -1, nativeID: (attr(e, "AXWindowNumber") as? NSNumber)?.intValue, bounds: rect)
  }
  let identity = WindowIdentity(pid: pid, nativeID: row["window_id"] as? Int, bounds: target)
  let matchedIndex = matchingWindow(identity, identities)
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
  let elements: [AXUIElement]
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
func putBounded<V>(_ map: inout [String: V], _ order: inout [String], _ k: String, _ v: V) {
  map[k] = v; order.removeAll { $0 == k }; order.append(k)
  while order.count > 32 { map.removeValue(forKey: order.removeFirst()) }
}
func awaitResult<T>(_ label: String, _ run: (@escaping (T?, Error?) -> Void) -> Void) throws -> T {
  let sem = DispatchSemaphore(value: 0)
  var value: T?, failure: Error?
  run { value = $0; failure = $1; sem.signal() }
  guard sem.wait(timeout: .now() + 5) == .success else { try fail("\(label) timed out") }
  if let failure { try fail("\(label) failed: \(failure.localizedDescription)") }
  guard let value else { try fail("\(label) returned no content") }
  return value
}
func getContent(force: Bool = false) throws -> SCShareableContent {
  if !force, let cached = shareable, Date().timeIntervalSince(shareableAt) < 2 { return cached }
  let content: SCShareableContent = try awaitResult("ScreenCaptureKit window inventory") {
    SCShareableContent.getExcludingDesktopWindows(true, onScreenWindowsOnly: false, completionHandler: $0)
  }
  shareable = content; shareableAt = Date()
  return content
}
func captureImage(_ filter: SCContentFilter, _ config: SCStreamConfiguration) throws -> CGImage {
  try awaitResult("ScreenCaptureKit screenshot") {
    SCScreenshotManager.captureImage(contentFilter: filter, configuration: config, completionHandler: $0)
  }
}

func desktopContext(_ frame: CGRect) -> [String: Any] {
  let cursor = CGEvent(source: nil)?.location ?? .zero
  let app = NSWorkspace.shared.frontmostApplication
  return ["bounds": bounds(frame), "cursor": ["x": cursor.x, "y": cursor.y],
          "frontmost_app": app?.localizedName ?? "", "frontmost_bundle_id": app?.bundleIdentifier ?? ""]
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
  guard pid != getpid() else { try fail("cannot capture annotation windows") }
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
  let rawImage = try captureImage(filter, config)
  guard before == (try checkTarget(exactWindow(pid, wid))) else { try fail("url_changed: the browser window changed during capture") }
  return (rawImage, window.frame, 0, scale)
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
struct BaselineSnapshot { let id: String; let rows: [[String: Any]] }
var baselineRows: [String: BaselineSnapshot] = [:]
var baselineOrder: [String] = []
func rowSignature(_ row: [String: Any]) -> String {
  "\((row["menubar"] as? Bool) == true ? "m" : "w"):\(row["depth"] as? Int ?? 0):\(row["role"] as? String ?? ""):\(row["label"] as? String ?? "")"
}
func rowChanged(_ a: [String: Any], _ b: [String: Any]) -> Bool {
  (a["role"] as? String) != (b["role"] as? String) || (a["label"] as? String) != (b["label"] as? String)
    || (a["enabled"] as? Bool) != (b["enabled"] as? Bool) || (a["focused"] as? Bool) != (b["focused"] as? Bool)
    || (a["settable"] as? Bool) != (b["settable"] as? Bool) || "\(a["value"] ?? "")" != "\(b["value"] ?? "")"
    || (a["actions"] as? [String] ?? []) != (b["actions"] as? [String] ?? [])
    || (a["bounds"] as? [String: Double]) != (b["bounds"] as? [String: Double])
}
func formatDiffTag(_ r: [String: Any]) -> String {
  "[\(r["element_token"] as? String ?? "")] \(r["role"] as? String ?? "") \"\(r["label"] as? String ?? "")\"\(r["value"].map { " value=\($0)" } ?? "")\((r["focused"] as? Bool == true) ? " [focused]" : "")"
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
          if let id = r["identifier"] { stub["identifier"] = id }
          if let p = r["parent_index"] { stub["parent_index"] = p }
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
  var linkedLabels: [CFHashCode: [(AXUIElement, String)]] = [:]
  let names =
    [
      kAXRoleAttribute, kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute,
      kAXEnabledAttribute, kAXSubroleAttribute, kAXHelpAttribute, kAXFocusedAttribute,
      kAXPositionAttribute, kAXSizeAttribute, kAXIdentifierAttribute,
      "AXPlaceholderValue", kAXTitleUIElementAttribute,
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
    var label = (value(1) as? String).flatMap { $0.isEmpty ? nil : $0 }
      ?? (value(2) as? String).flatMap { $0.isEmpty ? nil : $0 }
      ?? (value(11) as? String).flatMap { $0.isEmpty ? nil : $0 } ?? ""
    if label.isEmpty, let titleEl = value(12), CFGetTypeID(titleEl as CFTypeRef) == AXUIElementGetTypeID() {
      let linkedElement = titleEl as! AXUIElement
      let hash = CFHash(linkedElement)
      if let cached = linkedLabels[hash]?.first(where: { CFEqual($0.0, linkedElement) }) { label = cached.1 }
      else {
        let linked = axString(linkedElement, kAXValueAttribute)
        label = linked.isEmpty ? axString(linkedElement, kAXTitleAttribute) : linked
        linkedLabels[hash, default: []].append((linkedElement, label))
      }
    }
    if label.isEmpty, let help = value(6) as? String, !help.isEmpty { label = help }
    let index = elements.count
    var row: [String: Any] = [
      "element_index": index, "element_token": "\(sid):\(index)", "role": role,
      "label": secure ? "[secure control]" : label, "depth": depth,
    ]
    if let identifier = value(10) as? String, !identifier.isEmpty { row["identifier"] = identifier }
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
      let actions = safeActionNames(element)
      if !actions.isEmpty { row["actions"] = actions }
    }
    elements.append(element)
    rows.append(row)
    let skipAppleSubmenu = fromMenubar && depth == 1 && label == "Apple"
    var children: [AXUIElement]? = nil
    if !skipAppleSubmenu && depth < 25 {
      let budget = max(0, cap - elements.count)
      var count: CFIndex = 0
      if budget > 0, AXUIElementGetAttributeValueCount(element, kAXChildrenAttribute as CFString, &count) == .success, count > 48 {
        var offset: CFIndex = 0
        var paged: [AXUIElement] = []
        while offset < count && paged.count < budget && Date() <= deadline {
          let take = min(count - offset, min(64, budget - paged.count))
          var page: CFArray?
          guard AXUIElementCopyAttributeValues(element, kAXChildrenAttribute as CFString, offset, take, &page) == .success,
            let batch = page as? [AXUIElement], !batch.isEmpty else { truncated = true; break }
          paged.append(contentsOf: batch)
          offset += batch.count
        }
        if offset < count { truncated = true }
        children = paged
      } else if budget > 0 { children = attr(element, kAXChildrenAttribute) as? [AXUIElement] }
    }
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
  guard let row = selectedRow else { try fail("target window no longer belongs to the requested pid") }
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
  let isFloating = row["kind"] as? String == "floating"
  let requestedWindow = ax ? (isFloating ? (try? axWindow(pid, row)) : (try axWindow(pid, row))) : nil
  if isFloating { output["kind"] = "floating" }
  if let window = requestedWindow, (output["window_title"] as? String ?? "").isEmpty {
    // CGWindow titles may be redacted without Screen Recording permission.
    // We already resolved this exact AX window; its public title is available.
    output["window_title"] = axString(window, kAXTitleAttribute)
  }
  if knownBrowserBundleIDs.contains((bundleID(for: pid) ?? "").lowercased()) {
    let indicators = [output["window_title"] as? String ?? "", requestedWindow.map { axString($0, kAXDescriptionAttribute) } ?? ""]
    if indicators.contains(where: { text in ["private browsing", "incognito", "inprivate"].contains { text.lowercased().contains($0) } }) {
      output["private_browsing"] = true
    }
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
    putBounded(&baselineRows, &baselineOrder, k, BaselineSnapshot(id: sid, rows: finalRows))
  } else if ax {
    output["valid_element_tokens"] = [String]()
    output["elements"] = [[String: Any]]()
    output["total_elements"] = 0
    output["truncated"] = false
    output["elements_complete"] = true
    output["ax_available"] = false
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
  let prior = ax ? nil : snapshots[k]
  let coordSize = capture ?? rect.size
  output["coordinates"] = [
    "space": capture != nil ? "window_image_px" : "window_points",
    "width": Int(coordSize.width.rounded()),
    "height": Int(coordSize.height.rounded()),
    "origin": "top_left",
    "ax_bounds_space": "global_points",
  ]
  putBounded(&snapshots, &snapshotOrder, k, Snapshot(id: prior?.id ?? sid, elements: prior?.elements ?? elements, capture: capture, rect: rect))
  timings["native_ms"] = Date().timeIntervalSince(started) * 1000
  output["timing"] = timings
  return output
}
func targetElement(_ args: [String: Any]) throws -> AXUIElement {
  let pid = try integer(args, "pid")
  let wid = try integer(args, "window_id")
  let k = key(session(args), pid, wid)
  guard let snapshot = snapshots[k] else { try fail("stale observation: observe this window first") }
  var index: Int
  if let token = args["element_token"] as? String {
    let prefix = snapshot.id + ":"
    guard token.hasPrefix(prefix), let parsed = Int(token.dropFirst(prefix.count)) else { try fail("stale element token") }
    index = parsed
    if let supplied = args["element_index"] as? Int, supplied != index { try fail("element token/index mismatch") }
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
func anyAncestor(_ e: AXUIElement, matching: (AXUIElement, String) -> Bool) -> Bool {
  var current: AXUIElement? = e
  for _ in 0..<30 {
    guard let node = current else { return false }
    let role = axString(node, kAXRoleAttribute)
    if matching(node, role) { return true }
    if role == "AXApplication" { return false }
    current = axElement(node, kAXParentAttribute)
  }
  return false
}
func requireNotSecure(_ e: AXUIElement) throws {
  if anyAncestor(e, matching: { node, role in
    role.lowercased().contains("secure") || axString(node, kAXSubroleAttribute).lowercased().contains("secure")
  }) { try fail("secure text fields require human input") }
}
func isInsideWebArea(_ e: AXUIElement) -> Bool {
  anyAncestor(e) { _, role in role == "AXWebArea" }
}
func ensureWindowFocused(_ pid: Int, _ row: [String: Any], backgroundOnly: Bool = false, verify: Bool = true) throws {
  let requested = try axWindow(pid, row)
  if LiveFocus().matches(pid, requested) { return }
  if backgroundOnly { try fail("background_only forbids changing window focus") }
  guard let app = NSRunningApplication(processIdentifier: pid_t(pid)), !app.isTerminated else { try fail("target application no longer runs") }
  try checkIntervention()
  mutationDispatched = true
  guard app.activate(options: []) else { try fail("native activation was refused") }
  try checkIntervention()
  _ = AXUIElementSetAttributeValue(
    AXUIElementCreateApplication(pid_t(pid)), kAXFrontmostAttribute as CFString, kCFBooleanTrue)
  try checkIntervention()
  _ = AXUIElementSetAttributeValue(requested, kAXMainAttribute as CFString, kCFBooleanTrue)
  try checkIntervention()
  _ = AXUIElementSetAttributeValue(requested, kAXFocusedAttribute as CFString, kCFBooleanTrue)
  try checkIntervention()
  _ = AXUIElementPerformAction(requested, kAXRaiseAction as CFString)
  let deadline = Date().addingTimeInterval(verify ? 0.6 : 0.8)
  while Date() < deadline && !LiveFocus().matches(pid, requested) {
    RunLoop.current.run(until: Date().addingTimeInterval(0.02))
  }
  guard !verify || LiveFocus().matches(pid, requested) else { try fail("could not focus target window") }
}
func focusElementForTyping(_ e: AXUIElement, pid: Int, wid: Int, row: [String: Any]) throws {
  try checkIntervention()
  mutationDispatched = true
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
func postSyntheticKey(_ code: CGKeyCode, flags: CGEventFlags = [], pid: Int, foreground: Bool,
                      hold: Double = 0.006, phase: Bool? = nil, unicode: [UniChar] = []) throws {
  for down in [true, false] where phase == nil || phase == down {
    if down { try checkIntervention() }
    guard let event = CGEvent(keyboardEventSource: foreground ? controlledEventSource : nil, virtualKey: code, keyDown: down)
    else { try fail("cannot create keyboard event") }
    event.flags = down ? flags : []
    if !unicode.isEmpty { event.keyboardSetUnicodeString(stringLength: unicode.count, unicodeString: unicode) }
    mutationDispatched = true
    try HeldInputTracker.shared.post(event, pid, foreground, key: Int(code))
    if down && hold > 0 && phase == nil { try waitForInput(hold) }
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
      try postSyntheticKey(0, pid: pid, foreground: foreground, hold: 0, unicode: slice)
      idx = end
      Thread.sleep(forTimeInterval: 0.002)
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
  mutationDispatched = true
  try performed(send())
}
func coordinate(_ args: [String: Any], _ x: String = "x", _ y: String = "y") throws -> CGPoint {
  if args["screen_space"] as? Bool == true { return CGPoint(x: try finite(args, x), y: try finite(args, y)) }
  let pid = try integer(args, "pid")
  let wid = try integer(args, "window_id")
  let row = try exactWindow(pid, wid)
  let rect = windowRect(row)
  guard row["is_on_screen"] as? Bool == true else { try fail("coordinate input requires an on-screen window") }
  guard let snap = snapshots[key(session(args), pid, wid)] else { try fail("window must be observed before coordinate input") }
  let size = snap.capture ?? CGSize(width: rect.width, height: rect.height)
  guard snap.rect == rect else { try fail("window geometry changed; observe again before coordinate input") }
  let px = try finite(args, x)
  let py = try finite(args, y)
  guard px >= 0, py >= 0, px < Double(size.width), py < Double(size.height) else {
    let space = snap.capture != nil ? "window_image_px" : "window_points"
    try fail("coordinates (\(Int(px.rounded())), \(Int(py.rounded()))) exceed \(space) bounds \(Int(size.width.rounded()))x\(Int(size.height.rounded())); observe this window again before clicking")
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
  guard row["is_on_screen"] as? Bool == true, windowRect(row).contains(point) else { try fail("requested mouse point is not visible") }
}
func requireForegroundPoint(_ point: CGPoint, _ pid: Int, _ wid: Int) throws {
  let row = try exactWindow(pid, wid)
  guard row["is_on_screen"] as? Bool == true, windowRect(row).contains(point) else { try fail("requested mouse point is not visible") }
  // AppKit needs its application singleton on the native helper's main thread.
  guard Thread.isMainThread else { try fail("foreground mouse hit-testing requires the native main thread") }
  if row["kind"] as? String != "floating" {
    try ensureWindowFocused(pid, row)
  }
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
    if !releasing && wid != 0 { try requireForegroundPoint(point, pid, wid) }
    guard let mouse = CGEvent(mouseEventSource: controlledEventSource, mouseType: type,
      mouseCursorPosition: point, mouseButton: button) else { try fail("cannot create foreground mouse event") }
    mouse.flags = []
    event = mouse
  } else {
    let row = try exactWindow(pid, wid)
    let rect = windowRect(row)
    if !releasing, activeIntervention?.target != nil, !rect.contains(point) { try fail("background mouse point is outside the observed window") }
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
  event.setIntegerValueField(.mouseEventClickState, value: Int64(count))
  mutationDispatched = true
  try HeldInputTracker.shared.post(event, pid, foreground, wid: wid, number: eventNumber)
}
// Presentation metadata for the selected-window preview. It never posts input.
func pointerDispatch(_ points: [CGPoint]) -> [String: Any] {
  return [
    "ok": true, "effect": "unverifiable", "verified": false, "status": "dispatched",
    "pointer_points": points.map { ["x": Double($0.x), "y": Double($0.y)] },
  ]
}
let nativeKeyCodes: [String: CGKeyCode] = [
  "return": 36, "enter": 36, "tab": 48, "space": 49, "escape": 53, "esc": 53, "backspace": 51, "bksp": 51,
  "delete": 117, "del": 117, "forwarddelete": 117,
  "left": 123, "arrowleft": 123, "right": 124, "arrowright": 124,
  "down": 125, "arrowdown": 125, "up": 126, "arrowup": 126,
  "home": 115, "end": 119, "pageup": 116, "pgup": 116, "page_up": 116, "pagedown": 121, "pgdn": 121, "page_down": 121,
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
    guard let layoutPtr = rawPtr.baseAddress?.assumingMemoryBound(to: UCKeyboardLayout.self) else { return nil }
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
    guard let canonical = normalizedModifier(mod) else { try fail("unsupported key or modifier") }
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
  if let code = nativeKeyCodes[normalizedKey] { return (code, flags, normalizedHotkey(parts)) }
  if rawLast.count == 1, let ch = rawLast.first, let (code, layoutFlags) = resolveCharacterOnActiveLayout(ch) { return (code, flags.union(layoutFlags), normalizedHotkey(parts)) }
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

func markdownPastePayloads(_ md: String) -> [NSPasteboard.PasteboardType: Data] {
  func htmlEsc(_ s: String) -> String {
    s.replacingOccurrences(of: "&", with: "&amp;").replacingOccurrences(of: "<", with: "&lt;")
      .replacingOccurrences(of: ">", with: "&gt;").replacingOccurrences(of: "\"", with: "&quot;")
  }
  func rtfEsc(_ s: String) -> String {
    s.unicodeScalars.map { sc in
      switch sc.value {
      case 0x5c: return "\\\\"; case 0x7b: return "\\{"; case 0x7d: return "\\}"
      case 0x20...0x7e: return String(sc); case 0x0a: return "\\line "
      default: return String(sc).utf16.map { "\\u\(Int16(bitPattern: $0))?" }.joined()
      }
    }.joined()
  }
  func inline(_ text: String, html: Bool) -> String {
    var out = "", i = text.startIndex
    while i < text.endIndex {
      let rest = text[i...], next = text.index(after: i)
      if rest.hasPrefix("`"), let e = text[next...].firstIndex(of: "`") {
        let s = String(text[next..<e])
        out += html ? "<code>\(htmlEsc(s))</code>" : "{\\f1 \(rtfEsc(s))}"
        i = text.index(after: e)
      } else if rest.hasPrefix("**"), let s2 = text.index(i, offsetBy: 2, limitedBy: text.endIndex),
                let e = text[s2...].range(of: "**")?.lowerBound {
        let inner = inline(String(text[s2..<e]), html: html)
        out += html ? "<strong>\(inner)</strong>" : "{\\b \(inner)}"
        i = text.index(e, offsetBy: 2)
      } else if rest.hasPrefix("*"), let e = text[next...].firstIndex(of: "*") {
        let inner = inline(String(text[next..<e]), html: html)
        out += html ? "<em>\(inner)</em>" : "{\\i \(inner)}"
        i = text.index(after: e)
      } else if text[i] == "[", let cb = text[next...].firstIndex(of: "]"),
                text.index(after: cb) < text.endIndex, text[text.index(after: cb)] == "(",
                let s2 = text.index(cb, offsetBy: 2, limitedBy: text.endIndex),
                let cp = text[s2...].firstIndex(of: ")") {
        let label = inline(String(text[next..<cb]), html: html)
        let href = String(text[s2..<cp]).trimmingCharacters(in: .whitespaces), lo = href.lowercased()
        let safe = lo.hasPrefix("https://") || lo.hasPrefix("http://") || lo.hasPrefix("mailto:")
        out += (html && safe) ? "<a href=\"\(htmlEsc(href))\">\(label)</a>" : label
        i = text.index(after: cp)
      } else { out += html ? htmlEsc(String(text[i])) : rtfEsc(String(text[i])); i = next }
    }
    return out
  }
  var hBody = "", rBody = "{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Helvetica;}{\\f1 Menlo;}}\\fs24\n"
  var inCode = false, listTag: String?
  func closeList() { if let t = listTag { hBody += "</\(t)>\n"; listTag = nil } }
  for raw in md.components(separatedBy: .newlines) {
    let tr = raw.trimmingCharacters(in: .whitespaces)
    if tr.hasPrefix("```") {
      closeList(); hBody += inCode ? "</code></pre>\n" : "<pre><code>"; inCode.toggle(); continue
    }
    if inCode { hBody += htmlEsc(raw) + "\n"; rBody += "{\\f1 \(rtfEsc(raw))}\\par\n"; continue }
    if tr.isEmpty { closeList(); rBody += "\\par\n"; continue }
    let n = tr.prefix(while: { $0 == "#" }).count
    if (1...6).contains(n) && tr.dropFirst(n).first == " " {
      closeList(); let t = String(tr.dropFirst(n + 1))
      hBody += "<h\(n)>\(inline(t, html: true))</h\(n)>\n"
      rBody += "{\\b\\fs\(max(24, 44 - n * 4)) \(inline(t, html: false))}\\par\n"
    } else if tr.hasPrefix("- ") || tr.hasPrefix("* ") {
      if listTag != "ul" { closeList(); hBody += "<ul>\n"; listTag = "ul" }
      let t = String(tr.dropFirst(2))
      hBody += "<li>\(inline(t, html: true))</li>\n"; rBody += "\\bullet\\tab \(inline(t, html: false))\\par\n"
    } else if let d = tr.range(of: ". "), !tr[..<d.lowerBound].isEmpty, tr[..<d.lowerBound].allSatisfy(\.isNumber) {
      if listTag != "ol" { closeList(); hBody += "<ol>\n"; listTag = "ol" }
      let t = String(tr[d.upperBound...])
      hBody += "<li>\(inline(t, html: true))</li>\n"; rBody += "\(tr[..<d.lowerBound]).\\tab \(inline(t, html: false))\\par\n"
    } else if tr.hasPrefix("> ") {
      closeList(); let t = String(tr.dropFirst(2))
      hBody += "<blockquote>\(inline(t, html: true))</blockquote>\n"; rBody += "\(inline(t, html: false))\\par\n"
    } else {
      closeList()
      hBody += "<p>\(inline(tr, html: true))</p>\n"; rBody += "\(inline(tr, html: false))\\par\n"
    }
  }
  if inCode { hBody += "</code></pre>\n" }
  closeList(); rBody += "}"
  let html = "<!DOCTYPE html><html><meta charset=\"utf-8\"><body>\n\(hBody)</body></html>"
  return [.html: Data(html.utf8), .rtf: Data(rBody.utf8)]
}
func resolveSelectionRange(_ e: AXUIElement, _ args: [String: Any]) throws -> CFRange {
  let value = axString(e, kAXValueAttribute) as NSString
  let mode = args["mode"] as? String ?? "all"
  guard ["all", "text", "cursor_before", "cursor_after"].contains(mode) else { try fail("unsupported text selection mode") }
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
    guard value.range(of: needle, options: [], range: rest).location == NSNotFound else { try fail("selection text is ambiguous; provide prefix/suffix") }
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
  private var held: [(key: Int, pid: Int, foreground: Bool, up: CGEvent)] = []
  private var activeDrag: (pid: Int, wid: Int, foreground: Bool, point: CGPoint, eventNumber: Int)?
  private var mouseEventNumber: Int32 = 0
  func nextMouseEventNumber() -> Int {
    lock.lock()
    defer { lock.unlock() }
    mouseEventNumber = mouseEventNumber == Int32.max ? 1 : mouseEventNumber + 1
    return Int(mouseEventNumber)
  }
  private func send(_ event: CGEvent, _ pid: Int, _ foreground: Bool) {
    event.setIntegerValueField(.eventSourceUserData, value: syntheticNonce)
    event.setIntegerValueField(.eventSourceUnixProcessID, value: Int64(getpid()))
    if foreground { event.post(tap: .cghidEventTap) } else { event.postToPid(pid_t(pid)) }
  }
  // Serialize only the final generation check, bookkeeping and post. No AX, waits or IPC.
  func post(_ event: CGEvent, _ pid: Int, _ foreground: Bool, key: Int = -1, wid: Int = 0, number: Int = 0) throws {
    lock.lock()
    defer { lock.unlock() }
    try checkGeneration()
    if wid != 0 {
      event.setIntegerValueField(.eventTargetUnixProcessID, value: Int64(pid))
      event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(wid))
      event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(wid))
    }
    let button = event.getIntegerValueField(.mouseEventButtonNumber)
    let id = key >= 0 ? key : -1 - Int(button)
    let upType: CGEventType?
    switch event.type {
    case .leftMouseDown, .leftMouseDragged: upType = .leftMouseUp
    case .rightMouseDown: upType = .rightMouseUp
    case .otherMouseDown: upType = .otherMouseUp
    case .keyDown: upType = .keyUp
    default: upType = nil
    }
    if let upType {
      guard let up = event.copy() else { try fail("cannot prepare input release") }
      up.type = upType
      up.flags = []
      held.removeAll { $0.key == id && $0.pid == pid }
      held.append((id, pid, foreground, up))
      if upType == .leftMouseUp { activeDrag = (pid, wid, foreground, event.location, number) }
    } else if [.keyUp, .leftMouseUp, .rightMouseUp, .otherMouseUp].contains(event.type) {
      held.removeAll { $0.key == id && $0.pid == pid }
      if event.type == .leftMouseUp { activeDrag = nil }
    }
    if upType != nil { try checkGeneration() }
    send(event, pid, foreground)
  }
  func currentDrag() -> (pid: Int, wid: Int, foreground: Bool, point: CGPoint, eventNumber: Int)? {
    lock.lock()
    defer { lock.unlock() }
    return activeDrag
  }
  func releaseAll() {
    lock.lock()
    defer { lock.unlock() }
    for entry in held.reversed() { send(entry.up, entry.pid, entry.foreground) }
    held.removeAll()
    activeDrag = nil
  }
}

func elementCenter(_ e: AXUIElement) -> CGPoint? {
  guard let p = axPoint(e), let s = axSize(e), s.width > 0, s.height > 0 else { return nil }
  return CGPoint(x: p.x + s.width / 2, y: p.y + s.height / 2)
}

func safePointer(_ point: CGPoint, _ args: [String: Any]) -> CGPoint {
  guard args["keep_below_menubar"] as? Bool == true || args["avoid_dock"] as? Bool == true,
    let screen = NSScreen.screens.first(where: { screen in
      let frame = screen.frame, top = NSScreen.screens.first?.frame.maxY ?? 0
      return CGRect(x: frame.minX, y: top - frame.maxY, width: frame.width, height: frame.height).contains(point)
    }) else { return point }
  let visible = screen.visibleFrame, top = NSScreen.screens.first?.frame.maxY ?? 0
  var result = point
  if args["avoid_dock"] as? Bool == true {
    result.x = min(max(result.x, visible.minX + 1), visible.maxX - 1)
    result.y = min(max(result.y, top - visible.maxY + 1), top - visible.minY - 1)
  } else if args["keep_below_menubar"] as? Bool == true {
    result.y = max(result.y, top - visible.maxY + 1)
  }
  return result
}
func movePoint(_ args: [String: Any]) throws -> CGPoint {
  guard args["element_token"] != nil else { return safePointer(try coordinate(args), args) }
  guard let point = elementCenter(try targetElement(args)) else { try fail("move element has no bounds") }
  return safePointer(point, args)
}

enum ClickTarget {
  case mouse(CGPoint)
  case accessibility(AXUIElement, String)
}

// Resolve again at dispatch so batch preflight never caches a stale element or point.
func clickTarget(_ args: [String: Any], _ pid: Int, _ wid: Int, _ row: [String: Any], _ button: String, allowScroll: Bool = true) throws -> ClickTarget {
  guard args["element_token"] != nil else { return .mouse(safePointer(try coordinate(args), args)) }
  let e = try targetElement(args)
  if args["substring"] != nil || args["location"] != nil {
    let range = try resolveTextRangeBounds(e, args: args, windowRect: windowRect(row),
      captureSize: snapshots[key(session(args), pid, wid)]?.capture)
    let center = range["center"] as! [String: Double]
    return .mouse(safePointer(CGPoint(x: center["x"]!, y: center["y"]!), args))
  }
  if args["delivery_mode"] as? String != "foreground", button != "middle", args["duration_ms"] as? Double == nil {
    let requested = button == "right" ? kAXShowMenuAction : kAXPressAction
    if safeActionNames(e, pid: pid).contains(requested) { return .accessibility(e, requested) }
  }
  var point = elementCenter(e)
  let winRect = windowRect(row)
  if allowScroll && (point == nil || !winRect.contains(point!)) {
    try checkIntervention()
    mutationDispatched = true
    _ = AXUIElementPerformAction(e, "AXScrollToVisible" as CFString)
    try waitForInput(0.04)
    point = elementCenter(e)
  }
  guard let resolved = point else { try fail("element has no bounds for coordinate click") }
  return .mouse(safePointer(resolved, args))
}

func dragPathPoints(_ args: [String: Any]) throws -> [CGPoint] {
  guard let rawPath = args["path"] as? [[String: Any]], rawPath.count >= 2 else { return [try coordinate(args, "from_x", "from_y"), try coordinate(args, "to_x", "to_y")] }
  return try rawPath.map { pt in
    guard let x = pt["x"] as? NSNumber, let y = pt["y"] as? NSNumber,
      x.doubleValue.isFinite, y.doubleValue.isFinite
    else { try fail("drag path points require finite x and y") }
    return try coordinate(args.merging(["x": x, "y": y]) { _, new in new })
  }
}

func axLabel(_ target: AXUIElement) -> String {
  let title = axString(target, kAXTitleAttribute)
  if !title.isEmpty { return title }
  let desc = axString(target, kAXDescriptionAttribute)
  if !desc.isEmpty { return desc }
  return axString(target, kAXHelpAttribute)
}
func matchesElementPredicate(_ target: AXUIElement, _ args: [String: Any]) -> Bool {
  if let role = args["role"] as? String, !role.isEmpty {
    if axString(target, kAXRoleAttribute) != role { return false }
  }
  if let label = args["label"] as? String, !label.isEmpty {
    let actual = axLabel(target)
    if actual != label { return false }
  }
  if let expectedVal = args["expected_value"] as? String {
    if axString(target, kAXValueAttribute) != expectedVal { return false }
  }
  if let contains = args["value_contains"] as? String {
    let cur = axString(target, kAXValueAttribute)
    let lbl = axLabel(target)
    if !cur.contains(contains) && !lbl.contains(contains) { return false }
  }
  if let enabled = args["enabled"] as? Bool {
    guard let actual = attr(target, kAXEnabledAttribute) as? Bool else { return false }
    if actual != enabled { return false }
  }
  if let focused = args["focused"] as? Bool {
    guard let actual = attr(target, kAXFocusedAttribute) as? Bool else { return false }
    if actual != focused { return false }
  }
  return true
}

func predicateMatches(
  _ element: AXUIElement?,
  _ args: [String: Any],
  pid: Int,
  row: [String: Any]
) -> Bool {
  if let target = element {
    return matchesElementPredicate(target, args)
  }
  let hasRole = !(args["role"] as? String ?? "").isEmpty
  let hasLabel = !(args["label"] as? String ?? "").isEmpty
  guard hasRole || hasLabel, let win = try? axWindow(pid, row) else { return false }
  let (els, _, _) = walk([(win, false)], 250, Date().addingTimeInterval(0.25), "probe")
  return els.contains { matchesElementPredicate($0, args) }
}

@discardableResult
func validateAction(_ method: String, _ args: [String: Any]) throws -> (Int, Int, [String: Any]) {
  try checkGeneration()
  if args["screen_space"] as? Bool == true {
    guard AXIsProcessTrusted(), dispatchGeneration != nil else { try fail("live input unavailable") }
    switch method {
    case "press_key":
      _ = try resolveKeyStroke(try string(args, "key"))
      try requireAllowedBundle(NSWorkspace.shared.frontmostApplication?.bundleIdentifier, args)
    case "type_text", "paste":
      _ = try string(args, "text")
      try requireAllowedBundle(NSWorkspace.shared.frontmostApplication?.bundleIdentifier, args)
    case "sleep":
      let ms = (args["ms"] as? Int) ?? (args["duration_ms"] as? Int) ?? 100
      guard (1...5000).contains(ms) else { try fail("sleep ms must be 1..5000") }
    case "click", "move":
      let pt = safePointer(try coordinate(args), args)
      try requireAllowedScreenPoint(pt, args)
    case "scroll":
      if args["x"] != nil {
        let pt = try coordinate(args)
        try requireAllowedScreenPoint(pt, args)
      } else {
        try requireAllowedBundle(NSWorkspace.shared.frontmostApplication?.bundleIdentifier, args)
      }
    case "drag":
      let pts = try dragPathPoints(args)
      for i in 0..<(pts.count - 1) {
        let a = pts[i], b = pts[i + 1]
        for n in 0...6 {
          let t = Double(n) / 6.0
          try requireAllowedScreenPoint(CGPoint(x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t), args)
        }
      }
    default: try fail("unsupported live action")
    }
    return (0, 0, ["bounds": bounds(CGDisplayBounds(CGMainDisplayID()))])
  }
  guard AXIsProcessTrusted() else { try fail("Accessibility permission is not granted to this native helper") }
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
  guard snapshots[key(session(args), pid, wid)] != nil else { try fail("stale observation: observe this window first") }
  let row = try exactWindow(pid, wid)
  try requireAllowedBrowserURL(pid, try? axWindow(pid, row), row["title"] as? String ?? "", args)
  if let settle = args["settle_ms"] as? Int, !(0...2000).contains(settle) { try fail("settle_ms must be 0..2000") }
  if let mode = args["delivery_mode"] as? String, !["background", "foreground"].contains(mode) { try fail("unsupported delivery mode") }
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
    let point = try movePoint(args)
    if args["delivery_mode"] as? String == "foreground" { try requireWindowPoint(point, pid, wid) }
  case "click":
    let button = args["button"] as? String ?? "left"
    guard ["left", "right", "middle"].contains(button) else { try fail("unsupported click button") }
    let count = (args["count"] as? Int) ?? 1
    guard (1...3).contains(count) else { try fail("invalid click count") }
    if let dur = args["duration_ms"] as? Int, !(1...5000).contains(dur) { try fail("duration_ms must be 1..5000") }
    if case let .mouse(point) = try clickTarget(args, pid, wid, row, button, allowScroll: false),
      args["delivery_mode"] as? String == "foreground" {
      guard row["is_on_screen"] as? Bool == true else { try fail("requested mouse point is not visible") }
      if args["element_token"] == nil {
        guard windowRect(row).contains(point) else { try fail("requested mouse point is not visible") }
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
    if let dur = args["duration_ms"] as? Int, !(1...5000).contains(dur) { try fail("duration_ms must be 1..5000") }
    if args["allow_system_hotkeys"] as? Bool != true, deniedSystemHotkeys.contains(combo) {
      try fail("KEY_DENIED: system hotkey '\(combo)' is blocked")
    }
    if method != "key_up", args["element_token"] != nil { _ = try targetElement(args) }
  case "paste":
    _ = try string(args, "text")
    guard ["text", "md", "html"].contains(args["format"] as? String ?? "text") else { try fail("unsupported paste format") }
    if args["element_token"] != nil { try requireNotSecure(targetElement(args)) }
  case "scroll":
    let direction = args["direction"] as? String ?? "down"
    let unit = args["by"] as? String ?? "line"
    let amount = (args["amount"] as? NSNumber)?.doubleValue ?? 3
    guard ["up", "down", "left", "right"].contains(direction), amount.isFinite,
      (unit == "page" ? (0.1...100).contains(amount) : ((1...(unit == "pixel" ? 10000 : 100)).contains(amount) && amount.rounded() == amount)),
      row["is_on_screen"] as? Bool == true
    else { try fail("invalid or off-screen scroll") }
    guard ["line", "page", "pixel"].contains(unit) else { try fail("unsupported scroll unit") }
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
    let pts = try dragPathPoints(args)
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
    let current = HeldInputTracker.shared.currentDrag()
    if phase == "start" {
      guard current == nil else { try fail("drag_handle is already active") }
    } else {
      guard let current, current.pid == pid, current.wid == wid else { try fail(phase == "end" ? "drag_handle is not active on this window" : "drag_handle has not started on this window") }
    }
    if phase != "end" || args["x"] != nil || args["y"] != nil {
      let p = try coordinate(args)
      if phase != "end", args["delivery_mode"] as? String == "foreground" { try requireWindowPoint(p, pid, wid) }
    }
  case "perform_secondary_action":
    let e = try targetElement(args)
    let requested = try string(args, "action")
    guard safeActionNames(e, pid: pid).contains(requested) else { try fail("secondary action is absent") }
  case "sleep":
    let ms = (args["ms"] as? Int) ?? (args["duration_ms"] as? Int) ?? 100
    guard (1...5000).contains(ms) else { try fail("sleep ms must be 1..5000") }
  case "wait_until", "assert_ax":
    if method == "wait_until", let timeout = args["timeout_ms"] as? Int, !(10...5000).contains(timeout) { try fail("timeout_ms must be 10..5000") }
    if args["element_token"] != nil { _ = try targetElement(args) }
    else if (args["role"] as? String ?? "").isEmpty && (args["label"] as? String ?? "").isEmpty {
      try fail("\(method) requires element_token, role, or label")
    }
  default: try fail("unsupported native action")
  }
  return (pid, wid, row)
}
func waitForInput(_ seconds: Double) throws {
  let end = ProcessInfo.processInfo.systemUptime + seconds
  while true {
    try checkIntervention()
    let remaining = end - ProcessInfo.processInfo.systemUptime
    if remaining <= 0 { return }
    Thread.sleep(forTimeInterval: min(0.01, remaining))
  }
}
func applyActionSettle(_ args: [String: Any], _ pid: Int) throws {
  if let explicit = args["settle_ms"] as? Int {
    guard explicit > 0 else { return }
    try waitForInput(min(2.0, Double(explicit) / 1000))
    return
  }
  guard pid > 0 else { return }
  _ = WindowEventObserver.shared.waitForSettle(pid: pid, quietSeconds: 0.05, maxSeconds: 0.35) {
    (try? checkIntervention()) == nil
  }
  try checkIntervention()
}
enum CursorSpeed: String {
  case deliberate, balanced, fast
  func duration(distance d: CGFloat) -> TimeInterval {
    guard self != .fast, d >= 8, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return 0 }
    let rate = self == .deliberate ? 1200.0 : 2400.0
    let curve = log1p(Double(d) / 80.0) / log1p(600.0 / 80.0)
    return min(0.75, max(0.055, (600.0 / rate) * curve))
  }
}
func glideCursor(to end: CGPoint, _ args: [String: Any], _ pid: Int, _ wid: Int, _ foreground: Bool) throws {
  let speed = CursorSpeed(rawValue: (args["_cursor_speed"] as? String) ?? "fast") ?? .fast
  let start = CGEvent(source: nil)?.location ?? end
  let dur = speed.duration(distance: hypot(end.x - start.x, end.y - start.y))
  guard foreground, dur > 0 else { return }
  let isScreenSpace = wid == 0 || (args["screen_space"] as? Bool == true)
  let t0 = ProcessInfo.processInfo.systemUptime
  while true {
    try checkIntervention()
    let t = min(1.0, (ProcessInfo.processInfo.systemUptime - t0) / dur)
    let ease = t * t * t * (10 + t * (-15 + 6 * t))
    let pt = CGPoint(x: start.x + (end.x - start.x) * ease, y: start.y + (end.y - start.y) * ease)
    AnnotationOverlay.pointer(x: Double(pt.x), y: Double(pt.y), ripple: false, animated: false)
    if isScreenSpace {
      try requireAllowedScreenPoint(pt, args)
      try postMouse(.mouseMoved, pt, pid, wid, .left, 1, true)
    } else if (try? requireAllowedScreenPoint(pt, args)) != nil,
              let mouse = CGEvent(mouseEventSource: controlledEventSource, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left) {
      mouse.flags = []
      mutationDispatched = true
      try HeldInputTracker.shared.post(mouse, pid, true, wid: 0)
    }
    if t >= 1.0 { break }
    overlayTick()
    Thread.sleep(forTimeInterval: min(0.016, dur * (1.0 - t)))
  }
}
func clickReviewLabel(button: String, count: Int) -> String {
  let verb = count == 2 ? "double-click" : (count == 3 ? "triple-click" : "click")
  switch button {
  case "right": return "Right \(verb)"
  case "middle": return "Middle \(verb)"
  default: return verb.prefix(1).uppercased() + verb.dropFirst()
  }
}
func runClickReview(at point: CGPoint, button: String, count: Int, _ args: [String: Any], _ wid: Int) throws {
  let pauseMs = (args["_click_pause_ms"] as? Int) ?? 0
  guard pauseMs > 0 else { return }
  let pauseSec = min(1.5, Double(pauseMs) / 1000.0)
  AnnotationOverlay.showClickReview(at: point, action: clickReviewLabel(button: button, count: count), duration: pauseSec)
  defer { AnnotationOverlay.hideClickReview() }
  let t0 = ProcessInfo.processInfo.systemUptime
  let deadline = t0 + pauseSec
  while true {
    try checkIntervention()
    let now = ProcessInfo.processInfo.systemUptime
    let rem = max(0, deadline - now)
    AnnotationOverlay.updateClickReview(remainingFraction: CGFloat(rem / pauseSec))
    overlayTick()
    if rem <= 0 { break }
    Thread.sleep(forTimeInterval: min(0.01, rem))
  }
  try checkIntervention()
  if wid == 0 { try requireAllowedScreenPoint(point, args) }
}
var lastSyntheticClick: (point: CGPoint, time: TimeInterval, button: String)?
final class PasteProvider: NSObject, NSPasteboardItemDataProvider {
  let data: [NSPasteboard.PasteboardType: Data]
  private let lock = NSLock()
  private var provided = false
  init(_ data: [NSPasteboard.PasteboardType: Data]) { self.data = data }
  var wasProvided: Bool { lock.lock(); defer { lock.unlock() }; return provided }
  func pasteboard(_ pasteboard: NSPasteboard?, item: NSPasteboardItem, provideDataForType type: NSPasteboard.PasteboardType) {
    if let value = data[type], item.setData(value, forType: type) {
      lock.lock(); provided = true; lock.unlock()
    }
  }
  func pasteboardFinishedWithDataProvider(_ pasteboard: NSPasteboard) {}
}
func action(_ method: String, _ args: [String: Any]) throws -> [String: Any] {
  let prepared: (Int, Int, [String: Any])
  do { prepared = try validateAction(method, args) }
  catch let failure as NativeFailure {
    // This boundary contains validation and AX reads only. Never tag errors
    // from the actual action switch below as not dispatched.
    throw NativeFailure(message: failure.message, executionPhase: "not_dispatched")
  }
  let (pid, wid, row) = prepared
  let prevDispatched = mutationDispatched
  mutationDispatched = false
  defer { mutationDispatched = prevDispatched }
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
    try applyActionSettle(args, pid)
    return ["ok":true,"verified":verified,"effect":verified ? "confirmed" : "unverifiable","focus":focus.diagnostics(pid, requested)]
  case "focus_window":
    let requested = try axWindow(pid, row)
    try ensureWindowFocused(pid, row, verify: false)
    let focus = LiveFocus()
    let verified = focus.matches(pid, requested)
    try applyActionSettle(args, pid)
    return [
      "ok": verified, "verified": verified,
      "effect": verified ? "confirmed" : "unverifiable",
      "focus": focus.diagnostics(pid, requested),
      "hint": "Observe again before keyboard input; focus may change after this result.",
    ]
  case "move":
    let foreground = args["delivery_mode"] as? String == "foreground" || wid == 0
    let targetPoint = try movePoint(args)
    try glideCursor(to: targetPoint, args, pid, wid, foreground)
    if wid == 0 { try requireAllowedScreenPoint(targetPoint, args) }
    try postMouse(.mouseMoved, targetPoint, pid, wid, .left, 1, foreground)
    if wid == 0 { AnnotationOverlay.pointer(x: targetPoint.x, y: targetPoint.y, ripple: false, animated: false) }
    try applyActionSettle(args, pid)
    return pointerDispatch([targetPoint])
  case "click":
    let button = args["button"] as? String ?? "left"
    guard ["left", "right", "middle"].contains(button) else { try fail("unsupported click button") }
    let count = (args["count"] as? Int) ?? 1
    guard (1...3).contains(count) else { try fail("click count must be 1..3") }
    let durationSec = (args["duration_ms"] as? Double).map { max(0, min(5.0, $0 / 1000.0)) }
    let point: CGPoint?
    switch try clickTarget(args, pid, wid, row, button) {
    case let .accessibility(e, requested):
      point = elementCenter(e)
      for _ in 1...count {
        try performNativeMutation(e) { AXUIElementPerformAction(e, requested as CFString) }
      }
    case let .mouse(initialPoint):
      var p = initialPoint
      let foreground = args["delivery_mode"] as? String == "foreground" || wid == 0
      if foreground && wid != 0 && row["kind"] as? String != "floating" {
        try ensureWindowFocused(pid, row, backgroundOnly: args["background_only"] as? Bool == true)
      }
      try glideCursor(to: p, args, pid, wid, foreground)
      if foreground {
        try runClickReview(at: p, button: button, count: count, args, wid)
        if wid != 0 && args["element_token"] != nil {
          if case let .mouse(refreshed) = try clickTarget(args, pid, wid, row, button, allowScroll: false) {
            p = refreshed
          }
        }
      }
      point = p
      if count == 1, let last = lastSyntheticClick, last.button == button,
        hypot(p.x - last.point.x, p.y - last.point.y) <= 4 {
        let remaining = NSEvent.doubleClickInterval - (ProcessInfo.processInfo.systemUptime - last.time)
        if remaining > 0 { try waitForInput(remaining) }
      }
      if wid == 0 { try requireAllowedScreenPoint(p, args) }
      try postMouse(.mouseMoved, p, pid, wid, .left, 1, foreground)
      let b: CGMouseButton = button == "right" ? .right : (button == "middle" ? .center : .left)
      let downType: CGEventType = button == "right" ? .rightMouseDown : (button == "middle" ? .otherMouseDown : .leftMouseDown)
      let upType: CGEventType = button == "right" ? .rightMouseUp : (button == "middle" ? .otherMouseUp : .leftMouseUp)
      for n in 1...count {
        let eventNumber = HeldInputTracker.shared.nextMouseEventNumber()
        if wid == 0 { try requireAllowedScreenPoint(p, args) }
        try postMouse(downType, p, pid, wid, b, n, foreground, eventNumber: eventNumber)
        if wid == 0 && n == 1 { AnnotationOverlay.pointer(x: p.x, y: p.y, ripple: true, animated: false) }
        if let hold = durationSec { try waitForInput(hold) }
        try postMouse(upType, p, pid, wid, b, n, foreground, eventNumber: eventNumber)
        lastSyntheticClick = (p, ProcessInfo.processInfo.systemUptime, button)
      }
    }
    try applyActionSettle(args, pid)
    return pointerDispatch(point.map { [$0] } ?? [])
  case "perform_secondary_action":
    let e = try targetElement(args)
    let requested = try string(args, "action")
    guard safeActionNames(e, pid: pid).contains(requested) else { try fail("secondary action is absent from this element") }
    try performNativeMutation(e) { AXUIElementPerformAction(e, requested as CFString) }
    try applyActionSettle(args, pid)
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
          try checkIntervention()
          mutationDispatched = true
          _ = AXUIElementSetAttributeValue(e, kAXSelectedTextRangeAttribute as CFString, sel)
        }
        try checkIntervention()
        mutationDispatched = true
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
    try applyActionSettle(args, pid)
    let matched = axString(e, kAXValueAttribute) == text
    return [
      "ok": true, "effect": matched ? "confirmed" : "unverifiable",
      "verified": matched, "fallback_used": usedFallback,
    ]
  case "select_text":
    let e = try targetElement(args)
    var range = try resolveSelectionRange(e, args)
    guard let selection = AXValueCreate(.cfRange, &range) else { try fail("cannot create selection range") }
    try performNativeMutation(e) {
      AXUIElementSetAttributeValue(e, kAXSelectedTextRangeAttribute as CFString, selection)
    }
    var actual = CFRange()
    let raw = attr(e, kAXSelectedTextRangeAttribute)
    let verified =
      raw != nil && CFGetTypeID(raw!) == AXValueGetTypeID()
      && AXValueGetValue(raw as! AXValue, .cfRange, &actual) && actual.location == range.location
      && actual.length == range.length
    try applyActionSettle(args, pid)
    return ["ok": true, "verified": verified, "effect": verified ? "confirmed" : "unverifiable"]
  case "type_text":
    let text = try string(args, "text")
    if wid == 0 {
      try typeUnicodeText(text, pid: 0, foreground: true)
      return ["ok": true, "status": "dispatched"]
    }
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
        try applyActionSettle(args, pid)
        let after = axString(e, kAXValueAttribute)
        axInserted = true
        verified = after != prior && after.contains(text)
      }
    }
    if !axInserted {
      let priorFallback = resolvedElement.map { axString($0, kAXValueAttribute) }
      try ensureWindowFocused(pid, row, backgroundOnly: backgroundOnly)
      if let e = explicitElement {
        try focusElementForTyping(e, pid: pid, wid: wid, row: row)
      }
      try typeUnicodeText(text, pid: pid, foreground: !backgroundOnly)
      try applyActionSettle(args, pid)
      if let e = resolvedElement {
        let after = axString(e, kAXValueAttribute)
        verified = !text.isEmpty && after != priorFallback && after.contains(text)
      }
    }
    return ["ok": true, "effect": verified ? "confirmed" : "unverifiable", "verified": verified]
  case "press_key", "key_down", "key_up":
    let fg = args["delivery_mode"] as? String == "foreground"
    if method != "key_up", wid != 0 {
      try ensureWindowFocused(pid, row, backgroundOnly: args["background_only"] as? Bool == true)
      if args["element_token"] != nil {
        try focusElementForTyping(try targetElement(args), pid: pid, wid: wid, row: row)
      }
      if fg, !LiveFocus().matches(pid, try axWindow(pid, row)) { try fail("key focus changed before dispatch") }
    }
    let (code, flags, _) = try resolveKeyStroke(try string(args, "key"))
    let hold = (args["duration_ms"] as? Double).map { $0 / 1000 } ?? (fg && wid != 0 ? 0.03 : 0)
    try postSyntheticKey(code, flags: flags, pid: pid, foreground: fg, hold: hold,
                         phase: method == "press_key" ? nil : method == "key_down")
    try applyActionSettle(args, pid)
  case "paste":
    if wid != 0 {
      try ensureWindowFocused(pid, row, backgroundOnly: args["background_only"] as? Bool == true)
      if args["element_token"] != nil {
        try focusElementForTyping(try targetElement(args), pid: pid, wid: wid, row: row)
      }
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
    try checkIntervention()
    var data: [NSPasteboard.PasteboardType: Data] = [.string: Data(text.utf8)]
    if format == "md" { data.merge(markdownPastePayloads(text)) { _, new in new } }
    else if format == "html" { data[.html] = Data(text.utf8) }
    let provider = PasteProvider(data)
    let item = NSPasteboardItem()
    guard item.setDataProvider(provider, forTypes: Array(data.keys)) else { try fail("pasteboard provider registration failed") }
    pasteboard.clearContents()
    var expectedChangeCount = pasteboard.changeCount
    defer {
      if pasteboard.changeCount == expectedChangeCount {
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
    guard pasteboard.writeObjects([item]) else { try fail("pasteboard write failed") }
    expectedChangeCount = pasteboard.changeCount
    let foreground = wid == 0 || (args["delivery_mode"] as? String == "foreground")
    if foreground, wid != 0, !LiveFocus().matches(pid, try axWindow(pid, row)) { try fail("paste focus changed before dispatch") }
    try postSyntheticKey(nativeKeyCodes["v"]!, flags: .maskCommand, pid: pid, foreground: foreground,
                         hold: foreground ? 0.025 : 0)
    let deadline = Date(timeIntervalSinceNow: 0.45)
    while !provider.wasProvided && pasteboard.changeCount == expectedChangeCount && Date() < deadline {
      try checkIntervention()
      _ = RunLoop.current.run(mode: .default, before: min(deadline, Date(timeIntervalSinceNow: 0.008)))
    }
    if provider.wasProvided && pasteboard.changeCount == expectedChangeCount {
      let grace = Date(timeIntervalSinceNow: 0.04)
      while pasteboard.changeCount == expectedChangeCount && Date() < grace {
        try checkIntervention()
        _ = RunLoop.current.run(mode: .default, before: min(grace, Date(timeIntervalSinceNow: 0.008)))
      }
    }
    try applyActionSettle(args, pid)
    let changed = pasteboard.changeCount != expectedChangeCount
    return ["ok": true, "effect": "unverifiable", "verified": false, "status": "dispatched",
      "pasteboard_read": provider.wasProvided, "pasteboard_changed": changed]
  case "scroll":
    let unit = (args["by"] as? String ?? "line").lowercased()
    let hasDxDy = args["dx"] != nil || args["dy"] != nil
    let wheel1: Int32
    let wheel2: Int32
    let scrollUnits: CGScrollEventUnit
    if hasDxDy {
      let dx = Int32(max(-100000, min(100000, (args["dx"] as? NSNumber)?.intValue ?? 0)))
      let dy = Int32(max(-100000, min(100000, (args["dy"] as? NSNumber)?.intValue ?? 0)))
      wheel1 = dy
      wheel2 = dx
      scrollUnits = unit == "line" ? .line : .pixel
    } else {
      let direction = args["direction"] as? String ?? "down"
      let amount = (args["amount"] as? NSNumber)?.doubleValue ?? 3
      let maxAmt: Double = unit == "pixel" ? 10000 : 100
      guard ["up", "down", "left", "right"].contains(direction), amount.isFinite,
        (unit == "page" ? (0.1...100).contains(amount) : ((1...maxAmt).contains(amount) && amount.rounded() == amount)) else {
        try fail("invalid scroll direction/amount")
      }
      let vertical = direction == "up" || direction == "down"
      let distance = unit == "page" ? (vertical ? windowRect(row).height : windowRect(row).width) : 1
      let delta = Int32(max(-100000, min(100000, amount * distance * (direction == "up" || direction == "left" ? 1 : -1))))
      wheel1 = vertical ? delta : 0
      wheel2 = vertical ? 0 : delta
      scrollUnits = (unit == "page" || unit == "pixel") ? .pixel : .line
    }
    guard
      let event = CGEvent(
        scrollWheelEvent2Source: args["delivery_mode"] as? String == "foreground" ? controlledEventSource : nil, units: scrollUnits, wheelCount: 2,
        wheel1: wheel1, wheel2: wheel2, wheel3: 0)
    else { try fail("cannot create scroll event") }
    event.location = wid == 0 ? (CGEvent(source: nil)?.location ?? .zero) : CGPoint(x: windowRect(row).midX, y: windowRect(row).midY)
    if args["element_token"] != nil {
      let e = try targetElement(args)
      if let point = axPoint(e), let size = axSize(e) {
        event.location = CGPoint(x: point.x + size.width / 2, y: point.y + size.height / 2)
      }
    } else if args["x"] != nil || args["y"] != nil {
      event.location = try coordinate(args)
    }
    let foreground = args["delivery_mode"] as? String == "foreground" || wid == 0
    if wid == 0 { try requireAllowedScreenPoint(event.location, args) }
    try postMouse(.mouseMoved, event.location, pid, wid, .left, 1, foreground)
    event.flags = []
    try checkIntervention()
    if foreground && wid != 0 { try requireForegroundPoint(event.location, pid, wid) }
    else if wid == 0 { try requireAllowedScreenPoint(event.location, args) }
    mutationDispatched = true
    try HeldInputTracker.shared.post(event, pid, foreground, wid: wid)
    try applyActionSettle(args, pid)
  case "drag":
    let pts = try dragPathPoints(args)
    let foreground = args["delivery_mode"] as? String == "foreground" || wid == 0
    let start = pts[0]
    if wid == 0 { try requireAllowedScreenPoint(start, args) }
    try postMouse(.mouseMoved, start, pid, wid, .left, 1, foreground)
    try waitForInput(0.008)
    let eventNumber = HeldInputTracker.shared.nextMouseEventNumber()
    if wid == 0 { try requireAllowedScreenPoint(start, args) }
    try postMouse(.leftMouseDown, start, pid, wid, .left, 1, foreground, eventNumber: eventNumber)
    try waitForInput(0.014)
    if wid == 0, let end = pts.last {
      AnnotationOverlay.pointer(x: end.x, y: end.y, ripple: false, from: (Double(start.x), Double(start.y)))
    }
    var lastPoint = start
    defer {
      try? postMouse(.leftMouseUp, lastPoint, pid, wid, .left, 1, foreground, eventNumber: eventNumber)
    }
    let stepsPerSegment = pts.count == 2 ? 12 : 6
    let ease = pts.count == 2
    for i in 0..<(pts.count - 1) {
      let from = pts[i]
      let to = pts[i + 1]
      for n in 1...stepsPerSegment {
        let rawT = Double(n) / Double(stepsPerSegment)
        let t = ease ? (0.5 - 0.5 * cos(.pi * rawT)) : rawT
        let point = CGPoint(x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t)
        if wid == 0 { try requireAllowedScreenPoint(point, args) }
        try postMouse(.leftMouseDragged, point, pid, wid, .left, 1, foreground, eventNumber: eventNumber)
        lastPoint = point
        try waitForInput(wid != 0 ? 0.007 : 0.004)
      }
    }
    try applyActionSettle(args, pid)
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
    } else if phase == "move_to" {
      guard let cur = HeldInputTracker.shared.currentDrag(), cur.pid == pid, cur.wid == wid else { try fail("drag_handle has not started on this window") }
      pt = try coordinate(args)
      try postMouse(.leftMouseDragged, pt, pid, wid, .left, 1, cur.foreground, eventNumber: cur.eventNumber)
    } else {
      let cur = HeldInputTracker.shared.currentDrag()
      pt = (args["x"] != nil && args["y"] != nil) ? (try coordinate(args)) : (cur?.point ?? CGPoint.zero)
      let useFg = cur?.foreground ?? fg
      try postMouse(.leftMouseUp, pt, pid, wid, .left, 1, useFg, eventNumber: cur?.eventNumber ?? 0)
    }
    try applyActionSettle(args, pid)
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
    if !matched { try fail("wait_until timed out before predicate matched") }
    return [
      "ok": true, "verified": true, "effect": "confirmed",
      "waited_ms": Date().timeIntervalSince(startedAt) * 1000,
    ]
  case "sleep":
    let ms = (args["ms"] as? Int) ?? (args["duration_ms"] as? Int) ?? 100
    try waitForInput(Double(ms) / 1000.0)
    return ["ok": true, "verified": true, "effect": "confirmed", "slept_ms": ms]
  case "assert_ax":
    let targetEl = (args["element_token"] != nil) ? (try? targetElement(args)) : nil
    guard predicateMatches(targetEl, args, pid: pid, row: row) else { try fail("assert_ax predicate failed") }
    return ["ok": true, "verified": true, "effect": "confirmed"]
  default: try fail("unsupported native action")
  }
  return ["ok": true, "effect": "unverifiable", "verified": false, "status": "dispatched"]
}
final class PreviewStreamManager: NSObject, SCStreamOutput, SCStreamDelegate {
  static let shared = PreviewStreamManager()
  static var live: [PreviewStreamManager] = []
  static func stopLive() {
    AnnotationOverlay.hideHUD()
    CATransaction.flush()
    HumanInputMonitor.shared.setLiveTyping(false)
    live.forEach { $0.stop() }
    live.removeAll()
  }
  static func displayFilter(
    _ content: SCShareableContent, _ display: CGDirectDisplayID, allowTerminals: Bool = false
  ) throws -> SCContentFilter {
    guard let target = content.displays.first(where: { $0.displayID == display }) else { try fail("display disconnected") }
    let deniedBundles = effectiveDeniedBundleIDs(allowTerminals: allowTerminals)
    let ids = AnnotationOverlay.windowIDs
    let excluded = content.windows.filter { win in
      if ids.contains(win.windowID) || win.owningApplication?.processID == getpid() { return true }
      if let bid = win.owningApplication?.bundleIdentifier.lowercased(), deniedBundles.contains(bid) { return true }
      return false
    }
    if ids.isSubset(of: Set(excluded.map(\.windowID))) { return SCContentFilter(display: target, excludingWindows: excluded) } else {
      // Non-shareable panels can be absent from the window inventory.
      guard let helper = content.applications.first(where: { $0.processID == getpid() }) else { try fail("cannot exclude the annotation helper from display capture") }
      var excludedApps: [SCRunningApplication] = [helper]
      for app in content.applications where app.processID != getpid() {
        if deniedBundles.contains(app.bundleIdentifier.lowercased()) {
          excludedApps.append(app)
        }
      }
      return SCContentFilter(display: target, excludingApplications: excludedApps, exceptingWindows: [])
    }
  }
  static func startLive(_ args: [String: Any]) throws -> [String: Any] {
    stopLive()
    let window = args["window_id"] != nil, all = args["all"] as? Bool == true
    AnnotationOverlay.showHUD(all: all, window: window)
    var started = false
    defer { if !started { stopLive() } }
    let content = try getContent(force: true)
    let ids = content.displays.map(\.displayID).filter { all || $0 == CGMainDisplayID() }
    var layout = [[String: Any]]()
    let allowTerms = terminalsAllowed(args)
    for id in window ? [0] : ids {
      let manager = PreviewStreamManager()
      live.append(manager)
      let pid = window ? try integer(args, "pid") : 0
      let wid = window ? try integer(args, "window_id") : 0
      if window { try requireAllowedBundle(pid: pid, args) }
      let wantAudio = !window && id == ids.first && (args["include_system_audio"] as? Bool == true)
      _ = try manager.start(
        pid: pid, wid: wid, maxDim: 1280, fps: 6, inventory: content, display: id,
        allowTerminals: allowTerms, captureAudio: wantAudio)
      if window { AnnotationOverlay.sharedWindow(manager.windowFrame) }
      layout.append(["id": id, "bounds": bounds(manager.windowFrame)])
    }
    guard !live.isEmpty else { try fail("no display found") }
    AnnotationOverlay.updateHUD()
    started = true
    return ["ok": true, "layout": layout]
  }
  private let lock = NSLock()
  private let queue = DispatchQueue(label: "kageha.preview.stream", qos: .utility)
  private let audioQueue = DispatchQueue(label: "kageha.preview.audio", qos: .userInteractive)
  private var still: (SCContentFilter, SCStreamConfiguration)?
  private var stream: SCStream?
  private var active = false
  fileprivate var targetPID = 0
  fileprivate var targetWID = 0
  private var targetDisplayID: CGDirectDisplayID = 0
  private var allowTerminals = false
  private var capturesAudio = false
  private var filterObservers: [NSObjectProtocol] = []
  private var windowFrame = CGRect.zero
  private var allowedBundles: [String] = []
  private var seq: UInt64 = 0
  private var liveImage: CGImage?
  private var latestPixelHash: UInt64 = 0
  private var lastSentPixelHash: UInt64 = 0
  private var audioRing = Data()
  private let maxAudioRingBytes = 48_000
  private var latestJpegBase64: String?
  private var latestWidth = 0
  private var latestHeight = 0
  private var latestTimestampMs: Double = 0
  private var lastError: String?
  private var codec = "jpeg"
  private var configuredFps = 4
  private let h264Encoder = H264StreamEncoder()
  private func pixelSubsampleHash(_ pb: CVPixelBuffer) -> UInt64 {
    CVPixelBufferLockBaseAddress(pb, .readOnly); defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
    guard let base = CVPixelBufferGetBaseAddress(pb) else { return 0 }
    let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb), bpr = CVPixelBufferGetBytesPerRow(pb)
    let bytes = base.assumingMemoryBound(to: UInt8.self)
    var hash: UInt64 = 14_695_981_039_346_656_037
    for y in stride(from: 0, to: h, by: max(1, h / 24)) {
      for x in stride(from: 0, to: w, by: max(1, w / 32)) {
        let o = y * bpr + x * 4
        hash = (hash ^ (UInt64(bytes[o]) | (UInt64(bytes[o + 1]) << 8) | (UInt64(bytes[o + 2]) << 16))) &* 1_099_511_628_211
      }
    }
    return hash
  }
  private func refreshDisplayFilter() {
    let (cur, did, allowTerms, ok) = lock.withLock { (stream, targetDisplayID, allowTerminals, active) }
    guard ok, did != 0, let cur else { return }
    DispatchQueue.global(qos: .utility).async { [weak self] in
      guard let self, let content = try? getContent(force: true),
            let updated = try? Self.displayFilter(content, did, allowTerminals: allowTerms) else { return }
      self.lock.withLock { if let (_, cfg) = self.still { self.still = (updated, cfg) } }
      cur.updateContentFilter(updated) { _ in }
    }
  }
  func drainSystemAudio() -> [String: Any] {
    let (data, on) = lock.withLock { let d = audioRing; audioRing.removeAll(keepingCapacity: true); return (d, capturesAudio) }
    return ["ok": true, "enabled": on, "sample_rate": 24000, "channels": 1, "pcm_base64": data.isEmpty ? "" : data.base64EncodedString()]
  }
  private func resetStreamState(keepingAudioCapacity: Bool) {
    stream = nil; still = nil; active = false; targetPID = 0; targetWID = 0; targetDisplayID = 0
    capturesAudio = false; audioRing.removeAll(keepingCapacity: keepingAudioCapacity)
    latestPixelHash = 0; lastSentPixelHash = 0; windowFrame = .zero; allowedBundles = []
    liveImage = nil; latestJpegBase64 = nil
  }
  func start(
    pid: Int, wid: Int, maxDim: Int, fps: Int, codec requestedCodec: String = "jpeg",
    allowed: [String] = [], inventory: SCShareableContent? = nil, display: CGDirectDisplayID = 0,
    allowTerminals: Bool = false, captureAudio: Bool = false
  ) throws -> [String: Any] {
    guard CGPreflightScreenCaptureAccess() else { try fail("Screen Recording permission is not granted to this native helper; no prompt was requested") }
    let normalizedCodec = requestedCodec == "h264" ? "h264" : "jpeg", boundedFps = max(1, min(60, fps))
    if lock.withLock({ active && targetPID == pid && targetWID == wid && stream != nil && codec == normalizedCodec && configuredFps == boundedFps && allowedBundles == allowed }) {
      return status(afterSeq: 0, drain: false)
    }
    stop()
    let content = try inventory ?? getContent(force: true)
    let filter: SCContentFilter, frame: CGRect
    if display != 0 {
      filter = try Self.displayFilter(content, display, allowTerminals: allowTerminals); frame = CGDisplayBounds(display)
    } else {
      guard let window = content.windows.first(where: { $0.windowID == CGWindowID(wid) && $0.owningApplication?.processID == pid_t(pid) && pid != getpid() })
      else { try fail("window absent from ScreenCaptureKit inventory") }
      filter = SCContentFilter(desktopIndependentWindow: window); frame = window.frame
    }
    let config = SCStreamConfiguration(), scale = Double(filter.pointPixelScale)
    let ratio = min(1.0, Double(max(128, min(1920, maxDim))) / max(1.0, max(frame.width * scale, frame.height * scale)))
    var targetW = max(64, Int((frame.width * scale * ratio).rounded())), targetH = max(64, Int((frame.height * scale * ratio).rounded()))
    if normalizedCodec == "h264" {
      targetW &= ~1; targetH &= ~1; _ = h264Encoder.configure(width: targetW, height: targetH, fps: boundedFps)
    }
    config.width = targetW; config.height = targetH; config.pixelFormat = kCVPixelFormatType_32BGRA
    config.scalesToFit = true; config.showsCursor = display != 0
    config.queueDepth = normalizedCodec == "h264" ? 4 : 2
    config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(boundedFps))
    if captureAudio {
      config.capturesAudio = true; config.sampleRate = 24000; config.channelCount = 1; config.excludesCurrentProcessAudio = true
    }
    let newStream = SCStream(filter: filter, configuration: config, delegate: self)
    try newStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
    if captureAudio { try newStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue) }
    lock.withLock {
      resetStreamState(keepingAudioCapacity: true)
      still = inventory == nil ? nil : (filter, config); stream = newStream; active = true
      targetPID = pid; targetWID = wid; targetDisplayID = display; self.allowTerminals = allowTerminals
      capturesAudio = captureAudio; windowFrame = frame; allowedBundles = allowed
      codec = normalizedCodec; configuredFps = boundedFps; latestWidth = targetW; latestHeight = targetH; lastError = nil
    }
    if display != 0 {
      let nc = NSWorkspace.shared.notificationCenter
      let obs = [NSWorkspace.didLaunchApplicationNotification, NSWorkspace.didActivateApplicationNotification].map {
        nc.addObserver(forName: $0, object: nil, queue: nil) { [weak self] _ in self?.refreshDisplayFilter() }
      }
      lock.withLock { filterObservers = obs }
    }
    let semaphore = DispatchSemaphore(value: 0)
    var startError: Error?
    newStream.startCapture { startError = $0; semaphore.signal() }
    guard semaphore.wait(timeout: .now() + 3) == .success else { stop(); try fail("ScreenCaptureKit live stream startup timed out") }
    if let err = startError { stop(); try fail("ScreenCaptureKit live stream failed: \(err.localizedDescription)") }
    return status(afterSeq: 0, drain: false)
  }
  func stop() {
    let (current, observers) = lock.withLock {
      let pair = (stream, filterObservers); filterObservers.removeAll(); resetStreamState(keepingAudioCapacity: false); return pair
    }
    observers.forEach(NSWorkspace.shared.notificationCenter.removeObserver)
    if let current {
      let sem = DispatchSemaphore(value: 0)
      current.stopCapture { _ in sem.signal() }
      _ = sem.wait(timeout: .now() + 1)
    }
    // Finish any callbacks that had already accepted a frame before stopping the encoder.
    queue.sync {}; audioQueue.sync {}; h264Encoder.stop()
  }
  func matches(pid: Int, wid: Int, allowed: [String]) -> Bool {
    lock.withLock { active && targetPID == pid && targetWID == wid && allowedBundles == allowed }
  }
  func status(afterSeq: UInt64, drain: Bool = false) -> [String: Any] {
    lock.lock()
    var reply: [String: Any] = [
      "ok": true, "streaming": active, "pid": targetPID, "window_id": targetWID,
      "codec": codec, "width": latestWidth, "height": latestHeight, "timestamp_ms": latestTimestampMs
    ]
    if let lastError { reply["error"] = lastError }
    let h264 = codec == "h264"
    if !h264 {
      let fresh = seq > afterSeq && latestJpegBase64 != nil
      reply["mime"] = "image/jpeg"
      reply["seq"] = seq
      reply["has_frame"] = fresh
      reply["data_base64"] = fresh ? latestJpegBase64 : ""
    }
    lock.unlock()
    if h264 {
      let (samples, head) = h264Encoder.drainFrames(afterSeq: afterSeq)
      let frames = drain ? samples : Array(samples.suffix(1))
      reply["mime"] = "video/h264"
      reply["seq"] = head
      reply["has_frame"] = !frames.isEmpty
      reply["frames"] = frames.map { sample -> [String: Any] in
        var frame: [String: Any] = ["seq": sample.seq, "keyframe": sample.keyframe, "width": sample.width,
          "height": sample.height, "timestamp_ms": sample.timestampMs, "sample_base64": sample.sampleBase64,
          "codec": sample.codecString]
        frame["avcc_base64"] = sample.avccBase64
        return frame
      }
      if let last = frames.last {
        reply["width"] = last.width
        reply["height"] = last.height
        reply["timestamp_ms"] = last.timestampMs
      }
    }
    return reply
  }
  private func jpeg(_ image: CGImage) -> String? {
    let encoded = NSMutableData()
    guard
      let dest = CGImageDestinationCreateWithData(encoded, UTType.jpeg.identifier as CFString, 1, nil)
    else { return nil }
    CGImageDestinationAddImage(dest, image, [kCGImageDestinationLossyCompressionQuality: 0.72] as CFDictionary)
    guard CGImageDestinationFinalize(dest) else { return nil }
    return (encoded as Data).base64EncodedString()
  }
  func liveFrame(_ args: [String: Any]) throws -> [String: Any] {
    let rect = targetPID == 0 ? windowFrame : windowRect(try exactWindow(targetPID, targetWID))
    if targetPID != 0 { AnnotationOverlay.sharedWindow(rect) }
    var frame = desktopContext(rect)
    let wantFresh = args["fresh"] as? Bool == true
    let afterSeq = args["after_seq"] as? UInt64 ?? 0
    lock.lock()
    let current = seq
    let hash = latestPixelHash
    let unchanged = !wantFresh && hash != 0 && hash == lastSentPixelHash
    var image = (current > afterSeq && !unchanged) ? liveImage : nil
    frame["streaming"] = active
    frame["timestamp_ms"] = latestTimestampMs
    frame["seq"] = current
    if image != nil && hash != 0 { lastSentPixelHash = hash }
    lock.unlock()
    if wantFresh, let (filter, config) = still {
      image = try captureImage(filter, config)
      frame["timestamp_ms"] = Date().timeIntervalSince1970 * 1000
    }
    frame["has_frame"] = image != nil
    guard let image else { return frame }
    // Gemini's video input has no caption field. Keep the context outside the UI pixels.
    let w = image.width, h = image.height
    guard let ctx = CGContext(data: nil, width: w, height: h + 24, bitsPerComponent: 8,
      bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else { try fail("cannot annotate frame") }
    ctx.draw(image, in: CGRect(x: 0, y: 24, width: w, height: h))
    ctx.fill(CGRect(x: 0, y: 0, width: w, height: 24))
    let cursor = frame["cursor"] as? [String: CGFloat] ?? [:]
    let label = "Quartz \(Int(rect.minX)),\(Int(rect.minY)) \(Int(rect.width))x\(Int(rect.height)) | cursor \(Int(cursor["x"] ?? 0)),\(Int(cursor["y"] ?? 0)) | \(frame["frontmost_app"] ?? "") \(frame["frontmost_bundle_id"] ?? "")"
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: false)
    (label as NSString).draw(at: NSPoint(x: 4, y: 4), withAttributes: [
      .font: NSFont.monospacedSystemFont(ofSize: 13, weight: .medium), .foregroundColor: NSColor.white])
    NSGraphicsContext.restoreGraphicsState()
    guard let result = ctx.makeImage(), let data = jpeg(result) else { try fail("cannot encode display") }
    frame["width"] = w
    frame["height"] = h
    frame["mime"] = "image/jpeg"
    frame["data_base64"] = data
    return frame
  }
  private func appendAudioSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
    guard CMSampleBufferIsValid(sampleBuffer) else { return }
    var blockBuffer: CMBlockBuffer?
    var abl = AudioBufferList(mNumberBuffers: 1, mBuffers: AudioBuffer(mNumberChannels: 1, mDataByteSize: 0, mData: nil))
    let st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
      sampleBuffer, bufferListSizeNeededOut: nil, bufferListOut: &abl, bufferListSize: MemoryLayout<AudioBufferList>.size,
      blockBufferAllocator: nil, blockBufferMemoryAllocator: nil, flags: UInt32(kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment), blockBufferOut: &blockBuffer)
    guard st == noErr, let mData = abl.mBuffers.mData else { return }
    let count = Int(abl.mBuffers.mDataByteSize) / MemoryLayout<Float>.size
    guard count > 0 else { return }
    let floats = mData.assumingMemoryBound(to: Float.self)
    var pcm = Data(capacity: count * 2)
    for i in 0..<count {
      var s = Int16((max(-1.0 as Float, min(1.0 as Float, floats[i])) * 32767.0).rounded()).littleEndian
      withUnsafeBytes(of: &s) { pcm.append(contentsOf: $0) }
    }
    lock.withLock {
      audioRing.append(pcm)
      if audioRing.count > maxAudioRingBytes { audioRing.removeFirst(audioRing.count - maxAudioRingBytes) }
    }
  }
  func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
    if type == .audio {
      guard lock.withLock({ active && self.stream === stream }) else { return }
      appendAudioSampleBuffer(sampleBuffer)
      return
    }
    guard type == .screen, CMSampleBufferIsValid(sampleBuffer),
      let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
    if let info = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false)
      as? [[SCStreamFrameInfo: Any]], let status = info.first?[.status] as? Int,
      status != SCFrameStatus.complete.rawValue { return }
    let width = CVPixelBufferGetWidth(pixelBuffer), height = CVPixelBufferGetHeight(pixelBuffer)
    guard width > 0, height > 0 else { return }
    guard let (activeCodec, isLive) = lock.withLock({ (active && self.stream === stream) ? (codec, still != nil) : nil }) else { return }
    if activeCodec == "h264" {
      h264Encoder.encode(sampleBuffer: sampleBuffer)
      lock.withLock {
        guard active, self.stream === stream else { return }
        latestWidth = width; latestHeight = height; latestTimestampMs = Date().timeIntervalSince1970 * 1000; lastError = nil
      }
      return
    }
    let hash = isLive ? pixelSubsampleHash(pixelBuffer) : 0
    if isLive && hash != 0 && lock.withLock({ hash == latestPixelHash && liveImage != nil }) { return }
    var image: CGImage?
    guard VTCreateCGImageFromCVPixelBuffer(pixelBuffer, options: nil, imageOut: &image) == noErr, let image else { return }
    let b64 = isLive ? nil : jpeg(image)
    lock.withLock {
      guard active, self.stream === stream else { return }
      if isLive { liveImage = image; latestPixelHash = hash }
      seq &+= 1; latestJpegBase64 = b64; latestWidth = width; latestHeight = height
      latestTimestampMs = Date().timeIntervalSince1970 * 1000; lastError = nil
    }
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

private let readOnlyMethods: Set<String> = [
  "input_activity", "check_permissions", "request_permission", "list_apps", "list_windows",
  "capture_window", "inspect_region", "get_window_state", "observe", "inspect", "preview",
  "start_preview_stream", "poll_preview_frame", "stop_preview_stream",
  "display", "live_start", "live_stop", "live_steer", "live_typing", "live_audio", "live_frame",
  "overlay_draw", "overlay_clear", "overlay_actions", "overlay_capture", "resolve_text_range", "release_held_inputs",
]

func call(_ request: [String: Any]) throws -> [String: Any] {
  guard let method = request["method"] as? String, let args = request["args"] as? [String: Any]
  else { try fail("invalid platform request") }
  let active = !readOnlyMethods.contains(method)
  if active {
    dispatchGeneration = args["cancel_generation"] as? UInt64 ?? cancelGeneration
    setDispatchActive(true)
  }
  defer {
    if active {
      setDispatchActive(false)
      dispatchGeneration = nil
    }
  }
  switch method {
  case "overlay_actions":
    return ["ok": true, "actions": OverlayActionQueue.drain()]
  case "overlay_capture":
    let out = AnnotationOverlay.capture(args)
    CATransaction.flush()
    return out
  case "overlay_draw", "overlay_clear":
    if HUDSignal.state == .paused { try fail("Input cancelled by operator") }
    let out: [String: Any]
    if method == "overlay_clear" {
      AnnotationOverlay.clear()
      out = ["ok": true]
    } else {
      out = try AnnotationOverlay.draw(args)
    }
    CATransaction.flush()
    return out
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
    CFRunLoopRunInMode(.defaultMode, 0, true)
    let windows = windowRows()
    let eligiblePIDs = Set(windows.compactMap { ($0["is_on_screen"] as? Bool == true) ? ($0["pid"] as? Int) : nil })
    let frontmostPID = axPID(focusedApplication())
    var runningBundles = Set<String>()
    var apps = NSWorkspace.shared.runningApplications.filter {
      $0.activationPolicy == .regular || ($0.activationPolicy == .accessory && eligiblePIDs.contains(Int($0.processIdentifier)))
    }.map { app -> [String: Any] in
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
        $0["ax_window"] as? Bool == false && $0["kind"] as? String != "floating" && ($0["title"] as? String ?? "").isEmpty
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
      guard let origin = axPoint(element), let size = axSize(element) else { try fail("target element has no visual bounds for region crop") }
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
      let rawRect = CGRect(x: cx, y: cy, width: cw, height: ch)
      let space = (args["coordinate_space"] as? String)?.lowercased()
      if space == "screen" || (space != "window" && rawRect.intersects(winRect)) {
        cropRect = rawRect.offsetBy(dx: -winRect.minX, dy: -winRect.minY)
      } else {
        cropRect = rawRect
      }
    }
    let (fullImg, frame, redactions, scale) = try captureRedactedWindowCGImage(
      pid, wid, maxImageDimension: 0, policy: args)
    guard let (cropped, resolvedCrop) = cropAndScaleCGImage(fullImg, windowRect: frame, cropRect: cropRect, zoom: zoom) else { try fail("failed to crop window region") }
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
  case "live_start": return try PreviewStreamManager.startLive(args)
  case "live_stop":
    PreviewStreamManager.stopLive()
    return ["ok": true]
  case "live_steer":
    HUDSignal.resumeYield()
    return ["ok": true]
  case "live_typing":
    HumanInputMonitor.shared.setLiveTyping(args["focused"] as? Bool == true)
    return ["ok": true]
  case "live_audio":
    guard let primary = PreviewStreamManager.live.first else { try fail("stream expired") }
    return primary.drainSystemAudio()
  case "live_frame":
    if HUDSignal.state == .paused { try fail("Input cancelled by operator") }
    guard let i = args["index"] as? Int, PreviewStreamManager.live.indices.contains(i) else { try fail("stream expired") }
    return try PreviewStreamManager.live[i].liveFrame(args)
  case "display":
    let id = args["display_id"] as? CGDirectDisplayID ?? CGMainDisplayID()
    let rect = CGDisplayBounds(id)
    let filter = try PreviewStreamManager.displayFilter(getContent(force: true), id, allowTerminals: terminalsAllowed(args))
    let config = SCStreamConfiguration()
    let ratio = min(Double(filter.pointPixelScale), 1920 / max(rect.width, rect.height))
    config.width = max(1, Int((rect.width * ratio).rounded()))
    config.height = max(1, Int((rect.height * ratio).rounded()))
    config.showsCursor = true
    let image = try captureImage(filter, config)
    let path = try string(args, "screenshot_out_file")
    try encodeCGImageToFile(image, outFile: path, format: "jpeg")
    var result = desktopContext(rect)
    result["display_id"] = id
    result["screenshot_file_path"] = path
    result["screenshot_width"] = image.width
    result["screenshot_height"] = image.height
    return result
  case "start_preview_stream":
    // ScreenCaptureKit frames are asynchronous and carry no browser URL identity.
    // The still-preview path can recheck the exact window around each capture.
    if (args["blocked_urls"] as? [String])?.isEmpty == false { try fail("URL restrictions require still preview") }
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
      guard let rawSteps = args["steps"] as? [[String: Any]], (1...20).contains(rawSteps.count) else { try fail("batch requires 1..20 steps") }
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
        try checkGeneration()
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
      let target = name.hasSuffix(".app") ? name : "\(name).app"
      url = NSWorkspace.shared.runningApplications.first { $0.localizedName?.caseInsensitiveCompare(name) == .orderedSame }?.bundleURL
        ?? ["/Applications", "/System/Applications", "/System/Applications/Utilities", NSHomeDirectory() + "/Applications"]
          .map { URL(fileURLWithPath: $0).appendingPathComponent(target) }
          .first { FileManager.default.fileExists(atPath: $0.path) }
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
    try checkIntervention()
    let app = try awaitResult("app launch") { NSWorkspace.shared.openApplication(at: url, configuration: config, completionHandler: $0) }
    if config.activates { _ = app.activate() }
    if let revealPath = args["reveal_path"] as? String, !revealPath.isEmpty {
      try checkIntervention()
      NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: revealPath)])
    }
    return [
      "ok": true, "pid": app.processIdentifier, "name": app.localizedName ?? identifier,
      "bundle_id": app.bundleIdentifier ?? identifier,
      "windows": windowRows(pid: Int(app.processIdentifier)),
    ]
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
