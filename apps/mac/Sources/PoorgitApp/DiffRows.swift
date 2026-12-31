import AppKit
import SwiftUI

/// A row of a diff ready to draw: styling its text is too slow to do each time it scrolls by.
struct DiffRow: Identifiable, Equatable {
    struct Line: Equatable {
        let text: AttributedString
        let background: Color?
    }

    /// Its index in the whole rendering, which the bridge takes comments by.
    let id: Int
    let place: FfiRowPlace?
    let lines: [Line]

    /// `isNative` for git's own diff, whose signs and colours the view draws itself.
    init(_ row: FfiDiffRow, isNative: Bool) {
        id = Int(row.index)
        place = row.place
        let isNativeLine = isNative && row.place != nil
        lines = row.lines.map { line in
            if isNativeLine {
                var text = line.spans.map(\.text).joined()
                if [.added, .deleted, .context].contains(row.place?.kind) {
                    text = String(text.dropFirst())
                }
                return Line(text: AttributedString(text), background: nil)
            }
            return Line(
                text: CellStyle.text(line.spans),
                background: line.restStyle.flatMap { CellStyle.color($0.bg) }
            )
        }
    }
}

/// The rows of one file, under a header that stays in view, or all of a rendering that has
/// headers of its own.
struct DiffSection: Identifiable, Equatable {
    /// The index of its first row.
    let id: Int
    let path: String?
    var rows: [DiffRow]

    static func sections(of rows: [DiffRow], isNative: Bool) -> [DiffSection] {
        guard isNative else {
            return rows.isEmpty ? [] : [DiffSection(id: 0, path: nil, rows: rows)]
        }
        var sections: [DiffSection] = []
        for row in rows {
            let path = row.place?.path ?? sections.last?.path
            if sections.isEmpty || sections.last?.path != path {
                sections.append(DiffSection(id: row.id, path: path, rows: []))
            }
            // The section's header stands for git's lines about the file, but for a comment on it
            // to have a row to be on, the first is kept.
            let isRepeatedHeader = row.place?.kind == .fileHeader
                && sections[sections.count - 1].rows.contains { $0.place?.kind == .fileHeader }
            if !isRepeatedHeader {
                sections[sections.count - 1].rows.append(row)
            }
        }
        return sections
    }
}

/// Where the rows in view are, for a drag to find the one under it and for a diff drawn again to stay
/// where it is. Not observed, as it changes with each scroll and nothing is drawn from it.
@MainActor
final class RowFrames {
    var byRow: [Int: CGRect] = [:]
    var viewHeight: CGFloat = 0

    /// The nearest, for a drag past the first or last row, or over a thread between two.
    func row(nearest y: CGFloat) -> Int? {
        byRow.min { distance(to: $0.value, from: y) < distance(to: $1.value, from: y) }?.key
    }

    var middleRow: Int? { row(nearest: viewHeight / 2) }

    /// Where `row` is on screen, for `other` to be put there. One off screen counts as at the edge.
    func place(of row: Int, for other: Int) -> RowOnScreen {
        let frame = byRow[row]
        let isAbove = middleRow.map { row < $0 } ?? false
        let top = frame?.minY ?? (isAbove ? 0 : viewHeight)
        // `scrollTo` puts the point this far down the row at the point this far down the view.
        let room = viewHeight - (frame?.height ?? 0)
        return RowOnScreen(row: other, anchor: UnitPoint(x: 0, y: room > 0 ? top / room : 0))
    }

    private func distance(to frame: CGRect, from y: CGFloat) -> CGFloat {
        max(frame.minY - y, y - frame.maxY, 0)
    }
}

/// The row at the top of the view. Observed apart from the model, for only what is pinned there to be
/// drawn again as it scrolls.
@Observable
@MainActor
final class ViewTop {
    var row: Int?
}

/// A row, and where to put it in the view.
struct RowOnScreen: Equatable {
    let row: Int
    let anchor: UnitPoint
}

extension FfiDiffRow {
    var toFind: FfiRowText {
        FfiRowText(
            text: lines.map { $0.spans.map(\.text).joined() }.joined(separator: "\n"),
            numbers: [place?.newLine, place?.oldLine].compactMap { $0 }
        )
    }
}

/// How a terminal's cells look, as the diff renderers style them.
enum CellStyle {
    /// A monospaced font, with the icons that renderers print from a Nerd Font, if one is
    /// installed.
    static let font: NSFont = {
        let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        let families = NSFontManager.shared.availableFontFamilies
        guard let icons = families.first(where: { $0.hasSuffix("Nerd Font Mono") }) else { return font }
        let descriptor = font.fontDescriptor.addingAttributes([
            .cascadeList: [NSFontDescriptor(fontAttributes: [.family: icons])],
        ])
        return NSFont(descriptor: descriptor, size: font.pointSize) ?? font
    }()

    /// Behind the lines that git's own diff adds and deletes.
    static let added = Color.green.opacity(0.13)
    static let deleted = Color.red.opacity(0.13)

    static let cellWidth = ("0" as NSString).size(withAttributes: [.font: font]).width

    static func text(_ spans: [FfiSpan]) -> AttributedString {
        spans.reduce(into: AttributedString()) { result, span in
            var part = AttributedString(span.text)
            let style = span.style
            let (foreground, background) = style.inverse ? (style.bg, style.fg) : (style.fg, style.bg)
            if let color = color(foreground) {
                part.foregroundColor = style.faint ? color.opacity(0.6) : color
            } else if style.faint {
                part.foregroundColor = .secondary
            }
            if let color = color(background) {
                part.backgroundColor = color
            }
            if style.bold {
                part.inlinePresentationIntent = .stronglyEmphasized
            }
            if style.italic {
                part.inlinePresentationIntent = (part.inlinePresentationIntent ?? []).union(.emphasized)
            }
            if style.underline {
                part.underlineStyle = .single
            }
            if style.strikethrough {
                part.strikethroughStyle = .single
            }
            if let link = span.link, let url = URL(string: link) {
                part.link = url
            }
            result.append(part)
        }
    }

    static func color(_ color: FfiColor) -> Color? {
        switch color {
        case .default: nil
        case .rgb(let red, let green, let blue):
            Color(red: Double(red) / 255, green: Double(green) / 255, blue: Double(blue) / 255)
        case .palette(let index): paletteColor(Int(index))
        }
    }

    /// The colours of the 16 that a terminal's theme sets.
    private static let ansi: [Color] = [
        Color(red: 0.15, green: 0.16, blue: 0.21),
        Color(red: 1.0, green: 0.43, blue: 0.43),
        Color(red: 0.37, green: 0.94, blue: 0.54),
        Color(red: 0.95, green: 0.98, blue: 0.55),
        Color(red: 0.37, green: 0.68, blue: 1.0),
        Color(red: 0.74, green: 0.58, blue: 0.98),
        Color(red: 0.37, green: 0.94, blue: 1.0),
        Color(red: 0.93, green: 0.93, blue: 0.95),
        Color(red: 0.45, green: 0.47, blue: 0.55),
        Color(red: 1.0, green: 0.55, blue: 0.55),
        Color(red: 0.50, green: 0.98, blue: 0.65),
        Color(red: 1.0, green: 0.99, blue: 0.65),
        Color(red: 0.52, green: 0.77, blue: 1.0),
        Color(red: 0.84, green: 0.70, blue: 1.0),
        Color(red: 0.55, green: 0.98, blue: 1.0),
        .white,
    ]

    /// The 256 colours as xterm has them: the theme's, a cube of 6 levels each, then greys.
    private static func paletteColor(_ index: Int) -> Color {
        if index < 16 {
            return ansi[index]
        }
        if index >= 232 {
            return Color(white: Double(8 + (index - 232) * 10) / 255)
        }
        let level = { (level: Int) in level == 0 ? 0 : Double(55 + level * 40) / 255 }
        let cube = index - 16
        return Color(red: level(cube / 36), green: level(cube / 6 % 6), blue: level(cube % 6))
    }
}
