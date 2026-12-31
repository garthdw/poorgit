import Foundation
import SwiftUI
import Testing
@testable import PoorgitApp

@MainActor
struct PoorgitModelTests {
    @Test func aFailureShowsOnlyWhereItBelongs() throws {
        let model = try PoorgitModel(repoPath: repository())
        model.pullRequestDetail = PullRequestDetail(pullRequest: pullRequest(id: "PR"))
        model.startReply(to: "first")
        model.startReply(to: "second")
        model.replies["first"] = "Agreed"
        model.reply(to: "first")
        model.apply(.reviewChanged(done: nil, failure: "Refused"))
        #expect(model.failure(of: .reply(thread: "first")) == "Refused")
        #expect(model.failure(of: .reply(thread: "second")) == nil)
        #expect(model.failure(of: .comment) == nil)
        #expect(model.replies["first"] == "Agreed")

        model.startReply(to: "second")
        #expect(model.failure(of: .reply(thread: "first")) == "Refused")
        model.cancelReply(to: "first")
        #expect(model.failure(of: .reply(thread: "first")) == nil)
    }

    @Test func aFailedDeletionIsOfItsComment() throws {
        let model = try PoorgitModel(repoPath: repository())
        model.pullRequestDetail = PullRequestDetail(pullRequest: pullRequest(id: "PR"))
        model.deleteComment(id: "comment")
        model.apply(.reviewChanged(done: nil, failure: "Refused"))
        #expect(model.failure(of: .deletion(comment: "comment")) == "Refused")
        #expect(model.failure(of: .deletion(comment: "another")) == nil)
        #expect(model.sending == nil)
    }

    @Test func viewedMarksAreBeingSentUntilTheyAreMadeOrFail() throws {
        let model = try PoorgitModel(repoPath: repository())
        model.pullRequestDetail = PullRequestDetail(pullRequest: pullRequest(id: "PR"))
        model.apply(.viewedMarksChanged(pullRequest: "PR", isSending: true, failure: nil))
        #expect(model.isSendingViewedMarks)
        model.apply(.viewedMarksChanged(pullRequest: "another", isSending: false, failure: nil))
        #expect(model.isSendingViewedMarks)
        model.apply(.viewedMarksChanged(pullRequest: "PR", isSending: false, failure: "Refused"))
        #expect(!model.isSendingViewedMarks)
        #expect(model.errorMessage == "Refused")
    }

    @Test func aFailedCommitKeepsItsSummary() throws {
        let model = try PoorgitModel(repoPath: repository())
        model.commitSummary = "Add a"
        model.commit()
        let op = CommitOp.commit(summary: "Add a", description: "", skipHooks: false)
        model.apply(.committed(op: op, failure: "The hook refused"))
        #expect(model.commitSummary == "Add a")
        model.commit()
        model.apply(.committed(op: op, failure: nil))
        #expect(model.commitSummary.isEmpty)
    }

    @Test func whatStartedIsNoLongerSaidOnceItEnds() throws {
        let model = try PoorgitModel(repoPath: repository())
        let ends: [FfiEvent] = [
            .failed(of: nil, message: "Refused"),
            .pullRequestsLoaded(pullRequests: [], problem: nil),
            .baseRemoteNeeded(remotes: ["origin"]),
        ]
        for end in ends {
            model.apply(.started(action: "Select base repository for pull requests"))
            #expect(model.statusMessage != nil)
            model.apply(end)
            #expect(model.statusMessage == nil, "\(end)")
        }
    }

    @Test func aCancelledCommitCanBeMadeAgain() throws {
        let model = try PoorgitModel(repoPath: repository())
        model.commitSummary = "Add a"
        model.commit()
        #expect(model.isCommitting)
        model.apply(.stagedAll(failure: "It failed"))
        model.apply(.cancelled(message: "Cancelled", cancelsCommit: true))
        #expect(!model.isCommitting)
        #expect(model.commitSummary == "Add a")
        #expect(model.errorMessage == "It failed\n\nCancelled")
    }

    @Test func aFileStaysShownAsItIsStagedAndGoesOnceCommitted() async throws {
        let folder = try repository(files: ["a": "one\n"])
        let model = try await opened(folder)
        model.selectFile(try #require(model.snapshot?.files.rows.first))
        try await wait { model.isDrawn && model.text.contains("one") }

        model.toggleStaged(path: Data("a".utf8))
        try await wait { model.diffTitle == "a (staged)" && model.isDrawn }
        #expect(model.text.contains("one"))

        try git(["commit", "--quiet", "--message", "Add a"], in: folder)
        model.refresh()
        try await wait { model.selection == nil }
        #expect(model.errorMessage == nil)
        #expect(model.diffSections.isEmpty)
    }

    @Test func aFolderOutsideGitIsNotOpened() throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "poorgit-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        #expect(throws: FfiError.self) { try PoorgitModel(repoPath: folder.path) }
    }

    @Test func aRefusedCheckoutSaysWhy() throws {
        let model = try PoorgitModel(repoPath: repository())
        model.apply(.branchDone(op: .checkout(.checkout("topic")), failure: .losing([.overwritten(["a", "b"])])))
        #expect(model.errorMessage == "It would discard the following for good.\n\n- overwritten, with no copy in git: a, b")
    }

    @Test func collapsingAFolderSelectsItInPlaceOfItsFile() async throws {
        let model = try await opened(repository(files: ["src/a": "one\n", "src/b": "two\n"]))
        let file = try #require(model.snapshot?.files.rows.first { !$0.isDir })
        model.selectFile(file)
        model.toggleDirectory(path: Data("src".utf8))
        try await wait { model.selection == .file(path: Data("src".utf8)) }
        try await wait { model.isDrawn }
        #expect(model.text.contains("two"))
        #expect(model.errorMessage == nil)
    }

    @Test func aStagedFolderShowsItsStagedChanges() async throws {
        let folder = try repository(files: ["src/a": "one\n", "src/b": "two\n"])
        try git(["add", "."], in: folder)
        let model = try await opened(folder)
        model.selectFile(try #require(model.snapshot?.files.rows.first { $0.isDir }))
        try await wait { model.isDrawn }
        #expect(model.text.contains("two"))
    }

    @Test func aCommentBeingWrittenOutlastsARefresh() async throws {
        let folder = try repository(files: ["a": "one\n"])
        let model = try await opened(folder)
        model.selectFiles(staged: false)
        try await wait { model.isDrawn && model.text.contains("one") }
        model.startComment(on: 2...2)
        model.commentText = "Why?"
        try git(["add", "."], in: folder)
        model.refresh()
        try await wait { model.snapshot?.files.sides == [true] }
        #expect(model.commentRows == 2...2)
        #expect(model.commentText == "Why?")

        model.cancelComment()
        #expect(model.selection == .files(staged: true), "caught up once it is closed")
    }

    @Test func aCommentWhoseDiffIsReplacedIsThereForTheNextLines() async throws {
        let model = try await opened(repository(files: ["a": "one\n"]))
        model.selectFiles(staged: false)
        try await wait { model.isDrawn }
        model.startComment(on: 2...2)
        model.commentText = "Why?"
        model.useRenderer(model.renderer == nil ? 0 : nil)
        #expect(model.commentRows == nil)
        model.startComment(on: 1...1)
        #expect(model.commentText == "Why?")
        model.cancelComment()
        model.startComment(on: 1...1)
        #expect(model.commentText.isEmpty)
    }

    @Test func aCommentStartsOnTheLinesClickedThoughTheyAreBeingRedrawn() async throws {
        let folder = try repository(files: ["a": "one\ntwo\n"])
        let model = try await opened(folder)
        model.useRenderer(nil)
        model.selectFiles(staged: false)
        try await wait { model.isDrawn && model.text.contains("two") }
        let row = try #require(model.rows.first { $0.text.contains("two") }).id

        try "new\none\ntwo\n".write(toFile: folder + "/a", atomically: true, encoding: .utf8)
        model.apply(.diffOutdated(id: model.diffID))
        model.startComment(on: row...row)
        try await wait { model.text.contains("new") }
        #expect(model.commentRows == nil, "the row is another line now")

        model.apply(.diffOutdated(id: model.diffID))
        model.startComment(on: row...row)
        try await wait { model.commentRows == row...row }
    }

    @Test func aRefusedCommentCanBeSentAgain() async throws {
        let model = try await opened(repository(files: ["a": "one\n"]))
        model.selectFiles(staged: false)
        try await wait { model.isDrawn }
        model.startComment(on: 2...2)
        model.commentText = "Why?"
        model.addToReview()
        try await wait { model.sending == nil }
        #expect(model.failure(of: .comment) != nil)
        #expect(model.commentRows == 2...2)
    }

    @Test func aDiffIsPutInOrderUnlessItIsBeingRead() async throws {
        let model = try await opened(repository(files: ["a": "one\n"]))
        model.selectFiles(staged: false)
        try await wait { model.isDrawn }
        let shown = model.diffID
        model.apply(.diffOrderReady(id: shown - 1))
        #expect(model.diffID == shown, "of an earlier diff")
        model.isDiffAtTop = false
        model.apply(.diffOrderReady(id: shown))
        #expect(model.diffID == shown, "scrolled")
        model.isDiffAtTop = true
        model.startComment(on: 2...2)
        model.apply(.diffOrderReady(id: shown))
        #expect(model.diffID == shown, "commented on")
        model.cancelComment()
        model.apply(.diffOrderReady(id: shown))
        #expect(model.diffID == shown + 1)
        try await wait { model.isDrawn && model.text.contains("one") }
    }

    @Test func aCommitsDiffIsReadWithoutScrollingAndItsLinesAreCounted() async throws {
        let lines = (1...3000).map { "line \($0)\n" }.joined()
        let folder = try repository(files: ["a": lines, "b": "one\n"])
        try git(["add", "."], in: folder)
        try git(["commit", "--quiet", "--message", "Add a"], in: folder)
        let model = try await opened(folder)
        model.useRenderer(nil)
        model.selectCommit(commit: try #require(model.snapshot?.commits.first))
        try await wait { model.isDrawn }
        try await wait { model.changedFiles != nil && model.diffLineCounts?.added == 3001 }

        model.selectChange(path: Data("b".utf8))
        try await wait { model.isDrawn && model.diffLineCounts?.added == 1 }
        #expect(model.diffLineCounts?.deleted == 0)

        model.selectFiles(staged: false)
        #expect(model.diffLineCounts == nil)
    }

    @Test func generatedFilesAreLeftOutUntilAskedForAndForTheNextCommit() async throws {
        let folder = try repository(files: ["a": "one\n", "Cargo.lock": "locked\n"])
        try git(["add", "."], in: folder)
        try git(["commit", "--quiet", "--message", "Add a"], in: folder)
        let model = try await opened(folder)
        model.useRenderer(nil)
        let commit = try #require(model.snapshot?.commits.first)
        model.selectCommit(commit: commit)
        try await wait { model.isDrawn && model.changedFiles != nil && model.diffLineCounts?.added == 1 }
        #expect(model.changedFiles?.generatedPaths == ["Cargo.lock"])
        #expect(model.text.contains("Generated files not shown"))
        #expect(model.text.contains("one"))
        #expect(!model.text.contains("locked"))

        model.showGenerated(true)
        try await wait { model.isDrawn && model.diffLineCounts?.added == 2 }
        #expect(model.text.contains("locked"))
        #expect(!model.text.contains("Generated files not shown"))

        model.selectChange(path: Data("Cargo.lock".utf8))
        model.showGenerated(false)
        try await wait { model.isDrawn }
        #expect(!model.text.contains("locked"))
        #expect(model.selectedChange == Data("Cargo.lock".utf8))
        #expect(model.diffLineCounts == nil)

        model.showGenerated(true)
        model.selectCommit(commit: commit)
        #expect(!model.showsGenerated)
    }

    @Test func goingToACommentOnAGeneratedFileShowsIt() async throws {
        let folder = try repository(files: ["a": "one\n", "Cargo.lock": "locked\n"])
        try git(["add", "."], in: folder)
        try git(["commit", "--quiet", "--message", "Add a"], in: folder)
        let model = try await opened(folder)
        model.useRenderer(nil)
        model.selectCommit(commit: try #require(model.snapshot?.commits.first))
        try await wait { model.isDrawn && model.changedFiles != nil }

        model.goTo(thread: thread(on: "a"))
        #expect(!model.showsGenerated)
        model.goTo(thread: thread(on: "Cargo.lock"))
        #expect(model.showsGenerated)
        try await wait { model.isDrawn && model.text.contains("locked") }
    }

    @Test func aRefreshDrawsOnlyADiffWhoseFilesMayHaveChanged() async throws {
        let model = try await opened(repository(files: ["a": "one\n"]))
        model.selectFiles(staged: false)
        try await wait { model.isDrawn }
        let shown = model.diffID
        model.apply(.refreshedUnchanged)
        model.apply(.refreshed(snapshot: try #require(model.snapshot)))
        model.apply(.diffOutdated(id: shown - 1))
        #expect(model.diffID == shown)
        model.apply(.diffOutdated(id: shown))
        #expect(model.diffID == shown + 1)
    }

    @Test func aRefreshDoesNotStartADiffOverWhileItIsBeingDrawn() async throws {
        let folder = try repository(files: ["a": "one\n"])
        let model = try await opened(folder)
        model.useRenderer(nil)
        model.selectFiles(staged: false)
        try await wait { model.isDrawn }
        let shown = model.diffID
        model.apply(.diffOutdated(id: model.diffID))
        try "one\ntwo\n".write(toFile: folder + "/a", atomically: true, encoding: .utf8)
        model.apply(.diffOutdated(id: model.diffID))
        model.apply(.diffOutdated(id: model.diffID))
        #expect(model.diffID == shown + 1, "a slow renderer would never finish")
        try await wait { model.text.contains("two") }
        #expect(model.diffID == shown + 2, "drawn once more, for what changed meanwhile")
    }

    @Test func theLinesReadStayInPlaceAsOthersAreAddedAboveThem() async throws {
        let lines = (1...100).map { "line \($0)\n" }.joined()
        let folder = try repository(files: ["a": lines])
        let model = try await opened(folder)
        model.useRenderer(nil)
        model.selectFiles(staged: false)
        try await wait { model.isDrawn }
        let middle = try #require(model.rows.first { $0.text == "line 50" }).id
        model.isDiffAtTop = false
        model.rowFrames.viewHeight = 420
        for row in middle - 10...middle + 10 {
            model.rowFrames.byRow[row] = CGRect(x: 0, y: (row - middle + 10) * 20, width: 100, height: 20)
        }

        try ("new\nnewer\n" + lines).write(toFile: folder + "/a", atomically: true, encoding: .utf8)
        model.apply(.diffOutdated(id: model.diffID))
        try await wait { model.text.contains("newer") }
        #expect(model.rowToKeep == RowOnScreen(row: middle + 2, anchor: UnitPoint(x: 0, y: 0.5)))

        model.rowToKeep = nil
        model.isDiffAtTop = true
        try ("newest\n" + lines).write(toFile: folder + "/a", atomically: true, encoding: .utf8)
        model.apply(.diffOutdated(id: model.diffID))
        try await wait { model.text.contains("newest") }
        #expect(model.rowToKeep == nil, "what is added at the top shows")
    }

    @Test func aHeadingIsAboveTheRowsOfItsEntityOnly() async throws {
        let model = try await opened(repository(files: ["a": "one\n"]))
        model.useRenderer(nil)
        model.selectFiles(staged: false)
        try await wait { model.isDrawn }
        let rows = ["a", "heading", "one", "two", ""].enumerated().map { index, text in
            let style = FfiStyle(
                fg: .default, bg: .default, bold: false, italic: false, faint: false, inverse: false,
                strikethrough: false, underline: false
            )
            let line = FfiDiffLine(spans: [FfiSpan(text: text, style: style, link: nil)], restStyle: nil)
            return FfiDiffRow(index: UInt32(index), lines: [line], place: nil)
        }
        model.apply(.rendered(update: FfiDiffUpdate(
            id: model.diffID, from: 0, rows: rows, done: true, isSettled: true, threads: [],
            headed: [FfiHeadedRows(heading: 1, firstRow: 1, lastRow: 3)]
        )))
        #expect((0...5).map { model.heading(above: $0)?.id } == [nil, nil, 1, 1, nil, nil])

        model.selectFiles(staged: true)
        #expect(model.heading(above: 2) == nil, "of the diff before")
    }

    @Test func uncommittedChangesAreReadWithoutScrolling() async throws {
        let lines = (1...3000).map { "line \($0)\n" }.joined()
        let model = try await opened(repository(files: ["a": lines]))
        model.useRenderer(nil)
        model.selectFiles(staged: false)
        try await wait { model.isDrawn && model.text.contains("line 3000") }
    }

    @Test func aLongDiffIsRedrawnAsFarAsItWasRead() async throws {
        let lines = String(repeating: "line\n", count: 1000)
        let folder = try repository(files: ["a": lines])
        let model = try await opened(folder)
        model.useRenderer(nil)
        model.selectFiles(staged: false)
        while !model.diffDone {
            let read = model.rows.count
            model.readMoreDiff()
            try await wait { model.diffDone || model.rows.count > read }
        }
        try ("changed\n" + lines).write(toFile: folder + "/a", atomically: true, encoding: .utf8)
        model.apply(.diffOutdated(id: model.diffID))
        try await wait { model.text.contains("changed") }
    }
}

private extension PoorgitModel {
    /// Whether all of the diff shows, with none to take its place on the way.
    var isDrawn: Bool { diffDone && !isRendering }
    var rows: [DiffRow] { diffSections.flatMap(\.rows) }
    var text: String { rows.map(\.text).joined(separator: "\n") }
}

private extension DiffRow {
    var text: String { lines.map { String($0.text.characters) }.joined() }
}

private func pullRequest(id: String) -> FfiPullRequest {
    FfiPullRequest(
        id: id, number: 1, title: "", author: "", body: "", headBranch: "", baseBranch: "", head: "", url: "",
        isDraft: false, checks: nil, hasConflicts: false, autoMerge: false, basedOn: nil, stack: nil,
        place: FfiListPlace(indent: 0, isBased: false, on: nil, rail: nil), pending: 0
    )
}

private func thread(on path: String) -> FfiThread {
    FfiThread(id: path, path: path, place: "\(path) R1", state: .open, isOutdated: false, code: [], comments: [])
}

@MainActor
private func opened(_ folder: String) async throws -> PoorgitModel {
    let model = try PoorgitModel(repoPath: folder)
    try await wait { model.snapshot != nil }
    return model
}

@MainActor
private func wait(until condition: () -> Bool) async throws {
    let end = ContinuousClock.now + .seconds(5)
    while !condition(), ContinuousClock.now < end {
        try await Task.sleep(for: .milliseconds(10))
    }
    try #require(condition())
}

@Test func htmlCommentsAreLeftOut() {
    #expect("<!-- What changes,\nand why. -->\n\n<!-- Checks -->\n".withoutHTMLComments.isBlank)
    #expect("a <!-- b --> c".withoutHTMLComments == "a  c")
    #expect("a <!-- b".withoutHTMLComments == "a <!-- b")
}

private func repository(files: [String: String] = [:]) throws -> String {
    let folder = FileManager.default.temporaryDirectory.appending(path: "poorgit-\(UUID().uuidString)").path
    try FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true)
    try git(["init", "--quiet"], in: folder)
    for (path, text) in files {
        let file = URL(fileURLWithPath: folder).appending(path: path)
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: file, atomically: true, encoding: .utf8)
    }
    return folder
}

private func git(_ arguments: [String], in folder: String) throws {
    let isolated = ["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgSign=false"]
    let git = try Process.run(
        URL(fileURLWithPath: "/usr/bin/env"),
        arguments: ["git", "-C", folder] + isolated + arguments
    )
    git.waitUntilExit()
    try #require(git.terminationStatus == 0)
}
