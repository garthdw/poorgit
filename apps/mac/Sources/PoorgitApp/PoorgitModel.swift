import AppKit
import Foundation
import Observation

enum Selection: Hashable {
    /// Every file's staged changes, or else their unstaged ones.
    case files(staged: Bool)
    case file(path: Data)
    case commit(hash: String)
    case branch(name: String)
    case pullRequest(id: String)

    /// Whether it is of uncommitted changes.
    var isUncommitted: Bool {
        switch self {
        case .files, .file: true
        case .commit, .branch, .pullRequest: false
        }
    }
}

struct CommitDetail {
    let commit: FfiCommit
    var message: String?
}

struct BranchDetail {
    let name: String
    /// How it compares with the main branch it came from, once compared.
    var comparison: FfiBranchComparison?
    /// Whether it was compared and has no main branch to compare with.
    var hasNoMain = false
}

struct PullRequestDetail {
    enum Tab {
        case conversation, files
    }

    var pullRequest: FfiPullRequest
    var tab = Tab.conversation
    /// The commits its diff is between, once they are fetched.
    var range: (mergeBase: String, head: String)?
    /// How many lines it adds and deletes, once counted.
    var lineCounts: FfiLineCounts?
    /// `nil` until they are loaded.
    var threads: [FfiThread]?
    var remarks: [FfiRemark] = []
}

/// What is on its way to a review or an agent, one at a time.
enum Sending: Equatable {
    case comment
    case reply(thread: String)
    case deletion(comment: String)
    case submission
}

/// One repository, as opening another starts afresh with a model of its own.
@Observable
@MainActor
final class PoorgitModel {
    let repoPath: String
    /// Shown while nothing is selected.
    private(set) var readme: Readme?
    var snapshot: FfiSnapshot?
    private(set) var diffSections: [DiffSection] = []
    var diffTitle: String = ""
    private(set) var diffDone: Bool = true
    /// How many lines the diff adds and deletes, once counted, if it is between commits.
    private(set) var diffLineCounts: FfiLineCounts?
    /// Whether rows asked for are still to come, rather than waiting to be scrolled to.
    var diffLoading: Bool { !diffDone && diffRows.count < diffRowsWanted }
    /// The names of the renderers to choose from, besides git's own diff.
    private(set) var renderers: [String] = []
    /// The ways to lay out files: by dependency too if a renderer gives an order to read them in.
    private(set) var layouts: [Layout] = [.tree, .flat]
    /// The index of the one that draws diffs, or `nil` for git's own, which the app styles.
    private(set) var renderer: Int?
    /// Where the pull request's threads are in the diff shown.
    private(set) var threadRows: [FfiThreadRows] = []
    /// The rows under each heading of the diff shown, as its renderer has them.
    private var headedRows: [FfiHeadedRows] = []
    /// A row to scroll to, once it is there.
    var scrollTarget: Int?
    /// Where to put a row at once, for a diff drawn again to stay on the lines being read.
    var rowToKeep: RowOnScreen?
    var statusMessage: String?
    var errorMessage: String?
    var selection: Selection?
    var commitDetail: CommitDetail?
    var branchDetail: BranchDetail?
    /// The files that the commit, branch or pull request shown changes, once loaded.
    private(set) var changedFiles: FfiCommitFiles?
    /// Whether viewed marks are still being sent.
    private(set) var isSendingViewedMarks = false
    /// The one whose diff is shown, or `nil` for all of them.
    private(set) var selectedChange: Data?
    /// Whether the diffs of the commit, branch or pull request shown have its generated files too.
    private(set) var showsGenerated = false
    var pullRequests: [FfiPullRequest]?
    /// Why there are no pull requests to list.
    var pullRequestsProblem: String?
    /// The remotes to choose from, if which one pull requests go into isn't known.
    var baseRemotes: [String] = []
    var pullRequestDetail: PullRequestDetail?
    /// The rows of the diff that a comment is being written on. Apart from its text, for typing not
    /// to draw the diff again.
    private(set) var commentRows: ClosedRange<Int>?
    var commentText = ""
    /// The replies being written, by their threads.
    var replies: [String: String] = [:]
    private(set) var sending: Sending?
    /// What was sent last and why it failed, if it did.
    private var sendingFailure: (what: Sending, why: String)?
    private(set) var agents: FfiAgents?
    /// The agent comments were given to last, or the likeliest one.
    private(set) var agentID: String?
    var agent: FfiAgent? { agents?.all.first { $0.id == agentID } }
    var commitSummary: String = ""
    private(set) var isCommitting = false
    /// How many lanes the commit graph takes, its widest row's at most, so wide histories leave
    /// room for the subjects.
    private(set) var graphLanes = 1

    /// The rows of a diff shown at once, which the core reads four times over before waiting.
    private static let diffPageRows: UInt16 = 40

    /// How many rows are read of a diff before the view nears them, so that one of generated files
    /// doesn't fill the memory or keep the app busy: each update goes through all the rows read.
    private static let readAheadRows = 100_000

    /// How many rows are read again of a diff whose files have changed before it takes the place of
    /// the one shown, at most, so that an edit shows without a noticeable wait.
    private static let readAgainRows = 10_000

    /// The only slot of the bridge's diffs, as one is shown at a time.
    private static let diffSlot: UInt32 = 0

    private var diffRowsWanted = 0
    /// What the bridge keeps the files and review of: what was shown last, while uncommitted changes
    /// are shown too, for its directories to be as they were left.
    private var openChanges: ChangesOf?
    /// The commit to select once every commit is loaded, as it wasn't among those loaded.
    private var pendingCommitHash: String?
    private var session: CoreSession?
    /// Whether the diff of the file selected is of its staged changes.
    private var isFileStaged = false
    /// Whether the diff shown was to be redrawn while a comment held it.
    private var isOutdated = false
    /// The rows clicked while the diff was being redrawn, to comment on if they are still the same.
    private var rowsToComment: ClosedRange<Int>?
    private var diffRows: [FfiDiffRow] = []
    private var styledRows: [DiffRow] = []
    /// The rows of a diff drawn again, until there are enough to put in place of those shown.
    private var redrawnRows: [FfiDiffRow]?
    private(set) var diffID: UInt32 = 0
    /// Not observed, as scrolling draws nothing from it.
    @ObservationIgnored var isDiffAtTop = true
    @ObservationIgnored let rowFrames = RowFrames()
    @ObservationIgnored let viewTop = ViewTop()
    /// Whether the rows last asked for are still to be shown.
    private(set) var isRendering = false
    /// Whether the files may have changed since the diff being drawn was asked for.
    private var changedWhileRendering = false
    private var diffCommand: ((FfiDiffView) -> FfiCommand)?
    /// How wide the diff's view is, in characters.
    private var diffColumns: UInt16 = 100
    /// The thread to scroll to once its rows are read.
    private var threadWanted: String?

    /// Whether git's own diff is shown, which the app styles itself.
    var isNativeDiff: Bool { renderer == nil }

    init(repoPath: String) throws {
        self.repoPath = repoPath
        readme = Readme(repositoryAt: repoPath)
        statusMessage = "Opening \(repoPath)…"
        let isDark = NSApplication.shared.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        let session = try CoreSession.open(
            repoPath: repoPath,
            sequenceEditor: Bundle.main.path(forAuxiliaryExecutable: "poorgit-sequence-editor"),
            isDark: isDark,
            listener: ListenerBridge(model: self)
        )
        self.session = session
        // The process ends without waiting for the marks that are held back to be sent.
        NotificationCenter.default.addObserver(
            forName: NSApplication.willTerminateNotification, object: nil, queue: nil
        ) { [weak session] _ in
            session?.finishViewedMarks()
        }
        renderers = session.renderers()
        if session.canOrderFiles() {
            layouts.append(.ordered)
        }
        renderer = renderers.isEmpty ? nil : 0
        session.send(command: .refresh)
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

    /// Lays out the files with uncommitted changes.
    func layOutFiles(_ layout: Layout) {
        session?.send(command: .layOutFiles(layout: layout))
    }

    /// Lays out the files of the commit, branch or pull request shown, and of those shown next.
    func layOutCommitFiles(_ layout: Layout) {
        let reorders = (changedFiles?.layout == .ordered) != (layout == .ordered)
        session?.send(command: .layOutCommitFiles(layout: layout))
        if reorders, selectedChange == nil {
            redrawDiff()
        }
    }

    func toggleDirectory(path: Data) {
        session?.send(command: .toggleDirectory(path: path))
    }

    func checkoutBranch(name: String) {
        session?.send(command: .branch(op: .checkout(.checkout(name))))
    }

    func commit() {
        let summary = commitSummary.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !summary.isEmpty, !isCommitting else { return }
        isCommitting = true
        session?.send(command: .commit(op: .commit(summary: summary, description: "", skipHooks: false)))
    }

    /// Shows every file's staged changes, or else their unstaged ones.
    func selectFiles(staged: Bool) {
        selection = .files(staged: staged)
        closeDetails()
        showDiff(title: snapshot?.files.title(staged: staged) ?? "") { .diffFiles(staged: staged, view: $0) }
    }

    /// Redraws the uncommitted changes shown if they are outdated, or shows those that took their
    /// place: staging a file, or all of them, moves its changes to the other side.
    private func refreshUncommitted(isOutdated: Bool = true) {
        guard !holdsDiff, let files = snapshot?.files else { return }
        switch selection {
        case .files(let staged):
            if !files.sides.contains(staged), let side = files.sides.first {
                selectFiles(staged: side)
            } else {
                diffTitle = files.title(staged: staged)
                if isOutdated { redrawChangedFiles() }
            }
        case .file(let path):
            if let row = files.row(showing: path) {
                if row.path != path || row.showsStaged != isFileStaged {
                    selectFile(row)
                } else if isOutdated {
                    redrawChangedFiles()
                }
            } else {
                selection = nil
                closeDetails()
                clearDiff()
            }
        case .commit, .branch, .pullRequest, nil:
            break
        }
    }

    /// Whether the diff has to stay as it is, for a comment to be on the rows it was started on. What
    /// was put off is done once it ends.
    private var holdsDiff: Bool {
        let holds = commentRows != nil || sending != nil
        isOutdated = isOutdated || holds
        return holds
    }

    private func catchUp() {
        guard isOutdated, !holdsDiff else { return }
        isOutdated = false
        if selection?.isUncommitted == true {
            refreshUncommitted()
        } else {
            redrawDiff()
        }
    }

    /// Shows the file's unstaged changes, or its staged ones if they are all it has.
    func selectFile(_ row: FfiFileRow) {
        let staged = row.showsStaged
        selection = .file(path: row.path)
        isFileStaged = staged
        closeDetails()
        showDiff(title: staged ? "\(row.displayPath) (staged)" : row.displayPath) { .diffFile(path: row.path, staged: staged, view: $0) }
    }

    func selectCommit(commit: FfiCommit) {
        selection = .commit(hash: commit.hash)
        closeDetails()
        commitDetail = CommitDetail(commit: commit)
        session?.send(command: .loadCommitMessage(hash: commit.hash))
        open(.commit(hash: commit.hash))
        session?.send(command: .loadCommitFiles(hash: commit.hash))
        session?.send(command: .loadCommitLineCounts(hash: commit.hash))
        showChanges(path: nil)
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

    func toggleCommitDirectory(path: Data) {
        guard let openChanges else { return }
        session?.send(command: .toggleCommitDirectory(of: openChanges, path: path))
    }

    /// Has the bridge forget the changes shown before those of `changes`, which are to be loaded.
    private func open(_ changes: ChangesOf) {
        if let openChanges, openChanges != changes {
            session?.send(command: .closeChanges(of: openChanges))
        }
        openChanges = changes
    }

    /// Shows local branch `name`'s changes since it split from its main branch, once compared.
    func selectBranch(name: String) {
        selection = .branch(name: name)
        closeDetails()
        branchDetail = BranchDetail(name: name)
        clearDiff()
        diffDone = false
        open(.branch(name: name))
        session?.send(command: .compareBranch(name: name))
    }

    /// The commits that the changes shown are between, once known.
    private var changes: (parent: String?, hash: String)? {
        if let commit = commitDetail?.commit {
            return (commit.parents.first, commit.hash)
        }
        if let comparison = branchDetail?.comparison {
            return (comparison.mergeBase, comparison.tip)
        }
        return pullRequestDetail?.range.map { ($0.mergeBase, $0.head) }
    }

    /// Shows the diff of `path`, of the changed files, or of all of them for `nil`.
    func selectChange(path: Data?) {
        guard selectedChange != path else { return }
        showChanges(path: path)
    }

    private func showChanges(path: Data?) {
        guard let openChanges, let (parent, hash) = changes else { return }
        selectedChange = path
        if let path {
            let title = changedFiles?.rows.first { $0.path == path }?.displayPath ?? ""
            showDiff(title: title) { .diffCommitFile(of: openChanges, hash: hash, path: path, view: $0) }
        } else {
            showDiff(title: "All changes") { .diffCommit(of: openChanges, hash: hash, parent: parent, view: $0) }
        }
    }

    func showGenerated(_ shows: Bool) {
        guard showsGenerated != shows else { return }
        showsGenerated = shows
        // No count follows if every file is left out.
        pullRequestDetail?.lineCounts = nil
        showChanges(path: selectedChange)
    }

    private func applyComparison(branch: String, comparison: FfiBranchComparison?) {
        guard let detail = branchDetail, detail.name == branch else { return }
        branchDetail?.comparison = comparison
        branchDetail?.hasNoMain = comparison == nil
        changedFiles = comparison?.files
        guard let comparison else {
            clearDiff()
            return
        }
        // A refresh compares again, which needs a new diff only if either end moved.
        let previous = detail.comparison
        guard previous?.tip != comparison.tip || previous?.mergeBase != comparison.mergeBase else { return }
        let path = selectedChange.flatMap { path in
            comparison.files.rows.contains { $0.path == path } ? path : nil
        }
        showChanges(path: path)
    }

    func readMoreDiff() {
        guard !diffDone else { return }
        diffRowsWanted = max(diffRowsWanted, diffRows.count + Int(Self.diffPageRows) * 4)
        sendReadDiff()
    }

    /// Reads on through the diff, so that the scroll bar shows how long it is.
    private func readAhead() {
        guard !diffDone, !diffLoading, diffRows.count < Self.readAheadRows else { return }
        diffRowsWanted = diffRows.count * 2
        sendReadDiff()
    }

    private func sendReadDiff() {
        session?.send(command: .readDiff(slot: Self.diffSlot, rows: UInt32(diffRowsWanted)))
    }

    private func closeDetails() {
        commitDetail = nil
        branchDetail = nil
        pullRequestDetail = nil
        changedFiles = nil
        isSendingViewedMarks = false
        selectedChange = nil
        showsGenerated = false
        replies = [:]
        pendingCommitHash = nil
    }

    /// Shows the diff that `command` asks for, in place of any other.
    private func showDiff(title: String, _ command: @escaping (FfiDiffView) -> FfiCommand) {
        clearDiff()
        diffTitle = title
        diffCommand = command
        diffDone = false
        diffRowsWanted = Int(Self.diffPageRows) * 4
        requestDiff()
    }

    private func requestDiff() {
        guard let diffCommand else { return }
        diffID += 1
        isRendering = true
        changedWhileRendering = false
        let view = FfiDiffView(
            slot: Self.diffSlot,
            id: diffID,
            renderer: renderer.map(UInt32.init),
            columns: diffColumns,
            rows: Self.diffPageRows,
            rowsWanted: UInt32(diffRowsWanted),
            hidesGenerated: showsGenerated ? nil : "choose Show Generated to show them"
        )
        session?.send(command: diffCommand(view))
    }

    /// Draws the diff shown again, keeping its rows until the new ones are read, so that it
    /// doesn't flash or scroll away.
    private func redrawDiff() {
        guard diffCommand != nil, !holdsDiff else { return }
        redrawnRows = []
        let onScreen = isDiffAtTop ? 0 : (rowFrames.middleRow ?? 0)
        diffRowsWanted = max(min(diffRowsWanted, Self.readAgainRows), onScreen + Int(Self.diffPageRows) * 4)
        requestDiff()
    }

    /// Draws the diff again, once the one being drawn is shown: starting over each time would never
    /// show files that keep changing.
    private func redrawChangedFiles() {
        if isRendering {
            changedWhileRendering = true
        } else {
            redrawDiff()
        }
    }

    private func finishRendering() {
        isRendering = false
        if changedWhileRendering {
            changedWhileRendering = false
            redrawDiff()
        }
    }

    /// Has the row in the middle of the view, or the nearest that `rows` still have, stay where it
    /// is on screen as they take the place of those shown. At the top, what is added there shows.
    private func keepPlace(in rows: [FfiDiffRow]) {
        guard !isDiffAtTop, let middle = rowFrames.middleRow, let kept = nearestKeptRow(
            before: diffRows.map(\.toFind), after: rows.map(\.toFind), row: UInt32(middle), hasGutter: !isNativeDiff
        ) else { return }
        rowToKeep = rowFrames.place(of: Int(kept.before), for: Int(kept.after))
    }

    private func clearDiff() {
        isRendering = false
        changedWhileRendering = false
        rowToKeep = nil
        // The ID is of no diff asked for, so that what is still to come of the last is dropped.
        diffID += 1
        diffCommand = nil
        diffRows = []
        styledRows = []
        redrawnRows = nil
        diffSections = []
        threadRows = []
        headedRows = []
        scrollTarget = nil
        threadWanted = nil
        if commentRows != nil, !commentText.isBlank {
            statusMessage = "Your comment is kept. Pick the lines it is on again."
        }
        commentRows = nil
        rowsToComment = nil
        isOutdated = false
        diffDone = true
        diffLineCounts = nil
        diffTitle = ""
        session?.send(command: .stopDiff(slot: Self.diffSlot))
    }

    private func applyRendered(_ update: FfiDiffUpdate) {
        guard update.id == diffID else { return }
        let isRedrawn = redrawnRows != nil
        var rows = redrawnRows ?? diffRows
        rows.replaceSubrange(min(Int(update.from), rows.count)..., with: update.rows)
        if redrawnRows != nil {
            redrawnRows = rows
            guard update.done || rows.count >= diffRowsWanted else { return }
            redrawnRows = nil
        }
        diffDone = update.done
        let clicked = rowsToComment.map { diffRows[$0] }
        let unchanged = rows.indices.first { $0 >= diffRows.count || rows[$0] != diffRows[$0] } ?? rows.count
        if unchanged < max(rows.count, diffRows.count) {
            if isRedrawn {
                keepPlace(in: rows)
            }
            diffRows = rows
            // Styling every row again with each update would take ever longer as a diff is read.
            styledRows.replaceSubrange(
                unchanged...,
                with: rows[unchanged...].map { DiffRow($0, isNative: isNativeDiff) }
            )
            diffSections = DiffSection.sections(of: styledRows, isNative: isNativeDiff)
        }
        if headedRows != update.headed {
            headedRows = update.headed
        }
        if let wanted = rowsToComment {
            rowsToComment = nil
            if clicked == rows.dropFirst(wanted.lowerBound).prefix(wanted.count) {
                startComment(on: wanted)
            } else {
                statusMessage = "The lines have changed. Pick those to comment on again."
            }
        }
        placeThreads(update.threads)
        if isRendering, update.done || rows.count >= diffRowsWanted {
            finishRendering()
        }
        // Each refresh has another drawn again, which would have the scroll bar start over.
        if update.isSettled {
            readAhead()
        }
    }

    func place(ofRow row: Int) -> FfiRowPlace? {
        diffRows.indices.contains(row) ? diffRows[row].place : nil
    }

    /// Draws diffs with the renderer at `index`, or as git's own.
    func useRenderer(_ index: Int?) {
        guard renderer != index else { return }
        renderer = index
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
        open(.pullRequest(id: id))
        session?.send(command: .openPullRequest(id: id))
        findAgents()
    }

    func markViewed(path: Data, viewed: Bool) {
        guard let id = pullRequestDetail?.pullRequest.id else { return }
        session?.send(command: .markViewed(pullRequest: id, path: path, viewed: viewed, goesOn: false))
    }

    /// Shows the lines that `thread` is on, in the whole diff.
    func goTo(thread: FfiThread) {
        pullRequestDetail?.tab = .files
        if !showsGenerated, changedFiles?.generatedPaths.contains(thread.path) == true {
            showsGenerated = true
            showChanges(path: nil)
        } else {
            selectChange(path: nil)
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

    /// The row heading the entity that `row` is in, unless it is `row` itself.
    func heading(above row: Int) -> DiffRow? {
        let headed = headedRows.first { ($0.firstRow...$0.lastRow).contains(UInt32(row)) }
        guard let heading = headed.map({ Int($0.heading) }), heading < row, heading < styledRows.count else {
            return nil
        }
        return styledRows[heading]
    }

    // MARK: Comments

    /// Starts a comment on `rows`, or moves the one being written there.
    func startComment(on rows: ClosedRange<Int>) {
        // Once sent, the comment closes.
        guard sending != .comment else { return }
        guard redrawnRows == nil else {
            rowsToComment = rows
            return
        }
        commentRows = rows
        forgetFailure(of: .comment)
        if agents == nil {
            findAgents()
        }
    }

    func cancelComment() {
        commentRows = nil
        commentText = ""
        catchUp()
    }

    func addToReview() {
        guard let commentRows, sending == nil, !commentText.isBlank else { return }
        send(.comment, .commentInReview(
            slot: Self.diffSlot,
            firstRow: UInt32(commentRows.lowerBound),
            lastRow: UInt32(commentRows.upperBound),
            body: commentText
        ))
    }

    func startReply(to thread: String) {
        replies[thread] = ""
        forgetFailure(of: .reply(thread: thread))
    }

    func cancelReply(to thread: String) {
        replies[thread] = nil
        forgetFailure(of: .reply(thread: thread))
    }

    func reply(to thread: String) {
        guard let id = pullRequestDetail?.pullRequest.id, let text = replies[thread], sending == nil, !text.isBlank
        else { return }
        send(.reply(thread: thread), .replyToThread(pullRequest: id, thread: thread, body: text))
    }

    func deleteComment(id: String) {
        guard let pullRequest = pullRequestDetail?.pullRequest.id, sending == nil else { return }
        send(.deletion(comment: id), .deleteReviewComment(pullRequest: pullRequest, id: id))
    }

    func submitReview(verdict: Verdict, summary: String) {
        guard let id = pullRequestDetail?.pullRequest.id, sending == nil else { return }
        send(.submission, .submitReview(pullRequest: id, verdict: verdict, summary: summary))
    }

    /// Why `what` couldn't be sent, if it was the last to be.
    func failure(of what: Sending) -> String? {
        sendingFailure?.what == what ? sendingFailure?.why : nil
    }

    func forgetFailure(of what: Sending) {
        if sendingFailure?.what == what {
            sendingFailure = nil
        }
    }

    private func send(_ what: Sending, _ command: FfiCommand) {
        sending = what
        sendingFailure = nil
        session?.send(command: command)
    }

    private func sent(failure: String?) {
        guard let sent = sending else { return }
        sending = nil
        defer { catchUp() }
        if let failure {
            sendingFailure = (sent, failure)
            return
        }
        switch sent {
        case .comment:
            commentRows = nil
            commentText = ""
        case .reply(let thread): replies[thread] = nil
        case .deletion, .submission: break
        }
    }

    // MARK: Agents

    func findAgents() {
        session?.send(command: .findAgents)
    }

    func chooseAgent(_ agent: FfiAgent) {
        agentID = agent.id
    }

    func sendCommentToAgent() {
        guard let commentRows, let agent, sending == nil, !commentText.isBlank else { return }
        send(.comment, .sendToAgent(
            agent: agent.id,
            slot: Self.diffSlot,
            target: .rows(first: UInt32(commentRows.lowerBound), last: UInt32(commentRows.upperBound)),
            text: commentText
        ))
    }

    /// Gives an agent a thread's comments to address, after what is written as a reply to it.
    func sendToAgent(thread: String) {
        guard let agent, sending == nil else { return }
        send(.reply(thread: thread), .sendToAgent(
            agent: agent.id,
            slot: Self.diffSlot,
            target: .thread(id: thread),
            text: replies[thread] ?? ""
        ))
    }

    private func applyPullRequests(_ loaded: [FfiPullRequest], problem: String?) {
        pullRequestsProblem = problem
        guard problem == nil else { return }
        pullRequests = loaded
        guard let now = loaded.first(where: { $0.id == pullRequestDetail?.pullRequest.id })
        else { return }
        pullRequestDetail?.pullRequest = now
    }

    private func applyReady(id: String, head: String, mergeBase: String) {
        guard let detail = pullRequestDetail, detail.pullRequest.id == id else { return }
        guard detail.range?.head != head || detail.range?.mergeBase != mergeBase else { return }
        pullRequestDetail?.range = (mergeBase, head)
        showChanges(path: nil)
    }

    func apply(_ event: FfiEvent) {
        switch event {
        case .refreshedUnchanged:
            if selection?.isUncommitted == true {
                refreshUncommitted(isOutdated: false)
            }
        case .diffOutdated(let id):
            if id == diffID, !holdsDiff {
                redrawChangedFiles()
            }
        case .refreshed(let snapshot):
            self.snapshot = snapshot
            statusMessage = nil
            if pullRequests == nil, pullRequestsProblem == nil {
                loadPullRequests()
            }
            if selection?.isUncommitted == true {
                refreshUncommitted(isOutdated: false)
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
                    closeDetails()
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
            let mayReorder = files.layout == .ordered || snapshot?.files.layout == .ordered
            snapshot?.files = files
            switch selection {
            case .file(let path) where !files.rows.contains(where: { $0.path == path }):
                refreshUncommitted()
            case .files where mayReorder:
                refreshUncommitted()
            default:
                break
            }
        case .started(let action):
            statusMessage = action
        // A command's own event ends what `started` said, as a refresh that changes nothing isn't
        // sent.
        case .staged(let warnings):
            statusMessage = warnings.isEmpty ? nil : warnings.joined(separator: "; ")
        case .stagedAll(let failure):
            statusMessage = nil
            if let failure {
                errorMessage = failure
            }
        case .committed(_, let failure):
            statusMessage = nil
            isCommitting = false
            if let failure {
                errorMessage = failure
            } else {
                commitSummary = ""
            }
        case .cancelled(let message, let cancelsCommit):
            if cancelsCommit {
                isCommitting = false
            }
            // It follows the failure that caused it, which may still be shown.
            errorMessage = [errorMessage, message].compactMap { $0 }.joined(separator: "\n\n")
        case .branchDone(_, let failure):
            statusMessage = nil
            if let failure {
                errorMessage = describeBranchFailure(failure: failure)
            }
        case .rendered(let update):
            applyRendered(update)
        case .diffLinesCounted(let id, let counts, let whole):
            if id == diffID {
                diffLineCounts = counts
                pullRequestDetail?.lineCounts = whole
            }
        case .renderNotice(let message):
            statusMessage = message
        case .diffOrderReady(let id):
            // Drawing it again would move what is being read or commented on.
            let isUntouched = isDiffAtTop && threadWanted == nil && scrollTarget == nil
                && commentRows == nil && rowsToComment == nil
            if id == diffID, isUntouched {
                redrawDiff()
            }
        case .commitMessageLoaded(let hash, let message):
            guard commitDetail?.commit.hash == hash else { return }
            commitDetail?.message = message
        case .commitFilesLoaded(let files):
            if files.of == openChanges, changes?.hash == files.hash {
                changedFiles = files
            }
        case .branchCompared(let branch, let comparison):
            applyComparison(branch: branch, comparison: comparison)
        // This and the next follow the choice of a base repository, which has no event of its own.
        case .pullRequestsLoaded(let loaded, let problem):
            statusMessage = nil
            applyPullRequests(loaded, problem: problem)
        case .baseRemoteNeeded(let remotes):
            statusMessage = nil
            baseRemotes = remotes
        // The app always shows all changes, which start from the merge base.
        case .pullRequestReady(let id, let head, let start, since: _, choices: _):
            applyReady(id: id, head: head, mergeBase: start)
        case .threadsLoaded(let id, let threads, let remarks, let rows):
            guard pullRequestDetail?.pullRequest.id == id else { return }
            pullRequestDetail?.threads = threads
            pullRequestDetail?.remarks = remarks
            placeThreads(rows.first { $0.diff == diffID }?.rows ?? [])
        case .viewedMarksChanged(let id, let isSending, let failure):
            if pullRequestDetail?.pullRequest.id == id {
                isSendingViewedMarks = isSending
            }
            if let failure {
                errorMessage = failure
            }
        case .nextToView, .credentialRequested, .changesOffered:
            break // The app doesn't ask for these yet.
        case .reviewChanged(done: _, let failure):
            sent(failure: failure)
        case .agentsFound(let agents):
            self.agents = agents
            if agent == nil {
                agentID = agents.likeliest
            }
        case .sentToAgent(let to, let isPasted, let failure):
            sent(failure: failure)
            if failure == nil {
                statusMessage = isPasted ? "Typed into \(to). Press Return there to send it." : "Sent to \(to)"
            }
        case .failed(let what, let message):
            if what == .diff(id: diffID) {
                redrawnRows = nil
                finishRendering()
            }
            statusMessage = nil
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
