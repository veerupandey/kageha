import CoreGraphics
import Foundation

/// Opt-in virtual display workspace isolated behind `--features virtual-display`.
/// Uses dynamic Objective-C runtime lookup of CoreGraphics `CGVirtualDisplay`
/// classes so non-virtual-display builds remain strictly public-API cleanly.
final class VirtualDisplayManager {
  static let shared = VirtualDisplayManager()
  private var activeDisplayObj: AnyObject?
  private var activeDisplayID: UInt32 = 0
  private var activeSize = CGSize.zero

  func acquire(width: Int, height: Int, ppi: Int = 144) -> [String: Any] {
    if activeDisplayID != 0 {
      return [
        "ok": true,
        "display_id": Int(activeDisplayID),
        "width": Int(activeSize.width),
        "height": Int(activeSize.height),
        "reused": true,
      ]
    }
    guard
      let descCls = NSClassFromString("CGVirtualDisplayDescriptor") as? NSObject.Type,
      let modeCls = NSClassFromString("CGVirtualDisplayMode") as? NSObject.Type,
      let dispCls = NSClassFromString("CGVirtualDisplay") as? NSObject.Type
    else {
      return [
        "ok": false,
        "error": "CGVirtualDisplay runtime classes are unavailable on this macOS host",
      ]
    }

    let w = max(640, min(3840, width))
    let h = max(480, min(2160, height))
    let descriptor = descCls.init()
    descriptor.setValue("Kageha Virtual PiP Workspace", forKey: "name")
    descriptor.setValue(NSNumber(value: w), forKey: "maxPixelsWide")
    descriptor.setValue(NSNumber(value: h), forKey: "maxPixelsHigh")
    descriptor.setValue(NSValue(size: NSSize(width: Double(w) * 25.4 / Double(max(72, ppi)), height: Double(h) * 25.4 / Double(max(72, ppi)))), forKey: "sizeInMillimeters")
    descriptor.setValue(NSNumber(value: 0x1337), forKey: "vendorID")
    descriptor.setValue(NSNumber(value: 0x0001), forKey: "productID")
    descriptor.setValue(NSNumber(value: 1), forKey: "serialNum")
    descriptor.setValue(DispatchQueue(label: "kageha.virtual.display"), forKey: "queue")

    let modeSel = NSSelectorFromString("initWithWidth:height:refreshRate:")
    let allocatedMode = modeCls.perform(NSSelectorFromString("alloc"))?.takeUnretainedValue() as AnyObject?
    guard let modeObj = allocatedMode, modeObj.responds(to: modeSel) else {
      return ["ok": false, "error": "CGVirtualDisplayMode initializer unavailable"]
    }
    typealias ModeInitIMP = @convention(c) (AnyObject, Selector, UInt32, UInt32, Double) -> AnyObject?
    let modeImp = unsafeBitCast(modeObj.method(for: modeSel), to: ModeInitIMP.self)
    guard let initializedMode = modeImp(modeObj, modeSel, UInt32(w), UInt32(h), 60.0) else {
      return ["ok": false, "error": "Failed to construct virtual display mode"]
    }

    let settingsCls = NSClassFromString("CGVirtualDisplaySettings") as? NSObject.Type
    let settings = settingsCls?.init()
    settings?.setValue(NSNumber(value: 1), forKey: "hiDPI")
    settings?.setValue([initializedMode], forKey: "modes")

    let dispSel = NSSelectorFromString("initWithDescriptor:")
    let allocatedDisp = dispCls.perform(NSSelectorFromString("alloc"))?.takeUnretainedValue() as AnyObject?
    guard let dispObj = allocatedDisp, dispObj.responds(to: dispSel) else {
      return ["ok": false, "error": "CGVirtualDisplay initializer unavailable"]
    }
    typealias DispInitIMP = @convention(c) (AnyObject, Selector, AnyObject) -> AnyObject?
    let dispImp = unsafeBitCast(dispObj.method(for: dispSel), to: DispInitIMP.self)
    guard let virtualDisplay = dispImp(dispObj, dispSel, descriptor) else {
      return ["ok": false, "error": "macOS rejected virtual display creation"]
    }
    if let settings, virtualDisplay.responds(to: NSSelectorFromString("applySettings:")) {
      _ = virtualDisplay.perform(NSSelectorFromString("applySettings:"), with: settings)
    }
    let displayID = (virtualDisplay.value(forKey: "displayID") as? NSNumber)?.uint32Value ?? 0
    guard displayID != 0 else {
      return ["ok": false, "error": "Virtual display returned displayID 0"]
    }
    activeDisplayObj = virtualDisplay
    activeDisplayID = displayID
    activeSize = CGSize(width: w, height: h)
    return [
      "ok": true,
      "display_id": Int(displayID),
      "width": w,
      "height": h,
      "reused": false,
    ]
  }

  func release() {
    activeDisplayObj = nil
    activeDisplayID = 0
    activeSize = .zero
  }

  var currentDisplayID: UInt32 { activeDisplayID }
}
