import Darwin
import Foundation

func runBridge() throws -> Int32 {
    let bundle = Bundle.main
    let paths = ["KagehaNodePath", "KagehaBridgePath", "KagehaBridgeConfig"].compactMap {
        bundle.object(forInfoDictionaryKey: $0) as? String
    }
    guard paths.count == 3, paths.allSatisfy({ $0.hasPrefix("/") }) else {
        throw CocoaError(.fileReadInvalidFileName)
    }

    let bridge = Process()
    bridge.executableURL = URL(fileURLWithPath: paths[0])
    bridge.arguments = [paths[1], paths[2]]
    try bridge.run()
    signal(SIGTERM, SIG_IGN)
    let shutdown = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .global())
    shutdown.setEventHandler {
        if bridge.isRunning { bridge.terminate() }
    }
    shutdown.resume()
    defer { shutdown.cancel() }
    bridge.waitUntilExit()
    return bridge.terminationStatus
}

do {
    exit(try runBridge())
} catch {
    FileHandle.standardError.write(Data("Kageha Personal iMessage bridge failed to start: \(error.localizedDescription)\n".utf8))
    exit(1)
}
