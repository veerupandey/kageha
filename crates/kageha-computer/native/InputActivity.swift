// Listen-only intervention metadata. No typed content or positions leave the tap.
import AppKit
import Carbon
import ApplicationServices
import Foundation

let syntheticNonce = Int64.random(in: 1...Int64.max)
// Stable storage for Darwin atomics on macOS 14 (Synchronization.Atomic requires 15).
private let generationStorage: UnsafeMutablePointer<Int64> = {
  let storage = UnsafeMutablePointer<Int64>.allocate(capacity: 1)
  storage.initialize(to: 0)
  return storage
}()
private let dispatchActiveStorage: UnsafeMutablePointer<Int32> = {
  let storage = UnsafeMutablePointer<Int32>.allocate(capacity: 1)
  storage.initialize(to: 0)
  return storage
}()
func setDispatchActive(_ active: Bool) {
  let target: Int32 = active ? 1 : 0
  while true {
    let cur = OSAtomicAdd32Barrier(0, dispatchActiveStorage)
    if cur == target || OSAtomicCompareAndSwap32Barrier(cur, target, dispatchActiveStorage) { break }
  }
}
var isDispatchActive: Bool { OSAtomicAdd32Barrier(0, dispatchActiveStorage) != 0 }
var cancelGeneration: UInt64 { UInt64(bitPattern: OSAtomicAdd64Barrier(0, generationStorage)) }

@_cdecl("kageha_input_generation")
public func inputGeneration(_ interrupt: Bool) -> UInt64 {
  if interrupt {
    OSAtomicIncrement64Barrier(generationStorage)
    HeldInputTracker.shared.releaseAll()
  }
  return cancelGeneration
}

// Main-thread dispatch scope. Only the generation counter is shared with the tap.
var dispatchGeneration: UInt64?
func checkGeneration() throws {
  if let expected = dispatchGeneration, expected != cancelGeneration {
    try fail("Input cancelled by operator")
  }
}

final class HumanInputMonitor {
  private var motionAnchor: CGPoint?
  private var typing = false
  func setLiveTyping(_ value: Bool) {
    lock.lock()
    typing = value
    lock.unlock()
  }
  private var lastEscape: CGEventTimestamp?
  private var escapeGeneration: UInt64 = 0
  static let shared = HumanInputMonitor()
  private let lock = NSLock()
  private let ready = DispatchSemaphore(value: 0)
  private var started = false
  private var available = false
  private var sequence: UInt64 = 0
  private var backgroundSequence: UInt64 = 0
  private var coverageSequence: UInt64 = 0
  private var backgroundTarget: (pid: Int, window: Int)?
  private var lastTargetActivity: TimeInterval?
  private var activationObserver: NSObjectProtocol?
  private let nonce = UUID().uuidString
  private var tap: CFMachPort?

  private func start() {
    lock.lock()
    let launch = !started
    started = true
    lock.unlock()
    if launch {
      activationObserver = NSWorkspace.shared.notificationCenter.addObserver(
        forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: nil
      ) { [weak self] notice in
        guard let self,
          let app = notice.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
        else { return }
        self.windowFocusChanged(pid: Int(app.processIdentifier))
      }
      Thread.detachNewThread { [self] in
        let types: [CGEventType] = [.keyDown,.keyUp,.flagsChanged,
          .leftMouseDown,.leftMouseUp,.rightMouseDown,.rightMouseUp,.otherMouseDown,
          .otherMouseUp,.leftMouseDragged,.rightMouseDragged,.otherMouseDragged,
          .scrollWheel,.tabletPointer,.mouseMoved]
        let mask = types.reduce(CGEventMask(0)) { $0 | (CGEventMask(1) << $1.rawValue) }
        let created = CGEvent.tapCreate(tap:.cgSessionEventTap,place:.headInsertEventTap,
          options:.listenOnly,eventsOfInterest:mask,callback:{ _,type,event,context in
            if let context = context {
              Unmanaged<HumanInputMonitor>.fromOpaque(context).takeUnretainedValue().receive(type,event)
            }
            return Unmanaged.passUnretained(event)
          },userInfo:Unmanaged.passUnretained(self).toOpaque())
        guard let created = created,
          let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault,created,0) else {
          ready.signal(); return
        }
        lock.lock();tap=created;available=true;lock.unlock()
        CFRunLoopAddSource(CFRunLoopGetCurrent(),source,.commonModes)
        CGEvent.tapEnable(tap:created,enable:true)
        ready.signal()
        CFRunLoopRun()
        _ = HUDSignal.pause()
        lock.lock();available=false;sequence &+= 1;coverageSequence &+= 1;lock.unlock()
      }
      _ = ready.wait(timeout:.now()+2)
    }
  }
  private func receive(_ type:CGEventType,_ event:CGEvent) {
    if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
      _ = HUDSignal.pause()
      lock.lock();sequence &+= 1;coverageSequence &+= 1;let current=tap;lock.unlock()
      // A coverage gap changes the revision even if re-enabling succeeds.
      if let current=current {CGEvent.tapEnable(tap:current,enable:true)}
      return
    }
    if event.getIntegerValueField(.eventSourceUserData) == syntheticNonce
      || event.getIntegerValueField(.eventSourceUnixProcessID) == Int64(getpid()) {
      if type == .mouseMoved { motionAnchor = event.location }
      return
    }
    let point = event.location
    if type == .mouseMoved {
      let origin = motionAnchor ?? CGPoint(x: point.x - Double(event.getIntegerValueField(.mouseEventDeltaX)),
                                           y: point.y - Double(event.getIntegerValueField(.mouseEventDeltaY)))
      motionAnchor = origin
      guard hypot(point.x-origin.x, point.y-origin.y) >= 8 else { return }
      motionAnchor = point
    }
    var doubleEscape = false
    if type == .keyDown, event.getIntegerValueField(.keyboardEventAutorepeat) == 0 {
      let escape = event.getIntegerValueField(.keyboardEventKeycode) == 53
      doubleEscape = escape && lastEscape.map { event.timestamp &- $0 < 400_000_000 } == true
      lastEscape = escape && !doubleEscape ? event.timestamp : nil
    }
    if !doubleEscape && (type == .keyDown || type == .keyUp || type == .flagsChanged) {
      lock.lock()
      let composing = typing
      lock.unlock()
      if composing { return }
    }
    let inputKind: HUDSignal.InputKind =
      (type == .mouseMoved) ? .pointer
      : (type == .keyDown || type == .keyUp || type == .flagsChanged) ? .keyboard : .click
    let activeDispatch = HUDSignal.isWorking || isDispatchActive
    let generation: UInt64
    if doubleEscape {
      generation = HUDSignal.pause()
    } else if activeDispatch {
      generation = HUDSignal.yield(kind: inputKind)
    } else {
      if HUDSignal.isYielding { HUDSignal.touchHumanInput(kind: inputKind) }
      generation = cancelGeneration
    }
    lock.lock()
    defer { lock.unlock() }
    sequence &+= 1
    if doubleEscape { escapeGeneration = generation; coverageSequence &+= 1 }
    guard let target = backgroundTarget else { return }
    switch type {
    case .leftMouseDown, .rightMouseDown, .otherMouseDown,
         .leftMouseUp, .rightMouseUp, .otherMouseUp, .scrollWheel,
         .leftMouseDragged, .rightMouseDragged, .otherMouseDragged, .tabletPointer:
      if pointerMayReachTarget(event, target: target) {
        backgroundSequence &+= 1
        lastTargetActivity = ProcessInfo.processInfo.systemUptime
      }
    default:
      break
    }
  }

  // WindowServer returns the visible windows in front-to-back order. A
  // window with ambiguous ownership or geometry cannot clear the guard.
  private func pointerMayReachTarget(_ event: CGEvent, target: (pid: Int, window: Int)) -> Bool {
    let routedWindow = event.getIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent)
    if routedWindow > 0 { return routedWindow == Int64(target.window) }
    let point = event.location
    guard let rows = CGWindowListCopyWindowInfo(
      [.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID
    ) as? [[String: Any]] else { return true }
    for row in rows {
      guard let bounds = row[kCGWindowBounds as String] as? [String: Any],
        let rect = CGRect(dictionaryRepresentation: bounds as CFDictionary)
      else { return true }
      if !rect.contains(point) || (row[kCGWindowAlpha as String] as? Double) == 0 { continue }
      guard let owner = row[kCGWindowOwnerPID as String] as? Int,
        let window = row[kCGWindowNumber as String] as? Int else { return true }
      return owner == target.pid && window == target.window
    }
    return false
  }

  // Resolve keyboard focus off the event-tap thread so AX IPC cannot block input.
  func windowFocusChanged(pid: Int) {
    lock.lock()
    let target = backgroundTarget
    lock.unlock()
    guard let target, target.pid == pid, operatorMayUseWindow(pid: pid, window: target.window) else { return }
    lock.lock()
    if backgroundTarget?.pid == pid && backgroundTarget?.window == target.window {
      backgroundSequence &+= 1
    }
    lock.unlock()
  }

  func clearBackgroundTarget() {
    lock.lock()
    backgroundTarget = nil
    lastTargetActivity = nil
    backgroundSequence &+= 1
    lock.unlock()
  }

  func snapshot(target: (pid: Int, window: Int)? = nil, bind: Bool = true) -> [String: Any] {
    start()
    let permitted=CGPreflightListenEventAccess()
    let secureInput=IsSecureEventInputEnabled()
    let focusedTarget = target.map { operatorMayUseWindow(pid: $0.pid, window: $0.window) } ?? false
    if let target, bind { WindowEventObserver.shared.ensureObserving(pid: target.pid) }
    let sessionInfo = CGSessionCopyCurrentDictionary() as? [String: Any]
    let screenLocked = (sessionInfo?["CGSSessionScreenIsLocked"] as? Bool) == true
    lock.lock()
    let healthy = permitted && !secureInput && !screenLocked && available
      && tap.map { CFMachPortIsValid($0) && CGEvent.tapIsEnabled(tap: $0) } == true
    var backgroundBound = false
    if let target {
      if bind && (backgroundTarget?.pid != target.pid || backgroundTarget?.window != target.window) {
        backgroundTarget = target
        backgroundSequence &+= 1
        lastTargetActivity = nil
      }
      backgroundBound = backgroundTarget?.pid == target.pid && backgroundTarget?.window == target.window
    }
    let revision = if let target {
      "\(nonce):background:\(target.pid):\(target.window):\(coverageSequence):\(backgroundSequence)"
    } else {
      "\(nonce):\(sequence)"
    }
    let coverage = coverageSequence, escape = escapeGeneration, generation = cancelGeneration, composing = typing
    let recentTargetActivity = lastTargetActivity.map { ProcessInfo.processInfo.systemUptime - $0 < 0.35 } ?? false
    lock.unlock()
    let active: Bool
    if target != nil {
      active = !backgroundBound || recentTargetActivity || focusedTarget
    } else {
      // Only a boolean is retained; no key identity is exposed or stored.
      let heldKey = !composing && (0..<128).contains { code in code != 57 && code != 71 && CGEventSource.keyState(.hidSystemState,key:CGKeyCode(code)) }
      let heldMouse = [CGMouseButton.left,.right,.center].contains{CGEventSource.buttonState(.hidSystemState,button:$0)}
      active = heldKey || heldMouse
    }
    return ["cancel_generation":generation,"double_escape_generation":escape,"available":healthy,"revision":revision,"active":active,"coverage_revision":coverage,
      "screen_locked":screenLocked,
      "method":"listen_only_metadata","captures_key_content":false,
      "unavailable_reason":!permitted ? "permission_denied" : (screenLocked ? "screen_locked" : (secureInput ? "secure_input" : (healthy ? "" : "tap_unavailable")))]
  }
  func require(_ expected: String, target: (pid: Int, window: Int)? = nil) throws {
    let current = snapshot(target: target, bind: false)
    if current["screen_locked"] as? Bool == true {
      throw NativeFailure(message:"macOS screen is locked",executionPhase:"not_dispatched")
    }
    guard current["available"] as? Bool == true,
      target == nil || current["active"] as? Bool == false,
      current["revision"] as? String == expected else {
      throw NativeFailure(message:"Human input or lost monitoring coverage interrupted computer control",executionPhase:"not_dispatched")
    }
  }
}
var activeIntervention: (revision: String, target: (pid: Int, window: Int)?)?
var mutationDispatched = false
func checkIntervention() throws {
  do {
    try checkGeneration()
    if let guardState = activeIntervention {
      try HumanInputMonitor.shared.require(guardState.revision, target: guardState.target)
    }
  } catch let failure as NativeFailure where mutationDispatched {
    throw NativeFailure(message: failure.message, executionPhase: "unknown")
  }
}
