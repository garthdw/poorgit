import SwiftUI

struct DiffView: View {
    let title: String
    let rows: [FfiDiffRow]
    let done: Bool
    let loading: Bool
    /// Asks for more rows once the last one read is scrolled into view.
    let onReachEnd: () -> Void

    var body: some View {
        let lines = lines
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Text(title)
                    .font(.callout.weight(.semibold))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer()
                if loading {
                    ProgressView()
                        .controlSize(.small)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)

            Divider()

            // A two-axis scroll view centres content narrower than itself, and an unbounded
            // `maxWidth` inside it has no width to fill, so lines size to their text and the stack
            // is pinned to the top leading corner at least as large as the viewport.
            GeometryReader { geometry in
                ScrollView([.vertical, .horizontal]) {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(lines, id: \.id) { item in
                            Text(attributedLine(item.line))
                                .font(.system(.body, design: .monospaced))
                                .textSelection(.enabled)
                                .fixedSize()
                                .padding(.horizontal, 10)
                                .padding(.vertical, 1)
                                .frame(minWidth: geometry.size.width, alignment: .leading)
                                .background(backgroundColor(for: item.line))
                                .onAppear {
                                    if !done && item.id == lines.last?.id {
                                        onReachEnd()
                                    }
                                }
                        }
                    }
                    .padding(.vertical, 6)
                    .frame(
                        minWidth: geometry.size.width,
                        minHeight: geometry.size.height,
                        alignment: .topLeading
                    )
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

    /// Every row's lines in one list: a lazy stack flattens nested `ForEach`es, so ids must be
    /// unique across rows, not only within one.
    private var lines: [(id: String, line: FfiDiffLine)] {
        rows.flatMap { row in
            row.lines.enumerated().map { offset, line in ("\(row.index):\(offset)", line) }
        }
    }

    private func attributedLine(_ line: FfiDiffLine) -> AttributedString {
        var result = AttributedString()
        for span in line.spans {
            var part = AttributedString(span.text)
            let fg = span.style.inverse ? span.style.bg : span.style.fg
            let bg = span.style.inverse ? span.style.fg : span.style.bg

            if let color = resolveColor(fg) {
                part.foregroundColor = span.style.faint ? color.opacity(0.6) : color
            } else if span.style.faint {
                part.foregroundColor = .secondary
            }
            if let color = resolveColor(bg) {
                part.backgroundColor = color
            }
            if span.style.bold {
                part.inlinePresentationIntent = .stronglyEmphasized
            }
            if span.style.italic {
                part.inlinePresentationIntent = (part.inlinePresentationIntent ?? []).union(.emphasized)
            }
            if span.style.underline {
                part.underlineStyle = .single
            }
            if span.style.strikethrough {
                part.strikethroughStyle = .single
            }
            if let linkString = span.link, let url = URL(string: linkString) {
                part.link = url
            }
            result.append(part)
        }
        return result
    }

    private func backgroundColor(for line: FfiDiffLine) -> Color {
        if let restStyle = line.restStyle, let color = resolveColor(restStyle.bg) {
            return color
        }
        return .clear
    }

    private func resolveColor(_ color: FfiColor) -> Color? {
        switch color {
        case .default:
            return nil
        case .rgb(let r, let g, let b):
            return Color(red: Double(r) / 255.0, green: Double(g) / 255.0, blue: Double(b) / 255.0)
        case .palette(let index):
            return ansiColor(index)
        }
    }

    private func ansiColor(_ index: UInt8) -> Color {
        switch index {
        case 0: return Color(red: 0.15, green: 0.16, blue: 0.21)
        case 1: return Color(red: 1.0, green: 0.43, blue: 0.43)
        case 2: return Color(red: 0.37, green: 0.94, blue: 0.54)
        case 3: return Color(red: 0.95, green: 0.98, blue: 0.55)
        case 4: return Color(red: 0.37, green: 0.68, blue: 1.0)
        case 5: return Color(red: 0.74, green: 0.58, blue: 0.98)
        case 6: return Color(red: 0.37, green: 0.94, blue: 1.0)
        case 7: return Color(red: 0.93, green: 0.93, blue: 0.95)
        case 8: return Color(red: 0.45, green: 0.47, blue: 0.55)
        case 9: return Color(red: 1.0, green: 0.55, blue: 0.55)
        case 10: return Color(red: 0.50, green: 0.98, blue: 0.65)
        case 11: return Color(red: 1.0, green: 0.99, blue: 0.65)
        case 12: return Color(red: 0.52, green: 0.77, blue: 1.0)
        case 13: return Color(red: 0.84, green: 0.70, blue: 1.0)
        case 14: return Color(red: 0.55, green: 0.98, blue: 1.0)
        case 15: return .white
        default:
            return Color.primary
        }
    }
}
