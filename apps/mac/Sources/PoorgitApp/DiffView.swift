import SwiftUI

/// The diff shown, with its threads under their lines. Clicking or dragging down the gutter
/// comments on lines.
struct DiffView: View {
    let model: PoorgitModel
    /// The rows being dragged over, before they are commented on.
    @State private var dragged: ClosedRange<Int>?

    private static let space = "diff"

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            titleBar
            Divider()
            GeometryReader { geometry in
                rows(width: geometry.size.width)
                    .onChange(of: geometry.size.width, initial: true) { _, width in
                        // The gutter, the text's padding and the scroll bar take the rest.
                        let text = width - DiffGutter.width(isNative: false) - 24
                        model.fitDiff(columns: Int(text / CellStyle.cellWidth))
                    }
                    .onChange(of: geometry.size.height, initial: true) { _, height in
                        model.rowFrames.viewHeight = height
                    }
            }
        }
        .background(Color(nsColor: .textBackgroundColor))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .overlay(
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(.separator)
        )
        .padding(12)
    }

    private var titleBar: some View {
        HStack(spacing: 6) {
            Text(model.diffTitle)
                .font(.callout.weight(.semibold))
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer()
            if model.diffLoading {
                ProgressView()
                    .controlSize(.small)
            }
            if let counts = model.diffLineCounts {
                LineCountsView(counts: counts)
            }
            if model.changedFiles?.generatedPaths.isEmpty == false {
                Toggle("Show Generated", isOn: Binding(
                    get: { model.showsGenerated },
                    set: { model.showGenerated($0) }
                ))
                .toggleStyle(.checkbox)
                .fixedSize()
                .controlSize(.small)
                .help("Show the changes to generated files, such as lockfiles")
            }
            if !model.renderers.isEmpty {
                Picker("Renderer", selection: Binding(
                    get: { model.renderer },
                    set: { model.useRenderer($0) }
                )) {
                    Text("git").tag(Int?.none)
                    ForEach(Array(model.renderers.enumerated()), id: \.offset) { index, name in
                        Text(name).tag(Int?.some(index))
                    }
                }
                .labelsHidden()
                .fixedSize()
                .controlSize(.small)
                .help("What draws the diff")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }

    private func rows(width: CGFloat) -> some View {
        let threads = threadsByLastRow
        let marks = threadMarks
        let lastRow = model.diffSections.last?.rows.last?.id
        return ScrollViewReader { proxy in
            ScrollView(.vertical) {
                LazyVStack(alignment: .leading, spacing: 0, pinnedViews: .sectionHeaders) {
                    ForEach(model.diffSections) { section in
                        Section {
                            ForEach(section.rows) { row in
                                VStack(alignment: .leading, spacing: 0) {
                                    rowView(row, mark: marks[row.id])
                                    ForEach(threads[row.id] ?? [], id: \.id) { thread in
                                        ThreadCard(model: model, thread: thread)
                                            .padding(8)
                                    }
                                    if model.commentRows?.upperBound == row.id {
                                        CommentComposer(model: model)
                                            .padding(8)
                                    }
                                }
                                .id(row.id)
                                .onGeometryChange(for: Bool.self) {
                                    let frame = $0.frame(in: .named(Self.space))
                                    return frame.minY <= 0 && frame.maxY > 0
                                } action: { isAtTop in
                                    if isAtTop { model.viewTop.row = row.id }
                                }
                                .onAppear {
                                    if row.id == lastRow {
                                        model.readMoreDiff()
                                    }
                                }
                            }
                        } header: {
                            if let path = section.path {
                                FileHeader(model: model, path: path)
                            }
                        }
                    }
                }
                .frame(width: width, alignment: .topLeading)
                .padding(.bottom, 12)
                .onGeometryChange(for: Bool.self) { $0.frame(in: .named(Self.space)).minY >= 0 } action: {
                    model.isDiffAtTop = $0
                }
            }
            .coordinateSpace(.named(Self.space))
            .overlay(alignment: .top) { PinnedHeading(model: model) }
            .onChange(of: model.rowToKeep) { _, kept in
                guard let kept else { return }
                model.rowToKeep = nil
                proxy.scrollTo(kept.row, anchor: kept.anchor)
            }
            .onChange(of: model.scrollTarget, initial: true) { _, target in
                guard let target else { return }
                model.scrollTarget = nil
                withAnimation { proxy.scrollTo(target, anchor: .center) }
            }
        }
    }

    private func rowView(_ row: DiffRow, mark: ThreadState?) -> some View {
        DiffRowView(
            row: row,
            isNative: model.isNativeDiff,
            isSelected: (dragged ?? model.commentRows)?.contains(row.id) == true,
            mark: mark,
            onComment: { model.startComment(on: row.id...row.id) }
        ) {
            gutterDrag(from: row)
        }
        .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(Self.space)) } action: {
            model.rowFrames.byRow[row.id] = $0
        }
        .onDisappear { model.rowFrames.byRow[row.id] = nil }
    }

    /// Selects the rows dragged over, or the one clicked, and comments on them.
    private func gutterDrag(from row: DiffRow) -> some Gesture {
        DragGesture(minimumDistance: 0, coordinateSpace: .named(Self.space))
            .onChanged { drag in
                let end = model.rowFrames.row(nearest: drag.location.y) ?? row.id
                dragged = min(row.id, end)...max(row.id, end)
            }
            .onEnded { _ in
                guard let rows = dragged else { return }
                dragged = nil
                if NSEvent.modifierFlags.contains(.shift), let commented = model.commentRows {
                    model.startComment(
                        on: min(commented.lowerBound, rows.lowerBound)...max(commented.upperBound, rows.upperBound)
                    )
                } else {
                    model.startComment(on: rows)
                }
            }
    }

    private var threadsByLastRow: [Int: [FfiThread]] {
        let threads = Dictionary(
            (model.pullRequestDetail?.threads ?? []).map { ($0.id, $0) },
            uniquingKeysWith: { first, _ in first }
        )
        return Dictionary(grouping: model.threadRows) { Int($0.lastRow) }
            .mapValues { $0.compactMap { threads[$0.thread] } }
    }

    /// The state of the threads on each row, where they are on several the one that matters most.
    private var threadMarks: [Int: ThreadState] {
        let states = (model.pullRequestDetail?.threads ?? []).reduce(into: [:]) { $0[$1.id] = $1.state }
        return model.threadRows.reduce(into: [:]) { marks, rows in
            guard let state = states[rows.thread] else { return }
            for row in Int(rows.firstRow)...Int(rows.lastRow) {
                marks[row] = marks[row].map { $0.priority > state.priority ? $0 : state } ?? state
            }
        }
    }
}

private enum DiffGutter {
    /// Git's own diff has its line numbers here; renderers print their own.
    static func width(isNative: Bool) -> CGFloat {
        isNative ? 74 : 24
    }
}

/// The heading of the entity at the top of the view, once it has scrolled off.
private struct PinnedHeading: View {
    let model: PoorgitModel

    var body: some View {
        if let row = model.viewTop.row, let heading = model.heading(above: row), let line = heading.lines.first {
            Button {
                model.rowToKeep = RowOnScreen(row: heading.id, anchor: .top)
            } label: {
                DiffLineText(line: line)
                    .padding(.leading, DiffGutter.width(isNative: false))
                    .background(Color(nsColor: .textBackgroundColor))
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .overlay(alignment: .bottom) { Divider() }
            .help("Go to the start of this")
        }
    }
}

private struct DiffLineText: View {
    let line: DiffRow.Line

    var body: some View {
        Text(line.text)
            .font(Font(CellStyle.font))
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, minHeight: 17, alignment: .leading)
            .padding(.leading, 6)
            .background(line.background ?? .clear)
    }
}

private struct DiffRowView<Drag: Gesture>: View {
    let row: DiffRow
    let isNative: Bool
    let isSelected: Bool
    let mark: ThreadState?
    /// Comments on this row alone, for assistive technology, which can't drag.
    let onComment: () -> Void
    @ViewBuilder var drag: () -> Drag
    /// Its own, for the pointer not to draw the whole diff again as it moves over the rows.
    @State private var isHovered = false

    var body: some View {
        HStack(alignment: .top, spacing: 0) {
            if row.place != nil {
                gutter
                    .gesture(drag())
                    .accessibilityElement()
                    .accessibilityLabel("Comment on \(lineName)")
                    .accessibilityAddTraits(.isButton)
                    .accessibilityAction(.default, onComment)
            } else {
                gutter
            }
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(row.lines.enumerated()), id: \.offset) { _, line in
                    DiffLineText(line: line)
                        .textSelection(.enabled)
                }
            }
            .foregroundStyle(isNative && row.place?.kind == .hunkHeader ? .secondary : .primary)
        }
        .background(isSelected ? Color.accentColor.opacity(0.22) : background)
        .onHover { isHovered = $0 }
    }

    private var gutter: some View {
        HStack(spacing: 4) {
            RoundedRectangle(cornerRadius: 1.5)
                .fill(mark?.color ?? .clear)
                .frame(width: 3)
            if isNative {
                Text(lineNumber)
                    .foregroundStyle(.tertiary)
                    .frame(maxWidth: .infinity, alignment: .trailing)
                Text(sign)
                    .foregroundStyle(signColor)
                    .frame(width: 10)
            } else {
                Spacer(minLength: 0)
            }
        }
        .font(.system(size: 11, design: .monospaced))
        .frame(width: DiffGutter.width(isNative: isNative))
        .frame(minHeight: 17, maxHeight: .infinity)
        .overlay(alignment: .leading) {
            if isHovered, row.place != nil {
                Image(systemName: "plus.bubble.fill")
                    .font(.system(size: 11))
                    .foregroundStyle(.tint)
                    .padding(.leading, 6)
            }
        }
        .contentShape(Rectangle())
        .help(row.place == nil ? "" : "Comment on this line, or drag over several")
    }

    /// A hunk's header is on no line, though it says which one the hunk starts at.
    private var lineNumber: String {
        guard let place = row.place, place.kind != .hunkHeader else { return "" }
        return (place.newLine ?? place.oldLine).map(String.init) ?? ""
    }

    private var lineName: String {
        if row.place?.kind == .hunkHeader, let line = row.place?.newLine {
            return "the hunk at line \(line)"
        }
        if let line = row.place?.newLine { return "line \(line)" }
        if let line = row.place?.oldLine { return "deleted line \(line)" }
        return "the file"
    }

    private var sign: String {
        switch row.place?.kind {
        case .added: "+"
        case .deleted: "−"
        default: ""
        }
    }

    private var signColor: Color {
        row.place?.kind == .added ? .green : .red
    }

    private var background: Color {
        guard isNative else { return .clear }
        switch row.place?.kind {
        case .added: return CellStyle.added
        case .deleted: return CellStyle.deleted
        case .hunkHeader: return .blue.opacity(0.08)
        default: return .clear
        }
    }
}

/// A file's name over its rows, with a pull request's viewed mark.
private struct FileHeader: View {
    let model: PoorgitModel
    let path: String

    var body: some View {
        let file = model.pullRequestDetail == nil
            ? nil
            : model.changedFiles?.rows.first { $0.displayPath == path && !$0.isDir }
        HStack(spacing: 6) {
            FileIcon(name: path)
            Text(path)
                .font(.callout.weight(.medium))
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer()
            if let file {
                ViewedToggle(state: file.viewed) { model.markViewed(path: file.path, viewed: $0) }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(.bar)
        .overlay(alignment: .bottom) { Divider() }
    }
}
