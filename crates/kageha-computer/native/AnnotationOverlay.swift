import AppKit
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
  private static weak var button: PauseButton?
  static var windowIDs: Set<CGWindowID> {
    let extra: [NSPanel] = [hud, dismissPill, reviewPill].compactMap { $0 } + Array(widgets.values) + Array(surfaceCards.values)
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

  static func clear() {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    for s in screens {
      s.cursor.removeAllAnimations()
      s.marks.sublayers = nil
    }
    timers.values.forEach { $0.cancel() }
    timers.removeAll()
    keyedMarks.removeAll()
    attachments.removeAll(); generations.removeAll()
    for w in widgets.values { w.orderOut(nil); w.close() }
    widgets.removeAll()
    for c in surfaceCards.values { c.orderOut(nil); c.close() }
    surfaceCards.removeAll()
    OverlayActionQueue.clear()
    dismissPill?.orderOut(nil); dismissPill?.close(); dismissPill = nil; dismissPillEnabled = false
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

  private static func overlayContentBounds() -> NSRect? {
    guard let s = screens.first else { return nil }
    var union = CGRect.null
    for layers in keyedMarks.values {
      guard let layer = layers.first, !layer.isHidden else { continue }
      for child in layer.sublayers ?? [] {
        let raw = (child as? CAShapeLayer)?.path?.boundingBoxOfPath ?? child.frame
        if !raw.isNull && !raw.isInfinite {
          union = union.union(raw.applying(layer.affineTransform()))
        }
      }
    }
    guard !union.isNull, union.width >= 20, union.height >= 20 else { return nil }
    return NSRect(x: s.panel.frame.minX + union.minX, y: s.panel.frame.minY + union.minY,
                  width: union.width, height: union.height)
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
                                 align: NSTextAlignment, bold: Bool, width: CGFloat, scale: CGFloat) -> (CATextLayer, CGSize) {
    let para = NSMutableParagraphStyle()
    para.alignment = align; para.lineBreakMode = .byWordWrapping; para.lineSpacing = 2
    let attr = NSMutableAttributedString(string: text, attributes: [
      .font: NSFont.systemFont(ofSize: size, weight: bold ? .semibold : .regular),
      .foregroundColor: NSColor(cgColor: color) ?? NSColor.white, .paragraphStyle: para,
    ])
    if let sub = subtitle, !sub.isEmpty {
      attr.append(NSAttributedString(string: "\n" + sub, attributes: [
        .font: NSFont.systemFont(ofSize: max(10, size - 2.5), weight: .regular),
        .foregroundColor: NSColor(white: 0.84, alpha: 0.92), .paragraphStyle: para,
      ]))
    }
    let measured = attr.boundingRect(with: NSSize(width: max(20, width), height: 1000), options: [.usesLineFragmentOrigin, .usesFontLeading]).size
    let layer = CATextLayer()
    layer.string = attr; layer.isWrapped = true; layer.truncationMode = .end; layer.contentsScale = scale
    layer.alignmentMode = align == .center ? .center : align == .right ? .right : .left
    layer.glow(NSColor.black.cgColor, radius: 2); layer.shadowOffset = CGSize(width: 0, height: -1)
    return (layer, CGSize(width: ceil(measured.width), height: ceil(measured.height) + 4))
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

  private static func upsertWidget(_ id: String, _ item: [String: Any], html: String, x: Double, y: Double, border: CGColor, ttlDefault: Int?) -> Bool {
    let w = max(180, min(1400, (item["width"] as? NSNumber)?.doubleValue ?? 460))
    let h = max(120, min(920, (item["height"] as? NSNumber)?.doubleValue ?? 340))
    let title = (item["title"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "Kageha Live Widget"
    if widgets[id] == nil && widgets.count >= 6,
       let oldest = widgets.keys.min(by: { (generations[$0] ?? 0) < (generations[$1] ?? 0) }) {
      erase(ids: [oldest])
    }
    let frame = flipQuartz(CGRect(x: x, y: y, width: w, height: h))
    let existing = widgets[id]
    let widget = existing ?? OverlayWidgetPanel(id: id, frame: frame, title: title, border: border) { erase(ids: [$0]) }
    let htmlChanged = widget.update(frame: frame, title: title, border: border, html: html)
    widgets[id] = widget; widget.orderFrontRegardless()
    if let current = generations[id] { scheduleTTL(id: id, ttlMs: (item["ttl_ms"] as? Int) ?? ttlDefault, generation: current) }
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
  private static func renderOne(_ id: String, _ item: [String: Any], ttlDefault: Int?) throws -> Bool {
    let shape = try string(item, "shape")
    if shape == "surface_card" {
      try upsertSurfaceCard(id, item, border: try parseColor(item["color"] as? String, fallback: 0x38bdf8, alpha: 0.72), ttlDefault: ttlDefault)
      return false
    }
    if shape == "html" || shape == "widget" {
      let html = try string(item, "html")
      guard html.utf8.count <= 262_144 else { try fail("html widget exceeds 256 KB") }
      return upsertWidget(id, item, html: html, x: try finite(item, "x"), y: try finite(item, "y"),
                          border: try parseColor(item["color"] as? String, fallback: 0x38bdf8, alpha: 0.65), ttlDefault: ttlDefault)
    }
    let style = (item["style"] as? String ?? "pen").lowercased(), isHighlighter = style == "highlighter"
    let color = try parseColor(item["color"] as? String, fallback: 0x38bdf8, alpha: isHighlighter ? 0.38 : 1)
    let lw = CGFloat((item["line_width"] as? NSNumber)?.doubleValue ?? (isHighlighter ? 14.0 : style == "marker" ? 5.0 : 2.5))
    let dashed = item["dashed"] as? Bool == true, ttl = (item["ttl_ms"] as? Int) ?? ttlDefault
    let alignStr = (item["align"] as? String ?? "").lowercased()
    let align: NSTextAlignment = alignStr == "center" ? .center : alignStr == "right" ? .right : .left
    let hasPoints = shape == "ink" || shape == "sketch" || shape == "polyline"
    let x = hasPoints ? ((item["x"] as? NSNumber)?.doubleValue ?? 0) : (try finite(item, "x"))
    let y = hasPoints ? ((item["y"] as? NSNumber)?.doubleValue ?? 0) : (try finite(item, "y"))
    var created: [CALayer] = []
    for s in screens {
      let scale = s.panel.backingScaleFactor, a = s.point(x, y)
      let container = CALayer(); container.frame = s.marks.bounds; container.contentsScale = scale
      if shape == "label" {
        let str = (item["text"] as? String) ?? (item["label"] as? String) ?? (item["text"].map { "\($0)" } ?? "")
        guard !str.isEmpty else { try fail("label requires text") }
        let w = CGFloat((item["width"] as? NSNumber)?.doubleValue ?? 800)
        let (txt, sz) = styledText(str, subtitle: item["subtitle"] as? String, size: CGFloat((item["font_size"] as? NSNumber)?.doubleValue ?? 17),
                                   color: color, align: align, bold: item["bold"] as? Bool ?? true, width: w, scale: scale)
        let boxW = align == .left ? min(w, sz.width + 16) : w
        let frame = CGRect(x: align == .center ? a.x - boxW / 2 : (align == .right ? a.x - boxW : a.x), y: a.y - sz.height, width: boxW, height: sz.height)
        if let fillHex = item["fill"] as? String {
          let fill = try parseColor(fillHex, alpha: CGFloat((item["fill_opacity"] as? NSNumber)?.doubleValue ?? 0.86))
          container.addSublayer(pillLayer(frame.insetBy(dx: -6, dy: -3.6), radius: 8, fill: fill, stroke: color.copy(alpha: 0.45)!))
        }
        txt.frame = frame; container.addSublayer(txt); container.animate("opacity", 0, 1, 0.14)
      } else {
        let path = CGMutablePath()
        var boxRect: CGRect?, midpoint: CGPoint?
        switch shape {
        case "circle", "cursor_ring":
          let r = (item["radius"] as? NSNumber)?.doubleValue ?? 18
          let rect = CGRect(x: a.x - r, y: a.y - r, width: 2 * r, height: 2 * r)
          path.addEllipse(in: rect); boxRect = rect
        case "rect", "box", "card":
          let w = try finite(item, "width"), h = try finite(item, "height")
          let rect = CGRect(x: a.x, y: a.y - h, width: w, height: h)
          let cr = min(CGFloat((item["corner_radius"] as? NSNumber)?.doubleValue ?? ((shape == "card" || item["text"] != nil || item["fill"] != nil) ? 10 : 4)), min(rect.width, rect.height) / 2)
          if cr > 0 { path.addRoundedRect(in: rect, cornerWidth: cr, cornerHeight: cr) } else { path.addRect(rect) }
          boxRect = rect
        case "arrow", "line":
          let end = try s.point(finite(item, "to_x"), finite(item, "to_y"))
          path.move(to: a); path.addLine(to: end)
          if shape == "arrow" { addArrowhead(path, from: a, to: end) }
          midpoint = CGPoint(x: (a.x + end.x) / 2, y: (a.y + end.y) / 2)
        case "arc":
          if item["to_x"] != nil && item["to_y"] != nil {
            let end = try s.point(finite(item, "to_x"), finite(item, "to_y"))
            let curve = CGFloat((item["curve"] as? NSNumber)?.doubleValue ?? 45)
            let dx = end.x - a.x, dy = end.y - a.y, len = max(1, hypot(dx, dy))
            let ctrl = CGPoint(x: (a.x + end.x) / 2 - dy / len * curve, y: (a.y + end.y) / 2 + dx / len * curve)
            path.move(to: a); path.addQuadCurve(to: end, control: ctrl)
            if item["arrow"] as? Bool ?? true { addArrowhead(path, from: ctrl, to: end) }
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
          if item["arrow"] as? Bool == true { addArrowhead(path, from: pts[pts.count - 2], to: pts.last!) }
          midpoint = pts[pts.count / 2]
        default: try fail("unknown annotation shape")
        }
        let sh = stroke(path, color, lw); sh.frame = s.marks.bounds; sh.contentsScale = scale
        if isHighlighter { sh.shadowOpacity = 0.15 }
        if dashed { sh.lineDashPattern = [7, 5] }
        let fillOp = CGFloat((item["fill_opacity"] as? NSNumber)?.doubleValue ?? 0.86)
        if let fillHex = item["fill"] as? String { sh.fillColor = try parseColor(fillHex, alpha: fillOp) }
        else if shape == "card" || ((shape == "rect" || shape == "box") && item["text"] != nil) { sh.fillColor = tint(0x0f172a, alpha: fillOp) }
        sh.animate("strokeEnd", 0, 1, 0.2); container.addSublayer(sh)
        if let rect = boxRect, let rawText = item["text"] as? String, !rawText.isEmpty {
          let pad: CGFloat = 10, textColor = (item["text_color"] as? String).flatMap { try? parseColor($0) } ?? NSColor.white.cgColor
          let (txt, sz) = styledText(rawText, subtitle: item["subtitle"] as? String, size: CGFloat((item["font_size"] as? NSNumber)?.doubleValue ?? 14),
                                     color: textColor, align: alignStr.isEmpty ? .center : align, bold: item["bold"] as? Bool ?? true,
                                     width: max(20, rect.width - pad * 2), scale: scale)
          let h = min(rect.height - 6, sz.height)
          txt.frame = CGRect(x: rect.minX + pad, y: rect.midY - h / 2, width: max(20, rect.width - pad * 2), height: h)
          container.addSublayer(txt)
        }
        if let mid = midpoint, let rawLabel = (item["label"] as? String) ?? (item["text"] as? String), !rawLabel.isEmpty {
          let (txt, sz) = styledText(rawLabel, size: 11.5, color: NSColor.white.cgColor, align: .center, bold: true, width: 180, scale: scale)
          let pill = CGRect(x: mid.x - sz.width / 2 - 6, y: mid.y - sz.height / 2 - 2, width: sz.width + 12, height: sz.height + 4)
          container.addSublayer(pillLayer(pill, radius: 6, fill: tint(0x0f172a, alpha: 0.92), stroke: color.copy(alpha: 0.6)!))
          txt.frame = CGRect(x: pill.minX + 6, y: pill.minY + 2, width: sz.width, height: sz.height)
          container.addSublayer(txt)
        }
      }
      s.marks.addSublayer(container); created.append(container)

    }
    keyedMarks[id] = created
    if let current = generations[id] { scheduleTTL(id: id, ttlMs: ttl, generation: current) }
    return false
  }

  private static func computeFootprint(id: String, original: CGRect, widgetFrame: CGRect?) -> CGRect {
    if let wf = widgetFrame { return flipQuartz(wf) }
    var footprint = CGRect.null
    for (screen, layer) in zip(screens, keyedMarks[id] ?? []) {
      for child in layer.sublayers ?? [] {
        let box = (child as? CAShapeLayer)?.path?.boundingBoxOfPath ?? child.frame
        if !box.isNull && !box.isInfinite {
          footprint = footprint.union(CGRect(x: screen.quartz.minX + box.minX, y: screen.quartz.maxY - box.maxY,
                                             width: max(box.width, 1), height: max(box.height, 1)).insetBy(dx: -4, dy: -4))
        }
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

  static func renderSnapshot(to path: String) -> Bool {
    guard let s = screens.first else { return false }
    let w = Int(s.marks.bounds.width), h = Int(s.marks.bounds.height)
    guard w > 0, h > 0, let rep = NSBitmapImageRep(
      bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4,
      hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
    ), let ctx = NSGraphicsContext(bitmapImageRep: rep) else { return false }
    ctx.cgContext.setFillColor(tint(0x0b1120)); ctx.cgContext.fill(CGRect(x: 0, y: 0, width: w, height: h))
    s.marks.render(in: ctx.cgContext)
    for widget in widgets.values where widget.isVisible {
      let rel = CGRect(x: widget.frame.minX - s.panel.frame.minX, y: widget.frame.minY - s.panel.frame.minY,
                       width: widget.frame.width, height: widget.frame.height)
      let card = pillLayer(rel, radius: 14, fill: tint(0x0f172a, alpha: 0.94), stroke: widget.borderColor)
      card.lineWidth = 1.5; card.render(in: ctx.cgContext)
      if let view = widget.contentView, let sub = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
        view.cacheDisplay(in: view.bounds, to: sub)
        if let cg = sub.cgImage { ctx.cgContext.draw(cg, in: rel) }
      }
    }
    return rep.representation(using: .png, properties: [:]).flatMap { try? $0.write(to: URL(fileURLWithPath: path)) } != nil
  }

  static func draw(_ args: [String: Any]) throws -> [String: Any] {
    if screens.isEmpty { prepare() }
    if args["snapshot_only"] as? Bool == true {
      let snap = args["snapshot_path"] as? String ?? ""
      return ["ok": !snap.isEmpty && renderSnapshot(to: snap), "snapshot_path": snap, "marks": screens.first?.marks.sublayers?.count ?? 0]
    }
    let items = (args["shapes"] as? [[String: Any]]).flatMap { $0.isEmpty ? nil : $0 }
      ?? (args["shape"] != nil ? [args] : [])
    let allowedBundles = args["allowed_bundle_ids"] as? [String] ?? []
    let blockedUrls = args["blocked_urls"] as? [String] ?? []
    let allowTerminals = terminalsAllowed(args)
    var resolved: [(CGWindowID, pid_t, CGRect)?] = []
    for item in items {
      guard let raw = item["window_id"] ?? args["window_id"] else { resolved.append(nil); continue }
      guard let number = raw as? NSNumber, number.doubleValue.rounded() == number.doubleValue,
            number.doubleValue >= 1, number.doubleValue <= Double(UInt32.max),
            let eligible = eligibleAttachmentWindow(number.uint32Value, args) else {
        try fail("attachment_target_unavailable: Requested window_id is unavailable or not permitted")
      }
      resolved.append((number.uint32Value, eligible.pid, eligible.frame))
    }
    if args["replace"] as? Bool == true { clear() }
    if let eraseIds = args["erase_ids"] as? [String], !eraseIds.isEmpty { erase(ids: eraseIds) }
    let ttlDefault = args["ttl_ms"] as? Int
    var dirtyWidgets: [OverlayWidgetPanel] = []
    for (index, item) in items.enumerated() {
      generation &+= 1
      let id = (item["id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "__anon-\(UUID().uuidString)"
      let shape = (item["shape"] as? String) ?? ""
      let isWidgetUpdate = (shape == "html" || shape == "widget") && widgets[id] != nil
      if isWidgetUpdate {
        let html = try string(item, "html")
        guard html.utf8.count <= 262_144 else { try fail("html widget exceeds 256 KB") }
        let x = try finite(item, "x"), y = try finite(item, "y")
        let border = try parseColor(item["color"] as? String, fallback: 0x38bdf8, alpha: 0.65)
        timers.removeValue(forKey: id)?.cancel(); attachments.removeValue(forKey: id)
        keyedMarks.removeValue(forKey: id)?.forEach { $0.removeFromSuperlayer() }
        generations[id] = generation
        if upsertWidget(id, item, html: html, x: x, y: y, border: border, ttlDefault: ttlDefault), let w = widgets[id] {
          dirtyWidgets.append(w)
        }
      } else {
        erase(ids: [id]); generations[id] = generation
        do {
          if try renderOne(id, item, ttlDefault: ttlDefault), let w = widgets[id] { dirtyWidgets.append(w) }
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
        widgets[id]?.isMovableByWindowBackground = true
        surfaceCards[id]?.isMovableByWindowBackground = true
      }
    }
    let count = items.count
    if !attachments.isEmpty { lastAttachmentRefresh = 0; updateAttachmentsIfNeeded() }
    if count > 0, args["dismiss_pill"] as? Bool != false { dismissPillEnabled = true; showDismissPill() }
    if !dirtyWidgets.isEmpty {
      let deadline = Date().addingTimeInterval(0.9)
      while Date() < deadline && dirtyWidgets.contains(where: { !$0.hasLoaded }) {
        RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.02))
      }
      RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.08))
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
    if !widgets.isEmpty {
      res["widget_frames"] = widgets.keys.sorted().compactMap { id -> [String: Any]? in
        guard let w = widgets[id] else { return nil }
        return ["id": id, "title": w.widgetTitle, "visible": w.isVisible, "bounds": bounds(flipQuartz(w.frame))]
      }
    }
    if let q = screens.first?.quartz { res["screen_bounds"] = bounds(q) }
    let snap = (args["snapshot_path"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? (NSTemporaryDirectory() + "kageha-overlay-preview.png")
    if renderSnapshot(to: snap) { res["snapshot_path"] = snap }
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
  private let glass: NSVisualEffectView
  private let headerLabel: NSTextField
  private let webView: WKWebView
  private var lastHTML: String?
  private var loadFinished = false
  var widgetTitle: String { headerLabel.stringValue }
  var borderColor: CGColor { glass.layer?.borderColor ?? tint(0x38bdf8, alpha: 0.65) }
  var hasLoaded: Bool { loadFinished && !webView.isLoading }

  init(id: String, frame: NSRect, title: String, border: CGColor, onClose: @escaping (String) -> Void) {
    self.glass = makeGlass(frame.size, radius: 14, border: border, borderWidth: 1.5)
    self.headerLabel = NSTextField(labelWithString: title)
    let cfg = WKWebViewConfiguration(); cfg.preferences.javaScriptCanOpenWindowsAutomatically = false
    self.webView = WKWebView(frame: .zero, configuration: cfg)
    super.init(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
    level = .floating; hidesOnDeactivate = false; isMovableByWindowBackground = true
    isOpaque = false; hasShadow = true; backgroundColor = .clear; sharingType = .none; animationBehavior = .none

    let headerH: CGFloat = 32
    headerLabel.font = .systemFont(ofSize: 12.5, weight: .semibold); headerLabel.textColor = NSColor(white: 0.94, alpha: 1)
    headerLabel.frame = NSRect(x: 14, y: frame.height - headerH + 7, width: frame.width - 52, height: 18)
    headerLabel.autoresizingMask = [.width, .minYMargin]
    let close = ClearButton(frame: NSRect(x: frame.width - 30, y: frame.height - headerH + 4, width: 22, height: 22)) { onClose(id) }
    close.isBordered = false; close.title = "×"; close.font = .systemFont(ofSize: 15, weight: .bold)
    close.contentTintColor = NSColor(white: 0.82, alpha: 1); close.autoresizingMask = [.minXMargin, .minYMargin]

    webView.navigationDelegate = self; webView.setValue(false, forKey: "drawsBackground")
    webView.frame = NSRect(x: 0, y: 0, width: frame.width, height: frame.height - headerH)
    webView.autoresizingMask = [.width, .height]
    glass.addSubview(headerLabel); glass.addSubview(close); glass.addSubview(webView); contentView = glass
  }

  @discardableResult
  func update(frame: NSRect, title: String, border: CGColor, html: String) -> Bool {
    if self.frame != frame { setFrame(frame, display: true) }
    headerLabel.stringValue = title; glass.layer?.borderColor = border
    guard lastHTML != html else { return false }
    lastHTML = html
    loadFinished = false
    let wrapped = html.lowercased().contains("<html") ? html :
      "<!doctype html><html><head><meta charset='utf-8'><style>html,body{margin:0;padding:12px;background:transparent;color:#e2e8f0;font-family:-apple-system,BlinkMacSystemFont,sans-serif;box-sizing:border-box}*,*:before,*:after{box-sizing:border-box}</style></head><body>\(html)</body></html>"
    webView.loadHTMLString(wrapped, baseURL: nil)
    return true
  }

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) { loadFinished = true }
  func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) { loadFinished = true }
  func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) { loadFinished = true }

  func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
    let scheme = navigationAction.request.url?.scheme?.lowercased() ?? ""
    decisionHandler((scheme.isEmpty || scheme == "about") ? .allow : .cancel)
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
    lock.withLock { items.removeAll() }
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
