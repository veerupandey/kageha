import AppKit
import AVFoundation
import Carbon
import Darwin

private var hotKeyAction: (() -> Void)?
private func hotKeyTrampoline(_: EventHandlerCallRef?, _: EventRef?, _: UnsafeMutableRawPointer?) -> OSStatus {
    DispatchQueue.main.async { hotKeyAction?() }; return noErr
}

final class GlobalHotKey {
    private var ref: EventHotKeyRef?, handler: EventHandlerRef?
    let status: OSStatus
    var registered: Bool { status == noErr && ref != nil }
    init(keyCode: UInt32 = 49, modifiers: UInt32 = UInt32(optionKey), onPress: @escaping () -> Void) {
        hotKeyAction = onPress
        var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let hStatus = InstallEventHandler(GetApplicationEventTarget(), hotKeyTrampoline, 1, &spec, nil, &handler)
        if hStatus != noErr {
            status = hStatus; hotKeyAction = nil; return
        }
        let rStatus = RegisterEventHotKey(keyCode, modifiers, EventHotKeyID(signature: 0x4B47_4841, id: 1), GetApplicationEventTarget(), 0, &ref)
        status = rStatus
        if rStatus != noErr {
            if let handler { RemoveEventHandler(handler); self.handler = nil }
            hotKeyAction = nil
        }
    }
    deinit {
        if let ref { UnregisterEventHotKey(ref) }
        if let handler { RemoveEventHandler(handler) }
        hotKeyAction = nil
    }
}

final class NativeLiveClient: NSObject {
    var onState: ((String) -> Void)?, onCaption: ((String) -> Void)?, onError: ((String) -> Void)?
    var onLevel: ((CGFloat, Bool) -> Void)?
    private var socket: URLSessionWebSocketTask?, session: URLSession?, converter: AVAudioConverter?
    private let engine = AVAudioEngine(), player = AVAudioPlayerNode()
    private let pcmFmt = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 24_000, channels: 1, interleaved: true)!
    private let playFmt = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 24_000, channels: 1, interleaved: false)!
    private var active = false, muted = false, phase = "off", vadStreak = 0
    private var connectionID: UInt64 = 0
    private let stateLock = NSLock()
    private var lastMicLevelTime: TimeInterval = 0, lastPlayLevelTime: TimeInterval = 0
    var isActive: Bool { stateLock.withLock { active } }
    func setMuted(_ v: Bool) { stateLock.withLock { muted = v }; if v { resetLevel(playback: false) } }
    private func resetLevel(playback: Bool? = nil) {
        DispatchQueue.main.async {
            if playback == nil || playback == false { self.onLevel?(0, false) }
            if playback == nil || playback == true { self.onLevel?(0, true) }
        }
    }
    private func emitLevel(_ energy: Double, playback: Bool) {
        let now = ProcessInfo.processInfo.systemUptime
        let allow = stateLock.withLock { () -> Bool in
            let last = playback ? lastPlayLevelTime : lastMicLevelTime
            guard now - last >= 1.0 / 30 else { return false }
            if playback { lastPlayLevelTime = now } else { lastMicLevelTime = now }
            return true
        }
        guard allow else { return }
        let level = CGFloat(min(1, sqrt(energy) * 5))
        DispatchQueue.main.async { [weak self] in
            guard let self, self.stateLock.withLock({ self.active && (playback || !self.muted) }) else { return }
            self.onLevel?(level, playback)
        }
    }

    func start(server: URL, token: String, sessionID: String, provider: String? = nil) {
        stop()
        guard var c = URLComponents(url: server, resolvingAgainstBaseURL: false) else { return }
        c.scheme = server.scheme == "https" ? "wss" : "ws"; c.path = "/api/live/ws"
        var items = [("session_id", sessionID), ("scope", "main"), ("resume", "0")].map(URLQueryItem.init)
        if let provider = provider?.trimmingCharacters(in: .whitespacesAndNewlines), !provider.isEmpty {
            items.append(URLQueryItem(name: "provider", value: provider))
        }
        c.queryItems = items
        guard let url = c.url else { return }
        var req = URLRequest(url: url); req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        let s = URLSession(configuration: .ephemeral), t = s.webSocketTask(with: req)
        let connID = stateLock.withLock { () -> UInt64 in
            session = s; socket = t; connectionID &+= 1; active = true; phase = "connecting"; vadStreak = 0
            return connectionID
        }
        DispatchQueue.main.async { self.onState?("connecting") }
        do { try startAudio() } catch {
            stop(); DispatchQueue.main.async { self.onError?("Mic unavailable: \(error.localizedDescription)") }; return
        }
        t.resume(); receiveLoop(connID)
    }

    func sendJSON(_ obj: [String: Any]) {
        guard let sock = stateLock.withLock({ active ? socket : nil }),
              let data = try? JSONSerialization.data(withJSONObject: obj),
              let text = String(data: data, encoding: .utf8) else { return }
        sock.send(.string(text)) { _ in }
    }

    func stop() {
        let (oldSocket, oldSession) = stateLock.withLock { () -> (URLSessionWebSocketTask?, URLSession?) in
            let pair = (socket, session)
            connectionID &+= 1; active = false; phase = "off"; vadStreak = 0; socket = nil; session = nil; converter = nil
            return pair
        }
        resetLevel()
        oldSocket?.cancel(with: .normalClosure, reason: nil)
        oldSession?.invalidateAndCancel()
        engine.inputNode.removeTap(onBus: 0); player.stop(); engine.stop()
        DispatchQueue.main.async { self.onState?("off") }
    }

    private func startAudio() throws {
        if !engine.attachedNodes.contains(player) { engine.attach(player); engine.connect(player, to: engine.mainMixerNode, format: playFmt) }
        let hw = engine.inputNode.outputFormat(forBus: 0)
        guard hw.sampleRate > 0, hw.channelCount > 0 else { throw NSError(domain: "KagehaLive", code: 1) }
        let conv = AVAudioConverter(from: hw, to: pcmFmt)
        stateLock.withLock { converter = conv }
        engine.inputNode.removeTap(onBus: 0)
        engine.inputNode.installTap(onBus: 0, bufferSize: 1024, format: hw) { [weak self] buf, _ in self?.onMic(buf) }
        engine.prepare(); try engine.start(); player.play()
    }

    private func onMic(_ buf: AVAudioPCMBuffer) {
        guard let (conv, sock, curPhase) = stateLock.withLock({ () -> (AVAudioConverter, URLSessionWebSocketTask, String)? in
            guard active, !muted, ["listening", "working", "yielding"].contains(phase), let c = converter, let s = socket else { return nil }
            return (c, s, phase)
        }) else { return }
        let cap = AVAudioFrameCount(max(1, Int(Double(buf.frameLength) * pcmFmt.sampleRate / buf.format.sampleRate) + 16))
        guard let out = AVAudioPCMBuffer(pcmFormat: pcmFmt, frameCapacity: cap) else { return }
        var used = false, err: NSError?
        conv.convert(to: out, error: &err) { _, st in
            if used { st.pointee = .noDataNow; return nil }; used = true; st.pointee = .haveData; return buf
        }
        guard err == nil, out.frameLength > 0, let samples = out.int16ChannelData?[0] else { return }
        let n = Int(out.frameLength)
        var e = 0.0; for i in 0..<n { let s = Double(samples[i]) / 32768.0; e += s * s }; e /= Double(n)
        emitLevel(e, playback: false)
        if curPhase == "working" {
            let barge = stateLock.withLock { () -> Bool in
                guard active, phase == "working" else { return false }
                vadStreak = e > 0.0025 ? vadStreak + 1 : 0
                if e > 0.04 || vadStreak >= 3 { vadStreak = 0; return true }
                return false
            }
            if barge {
                DispatchQueue.main.async { [weak self] in guard let self, self.isActive else { return }; self.flush() }
                sendJSON(["barge": true])
            }
        }
        sock.send(.data(Data(bytes: samples, count: n * 2))) { _ in }
    }

    private func flush() { player.stop(); if engine.isRunning { player.play() } }

    private func playPCM(_ b64: String) {
        guard isActive, let raw = Data(base64Encoded: b64), raw.count >= 2 else { return }
        let n = raw.count / 2
        guard let buf = AVAudioPCMBuffer(pcmFormat: playFmt, frameCapacity: AVAudioFrameCount(n)),
              let dst = buf.floatChannelData?[0] else { return }
        buf.frameLength = AVAudioFrameCount(n)
        var energy = 0.0
        raw.withUnsafeBytes { p in
            let s = p.bindMemory(to: Int16.self)
            for i in 0..<n { dst[i] = Float(Int16(littleEndian: s[i])) / 32768; energy += Double(dst[i] * dst[i]) }
        }
        emitLevel(energy / Double(n), playback: true)
        player.scheduleBuffer(buf, completionHandler: nil)
        if !player.isPlaying && engine.isRunning { player.play() }
    }

    private func receiveLoop(_ connID: UInt64) {
        let currentSocket = stateLock.withLock { (active && connectionID == connID) ? socket : nil }
        currentSocket?.receive { [weak self] res in
            guard let self else { return }
            DispatchQueue.main.async {
                guard self.stateLock.withLock({ self.active && self.connectionID == connID }) else { return }
                switch res {
                case .failure(let e):
                    self.onError?(e.localizedDescription); self.stop()
                case .success(let msg):
                    if case .string(let s) = msg, let ev = try? JSONSerialization.jsonObject(with: Data(s.utf8)) as? [String: Any] {
                        if ev["flush"] as? Bool == true { self.flush() }
                        if let st = ev["state"] as? String {
                            self.stateLock.withLock { self.phase = st }; self.onState?(st)
                            if st == "paused" { self.stop(); return }
                        }
                        if let err = ev["error"] as? String, !err.isEmpty { self.onError?(err) }
                        if let t = ev["transcript"] as? String, !t.isEmpty {
                            let who = (ev["role"] as? String) == "user" ? "You" : "Kageha"
                            self.onCaption?("\(who) · \(t)")
                        }
                        if let a = ev["audio"] as? String, !a.isEmpty { self.playPCM(a) }
                    }
                    self.receiveLoop(connID)
                }
            }
        }
    }
}

private final class FloatingPillPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

final class QuickBarController: NSObject, NSTextFieldDelegate, NSWindowDelegate {
    private let panel = FloatingPillPanel(contentRect: NSRect(x: 0, y: 0, width: 560, height: 68),
                                          styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    private let dot = NSView(frame: NSRect(x: 6, y: 28, width: 30, height: 30))
    private let core = CALayer(), halo = CALayer()
    private var level: CGFloat = 0, micLevel: CGFloat = 0, playLevel: CGFloat = 0
    private var levelTimer: Timer?, lastTick: TimeInterval = 0, lastMicSample: TimeInterval = 0, lastPlaySample: TimeInterval = 0
    private var state = "off", showing = false
    private let input = NSTextField(frame: NSRect(x: 34, y: 30, width: 384, height: 26))
    private let liveBtn = NSButton(title: "Live", target: nil, action: nil)
    private let muteBtn = NSButton(title: "Mute", target: nil, action: nil)
    private let caption = NSTextField(labelWithString: "")
    private let live = NativeLiveClient()
    private let getServer: () -> (URL, String)?
    private var activeSessionID: String?, hotkeyNotice: String?, pendingRequest: (text: String, sessionID: String, clientReqID: String)?
    private var isMuted = false, sendingPrompt = false, liveStarting = false, liveStartToken: UInt64 = 0
    func setHotkeyNotice(_ msg: String?) { hotkeyNotice = msg; if let msg, caption.stringValue.isEmpty { caption.stringValue = msg } }

    init(serverProvider: @escaping () -> (URL, String)?) {
        self.getServer = serverProvider
        super.init()
        panel.level = .floating; panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.isOpaque = false; panel.backgroundColor = .clear; panel.hasShadow = true
        panel.hidesOnDeactivate = false; panel.isMovableByWindowBackground = true; panel.animationBehavior = .none; panel.delegate = self
        let surface: NSView = {
            #if compiler(>=6.2)
            if #available(macOS 26.0, *) {
                let glass = NSGlassEffectView(frame: panel.frame)
                glass.cornerRadius = 26; return glass
            }
            #endif
            let glass = NSVisualEffectView(frame: panel.frame)
            glass.material = .hudWindow; glass.blendingMode = .behindWindow; glass.state = .active
            glass.wantsLayer = true; glass.layer?.cornerRadius = 26; glass.layer?.cornerCurve = .continuous; glass.layer?.masksToBounds = true
            return glass
        }()
        surface.autoresizingMask = [.width, .height]; surface.wantsLayer = true
        dot.wantsLayer = true
        halo.frame = dot.bounds; halo.cornerRadius = 15
        core.frame = NSRect(x: 9, y: 9, width: 12, height: 12); core.cornerRadius = 6
        dot.layer?.addSublayer(halo); dot.layer?.addSublayer(core)
        input.placeholderString = "Ask Kageha…  (Enter to send · Esc to hide)"
        input.isBordered = false; input.drawsBackground = false; input.focusRingType = .none
        input.font = .systemFont(ofSize: 14); input.textColor = .labelColor; input.delegate = self
        for (btn, rect, act) in [(liveBtn, NSRect(x: 426, y: 29, width: 62, height: 26), #selector(toggleLive)),
                                 (muteBtn, NSRect(x: 492, y: 29, width: 56, height: 26), #selector(toggleMute))] {
            btn.frame = rect; btn.bezelStyle = .rounded; btn.target = self; btn.action = act; btn.autoresizingMask = [.minXMargin]
        }
        muteBtn.isHidden = true
        caption.frame = NSRect(x: 34, y: 8, width: 510, height: 16); caption.font = .systemFont(ofSize: 11)
        caption.textColor = .secondaryLabelColor; caption.lineBreakMode = .byTruncatingHead
        [dot, input, liveBtn, muteBtn, caption].forEach(surface.addSubview)
        panel.contentView = surface
        input.autoresizingMask = [.width]; caption.autoresizingMask = [.width]
        live.onLevel = { [weak self] value, playback in self?.setLevel(value, playback: playback) }
        applyState("off")
        live.onState = { [weak self] st in self?.applyState(st) }
        live.onCaption = { [weak self] t in self?.caption.stringValue = t }
        live.onError = { [weak self] e in self?.caption.stringValue = "Error: \(e)" }
    }

    private func refreshGlass() {
        let reduced = NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency
        if let glass = panel.contentView as? NSVisualEffectView {
            glass.state = reduced ? .inactive : .active
            glass.layer?.backgroundColor = reduced ? NSColor.windowBackgroundColor.cgColor : NSColor.clear.cgColor
            glass.layer?.borderWidth = 1 / panel.backingScaleFactor
            glass.layer?.borderColor = NSColor.separatorColor.cgColor
        } else if let view = panel.contentView {
            view.layer?.backgroundColor = reduced ? NSColor.windowBackgroundColor.cgColor : NSColor.clear.cgColor
        }
    }
    private func syncLiveFocus(_ focused: Bool) {
        if live.isActive { live.sendJSON(["focused": focused]) }
    }
    func controlTextDidBeginEditing(_: Notification) { syncLiveFocus(panel.isKeyWindow) }
    func controlTextDidEndEditing(_: Notification) { syncLiveFocus(false) }
    func windowDidResignKey(_: Notification) { syncLiveFocus(false) }
    func windowDidBecomeKey(_: Notification) {
        if panel.firstResponder === input.currentEditor() { syncLiveFocus(true) }
    }
    private func hide() {
        showing = false; resetPulse(); syncLiveFocus(false)
        NSAnimationContext.runAnimationGroup { context in
            context.duration = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion ? 0 : 0.11
            context.timingFunction = CAMediaTimingFunction(name: .easeIn)
            panel.animator().alphaValue = 0
        } completionHandler: { [weak self] in
            guard let self, !self.showing else { return }
            self.panel.orderOut(nil)
        }
    }
    func toggle() {
        if panel.isVisible && panel.alphaValue > 0 { hide(); return }
        let scr = NSScreen.screens.first(where: { $0.frame.contains(NSEvent.mouseLocation) }) ?? NSScreen.main
        if let v = scr?.visibleFrame {
            let width = max(1, min(560, v.width - 32))
            panel.setFrame(NSRect(x: v.midX - width / 2, y: v.maxY - 80, width: width, height: 68), display: true)
        }
        showing = true; refreshGlass()
        let target = panel.frame
        let reduced = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        panel.alphaValue = reduced ? 1 : 0
        if !reduced { panel.setFrameOrigin(NSPoint(x: target.minX, y: target.minY + 6)) }
        panel.orderFrontRegardless(); panel.makeKey(); panel.makeFirstResponder(input)
        NSAnimationContext.runAnimationGroup { context in
            context.duration = reduced ? 0 : 0.16
            context.timingFunction = CAMediaTimingFunction(name: .easeOut)
            panel.animator().alphaValue = 1; panel.animator().setFrame(target, display: true)
        }
        if live.isActive { live.sendJSON(["focused": true]) }
    }
    func stopLiveIfNeeded() {
        liveStartToken &+= 1; liveStarting = false
        if live.isActive { live.stop() } else { applyState("off") }
    }

    private func applyState(_ st: String) {
        let color: NSColor = st == "listening" ? .systemTeal : st == "working" ? .systemIndigo
            : ["yielding", "reconnecting", "connecting"].contains(st) ? .systemOrange : st == "paused" ? .systemYellow : .systemGray
        state = st
        core.backgroundColor = color.cgColor; halo.backgroundColor = color.cgColor
        if !["listening", "working", "yielding"].contains(st) { resetPulse() }
        let on = st != "off" && st != "paused"
        liveBtn.title = on ? "Stop" : "Live"; muteBtn.isHidden = !on
        if ["listening", "working", "yielding"].contains(st) && panel.isKeyWindow && panel.firstResponder === input.currentEditor() {
            syncLiveFocus(true)
        }
        if caption.stringValue.isEmpty || ["listening", "yielding", "reconnecting"].contains(st) { caption.stringValue = on ? "Live · \(st)" : (hotkeyNotice ?? "") }
    }

    private func resetPulse() {
        levelTimer?.invalidate(); levelTimer = nil; level = 0; micLevel = 0; playLevel = 0
        core.removeAllAnimations(); halo.removeAllAnimations(); renderPulse()
    }
    private func setLevel(_ value: CGFloat, playback: Bool) {
        guard showing, panel.isVisible, panel.alphaValue > 0, ["listening", "working", "yielding"].contains(state) else { return }
        let now = ProcessInfo.processInfo.systemUptime
        if playback { playLevel = value; lastPlaySample = now }
        else { micLevel = isMuted ? 0 : value; lastMicSample = now }
        if levelTimer == nil {
            lastTick = now
            levelTimer = Timer.scheduledTimer(withTimeInterval: 1 / 60, repeats: true) { [weak self] _ in self?.tickPulse() }
        }
    }
    private func tickPulse() {
        let now = ProcessInfo.processInfo.systemUptime, dt = min(now - lastTick, 0.1); lastTick = now
        if now - lastMicSample > 0.08 { micLevel = 0 }
        if now - lastPlaySample > 0.16 { playLevel = 0 }
        let targetLevel = max(isMuted ? 0 : micLevel, playLevel)
        level += (targetLevel - level) * CGFloat(1 - exp(-dt / (targetLevel > level ? 0.045 : 0.220)))
        if targetLevel == 0 && level < 0.001 { resetPulse(); return }
        renderPulse()
    }
    private func renderPulse() {
        let reduced = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        CATransaction.begin(); CATransaction.setDisableActions(true)
        core.setAffineTransform(CGAffineTransform(scaleX: reduced ? 1 : 1 + 0.12 * level, y: reduced ? 1 : 1 + 0.12 * level))
        halo.setAffineTransform(CGAffineTransform(scaleX: reduced ? 1 : 1 + 0.48 * level, y: reduced ? 1 : 1 + 0.48 * level))
        core.opacity = Float(reduced ? 0.7 + 0.3 * level : 1)
        halo.opacity = Float(0.10 + 0.30 * level)
        CATransaction.commit()
    }
    @objc private func toggleMute() { isMuted.toggle(); live.setMuted(isMuted); if isMuted { micLevel = 0 }; muteBtn.title = isMuted ? "Unmute" : "Mute" }
    @objc private func toggleLive() {
        if live.isActive || liveStarting { stopLiveIfNeeded(); return }
        guard !sendingPrompt else { caption.stringValue = "Wait for prompt to send…"; return }
        guard let (server, token) = getServer() else { caption.stringValue = "Kageha is still starting…"; return }
        liveStartToken &+= 1; let startToken = liveStartToken; liveStarting = true
        liveBtn.title = "Stop"; caption.stringValue = "Connecting live session…"
        resolveSession(server: server, token: token) { [weak self] id in
            DispatchQueue.main.async {
                guard let self, self.liveStartToken == startToken else { return }
                self.liveStarting = false
                guard let id else { self.applyState("off"); self.caption.stringValue = "Could not open session"; return }
                self.activeSessionID = id
                self.live.start(server: server, token: token, sessionID: id, provider: ProcessInfo.processInfo.environment["KAGEHA_LIVE_PROVIDER"])
            }
        }
    }

    func control(_: NSControl, textView _: NSTextView, doCommandBy sel: Selector) -> Bool {
        if sel == #selector(NSResponder.cancelOperation(_:)) {
            hide(); return true
        }
        if sel == #selector(NSResponder.insertNewline(_:)) {
            let text = input.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { return true }
            if live.isActive {
                input.stringValue = ""
                live.sendJSON(["text": text]); caption.stringValue = "You · \(text)"
            } else if liveStarting {
                caption.stringValue = "Connecting live session…"
            } else {
                sendPrompt(text)
            }
            return true
        }
        return false
    }

    private func sendPrompt(_ text: String) {
        guard !sendingPrompt else { return }
        guard let (server, token) = getServer() else { caption.stringValue = "Kageha is still starting…"; return }
        sendingPrompt = true
        caption.stringValue = "Sending to Kageha…"
        let retry = pendingRequest.flatMap { $0.text == text ? $0 : nil }
        resolveSession(server: server, token: token, retrySessionID: retry?.sessionID) { [weak self] id in
            guard let self, let id else {
                DispatchQueue.main.async { self?.sendingPrompt = false; self?.caption.stringValue = "Could not reach server" }
                return
            }
            self.activeSessionID = id
            let reqID = (retry?.sessionID == id) ? retry!.clientReqID : UUID().uuidString
            var req = URLRequest(url: server.appendingPathComponent("api/chat/stream"))
            req.httpMethod = "POST"; req.timeoutInterval = 10
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try? JSONSerialization.data(withJSONObject: [
                "session_id": id, "client_request_id": reqID, "message": text, "event_stream": "session",
            ])
            URLSession.shared.dataTask(with: req) { data, resp, err in
                let code = (resp as? HTTPURLResponse)?.statusCode
                let obj = data.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
                let detail = obj.flatMap { ($0["error"] as? String) ?? ($0["detail"] as? String) }
                let admissionInFlight = (obj?["admission"] as? String) == "in_progress"
                    || (detail?.lowercased().contains("in progress") == true)
                DispatchQueue.main.async {
                    self.sendingPrompt = false
                    if err == nil, let code, (200..<300).contains(code) {
                        self.pendingRequest = nil
                        if self.input.stringValue.trimmingCharacters(in: .whitespacesAndNewlines) == text { self.input.stringValue = "" }
                        self.caption.stringValue = "Started · \(text)"
                    } else if let err {
                        self.pendingRequest = (text, id, reqID)
                        self.caption.stringValue = "Send failed: \(err.localizedDescription)"
                    } else {
                        if code == 409 && admissionInFlight {
                            self.pendingRequest = (text, id, reqID)
                        } else if code == 404 || code == 409 {
                            self.activeSessionID = nil; self.pendingRequest = nil
                        } else if let code, code >= 500 {
                            self.pendingRequest = (text, id, reqID)
                        } else {
                            self.pendingRequest = nil
                        }
                        self.caption.stringValue = detail ?? "Server rejected prompt"
                    }
                }
            }.resume()
        }
    }

    private static let backgroundSessionPrefixes = ["ch-", "scheduled-", "reflex-", "trigger-", "app-refresh-", "job-", "worker-", "email-", "telegram-", "whatsapp-", "imessage-", "sms-"]
    private static func isLocalSession(_ item: [String: Any]) -> Bool {
        guard let id = item["session_id"] as? String, !id.isEmpty else { return false }
        if (item["archived"] as? Bool) == true || (item["remote_active"] as? Bool) == true { return false }
        if (item["lifecycle_status"] as? String) == "closed" { return false }
        return !backgroundSessionPrefixes.contains(where: { id.hasPrefix($0) })
    }
    private static func isInteractiveSession(_ item: [String: Any]) -> Bool {
        isLocalSession(item) && (item["active"] as? Bool) != true && (item["status"] as? String) != "running"
    }

    private func resolveSession(server: URL, token: String, retrySessionID: String? = nil, done: @escaping (String?) -> Void) {
        let cached = activeSessionID
        var req = URLRequest(url: server.appendingPathComponent("api/sessions"))
        req.timeoutInterval = 5; req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        URLSession.shared.dataTask(with: req) { data, resp, err in
            let okHttp = err == nil && (resp as? HTTPURLResponse).map({ (200..<300).contains($0.statusCode) }) == true
            guard okHttp else {
                DispatchQueue.main.async { done(nil) }; return
            }
            let obj = data.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
            let list = obj?["sessions"] as? [[String: Any]] ?? []
            if let retryID = retrySessionID {
                // Fail closed on retry whenever the original local session cannot be validated (preserves pendingRequest & avoids duplicates).
                let valid = list.contains(where: { ($0["session_id"] as? String) == retryID && Self.isLocalSession($0) })
                DispatchQueue.main.async { done(valid ? retryID : nil) }; return
            }
            let interactive = list.filter(Self.isInteractiveSession)
            if let cached, interactive.contains(where: { ($0["session_id"] as? String) == cached }) {
                DispatchQueue.main.async { done(cached) }; return
            }
            let chosen = interactive.first(where: { ($0["title"] as? String) == "Quick Bar" }) ?? interactive.first
            if let id = chosen?["session_id"] as? String {
                DispatchQueue.main.async { done(id) }; return
            }
            req.httpMethod = "POST"; req.setValue("application/json", forHTTPHeaderField: "Content-Type"); req.httpBody = Data("{}".utf8)
            URLSession.shared.dataTask(with: req) { d, _, _ in
                let id = d.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }.flatMap { $0["session_id"] as? String }
                DispatchQueue.main.async { done(id) }
            }.resume()
        }.resume()
    }
}

final class Launcher: NSObject, NSApplicationDelegate {
    private let bundle: URL
    private var environment: [String: String], session: URL?, child: Process?, server: URL?, accessToken: String?
    private var connecting = false, opened = false, updating = false, paused = false, serviceStopped = false, quitting = false
    private var generation = 0
    private var foreground: Bool { environment["KAGEHA_APP_FOREGROUND"] == "1" }
    private var label: String { (Bundle.main.bundleIdentifier ?? "ai.kageha.app") + ".service" }
    private var agentURL: URL { FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/LaunchAgents/\(label).plist") }
    private var domain: String { "gui/\(getuid())" }
    private var startupCheck: Timer?, terminationSignal: DispatchSourceSignal?, keepLog = false
    private var hotKey: GlobalHotKey?, quickBar: QuickBarController?
    private let openItem = NSMenuItem(title: "Open Workspace", action: #selector(openWorkspace), keyEquivalent: "o")
    private let quickBarItem = NSMenuItem(title: "Toggle Quick Bar (⌥Space)", action: #selector(toggleQuickBar), keyEquivalent: "")
    private let copyItem = NSMenuItem(title: "Copy Access Token", action: #selector(copyAccessToken), keyEquivalent: "")

    private let pauseItem = NSMenuItem(title: "Pause All", action: #selector(togglePause), keyEquivalent: "")
    private let stopItem = NSMenuItem(title: "Stop Service", action: #selector(stopService), keyEquivalent: "")

    init(bundle: URL) {
        self.bundle = bundle
        environment = ProcessInfo.processInfo.environment
        environment["PATH"] = [environment["PATH"], "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin"]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: ":")
        environment["KAGEHA_RESOURCE_DIR"] = bundle.appendingPathComponent("share/kageha").path
    }

    private func process(_ exe: String, _ args: [String]) -> Process {
        let p = Process(); p.executableURL = URL(fileURLWithPath: exe); p.arguments = args; p.environment = environment; return p
    }
    private func command(_ action: String) -> Process { process("/bin/sh", [bundle.appendingPathComponent("start").path, action]) }
    func doctor() throws -> Int32 { let t = command("doctor"); try t.run(); t.waitUntilExit(); return t.terminationStatus }

    func applicationDidFinishLaunching(_: Notification) {
        installMenu()
        quickBar = QuickBarController { [weak self] in
            guard let self, let s = self.server, let t = self.accessToken else { return nil }; return (s, t)
        }
        let hk = GlobalHotKey { [weak self] in self?.toggleQuickBar() }
        hotKey = hk
        if !hk.registered {
            fputs("Kageha Quick Bar hotkey (⌥Space) unavailable (OSStatus \(hk.status)); use Kageha menu.\n", stderr)
            quickBarItem.title = "Toggle Quick Bar (⌥Space busy)"
            quickBar?.setHotkeyNotice("⌥Space is in use by another app — use Kageha menu")
        }
        signal(SIGTERM, { _ in })
        let sig = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        sig.setEventHandler { NSApp.terminate(nil) }; sig.resume(); terminationSignal = sig

        do { try startService() }
        catch { showError("Couldn’t start Kageha service", error.localizedDescription) }
        startupCheck = Timer.scheduledTimer(withTimeInterval: foreground ? 0.25 : 3, repeats: true) { [weak self] _ in self?.refreshStatus() }
        refreshStatus()
    }

    private func launchctl(_ args: [String]) throws -> Int32 {
        let task = process("/bin/launchctl", args)
        task.standardOutput = FileHandle.nullDevice; task.standardError = FileHandle.nullDevice
        try task.run(); task.waitUntilExit(); return task.terminationStatus
    }
    private func startService() throws {
        let fm = FileManager.default
        if foreground {
            let dir = fm.temporaryDirectory.appendingPathComponent("kageha-app-\(UUID().uuidString)", isDirectory: true)
            try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            session = dir
            let ready = dir.appendingPathComponent("address"), log = dir.appendingPathComponent("service.log")
            try Data().write(to: log)
            let out = try FileHandle(forWritingTo: log)
            var env = environment; env["KAGEHA_LOCAL_READY_FILE"] = ready.path
            let p = Process(); p.executableURL = URL(fileURLWithPath: "/bin/sh")
            p.arguments = [bundle.appendingPathComponent("start").path, "start"]; p.environment = env
            p.standardOutput = out; p.standardError = out
            p.terminationHandler = { [weak self] _ in
                RunLoop.main.perform(inModes: [.common]) { self?.childExited() }
                CFRunLoopWakeUp(CFRunLoopGetMain())
            }
            try p.run(); child = p; return
        }
        let dir = fm.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/\(label)", isDirectory: true)
        try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        session = dir
        if try launchctl(["print", "\(domain)/\(label)"]) == 0 { return }
        try fm.createDirectory(at: agentURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        let ready = dir.appendingPathComponent("address")
        try? fm.removeItem(at: ready)
        let plist: [String: Any] = [
            "Label": label,
            "ProgramArguments": ["/bin/sh", bundle.appendingPathComponent("service.sh").path, bundle.appendingPathComponent("start").path, ready.path],
            "EnvironmentVariables": ["PATH": "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin", "KAGEHA_RESOURCE_DIR": bundle.appendingPathComponent("share/kageha").path, "KAGEHA_LOCAL_READY_FILE": ready.path],
            "RunAtLoad": true, "KeepAlive": true,
            "StandardOutPath": dir.appendingPathComponent("service.log").path,
            "StandardErrorPath": dir.appendingPathComponent("service.log").path
        ]
        let data = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
        try data.write(to: agentURL, options: .atomic)
        guard try launchctl(["bootstrap", domain, agentURL.path]) == 0 else {
            try? fm.removeItem(at: agentURL)
            throw NSError(domain: "Kageha", code: 1, userInfo: [NSLocalizedDescriptionKey: "launchd could not load the login service. Check service.log and macOS login item settings."])
        }
    }
    @objc private func stopService() {
        do {
            if foreground {
                child?.terminate(); child = nil
            } else {
                if FileManager.default.fileExists(atPath: agentURL.path) { try FileManager.default.removeItem(at: agentURL) }
                guard try launchctl(["bootout", "\(domain)/\(label)"]) == 0 else {
                    throw NSError(domain: "Kageha", code: 2, userInfo: [NSLocalizedDescriptionKey: "launchd could not stop the service."])
                }
            }
            serviceStopped = true; generation += 1; connecting = false
            server = nil; accessToken = nil; opened = false
            [openItem, quickBarItem, copyItem, pauseItem].forEach { $0.isEnabled = false }
            stopItem.title = "Start Service"; stopItem.action = #selector(restartService)
        } catch { showError("Couldn’t stop Kageha service", error.localizedDescription) }
    }
    @objc private func restartService() {
        do { try startService(); serviceStopped = false; stopItem.title = "Stop Service"; stopItem.action = #selector(stopService); refreshStatus() }
        catch { showError("Couldn’t start Kageha service", error.localizedDescription) }
    }

    private func installMenu() {
        let bar = NSMenu(), root = NSMenuItem(), menu = NSMenu(title: "Kageha")
        menu.autoenablesItems = false
        for item in [openItem, quickBarItem, copyItem] { item.target = self; item.isEnabled = false; menu.addItem(item) }
        menu.addItem(.separator())
        pauseItem.target = self; pauseItem.isEnabled = false; menu.addItem(pauseItem)
        stopItem.target = self; menu.addItem(stopItem)
        menu.addItem(.separator())
        menu.addItem(withTitle: "Quit Desktop App", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        root.submenu = menu; bar.addItem(root); NSApp.mainMenu = bar
    }

    private func readAccessToken() -> String? {
        let out = Pipe(), reader = command("token"); reader.standardOutput = out
        guard (try? reader.run()) != nil else { return nil }
        let data = out.fileHandleForReading.readDataToEndOfFile(); reader.waitUntilExit()
        let tok = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        return reader.terminationStatus == 0 && !tok.isEmpty ? tok : nil
    }


    private func refreshStatus() {
        guard !serviceStopped, !connecting, !updating else { return }
        guard let dir = session,
              let v = try? String(contentsOf: dir.appendingPathComponent("address"), encoding: .utf8), v.hasPrefix("127.0.0.1:"),
              let port = UInt16(v.dropFirst(10).trimmingCharacters(in: .whitespacesAndNewlines)), port > 0,
              let url = URL(string: "http://127.0.0.1:\(port)/"), let token = (server == url ? accessToken : nil) ?? readAccessToken() else {
            server = nil; accessToken = nil
            [openItem, quickBarItem, copyItem, pauseItem].forEach { $0.isEnabled = false }; return
        }
        connecting = true
        let requestGeneration = generation
        var request = URLRequest(url: url.appendingPathComponent("api/persistence/status")); request.timeoutInterval = 2
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        URLSession.shared.dataTask(with: request) { [weak self] data, response, _ in
            let status = (response as? HTTPURLResponse)?.statusCode
            let object = data.flatMap { try? JSONSerialization.jsonObject(with: $0) } as? [String: Any]
            DispatchQueue.main.async {
                guard let self, self.generation == requestGeneration else { return }; self.connecting = false
                guard status == 200, let object, let paused = object["paused"] as? Bool,
                      object["active"] as? Int != nil, object["awake"] as? Bool != nil else {
                    self.server = nil; self.accessToken = nil
                    [self.openItem, self.quickBarItem, self.copyItem, self.pauseItem].forEach { $0.isEnabled = false }; return
                }
                self.server = url; self.accessToken = token; self.paused = paused
                self.pauseItem.title = paused ? "Resume All" : "Pause All"
                [self.openItem, self.quickBarItem, self.copyItem].forEach { $0.isEnabled = true }; self.pauseItem.isEnabled = !self.updating
                if !self.opened { self.opened = true; self.copyAccessToken(); self.openWorkspace() }
            }
        }.resume()
    }
    @objc private func togglePause() {
        guard !updating, let server, let token = accessToken else { return }
        updating = true; pauseItem.isEnabled = false
        var req = URLRequest(url: server.appendingPathComponent(paused ? "api/persistence/resume" : "api/persistence/pause"))
        req.httpMethod = "POST"; req.timeoutInterval = 10; req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        URLSession.shared.dataTask(with: req) { [weak self] _, response, error in
            DispatchQueue.main.async {
                guard let self else { return }; self.updating = false
                if let code = (response as? HTTPURLResponse)?.statusCode, (200..<300).contains(code) { self.refreshStatus() }
                else { self.showError("Couldn’t update persistence", error?.localizedDescription ?? "The service rejected the request."); self.refreshStatus() }
            }
        }.resume()
    }

    @objc private func toggleQuickBar() { quickBar?.toggle() }
    @objc private func openWorkspace() {
        guard let server else { return }
        do { try process("/usr/bin/env", ["open", server.absoluteString]).run() }
        catch { showError("Couldn’t open your browser", "Open \(server.absoluteString) in your browser.") }
    }
    @objc private func copyAccessToken() {
        guard server != nil else { return }
        guard let tok = readAccessToken() ?? accessToken else {
            showError("Access token unavailable", "Quit Kageha and open it again to refresh the local access token."); return
        }
        accessToken = tok
        let input = Pipe(), copy = process("/usr/bin/env", ["pbcopy"]); copy.standardInput = input
        do { try copy.run(); try input.fileHandleForWriting.write(contentsOf: Data(tok.utf8)); try input.fileHandleForWriting.close() }
        catch { if copy.isRunning { copy.terminate() }; showError("Couldn’t copy the access token", error.localizedDescription) }
    }

    func applicationShouldHandleReopen(_: NSApplication, hasVisibleWindows _: Bool) -> Bool { openWorkspace(); return false }
    func applicationShouldTerminate(_: NSApplication) -> NSApplication.TerminateReply {
        quickBar?.stopLiveIfNeeded(); startupCheck?.invalidate()
        guard let child, child.isRunning else { return .terminateNow }
        quitting = true; child.terminate(); return .terminateLater
    }
    func applicationWillTerminate(_: Notification) {
        hotKey = nil
        if foreground, !keepLog, let s = session { try? FileManager.default.removeItem(at: s) }
    }
    private func childExited() {
        quickBar?.stopLiveIfNeeded(); startupCheck?.invalidate(); child = nil
        if quitting { NSApp.reply(toApplicationShouldTerminate: true); return }
        if !serviceStopped { NSApp.terminate(nil) }
    }

    private func showError(_ title: String, _ message: String) {
        let alert = NSAlert(); alert.messageText = title; alert.informativeText = message; alert.addButton(withTitle: "OK")
        let log = session?.appendingPathComponent("service.log")
        if let log, FileManager.default.fileExists(atPath: log.path) { alert.addButton(withTitle: "Show Launch Log") }
        NSApp.activate(ignoringOtherApps: true)
        if alert.runModal() == .alertSecondButtonReturn, let log { keepLog = NSWorkspace.shared.open(log) }
    }
}

guard let resources = Bundle.main.resourceURL else { fputs("Kageha application resources are missing.\n", stderr); exit(1) }
let launcher = Launcher(bundle: resources)
if CommandLine.arguments.dropFirst().first == "--doctor" {
    do { exit(try launcher.doctor()) } catch { fputs("Could not check Kageha: \(error.localizedDescription)\n", stderr); exit(1) }
}
let app = NSApplication.shared; app.setActivationPolicy(.regular); app.delegate = launcher; app.run()
