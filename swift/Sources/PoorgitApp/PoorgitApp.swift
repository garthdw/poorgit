import SwiftUI

@main
struct PoorgitApp: App {
    @State private var model = PoorgitModel()

    var body: some Scene {
        WindowGroup("poorgit") {
            ContentView(model: model)
                .frame(minWidth: 960, minHeight: 620)
                .onAppear {
                    let args = CommandLine.arguments.dropFirst()
                    let repoPath = args.first ?? FileManager.default.currentDirectoryPath
                    model.open(repoPath: repoPath)
                }
        }
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Open Repository...") {
                    model.pickRepository()
                }
                .keyboardShortcut("o", modifiers: [.command])

                Button("Refresh") {
                    model.refresh()
                }
                .keyboardShortcut("r", modifiers: [.command])
            }
        }
    }
}
