import AppKit
import SwiftUI
import UniformTypeIdentifiers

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

/// How wide text is at most, for its lines to be easy to read.
let readableWidth: CGFloat = 820

extension View {
    func readableColumn() -> some View {
        frame(maxWidth: readableWidth, alignment: .leading)
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// The place of what is shown's title and details, over its files and diff.
    func detailHeader() -> some View {
        frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.top, 12)
            .padding(.bottom, 8)
    }
}

extension FfiFileRow {
    /// Whether its diff is of its staged changes, as they are all it has.
    var showsStaged: Bool { hasStagedChanges && !hasUnstagedChanges }
}

extension FfiFiles {
    /// The row of `path`, or of the innermost collapsed directory it is in.
    func row(showing path: Data) -> FfiFileRow? {
        rows.first { $0.path == path }
            ?? rows.last { $0.isDir && !$0.isExpanded && path.starts(with: $0.path + Data("/".utf8)) }
    }

    /// Whether changes are staged, for each side that has some.
    var sides: [Bool] {
        (hasUnstagedChanges ? [false] : []) + (hasStagedChanges ? [true] : [])
    }

    func title(staged: Bool) -> String {
        guard sides.count > 1 else { return "All changes" }
        return staged ? "All staged changes" : "All unstaged changes"
    }
}

extension BranchFailure {
    var message: String {
        switch self {
        case .notFound:
            "The branch no longer exists."
        case .changesInTheWay:
            "It would overwrite your uncommitted changes. Commit them first."
        case .notMerged:
            "The branch has commits that aren't merged."
        case .losing(let losses):
            (["It would lose what git has no copy of:"] + losses.map(\.description)).joined(separator: "\n")
        case .failed(let message):
            message
        }
    }
}

private extension DiscardLoss {
    var description: String {
        switch self {
        case .history(let what), .submodules(let what), .changes(let what), .commits(let what):
            what
        case .ignored(let paths), .overwritten(let paths), .uncommitted(let paths), .staged(let paths),
            .untracked(let paths), .lines(let paths, _):
            paths.joined(separator: "\n")
        case .operation(let operation):
            operation.status
        }
    }
}

extension Layout {
    var name: String {
        switch self {
        case .tree: "Tree"
        case .flat: "List"
        case .ordered: "By dependency"
        }
    }

    var symbol: String {
        switch self {
        case .tree: "list.bullet.indent"
        case .flat: "list.bullet"
        case .ordered: "arrow.triangle.branch"
        }
    }
}
