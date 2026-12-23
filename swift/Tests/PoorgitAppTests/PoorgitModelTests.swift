import Foundation
import Testing
@testable import PoorgitApp

@MainActor
struct PoorgitModelTests {
    @Test func aFailureShowsOnlyWhereItBelongs() throws {
        let model = PoorgitModel(repoPath: try repository())
        model.startReply(to: "first")
        model.startReply(to: "second")
        model.replies["first"] = "Agreed"
        model.reply(to: "first")
        model.apply(.reviewChanged(failure: "Refused"))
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
        let model = PoorgitModel(repoPath: try repository())
        model.deleteComment(id: "comment")
        model.apply(.reviewChanged(failure: "Refused"))
        #expect(model.failure(of: .deletion(comment: "comment")) == "Refused")
        #expect(model.failure(of: .deletion(comment: "another")) == nil)
        #expect(model.sending == nil)
    }
}

@Test func htmlCommentsAreLeftOut() {
    #expect("<!-- What changes,\nand why. -->\n\n<!-- Checks -->\n".withoutHTMLComments.isBlank)
    #expect("a <!-- b --> c".withoutHTMLComments == "a  c")
    #expect("a <!-- b".withoutHTMLComments == "a <!-- b")
}

private func repository() throws -> String {
    let folder = FileManager.default.temporaryDirectory.appending(path: "poorgit-\(UUID().uuidString)").path
    let git = try Process.run(URL(fileURLWithPath: "/usr/bin/env"), arguments: ["git", "init", "--quiet", folder])
    git.waitUntilExit()
    try #require(git.terminationStatus == 0)
    return folder
}
