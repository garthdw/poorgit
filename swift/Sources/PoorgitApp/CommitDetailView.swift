import SwiftUI

struct CommitHeaderView: View {
    let detail: CommitDetail

    var body: some View {
        let commit = detail.commit
        VStack(alignment: .leading, spacing: 6) {
            Text(commit.subject)
                .font(.headline)
                .textSelection(.enabled)

            HStack(spacing: 10) {
                Text(commit.shortHash)
                    .font(.system(.caption, design: .monospaced))
                    .help(commit.hash)
                Text("\(commit.authorName) <\(commit.authorEmail)>")
                Text(Date(timeIntervalSince1970: TimeInterval(commit.timestamp)), format: .dateTime)
                ForEach(commit.tags, id: \.self) { tag in
                    Label(tag, systemImage: "tag")
                }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            .textSelection(.enabled)

            if let body = messageBody, !body.isEmpty {
                ScrollView {
                    Text(body)
                        .font(.callout)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 140)
                .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(.bar)
    }

    /// The message after its subject line, which the header already shows.
    private var messageBody: String? {
        guard let message = detail.message else { return nil }
        guard let newline = message.firstIndex(of: "\n") else { return "" }
        return message[newline...].trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

struct CommitFilesView: View {
    let detail: CommitDetail
    let onSelect: (String?) -> Void
    let onToggleDirectory: (String) -> Void

    private enum Row: Hashable {
        case wholeCommit
        /// A file, or a directory standing for every file under it.
        case path(String)
    }

    var body: some View {
        List(selection: selection) {
            Label("All changes", systemImage: "doc.on.doc")
                .tag(Row.wholeCommit)

            if let rows = detail.files {
                Section("Files (\(rows.filter { !$0.isDir }.count))") {
                    ForEach(rows, id: \.path) { row in
                        treeRow(row)
                            .tag(Row.path(row.path))
                    }
                }
            } else {
                ProgressView()
                    .controlSize(.small)
            }
        }
        .listStyle(.sidebar)
    }

    private var selection: Binding<Row?> {
        Binding(
            get: { detail.selectedPath.map(Row.path) ?? .wholeCommit },
            set: { row in
                switch row {
                case .wholeCommit: onSelect(nil)
                case .path(let path): onSelect(path)
                case nil: break
                }
            }
        )
    }

    private func treeRow(_ row: FfiCommitFileRow) -> some View {
        HStack(spacing: 6) {
            TreeDisclosure(depth: row.depth, isDir: row.isDir, isExpanded: row.isExpanded) {
                onToggleDirectory(row.path)
            }
            if row.isDir {
                Image(systemName: "folder")
                    .foregroundStyle(.secondary)
            } else {
                Text(row.status)
                    .font(.system(.caption, design: .monospaced))
                    .fontWeight(.semibold)
                    .foregroundStyle(statusColor(row.status))
                    .frame(width: 12)
            }
            Text(row.name)
                .lineLimit(1)
                .truncationMode(.middle)
            if let previous = row.previousPath {
                Text("from \(previous)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.head)
            }
        }
        .help(row.path)
    }

    private func statusColor(_ status: String) -> Color {
        switch status {
        case "A": return .green
        case "D": return .red
        case "R", "C": return .blue
        default: return .orange
        }
    }
}
