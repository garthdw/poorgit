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
            newSession.send(command: .refresh)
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
        session?.send(command: .refresh)
    }

    func loadAllCommits() {
        session?.send(command: .loadAllCommits)
    }

    func toggleStaged(path: String) {
        session?.send(command: .toggleStaged(path: path))
    }

    func stageAll() {
        session?.send(command: .stageAll)
    }

    func toggleTreeView() {
        showTree.toggle()
        session?.send(command: .toggleTreeView)
    }

    func toggleDirectory(path: String) {
        session?.send(command: .toggleDirectory(path: path))
    }

    func checkoutBranch(name: String) {
        session?.send(command: .branch(op: .checkout(name)))
    }

    func commit() {
        let summary = commitSummary.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !summary.isEmpty else { return }
        let description = commitDescription.trimmingCharacters(in: .whitespacesAndNewlines)
        session?.send(command: .commit(op: .commit(summary: summary, description: description, skipHooks: false)))
        commitSummary = ""
        commitDescription = ""
    }

    func selectFile(path: String, staged: Bool) {
        selection = .file(path: path, staged: staged)
        commitDetail = nil
        diffTitle = staged ? "\(path) (staged)" : path
        resetDiff(key: "file:\(staged):\(path)")
        session?.send(command: .diffFile(path: path, staged: staged, columns: 100, rows: Self.diffPageRows))
    }

    func selectCommit(commit: FfiCommit) {
        selection = .commit(hash: commit.hash)
        commitDetail = CommitDetail(commit: commit)
        session?.send(command: .loadCommitMessage(hash: commit.hash))
        session?.send(command: .loadCommitFiles(hash: commit.hash))
        showCommitDiff(path: nil)
    }

    func selectCommitFile(path: String?) {
        guard commitDetail?.selectedPath != path else { return }
        showCommitDiff(path: path)
    }

    func toggleCommitDirectory(path: String) {
        session?.send(command: .toggleCommitDirectory(path: path))
    }

    private func showCommitDiff(path: String?) {
        guard let commit = commitDetail?.commit else { return }
        commitDetail?.selectedPath = path
        if let path {
            diffTitle = path
            resetDiff(key: "commit:\(commit.hash):\(path)")
            session?.send(command: .diffCommitFile(hash: commit.hash, path: path, columns: 100, rows: Self.diffPageRows))
        } else {
            diffTitle = "\(commit.shortHash) — \(commit.subject)"
            resetDiff(key: "commit:\(commit.hash)")
            session?.send(command: .diffCommit(hash: commit.hash, columns: 100, rows: Self.diffPageRows))
        }
    }

    func readMoreDiff() {
        guard !diffDone else { return }
        diffRowsWanted = diffRows.count + Int(Self.diffPageRows) * 4
        session?.send(command: .readDiff(rows: UInt32(diffRowsWanted)))
    }

    private func resetDiff(key: String) {
        activeDiffKey = key
        diffRowsByIndex = [:]
        diffRows = []
        diffDone = false
        // As many as the bridge's first read for a request.
        diffRowsWanted = Int(Self.diffPageRows) * 4
    }

    fileprivate func apply(_ event: FfiEvent) {
        switch event {
        case .refreshed(let snapshot):
            self.snapshot = snapshot
            statusMessage = nil
        case .started(let action):
            statusMessage = action
        case .staged(let warnings):
            if !warnings.isEmpty {
                statusMessage = warnings.joined(separator: "; ")
            }
        case .stagedAll(let failure), .committed(_, let failure):
            if let failure {
                errorMessage = failure
            }
        case .branchDone(_, let failure):
            if let failure {
                errorMessage = String(describing: failure)
            }
        case .rendered(let update):
            for row in update.rows {
                diffRowsByIndex[row.index] = row
            }
            diffRows = diffRowsByIndex.keys.sorted().compactMap { diffRowsByIndex[$0] }
            diffDone = update.done
        case .renderNotice(let message):
            statusMessage = message
        case .commitMessageLoaded(let hash, let message):
            guard commitDetail?.commit.hash == hash else { return }
            commitDetail?.message = message
        case .commitFilesLoaded(let files):
            guard commitDetail?.commit.hash == files.hash else { return }
            commitDetail?.files = files
        case .failed(let message):
            errorMessage = message
        }
    }
}

private final class ListenerBridge: SessionListener, @unchecked Sendable {
    private weak var model: PoorgitModel?

    init(model: PoorgitModel) {
        self.model = model
    }

    func onEvent(event: FfiEvent) {
        Task { @MainActor [weak self] in
            self?.model?.apply(event)
        }
    }
}
