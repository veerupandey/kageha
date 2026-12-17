import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

let knownBrowserBundleIDs: Set<String> = [
  "com.apple.safari", "com.apple.safari.technologypreview", "com.google.chrome", "com.google.chrome.canary",
  "org.chromium.chromium", "com.microsoft.edgemac", "com.brave.browser", "company.thebrowser.browser",
  "company.thebrowser.dia", "com.openai.atlas", "com.openai.atlas.alpha", "com.openai.atlas.beta",
  "net.imput.helium", "app.zen-browser.zen", "app.floorp.floorp", "com.duckduckgo.macos.browser",
  "io.gitlab.librewolf-community.librewolf", "net.librewolf.librewolf", "net.waterfox.waterfox",
  "com.vivaldi.vivaldi", "com.operasoftware.opera", "ai.perplexity.comet", "com.perplexity.comet",
  "org.mozilla.firefox",
]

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
