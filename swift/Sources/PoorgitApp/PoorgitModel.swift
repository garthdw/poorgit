import AppKit
import Foundation
import Observation

enum Selection: Hashable {
    case file(path: String, staged: Bool)
    case commit(hash: String)
    case branch(name: String)
}

@Observable
@MainActor
final class PoorgitModel {
    var repoPath: String = ""
    var snapshot: FfiSnapshot?
    var diffRows: [FfiDiffRow] = []
    var diffTitle: String = "Select a file or commit to view its diff"
    var diffDone: Bool = true
    var statusMessage: String?
    var errorMessage: String?
    var selection: Selection?
    var commitSummary: String = ""
    var commitDescription: String = ""
    var showTree: Bool = true

    private var session: CoreSession?
    private var diffRowsByIndex: [UInt32: FfiDiffRow] = [:]
    private var activeDiffKey: String = ""

    func open(repoPath: String) {
        self.repoPath = repoPath
        self.errorMessage = nil
        self.statusMessage = "Opening \(repoPath)…"
        self.diffRows = []
        self.diffRowsByIndex = [:]
        self.snapshot = nil
        self.selection = nil

        let bridge = ListenerBridge(model: self)
        do {
            let newSession = try CoreSession.open(repoPath: repoPath, listener: bridge)
            self.session = newSession
            newSession.refresh()
        } catch {
            self.errorMessage = error.localizedDescription
            self.statusMessage = nil
        }
    }

    func pickRepository() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.message = "Choose a Git repository"
        if panel.runModal() == .OK, let url = panel.url {
            open(repoPath: url.path)
        }
    }

    func refresh() {
        session?.refresh()
    }

    func loadAllCommits() {
        session?.loadAllCommits()
    }

    func toggleStaged(path: String) {
        do {
            try session?.toggleStaged(path: path)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func stageAll() {
        session?.stageAll()
    }

    func toggleTreeView() {
        showTree.toggle()
        session?.toggleTreeView()
    }

    func toggleDirectory(path: String) {
        session?.toggleDirectory(path: path)
    }

    func checkoutBranch(name: String) {
        session?.checkoutBranch(name: name)
    }

    func commit() {
        let summary = commitSummary.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !summary.isEmpty else { return }
        let description = commitDescription.trimmingCharacters(in: .whitespacesAndNewlines)
        session?.commit(summary: summary, description: description.isEmpty ? nil : description)
        commitSummary = ""
        commitDescription = ""
    }

    func selectFile(path: String, staged: Bool) {
        selection = .file(path: path, staged: staged)
        diffTitle = staged ? "\(path) (staged)" : path
        resetDiff(key: "file:\(staged):\(path)")
        session?.requestDiffFile(path: path, staged: staged, columns: 100, rows: 40)
    }

    func selectCommit(commit: FfiCommit) {
        selection = .commit(hash: commit.hash)
        diffTitle = "\(commit.shortHash) — \(commit.subject)"
        resetDiff(key: "commit:\(commit.hash)")
        session?.requestDiffCommit(hash: commit.hash, columns: 100, rows: 40)
    }

    private func resetDiff(key: String) {
        activeDiffKey = key
        diffRowsByIndex = [:]
        diffRows = []
        diffDone = false
    }

    fileprivate func applySnapshot(_ snapshot: FfiSnapshot) {
        self.snapshot = snapshot
        self.statusMessage = nil
    }

    fileprivate func applyDiffUpdate(_ update: FfiDiffUpdate) {
        for row in update.rows {
            diffRowsByIndex[row.index] = row
        }
        diffRows = diffRowsByIndex.keys.sorted().compactMap { diffRowsByIndex[$0] }
        diffDone = update.done
    }

    fileprivate func applyStatus(_ message: String) {
        self.statusMessage = message
    }

    fileprivate func applyError(_ message: String) {
        self.errorMessage = message
    }
}

private final class ListenerBridge: SessionListener, @unchecked Sendable {
    private weak var model: PoorgitModel?

    init(model: PoorgitModel) {
        self.model = model
    }

    func onSnapshot(snapshot: FfiSnapshot) {
        Task { @MainActor [weak self] in
            self?.model?.applySnapshot(snapshot)
        }
    }

    func onDiffUpdate(update: FfiDiffUpdate) {
        Task { @MainActor [weak self] in
            self?.model?.applyDiffUpdate(update)
        }
    }

    func onStatus(message: String) {
        Task { @MainActor [weak self] in
            self?.model?.applyStatus(message)
        }
    }

    func onError(message: String) {
        Task { @MainActor [weak self] in
            self?.model?.applyError(message)
        }
    }
}
