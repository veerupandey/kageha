import AppKit
import ImageIO
import WebKit

private func tint(_ rgb: Int, alpha: CGFloat = 1) -> CGColor {
  NSColor(srgbRed: CGFloat(rgb >> 16)/255, green: CGFloat(rgb >> 8 & 255)/255, blue: CGFloat(rgb & 255)/255, alpha: alpha).cgColor
}

private func makeGlass(_ size: CGSize, radius: CGFloat, border: CGColor, borderWidth: CGFloat) -> NSVisualEffectView {
  let v = NSVisualEffectView(frame: NSRect(origin: .zero, size: size))
  v.material = .hudWindow; v.blendingMode = .behindWindow; v.state = .active; v.appearance = NSAppearance(named: .darkAqua)
  v.autoresizingMask = [.width, .height]; v.wantsLayer = true
  v.layer?.cornerRadius = radius; v.layer?.masksToBounds = true; v.layer?.borderWidth = borderWidth; v.layer?.borderColor = border
  return v
}

private func pillLayer(_ rect: CGRect, radius: CGFloat, fill: CGColor, stroke: CGColor) -> CAShapeLayer {
  let bg = CAShapeLayer()
  bg.path = CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
  bg.fillColor = fill; bg.strokeColor = stroke; bg.lineWidth = 1
  return bg
}

private extension CALayer {
  func animate(_ key: String, _ start: Any, _ end: Any, _ seconds: Double, repeatForever: Bool = false) {
    let animation = CABasicAnimation(keyPath: key)
    animation.fromValue = start
    animation.toValue = end
    animation.duration = seconds
    animation.timingFunction = CAMediaTimingFunction(name: repeatForever ? .easeInEaseOut : .easeOut)
    if repeatForever {
      animation.autoreverses = true
      animation.repeatCount = .infinity
    }
    add(animation, forKey: key)
  }

  func glow(_ color: CGColor, radius: CGFloat = 6) {
    shadowColor = color
    shadowOpacity = 0.65
    shadowOffset = .zero
    shadowRadius = radius
  }
}

private func stroke(_ path: CGPath, _ color: CGColor, _ width: CGFloat) -> CAShapeLayer {
  let shape = CAShapeLayer()
  shape.path = path
  shape.strokeColor = color
  shape.fillColor = nil
  shape.lineWidth = width
  shape.lineJoin = .round
  shape.lineCap = .round
  shape.glow(color)
  return shape
}

// Panels stay alive (and keep their window numbers) for the lifetime of the filters.
enum AnnotationOverlay {
  fileprivate struct Screen {
    let panel: NSPanel
    let aura: CAShapeLayer
    let marks = CALayer()
    let cursor: CAShapeLayer
    let quartz: CGRect

    init(_ screen: NSScreen) {
      panel = AnnotationOverlay.panel(screen.frame, interactive: false)
      let bounds = panel.contentView!.bounds
      quartz = CGRect(x: screen.frame.minX, y: CGDisplayBounds(CGMainDisplayID()).height - screen.frame.maxY,
                      width: bounds.width, height: bounds.height)
      aura = stroke(CGPath(rect: bounds.insetBy(dx: 2.5, dy: 2.5), transform: nil), tint(0x38bdf8), 5)
      aura.frame = bounds
      aura.actions = ["hidden": NSNull()]
      aura.isHidden = true
      marks.frame = bounds
      let arrow = CGMutablePath()
      arrow.addLines(between: [CGPoint.zero, CGPoint(x: 1, y: -19), CGPoint(x: 6, y: -14),
        CGPoint(x: 10, y: -22), CGPoint(x: 14, y: -20), CGPoint(x: 10, y: -12), CGPoint(x: 17, y: -12)])
      arrow.closeSubpath()
      cursor = stroke(arrow, NSColor.white.cgColor, 1.5)
      cursor.bounds = CGRect(x: -24, y: -24, width: 48, height: 48)
      cursor.fillColor = tint(0x38bdf8)
      cursor.glow(tint(0x38bdf8), radius: 4)
      cursor.zPosition = 1
      cursor.contentsScale = screen.backingScaleFactor
      panel.contentView?.layer?.addSublayer(aura)
      panel.contentView?.layer?.addSublayer(marks)
      panel.orderFrontRegardless()
    }

    func point(_ x: Double, _ y: Double) -> CGPoint { CGPoint(x: x - quartz.minX, y: quartz.maxY - y) }
  }

  fileprivate static var screens: [Screen] = []
  private static var hud: NSPanel?
  private static var dismissPill: NSPanel?, dismissPillEnabled = false
  private static var keyedMarks: [String: [CALayer]] = [:]
  private static var widgets: [String: OverlayWidgetPanel] = [:]
  private static var surfaceCards: [String: OverlaySurfacePanel] = [:]
  private struct Attachment {
    let windowID: CGWindowID
    let pid: pid_t
    let originalFrame: CGRect
    let generation: UInt64
    let originalWidgetFrame: CGRect?
    let originalFootprint: CGRect
    let allowedBundles: [String]
    let blockedUrls: [String]
    let allowTerminals: Bool
    var lastFrame: CGRect?
    var lastHidden: Bool?
    var vanishedTicks: Int
  }
  private static var attachments: [String: Attachment] = [:]
  private static var generations: [String: UInt64] = [:]
  private static var timers: [String: DispatchWorkItem] = [:]
  private static var generation: UInt64 = 0
  private static var lastAttachmentRefresh: TimeInterval = 0
  private static var screenTopology: [CGRect] = []
  private static var reviewPill: NSPanel?
  private static var reviewProgress: CALayer?
  private static var liveCaptionPanel: OverlayLiveCaptionPanel?
  private static var capturePanels: [SpatialCapturePanel] = []
  private static var activeCaptureId: String?
  private static weak var button: PauseButton?
  static var windowIDs: Set<CGWindowID> {
    let extra: [NSPanel] = [hud, dismissPill, reviewPill, liveCaptionPanel].compactMap { $0 }
      + Array(widgets.values) + Array(surfaceCards.values) + capturePanels
    return Set((screens.map(\.panel) + extra).map { CGWindowID($0.windowNumber) })
  }

  private static func panel(_ frame: NSRect, interactive: Bool) -> NSPanel {
    let panel = NSPanel(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel],
                        backing: .buffered, defer: false)
    panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
    panel.level = .screenSaver
    panel.hidesOnDeactivate = false
    panel.ignoresMouseEvents = !interactive
    panel.isOpaque = false
    panel.hasShadow = false
    panel.backgroundColor = .clear
    panel.sharingType = .none
    panel.animationBehavior = .none
    panel.contentView?.wantsLayer = true
    return panel
  }

  static func prepare() {
    _ = NSApplication.shared
    let current = NSScreen.screens.map(\.frame)
    guard screens.map(\.panel.frame) != current else { return }
    clear()
    screens.forEach { $0.panel.orderOut(nil) }
    screens = NSScreen.screens.map(Screen.init)
    screenTopology = current
  }

  static func showHUD(all: Bool = false, window: Bool = false) {
    prepare()
    guard let screen = NSScreen.screens.first?.visibleFrame else { return }
    let frame = NSRect(x: screen.midX - 96, y: screen.maxY - 44, width: 192, height: 34)
    let pill = panel(frame, interactive: true)
    let glass = makeGlass(frame.size, radius: frame.height / 2, border: NSColor(white: 1, alpha: 0.16).cgColor, borderWidth: 1 / pill.backingScaleFactor)
    let pause = PauseButton(frame: glass.bounds)
    pause.isBordered = false; pause.font = .systemFont(ofSize: 13, weight: .semibold); pause.contentTintColor = .white; pause.wantsLayer = true
    pause.indicator.frame = pause.bounds; pause.layer?.addSublayer(pause.indicator)
    glass.addSubview(pause); pill.contentView = glass
    hud = pill; button = pause
    HUDSignal.reset()
    let mouse = NSEvent.mouseLocation
    for s in screens {
      s.cursor.position = CGPoint(x: mouse.x - s.panel.frame.minX, y: mouse.y - s.panel.frame.minY)
      s.aura.isHidden = window || (!all && s.quartz != CGDisplayBounds(CGMainDisplayID()))
    }
    updateHUD()
    glass.layer?.animate("opacity", 0, 1, 0.16)
    pill.orderFrontRegardless()
  }

  static func sharedWindow(_ rect: CGRect) {
    for s in screens { s.aura.isHidden = !s.quartz.intersects(rect) }
  }

  static func hideHUD() {
    button?.indicator.sublayers = nil
    hud?.orderOut(nil)
    hud = nil
    button = nil
    for s in screens {
      s.aura.removeAllAnimations()
      s.aura.isHidden = true
    }
    clear()
  }

  fileprivate struct CapWin { let id: UInt64; let app, title: String; let rect: CGRect }
  private static var cachedWindows: [CapWin] = [], lastWinScan: CFTimeInterval = 0

  private static func teardownCapture() {
    if !capturePanels.isEmpty { NSCursor.pop() }
    capturePanels.forEach { $0.orderOut(nil) }; capturePanels.removeAll(); cachedWindows.removeAll(); activeCaptureId = nil
  }

  static func capture(_ args: [String: Any]) -> [String: Any] {
    let reqId = (args["request_id"] as? String) ?? ""
    if args["cancel"] as? Bool == true { cancelCapture(reqId: reqId.isEmpty ? nil : reqId, emit: true); return ["ok": true, "cancelled": true] }
    guard !reqId.isEmpty else { return ["ok": false, "error": "request_id required"] }
    prepare(); teardownCapture(); activeCaptureId = reqId; refreshWindows(force: true)
    let snap = (args["snapshot_path"] as? String) ?? "", mainH = CGDisplayBounds(CGMainDisplayID()).height
    capturePanels = NSScreen.screens.map { s in
      SpatialCapturePanel(screenFrame: s.frame, quartz: CGRect(x: s.frame.minX, y: mainH - s.frame.maxY, width: s.frame.width, height: s.frame.height), requestId: reqId, snapshotPath: snap)
    }
    NSApp.activate(ignoringOtherApps: true); capturePanels.forEach { $0.orderFrontRegardless() }
    capturePanels.first?.makeKeyAndOrderFront(nil); NSCursor.crosshair.push()
    return ["ok": true, "started": true, "request_id": reqId]
  }

  fileprivate static func cancelCapture(reqId: String?, emit: Bool) {
    guard let cur = activeCaptureId, reqId == nil || reqId == cur else { return }
    teardownCapture()
    if emit { OverlayActionQueue.enqueue(["kind": "desktop_point", "request_id": cur, "cancelled": true]) }
  }

  fileprivate static func finishCapture(requestId: String, snapshotPath: String, quartzRect: CGRect,
                                        windowId: UInt64, app: String, title: String, strokeNorm: [[Double]]) {
    guard activeCaptureId == requestId else { return }
    teardownCapture(); CATransaction.flush()
    if HUDSignal.state == .paused {
      OverlayActionQueue.enqueue(["kind": "desktop_point", "request_id": requestId, "cancelled": true])
      return
    }
    let cg = (!snapshotPath.isEmpty && quartzRect.width >= 4 && quartzRect.height >= 4)
      ? CGWindowListCreateImage(quartzRect, .optionOnScreenOnly, kCGNullWindowID, [.bestResolution]) : nil
    let rectArr = [quartzRect.minX, quartzRect.minY, quartzRect.width, quartzRect.height].map { Int($0.rounded()) }
    DispatchQueue.global(qos: .userInitiated).async {
      var saved = false
      if var img = cg {
        if strokeNorm.count >= 2, let cs = img.colorSpace ?? CGColorSpace(name: CGColorSpace.sRGB),
           let ctx = CGContext(data: nil, width: img.width, height: img.height, bitsPerComponent: 8, bytesPerRow: 0, space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) {
          let w = CGFloat(img.width), h = CGFloat(img.height)
          ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
          ctx.setStrokeColor(tint(0x22d3ee, alpha: 0.92)); ctx.setLineWidth(max(3, min(w, h) * 0.006))
          ctx.setLineCap(.round); ctx.setLineJoin(.round); ctx.beginPath()
          for (i, pt) in strokeNorm.enumerated() where pt.count == 2 {
            let p = CGPoint(x: pt[0] * w, y: (1 - pt[1]) * h); i == 0 ? ctx.move(to: p) : ctx.addLine(to: p)
          }
          ctx.strokePath(); if let out = ctx.makeImage() { img = out }
        }
        let tmp = URL(fileURLWithPath: snapshotPath + ".tmp")
        if let dest = CGImageDestinationCreateWithURL(tmp as CFURL, "public.png" as CFString, 1, nil) {
          CGImageDestinationAddImage(dest, img, nil)
          if CGImageDestinationFinalize(dest) { try? FileManager.default.removeItem(atPath: snapshotPath); saved = (try? FileManager.default.moveItem(at: tmp, to: URL(fileURLWithPath: snapshotPath))) != nil }
          else { try? FileManager.default.removeItem(at: tmp) }
        }
      }
      OverlayActionQueue.enqueue(["kind": "desktop_point", "request_id": requestId, "cancelled": false, "window_id": windowId, "app": app, "title": title, "rect": rectArr, "snapshot_path": saved ? snapshotPath : ""])
    }
  }

  fileprivate static func refreshWindows(force: Bool = false) {
    let now = CACurrentMediaTime(); if !force && now - lastWinScan < 0.15 { return }
    lastWinScan = now; let skip = windowIDs
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else { return }
    cachedWindows = list.compactMap { info in
      guard (info[kCGWindowLayer as String] as? Int ?? 0) == 0, let wid = info[kCGWindowNumber as String] as? UInt32, !skip.contains(wid),
            let b = info[kCGWindowBounds as String] as? [String: Any], let r = CGRect(dictionaryRepresentation: b as CFDictionary), r.width >= 32, r.height >= 32 else { return nil }
      return CapWin(id: UInt64(wid), app: (info[kCGWindowOwnerName as String] as? String) ?? "Window", title: (info[kCGWindowName as String] as? String) ?? "", rect: r)
    }
  }

  fileprivate static func windowAt(quartzPoint pt: CGPoint, force: Bool = false) -> CapWin? { refreshWindows(force: force); return cachedWindows.first { $0.rect.contains(pt) } }

  static func updateHUD() {
    guard let button else { return }
    let state = HUDSignal.state
    guard button.title != state.rawValue else { return }
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }
    button.title = state.rawValue
    button.indicator.sublayers = nil
    if state == .paused { clear() }
    let working = state == .working
    let yielding = state == .yielding
    let color = tint(working ? 0x6366f1 : (state == .paused || yielding) ? 0xf59e0b : 0x38bdf8)
    for s in screens {
      let edge = s.aura
      edge.removeAllAnimations()
      edge.strokeColor = color
      edge.glow(color)
      edge.opacity = 0.45
      if state != .paused {
        edge.animate("opacity", working ? 0.45 : 0.22, working ? 0.85 : 0.50, working ? 1.1 : 2.4, repeatForever: true)
      }
    }
    for i in 0..<(working ? 3 : 1) {
      let light = CALayer()
      let fill = working && i == 1 ? tint(0x38bdf8) : color
      light.backgroundColor = fill
      light.frame = working ? CGRect(x: 15 + i*5, y: 10, width: 3, height: 14) : CGRect(x: 17, y: 12, width: 10, height: 10)
      light.cornerRadius = light.bounds.width / 2
      light.glow(fill, radius: 3)
      button.indicator.addSublayer(light)
      if working { light.animate("transform.scale.y", 0.32, 1, [0.34, 0.22, 0.28][i], repeatForever: true) }
      if state == .listening || yielding { light.animate("opacity", 0.5, 1, yielding ? 1.2 : 2.4, repeatForever: true) }
    }
  }

  private static func scheduleTTL(id: String, ttlMs: Int?, generation gen: UInt64) {
    timers.removeValue(forKey: id)?.cancel()
    guard let ttl = ttlMs, ttl > 0 else { return }
    let work = DispatchWorkItem {
      timers.removeValue(forKey: id)
      if generations[id] == gen { erase(ids: [id]) }
    }
    timers[id] = work
    DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(ttl), execute: work)
  }

  static func clear(keepLiveCaption: Bool = false) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    for s in screens {
      s.cursor.removeAllAnimations()
      s.marks.sublayers = nil
    }
    let captionTimer = keepLiveCaption ? timers.removeValue(forKey: "__live_caption") : nil
    let captionGen = keepLiveCaption ? generations["__live_caption"] : nil
    timers.values.forEach { $0.cancel() }
    timers.removeAll()
    keyedMarks.removeAll()
    attachments.removeAll(); generations.removeAll()
    if let captionTimer { timers["__live_caption"] = captionTimer }
    if let captionGen { generations["__live_caption"] = captionGen }
    for w in widgets.values { w.orderOut(nil); w.close() }
    widgets.removeAll()
    for c in surfaceCards.values { c.orderOut(nil); c.close() }
    surfaceCards.removeAll()
    OverlayActionQueue.clear()
    dismissPill?.orderOut(nil); dismissPill?.close(); dismissPill = nil; dismissPillEnabled = false
    if !keepLiveCaption { liveCaptionPanel?.orderOut(nil); liveCaptionPanel?.close(); liveCaptionPanel = nil }
    hideClickReview()
    CATransaction.commit(); NSApp?.updateWindows()
  }

  static func erase(ids: [String]) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    for id in ids {
      timers.removeValue(forKey: id)?.cancel()
      attachments.removeValue(forKey: id); generations.removeValue(forKey: id)
      keyedMarks.removeValue(forKey: id)?.forEach { $0.removeFromSuperlayer() }
      if id == "__live_caption" {
        liveCaptionPanel?.orderOut(nil); liveCaptionPanel?.close(); liveCaptionPanel = nil
      }
      if let w = widgets.removeValue(forKey: id) { w.orderOut(nil); w.close() }
      if let c = surfaceCards.removeValue(forKey: id) { c.orderOut(nil); c.close() }
    }
    if keyedMarks.isEmpty && widgets.isEmpty && surfaceCards.isEmpty {
      dismissPill?.orderOut(nil); dismissPill?.close(); dismissPill = nil; dismissPillEnabled = false
    } else if dismissPillEnabled {
      showDismissPill()
    }
    CATransaction.commit(); NSApp?.updateWindows()
  }

  static func pointer(x: Double, y: Double, ripple: Bool, from: (Double, Double)? = nil, animated: Bool = true) {
    guard hud != nil, HUDSignal.state != .paused else { return }
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }
    for s in screens {
      let end = s.point(x, y), cursor = s.cursor
      let start = from.map { s.point($0.0, $0.1) }
      let origin = start ?? cursor.presentation()?.position ?? cursor.position
      cursor.removeAnimation(forKey: "position")
      if animated { cursor.animate("position", origin, end, 0.11) }
      cursor.position = end
      if cursor.superlayer == nil { s.marks.addSublayer(cursor) }
      func fade(_ path: CGPath, ring: Bool) {
        let effect = stroke(path, tint(0x38bdf8), 2)
        effect.contentsScale = s.panel.backingScaleFactor
        effect.opacity = 0
        CATransaction.begin()
        CATransaction.setCompletionBlock { [weak effect] in effect?.removeFromSuperlayer() }
        if ring {
          effect.bounds = path.boundingBox
          effect.position = end
          effect.animate("transform.scale", 0.4, 2.0, 0.36)
        } else { effect.frame = s.marks.bounds }
        effect.animate("opacity", 0.85, 0, ring ? 0.36 : 0.45)
        s.marks.addSublayer(effect)
        CATransaction.commit()
      }
      if let start {
        let path = CGMutablePath()
        path.addLines(between: [start, end])
        fade(path, ring: false)
      }
      if ripple {
        fade(CGPath(ellipseIn: CGRect(x: -12, y: -12, width: 24, height: 24), transform: nil), ring: true)
      }
    }
  }

  private static func layerBounds(of layer: CALayer) -> CGRect {
    var box = CGRect.null
    for child in layer.sublayers ?? [] where child.name != "laserTip" {
      let raw = (child as? CAShapeLayer)?.path?.boundingBoxOfPath ?? child.bounds
      if !raw.isNull && !raw.isInfinite {
        let local = child.convert(raw, to: layer)
        if !local.isNull && !local.isInfinite { box = box.union(local) }
      }
    }
    return box
  }

  private static func overlayContentBounds() -> NSRect? {
    var union = CGRect.null
    if let s = screens.first {
      for layers in keyedMarks.values {
        guard let layer = layers.first, !layer.isHidden else { continue }
        let b = layerBounds(of: layer).applying(layer.affineTransform())
        if !b.isNull && !b.isInfinite {
          union = union.union(CGRect(x: s.panel.frame.minX + b.minX, y: s.panel.frame.minY + b.minY, width: b.width, height: b.height))
        }
      }
    }
    for widget in widgets.values where widget.isVisible { union = union.union(widget.frame) }
    guard !union.isNull, union.width >= 20, union.height >= 20 else { return nil }
    return union
  }

  private static func showDismissPill() {
    guard let box = overlayContentBounds(), let screen = NSScreen.screens.first(where: { $0.frame.intersects(box) })?.visibleFrame ?? NSScreen.screens.first?.visibleFrame else {
      dismissPill?.orderOut(nil); dismissPill?.close(); dismissPill = nil
      return
    }
    let size: CGFloat = 28, margin: CGFloat = 10
    let x = max(screen.minX + margin, min(box.maxX - size - margin, screen.maxX - size - margin))
    let y = max(screen.minY + margin, min(box.maxY - size - margin, screen.maxY - size - margin))
    let frame = NSRect(x: x, y: y, width: size, height: size)
    if let pill = dismissPill {
      pill.setFrame(frame, display: true)
      pill.orderFrontRegardless()
      return
    }
    let pill = panel(frame, interactive: true)
    let glass = makeGlass(frame.size, radius: size / 2, border: NSColor(white: 1, alpha: 0.28).cgColor, borderWidth: 1 / pill.backingScaleFactor)
    let btn = ClearButton(frame: glass.bounds)
    btn.isBordered = false; btn.title = "×"; btn.toolTip = "Close overlay"
    btn.font = .systemFont(ofSize: 15, weight: .bold); btn.contentTintColor = .white
    glass.addSubview(btn); pill.contentView = glass; dismissPill = pill; pill.orderFrontRegardless()
  }

  private static func parseColor(_ raw: String?, fallback: Int = 0x38bdf8, alpha: CGFloat = 1) throws -> CGColor {
    let hex = (raw ?? String(format: "%06x", fallback)).trimmingCharacters(in: CharacterSet(charactersIn: "#"))
    guard hex.count == 6, let rgb = Int(hex, radix: 16) else { try fail("expected #RRGGBB") }
    return tint(rgb, alpha: alpha)
  }

  private static func styledText(_ text: String, subtitle: String? = nil, size: CGFloat, color: CGColor,
                                 align: NSTextAlignment, bold: Bool, width: CGFloat, scale: CGFloat,
                                 mono: Bool = false, glowColor: CGColor? = nil) -> (CATextLayer, CGSize) {
    let para = NSMutableParagraphStyle()
    para.alignment = align; para.lineBreakMode = .byWordWrapping; para.lineSpacing = 2
    let mainFont = mono
      ? NSFont.monospacedSystemFont(ofSize: size, weight: bold ? .semibold : .medium)
      : NSFont.systemFont(ofSize: size, weight: bold ? .semibold : .regular)
    let subFont = mono
      ? NSFont.monospacedSystemFont(ofSize: max(10, size - 2.5), weight: .regular)
      : NSFont.systemFont(ofSize: max(10, size - 2.5), weight: .regular)
    let attr = NSMutableAttributedString(string: text, attributes: [
      .font: mainFont,
      .foregroundColor: NSColor(cgColor: color) ?? NSColor.white, .paragraphStyle: para,
    ])
    if let sub = subtitle, !sub.isEmpty {
      attr.append(NSAttributedString(string: "\n" + sub, attributes: [
        .font: subFont,
        .foregroundColor: NSColor(white: 0.84, alpha: 0.92), .paragraphStyle: para,
      ]))
    }
    let measured = attr.boundingRect(with: NSSize(width: max(20, width), height: 1000), options: [.usesLineFragmentOrigin, .usesFontLeading]).size
    let layer = CATextLayer()
    layer.string = attr; layer.isWrapped = true; layer.truncationMode = .end; layer.contentsScale = scale
    layer.alignmentMode = align == .center ? .center : align == .right ? .right : .left
    if let g = glowColor {
      layer.glow(g, radius: 7)
    } else {
      layer.glow(NSColor.black.cgColor, radius: 2); layer.shadowOffset = CGSize(width: 0, height: -1)
    }
    return (layer, CGSize(width: ceil(measured.width), height: ceil(measured.height) + 4))
  }

  private static func addCornerBrackets(to container: CALayer, rect: CGRect, color: CGColor, scale: CGFloat, delay: Double, duration: Double) {
    let maxArm = min(rect.width, rect.height) * 0.45
    let arm = max(2, min(18, min(maxArm, min(rect.width, rect.height) * 0.25)))
    let bp = CGMutablePath()
    // Top-left, top-right, bottom-right, bottom-left HUD brackets.
    bp.move(to: CGPoint(x: rect.minX, y: rect.maxY - arm)); bp.addLine(to: CGPoint(x: rect.minX, y: rect.maxY)); bp.addLine(to: CGPoint(x: rect.minX + arm, y: rect.maxY))
    bp.move(to: CGPoint(x: rect.maxX - arm, y: rect.maxY)); bp.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY)); bp.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY - arm))
    bp.move(to: CGPoint(x: rect.maxX, y: rect.minY + arm)); bp.addLine(to: CGPoint(x: rect.maxX, y: rect.minY)); bp.addLine(to: CGPoint(x: rect.maxX - arm, y: rect.minY))
    bp.move(to: CGPoint(x: rect.minX + arm, y: rect.minY)); bp.addLine(to: CGPoint(x: rect.minX, y: rect.minY)); bp.addLine(to: CGPoint(x: rect.minX, y: rect.minY + arm))
    let layer = stroke(bp, color, 2.2); layer.frame = container.bounds; layer.contentsScale = scale
    layer.glow(color, radius: 8)
    animateStroke(layer, path: bp, in: container, color: color, scale: scale, duration: duration, delay: delay, spark: false)
    container.addSublayer(layer)
  }

  private static func animateStroke(_ shape: CAShapeLayer, path: CGPath, in container: CALayer,
                                    color: CGColor, scale: CGFloat, duration: Double, delay: Double, spark: Bool,
                                    followPath: CGPath? = nil) {
    let drawAnim = CABasicAnimation(keyPath: "strokeEnd")
    drawAnim.fromValue = 0.0; drawAnim.toValue = 1.0; drawAnim.duration = duration
    drawAnim.timingFunction = CAMediaTimingFunction(name: spark ? .linear : .easeInEaseOut)
    if delay > 0 {
      drawAnim.beginTime = CACurrentMediaTime() + delay
      drawAnim.fillMode = .backwards
    }
    shape.add(drawAnim, forKey: "strokeEnd")
    guard spark && duration >= 0.25 else { return }
    let tip = CAShapeLayer()
    tip.name = "laserTip"
    tip.bounds = CGRect(x: -6, y: -6, width: 12, height: 12); tip.zPosition = 2
    tip.path = CGPath(ellipseIn: CGRect(x: -4, y: -4, width: 8, height: 8), transform: nil)
    tip.fillColor = NSColor.white.cgColor; tip.strokeColor = color; tip.lineWidth = 2
    tip.glow(color, radius: 10); tip.contentsScale = scale; tip.opacity = 0
    let follow = CAKeyframeAnimation(keyPath: "position")
    follow.path = followPath ?? path; follow.duration = duration; follow.calculationMode = .paced
    let vis = CAKeyframeAnimation(keyPath: "opacity")
    vis.values = [0.0, 1.0, 1.0, 0.0]; vis.keyTimes = [0.0, 0.06, 0.9, 1.0]; vis.duration = duration
    let group = CAAnimationGroup()
    group.animations = [follow, vis]; group.duration = duration
    group.timingFunction = CAMediaTimingFunction(name: .linear)
    if delay > 0 { group.beginTime = CACurrentMediaTime() + delay; group.fillMode = .backwards }
    CATransaction.begin()
    CATransaction.setCompletionBlock { [weak tip] in tip?.removeFromSuperlayer() }
    tip.add(group, forKey: "laserTip")
    container.addSublayer(tip)
    CATransaction.commit()
  }

  private static func animateTypewriter(layer: CATextLayer, fullText: String, subtitle: String?,
                                        size: CGFloat, color: CGColor, align: NSTextAlignment,
                                        bold: Bool, mono: Bool, id: String, gen: UInt64, delayMs: Int, durationMs: Int) {
    let chars = Array(fullText)
    guard !chars.isEmpty else { return }
    let makeAttr: (String, String?) -> NSAttributedString = { main, sub in
      let para = NSMutableParagraphStyle()
      para.alignment = align; para.lineBreakMode = .byWordWrapping; para.lineSpacing = 2
      let mf = mono ? NSFont.monospacedSystemFont(ofSize: size, weight: bold ? .semibold : .medium)
                    : NSFont.systemFont(ofSize: size, weight: bold ? .semibold : .regular)
      let sf = mono ? NSFont.monospacedSystemFont(ofSize: max(10, size - 2.5), weight: .regular)
                    : NSFont.systemFont(ofSize: max(10, size - 2.5), weight: .regular)
      let a = NSMutableAttributedString(string: main, attributes: [
        .font: mf, .foregroundColor: NSColor(cgColor: color) ?? NSColor.white, .paragraphStyle: para,
      ])
      if let sub, !sub.isEmpty {
        a.append(NSAttributedString(string: "\n" + sub, attributes: [
          .font: sf, .foregroundColor: NSColor(white: 0.84, alpha: 0.92), .paragraphStyle: para,
        ]))
      }
      return a
    }
    // Preserve full final text on the layer so renderSnapshot always captures readable text.
    layer.setValue(makeAttr(fullText, subtitle), forKey: "kagehaFinalText")
    let steps = min(chars.count, max(1, min(36, durationMs / 16)))
    layer.string = makeAttr(delayMs > 0 ? "" : "▍", nil)
    // Chain a single scheduled step at a time instead of flooding the main queue with 36 closures.
    func tick(_ step: Int) {
      let waitMs = step == 1 ? delayMs + max(12, durationMs / steps) : max(12, durationMs / steps)
      DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(waitMs)) { [weak layer] in
        guard let layer, generations[id] == gen else { return }
        let done = step >= steps
        let count = done ? chars.count : max(1, Int(Double(chars.count) * Double(step) / Double(steps)))
        layer.string = makeAttr(done ? String(chars[0..<count]) : String(chars[0..<count]) + "▍", done ? subtitle : nil)
        if !done { tick(step + 1) }
      }
    }
    tick(1)
  }

  private static func parsePoints(_ raw: Any?, on s: Screen) throws -> [CGPoint] {
    guard let list = raw as? [Any], list.count >= 2 else { try fail("points requires at least 2 [x,y] coordinates") }
    return try list.map { entry in
      if let p = entry as? [NSNumber], p.count >= 2, p[0].doubleValue.isFinite, p[1].doubleValue.isFinite {
        return s.point(p[0].doubleValue, p[1].doubleValue)
      }
      if let o = entry as? [String: Any], let px = (o["x"] as? NSNumber)?.doubleValue, let py = (o["y"] as? NSNumber)?.doubleValue, px.isFinite, py.isFinite {
        return s.point(px, py)
      }
      try fail("invalid point coordinate")
    }
  }

  private static func addArrowhead(_ path: CGMutablePath, from: CGPoint, to end: CGPoint, size: CGFloat = 12) {
    let angle = atan2(from.y - end.y, from.x - end.x)
    for t in [angle - 0.46, angle + 0.46] { path.move(to: end); path.addLine(to: CGPoint(x: end.x + size * cos(t), y: end.y + size * sin(t))) }
  }

  private static func flipQuartz(_ r: CGRect) -> CGRect {
    CGRect(x: r.minX, y: CGDisplayBounds(CGMainDisplayID()).height - r.maxY, width: r.width, height: r.height)
  }

  private struct WidgetSpec {
    let html: String, presentation: String, fullscreen: Bool, frame: NSRect, title: String, border: CGColor
  }

  private static func activeDisplayFrame(_ item: [String: Any]) -> NSRect {
    if let px = (item["x"] as? NSNumber)?.doubleValue, let py = (item["y"] as? NSNumber)?.doubleValue, px.isFinite, py.isFinite {
      let appPt = CGPoint(x: px, y: CGDisplayBounds(CGMainDisplayID()).height - py)
      if let hit = screens.first(where: { $0.panel.frame.contains(appPt) }) { return hit.panel.frame }
    }
    let mouse = NSEvent.mouseLocation
    if let hit = screens.first(where: { $0.panel.frame.contains(mouse) }) { return hit.panel.frame }
    return NSScreen.main?.frame ?? screens.first?.panel.frame ?? NSRect(x: 0, y: 0, width: 1280, height: 800)
  }

  private static func parseWidgetSpec(_ item: [String: Any], attachedFrame: CGRect? = nil) throws -> WidgetSpec {
    let html = try string(item, "html")
    guard html.utf8.count <= 262_144 else { try fail("html widget exceeds 256 KB") }
    let isScene = (item["presentation"] as? String)?.lowercased() == "scene"
    let fullscreen = item["fullscreen"] as? Bool == true
    let fitWindow = attachedFrame != nil && (item["fit_window"] as? Bool == true || fullscreen)
    let title = (item["title"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? (isScene ? "Kageha Scene" : "Kageha Live Widget")
    let border = try parseColor(item["color"] as? String, fallback: 0x38bdf8, alpha: 0.65)
    let frame: NSRect = fitWindow ? flipQuartz(attachedFrame!) : fullscreen ? activeDisplayFrame(item)
      : flipQuartz(CGRect(x: try finite(item, "x"), y: try finite(item, "y"),
        width: max(180, min(isScene ? 2400 : 1400, (item["width"] as? NSNumber)?.doubleValue ?? 460)),
        height: max(120, min(isScene ? 1600 : 920, (item["height"] as? NSNumber)?.doubleValue ?? 340))))
    return WidgetSpec(html: html, presentation: isScene ? "scene" : "widget", fullscreen: fullscreen && !fitWindow, frame: frame, title: title, border: border)
  }

  private static func showLiveCaption(_ item: [String: Any], ttlDefault: Int?) {
    let text = ((item["text"] as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines), id = "__live_caption"
    generation &+= 1; generations[id] = generation
    if text.isEmpty { erase(ids: [id]); return }
    let role = ((item["role"] as? String) ?? "assistant").lowercased()
    let state = ((item["state"] as? String) ?? (role == "user" ? "you" : "speaking")).lowercased()
    let vis = (NSScreen.screens.first(where: { $0.frame.contains(NSEvent.mouseLocation) }) ?? NSScreen.main ?? NSScreen.screens.first)?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1280, height: 800)
    let panel = liveCaptionPanel ?? OverlayLiveCaptionPanel()
    panel.configure(visibleFrame: vis, role: role, state: state, text: text)
    liveCaptionPanel = panel; panel.orderFrontRegardless()
    scheduleTTL(id: id, ttlMs: max(1500, min(20_000, (item["ttl_ms"] as? NSNumber)?.intValue ?? ttlDefault ?? 6000)), generation: generation)
  }

  private static func upsertWidget(_ id: String, _ item: [String: Any], spec preParsed: WidgetSpec? = nil, ttlDefault: Int?) throws -> Bool {
    let spec = try preParsed ?? parseWidgetSpec(item)
    if let existing = widgets[id], existing.presentation != spec.presentation {
      existing.orderOut(nil); existing.close(); widgets.removeValue(forKey: id)
    }
    if widgets[id] == nil && widgets.count >= 6,
       let oldest = widgets.keys.min(by: { (generations[$0] ?? 0) < (generations[$1] ?? 0) }) {
      erase(ids: [oldest])
    }
    let existing = widgets[id]
    let widget = existing ?? OverlayWidgetPanel(id: id, frame: spec.frame, title: spec.title, border: spec.border, presentation: spec.presentation) { erase(ids: [$0]) }
    let htmlChanged = widget.update(frame: spec.frame, title: spec.title, border: spec.border, html: spec.html)
    widgets[id] = widget; widget.orderFrontRegardless()
    let rawTtl = (item["ttl_ms"] as? NSNumber)?.intValue ?? ttlDefault
    let effectiveTtl: Int? = spec.presentation == "scene"
      ? min(300_000, max(1000, rawTtl ?? (spec.fullscreen ? 30_000 : 60_000)))
      : rawTtl
    if let current = generations[id] { scheduleTTL(id: id, ttlMs: effectiveTtl, generation: current) }
    return existing == nil || htmlChanged
  }

  private static func upsertSurfaceCard(_ id: String, _ item: [String: Any], border: CGColor, ttlDefault: Int?) throws {
    let surfaceId = try string(item, "surface_id")
    let nonce = try string(item, "nonce")
    let revision = (item["revision"] as? NSNumber)?.int64Value ?? 0
    let title = (item["title"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "Work Surface"
    let badge = (item["badge"] as? String) ?? ""
    let subtitle = (item["subtitle"] as? String) ?? ""
    let body = (item["body"] as? String) ?? ""
    let evidence = (item["evidence"] as? String) ?? ""
    let rawActions = (item["actions"] as? [[String: Any]]) ?? []
    let actions: [(id: String, label: String, style: String)] = rawActions.prefix(3).compactMap { a in
      guard let aid = a["id"] as? String, !aid.isEmpty, let label = a["label"] as? String, !label.isEmpty else { return nil }
      return (aid, label, (a["style"] as? String) ?? "secondary")
    }
    let w = max(280, min(460, (item["width"] as? NSNumber)?.doubleValue ?? 360))
    let baseH: Double = 118 + (subtitle.isEmpty ? 0 : 18) + (body.isEmpty ? 0 : 44) + (evidence.isEmpty ? 0 : 18) + (actions.isEmpty ? 0 : 40)
    let h = max(140, min(420, (item["height"] as? NSNumber)?.doubleValue ?? baseH))
    let mainVis = NSScreen.screens.first?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1280, height: 800)
    let defaultX = Double(mainVis.maxX - CGFloat(w) - 20)
    let defaultY = 56.0
    let x = (item["x"] as? NSNumber)?.doubleValue ?? defaultX
    let y = (item["y"] as? NSNumber)?.doubleValue ?? defaultY
    if surfaceCards[id] == nil && surfaceCards.count >= 4,
       let oldest = surfaceCards.keys.min(by: { (generations[$0] ?? 0) < (generations[$1] ?? 0) }) {
      erase(ids: [oldest])
    }
    let frame = flipQuartz(CGRect(x: x, y: y, width: w, height: h))
    let card = surfaceCards[id] ?? OverlaySurfacePanel(id: id, frame: frame, border: border) { erase(ids: [$0]) }
    card.configure(frame: frame, border: border, projectionId: id, surfaceId: surfaceId, revision: revision, nonce: nonce,
                   badge: badge, title: title, subtitle: subtitle, body: body, evidence: evidence, actions: actions)
    surfaceCards[id] = card
    card.orderFrontRegardless()
    if let current = generations[id] { scheduleTTL(id: id, ttlMs: (item["ttl_ms"] as? Int) ?? ttlDefault, generation: current) }
  }

  @discardableResult
  private static func renderOne(_ id: String, _ item: [String: Any], ttlDefault: Int?, defaultDelayMs: Int = 0) throws -> Bool {
    let shape = try string(item, "shape")
    if shape == "surface_card" {
      try upsertSurfaceCard(id, item, border: try parseColor(item["color"] as? String, fallback: 0x38bdf8, alpha: 0.72), ttlDefault: ttlDefault)
      return false
    }
    if shape == "html" || shape == "widget" {
      return try upsertWidget(id, item, ttlDefault: ttlDefault)
    }
    let style = (item["style"] as? String ?? "pen").lowercased()
    let isHighlighter = style == "highlighter", isSciFi = style == "scifi" || style == "holo", isChalk = style == "chalk"
    let color = try parseColor(item["color"] as? String, fallback: isSciFi ? 0x22d3ee : 0x38bdf8, alpha: isHighlighter ? 0.38 : 1)
    let lw = CGFloat((item["line_width"] as? NSNumber)?.doubleValue ?? (isHighlighter ? 14.0 : style == "marker" ? 5.0 : isChalk ? 3.2 : isSciFi ? 2.0 : 2.5))
    let dashed = item["dashed"] as? Bool == true, ttl = (item["ttl_ms"] as? NSNumber)?.intValue ?? ttlDefault
    let animMs = max(50, min(5000, (item["animate_ms"] as? NSNumber)?.intValue ?? (isSciFi || isChalk ? 550 : 200)))
    let delayMs = max(0, min(10_000, (item["delay_ms"] as? NSNumber)?.intValue ?? defaultDelayMs))
    let animSecs = Double(animMs) / 1000.0, delaySecs = Double(delayMs) / 1000.0
    let explicitTypewriter = item["typewriter"] as? Bool
    let typewriter = explicitTypewriter ?? isSciFi
    let hudTypewriter = explicitTypewriter ?? true
    let alignStr = (item["align"] as? String ?? "").lowercased()
    let align: NSTextAlignment = alignStr == "center" ? .center : alignStr == "right" ? .right : .left
    let hasPoints = shape == "ink" || shape == "sketch" || shape == "polyline"
    let x = hasPoints ? ((item["x"] as? NSNumber)?.doubleValue ?? 0) : (try finite(item, "x"))
    let y = hasPoints ? ((item["y"] as? NSNumber)?.doubleValue ?? 0) : (try finite(item, "y"))
    let currentGen = generations[id] ?? 0
    var created: [CALayer] = []
    for s in screens {
      let scale = s.panel.backingScaleFactor, a = s.point(x, y)
      let container = CALayer(); container.frame = s.marks.bounds; container.contentsScale = scale
      if delaySecs > 0 {
        let fade = CABasicAnimation(keyPath: "opacity"); fade.fromValue = 0; fade.toValue = 1; fade.duration = 0.16
        fade.beginTime = CACurrentMediaTime() + delaySecs; fade.fillMode = .backwards
        container.add(fade, forKey: "delayFade")
      }
      if shape == "label" {
        let str = (item["text"] as? String) ?? (item["label"] as? String) ?? (item["text"].map { "\($0)" } ?? "")
        guard !str.isEmpty else { try fail("label requires text") }
        let w = CGFloat((item["width"] as? NSNumber)?.doubleValue ?? 800)
        let fontSize = CGFloat((item["font_size"] as? NSNumber)?.doubleValue ?? 17)
        let isBold = item["bold"] as? Bool ?? true
        let (txt, sz) = styledText(str, subtitle: item["subtitle"] as? String, size: fontSize,
                                   color: color, align: align, bold: isBold, width: w, scale: scale,
                                   mono: isSciFi, glowColor: isSciFi ? color : nil)
        let boxW = align == .left ? min(w, sz.width + 16) : w
        let frame = CGRect(x: align == .center ? a.x - boxW / 2 : (align == .right ? a.x - boxW : a.x), y: a.y - sz.height, width: boxW, height: sz.height)
        if let fillHex = item["fill"] as? String {
          let fill = try parseColor(fillHex, alpha: CGFloat((item["fill_opacity"] as? NSNumber)?.doubleValue ?? 0.86))
          let bgRect = frame.insetBy(dx: -8, dy: -4.5)
          container.addSublayer(pillLayer(bgRect, radius: isSciFi ? 4 : 8, fill: fill, stroke: color.copy(alpha: isSciFi ? 0.65 : 0.45)!))
          if isSciFi { addCornerBrackets(to: container, rect: bgRect, color: color, scale: scale, delay: delaySecs, duration: 0.28) }
        } else if isSciFi {
          let bgRect = frame.insetBy(dx: -10, dy: -5)
          container.addSublayer(pillLayer(bgRect, radius: 4, fill: tint(0x020617, alpha: 0.72), stroke: color.copy(alpha: 0.35)!))
          addCornerBrackets(to: container, rect: bgRect, color: color, scale: scale, delay: delaySecs, duration: 0.28)
        }
        txt.frame = frame; container.addSublayer(txt)
        if typewriter {
          animateTypewriter(layer: txt, fullText: str, subtitle: item["subtitle"] as? String, size: fontSize,
                            color: color, align: align, bold: isBold, mono: isSciFi, id: id, gen: currentGen,
                            delayMs: delayMs, durationMs: max(220, animMs))
        } else if delaySecs == 0 {
          container.animate("opacity", 0, 1, 0.14)
        }
      } else if shape == "reticle" {
        let r = max(12, min(400, CGFloat((item["radius"] as? NSNumber)?.doubleValue ?? 42)))
        let inner = CGMutablePath(); inner.addEllipse(in: CGRect(x: a.x - r * 0.68, y: a.y - r * 0.68, width: r * 1.36, height: r * 1.36))
        let innerSh = stroke(inner, color, max(1.8, lw)); innerSh.frame = s.marks.bounds; innerSh.contentsScale = scale; innerSh.glow(color, radius: 9)
        animateStroke(innerSh, path: inner, in: container, color: color, scale: scale, duration: animSecs, delay: delaySecs, spark: true)
        container.addSublayer(innerSh)
        let outer = CGMutablePath(); outer.addEllipse(in: CGRect(x: -r, y: -r, width: r * 2, height: r * 2))
        let outerSh = stroke(outer, color.copy(alpha: 0.82)!, 1.6); outerSh.bounds = CGRect(x: -r, y: -r, width: r * 2, height: r * 2)
        outerSh.position = a; outerSh.contentsScale = scale; outerSh.lineDashPattern = [10, 6]; outerSh.glow(color, radius: 6)
        let spin = CABasicAnimation(keyPath: "transform.rotation.z"); spin.fromValue = 0; spin.toValue = Double.pi * 2; spin.duration = 9.0; spin.repeatCount = .infinity
        outerSh.add(spin, forKey: "reticleSpin"); container.addSublayer(outerSh)
        let cross = CGMutablePath(); let t0 = r * 0.75, t1 = r * 1.24
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
          cross.move(to: CGPoint(x: a.x + CGFloat(dx) * t0, y: a.y + CGFloat(dy) * t0))
          cross.addLine(to: CGPoint(x: a.x + CGFloat(dx) * t1, y: a.y + CGFloat(dy) * t1))
        }
        let crossSh = stroke(cross, color, 1.6); crossSh.frame = s.marks.bounds; crossSh.contentsScale = scale
        animateStroke(crossSh, path: cross, in: container, color: color, scale: scale, duration: 0.25, delay: delaySecs, spark: false)
        container.addSublayer(crossSh)
        if let rawText = (item["text"] as? String) ?? (item["label"] as? String), !rawText.isEmpty {
          let fontSize = CGFloat((item["font_size"] as? NSNumber)?.doubleValue ?? 13.5)
          let (txt, sz) = styledText(rawText, subtitle: item["subtitle"] as? String, size: fontSize, color: color, align: .left, bold: true, width: 280, scale: scale, mono: true, glowColor: color)
          let lwBox = sz.width + 10
          var lx = a.x + r + 14
          if lx + lwBox + 8 > s.marks.bounds.maxX { lx = max(10, a.x - r - 14 - lwBox) }
          let ly = max(10, min(s.marks.bounds.maxY - sz.height - 10, a.y - sz.height / 2))
          let frame = CGRect(x: lx, y: ly, width: lwBox, height: sz.height)
          let bg = frame.insetBy(dx: -6, dy: -3)
          container.addSublayer(pillLayer(bg, radius: 4, fill: tint(0x020617, alpha: 0.8), stroke: color.copy(alpha: 0.55)!))
          txt.frame = frame; container.addSublayer(txt)
          if hudTypewriter {
            animateTypewriter(layer: txt, fullText: rawText, subtitle: item["subtitle"] as? String, size: fontSize, color: color, align: .left, bold: true, mono: true, id: id, gen: currentGen, delayMs: delayMs + 140, durationMs: 360)
          }
        }
      } else if shape == "callout" {
        let end = try s.point(finite(item, "to_x"), finite(item, "to_y"))
        let str = (item["text"] as? String) ?? (item["label"] as? String) ?? ""
        let fontSize = CGFloat((item["font_size"] as? NSNumber)?.doubleValue ?? 15)
        let w = CGFloat((item["width"] as? NSNumber)?.doubleValue ?? 320)
        let dir: CGFloat = end.x >= a.x ? 1 : -1
        let cAlign: NSTextAlignment = dir < 0 ? .right : .left
        let (txt, sz) = styledText(str.isEmpty ? " " : str, subtitle: item["subtitle"] as? String, size: fontSize, color: color, align: cAlign, bold: true, width: w, scale: scale, mono: true, glowColor: color)
        let barW: CGFloat = str.isEmpty ? 0 : max(100, min(w, sz.width + 20))
        let elbow = CGPoint(x: a.x + (end.x - a.x) * 0.45, y: end.y)
        let barEnd = CGPoint(x: max(12, min(s.marks.bounds.maxX - 12, end.x + dir * barW)), y: end.y)
        let lp = CGMutablePath()
        lp.move(to: a); lp.addLine(to: elbow); lp.addLine(to: end)
        if barW > 0 { lp.addLine(to: barEnd) }
        let anchor = CAShapeLayer(); anchor.path = CGPath(ellipseIn: CGRect(x: a.x - 4, y: a.y - 4, width: 8, height: 8), transform: nil)
        anchor.fillColor = NSColor.white.cgColor; anchor.strokeColor = color; anchor.lineWidth = 2; anchor.glow(color, radius: 8); anchor.contentsScale = scale
        container.addSublayer(anchor)
        let sh = stroke(lp, color, max(1.8, lw)); sh.frame = s.marks.bounds; sh.contentsScale = scale; sh.glow(color, radius: 8)
        animateStroke(sh, path: lp, in: container, color: color, scale: scale, duration: animSecs, delay: delaySecs, spark: true)
        container.addSublayer(sh)
        if !str.isEmpty {
          let boxW = max(80, abs(barEnd.x - end.x))
          let tx = max(10, min(s.marks.bounds.maxX - boxW - 10, min(end.x, barEnd.x) + 4))
          let ty = max(10, min(s.marks.bounds.maxY - sz.height - 10, end.y + 6))
          let frame = CGRect(x: tx, y: ty, width: boxW - 8, height: sz.height)
          let bg = frame.insetBy(dx: -6, dy: -3)
          container.addSublayer(pillLayer(bg, radius: 4, fill: tint(0x020617, alpha: 0.76), stroke: color.copy(alpha: 0.35)!))
          txt.frame = frame; container.addSublayer(txt)
          if hudTypewriter {
            animateTypewriter(layer: txt, fullText: str, subtitle: item["subtitle"] as? String, size: fontSize, color: color, align: cAlign, bold: true, mono: true, id: id, gen: currentGen, delayMs: delayMs + Int(animMs / 2), durationMs: max(260, animMs))
          }
        }
      } else {
        let path = CGMutablePath()
        var sparkPath: CGPath?
        var boxRect: CGRect?, midpoint: CGPoint?
        switch shape {
        case "circle", "cursor_ring":
          let r = (item["radius"] as? NSNumber)?.doubleValue ?? 18
          let rect = CGRect(x: a.x - r, y: a.y - r, width: 2 * r, height: 2 * r)
          path.addEllipse(in: rect); boxRect = rect
        case "rect", "box", "card":
          let w = try finite(item, "width"), h = try finite(item, "height")
          let rect = CGRect(x: a.x, y: a.y - h, width: w, height: h)
          let cr = min(CGFloat((item["corner_radius"] as? NSNumber)?.doubleValue ?? (isSciFi ? 4 : (shape == "card" || item["text"] != nil || item["fill"] != nil) ? 10 : 4)), min(rect.width, rect.height) / 2)
          if cr > 0 { path.addRoundedRect(in: rect, cornerWidth: cr, cornerHeight: cr) } else { path.addRect(rect) }
          boxRect = rect
        case "arrow", "line":
          let end = try s.point(finite(item, "to_x"), finite(item, "to_y"))
          path.move(to: a); path.addLine(to: end)
          if shape == "arrow" { sparkPath = path.copy(); addArrowhead(path, from: a, to: end) }
          midpoint = CGPoint(x: (a.x + end.x) / 2, y: (a.y + end.y) / 2)
        case "arc":
          if item["to_x"] != nil && item["to_y"] != nil {
            let end = try s.point(finite(item, "to_x"), finite(item, "to_y"))
            let curve = CGFloat((item["curve"] as? NSNumber)?.doubleValue ?? 45)
            let dx = end.x - a.x, dy = end.y - a.y, len = max(1, hypot(dx, dy))
            let ctrl = CGPoint(x: (a.x + end.x) / 2 - dy / len * curve, y: (a.y + end.y) / 2 + dx / len * curve)
            path.move(to: a); path.addQuadCurve(to: end, control: ctrl)
            if item["arrow"] as? Bool ?? true { sparkPath = path.copy(); addArrowhead(path, from: ctrl, to: end) }
            midpoint = CGPoint(x: 0.25 * a.x + 0.5 * ctrl.x + 0.25 * end.x, y: 0.25 * a.y + 0.5 * ctrl.y + 0.25 * end.y)
          } else {
            let r = CGFloat((item["radius"] as? NSNumber)?.doubleValue ?? 40)
            let st = CGFloat((item["start_angle"] as? NSNumber)?.doubleValue ?? 0) * .pi / 180
            let en = CGFloat((item["end_angle"] as? NSNumber)?.doubleValue ?? 180) * .pi / 180
            path.addArc(center: a, radius: r, startAngle: st, endAngle: en, clockwise: false)
          }
        case "ink", "sketch", "polyline":
          let pts = try parsePoints(item["points"], on: s)
          let smooth = item["smooth"] as? Bool ?? (shape != "polyline")
          path.move(to: pts[0])
          if smooth && pts.count > 2 {
            for i in 1..<(pts.count - 1) { path.addQuadCurve(to: CGPoint(x: (pts[i].x + pts[i+1].x)/2, y: (pts[i].y + pts[i+1].y)/2), control: pts[i]) }
            path.addLine(to: pts.last!)
          } else {
            for pt in pts.dropFirst() { path.addLine(to: pt) }
          }
          if item["closed"] as? Bool == true { path.closeSubpath() }
          if item["arrow"] as? Bool == true { sparkPath = path.copy(); addArrowhead(path, from: pts[pts.count - 2], to: pts.last!) }
          midpoint = pts[pts.count / 2]
        default: try fail("unknown annotation shape")
        }
        let sh = stroke(path, color, lw); sh.frame = s.marks.bounds; sh.contentsScale = scale
        if isHighlighter { sh.shadowOpacity = 0.15 }
        if isSciFi { sh.glow(color, radius: 9) }
        if dashed { sh.lineDashPattern = [7, 5] }
        let fillOp = CGFloat((item["fill_opacity"] as? NSNumber)?.doubleValue ?? (isSciFi ? 0.72 : 0.86))
        if let fillHex = item["fill"] as? String { sh.fillColor = try parseColor(fillHex, alpha: fillOp) }
        else if shape == "card" || ((shape == "rect" || shape == "box") && item["text"] != nil) { sh.fillColor = tint(isSciFi ? 0x020617 : 0x0f172a, alpha: fillOp) }
        animateStroke(sh, path: path, in: container, color: color, scale: scale, duration: animSecs, delay: delaySecs, spark: isSciFi || isChalk, followPath: sparkPath)
        container.addSublayer(sh)
        if isSciFi, let rect = boxRect, shape == "rect" || shape == "box" || shape == "card" {
          addCornerBrackets(to: container, rect: rect, color: color, scale: scale, delay: delaySecs, duration: 0.3)
        }
        if let rect = boxRect, let rawText = item["text"] as? String, !rawText.isEmpty {
          let pad: CGFloat = 10, textColor = (item["text_color"] as? String).flatMap { try? parseColor($0) } ?? (isSciFi ? color : NSColor.white.cgColor)
          let fontSize = CGFloat((item["font_size"] as? NSNumber)?.doubleValue ?? 14)
          let isBold = item["bold"] as? Bool ?? true
          let (txt, sz) = styledText(rawText, subtitle: item["subtitle"] as? String, size: fontSize,
                                     color: textColor, align: alignStr.isEmpty ? .center : align, bold: isBold,
                                     width: max(20, rect.width - pad * 2), scale: scale, mono: isSciFi, glowColor: isSciFi ? color : nil)
          let h = min(rect.height - 6, sz.height)
          txt.frame = CGRect(x: rect.minX + pad, y: rect.midY - h / 2, width: max(20, rect.width - pad * 2), height: h)
          container.addSublayer(txt)
          if typewriter {
            animateTypewriter(layer: txt, fullText: rawText, subtitle: item["subtitle"] as? String, size: fontSize,
                              color: textColor, align: alignStr.isEmpty ? .center : align, bold: isBold, mono: isSciFi,
                              id: id, gen: currentGen, delayMs: delayMs + 120, durationMs: max(240, animMs))
          }
        }
        if let mid = midpoint, let rawLabel = (item["label"] as? String) ?? (item["text"] as? String), !rawLabel.isEmpty {
          let (txt, sz) = styledText(rawLabel, size: 11.5, color: isSciFi ? color : NSColor.white.cgColor, align: .center, bold: true, width: 180, scale: scale, mono: isSciFi, glowColor: isSciFi ? color : nil)
          let pill = CGRect(x: mid.x - sz.width / 2 - 6, y: mid.y - sz.height / 2 - 2, width: sz.width + 12, height: sz.height + 4)
          container.addSublayer(pillLayer(pill, radius: isSciFi ? 4 : 6, fill: tint(isSciFi ? 0x020617 : 0x0f172a, alpha: 0.92), stroke: color.copy(alpha: 0.6)!))
          txt.frame = CGRect(x: pill.minX + 6, y: pill.minY + 2, width: sz.width, height: sz.height)
          container.addSublayer(txt)
        }
      }
      s.marks.addSublayer(container); created.append(container)

    }
    keyedMarks[id] = created
    if let current = generations[id] { scheduleTTL(id: id, ttlMs: ttl.map { $0 + delayMs }, generation: current) }
    return false
  }

  private static func computeFootprint(id: String, original: CGRect, widgetFrame: CGRect?) -> CGRect {
    if let wf = widgetFrame { return flipQuartz(wf) }
    var footprint = CGRect.null
    for (screen, layer) in zip(screens, keyedMarks[id] ?? []) {
      let b = layerBounds(of: layer)
      if !b.isNull && !b.isInfinite {
        footprint = footprint.union(CGRect(x: screen.quartz.minX + b.minX, y: screen.quartz.maxY - b.maxY, width: max(b.width, 1), height: max(b.height, 1)).insetBy(dx: -4, dy: -4))
      }
    }
    return footprint.isNull ? original : footprint
  }

  static func updateAttachmentsIfNeeded() {
    guard !attachments.isEmpty else { return }
    if screenTopology != NSScreen.screens.map(\.frame) { prepare(); return }
    let now = ProcessInfo.processInfo.systemUptime
    let anyVisible = attachments.keys.contains { id in
      widgets[id].map(\.isVisible) ?? surfaceCards[id].map(\.isVisible) ?? (keyedMarks[id]?.first.map { !$0.isHidden } ?? false)
    }
    guard now - lastAttachmentRefresh >= (anyVisible ? 1.0 / 30.0 : 0.25) else { return }
    lastAttachmentRefresh = now
    let excluded = windowIDs, onScreenWindows = desktopWindows(onScreenOnly: true)
    var byID: [CGWindowID: (Int, DesktopWindow)] = [:]
    for (idx, w) in onScreenWindows.enumerated() { byID[CGWindowID(w.id)] = (idx, w) }
    var offScreenByID: [CGWindowID: DesktopWindow]?
    let screenRects = screens.map(\.quartz), selfPID = Int(getpid())
    var appCache: [Int: NSRunningApplication?] = [:], anyChanged = false
    CATransaction.begin(); CATransaction.setDisableActions(true)
    defer { CATransaction.commit(); if anyChanged && dismissPillEnabled { showDismissPill() } }
    for (id, var attachment) in attachments {
      guard generations[id] == attachment.generation else { attachments.removeValue(forKey: id); continue }
      var policyArgs: [String: Any] = ["allow_terminals": attachment.allowTerminals]
      if !attachment.allowedBundles.isEmpty { policyArgs["allowed_bundle_ids"] = attachment.allowedBundles }
      if !attachment.blockedUrls.isEmpty { policyArgs["blocked_urls"] = attachment.blockedUrls }
      let onScreenHit = byID[attachment.windowID]
      let target: DesktopWindow? = onScreenHit?.1 ?? {
        if offScreenByID == nil {
          offScreenByID = Dictionary(desktopWindows(onScreenOnly: false).map { (CGWindowID($0.id), $0) }, uniquingKeysWith: { a, _ in a })
        }
        return offScreenByID?[attachment.windowID]
      }()
      guard let target, target.pid == Int(attachment.pid),
            attachmentPolicyOK(wid: attachment.windowID, pid: target.pid, layer: target.layer, onScreen: target.onScreen,
                               alpha: target.alpha, frame: target.frame, title: target.title,
                               args: policyArgs, screens: screenRects, appCache: &appCache) else {
        attachment.vanishedTicks += 1; anyChanged = true
        if attachment.vanishedTicks >= 2 { erase(ids: [id]) } else {
          attachment.lastHidden = true; attachments[id] = attachment
          keyedMarks[id]?.forEach { $0.isHidden = true }; widgets[id]?.orderOut(nil); surfaceCards[id]?.orderOut(nil)
        }
        continue
      }
      let frame = target.frame, original = attachment.originalFrame
      let sx = frame.width / original.width, sy = frame.height / original.height
      func transform(_ rect: CGRect) -> CGRect {
        CGRect(x: frame.minX + (rect.minX - original.minX) * sx, y: frame.minY + (rect.minY - original.minY) * sy,
               width: rect.width * sx, height: rect.height * sy)
      }
      let footprint = transform(attachment.originalFootprint)
      let onScreen = onScreenHit != nil && target.onScreen && screens.contains { $0.quartz.intersects(frame) }
      let covered = onScreenHit.map { targetIndex, _ in
        onScreenWindows[..<targetIndex].contains { other in
          guard other.onScreen && other.alpha >= 0.5 && other.pid != selfPID && !excluded.contains(CGWindowID(other.id))
            && other.frame.width >= 48 && other.frame.height >= 32 && other.frame.intersects(footprint) else { return false }
          if other.layer == target.layer { return true }
          return other.layer > target.layer && isElevatedWindowEligible(other, screens: screenRects, overlays: excluded, selfPID: selfPID, appCache: &appCache)
        }
      } ?? false
      let hidden = !onScreen || covered
      let changed = attachment.lastFrame != frame || attachment.lastHidden != hidden
      attachment.vanishedTicks = 0; attachment.lastFrame = frame; attachment.lastHidden = hidden
      attachments[id] = attachment
      guard changed else { continue }
      anyChanged = true
      for (screen, layer) in zip(screens, keyedMarks[id] ?? []) {
        layer.anchorPoint = .zero; layer.position = .zero
        layer.setAffineTransform(CGAffineTransform(a: sx, b: 0, c: 0, d: sy,
          tx: frame.minX - sx * original.minX + (sx - 1) * screen.quartz.minX,
          ty: (1 - sy) * screen.quartz.maxY - frame.minY + sy * original.minY))
        layer.isHidden = hidden
      }
      if let widget = widgets[id], let wf = attachment.originalWidgetFrame {
        let nextFrame = flipQuartz(transform(flipQuartz(wf)))
        if widget.frame != nextFrame { widget.setFrame(nextFrame, display: true) }
        if hidden { widget.orderOut(nil) } else if !widget.isVisible { widget.orderFrontRegardless() }
      }
      if let card = surfaceCards[id], let wf = attachment.originalWidgetFrame {
        let nextFrame = flipQuartz(transform(flipQuartz(wf)))
        if card.frame != nextFrame { card.setFrame(nextFrame, display: true) }
        if hidden { card.orderOut(nil) } else if !card.isVisible { card.orderFrontRegardless() }
      }
    }
  }

  static func showClickReview(at point: CGPoint, action: String, duration: TimeInterval) {
    hideClickReview()
    let appPoint = CGPoint(x: point.x, y: CGDisplayBounds(CGMainDisplayID()).height - point.y)
    guard let screen = NSScreen.screens.first(where: { $0.frame.contains(appPoint) }) ?? NSScreen.main else { return }
    let visible = screen.visibleFrame
    let width = min(250, max(170, CGFloat(action.count) * 7 + 48)), height: CGFloat = 38
    var x = appPoint.x + 18, y = appPoint.y + 18
    if x + width > visible.maxX { x = appPoint.x - 18 - width }
    if y + height > visible.maxY { y = appPoint.y - 18 - height }
    x = max(visible.minX, min(x, visible.maxX - width)); y = max(visible.minY, min(y, visible.maxY - height))
    let pill = panel(NSRect(x: x, y: y, width: width, height: height), interactive: false)
    let glass = makeGlass(NSSize(width: width, height: height), radius: 19, border: NSColor(white: 1, alpha: 0.2).cgColor, borderWidth: 1)
    let label = NSTextField(labelWithString: action)
    label.font = .systemFont(ofSize: 12, weight: .semibold); label.textColor = .white
    label.lineBreakMode = .byTruncatingTail; label.frame = NSRect(x: 16, y: 10, width: width - 32, height: 18)
    glass.addSubview(label)
    let track = CALayer(); track.backgroundColor = NSColor(white: 1, alpha: 0.18).cgColor
    track.frame = CGRect(x: 16, y: 3, width: width - 32, height: 2); glass.layer?.addSublayer(track)
    let progress = CALayer(); progress.backgroundColor = tint(0x38bdf8); progress.frame = track.bounds
    track.addSublayer(progress); reviewProgress = progress; pill.contentView = glass; reviewPill = pill
    pill.orderFrontRegardless()
    if duration > 0 { updateClickReview(remainingFraction: 1) }
  }

  static func updateClickReview(remainingFraction: CGFloat) {
    guard let progress = reviewProgress, let track = progress.superlayer else { return }
    CATransaction.begin(); CATransaction.setDisableActions(true)
    progress.frame = CGRect(x: 0, y: 0, width: track.bounds.width * max(0, min(1, remainingFraction)), height: 2)
    CATransaction.commit()
  }

  static func hideClickReview() {
    reviewPill?.orderOut(nil); reviewPill?.close(); reviewPill = nil; reviewProgress = nil
  }

  private static func swapFinalText(in root: CALayer) -> [(CATextLayer, Any?)] {
    var saved: [(CATextLayer, Any?)] = []
    func walk(_ layer: CALayer) {
      if let txt = layer as? CATextLayer, let finalText = txt.value(forKey: "kagehaFinalText") {
        saved.append((txt, txt.string))
        txt.string = finalText
      }
      for sub in layer.sublayers ?? [] { walk(sub) }
    }
    walk(root)
    return saved
  }

  static func renderSnapshot(to path: String) -> (ok: Bool, complete: Bool) {
    let visibleWidgets = widgets.values.filter(\.isVisible)
    let targetScreen = screens.first { s in
      visibleWidgets.contains { $0.frame.intersects(s.panel.frame) }
    } ?? screens.first
    guard let s = targetScreen else { return (false, false) }
    let w = Int(s.marks.bounds.width), h = Int(s.marks.bounds.height)
    guard w > 0, h > 0, let rep = NSBitmapImageRep(
      bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4,
      hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
    ), let ctx = NSGraphicsContext(bitmapImageRep: rep) else { return (false, false) }

    // Capture all visible WebViews concurrently with one shared deadline.
    let onScreen = visibleWidgets.filter { $0.frame.intersects(s.panel.frame) }
    var snaps = [ObjectIdentifier: CGImage]()
    var pending = onScreen.count
    for widget in onScreen {
      let key = ObjectIdentifier(widget)
      widget.startSnapshot { img in
        if let img { snaps[key] = img }
        pending -= 1
      }
    }
    let deadline = Date().addingTimeInterval(0.45)
    while pending > 0 && Date() < deadline {
      RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.015))
    }
    let complete = pending == 0 && snaps.count == onScreen.count

    ctx.cgContext.setFillColor(tint(0x0b1120)); ctx.cgContext.fill(CGRect(x: 0, y: 0, width: w, height: h))
    // Composite .floating widgets/scenes first, then .screenSaver marks on top (matches live desktop z-order).
    for widget in onScreen {
      let rel = CGRect(x: widget.frame.minX - s.panel.frame.minX, y: widget.frame.minY - s.panel.frame.minY,
                       width: widget.frame.width, height: widget.frame.height)
      if widget.presentation != "scene" {
        let card = pillLayer(rel, radius: 14, fill: tint(0x0f172a, alpha: 0.94), stroke: widget.borderColor)
        card.lineWidth = 1.5; card.render(in: ctx.cgContext)
      }
      if let snap = snaps[ObjectIdentifier(widget)] {
        let target = widget.presentation == "scene" ? rel : CGRect(x: rel.minX, y: rel.minY, width: rel.width, height: max(1, rel.height - 32))
        ctx.cgContext.draw(snap, in: target)
      }
    }
    let savedText = swapFinalText(in: s.marks)
    s.marks.render(in: ctx.cgContext)
    for (txt, orig) in savedText { txt.string = orig }
    let wrote = rep.representation(using: .png, properties: [:]).flatMap { try? $0.write(to: URL(fileURLWithPath: path)) } != nil
    return (wrote, wrote && complete)
  }

  static func draw(_ args: [String: Any]) throws -> [String: Any] {
    if screens.isEmpty { prepare() }
    if args["snapshot_only"] as? Bool == true {
      let snap = args["snapshot_path"] as? String ?? ""
      let res = snap.isEmpty ? (ok: false, complete: false) : renderSnapshot(to: snap)
      return ["ok": res.ok, "snapshot_complete": res.complete, "snapshot_path": snap, "marks": screens.first?.marks.sublayers?.count ?? 0]
    }
    let items = (args["shapes"] as? [[String: Any]]).flatMap { $0.isEmpty ? nil : $0 }
      ?? (args["shape"] != nil ? [args] : [])
    // Fast-path for live voice HUD captions: zero snapshot overhead and no dismiss pill churn.
    if items.count == 1, (items[0]["shape"] as? String) == "live_caption",
       args["replace"] as? Bool != true, (args["erase_ids"] as? [String])?.isEmpty != false {
      showLiveCaption(items[0], ttlDefault: (args["ttl_ms"] as? NSNumber)?.intValue)
      return ["ok": true, "drawn": 1, "live_caption": true]
    }
    let allowedBundles = args["allowed_bundle_ids"] as? [String] ?? []
    let blockedUrls = args["blocked_urls"] as? [String] ?? []
    let allowTerminals = terminalsAllowed(args)
    var resolved: [(CGWindowID, pid_t, CGRect)?] = []
    var parsedWidgets: [Int: WidgetSpec] = [:]
    for (index, item) in items.enumerated() {
      let targetWindow: (CGWindowID, pid_t, CGRect)?
      if let raw = item["window_id"] ?? args["window_id"] {
        guard let number = raw as? NSNumber, number.doubleValue.rounded() == number.doubleValue,
              number.doubleValue >= 1, number.doubleValue <= Double(UInt32.max),
              let eligible = eligibleAttachmentWindow(number.uint32Value, args) else {
          try fail("attachment_target_unavailable: Requested window_id is unavailable or not permitted")
        }
        targetWindow = (number.uint32Value, eligible.pid, eligible.frame)
      } else {
        targetWindow = nil
      }
      resolved.append(targetWindow)
      let shape = (item["shape"] as? String) ?? ""
      if shape == "html" || shape == "widget" {
        var specItem = item
        if specItem["fit_window"] == nil, let fw = args["fit_window"] { specItem["fit_window"] = fw }
        parsedWidgets[index] = try parseWidgetSpec(specItem, attachedFrame: targetWindow?.2)
      }
    }
    if args["replace"] as? Bool == true { clear(keepLiveCaption: true) }
    if let eraseIds = args["erase_ids"] as? [String], !eraseIds.isEmpty { erase(ids: eraseIds) }
    let ttlDefault = (args["ttl_ms"] as? NSNumber)?.intValue
    let staggerMs = max(0, min(2000, (args["stagger_ms"] as? NSNumber)?.intValue ?? 0))
    var dirtyWidgets: [OverlayWidgetPanel] = []
    for (index, item) in items.enumerated() {
      generation &+= 1
      let id = (item["id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "__anon-\(UUID().uuidString)"
      let shape = (item["shape"] as? String) ?? ""
      let isWidgetUpdate = (shape == "html" || shape == "widget") && widgets[id] != nil
      if isWidgetUpdate {
        let spec = try parsedWidgets[index] ?? parseWidgetSpec(item)
        timers.removeValue(forKey: id)?.cancel(); attachments.removeValue(forKey: id)
        keyedMarks.removeValue(forKey: id)?.forEach { $0.removeFromSuperlayer() }
        generations[id] = generation
        if try upsertWidget(id, item, spec: spec, ttlDefault: ttlDefault), let w = widgets[id] {
          dirtyWidgets.append(w)
        }
      } else {
        erase(ids: [id]); generations[id] = generation
        do {
          if shape == "html" || shape == "widget" {
            if try upsertWidget(id, item, spec: parsedWidgets[index], ttlDefault: ttlDefault), let w = widgets[id] { dirtyWidgets.append(w) }
          } else if try renderOne(id, item, ttlDefault: ttlDefault, defaultDelayMs: index * staggerMs), let w = widgets[id] {
            dirtyWidgets.append(w)
          }
        } catch { erase(ids: [id]); throw error }
      }
      if let (windowID, pid, frame) = resolved[index] {
        let wf = widgets[id]?.frame ?? surfaceCards[id]?.frame
        let footprint = computeFootprint(id: id, original: frame, widgetFrame: wf)
        attachments[id] = Attachment(windowID: windowID, pid: pid, originalFrame: frame,
          generation: generation, originalWidgetFrame: wf, originalFootprint: footprint,
          allowedBundles: allowedBundles, blockedUrls: blockedUrls, allowTerminals: allowTerminals,
          lastFrame: nil, lastHidden: nil, vanishedTicks: 0)
        widgets[id]?.isMovableByWindowBackground = false
        surfaceCards[id]?.isMovableByWindowBackground = false
      } else {
        if let w = widgets[id] { w.isMovableByWindowBackground = (w.presentation != "scene") }
        surfaceCards[id]?.isMovableByWindowBackground = true
      }
    }
    let count = items.count
    if !attachments.isEmpty { lastAttachmentRefresh = 0; updateAttachmentsIfNeeded() }
    if args["dismiss_pill"] as? Bool == false {
      dismissPillEnabled = false; dismissPill?.orderOut(nil); dismissPill?.close(); dismissPill = nil
    } else if count > 0 {
      dismissPillEnabled = true; showDismissPill()
    }
    if !dirtyWidgets.isEmpty {
      let deadline = Date().addingTimeInterval(0.75)
      while Date() < deadline && dirtyWidgets.contains(where: { !$0.hasLoaded }) {
        RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
      }
      RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.03))
    }
    let hiddenCount = attachments.keys.filter { id in widgets[id].map { !$0.isVisible } ?? surfaceCards[id].map { !$0.isVisible } ?? (keyedMarks[id]?.first?.isHidden ?? false) }.count
    let hasVisibleMark = keyedMarks.values.contains { layers in
      zip(screens, layers).contains { s, l in
        !l.isHidden && (l.sublayers ?? []).contains { child in
          let raw = (child as? CAShapeLayer)?.path?.boundingBoxOfPath ?? child.bounds
          guard !raw.isNull && !raw.isInfinite else { return false }
          let box = child.convert(raw, to: s.marks)
          return !box.isNull && !box.isInfinite && !s.marks.bounds.intersection(box).isNull
        }
      }
    }
    let visibleOnDisplay = hasVisibleMark
      || widgets.values.contains { w in w.isVisible && screens.contains { $0.panel.frame.intersects(w.frame) } }
      || surfaceCards.values.contains { c in c.isVisible && screens.contains { $0.panel.frame.intersects(c.frame) } }
    var res: [String: Any] = [
      "ok": true, "drawn": count, "active_widgets": widgets.count, "active_surfaces": surfaceCards.count, "attached": attachments.count,
      "hidden": hiddenCount, "visible_on_display": visibleOnDisplay,
      "note": "Rendered directly on the physical display (excluded from computer observe/display screenshots by design). Use view_image on snapshot_path to inspect the rendered overlay.",
    ]
    let failedWidgets = widgets.compactMap { id, w in w.loadError.map { ["id": id, "error": $0] } }
    if !failedWidgets.isEmpty { res["widget_errors"] = failedWidgets }
    if !widgets.isEmpty {
      res["widget_frames"] = widgets.keys.sorted().compactMap { id -> [String: Any]? in
        guard let w = widgets[id] else { return nil }
        var entry: [String: Any] = ["id": id, "title": w.widgetTitle, "presentation": w.presentation, "visible": w.isVisible, "bounds": bounds(flipQuartz(w.frame))]
        if let wid = attachments[id]?.windowID { entry["attached_window_id"] = Int(wid) }
        return entry
      }
    }
    if let q = screens.first?.quartz { res["screen_bounds"] = bounds(q) }
    let snap = (args["snapshot_path"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? (NSTemporaryDirectory() + "kageha-overlay-preview.png")
    let snapRes = renderSnapshot(to: snap)
    if snapRes.ok { res["snapshot_path"] = snap; res["snapshot_complete"] = snapRes.complete }
    return res
  }
}

// The monitor socket runs off-main, even while AppKit is dispatching a batch.
enum HUDSignal {
  enum InputKind { case pointer, click, keyboard }
  private static let lock = NSLock()
  private static var stoppedAt: DispatchTime?, yieldedAt: DispatchTime?, lastHumanInputAt: DispatchTime?, working = false
  private static var lastKind: InputKind = .pointer

  static func reset() { lock.withLock { stoppedAt = nil; yieldedAt = nil; lastHumanInputAt = nil; working = false; lastKind = .pointer } }
  static func pause() -> UInt64 {
    let start = DispatchTime.now(), g = inputGeneration(true)
    lock.withLock { if stoppedAt == nil { stoppedAt = start } }; return g
  }
  static func yield(kind: InputKind = .click) -> UInt64 {
    let now = DispatchTime.now(), g = inputGeneration(true)
    lock.withLock { if yieldedAt == nil { yieldedAt = now }; lastHumanInputAt = now; lastKind = kind }; return g
  }
  static func touchHumanInput(kind: InputKind = .click) {
    let now = DispatchTime.now()
    lock.withLock {
      if yieldedAt != nil {
        lastHumanInputAt = now
        if kind == .keyboard || lastKind == .pointer { lastKind = kind }
      }
    }
  }
  static func resumeYield() { lock.withLock { yieldedAt = nil; lastHumanInputAt = nil; lastKind = .pointer } }
  static var isWorking: Bool { lock.withLock { working } }
  static var isYielding: Bool { lock.withLock { stoppedAt == nil && yieldedAt != nil } }
  enum State: String {
    case listening = "Listening    Ⅱ  Pause", working = "Working    Ⅱ  Pause", yielding = "Yielding    Ⅱ  Pause", paused = "Paused"
  }
  static var state: State { lock.withLock { stoppedAt != nil ? .paused : yieldedAt != nil ? .yielding : working ? .working : .listening } }
  static func poll(_ busy: Bool, _ stopped: UnsafeMutablePointer<Bool>, _ yielding: UnsafeMutablePointer<Bool>, _ quietMs: UnsafeMutablePointer<Double>) -> Double {
    let now = DispatchTime.now()
    return lock.withLock {
      working = busy
      stopped.pointee = stoppedAt != nil
      let isYield = stoppedAt == nil && yieldedAt != nil
      yielding.pointee = isYield
      let rawQuiet = (isYield ? lastHumanInputAt : nil).map { Double(now.uptimeNanoseconds &- $0.uptimeNanoseconds) / 1_000_000 } ?? 0
      // Differentiated quiet periods: pointer bump ~500ms, click ~1100ms, typing ~1400ms (relative to 800ms base).
      let scale = lastKind == .pointer ? 1.6 : (lastKind == .keyboard ? 0.57 : 0.73)
      quietMs.pointee = rawQuiet * scale
      guard let start = stoppedAt ?? yieldedAt else { return 0 }
      return Double(now.uptimeNanoseconds &- start.uptimeNanoseconds) / 1_000_000
    }
  }
}

private final class PauseButton: NSButton {
  let indicator = CALayer()
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func mouseDown(with event: NSEvent) { _ = HUDSignal.pause() }
}

private final class ClearButton: NSButton {
  let actionBlock: () -> Void
  init(frame: NSRect, onClick: @escaping () -> Void = { AnnotationOverlay.clear() }) {
    self.actionBlock = onClick
    super.init(frame: frame)
  }
  required init?(coder: NSCoder) { fatalError() }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func mouseDown(with event: NSEvent) { actionBlock() }
}

private final class OverlayWidgetPanel: NSPanel, WKNavigationDelegate {
  private static let strictCsp = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; media-src data: blob:; font-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'\">"
  let presentation: String
  private let glass: NSVisualEffectView?
  private let headerLabel: NSTextField?
  private let webView: WKWebView
  private var lastHTML: String?
  private var loadFinished = false
  private weak var activeNav: WKNavigation?
  private(set) var loadError: String?
  private var currentTitle: String
  var widgetTitle: String { currentTitle }
  var borderColor: CGColor { glass?.layer?.borderColor ?? tint(0x38bdf8, alpha: 0.65) }
  var hasLoaded: Bool { loadFinished && !webView.isLoading }

  init(id: String, frame: NSRect, title: String, border: CGColor, presentation: String = "widget", onClose: @escaping (String) -> Void) {
    let isScene = presentation == "scene"
    self.presentation = isScene ? "scene" : "widget"
    self.currentTitle = title
    let cfg = WKWebViewConfiguration()
    cfg.websiteDataStore = .nonPersistent()
    cfg.preferences.javaScriptCanOpenWindowsAutomatically = false
    self.webView = WKWebView(frame: .zero, configuration: cfg)
    if isScene {
      self.glass = nil
      self.headerLabel = nil
    } else {
      self.glass = makeGlass(frame.size, radius: 14, border: border, borderWidth: 1.5)
      self.headerLabel = NSTextField(labelWithString: title)
    }
    super.init(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    collectionBehavior = isScene ? [.fullScreenAuxiliary, .ignoresCycle] : [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
    level = .floating; hidesOnDeactivate = false
    ignoresMouseEvents = isScene
    isMovableByWindowBackground = !isScene
    isOpaque = false; hasShadow = !isScene; backgroundColor = .clear; sharingType = .none; animationBehavior = .none

    webView.navigationDelegate = self; webView.setValue(false, forKey: "drawsBackground")
    if isScene {
      let host = NSView(frame: NSRect(origin: .zero, size: frame.size))
      host.wantsLayer = true; host.layer?.backgroundColor = NSColor.clear.cgColor
      webView.frame = host.bounds; webView.autoresizingMask = [.width, .height]
      host.addSubview(webView); contentView = host
    } else if let glass, let headerLabel {
      let headerH: CGFloat = 32
      headerLabel.font = .systemFont(ofSize: 12.5, weight: .semibold); headerLabel.textColor = NSColor(white: 0.94, alpha: 1)
      headerLabel.frame = NSRect(x: 14, y: frame.height - headerH + 7, width: frame.width - 52, height: 18)
      headerLabel.autoresizingMask = [.width, .minYMargin]
      let close = ClearButton(frame: NSRect(x: frame.width - 30, y: frame.height - headerH + 4, width: 22, height: 22)) { onClose(id) }
      close.isBordered = false; close.title = "×"; close.font = .systemFont(ofSize: 15, weight: .bold)
      close.contentTintColor = NSColor(white: 0.82, alpha: 1); close.autoresizingMask = [.minXMargin, .minYMargin]
      webView.frame = NSRect(x: 0, y: 0, width: frame.width, height: frame.height - headerH)
      webView.autoresizingMask = [.width, .height]
      glass.addSubview(headerLabel); glass.addSubview(close); glass.addSubview(webView); contentView = glass
    }
  }

  private static func injectCspAndStyles(_ html: String, isScene: Bool) -> String {
    let baseCss = isScene
      ? "html,body{margin:0;padding:0;width:100%;height:100%;background:transparent!important;overflow:hidden;color:#e2e8f0;font-family:-apple-system,BlinkMacSystemFont,sans-serif;box-sizing:border-box}*,*:before,*:after{box-sizing:border-box}"
      : "html,body{margin:0;padding:12px;background:transparent;color:#e2e8f0;font-family:-apple-system,BlinkMacSystemFont,sans-serif;box-sizing:border-box}*,*:before,*:after{box-sizing:border-box}"
    let headInject = strictCsp + (isScene ? "<style>\(baseCss)</style>" : "")
    if let htmlTag = html.range(of: "<html(?:\\s[^>]*)?>", options: [.regularExpression, .caseInsensitive]) {
      var out = html
      if let headTag = out.range(of: "<head(?:\\s[^>]*)?>", options: [.regularExpression, .caseInsensitive]) {
        out.insert(contentsOf: headInject, at: headTag.upperBound)
      } else {
        out.insert(contentsOf: "<head><meta charset='utf-8'>\(headInject)</head>", at: htmlTag.upperBound)
      }
      return out
    }
    return "<!doctype html><html><head><meta charset='utf-8'>\(strictCsp)<style>\(baseCss)</style></head><body>\(html)</body></html>"
  }

  @discardableResult
  func update(frame: NSRect, title: String, border: CGColor, html: String) -> Bool {
    if self.frame != frame { setFrame(frame, display: true) }
    currentTitle = title
    headerLabel?.stringValue = title; glass?.layer?.borderColor = border
    guard lastHTML != html else { return false }
    lastHTML = html
    loadFinished = false
    loadError = nil
    activeNav = webView.loadHTMLString(Self.injectCspAndStyles(html, isScene: presentation == "scene"), baseURL: nil)
    return true
  }

  func startSnapshot(_ done: @escaping (CGImage?) -> Void) {
    let cfg = WKSnapshotConfiguration(); cfg.rect = webView.bounds
    webView.takeSnapshot(with: cfg) { img, _ in
      var out: CGImage?
      if let img { var r = NSRect(origin: .zero, size: img.size); out = img.cgImage(forProposedRect: &r, context: nil, hints: nil) }
      done(out)
    }
  }

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    guard activeNav == nil || navigation === activeNav else { return }
    loadFinished = true; loadError = nil
  }
  func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
    guard activeNav == nil || navigation === activeNav else { return }
    loadFinished = true; loadError = error.localizedDescription
  }
  func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
    guard activeNav == nil || navigation === activeNav else { return }
    loadFinished = true; loadError = error.localizedDescription
  }

  func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
    let scheme = navigationAction.request.url?.scheme?.lowercased() ?? ""
    decisionHandler((scheme.isEmpty || scheme == "about") ? .allow : .cancel)
  }
}

/// Click-through, capture-excluded bottom HUD subtitle bar for Live voice sessions.
private final class OverlayLiveCaptionPanel: NSPanel {
  private let glass = makeGlass(NSSize(width: 640, height: 64), radius: 14, border: tint(0x22d3ee, alpha: 0.45), borderWidth: 1.2)
  private let dot = CALayer(), badge = NSTextField(labelWithString: ""), caption = NSTextField(wrappingLabelWithString: "")
  private var lastKey = ""

  init() {
    super.init(contentRect: NSRect(x: 0, y: 0, width: 640, height: 64), styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
    level = .floating; hidesOnDeactivate = false; ignoresMouseEvents = true
    isOpaque = false; hasShadow = true; backgroundColor = .clear; sharingType = .none; animationBehavior = .none
    dot.cornerRadius = 3.5; glass.layer?.addSublayer(dot)
    badge.font = .monospacedSystemFont(ofSize: 10.5, weight: .semibold)
    caption.font = .systemFont(ofSize: 13.5, weight: .medium); caption.textColor = NSColor(white: 0.96, alpha: 1)
    caption.maximumNumberOfLines = 2; caption.lineBreakMode = .byTruncatingHead
    glass.addSubview(badge); glass.addSubview(caption); contentView = glass
  }

  func configure(visibleFrame vis: NSRect, role: String, state: String, text: String) {
    let trimmed = text.count > 220 ? "…" + String(text.suffix(219)) : text
    let key = "\(role)|\(state)|\(Int(vis.minX))|\(Int(vis.width))|\(trimmed)"
    guard key != lastKey else { return }
    lastKey = key
    let isUser = role == "user", hex = isUser ? 0x38bdf8 : (state == "working" ? 0x818cf8 : 0x22d3ee), accent = tint(hex, alpha: 0.92)
    badge.stringValue = isUser ? "YOU" : (state == "working" ? "KAGEHA · WORKING" : state == "listening" ? "KAGEHA · LISTENING" : "KAGEHA · LIVE")
    badge.textColor = NSColor(cgColor: accent) ?? .white; caption.stringValue = trimmed
    let maxW = min(680, max(320, vis.width - 120))
    let textH = min(40, max(20, ceil((trimmed as NSString).boundingRect(with: NSSize(width: maxW - 32, height: 42), options: [.usesLineFragmentOrigin, .usesFontLeading], attributes: [.font: caption.font!]).height)))
    let h = textH + 34, frame = NSRect(x: vis.midX - maxW / 2, y: vis.minY + 26, width: maxW, height: h)
    if self.frame != frame { setFrame(frame, display: true) }
    glass.frame = NSRect(origin: .zero, size: frame.size); glass.layer?.borderColor = tint(hex, alpha: 0.48)
    dot.backgroundColor = accent; dot.glow(accent, radius: 5); dot.frame = CGRect(x: 15, y: h - 18, width: 7, height: 7)
    badge.frame = NSRect(x: 27, y: h - 22, width: maxW - 42, height: 15); caption.frame = NSRect(x: 15, y: 10, width: maxW - 30, height: textH + 2)
  }
}

enum OverlayActionQueue {
  private static let lock = NSLock()
  private static var items: [[String: Any]] = []

  static func enqueue(_ action: [String: Any]) {
    lock.withLock {
      if items.count >= 64 { items.removeFirst() }
      items.append(action)
    }
  }

  static func drain() -> [[String: Any]] {
    lock.withLock {
      let out = items
      items.removeAll()
      return out
    }
  }

  static func clear() {
    lock.withLock { items.removeAll { ($0["kind"] as? String) != "desktop_point" } }
  }
}

/// Trusted native AppKit button that rejects synthetic agent clicks and only accepts real human mouse clicks.
private final class SurfaceActionButton: NSButton {
  private let onHumanClick: () -> Void
  init(frame: NSRect, title: String, style: String, onHumanClick: @escaping () -> Void) {
    self.onHumanClick = onHumanClick
    super.init(frame: frame)
    self.title = title
    self.isBordered = false
    self.wantsLayer = true
    self.font = .systemFont(ofSize: 12, weight: .semibold)
    self.contentTintColor = .white
    self.layer?.cornerRadius = 8
    self.layer?.masksToBounds = true
    if style == "primary" {
      self.layer?.backgroundColor = tint(0x2563eb, alpha: 0.92)
    } else if style == "danger" {
      self.layer?.backgroundColor = tint(0xdc2626, alpha: 0.85)
    } else {
      self.layer?.backgroundColor = NSColor(white: 1, alpha: 0.14).cgColor
      self.layer?.borderWidth = 1
      self.layer?.borderColor = NSColor(white: 1, alpha: 0.22).cgColor
    }
  }
  required init?(coder: NSCoder) { fatalError() }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func mouseDown(with event: NSEvent) {
    guard isEnabled, event.type == .leftMouseDown else { return }
    // Security invariant: synthetic agent events can never trigger a Work Surface approval.
    if let cg = event.cgEvent,
       cg.getIntegerValueField(.eventSourceUserData) == syntheticNonce
       || cg.getIntegerValueField(.eventSourceUnixProcessID) == Int64(getpid()) {
      return
    }
    isEnabled = false
    alphaValue = 0.55
    onHumanClick()
  }
}

/// Pure native AppKit Work Surface card — no WKWebView / untrusted HTML for consequential actions.
private final class OverlaySurfacePanel: NSPanel {
  private let glass: NSVisualEffectView
  private let badgeLabel = NSTextField(labelWithString: "")
  private let titleLabel = NSTextField(labelWithString: "")
  private let subtitleLabel = NSTextField(labelWithString: "")
  private let bodyLabel = NSTextField(wrappingLabelWithString: "")
  private let evidenceLabel = NSTextField(labelWithString: "")
  private let statusLabel = NSTextField(labelWithString: "")
  private let closeButton: ClearButton
  private var actionButtons: [SurfaceActionButton] = []

  init(id: String, frame: NSRect, border: CGColor, onClose: @escaping (String) -> Void) {
    self.glass = makeGlass(frame.size, radius: 14, border: border, borderWidth: 1.5)
    self.closeButton = ClearButton(frame: NSRect(x: frame.width - 30, y: frame.height - 28, width: 22, height: 22)) { onClose(id) }
    super.init(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
    level = .floating; hidesOnDeactivate = false; isMovableByWindowBackground = true
    isOpaque = false; hasShadow = true; backgroundColor = .clear; sharingType = .none; animationBehavior = .none

    closeButton.isBordered = false; closeButton.title = "×"; closeButton.font = .systemFont(ofSize: 15, weight: .bold)
    closeButton.contentTintColor = NSColor(white: 0.82, alpha: 1); closeButton.autoresizingMask = [.minXMargin, .minYMargin]

    badgeLabel.font = .systemFont(ofSize: 10.5, weight: .semibold)
    badgeLabel.textColor = NSColor(srgbRed: 0.45, green: 0.82, blue: 1, alpha: 1)
    titleLabel.font = .systemFont(ofSize: 13.5, weight: .semibold); titleLabel.textColor = .white
    titleLabel.lineBreakMode = .byTruncatingTail
    subtitleLabel.font = .systemFont(ofSize: 11.5, weight: .regular); subtitleLabel.textColor = NSColor(white: 0.78, alpha: 1)
    subtitleLabel.lineBreakMode = .byTruncatingTail
    bodyLabel.font = .systemFont(ofSize: 12, weight: .regular); bodyLabel.textColor = NSColor(white: 0.9, alpha: 0.96)
    bodyLabel.maximumNumberOfLines = 3
    evidenceLabel.font = .monospacedSystemFont(ofSize: 10.5, weight: .regular); evidenceLabel.textColor = NSColor(white: 0.65, alpha: 1)
    evidenceLabel.lineBreakMode = .byTruncatingTail
    statusLabel.font = .systemFont(ofSize: 11, weight: .medium); statusLabel.textColor = NSColor(srgbRed: 0.45, green: 0.82, blue: 1, alpha: 1)

    for v in [badgeLabel, titleLabel, subtitleLabel, bodyLabel, evidenceLabel, statusLabel, closeButton] as [NSView] {
      glass.addSubview(v)
    }
    contentView = glass
  }

  func configure(frame: NSRect, border: CGColor, projectionId: String, surfaceId: String, revision: Int64, nonce: String,
                 badge: String, title: String, subtitle: String, body: String, evidence: String,
                 actions: [(id: String, label: String, style: String)]) {
    if self.frame != frame { setFrame(frame, display: true) }
    glass.frame = NSRect(origin: .zero, size: frame.size)
    glass.layer?.borderColor = border
    let pad: CGFloat = 14, innerW = frame.width - pad * 2
    var cursorY = frame.height - 14
    closeButton.frame = NSRect(x: frame.width - 30, y: frame.height - 30, width: 22, height: 22)

    badgeLabel.stringValue = badge.isEmpty ? "KAGEHA SURFACE" : badge.uppercased()
    cursorY -= 16
    badgeLabel.frame = NSRect(x: pad, y: cursorY, width: innerW - 24, height: 15)

    titleLabel.stringValue = title
    cursorY -= 20
    titleLabel.frame = NSRect(x: pad, y: cursorY, width: innerW - 18, height: 19)

    if !subtitle.isEmpty {
      subtitleLabel.isHidden = false
      subtitleLabel.stringValue = subtitle
      cursorY -= 18
      subtitleLabel.frame = NSRect(x: pad, y: cursorY, width: innerW, height: 16)
    } else {
      subtitleLabel.isHidden = true
    }

    if !body.isEmpty {
      bodyLabel.isHidden = false
      bodyLabel.stringValue = body
      cursorY -= 46
      bodyLabel.frame = NSRect(x: pad, y: cursorY, width: innerW, height: 42)
    } else {
      bodyLabel.isHidden = true
    }

    if !evidence.isEmpty {
      evidenceLabel.isHidden = false
      evidenceLabel.stringValue = evidence
      cursorY -= 18
      evidenceLabel.frame = NSRect(x: pad, y: cursorY, width: innerW, height: 15)
    } else {
      evidenceLabel.isHidden = true
    }

    statusLabel.stringValue = ""
    statusLabel.frame = NSRect(x: pad, y: 12, width: innerW, height: 16)

    for b in actionButtons { b.removeFromSuperview() }
    actionButtons.removeAll()
    if !actions.isEmpty {
      let gap: CGFloat = 8
      let btnH: CGFloat = 30
      let btnW = max(72, (innerW - gap * CGFloat(actions.count - 1)) / CGFloat(actions.count))
      for (idx, act) in actions.enumerated() {
        let bx = pad + CGFloat(idx) * (btnW + gap)
        let btn = SurfaceActionButton(frame: NSRect(x: bx, y: 14, width: btnW, height: btnH), title: act.label, style: act.style) { [weak self] in
          self?.actionButtons.forEach { $0.isEnabled = false; $0.alphaValue = 0.55 }
          self?.statusLabel.stringValue = "Applying \(act.label)…"
          OverlayActionQueue.enqueue([
            "projection_id": projectionId,
            "surface_id": surfaceId,
            "revision": revision,
            "action_id": act.id,
            "nonce": nonce,
          ])
        }
        glass.addSubview(btn)
        actionButtons.append(btn)
      }
      statusLabel.frame = NSRect(x: pad, y: 48, width: innerW, height: 15)
    }
  }
}

/// One-shot interactive transparent capture lens for OS-wide Spatial Point & Draw-Back.
private final class SpatialCapturePanel: NSPanel {
  override var canBecomeKey: Bool { true }
  init(screenFrame: NSRect, quartz: CGRect, requestId: String, snapshotPath: String) {
    super.init(contentRect: screenFrame, styleMask: [.borderless], backing: .buffered, defer: false)
    collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
    level = .screenSaver; hidesOnDeactivate = false; ignoresMouseEvents = false
    isOpaque = false; hasShadow = false; backgroundColor = NSColor(srgbRed: 0.01, green: 0.03, blue: 0.09, alpha: 0.14)
    sharingType = .none; animationBehavior = .none; acceptsMouseMovedEvents = true
    contentView = SpatialCaptureView(frame: NSRect(origin: .zero, size: screenFrame.size), quartz: quartz, requestId: requestId, snapshotPath: snapshotPath)
  }
}

private final class SpatialCaptureView: NSView {
  private let quartz: CGRect, requestId, snapshotPath: String
  private var hovered: AnnotationOverlay.CapWin?, dragPoints: [CGPoint] = [], dragBox: CGRect = .null, dragging = false
  private static let cyan = NSColor(srgbRed: 0.13, green: 0.83, blue: 0.93, alpha: 0.9), pillBg = NSColor(srgbRed: 0.03, green: 0.09, blue: 0.18, alpha: 0.92)
  private static let tagAttrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 11.5, weight: .semibold), .foregroundColor: NSColor.white]
  private static let hintAttrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 12, weight: .medium), .foregroundColor: NSColor(srgbRed: 0.88, green: 0.95, blue: 1, alpha: 1)]

  init(frame: NSRect, quartz: CGRect, requestId: String, snapshotPath: String) {
    self.quartz = quartz; self.requestId = requestId; self.snapshotPath = snapshotPath; super.init(frame: frame)
    addTrackingArea(NSTrackingArea(rect: bounds, options: [.activeAlways, .mouseMoved, .inVisibleRect], owner: self, userInfo: nil))
  }
  required init?(coder: NSCoder) { fatalError() }
  override var acceptsFirstResponder: Bool { true }
  private func toQuartz(_ p: CGPoint) -> CGPoint { CGPoint(x: quartz.minX + p.x, y: quartz.maxY - p.y) }
  private func fromQuartz(_ r: CGRect) -> CGRect { CGRect(x: r.minX - quartz.minX, y: quartz.maxY - r.maxY, width: r.width, height: r.height) }
  private func drawPill(_ text: String, rect: CGRect, radius: CGFloat, attrs: [NSAttributedString.Key: Any], border: Bool = false, dx: CGFloat = 9, dy: CGFloat = 4) {
    let p = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)
    Self.pillBg.setFill(); p.fill()
    if border { Self.cyan.withAlphaComponent(0.55).setStroke(); p.lineWidth = 1; p.stroke() }
    (text as NSString).draw(at: CGPoint(x: rect.minX + dx, y: rect.minY + dy), withAttributes: attrs)
  }

  override func keyDown(with event: NSEvent) { if event.keyCode == 53 { AnnotationOverlay.cancelCapture(reqId: requestId, emit: true) } }
  override func rightMouseDown(with event: NSEvent) { AnnotationOverlay.cancelCapture(reqId: requestId, emit: true) }
  override func mouseMoved(with event: NSEvent) {
    let hit = AnnotationOverlay.windowAt(quartzPoint: toQuartz(convert(event.locationInWindow, from: nil)))
    if hit?.id == hovered?.id && hit?.rect == hovered?.rect { return }
    let dirty = [hovered, hit].compactMap { $0.map { fromQuartz($0.rect).insetBy(dx: -8, dy: -36) } }.reduce(CGRect.null) { $0.union($1) }
    hovered = hit; if !dirty.isNull { setNeedsDisplay(dirty) }
  }
  override func mouseDown(with event: NSEvent) {
    let p = convert(event.locationInWindow, from: nil)
    dragging = true; dragPoints = [p]; dragBox = CGRect(origin: p, size: .zero)
    hovered = AnnotationOverlay.windowAt(quartzPoint: toQuartz(p)); needsDisplay = true
  }
  override func mouseDragged(with event: NSEvent) {
    guard dragging else { return }
    let p = convert(event.locationInWindow, from: nil)
    if let last = dragPoints.last, hypot(p.x - last.x, p.y - last.y) < 3 { return }
    let prev = dragBox; if dragPoints.count < 256 { dragPoints.append(p) } else { dragPoints[255] = p }
    dragBox = dragBox.union(CGRect(origin: p, size: .zero)); setNeedsDisplay(prev.union(dragBox).insetBy(dx: -14, dy: -14))
  }
  override func mouseUp(with event: NSEvent) {
    guard dragging else { return }; dragging = false
    let end = convert(event.locationInWindow, from: nil)
    if dragPoints.count < 256 { dragPoints.append(end) } else { dragPoints[255] = end }
    dragBox = dragBox.union(CGRect(origin: end, size: .zero))
    let win = AnnotationOverlay.windowAt(quartzPoint: toQuartz(CGPoint(x: dragBox.midX, y: dragBox.midY)), force: true) ?? hovered
    var normStroke: [[Double]] = []; var targetQ = win?.rect ?? quartz
    if dragBox.width >= 16 && dragBox.height >= 16 {
      let padded = dragBox.insetBy(dx: -18, dy: -18).intersection(bounds)
      targetQ = CGRect(x: quartz.minX + padded.minX, y: quartz.maxY - padded.maxY, width: padded.width, height: padded.height)
      normStroke = dragPoints.map { [Double(($0.x - padded.minX) / max(1, padded.width)), Double((padded.maxY - $0.y) / max(1, padded.height))] }
    }
    AnnotationOverlay.finishCapture(requestId: requestId, snapshotPath: snapshotPath, quartzRect: targetQ, windowId: win?.id ?? 0, app: win?.app ?? "Desktop", title: win?.title ?? "", strokeNorm: normStroke)
  }

  override func draw(_ dirtyRect: NSRect) {
    super.draw(dirtyRect)
    if let h = hovered, !dragging {
      let r = fromQuartz(h.rect), p = NSBezierPath(roundedRect: r, xRadius: 10, yRadius: 10)
      Self.cyan.withAlphaComponent(0.12).setFill(); p.fill(); Self.cyan.setStroke(); p.lineWidth = 2; p.stroke()
      let tag = h.title.isEmpty ? h.app : "\(h.app) · \(h.title.prefix(40))", sz = (tag as NSString).size(withAttributes: Self.tagAttrs)
      drawPill(tag, rect: CGRect(x: max(12, min(r.minX, bounds.maxX - sz.width - 28)), y: min(bounds.maxY - 30, r.maxY + 6), width: sz.width + 18, height: 22), radius: 11, attrs: Self.tagAttrs)
    }
    if dragging && dragPoints.count >= 2 {
      let rp = NSBezierPath(roundedRect: dragBox, xRadius: 8, yRadius: 8)
      Self.cyan.withAlphaComponent(0.12).setFill(); rp.fill(); Self.cyan.withAlphaComponent(0.55).setStroke(); rp.lineWidth = 1.5; rp.setLineDash([6, 4], count: 2, phase: 0); rp.stroke()
      let sp = NSBezierPath(); sp.move(to: dragPoints[0]); dragPoints.dropFirst().forEach { sp.line(to: $0) }
      NSColor(srgbRed: 0.22, green: 0.91, blue: 0.98, alpha: 0.95).setStroke(); sp.lineWidth = 2.5; sp.lineCapStyle = .round; sp.lineJoinStyle = .round; sp.stroke()
    }
    let hint = "Click a window or drag to lasso · Esc to cancel", hSz = (hint as NSString).size(withAttributes: Self.hintAttrs)
    drawPill(hint, rect: CGRect(x: (bounds.width - hSz.width - 28) / 2, y: bounds.height - 56, width: hSz.width + 28, height: 28), radius: 14, attrs: Self.hintAttrs, border: true, dx: 14, dy: 6)
  }
}

@_cdecl("kageha_hud_state")
public func hudState(_ working: Bool, _ stopped: UnsafeMutablePointer<Bool>, _ yielding: UnsafeMutablePointer<Bool>, _ quietMs: UnsafeMutablePointer<Double>) -> Double {
  HUDSignal.poll(working, stopped, yielding, quietMs)
}

@_cdecl("kageha_overlay_tick")
public func overlayTick() {
  autoreleasepool {
    // Always pump the main runloop briefly so NSWorkspace.runningApplications & activation notices stay fresh.
    CFRunLoopRunInMode(.defaultMode, 0, true)
    guard !AnnotationOverlay.screens.isEmpty else { return }
    // The helper has its own RPC loop instead of NSApplication.run().
    while let event = NSApp.nextEvent(matching: .any, until: .distantPast, inMode: .default, dequeue: true) {
      NSApp.sendEvent(event)
    }
    AnnotationOverlay.updateAttachmentsIfNeeded()
    AnnotationOverlay.updateHUD()
    NSApp.updateWindows()
  }
}
