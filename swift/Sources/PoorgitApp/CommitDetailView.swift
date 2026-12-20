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

    private enum Row: Hashable {
        case wholeCommit
        case file(String)
    }

    var body: some View {
        List(selection: selection) {
            Label("All changes", systemImage: "doc.on.doc")
                .tag(Row.wholeCommit)

            if let files = detail.files {
                Section("Files (\(files.count))") {
                    ForEach(files, id: \.path) { file in
                        fileRow(file)
                            .tag(Row.file(file.path))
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
            get: { detail.selectedPath.map(Row.file) ?? .wholeCommit },
            set: { row in
                switch row {
                case .wholeCommit: onSelect(nil)
                case .file(let path): onSelect(path)
                case nil: break
                }
            }
        )
    }

    private func fileRow(_ file: FfiCommitFile) -> some View {
        HStack(spacing: 6) {
            Text(file.status)
                .font(.system(.caption, design: .monospaced))
                .fontWeight(.semibold)
                .foregroundStyle(statusColor(file.status))
                .frame(width: 12)
            VStack(alignment: .leading, spacing: 0) {
                Text((file.path as NSString).lastPathComponent)
                    .lineLimit(1)
                let directory = (file.path as NSString).deletingLastPathComponent
                if let previous = file.previousPath {
                    Text("from \(previous)")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.head)
                } else if !directory.isEmpty {
                    Text(directory)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.head)
                }
            }
        }
        .help(file.path)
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
