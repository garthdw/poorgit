import AppKit
import SwiftUI

/// The app's arguments: the repository to open, and `--background` to open it behind other apps'
/// windows without taking the focus, for `test-in-background.swift`.
private enum Arguments {
    static let inBackground = CommandLine.arguments.contains("--background")
    static let repoPath = CommandLine.arguments.dropFirst().first { $0 != "--background" }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationWillFinishLaunching(_ notification: Notification) {
        if Arguments.inBackground {
            NSApp.setActivationPolicy(.prohibited)
            quitOnTakingFocus()
        }
    }

    /// A popover's window can take the keyboard while another app is in front, and an open menu
    /// does, so staying behind isn't enough to leave the user alone.
    private func quitOnTakingFocus() {
        let thefts: [(Notification.Name, String)] = [
            (NSApplication.didBecomeActiveNotification, "came to the front"),
            (NSWindow.didBecomeKeyNotification, "took the keyboard"),
            (NSMenu.didBeginTrackingNotification, "opened a menu"),
        ]
        for (name, theft) in thefts {
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) { _ in
                FileHandle.standardError.write(Data("STOLE THE FOCUS: the app \(theft)\n".utf8))
                exit(3)
            }
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        if Arguments.inBackground {
            NSApp.windows.forEach { $0.orderBack(nil) }
            return
        }
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }
}

@main
struct PoorgitApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var model: PoorgitModel?

    var body: some Scene {
        WindowGroup("poorgit") {
            Group {
                if let model {
                    ContentView(model: model, onOpenRepository: pickRepository)
                } else {
                    Color.clear
                }
            }
            .frame(minWidth: 960, minHeight: 620)
            .onAppear {
                if model == nil {
                    model = PoorgitModel(
                        repoPath: Arguments.repoPath ?? FileManager.default.currentDirectoryPath
                    )
                }
            }
        }
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Open Repository...", action: pickRepository)
                .keyboardShortcut("o", modifiers: [.command])

                Button("Refresh") {
                    model?.refresh()
                }
                .keyboardShortcut("r", modifiers: [.command])
            }
        }
    }

    private func pickRepository() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.message = "Choose a Git repository"
        if panel.runModal() == .OK, let url = panel.url {
            model = PoorgitModel(repoPath: url.path)
        }
    }
}
