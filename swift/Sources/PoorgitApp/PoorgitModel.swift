import AppKit
import Foundation
import Observation

enum Selection: Hashable {
    case file(path: String, staged: Bool)
    case commit(hash: String)
    case branch(name: String)
}

struct CommitDetail {
    let commit: FfiCommit
    var message: String?
    var files: FfiCommitFiles?
    /// The file whose diff is shown, or `nil` for the whole commit.
    var selectedPath: String?
}

@Observable
@MainActor
final class PoorgitModel {
    var repoPath: String = ""
    var snapshot: FfiSnapshot?
    var diffRows: [FfiDiffRow] = []
    var diffTitle: String = "Select a file or commit to view its diff"
    var diffDone: Bool = true
    /// Whether rows asked for are still to come, rather than waiting to be scrolled to.
    var diffLoading: Bool { !diffDone && diffRows.count < diffRowsWanted }
    var statusMessage: String?
    var errorMessage: String?
    var selection: Selection?
    var commitDetail: CommitDetail?
    var commitSummary: String = ""
    var commitDescription: String = ""
    var showTree: Bool = true

    /// The rows of a diff shown at once, which the core reads four times over before waiting.
    private static let diffPageRows: UInt16 = 40

    private var diffRowsWanted = 0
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
        self.commitDetail = nil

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
        commitDetail = nil
        diffTitle = staged ? "\(path) (staged)" : path
        resetDiff(key: "file:\(staged):\(path)")
        session?.requestDiffFile(path: path, staged: staged, columns: 100, rows: Self.diffPageRows)
    }

    func selectCommit(commit: FfiCommit) {
        selection = .commit(hash: commit.hash)
        commitDetail = CommitDetail(commit: commit)
        session?.loadCommit(hash: commit.hash)
        showCommitDiff(path: nil)
    }

    func selectCommitFile(path: String?) {
        guard commitDetail?.selectedPath != path else { return }
        showCommitDiff(path: path)
    }

    func toggleCommitDirectory(path: String) {
        session?.toggleCommitDirectory(path: path)
    }

    private func showCommitDiff(path: String?) {
        guard let commit = commitDetail?.commit else { return }
        commitDetail?.selectedPath = path
        if let path {
            diffTitle = path
            resetDiff(key: "commit:\(commit.hash):\(path)")
            do {
                try session?.requestDiffCommitFile(hash: commit.hash, path: path, columns: 100, rows: Self.diffPageRows)
            } catch {
                errorMessage = error.localizedDescription
            }
        } else {
            diffTitle = "\(commit.shortHash) — \(commit.subject)"
            resetDiff(key: "commit:\(commit.hash)")
            session?.requestDiffCommit(hash: commit.hash, columns: 100, rows: Self.diffPageRows)
        }
    }

    func readMoreDiff() {
        guard !diffDone else { return }
        diffRowsWanted = diffRows.count + Int(Self.diffPageRows) * 4
        session?.readDiff(rows: UInt32(diffRowsWanted))
    }

    private func resetDiff(key: String) {
        activeDiffKey = key
        diffRowsByIndex = [:]
        diffRows = []
        diffDone = false
        // As many as the bridge's first read for a request.
        diffRowsWanted = Int(Self.diffPageRows) * 4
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

    fileprivate func applyCommitMessage(hash: String, message: String) {
        guard commitDetail?.commit.hash == hash else { return }
        commitDetail?.message = message
    }

    fileprivate func applyCommitFiles(_ files: FfiCommitFiles) {
        guard commitDetail?.commit.hash == files.hash else { return }
        commitDetail?.files = files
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

    func onCommitMessage(hash: String, message: String) {
        Task { @MainActor [weak self] in
            self?.model?.applyCommitMessage(hash: hash, message: message)
        }
    }

    func onCommitFiles(files: FfiCommitFiles) {
        Task { @MainActor [weak self] in
            self?.model?.applyCommitFiles(files)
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
