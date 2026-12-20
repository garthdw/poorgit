import SwiftUI

struct ContentView: View {
    @Bindable var model: PoorgitModel

    var body: some View {
        NavigationSplitView {
            sidebar
                .navigationSplitViewColumnWidth(min: 280, ideal: 340, max: 480)
        } detail: {
            VStack(spacing: 0) {
                if let detail = model.commitDetail {
                    CommitHeaderView(detail: detail)
                    Divider()
                    HSplitView {
                        CommitFilesView(
                            detail: detail,
                            onSelect: model.selectCommitFile,
                            onToggleDirectory: model.toggleCommitDirectory
                        )
                            .frame(minWidth: 180, idealWidth: 240, maxWidth: 320)
                        diffView
                    }
                } else {
                    diffView
                }
                Divider()
                commitBar
                statusBar
            }
        }
        .toolbar {
            ToolbarItemGroup(placement: .navigation) {
                Button(action: model.pickRepository) {
                    Label("Open", systemImage: "folder")
                }
                Button(action: model.refresh) {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                Button(action: model.toggleTreeView) {
                    Label(
                        model.showTree ? "Flat List" : "Tree View",
                        systemImage: model.showTree ? "list.bullet" : "list.bullet.indent"
                    )
                }
            }
            ToolbarItem(placement: .primaryAction) {
                Button("Stage All", action: model.stageAll)
            }
        }
        .alert("Error", isPresented: Binding(
            get: { model.errorMessage != nil },
            set: { if !$0 { model.errorMessage = nil } }
        )) {
            Button("OK") { model.errorMessage = nil }
        } message: {
            Text(model.errorMessage ?? "")
        }
    }

    private var diffView: some View {
        DiffView(
            title: model.diffTitle,
            rows: model.diffRows,
            done: model.diffDone,
            loading: model.diffLoading,
            onReachEnd: model.readMoreDiff
        )
    }

    private var sidebar: some View {
        List {
            if let snapshot = model.snapshot {
                Section("Files (\(snapshot.files.fileCount))") {
                    ForEach(snapshot.files.rows, id: \.index) { row in
                        fileRowView(row)
                    }
                }

                Section("Branches (\(snapshot.branches.count))") {
                    ForEach(snapshot.branches, id: \.name) { branch in
                        branchRowView(branch)
                    }
                }

                Section("Commits (\(snapshot.commits.count))") {
                    ForEach(snapshot.commits, id: \.hash) { commit in
                        commitRowView(commit)
                    }
                    if snapshot.hasMoreCommits {
                        Button("Load all commits") {
                            model.loadAllCommits()
                        }
                        .font(.caption)
                    }
                }
            } else {
                Text("Loading repository…")
                    .foregroundStyle(.secondary)
            }
        }
        .listStyle(.sidebar)
    }

    private func fileRowView(_ row: FfiFileRow) -> some View {
        HStack(spacing: 6) {
            TreeDisclosure(depth: row.depth, isDir: row.isDir, isExpanded: row.isExpanded) {
                model.toggleDirectory(path: row.path)
            }

            if row.isDir {
                Image(systemName: "folder")
                    .foregroundStyle(.secondary)
                Text(row.name)
                    .font(.body)
                Spacer()
            } else {
                Button {
                    model.toggleStaged(path: row.path)
                } label: {
                    Image(systemName: row.hasStagedChanges ? "checkmark.square.fill" : "square")
                        .foregroundStyle(row.hasStagedChanges ? .green : .secondary)
                }
                .buttonStyle(.plain)
                .help("Toggle staged")

                Button {
                    let stagedOnly = row.hasStagedChanges && !row.hasUnstagedChanges
                    model.selectFile(row, staged: stagedOnly)
                } label: {
                    HStack {
                        Text(row.name)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer()
                        Text("\(row.stagedStatus)\(row.unstagedStatus)")
                            .font(.system(.caption, design: .monospaced))
                            .foregroundStyle(row.isConflicted ? .red : .secondary)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
    }

    private func branchRowView(_ branch: FfiBranch) -> some View {
        Button {
            if !branch.isHead {
                model.checkoutBranch(name: branch.name)
            }
        } label: {
            HStack {
                Image(systemName: branch.isHead ? "checkmark.circle.fill" : "arrow.triangle.branch")
                    .foregroundStyle(branch.isHead ? .green : .secondary)
                Text(branch.name)
                    .fontWeight(branch.isHead ? .semibold : .regular)
                    .lineLimit(1)
                Spacer()
                if branch.ahead > 0 || branch.behind > 0 {
                    Text("↑\(branch.ahead) ↓\(branch.behind)")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private func commitRowView(_ commit: FfiCommit) -> some View {
        Button {
            model.selectCommit(commit: commit)
        } label: {
            HStack(spacing: 4) {
                if !commit.graphPrefix.isEmpty {
                    Text(commit.graphPrefix)
                        .font(.system(.caption, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
                Text(commit.shortHash)
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(.secondary)
                Text(commit.subject)
                    .lineLimit(1)
                    .truncationMode(.tail)
                Spacer()
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private var commitBar: some View {
        HStack(spacing: 8) {
            TextField("Commit summary", text: $model.commitSummary)
                .textFieldStyle(.roundedBorder)
                .onSubmit(model.commit)
            Button("Commit", action: model.commit)
                .disabled(model.commitSummary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
    }

    private var statusBar: some View {
        HStack {
            if let snapshot = model.snapshot {
                Label(snapshot.branchName, systemImage: "arrow.triangle.branch")
                    .font(.caption)
                if let operation = snapshot.operation {
                    Text("• \(operation.status)")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            }
            Spacer()
            if let status = model.statusMessage {
                Text(status)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Text(model.repoPath)
                .font(.caption)
                .foregroundStyle(.tertiary)
                .lineLimit(1)
                .truncationMode(.head)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 4)
        .background(.background)
    }
}

extension Operation {
    /// The status bar's word for it, as the terminal app's.
    var status: String {
        switch self {
        case .rebase: "Rebasing"
        case .merge, .squashMerge: "Merging"
        case .cherryPick: "Cherry-picking"
        case .revert: "Reverting"
        case .applyPatches: "Applying patches"
        }
    }
}

/// A file tree row's indent, and its directory's chevron. Files keep the chevron's slot empty so
/// their icon lines up under the directory's.
struct TreeDisclosure: View {
    let depth: UInt32
    let isDir: Bool
    let isExpanded: Bool
    let onToggle: () -> Void

    var body: some View {
        Spacer()
            .frame(width: CGFloat(depth) * 16)

        Group {
            if isDir {
                Button(action: onToggle) {
                    Image(systemName: isExpanded ? "chevron.down" : "chevron.right")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
            }
        }
        .frame(width: 12)
    }
}
