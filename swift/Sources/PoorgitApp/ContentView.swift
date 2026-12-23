import AppKit
import SwiftUI
import UniformTypeIdentifiers

struct ContentView: View {
    @Bindable var model: PoorgitModel
    @State private var workExpanded = true
    @State private var branchesExpanded = true
    @State private var commitsExpanded = true
    @State private var workTab = WorkTab.changes
    @State private var refTab = RefTab.local
    @State private var collapsedRemotes: Set<String> = []

    private enum WorkTab {
        case changes, pullRequests
    }

    private enum RefTab {
        case local, remotes, tags
    }

    var body: some View {
        NavigationSplitView {
            sidebar
                .navigationSplitViewColumnWidth(min: 320, ideal: 340, max: 480)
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
                if model.selection == nil {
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
                    commitBar
                }
                statusBar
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

    private var sidebar: some View {
        ScrollViewReader { proxy in
            sidebarList
                // A commit opened from elsewhere, such as a parent in the header, may be off
                // screen.
                .onChange(of: model.selection) { _, selection in
                    if case .commit(let hash) = selection {
                        withAnimation { proxy.scrollTo(hash) }
                    }
                }
        }
    }

    /// What the sidebar's selection can be: the pull request, file, branch or commit shown.
    private enum SidebarItem: Hashable {
        case pullRequest(String)
        case file(Data)
        case branch(String)
        case commit(String)
    }

    private var sidebarSelection: Binding<SidebarItem?> {
        Binding(
            get: {
                switch model.selection {
                case .pullRequest(let id): .pullRequest(id)
                case .file(let path, _): .file(path)
                case .branch(let name): .branch(name)
                case .commit(let hash): .commit(hash)
                case nil: nil
                }
            },
            set: { item in
                switch item {
                case .pullRequest(let id):
                    model.selectPullRequest(id: id)
                case .file(let path):
                    guard let row = model.snapshot?.files.rows.first(where: { $0.path == path }) else { return }
                    selectFile(row)
                case .branch(let name):
                    model.selectBranch(name: name)
                case .commit(let hash):
                    model.selectCommit(hash: hash)
                case nil:
                    break
                }
            }
        )
    }

    private var sidebarList: some View {
        List(selection: sidebarSelection) {
            if let snapshot = model.snapshot {
                // Headers are plain rows, as a sidebar `Section` header adds its own collapse
                // chevron on hover beside the header's always-visible one.
                SidebarHeader(
                    tabs: [
                        (WorkTab.changes, tabTitle(
                            "Changes", count: Int(snapshot.files.fileCount), isSelected: workTab == .changes
                        )),
                        (.pullRequests, tabTitle(
                            "Pull Requests",
                            count: model.pullRequests?.count,
                            isSelected: workTab == .pullRequests
                        )),
                    ],
                    selection: $workTab,
                    isExpanded: $workExpanded
                ) {
                    if workTab == .changes {
                        Button(action: model.toggleTreeView) {
                            Image(systemName: model.showTree ? "list.bullet.indent" : "list.bullet")
                        }
                        .buttonStyle(.borderless)
                        .help(model.showTree ? "Show as a list" : "Show as a tree")
                        .accessibilityLabel(model.showTree ? "Show as a list" : "Show as a tree")
                        Button("Stage All", action: model.stageAll)
                            .controlSize(.small)
                    }
                }
                if workExpanded {
                    switch workTab {
                    case .changes:
                        ForEach(snapshot.files.rows, id: \.index) { row in
                            fileRowView(row)
                        }
                    case .pullRequests:
                        pullRequestRows
                    }
                }

                SidebarHeader(
                    tabs: [
                        (RefTab.local, tabTitle("Local", count: snapshot.branches.count, isSelected: refTab == .local)),
                        (.remotes, tabTitle("Remotes", count: snapshot.remotes.count, isSelected: refTab == .remotes)),
                        (.tags, tabTitle("Tags", count: snapshot.tags.count, isSelected: refTab == .tags)),
                    ],
                    selection: $refTab,
                    isExpanded: $branchesExpanded
                ) {
                    EmptyView()
                }
                .padding(.top, 10)
                if branchesExpanded {
                    switch refTab {
                    case .local:
                        ForEach(snapshot.branches, id: \.name) { branch in
                            branchRowView(branch)
                        }
                    case .remotes:
                        ForEach(snapshot.remotes, id: \.name) { remote in
                            remoteRowsView(remote)
                        }
                    case .tags:
                        ForEach(snapshot.tags, id: \.name) { tag in
                            tagRowView(tag)
                        }
                    }
                }

                SidebarHeader(title: "Commits (\(snapshot.commits.count))", isExpanded: $commitsExpanded)
                    .padding(.top, 10)
                if commitsExpanded {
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
        .onKeyPress(.rightArrow) { expandSelection() }
        .onKeyPress(.leftArrow) { collapseSelection() }
        .contextMenu(forSelectionType: SidebarItem.self) { items in
            if items.count == 1, case .branch(let name)? = items.first {
                Button("Check Out") { model.checkoutBranch(name: name) }
                    .disabled(isHead(name))
            }
        } primaryAction: { items in
            if items.count == 1, case .branch(let name)? = items.first, !isHead(name) {
                model.checkoutBranch(name: name)
            }
        }
    }

    @ViewBuilder
    private var pullRequestRows: some View {
        if let problem = model.pullRequestsProblem {
            Text(problem)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(3)
                .help(problem)
        } else if !model.baseRemotes.isEmpty {
            Menu("Choose where pull requests go") {
                ForEach(model.baseRemotes, id: \.self) { remote in
                    Button(remote) { model.setBaseRemote(remote) }
                }
            }
        } else if let pullRequests = model.pullRequests {
            if pullRequests.isEmpty {
                Text("None are open")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            ForEach(pullRequests, id: \.id) { pullRequest in
                PullRequestRow(pullRequest: pullRequest)
                    .tag(SidebarItem.pullRequest(pullRequest.id))
            }
        } else {
            ProgressView()
                .controlSize(.small)
        }
    }

    private func selectFile(_ row: FfiFileRow) {
        model.selectFile(row, staged: row.hasStagedChanges && !row.hasUnstagedChanges)
    }

    private var selectedFileRow: FfiFileRow? {
        guard case .file(let path, _) = model.selection else { return nil }
        return model.snapshot?.files.rows.first { $0.path == path }
    }

    private func expandSelection() -> KeyPress.Result {
        guard let row = selectedFileRow, row.isDir, !row.isExpanded else { return .ignored }
        model.toggleDirectory(path: row.path)
        return .handled
    }

    /// Collapses the selected directory, or else selects the directory it or the selected file is
    /// in, as Finder does.
    private func collapseSelection() -> KeyPress.Result {
        guard let row = selectedFileRow else { return .ignored }
        if row.isDir && row.isExpanded {
            model.toggleDirectory(path: row.path)
            return .handled
        }
        guard let rows = model.snapshot?.files.rows,
              let index = rows.firstIndex(where: { $0.path == row.path }),
              let directory = rows[..<index].last(where: { $0.depth < row.depth })
        else { return .ignored }
        selectFile(directory)
        return .handled
    }

    private func isHead(_ branch: String) -> Bool {
        model.snapshot?.branches.contains { $0.name == branch && $0.isHead } == true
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
                Spacer()
            } else {
                FileIcon(name: row.name)
                Text(row.name)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer()

                StatusBadge(status: fileStatus(row))
                    .help("\(row.stagedStatus)\(row.unstagedStatus)")

                Button {
                    model.toggleStaged(path: row.path)
                } label: {
                    Image(systemName: stageSymbol(row))
                        .foregroundStyle(row.hasStagedChanges ? .green : .secondary)
                }
                .buttonStyle(.plain)
                .help("Toggle staged")
            }
        }
        .padding(.vertical, 3)
        .tag(SidebarItem.file(row.path))
    }

    /// The one letter that best sums up a file's two-letter status.
    private func fileStatus(_ row: FfiFileRow) -> String {
        if row.isConflicted { return "U" }
        return (row.stagedStatus + row.unstagedStatus).first { $0 != " " }.map(String.init) ?? ""
    }

    private func stageSymbol(_ row: FfiFileRow) -> String {
        switch (row.hasStagedChanges, row.hasUnstagedChanges) {
        case (true, true): "minus.square.fill"
        case (true, false): "checkmark.square.fill"
        default: "square"
        }
    }

    private func branchRowView(_ branch: FfiBranch) -> some View {
        HStack(spacing: 8) {
            Group {
                if branch.isHead {
                    Circle()
                        .fill(.green)
                        .frame(width: 9, height: 9)
                } else {
                    Image(systemName: "arrow.triangle.branch")
                        .foregroundStyle(.secondary)
                }
            }
            .frame(width: 16)
            Text(branch.name)
                .fontWeight(branch.isHead ? .semibold : .regular)
                .lineLimit(1)
            Spacer()
            if branch.ahead > 0 || branch.behind > 0 {
                Text("↑\(branch.ahead) ↓\(branch.behind)")
                    .font(.caption)
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 3)
        .help(branch.isHead ? "Checked out" : "Double-click to check out")
        .tag(SidebarItem.branch(branch.name))
    }

    /// A ref tab's title, with its count only while it is the one shown.
    private func tabTitle(_ title: String, count: Int?, isSelected: Bool) -> String {
        guard isSelected, let count else { return title }
        return "\(title) (\(count))"
    }

    @ViewBuilder
    private func remoteRowsView(_ remote: FfiRemote) -> some View {
        let isExpanded = !collapsedRemotes.contains(remote.name)
        let toggle = {
            if isExpanded {
                collapsedRemotes.insert(remote.name)
            } else {
                collapsedRemotes.remove(remote.name)
            }
        }
        HStack(spacing: 6) {
            TreeDisclosure(depth: 0, isDir: true, isExpanded: isExpanded, onToggle: toggle)
            Image(systemName: "network")
                .foregroundStyle(.secondary)
                .frame(width: 16)
            Text(remote.name)
                .fontWeight(.semibold)
            Text(remote.url)
                .font(.caption)
                .foregroundStyle(.tertiary)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer()
        }
        .padding(.vertical, 3)
        .contentShape(Rectangle())
        .onTapGesture(perform: toggle)
        .help(remote.url)
        if isExpanded {
            ForEach(remote.branches, id: \.name) { branch in
                HStack(spacing: 6) {
                    TreeDisclosure(depth: 1, isDir: false, isExpanded: false) {}
                    Image(systemName: "arrow.triangle.branch")
                        .foregroundStyle(.secondary)
                        .frame(width: 16)
                    Text(branch.name)
                        .lineLimit(1)
                }
                .padding(.vertical, 3)
            }
        }
    }

    private func tagRowView(_ tag: FfiTag) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "tag")
                .foregroundStyle(.secondary)
                .frame(width: 16)
            Text(tag.name)
                .lineLimit(1)
            Text(tag.message)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.tail)
        }
        .padding(.vertical, 3)
        .help(tag.message)
    }

    private func commitRowView(_ commit: FfiCommit) -> some View {
        HStack(spacing: 6) {
            if let graph = commit.graph {
                CommitGraphCell(row: graph, lanes: model.graphLanes)
            }
            Text(commit.subject)
                .lineLimit(1)
                .truncationMode(.tail)
            Spacer()
        }
        .frame(height: CommitGraphCell.rowHeight)
        .help(commit.shortHash)
        // The graph's lines run from one row's edge to the next's.
        .listRowInsets(EdgeInsets(top: 0, leading: 8, bottom: 0, trailing: 8))
        .tag(SidebarItem.commit(commit.hash))
    }

    private var commitBar: some View {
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
                .disabled(model.commitSummary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }

    private var statusBar: some View {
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

/// A collapsible sidebar section's tabs, the selected one as a pill, with its section's actions
/// on the right. Clicking the selected tab collapses or expands the section.
struct SidebarHeader<Tab: Hashable, Accessory: View>: View {
    let tabs: [(tab: Tab, title: String)]
    @Binding var selection: Tab
    @Binding var isExpanded: Bool
    @ViewBuilder var accessory: Accessory

    var body: some View {
        HStack(spacing: 4) {
            Button(action: toggle) {
                Image(systemName: "chevron.down")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .rotationEffect(.degrees(isExpanded ? 0 : -90))
                    .frame(width: 10, height: 16)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            ForEach(tabs, id: \.tab) { tab in
                let isSelected = tab.tab == selection
                Button {
                    if isSelected {
                        toggle()
                    } else {
                        selection = tab.tab
                        isExpanded = true
                    }
                } label: {
                    Text(tab.title)
                        .font(.callout)
                        .fixedSize()
                        .foregroundStyle(isSelected ? .primary : .secondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(
                            isSelected ? AnyShapeStyle(.quaternary) : AnyShapeStyle(.clear),
                            in: RoundedRectangle(cornerRadius: 5)
                        )
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            Spacer()
            accessory
        }
        .padding(.bottom, 2)
    }

    private func toggle() {
        withAnimation(.snappy) { isExpanded.toggle() }
    }
}

extension SidebarHeader where Tab == Int {
    init(title: String, isExpanded: Binding<Bool>, @ViewBuilder accessory: () -> Accessory) {
        self.init(tabs: [(0, title)], selection: .constant(0), isExpanded: isExpanded, accessory: accessory)
    }
}

extension SidebarHeader where Tab == Int, Accessory == EmptyView {
    init(title: String, isExpanded: Binding<Bool>) {
        self.init(title: title, isExpanded: isExpanded) { EmptyView() }
    }
}

/// A commit's row of the commit graph. Each line crosses the row's middle: from where it comes
/// down from the row above, or from the commit, to where it goes on down to the row below, or
/// into the commit.
struct CommitGraphCell: View {
    let row: FfiGraphRow
    /// How many lanes wide every row is, so the commits' hashes line up.
    let lanes: Int

    static let rowHeight: CGFloat = 26
    static let laneWidth: CGFloat = 12
    /// How far the lines reach past the row, across the space the list leaves between rows.
    private static let bleed: CGFloat = 3
    /// Each lane's colour, the leftmost's neutral. A line takes the colour of the lane it runs
    /// down, so a lane keeps one colour from row to row. They're opaque, as the ends of two rows'
    /// lines overlap.
    private static let laneColors: [Color] = [
        .gray, .orange, .purple, .blue, .green, .pink, .teal, .yellow,
    ]

    private static func color(lane: UInt32) -> Color {
        laneColors[Int(lane) % laneColors.count]
    }

    var body: some View {
        Canvas { context, size in
            let (top, bottom) = (Self.bleed, size.height - Self.bleed)
            let middle = size.height / 2
            func x(_ cell: UInt32) -> CGFloat {
                (CGFloat(cell) + 0.5) * Self.laneWidth
            }
            // The line into the first commit leads from nothing shown.
            for pipe in row.pipes where !pipe.intoFirstCommit && !pipe.leadsToEmptyTree {
                let (start, end) = (x(pipe.startCell), x(pipe.endCell))
                var path = Path()
                switch pipe.kind {
                case .starts:
                    path.move(to: CGPoint(x: start, y: middle))
                    path.addQuadCurve(
                        to: CGPoint(x: end, y: bottom),
                        control: CGPoint(x: end, y: middle)
                    )
                    path.addLine(to: CGPoint(x: end, y: size.height))
                case .terminates:
                    path.move(to: CGPoint(x: start, y: 0))
                    path.addLine(to: CGPoint(x: start, y: top))
                    path.addQuadCurve(
                        to: CGPoint(x: end, y: middle),
                        control: CGPoint(x: start, y: middle)
                    )
                case .continues:
                    path.move(to: CGPoint(x: start, y: 0))
                    path.addLine(to: CGPoint(x: start, y: top))
                    path.addCurve(
                        to: CGPoint(x: end, y: bottom),
                        control1: CGPoint(x: start, y: middle),
                        control2: CGPoint(x: end, y: middle)
                    )
                    path.addLine(to: CGPoint(x: end, y: size.height))
                }
                context.stroke(
                    path,
                    with: .color(Self.color(lane: pipe.kind == .terminates ? pipe.startCell : pipe.endCell)),
                    style: StrokeStyle(lineWidth: 1.5)
                )
            }

            let node = CGRect(x: x(row.commitCell) - 4, y: middle - 4, width: 8, height: 8)
            let nodeColor = Self.color(lane: row.commitCell)
            // Clearing the node's circle leaves it hollow over the lines that meet in it.
            context.blendMode = .clear
            context.fill(Path(ellipseIn: node.insetBy(dx: -1, dy: -1)), with: .color(.black))
            context.blendMode = .normal
            context.stroke(Path(ellipseIn: node), with: .color(nodeColor), lineWidth: 1.5)
            if row.isMerge {
                context.fill(Path(ellipseIn: node.insetBy(dx: 2.5, dy: 2.5)), with: .color(nodeColor))
            }
        }
        .frame(width: CGFloat(lanes) * Self.laneWidth, height: Self.rowHeight + 2 * Self.bleed)
        .padding(.vertical, -Self.bleed)
    }
}

/// The icon Finder shows for a file of this name's type.
struct FileIcon: View {
    let name: String

    var body: some View {
        let type = UTType(filenameExtension: (name as NSString).pathExtension) ?? .data
        Image(nsImage: NSWorkspace.shared.icon(for: type))
            .resizable()
            .frame(width: 16, height: 16)
    }
}

/// A file's status letter in an outlined box, coloured by what happened to it.
struct StatusBadge: View {
    let status: String

    var body: some View {
        Text(status)
            .font(.system(size: 10, weight: .semibold, design: .monospaced))
            .foregroundStyle(color)
            .frame(width: 16, height: 16)
            .overlay(
                RoundedRectangle(cornerRadius: 3)
                    .strokeBorder(color.opacity(0.7))
            )
    }

    private var color: Color {
        switch status {
        case "A": .green
        case "D", "U": .red
        case "R", "C": .blue
        case "?": .secondary
        default: .orange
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

        if isDir {
            Button(action: onToggle) {
                // The glyph alone is too small to hit, and a near miss lands on the row instead.
                Image(systemName: isExpanded ? "chevron.down" : "chevron.right")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .frame(width: 12, height: 20)
                    .padding(.horizontal, 4)
                    .contentShape(Rectangle())
                    .padding(.horizontal, -4)
            }
            .buttonStyle(.plain)
        } else {
            Color.clear
                .frame(width: 12, height: 1)
        }
    }
}
