import AppKit
import Darwin

final class Launcher: NSObject, NSApplicationDelegate {
    private let bundle: URL
    private var environment: [String: String]
    private var session: URL?
    private var child: Process?
    private var server: URL?
    private var startupCheck: Timer?
    private var terminationSignal: DispatchSourceSignal?
    private var quitting = false
    private var keepLog = false

    private let openItem = NSMenuItem(title: "Open Workspace", action: #selector(openWorkspace), keyEquivalent: "o")
    private let copyItem = NSMenuItem(title: "Copy Access Token", action: #selector(copyAccessToken), keyEquivalent: "")

    init(bundle: URL) {
        self.bundle = bundle
        environment = ProcessInfo.processInfo.environment
        let systemPaths = "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin"
        environment["PATH"] = [environment["PATH"], systemPaths].compactMap { $0 }
            .filter { !$0.isEmpty }.joined(separator: ":")
        environment["KAGEHA_RESOURCE_DIR"] = bundle.appendingPathComponent("share/kageha").path
    }

    private func process(_ executable: String, _ arguments: [String]) -> Process {
        let task = Process()
        task.executableURL = URL(fileURLWithPath: executable)
        task.arguments = arguments
        task.environment = environment
        return task
    }

    private func command(_ action: String) -> Process {
        process("/bin/sh", [bundle.appendingPathComponent("start").path, action])
    }

    func doctor() throws -> Int32 {
        let task = command("doctor")
        try task.run()
        task.waitUntilExit()
        return task.terminationStatus
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        installMenu()
        // A caught signal resets on exec so the child shell can handle SIGTERM.
        signal(SIGTERM, { _ in })
        let signals = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        signals.setEventHandler { NSApp.terminate(nil) }
        signals.resume()
        terminationSignal = signals

        do {
            let dir = FileManager.default.temporaryDirectory
                .appendingPathComponent("kageha-launch-\(UUID().uuidString)", isDirectory: true)
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false,
                                                    attributes: [.posixPermissions: 0o700])
            session = dir
            let readyFile = dir.appendingPathComponent("address")
            environment["KAGEHA_LOCAL_READY_FILE"] = readyFile.path
            let log = dir.appendingPathComponent("launcher.log")
            try Data().write(to: log)
            let output = try FileHandle(forWritingTo: log)
            let task = command("start")
            task.standardOutput = output
            task.standardError = output
            task.terminationHandler = { [weak self] _ in
                // AppKit can wait for a termination reply in its modal run loop.
                RunLoop.main.perform(inModes: [.default, .modalPanel]) { self?.childExited() }
            }
            try task.run()
            child = task
            startupCheck = Timer.scheduledTimer(withTimeInterval: 0.2, repeats: true) { [weak self] _ in
                self?.checkAddress(at: readyFile)
            }
        } catch {
            showError("Couldn’t start Kageha", error.localizedDescription)
            NSApp.terminate(nil)
        }
    }

    private func installMenu() {
        let bar = NSMenu()
        let root = NSMenuItem()
        let menu = NSMenu(title: "Kageha")
        menu.autoenablesItems = false
        for item in [openItem, copyItem] {
            item.target = self
            item.isEnabled = false
            menu.addItem(item)
        }
        menu.addItem(.separator())
        menu.addItem(withTitle: "Quit Kageha", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        root.submenu = menu
        bar.addItem(root)
        NSApp.mainMenu = bar
    }

    private func checkAddress(at file: URL) {
        guard child?.isRunning == true,
              let value = try? String(contentsOf: file, encoding: .utf8),
              value.hasPrefix("127.0.0.1:"),
              let port = UInt16(value.dropFirst("127.0.0.1:".count).trimmingCharacters(in: .whitespacesAndNewlines)),
              port > 0 else { return }
        server = URL(string: "http://127.0.0.1:\(port)/")
        startupCheck?.invalidate()
        startupCheck = nil
        openItem.isEnabled = true
        copyItem.isEnabled = true
        copyAccessToken()
        openWorkspace()
    }

    @objc private func openWorkspace() {
        guard let server else { return }
        do {
            try process("/usr/bin/env", ["open", server.absoluteString]).run()
        } catch {
            showError("Couldn’t open your browser", "Open \(server.absoluteString) in your browser.")
        }
    }

    @objc private func copyAccessToken() {
        guard server != nil else { return }
        let output = Pipe()
        let reader = command("token")
        reader.standardOutput = output
        let input = Pipe()
        let copy = process("/usr/bin/env", ["pbcopy"])
        copy.standardInput = input
        do {
            try reader.run()
            let data = output.fileHandleForReading.readDataToEndOfFile()
            reader.waitUntilExit()
            let token = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            guard reader.terminationStatus == 0, !token.isEmpty else {
                showError("Access token unavailable", "Quit Kageha and open it again to refresh the local access token.")
                return
            }
            try copy.run()
            try input.fileHandleForWriting.write(contentsOf: Data(token.utf8))
            try input.fileHandleForWriting.close()
        } catch {
            if copy.isRunning { copy.terminate() }
            showError("Couldn’t copy the access token", error.localizedDescription)
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openWorkspace()
        return false
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let child, child.isRunning else { return .terminateNow }
        quitting = true
        startupCheck?.invalidate()
        child.terminate()
        return .terminateLater
    }

    func applicationWillTerminate(_ notification: Notification) {
        if !keepLog, let session { try? FileManager.default.removeItem(at: session) }
    }

    private func childExited() {
        startupCheck?.invalidate()
        child = nil
        if quitting {
            NSApp.reply(toApplicationShouldTerminate: true)
            return
        }
        let description = server == nil
            ? "Check whether another copy of Kageha is running, then open Kageha again."
            : "Open Kageha again to return to your workspace."
        showError(server == nil ? "Kageha couldn’t start" : "Kageha stopped", description)
        NSApp.terminate(nil)
    }

    private func showError(_ title: String, _ description: String) {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = description
        alert.addButton(withTitle: "OK")
        let log = session?.appendingPathComponent("launcher.log")
        if let log, FileManager.default.fileExists(atPath: log.path) {
            alert.addButton(withTitle: "Show Launch Log")
        }
        NSApp.activate(ignoringOtherApps: true)
        if alert.runModal() == .alertSecondButtonReturn, let log {
            keepLog = NSWorkspace.shared.open(log)
        }
    }
}

guard let resources = Bundle.main.resourceURL else {
    fputs("Kageha application resources are missing.\n", stderr)
    exit(1)
}
let launcher = Launcher(bundle: resources)
if CommandLine.arguments.dropFirst().first == "--doctor" {
    do {
        exit(try launcher.doctor())
    } catch {
        fputs("Could not check Kageha: \(error.localizedDescription)\n", stderr)
        exit(1)
    }
}

let application = NSApplication.shared
application.setActivationPolicy(.regular)
application.delegate = launcher
application.run()
