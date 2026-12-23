import SwiftUI

struct CommitHeaderView: View {
    let detail: CommitDetail
    let onSelectParent: (String) -> Void

    var body: some View {
        let commit = detail.commit
        let date = Date(timeIntervalSince1970: TimeInterval(commit.timestamp))
        VStack(alignment: .leading, spacing: 8) {
            Text(commit.subject)
                .font(.title3.weight(.semibold))
                .lineLimit(2)
                .textSelection(.enabled)

            HStack(spacing: 16) {
                Label {
                    Text("\(commit.authorName) committed \(date, format: .relative(presentation: .named))")
                } icon: {
                    Image(systemName: "person.crop.circle.fill")
                }
                .help("\(commit.authorName) <\(commit.authorEmail)>, \(date.formatted(.dateTime))")

                Label {
                    Text(commit.shortHash)
                        .font(.system(.callout, design: .monospaced))
                } icon: {
                    Image(systemName: "smallcircle.filled.circle")
                }
                .help(commit.hash)

                if !commit.parents.isEmpty {
                    HStack(spacing: 4) {
                        Text(commit.parents.count == 1 ? "parent:" : "parents:")
                        ForEach(Array(commit.parents.enumerated()), id: \.element) { index, parent in
                            if index > 0 {
                                Text("+")
                            }
                            Button(String(parent.prefix(commit.shortHash.count))) {
                                onSelectParent(parent)
                            }
                            .buttonStyle(.link)
                            .foregroundStyle(.tint)
                            .font(.system(.callout, design: .monospaced))
                            .help("Show \(parent)")
                        }
                    }
                }

                ForEach(commit.tags, id: \.self) { tag in
                    Label(tag, systemImage: "tag")
                }
            }
            .font(.callout)
            .foregroundStyle(.secondary)
            .textSelection(.enabled)

            if let body = messageBody, !body.isEmpty {
                ScrollView {
                    Text(Self.markdown(body))
                        .font(.callout)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 140)
                .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
        .padding(.top, 12)
        .padding(.bottom, 8)
    }

    /// A message's inline Markdown, such as `code`, emphasis and links, keeping its line breaks:
    /// git messages are hard-wrapped, and block parsing would join their lines and list items.
    /// Text that isn't valid Markdown shows as it is.
    private static func markdown(_ text: String) -> AttributedString {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace
        )
        return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
    }

    /// The message after its subject line, which the header already shows.
    private var messageBody: String? {
        guard let message = detail.message else { return nil }
        guard let newline = message.firstIndex(of: "\n") else { return "" }
        return message[newline...].trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

struct BranchHeaderView: View {
    let detail: BranchDetail

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(detail.name)
                .font(.title3.weight(.semibold))
                .lineLimit(1)
                .textSelection(.enabled)

            Group {
                if let comparison = detail.comparison {
                    HStack(spacing: 16) {
                        Label(
                            "\(Self.commits(comparison.ahead)) ahead of \(comparison.main)",
                            systemImage: "arrow.up"
                        )
                        Label("\(Self.commits(comparison.behind)) behind", systemImage: "arrow.down")
                    }
                } else if detail.hasNoMain {
                    Text("No main branch to compare with")
                } else {
                    HStack(spacing: 6) {
                        ProgressView()
                            .controlSize(.small)
                        Text("Comparing with main…")
                    }
                }
            }
            .font(.callout)
            .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
        .padding(.top, 12)
        .padding(.bottom, 8)
    }

    private static func commits(_ count: UInt32) -> String {
        count == 1 ? "1 commit" : "\(count) commits"
    }
}

/// The files a commit, a branch or a pull request changes, under a row for all of them.
struct CommitFilesView: View {
    let model: PoorgitModel
    let files: FfiCommitFiles?
    /// The file whose diff is shown, or `nil` for all of them.
    let selectedPath: Data?
    let onSelect: (Data?) -> Void
    /// Marks a pull request's file or directory as viewed, or not.
    var onMarkViewed: ((Data, Bool) -> Void)?
    /// Whether it is a pane of its own, rather than above the diff.
    var fillsHeight = false
    @State private var filesExpanded = true

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 2) {
                rowButton(isSelected: selectedPath == nil, action: {
                    onSelect(nil)
                    filesExpanded.toggle()
                }) {
                    TreeDisclosure(depth: 0, isDir: true, isExpanded: filesExpanded) {
                        filesExpanded.toggle()
                    }
                    Image(systemName: "doc.on.doc")
                        .foregroundStyle(.secondary)
                        .frame(width: 16)
                    Text(allChangesTitle)
                        .lineLimit(1)
                } accessory: {
                    if let files {
                        layoutPicker(files)
                    }
                }

                if filesExpanded {
                    if let files {
                        ForEach(files.rows, id: \.path) { row in
                            treeRow(row)
                        }
                    } else {
                        ProgressView()
                            .controlSize(.small)
                            .padding(4)
                    }
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 4)
        }
        .frame(maxHeight: fillsHeight ? .infinity : 200)
        .fixedSize(horizontal: false, vertical: !fillsHeight)
    }

    private var allChangesTitle: String {
        guard let files else { return "All changes" }
        // Short enough for a narrow pane, with the picker beside it.
        if files.isOrdered { return "By dependency · \(files.fileCount)" }
        return files.fileCount == 1 ? "All changes · 1 file" : "All changes · \(files.fileCount) files"
    }

    private func layoutPicker(_ files: FfiCommitFiles) -> some View {
        Picker("Layout", selection: Binding(
            get: { files.layout },
            set: { layout in
                // A list has no directories to show the diff of.
                if files.rows.contains(where: { $0.isDir && $0.path == selectedPath }) {
                    onSelect(nil)
                }
                model.layOutCommitFiles(layout)
            }
        )) {
            layoutLabel("Tree", "list.bullet.indent").tag(Layout.tree)
            layoutLabel("List", "list.bullet").tag(Layout.flat)
            if model.canOrderFiles {
                layoutLabel("By dependency", "arrow.triangle.branch").tag(Layout.ordered)
            }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        .controlSize(.small)
        .fixedSize()
    }

    private func layoutLabel(_ name: String, _ symbol: String) -> some View {
        Image(systemName: symbol)
            .accessibilityLabel(name)
            .help(name)
    }

    /// The directory of a file in a list, whose name is its whole path.
    private func directory(of row: FfiCommitFileRow) -> String? {
        let directory = (row.name as NSString).deletingLastPathComponent
        return directory.isEmpty ? nil : directory
    }

    private func treeRow(_ row: FfiCommitFileRow) -> some View {
        rowButton(isSelected: selectedPath == row.path, action: { onSelect(row.path) }) {
            TreeDisclosure(depth: row.depth + 1, isDir: row.isDir, isExpanded: row.isExpanded) {
                model.toggleCommitDirectory(path: row.path)
            }
            if row.isDir {
                Image(systemName: "folder")
                    .foregroundStyle(.secondary)
                    .frame(width: 16)
            } else {
                FileIcon(name: row.name)
            }
            Text(row.isDir ? row.name : (row.name as NSString).lastPathComponent)
                .lineLimit(1)
                .truncationMode(.middle)
                .layoutPriority(1)
            if !row.isDir, let directory = directory(of: row) {
                Text(directory)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.head)
            }
            if let previous = row.previousPath {
                Text("from \(previous)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.head)
            }
            Spacer(minLength: 0)
            if let counts = row.lineCounts {
                HStack(spacing: 6) {
                    if counts.added > 0 {
                        Text("+\(counts.added)")
                            .foregroundStyle(.green)
                    }
                    if counts.deleted > 0 {
                        Text("-\(counts.deleted)")
                            .foregroundStyle(.red)
                    }
                }
                .font(.system(.callout, design: .monospaced))
                .fixedSize()
            }
            if !row.isDir {
                StatusBadge(status: row.status)
            }
        } accessory: {
            if let onMarkViewed {
                ViewedToggle(state: row.viewed) { onMarkViewed(row.path, $0) }
            }
        }
        .opacity(row.viewed == .viewed && selectedPath != row.path ? 0.55 : 1)
        .help(row.displayPath)
    }

    /// The accessory is beside the button, as assistive technologies don't see a control in one.
    private func rowButton<Label: View, Accessory: View>(
        isSelected: Bool,
        action: @escaping () -> Void,
        @ViewBuilder label: () -> Label,
        @ViewBuilder accessory: () -> Accessory
    ) -> some View {
        HStack(spacing: 6) {
            Button(action: action) {
                HStack(spacing: 6) {
                    label()
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.leading, 10)
                .padding(.vertical, 5)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            accessory()
        }
        .padding(.trailing, 10)
        .background(
            RoundedRectangle(cornerRadius: 6)
                .fill(isSelected ? Color.primary.opacity(0.1) : .clear)
        )
    }
}
