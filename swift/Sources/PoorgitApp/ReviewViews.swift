import AppKit
import SwiftUI

struct PullRequestRow: View {
    let pullRequest: FfiPullRequest

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "arrow.triangle.pull")
                .foregroundStyle(pullRequest.isDraft ? Color.secondary : .green)
                .frame(width: 16)
            VStack(alignment: .leading, spacing: 1) {
                Text(pullRequest.title)
                    .lineLimit(1)
                Text("#\(String(pullRequest.number)) · \(pullRequest.author.nameOrGhost)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            if pullRequest.pending > 0 {
                Text("\(pullRequest.pending)")
                    .font(.caption.monospacedDigit())
                    .padding(.horizontal, 5)
                    .background(.yellow.opacity(0.3), in: Capsule())
                    .help("Comments pending in your review")
            }
            ChecksIcon(checks: pullRequest.checks)
        }
        .padding(.vertical, 2)
        .help(pullRequest.title)
    }
}

private struct ChecksIcon: View {
    let checks: Checks?

    var body: some View {
        switch checks {
        case .success: icon("checkmark.circle.fill", .green, "Checks passed")
        case .failure, .error: icon("xmark.circle.fill", .red, "Checks failed")
        case .pending, .expected: icon("circle.dotted", .orange, "Checks are running")
        case nil: EmptyView()
        }
    }

    private func icon(_ name: String, _ color: Color, _ help: String) -> some View {
        Image(systemName: name)
            .foregroundStyle(color)
            .help(help)
    }
}

struct PullRequestView: View {
    @Bindable var model: PoorgitModel
    let detail: PullRequestDetail
    @State private var isSubmitting = false

    var body: some View {
        header
        switch detail.tab {
        case .files:
            HSplitView {
                CommitFilesView(
                    files: detail.files,
                    selectedPath: detail.selectedPath,
                    onSelect: model.selectPullRequestFile,
                    onToggleDirectory: model.toggleCommitDirectory,
                    onMarkViewed: model.markViewed,
                    fillsHeight: true
                )
                .frame(minWidth: 300, idealWidth: 340, maxWidth: 520, maxHeight: .infinity)
                DiffView(model: model)
                    .frame(minWidth: 420, maxWidth: .infinity, maxHeight: .infinity)
                    .layoutPriority(1)
            }
        case .conversation:
            ConversationView(model: model, detail: detail)
        }
    }

    private var header: some View {
        let pullRequest = detail.pullRequest
        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(pullRequest.title)
                    .font(.title3.weight(.semibold))
                    .lineLimit(2)
                    .textSelection(.enabled)
                Text("#\(String(pullRequest.number))")
                    .font(.title3)
                    .foregroundStyle(.secondary)
                Spacer()
                if let url = URL(string: pullRequest.url) {
                    Link("Open in Browser", destination: url)
                }
                Button(submitTitle) { isSubmitting = true }
                    .popover(isPresented: $isSubmitting, arrowEdge: .bottom) {
                        SubmitReview(model: model, isPresented: $isSubmitting)
                    }
            }
            HStack(spacing: 16) {
                Label(pullRequest.author.nameOrGhost, systemImage: "person.crop.circle.fill")
                Label(pullRequest.headBranch, systemImage: "arrow.triangle.branch")
                    .textSelection(.enabled)
                if pullRequest.isDraft {
                    Text("Draft")
                }
                ChecksIcon(checks: pullRequest.checks)
                Spacer()
                Picker("Show", selection: Binding(
                    get: { detail.tab },
                    set: { model.pullRequestDetail?.tab = $0 }
                )) {
                    Text("Files").tag(PullRequestDetail.Tab.files)
                    Text(conversationTitle).tag(PullRequestDetail.Tab.conversation)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
            }
            .font(.callout)
            .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 16)
        .padding(.top, 12)
        .padding(.bottom, 8)
    }

    private var submitTitle: String {
        let pending = detail.pullRequest.pending
        return pending > 0 ? "Submit Review (\(pending))…" : "Submit Review…"
    }

    private var conversationTitle: String {
        guard let threads = detail.threads else { return "Conversation" }
        return "Conversation (\(threads.count + detail.remarks.count))"
    }
}

private struct SubmitReview: View {
    let model: PoorgitModel
    @Binding var isPresented: Bool
    @State private var verdict = Verdict.comment
    @State private var summary = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("Verdict", selection: $verdict) {
                Text("Comment").tag(Verdict.comment)
                Text("Approve").tag(Verdict.approve)
                Text("Request Changes").tag(Verdict.requestChanges)
            }
            .pickerStyle(.radioGroup)
            .labelsHidden()
            CommentEditor(text: $summary, placeholder: "Summary")
            if let failure = model.sendingFailure {
                FailureText(failure)
            }
            HStack {
                Text("Everyone who can see the pull request will see this.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button("Submit") { model.submitReview(verdict: verdict, summary: summary) }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.sending != nil || (verdict == .requestChanges && summary.isBlank))
            }
        }
        .padding(16)
        .frame(width: 420)
        .onAppear { model.sendingFailure = nil }
        .onChange(of: model.sending) { before, now in
            if before == .submission, now == nil, model.sendingFailure == nil {
                isPresented = false
            }
        }
    }
}

/// The description, what was said on the pull request as a whole, then each thread under its
/// code, those whose lines have changed since included.
private struct ConversationView: View {
    let model: PoorgitModel
    let detail: PullRequestDetail

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                if detail.pullRequest.body.isBlank {
                    Text("No description")
                        .foregroundStyle(.secondary)
                } else {
                    MarkdownText(detail.pullRequest.body)
                }
                ForEach(Array(detail.remarks.enumerated()), id: \.offset) { _, remark in
                    VStack(alignment: .leading, spacing: 6) {
                        CommentByline(author: remark.author, created: remark.created) {
                            if let verdict = remark.kind.verdict {
                                Text(verdict)
                            }
                        }
                        if !remark.body.isBlank {
                            MarkdownText(remark.body)
                        }
                    }
                    .card()
                }
                if let threads = detail.threads {
                    ForEach(threads, id: \.id) { thread in
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text(thread.place)
                                    .font(.system(.callout, design: .monospaced))
                                if thread.isOutdated {
                                    Text("Outdated")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                } else {
                                    Button("Show in Diff") { model.goTo(thread: thread) }
                                        .buttonStyle(.link)
                                }
                            }
                            CodeExcerpt(lines: thread.code)
                            ThreadCard(model: model, thread: thread)
                        }
                    }
                } else {
                    ProgressView()
                        .controlSize(.small)
                }
            }
            .frame(maxWidth: 820, alignment: .leading)
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

private struct CodeExcerpt: View {
    let lines: [String]

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                Text(line)
                    .font(Font(CellStyle.font))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 8)
                    .background(background(line))
            }
        }
        .textSelection(.enabled)
    }

    private func background(_ line: String) -> Color {
        switch line.first {
        case "+": .green.opacity(0.13)
        case "-": .red.opacity(0.13)
        default: .clear
        }
    }
}

/// A thread's comments, with a reply to it or an agent to address it.
struct ThreadCard: View {
    @Bindable var model: PoorgitModel
    let thread: FfiThread
    /// Whether it is open or closed against what its state has it, as a resolved one is closed.
    @State private var isFlipped = false

    private var isExpanded: Bool { (thread.state != .resolved) != isFlipped }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if isExpanded {
                ForEach(thread.comments, id: \.id) { comment in
                    VStack(alignment: .leading, spacing: 4) {
                        CommentByline(author: comment.author, created: comment.created) {
                            if comment.isPending {
                                Text("Pending")
                                    .foregroundStyle(.yellow)
                                Button("Delete", role: .destructive) { model.deleteComment(id: comment.id) }
                                    .buttonStyle(.link)
                                    .disabled(model.sending != nil)
                            }
                        }
                        MarkdownText(comment.body)
                    }
                }
                replyArea
            }
            if thread.state == .resolved {
                Button(isExpanded ? "Hide resolved comment" : "Show resolved comment by \(firstAuthor)") {
                    isFlipped.toggle()
                }
                .buttonStyle(.link)
                .font(.caption)
            }
        }
        .card(border: thread.state.color)
    }

    private var firstAuthor: String {
        (thread.comments.first?.author ?? "").nameOrGhost
    }

    @ViewBuilder
    private var replyArea: some View {
        if model.replies[thread.id] != nil {
            CommentEditor(
                text: Binding(
                    get: { model.replies[thread.id] ?? "" },
                    set: { model.replies[thread.id] = $0 }
                ),
                placeholder: "Reply, or say what the agent should do"
            )
            if let failure = model.sendingFailure {
                FailureText(failure)
            }
            HStack {
                Button("Cancel") { model.replies[thread.id] = nil }
                    .keyboardShortcut(.cancelAction)
                Spacer()
                AgentButton(model: model) { model.sendToAgent(thread: thread.id) }
                Button("Add Reply to Review") { model.reply(to: thread.id) }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.sending != nil || model.replies[thread.id]?.isBlank != false)
            }
        } else {
            HStack {
                Button("Reply…") {
                    model.sendingFailure = nil
                    model.replies[thread.id] = ""
                }
                Spacer()
                AgentButton(model: model) { model.sendToAgent(thread: thread.id) }
            }
            .controlSize(.small)
        }
    }
}

/// Where a comment on the rows selected is written, for the review or an agent.
struct CommentComposer: View {
    @Bindable var model: PoorgitModel

    private var isReview: Bool { model.pullRequestDetail != nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(place)
                .font(.caption)
                .foregroundStyle(.secondary)
            CommentEditor(
                text: Binding(
                    get: { model.draft?.text ?? "" },
                    set: { model.draft?.text = $0 }
                ),
                placeholder: isReview ? "Comment for the review, or for an agent" : "Comment for an agent"
            )
            if let failure = model.sendingFailure {
                FailureText(failure)
            }
            HStack {
                Button("Cancel") { model.draft = nil }
                    .keyboardShortcut(.cancelAction)
                Spacer()
                if isReview {
                    AgentButton(model: model, action: model.sendDraftToAgent)
                        .disabled(isBlank)
                    Button("Add to Review", action: model.addToReview)
                        .buttonStyle(.borderedProminent)
                        .keyboardShortcut(.return, modifiers: .command)
                        .disabled(model.sending != nil || isBlank)
                } else {
                    AgentButton(model: model, action: model.sendDraftToAgent)
                        .keyboardShortcut(.return, modifiers: .command)
                        .disabled(isBlank)
                }
            }
        }
        .card(border: .accentColor)
    }

    private var isBlank: Bool { model.draft?.text.isBlank != false }

    /// The lines it is on, such as `a.rs, lines 3–5`.
    private var place: String {
        guard let rows = model.draft?.rows else { return "" }
        let places = rows.compactMap(model.place(ofRow:))
        guard let path = places.first?.path else { return "" }
        guard places.allSatisfy({ $0.path == path }) else { return "Several files" }
        let lines = places.filter { $0.kind != .hunkHeader }.compactMap { $0.newLine ?? $0.oldLine }
        guard let first = lines.min(), let last = lines.max() else {
            return places.first?.newLine.map { "\(path), the hunk at line \($0)" } ?? path
        }
        return first == last ? "\(path), line \(first)" : "\(path), lines \(first)–\(last)"
    }
}

/// Gives something to the agent chosen, or chooses another.
private struct AgentButton: View {
    let model: PoorgitModel
    let action: () -> Void

    var body: some View {
        HStack(spacing: 2) {
            Button(action: action) {
                Label(title, systemImage: "sparkles")
                    .lineLimit(1)
            }
            .disabled(model.agent == nil || model.sending != nil)
            Menu {
                ForEach(Self.places, id: \.title) { place in
                    let agents = (model.agents ?? []).filter { place.places.contains($0.place) }
                    if !agents.isEmpty {
                        Section(place.title) {
                            ForEach(agents, id: \.id) { agent in
                                Button(label(agent)) { model.chooseAgent(agent) }
                            }
                        }
                    }
                }
                if model.agents?.isEmpty == true {
                    Text("No agents are running")
                }
                ForEach(model.agentProblems, id: \.self) { Text($0) }
                Divider()
                Button("Look Again", action: model.findAgents)
            } label: {
                EmptyView()
            }
            .menuStyle(.borderlessButton)
            .frame(width: 18)
            .help("Choose an agent")
        }
    }

    private static let places: [(title: String, places: [AgentPlace])] = [
        ("In This Repository", [.worktree, .otherWorktree]),
        ("Nearby", [.nearby]),
        ("Elsewhere", [.elsewhere]),
    ]

    private var title: String {
        guard let agent = model.agent else { return "Choose an Agent" }
        return "Send to \(agent.name)"
    }

    private func label(_ agent: FfiAgent) -> String {
        var notes = [String]()
        if agent.place != .worktree { notes.append("in \(agent.folder)") }
        if let status = agent.status { notes.append(status) }
        if agent.isPastedTo { notes.append("typed, you press Return") }
        return notes.isEmpty ? agent.name : "\(agent.name) (\(notes.joined(separator: ", ")))"
    }
}

/// A pull request file's viewed mark, as GitHub's checkbox.
struct ViewedToggle: View {
    /// `nil` until it is loaded.
    let state: ViewedState?
    let onChange: (Bool) -> Void

    var body: some View {
        Button {
            onChange(state != .viewed)
        } label: {
            switch state {
            case .viewed:
                Image(systemName: "checkmark.circle.fill")
                    .foregroundStyle(.green)
            case .changedSince:
                Image(systemName: "circle.dotted.circle")
                    .foregroundStyle(.orange)
            case .unviewed, nil:
                Image(systemName: "circle")
                    .foregroundStyle(.tertiary)
            }
        }
        .buttonStyle(.plain)
        .disabled(state == nil)
        .help(help)
        .accessibilityLabel(help)
    }

    private var help: String {
        switch state {
        case .viewed: "Viewed. Click to take the mark off."
        case .changedSince: "Changed since you viewed it. Click to mark it as viewed."
        case .unviewed: "Mark as viewed"
        case nil: "Loading"
        }
    }
}

private struct CommentEditor: View {
    @Binding var text: String
    let placeholder: String
    @FocusState private var isFocused: Bool

    var body: some View {
        TextEditor(text: $text)
            .font(.body)
            .scrollContentBackground(.hidden)
            .focused($isFocused)
            .frame(height: 76)
            .padding(6)
            .overlay(alignment: .topLeading) {
                if text.isEmpty {
                    Text(placeholder)
                        .foregroundStyle(.tertiary)
                        .padding(.horizontal, 11)
                        .padding(.vertical, 6)
                        .allowsHitTesting(false)
                }
            }
            .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 6))
            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.separator))
            .onAppear { isFocused = true }
    }
}

private struct CommentByline<Notes: View>: View {
    let author: String
    let created: Int64
    @ViewBuilder var notes: Notes

    var body: some View {
        let date = Date(timeIntervalSince1970: TimeInterval(created))
        HStack(spacing: 8) {
            Text(author.nameOrGhost)
                .fontWeight(.semibold)
            Text(date, format: .relative(presentation: .named))
                .foregroundStyle(.secondary)
                .help(date.formatted(.dateTime))
            notes
        }
        .font(.callout)
    }
}

private struct FailureText: View {
    let failure: String

    init(_ failure: String) {
        self.failure = failure
    }

    var body: some View {
        Label(failure, systemImage: "exclamationmark.triangle.fill")
            .font(.callout)
            .foregroundStyle(.red)
            .textSelection(.enabled)
    }
}

private extension View {
    func card(border: Color = Color(nsColor: .separatorColor)) -> some View {
        padding(12)
            .frame(maxWidth: 820, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(border.opacity(0.6)))
    }
}

private extension String {
    /// A deleted account's comments have no author.
    var nameOrGhost: String { isEmpty ? "ghost" : self }
}

private extension RemarkKind {
    var verdict: String? {
        switch self {
        case .approved: "Approved"
        case .changesRequested: "Requested changes"
        case .dismissed: "Dismissed"
        case .comment, .commented: nil
        }
    }
}

extension ThreadState {
    var color: Color {
        switch self {
        case .pending: .yellow
        case .open: .blue
        case .resolved: .gray
        }
    }

    /// Which matters most where several are on a line, as the core orders them.
    var priority: Int {
        switch self {
        case .resolved: 0
        case .open: 1
        case .pending: 2
        }
    }
}
