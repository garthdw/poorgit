import AppKit
import Foundation
import Observation

enum Selection: Hashable {
    case file(path: Data, staged: Bool)
    case commit(hash: String)
    case branch(name: String)
}

struct CommitDetail {
    let commit: FfiCommit
    var message: String?
    var files: FfiCommitFiles?
    /// The file whose diff is shown, or `nil` for the whole commit.
    var selectedPath: Data?
}

struct BranchDetail {
    let name: String
    /// How it compares with the main branch it came from, once compared.
    var comparison: FfiBranchComparison?
    /// Whether it was compared and has no main branch to compare with.
    var hasNoMain = false
    var files: FfiCommitFiles?
    /// The file whose diff is shown, or `nil` for all the branch's changes.
    var selectedPath: Data?
}

@Observable
@MainActor
final class PoorgitModel {
    var repoPath: String = ""
    var snapshot: FfiSnapshot?
    var diffRows: [FfiDiffRow] = []
    var diffTitle: String = ""
    var diffDone: Bool = true
    /// Whether rows asked for are still to come, rather than waiting to be scrolled to.
    var diffLoading: Bool { !diffDone && diffRows.count < diffRowsWanted }
    var statusMessage: String?
    var errorMessage: String?
    var selection: Selection?
    var commitDetail: CommitDetail?
    var branchDetail: BranchDetail?
    var commitSummary: String = ""
    var commitDescription: String = ""
    var showTree: Bool = true
    /// How many lanes the commit graph takes, its widest row's at most, so wide histories leave
    /// room for the subjects.
    private(set) var graphLanes = 1

    /// The rows of a diff shown at once, which the core reads four times over before waiting.
    private static let diffPageRows: UInt16 = 40

    private var diffRowsWanted = 0
    /// The commit to select once every commit is loaded, as it wasn't among those loaded.
    private var pendingCommitHash: String?
    private var session: CoreSession?
    private var diffRowsByIndex: [UInt32: FfiDiffRow] = [:]

    func open(repoPath: String) {
        self.repoPath = repoPath
        self.errorMessage = nil
        self.statusMessage = "Opening \(repoPath)…"
        self.diffRows = []
        self.diffRowsByIndex = [:]
        self.snapshot = nil
        self.selection = nil
        self.commitDetail = nil
        self.branchDetail = nil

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

    func toggleStaged(path: Data) {
        session?.send(command: .toggleStaged(path: path))
    }

    func stageAll() {
        session?.send(command: .stageAll)
    }

    func toggleTreeView() {
        showTree.toggle()
        session?.send(command: .toggleTreeView)
    }

    func toggleDirectory(path: Data) {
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

    func selectFile(_ row: FfiFileRow, staged: Bool) {
        selection = .file(path: row.path, staged: staged)
        commitDetail = nil
        branchDetail = nil
        diffTitle = staged ? "\(row.displayPath) (staged)" : row.displayPath
        resetDiff()
        session?.send(command: .diffFile(path: row.path, staged: staged, columns: 100, rows: Self.diffPageRows))
    }

    func selectCommit(commit: FfiCommit) {
        selection = .commit(hash: commit.hash)
        commitDetail = CommitDetail(commit: commit)
        branchDetail = nil
        session?.send(command: .loadCommitMessage(hash: commit.hash))
        session?.send(command: .loadCommitFiles(hash: commit.hash))
        session?.send(command: .loadCommitLineCounts(hash: commit.hash))
        showCommitDiff(path: nil)
    }

    /// Selects the commit `hash`, loading every commit first if it isn't among those loaded.
    func selectCommit(hash: String) {
        if let commit = snapshot?.commits.first(where: { $0.hash == hash }) {
            selectCommit(commit: commit)
        } else if snapshot?.hasMoreCommits == true {
            pendingCommitHash = hash
            loadAllCommits()
        }
    }

    func selectCommitFile(path: Data?) {
        guard commitDetail?.selectedPath != path else { return }
        showCommitDiff(path: path)
    }

    func toggleCommitDirectory(path: Data) {
        session?.send(command: .toggleCommitDirectory(path: path))
    }

    /// Shows local branch `name`'s changes since it split from its main branch, once compared.
    func selectBranch(name: String) {
        selection = .branch(name: name)
        commitDetail = nil
        branchDetail = BranchDetail(name: name)
        diffTitle = ""
        resetDiff()
        session?.send(command: .stopDiff)
        session?.send(command: .compareBranch(name: name))
    }

    func selectBranchFile(path: Data?) {
        guard branchDetail?.selectedPath != path else { return }
        showBranchDiff(path: path)
    }

    private func showCommitDiff(path: Data?) {
        guard let commit = commitDetail?.commit else { return }
        commitDetail?.selectedPath = path
        showChanges(hash: commit.hash, parent: commit.parents.first, path: path, files: commitDetail?.files)
    }

    private func showBranchDiff(path: Data?) {
        guard let comparison = branchDetail?.comparison else { return }
        branchDetail?.selectedPath = path
        showChanges(hash: comparison.tip, parent: comparison.mergeBase, path: path, files: branchDetail?.files)
    }

    /// Diffs `path` of the files changed from `parent` to `hash`, as the bridge last loaded them,
    /// or all of them for `nil`.
    private func showChanges(hash: String, parent: String?, path: Data?, files: FfiCommitFiles?) {
        resetDiff()
        if let path {
            diffTitle = files?.rows.first { $0.path == path }?.displayPath ?? ""
            session?.send(command: .diffCommitFile(hash: hash, path: path, columns: 100, rows: Self.diffPageRows))
        } else {
            diffTitle = "All changes"
            session?.send(command: .diffCommit(hash: hash, parent: parent, columns: 100, rows: Self.diffPageRows))
        }
    }

    private func applyComparison(branch: String, comparison: FfiBranchComparison?) {
        guard let detail = branchDetail, detail.name == branch else { return }
        branchDetail?.comparison = comparison
        branchDetail?.hasNoMain = comparison == nil
        branchDetail?.files = comparison?.files
        guard let comparison else {
            diffRows = []
            diffDone = true
            return
        }
        // A refresh compares again, which needs a new diff only if either end moved.
        let previous = detail.comparison
        guard previous?.tip != comparison.tip || previous?.mergeBase != comparison.mergeBase else { return }
        let path = detail.selectedPath.flatMap { path in
            comparison.files.rows.contains { $0.path == path } ? path : nil
        }
        showBranchDiff(path: path)
    }

    func readMoreDiff() {
        guard !diffDone else { return }
        diffRowsWanted = diffRows.count + Int(Self.diffPageRows) * 4
        session?.send(command: .readDiff(rows: UInt32(diffRowsWanted)))
    }

    private func resetDiff() {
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
            let widest = snapshot.commits.lazy
                .compactMap(\.graph)
                .flatMap { row in row.pipes.flatMap { [$0.startCell, $0.endCell] } + [row.commitCell] }
                .max() ?? 0
            graphLanes = min(Int(widest) + 1, 4)
            if case .branch(let name) = selection {
                if snapshot.branches.contains(where: { $0.name == name }) {
                    session?.send(command: .compareBranch(name: name))
                } else {
                    selection = nil
                    branchDetail = nil
                }
            }
            if let hash = pendingCommitHash {
                if let commit = snapshot.commits.first(where: { $0.hash == hash }) {
                    pendingCommitHash = nil
                    selectCommit(commit: commit)
                } else if !snapshot.hasMoreCommits {
                    pendingCommitHash = nil
                }
            }
        case .filesChanged(let files):
            snapshot?.files = files
        case .started(let action):
            statusMessage = action
        // A command's own event ends what `started` said, as a refresh that changes nothing isn't
        // sent.
        case .staged(let warnings):
            statusMessage = warnings.isEmpty ? nil : warnings.joined(separator: "; ")
        case .stagedAll(let failure), .committed(_, let failure):
            statusMessage = nil
            if let failure {
                errorMessage = failure
            }
        case .branchDone(_, let failure):
            statusMessage = nil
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
            if commitDetail?.commit.hash == files.hash {
                commitDetail?.files = files
            }
            if branchDetail?.comparison?.tip == files.hash {
                branchDetail?.files = files
            }
        case .branchCompared(let branch, let comparison):
            applyComparison(branch: branch, comparison: comparison)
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
