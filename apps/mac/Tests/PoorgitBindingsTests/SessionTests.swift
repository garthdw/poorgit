import Foundation
import PoorgitBindings
import Testing

/// What only a call from Swift checks: that the generated bindings match the library, and that
/// commands, events, errors and paths cross between them. The bridge's logic is tested in Rust.
@Suite(.timeLimit(.minutes(1)))
struct SessionTests {
    /// Keeps the git and poorgit settings of whoever runs the tests out of them.
    private static let isolated: Void = {
        setenv("GIT_CONFIG_GLOBAL", "/dev/null", 1)
        setenv("GIT_CONFIG_NOSYSTEM", "1", 1)
        setenv("XDG_CONFIG_HOME", "/nonexistent", 1)
    }()

    init() {
        Self.isolated
    }

    private func open(_ path: String, listener: Listener) throws -> CoreSession {
        try CoreSession.open(repoPath: path, sequenceEditor: nil, isDark: true, listener: listener)
    }

    @Test
    func stagesAndDiffsAFile() async throws {
        let repository = try ScratchRepository()
        let name = "日本語 file.txt"
        try repository.write("hello\n", to: name)

        let (events, listener) = Listener.make()
        let session = try open(repository.path, listener: listener)
        session.send(command: .refresh)
        var iterator = events.makeAsyncIterator()

        let untracked = try await iterator.first { $0.row(named: name) }
        #expect(untracked.path == Data(name.utf8))
        #expect(untracked.hasUnstagedChanges)

        session.send(command: .toggleStaged(path: untracked.path))
        let staged = try await iterator.first { event in
            event.row(named: name).flatMap { $0.hasStagedChanges ? $0 : nil }
        }
        #expect(!staged.hasUnstagedChanges)

        let view = FfiDiffView(
            slot: 0, id: 7, renderer: nil, columns: 80, rows: 40, rowsWanted: 40, hidesGenerated: nil
        )
        session.send(command: .diffFile(path: staged.path, staged: true, view: view))
        _ = try await iterator.first { event in
            guard case .rendered(let update) = event, update.id == view.id else { return nil as FfiSpan? }
            let spans = update.rows.flatMap(\.lines).flatMap(\.spans)
            return spans.first { $0.text.contains("hello") }
        }
    }

    @Test
    func reportsACommandThatFails() async throws {
        let repository = try ScratchRepository()
        let (events, listener) = Listener.make()
        let session = try open(repository.path, listener: listener)
        var iterator = events.makeAsyncIterator()

        session.send(command: .toggleStaged(path: Data("missing".utf8)))
        let message = try await iterator.first { event in
            if case .failed(_, let message) = event { message } else { nil }
        }
        #expect(!message.isEmpty)
    }

    @Test
    func throwsWhenThereIsNoRepository() throws {
        let (_, listener) = Listener.make()
        #expect(throws: FfiError.self) {
            try open("/nonexistent", listener: listener)
        }
    }
}

private final class Listener: SessionListener {
    private let events: AsyncStream<FfiEvent>.Continuation

    private init(events: AsyncStream<FfiEvent>.Continuation) {
        self.events = events
    }

    static func make() -> (AsyncStream<FfiEvent>, Listener) {
        let (stream, continuation) = AsyncStream.makeStream(of: FfiEvent.self)
        return (stream, Listener(events: continuation))
    }

    func onEvent(event: FfiEvent) {
        events.yield(event)
    }
}

extension AsyncStream.Iterator where Element == FfiEvent {
    /// Waits for an event that `match` finds a value in, passing over the others.
    fileprivate mutating func first<Value>(_ match: (FfiEvent) -> Value?) async throws -> Value {
        while let event = await next() {
            if let value = match(event) { return value }
        }
        throw CancellationError()
    }
}

extension FfiEvent {
    fileprivate func row(named name: String) -> FfiFileRow? {
        let files: FfiFiles
        switch self {
        case .refreshed(let snapshot): files = snapshot.files
        case .filesChanged(let changed): files = changed
        default: return nil
        }
        return files.rows.first { $0.name == name }
    }
}

private final class ScratchRepository {
    let path: String

    init() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("poorgit-bindings-\(UUID().uuidString)")
        path = folder.path
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let git = Process()
        git.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        git.arguments = ["git", "init", "--quiet", path]
        try git.run()
        git.waitUntilExit()
        try #require(git.terminationStatus == 0)
    }

    deinit {
        try? FileManager.default.removeItem(atPath: path)
    }

    func write(_ text: String, to name: String) throws {
        try Data(text.utf8).write(to: URL(fileURLWithPath: path).appendingPathComponent(name))
    }
}
