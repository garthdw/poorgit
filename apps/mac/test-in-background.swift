#!/usr/bin/env swift
// Runs a test that drives the app, and makes sure the app never takes the focus from the user:
//
//     apps/mac/test-in-background.swift <repository> <command> [argument...]
//
// The app opens the repository behind other windows, and the command gets its process ID in
// `POORGIT_PID`. The app is stopped when the command ends. If the app comes to the front, takes
// the keyboard or opens a menu, it quits at once, the focus goes back to where it was, and this
// exits with 3.

import AppKit

func fail(_ message: String, code: Int32) -> Never {
    FileHandle.standardError.write(Data("\(message)\n".utf8))
    exit(code)
}

guard CommandLine.arguments.count > 2 else {
    fail("Usage: test-in-background.swift <repository> <command> [argument...]", code: 2)
}

let app = Process()
app.executableURL = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
    .appending(path: ".build/debug/PoorgitApp")
app.arguments = ["--background", CommandLine.arguments[1]]

let test = Process()
test.executableURL = URL(fileURLWithPath: "/usr/bin/env")
test.arguments = Array(CommandLine.arguments.dropFirst(2))

var userApp = NSWorkspace.shared.frontmostApplication
do {
    try app.run()
    var environment = ProcessInfo.processInfo.environment
    environment["POORGIT_PID"] = String(app.processIdentifier)
    test.environment = environment
    try test.run()
} catch {
    if app.isRunning { app.terminate() }
    fail("\(error.localizedDescription)", code: 2)
}

let interrupts = [SIGINT, SIGTERM].map { number in
    signal(number, SIG_IGN)
    let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
    source.setEventHandler {
        test.terminate()
        app.terminate()
        exit(128 + number)
    }
    source.resume()
    return source
}

while test.isRunning {
    let front = NSWorkspace.shared.frontmostApplication
    let isInFront = front?.processIdentifier == app.processIdentifier
    if isInFront {
        kill(app.processIdentifier, SIGKILL)
    }
    if isInFront || !app.isRunning {
        test.terminate()
        app.waitUntilExit()
        let stoleFocus = isInFront || app.terminationStatus == 3
        if stoleFocus {
            userApp?.activate()
        }
        fail(stoleFocus ? "FAILED: the app took the focus" : "FAILED: the app stopped", code: stoleFocus ? 3 : 1)
    }
    userApp = front ?? userApp
    RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.03))
}
app.terminate()
exit(test.terminationStatus)
