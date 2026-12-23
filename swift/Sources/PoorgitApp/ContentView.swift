import SwiftUI

struct ContentView: View {
    let model: PoorgitModel

    var body: some View {
        NavigationSplitView {
            SidebarView(model: model)
                .navigationSplitViewColumnWidth(min: 380, ideal: 390, max: 500)
                .toolbar {
                    ToolbarItem {
                        Button(action: model.refresh) {
                            Label("Refresh", systemImage: "arrow.clockwise")
                        }
                        .help("Refresh (⌘R)")
                    }
                }
        } detail: {
            VStack(spacing: 0) {
                if let detail = model.pullRequestDetail {
                    PullRequestView(model: model, detail: detail)
                }
                if let detail = model.commitDetail {
                    CommitHeaderView(detail: detail, onSelectParent: model.selectCommit(hash:))
                    CommitFilesView(
                        model: model,
                        files: detail.files,
                        selectedPath: detail.selectedPath,
                        onSelect: model.selectCommitFile
                    )
                }
                if let detail = model.branchDetail {
                    BranchHeaderView(detail: detail)
                    if detail.comparison != nil {
                        CommitFilesView(
                            model: model,
                            files: detail.files,
                            selectedPath: detail.selectedPath,
                            onSelect: model.selectBranchFile
                        )
                    }
                }
                if model.selection == nil, let readme = model.readme {
                    ReadmeView(readme: readme)
                } else if model.selection == nil {
                    ContentUnavailableView(
                        "Nothing Selected",
                        systemImage: "doc.text.magnifyingglass",
                        description: Text("Select a file, branch or commit to view its diff.")
                    )
                    .frame(maxHeight: .infinity)
                } else if model.branchDetail?.hasNoMain == true {
                    ContentUnavailableView(
                        "Nothing to Compare",
                        systemImage: "arrow.triangle.branch",
                        description: Text("This branch has no main branch to compare with.")
                    )
                    .frame(maxHeight: .infinity)
                } else if model.pullRequestDetail == nil {
                    DiffView(model: model)
                }
                Divider()
                if case .file = model.selection {
                    CommitBar(model: model)
                }
                StatusBar(model: model)
            }
        }
        .navigationTitle("")
        .toolbar {
            ToolbarItem(placement: .navigation) {
                Menu {
                    Button("Open Repository…", action: model.pickRepository)
                } label: {
                    Label(repoName, systemImage: "chevron.down")
                        .labelStyle(.titleAndIcon)
                }
                .menuIndicator(.hidden)
                .help(model.repoPath)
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

    private var repoName: String {
        URL(fileURLWithPath: model.repoPath).lastPathComponent
    }
}

private struct CommitBar: View {
    @Bindable var model: PoorgitModel

    var body: some View {
        HStack(spacing: 8) {
            TextField("Commit summary… (⌘↩)", text: $model.commitSummary)
                .textFieldStyle(.plain)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(
                    RoundedRectangle(cornerRadius: 7)
                        .fill(Color(nsColor: .controlBackgroundColor))
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 7)
                        .strokeBorder(.separator)
                )
                .onSubmit(model.commit)
            Button("Commit", action: model.commit)
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .keyboardShortcut(.return, modifiers: [.command])
                .disabled(model.commitSummary.isBlank)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }
}

private struct StatusBar: View {
    let model: PoorgitModel

    var body: some View {
        HStack {
            if let snapshot = model.snapshot {
                Label(snapshot.branchName, systemImage: "arrow.triangle.branch")
                if let operation = snapshot.operation {
                    Text("• \(operation.status)")
                        .foregroundStyle(.orange)
                }
            }
            Spacer()
            if let status = model.statusMessage {
                Text(status)
            }
            Text(model.repoPath)
                .foregroundStyle(.tertiary)
                .lineLimit(1)
                .truncationMode(.head)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 12)
        .padding(.bottom, 6)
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
