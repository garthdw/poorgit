import AppKit
import Foundation
import Observation

enum Selection: Hashable {
    case file(path: Data)
    case commit(hash: String)
    case branch(name: String)
    case pullRequest(id: String)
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

struct PullRequestDetail {
    enum Tab {
        case conversation, files
    }

    var pullRequest: FfiPullRequest
    var tab = Tab.conversation
    /// The commits its diff is between, once they are fetched.
    var range: (mergeBase: String, head: String)?
    var files: FfiCommitFiles?
    /// The file whose diff is shown, or `nil` for all of them.
    var selectedPath: Data?
    /// `nil` until they are loaded.
    var threads: [FfiThread]?
    var remarks: [FfiRemark] = []
}

/// A comment being written on rows of the diff.
struct CommentDraft: Equatable {
    var firstRow: Int
    var lastRow: Int
    var text = ""

    var rows: ClosedRange<Int> { min(firstRow, lastRow)...max(firstRow, lastRow) }
}

/// What is on its way to a review or an agent, one at a time.
enum Sending: Equatable {
    case comment
    case reply(thread: String)
    case deletion
    case submission
}

@Observable
@MainActor
final class PoorgitModel {
    var repoPath: String = ""
    /// Shown while nothing is selected.
    private(set) var readme: Readme?
    var snapshot: FfiSnapshot?
    private(set) var diffSections: [DiffSection] = []
    var diffTitle: String = ""
    private(set) var diffDone: Bool = true
    /// Whether rows asked for are still to come, rather than waiting to be scrolled to.
    var diffLoading: Bool { !diffDone && diffRows.count < diffRowsWanted }
    /// The names of the renderers to choose from, besides git's own diff.
    private(set) var renderers: [String] = []
    /// Whether a renderer gives an order to read files in.
    private(set) var canOrderFiles = false
    /// The index of the one that draws diffs, or `nil` for git's own, which the app styles.
    private(set) var renderer: Int?
    /// Where the pull request's threads are in the diff shown.
    private(set) var threadRows: [FfiThreadRows] = []
    /// A row to scroll to, once it is there.
    var scrollTarget: Int?
    var statusMessage: String?
    var errorMessage: String?
    var selection: Selection?
    var commitDetail: CommitDetail?
    var branchDetail: BranchDetail?
    var pullRequests: [FfiPullRequest]?
    /// Why there are no pull requests to list.
    var pullRequestsProblem: String?
    /// The remotes to choose from, if which one pull requests go into isn't known.
    var baseRemotes: [String] = []
    var pullRequestDetail: PullRequestDetail?
    var draft: CommentDraft?
    /// The replies being written, by their threads.
    var replies: [String: String] = [:]
    private(set) var sending: Sending?
    /// Why the last one couldn't be sent.
    var sendingFailure: String?
    private(set) var agents: [FfiAgent]?
    private(set) var agentProblems: [String] = []
    /// The agent comments were given to last, or the likeliest one.
    private(set) var agentID: String?
    var agent: FfiAgent? { agents?.first { $0.id == agentID } }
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
    private var diffRows: [FfiDiffRow] = []
    /// The rows of a diff drawn again, until there are enough to put in place of those shown.
    private var redrawnRows: [FfiDiffRow]?
    private var diffID: UInt32 = 0
    private var diffCommand: ((FfiDiffView) -> FfiCommand)?
    /// How wide the diff's view is, in characters.
    private var diffColumns: UInt16 = 100
    /// The thread to scroll to once its rows are read.
    private var threadWanted: String?

    /// Whether git's own diff is shown, which the app styles itself.
    var isNativeDiff: Bool { renderer == nil }

    func open(repoPath: String) {
        self.repoPath = repoPath
        self.readme = Readme(repositoryAt: repoPath)
        self.errorMessage = nil
        self.statusMessage = "Opening \(repoPath)…"
        clearDiff()
        self.snapshot = nil
        self.selection = nil
        closeDetails()
        self.pullRequests = nil
        self.pullRequestsProblem = nil
        self.agents = nil
        self.agentID = nil

        let bridge = ListenerBridge(model: self)
        do {
            let isDark = NSApp.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            let newSession = try CoreSession.open(repoPath: repoPath, isDark: isDark, listener: bridge)
            self.session = newSession
            renderers = newSession.renderers()
            canOrderFiles = newSession.canOrderFiles()
            renderer = renderers.isEmpty ? nil : 0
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
        readme = Readme(repositoryAt: repoPath)
        session?.send(command: .refresh)
        loadPullRequests()
        if let detail = pullRequestDetail {
            session?.send(command: .openPullRequest(id: detail.pullRequest.id))
        }
        if agents != nil {
            findAgents()
        }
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

    /// Lays out the files of the commit, branch or pull request shown, and of those shown next.
    func layOutCommitFiles(_ layout: Layout) {
        session?.send(command: .layOutCommitFiles(layout: layout))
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

    /// Shows the file's unstaged changes, or its staged ones if they are all it has.
    func selectFile(_ row: FfiFileRow) {
        let staged = row.hasStagedChanges && !row.hasUnstagedChanges
        selection = .file(path: row.path)
        closeDetails()
        showDiff(title: staged ? "\(row.displayPath) (staged)" : row.displayPath) { .diffFile(path: row.path, staged: staged, view: $0) }
    }

    func selectCommit(commit: FfiCommit) {
        selection = .commit(hash: commit.hash)
        closeDetails()
        commitDetail = CommitDetail(commit: commit)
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
        closeDetails()
        branchDetail = BranchDetail(name: name)
        clearDiff()
        diffDone = false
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
        if let path {
            let title = files?.rows.first { $0.path == path }?.displayPath ?? ""
            showDiff(title: title) { .diffCommitFile(hash: hash, path: path, view: $0) }
        } else {
            showDiff(title: "All changes") { .diffCommit(hash: hash, parent: parent, view: $0) }
        }
    }

    private func applyComparison(branch: String, comparison: FfiBranchComparison?) {
        guard let detail = branchDetail, detail.name == branch else { return }
        branchDetail?.comparison = comparison
        branchDetail?.hasNoMain = comparison == nil
        branchDetail?.files = comparison?.files
        guard let comparison else {
            clearDiff()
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

    private func closeDetails() {
        commitDetail = nil
        branchDetail = nil
        pullRequestDetail = nil
        replies = [:]
    }

    /// Shows the diff that `command` asks for, in place of any other.
    private func showDiff(title: String, _ command: @escaping (FfiDiffView) -> FfiCommand) {
        clearDiff()
        diffTitle = title
        diffCommand = command
        diffDone = false
        // As many as the bridge's first read for a request.
        diffRowsWanted = Int(Self.diffPageRows) * 4
        requestDiff()
    }

    private func requestDiff() {
        guard let diffCommand else { return }
        diffID += 1
        let view = FfiDiffView(
            id: diffID,
            renderer: renderer.map(UInt32.init),
            columns: diffColumns,
            rows: Self.diffPageRows
        )
        session?.send(command: diffCommand(view))
    }

    /// Draws the diff shown again, keeping its rows until the new ones are read, so that it
    /// doesn't flash or scroll away. A comment being written holds on to the rows it is on.
    private func redrawDiff() {
        guard diffCommand != nil, draft == nil, sending == nil else { return }
        redrawnRows = []
        requestDiff()
        session?.send(command: .readDiff(rows: UInt32(diffRowsWanted)))
    }

    private func clearDiff() {
        // The ID is of no diff asked for, so that what is still to come of the last is dropped.
        diffID += 1
        diffCommand = nil
        diffRows = []
        redrawnRows = nil
        diffSections = []
        threadRows = []
        scrollTarget = nil
        draft = nil
        diffDone = true
        diffTitle = ""
        session?.send(command: .stopDiff)
    }

    private func applyRendered(_ update: FfiDiffUpdate) {
        guard update.id == diffID else { return }
        var rows = redrawnRows ?? diffRows
        rows.replaceSubrange(min(Int(update.from), rows.count)..., with: update.rows)
        if redrawnRows != nil {
            redrawnRows = rows
            guard update.done || rows.count >= diffRowsWanted else { return }
            redrawnRows = nil
        }
        diffDone = update.done
        if rows != diffRows {
            diffRows = rows
            styleRows()
        }
        placeThreads(update.threads)
    }

    private func styleRows() {
        let styled = diffRows.map { DiffRow($0, isNative: isNativeDiff) }
        diffSections = DiffSection.sections(of: styled, isNative: isNativeDiff)
    }

    func place(ofRow row: Int) -> FfiRowPlace? {
        diffRows.indices.contains(row) ? diffRows[row].place : nil
    }

    /// Draws diffs with the renderer at `index`, or as git's own.
    func useRenderer(_ index: Int?) {
        guard renderer != index else { return }
        renderer = index
        draft = nil
        if let diffCommand {
            showDiff(title: diffTitle, diffCommand)
        }
    }

    /// Takes how many characters fit across the diff, which a renderer lays it out to.
    func fitDiff(columns: Int) {
        let columns = UInt16(clamping: max(columns, 40))
        guard columns != diffColumns else { return }
        diffColumns = columns
        if !isNativeDiff {
            redrawDiff()
        }
    }

    // MARK: Pull requests

    func loadPullRequests() {
        session?.send(command: .loadPullRequests)
    }

    func setBaseRemote(_ name: String) {
        baseRemotes = []
        session?.send(command: .setBaseRemote(name: name))
    }

    func selectPullRequest(id: String) {
        guard let pullRequest = pullRequests?.first(where: { $0.id == id }) else { return }
        selection = .pullRequest(id: id)
        closeDetails()
        pullRequestDetail = PullRequestDetail(pullRequest: pullRequest)
        clearDiff()
        diffDone = false
        session?.send(command: .openPullRequest(id: id))
        findAgents()
    }

    func selectPullRequestFile(path: Data?) {
        guard pullRequestDetail?.selectedPath != path else { return }
        showPullRequestDiff(path: path)
    }

    private func showPullRequestDiff(path: Data?) {
        guard let range = pullRequestDetail?.range else { return }
        pullRequestDetail?.selectedPath = path
        showChanges(hash: range.head, parent: range.mergeBase, path: path, files: pullRequestDetail?.files)
    }

    func markViewed(path: Data, viewed: Bool) {
        session?.send(command: .markViewed(path: path, viewed: viewed))
    }

    /// Shows the lines that `thread` is on, in the whole diff.
    func goTo(thread: FfiThread) {
        pullRequestDetail?.tab = .files
        if pullRequestDetail?.selectedPath != nil {
            showPullRequestDiff(path: nil)
        }
        threadWanted = thread.id
        placeThreads(threadRows)
    }

    private func placeThreads(_ rows: [FfiThreadRows]) {
        if threadRows != rows {
            threadRows = rows
        }
        guard let wanted = threadWanted else { return }
        if let found = rows.first(where: { $0.thread == wanted }) {
            threadWanted = nil
            scrollTarget = Int(found.lastRow)
        } else if diffDone {
            threadWanted = nil
        } else if !diffLoading {
            readMoreDiff()
        }
    }

    // MARK: Comments

    /// Starts a comment on the rows from `first` to `last`, or moves the one being written there.
    func startComment(first: Int, last: Int) {
        draft = CommentDraft(firstRow: first, lastRow: last, text: draft?.text ?? "")
        sendingFailure = nil
        if agents == nil {
            findAgents()
        }
    }

    func addToReview() {
        guard let draft, sending == nil, !draft.text.isBlank else { return }
        send(.comment, .commentInReview(
            firstRow: UInt32(draft.rows.lowerBound),
            lastRow: UInt32(draft.rows.upperBound),
            body: draft.text
        ))
    }

    func reply(to thread: String) {
        guard let text = replies[thread], sending == nil, !text.isBlank else { return }
        send(.reply(thread: thread), .replyToThread(thread: thread, body: text))
    }

    func deleteComment(id: String) {
        guard sending == nil else { return }
        send(.deletion, .deleteReviewComment(id: id))
    }

    func submitReview(verdict: Verdict, summary: String) {
        guard sending == nil else { return }
        send(.submission, .submitReview(verdict: verdict, summary: summary))
    }

    private func send(_ what: Sending, _ command: FfiCommand) {
        sending = what
        sendingFailure = nil
        session?.send(command: command)
    }

    private func sent(failure: String?) {
        let sent = sending
        sending = nil
        sendingFailure = failure
        guard failure == nil else { return }
        switch sent {
        case .comment: draft = nil
        case .reply(let thread): replies[thread] = nil
        case .deletion, .submission, nil: break
        }
    }

    // MARK: Agents

    func findAgents() {
        session?.send(command: .findAgents)
    }

    func chooseAgent(_ agent: FfiAgent) {
        agentID = agent.id
    }

    func sendDraftToAgent() {
        guard let draft, let agent, sending == nil, !draft.text.isBlank else { return }
        send(.comment, .sendToAgent(
            agent: agent.id,
            target: .rows(first: UInt32(draft.rows.lowerBound), last: UInt32(draft.rows.upperBound)),
            text: draft.text
        ))
    }

    /// Gives an agent a thread's comments to address, after what is written as a reply to it.
    func sendToAgent(thread: String) {
        guard let agent, sending == nil else { return }
        send(.reply(thread: thread), .sendToAgent(
            agent: agent.id,
            target: .thread(id: thread),
            text: replies[thread] ?? ""
        ))
    }

    private func applyPullRequests(_ loaded: [FfiPullRequest], problem: String?) {
        pullRequestsProblem = problem
        guard problem == nil else { return }
        pullRequests = loaded
        guard let detail = pullRequestDetail,
              let now = loaded.first(where: { $0.id == detail.pullRequest.id })
        else { return }
        pullRequestDetail?.pullRequest = now
        if now.head != detail.pullRequest.head {
            session?.send(command: .openPullRequest(id: now.id))
        }
    }

    private func applyReady(id: String, head: String, mergeBase: String) {
        guard let detail = pullRequestDetail, detail.pullRequest.id == id else { return }
        guard detail.range?.head != head || detail.range?.mergeBase != mergeBase else { return }
        pullRequestDetail?.range = (mergeBase, head)
        showPullRequestDiff(path: nil)
    }

    fileprivate func apply(_ event: FfiEvent) {
        switch event {
        case .refreshedUnchanged:
            if case .file = selection {
                redrawDiff()
            }
        case .refreshed(let snapshot):
            self.snapshot = snapshot
            statusMessage = nil
            if pullRequests == nil, pullRequestsProblem == nil {
                loadPullRequests()
            }
            if case .file = selection {
                redrawDiff()
            }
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
            applyRendered(update)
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
            if pullRequestDetail?.range?.head == files.hash {
                pullRequestDetail?.files = files
            }
        case .branchCompared(let branch, let comparison):
            applyComparison(branch: branch, comparison: comparison)
        case .pullRequestsLoaded(let loaded, let problem):
            applyPullRequests(loaded, problem: problem)
        case .baseRemoteNeeded(let remotes):
            baseRemotes = remotes
        case .pullRequestReady(let id, let head, let mergeBase):
            applyReady(id: id, head: head, mergeBase: mergeBase)
        case .threadsLoaded(let id, let threads, let remarks, let rows):
            guard pullRequestDetail?.pullRequest.id == id else { return }
            pullRequestDetail?.threads = threads
            pullRequestDetail?.remarks = remarks
            placeThreads(rows)
        case .reviewChanged(let failure):
            sent(failure: failure)
        case .agentsFound(let agents, let problems):
            self.agents = agents
            agentProblems = problems
            if agent == nil {
                // One elsewhere may have nothing to do with the repository, so it isn't assumed.
                agentID = agents.first { [.worktree, .otherWorktree].contains($0.place) }?.id
            }
        case .sentToAgent(let to, let isPasted, let failure):
            sent(failure: failure)
            if failure == nil {
                statusMessage = isPasted ? "Typed into \(to). Press Return there to send it." : "Sent to \(to)"
            }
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
        // The main queue keeps events in order, which tasks don't promise.
        DispatchQueue.main.async { [weak self] in
            MainActor.assumeIsolated {
                self?.model?.apply(event)
            }
        }
    }
}

extension String {
    var isBlank: Bool { allSatisfy(\.isWhitespace) }
}
