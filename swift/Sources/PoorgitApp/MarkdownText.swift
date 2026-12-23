import AppKit
import SwiftUI

/// Markdown as GitHub shows it: images are loaded, and of HTML only the images and text show. Each
/// line break is kept in a pull request's description and comments, but not in a file. Text that
/// isn't valid shows as it is.
struct MarkdownText: View {
    let text: String
    /// The folder of the file it is from, which its links and images are relative to.
    let folder: URL?

    init(_ text: String, folder: URL? = nil) {
        self.text = text
        self.folder = folder
    }

    var body: some View {
        MarkdownBlocks(blocks: MarkdownBlock.parse(text, folder: folder))
            .textSelection(.enabled)
            .environment(\.markdownFolder, folder)
            .environment(\.openURL, .safely(folder: folder))
    }
}

extension OpenURLAction {
    /// Opens links that others wrote. As opening a file could run it, one in `folder` is shown in
    /// Finder, and no other is.
    static func safely(folder: URL?) -> Self {
        Self { url in
            guard url.isFileURL else { return .systemAction }
            if let folder, url.isInside(folder) {
                NSWorkspace.shared.activateFileViewerSelecting([url.absoluteURL])
            }
            return .handled
        }
    }
}

extension String {
    /// It without its HTML comments, which templates for pull requests are full of.
    var withoutHTMLComments: String { replacing(#/<!--[\s\S]*?-->/#, with: "") }
}

private extension EnvironmentValues {
    @Entry var markdownFolder: URL?
}

/// A block of Markdown, with the blocks in it or, at the innermost, what it says.
private struct MarkdownBlock {
    enum Content {
        case text(AttributedString)
        case image(URL, alt: String)
    }

    let kind: PresentationIntent.Kind
    let identity: Int
    var blocks: [MarkdownBlock] = []
    var contents: [Content] = []

    static func parse(_ text: String, folder: URL?) -> [MarkdownBlock] {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .full,
            failurePolicy: .returnPartiallyParsedIfPossible
        )
        guard let parsed = try? AttributedString(markdown: text, options: options, baseURL: folder) else {
            return [MarkdownBlock(kind: .paragraph, identity: 0, contents: [.text(AttributedString(text))])]
        }
        var blocks: [MarkdownBlock] = []
        for run in parsed.runs {
            // HTML outside a paragraph is in no block, and those that are count from 1.
            let path = run.presentationIntent?.components.reversed().map { ($0.kind, $0.identity) }
                ?? [(.paragraph, -blocks.count)]
            for content in contents(of: run, in: parsed, folder: folder) {
                add(content, at: path[...], to: &blocks)
            }
        }
        return blocks
    }

    private static func add(
        _ content: Content,
        at path: ArraySlice<(PresentationIntent.Kind, Int)>,
        to blocks: inout [MarkdownBlock]
    ) {
        guard let (kind, identity) = path.first else { return }
        if blocks.last?.identity != identity {
            blocks.append(MarkdownBlock(kind: kind, identity: identity))
        }
        let last = blocks.count - 1
        if path.count > 1 {
            add(content, at: path.dropFirst(), to: &blocks[last].blocks)
        } else if case .text(let more) = content, case .text(let text) = blocks[last].contents.last {
            blocks[last].contents[blocks[last].contents.count - 1] = .text(text + more)
        } else {
            blocks[last].contents.append(content)
        }
    }

    private static func contents(
        of run: AttributedString.Runs.Run,
        in parsed: AttributedString,
        folder: URL?
    ) -> [Content] {
        var text = AttributedString(parsed[run.range])
        text.presentationIntent = nil
        if let url = run.imageURL {
            return [.image(url, alt: String(text.characters))]
        }
        let intent = run.inlinePresentationIntent ?? []
        if folder != nil, intent.contains(.softBreak) {
            return [.text(" ")]
        }
        if !intent.isDisjoint(with: [.softBreak, .lineBreak]) {
            return [.text("\n")]
        }
        if !intent.isDisjoint(with: [.inlineHTML, .blockHTML]) {
            let html = String(text.characters)
            return contents(
                ofHTML: intent.contains(.blockHTML) ? html.trimmingCharacters(in: .newlines) : html,
                folder: folder
            )
        }
        return [.text(text)]
    }

    private static func contents(ofHTML html: String, folder: URL?) -> [Content] {
        let html = html.withoutHTMLComments
        let images = html.matches(of: #/<img\b[^>]*>/#.ignoresCase()).compactMap { tag -> Content? in
            guard let source = attribute("src", of: tag.output), let url = URL(string: source, relativeTo: folder) else {
                return nil
            }
            return .image(url, alt: attribute("alt", of: tag.output) ?? "")
        }
        let text = html
            .replacing(#/<br\s*/?>/#.ignoresCase(), with: "\n")
            .replacing(#/<[^>]*>/#, with: "")
        let isBreak = html.contains(#/<br\b/#.ignoresCase())
        return (text.isBlank && !isBreak ? [] : [.text(AttributedString(text))]) + images
    }

    private static func attribute(_ name: String, of tag: Substring) -> String? {
        let attributes = tag.matches(of: #/([a-zA-Z-]+)\s*=\s*["']([^"']*)["']/#)
        return attributes.first { $0.output.1.lowercased() == name }.map { String($0.output.2) }
    }

    /// Whether it is a task of a list, and is done, taking its box out of the text.
    mutating func takeTask() -> Bool? {
        guard case .text(var text) = blocks.first?.contents.first else { return nil }
        let start = String(text.characters.prefix(4))
        guard ["[ ] ", "[x] ", "[X] "].contains(start) else { return nil }
        text.characters.removeFirst(4)
        blocks[0].contents[0] = .text(text)
        return start != "[ ] "
    }
}

private struct MarkdownBlocks: View {
    let blocks: [MarkdownBlock]
    var spacing: CGFloat = 10

    var body: some View {
        VStack(alignment: .leading, spacing: spacing) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                MarkdownBlockView(block: block)
            }
        }
    }
}

private struct MarkdownBlockView: View {
    let block: MarkdownBlock

    var body: some View {
        switch block.kind {
        case .header(let level):
            contents
                .font(level == 1 ? .title2.bold() : level == 2 ? .title3.bold() : .headline)
                .padding(.top, 6)
                .accessibilityAddTraits(.isHeader)
        case .orderedList, .unorderedList:
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(block.blocks.enumerated()), id: \.offset) { _, item in
                    listItem(item)
                }
            }
        case .blockQuote:
            MarkdownBlocks(blocks: block.blocks)
                .foregroundStyle(.secondary)
                .padding(.leading, 12)
                .overlay(alignment: .leading) {
                    Rectangle().fill(.separator).frame(width: 3)
                }
        case .codeBlock:
            ScrollView(.horizontal) {
                Text(code)
                    .font(Font(CellStyle.font))
                    .fixedSize()
                    .padding(10)
            }
            .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 6))
        case .table(let columns):
            table(columns)
        case .thematicBreak:
            Divider()
        default:
            contents
        }
    }

    private var contents: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(block.contents.enumerated()), id: \.offset) { _, content in
                switch content {
                case .text(let text):
                    if !String(text.characters).isBlank {
                        InlineText(text: text)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                case .image(let url, let alt):
                    MarkdownImage(url: url, alt: alt)
                }
            }
        }
    }

    private var code: String {
        let texts = block.contents.map { content in
            if case .text(let text) = content { String(text.characters) } else { "" }
        }
        return texts.joined().trimmingCharacters(in: .newlines)
    }

    private func listItem(_ item: MarkdownBlock) -> some View {
        var item = item
        let isDone = item.takeTask()
        return HStack(alignment: .firstTextBaseline, spacing: 6) {
            Group {
                if let isDone {
                    Image(systemName: isDone ? "checkmark.square.fill" : "square")
                        .accessibilityLabel(isDone ? "Done" : "Not done")
                } else if case .orderedList = block.kind, case .listItem(let ordinal) = item.kind {
                    Text("\(ordinal).")
                        .monospacedDigit()
                } else {
                    Text("•")
                }
            }
            .foregroundStyle(.secondary)
            .frame(minWidth: 16, alignment: .trailing)
            MarkdownBlocks(blocks: item.blocks, spacing: 4)
        }
    }

    private func table(_ columns: [PresentationIntent.TableColumn]) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 6) {
            ForEach(Array(block.blocks.enumerated()), id: \.offset) { index, row in
                GridRow {
                    ForEach(columns.indices, id: \.self) { column in
                        // A cell with nothing in it isn't there.
                        let cell = row.blocks.first { $0.kind == .tableCell(columnIndex: column) }
                        Group {
                            if let cell {
                                MarkdownBlockView(block: cell)
                            } else {
                                Text("")
                            }
                        }
                        .fontWeight(index == 0 ? .semibold : nil)
                        .gridColumnAlignment(columns[column].alignment.horizontal)
                    }
                }
                if index < block.blocks.count - 1 {
                    Divider()
                        .gridCellUnsizedAxes(.horizontal)
                }
            }
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// Text with its inline code shaded. Before macOS 15 the shade has square corners and no padding.
private struct InlineText: View {
    private static let padding: CGFloat = 2

    let text: AttributedString

    var body: some View {
        if #available(macOS 15, *) {
            spaced.runs.reduce(Text(verbatim: "")) { joined, run in
                let part = Text(AttributedString(spaced[run.range]))
                return joined + (run.isCode ? part.customAttribute(InlineCode()) : part)
            }
            // Text that can be selected isn't drawn by a `TextRenderer`.
            .backgroundPreferenceValue(Text.LayoutKey.self) { layouts in
                GeometryReader { geometry in
                    ForEach(Array(layouts.flatMap { shades(of: $0, in: geometry) }.enumerated()), id: \.offset) {
                        RoundedRectangle(cornerRadius: 4)
                            .fill(.primary.opacity(0.15))
                            .frame(width: $1.width, height: $1.height)
                            .offset(x: $1.minX, y: $1.minY)
                    }
                }
            }
        } else {
            Text(shaded)
        }
    }

    /// With room for the padding on both sides of each piece of code, made by kerning the character
    /// before it and its last.
    private var spaced: AttributedString {
        var spaced = text
        for run in text.runs where run.isCode {
            for end in [run.range.lowerBound, run.range.upperBound] where end > text.startIndex {
                spaced[text.characters.index(before: end)..<end].swiftUI.kern = Self.padding
            }
        }
        return spaced
    }

    /// One for each piece of code in a line, which is several runs where its font or style changes.
    @available(macOS 15, *)
    private func shades(of text: Text.LayoutKey.AnchoredLayout, in geometry: GeometryProxy) -> [CGRect] {
        let origin = geometry[text.origin]
        return text.layout.flatMap { line in
            var shades: [CGRect] = []
            var isInCode = false
            for run in line {
                let isCode = run[InlineCode.self] != nil
                if isCode {
                    let bounds = run.typographicBounds.rect
                    shades.append(isInCode ? shades.removeLast().union(bounds) : bounds)
                }
                isInCode = isCode
            }
            // The kerning of the last character is already in the bounds.
            return shades.map { shade in
                CGRect(
                    x: origin.x + shade.minX - Self.padding,
                    y: origin.y + shade.minY,
                    width: shade.width + Self.padding,
                    height: shade.height
                )
            }
        }
    }

    private var shaded: AttributedString {
        var shaded = text
        for run in text.runs where run.isCode {
            shaded[run.range].swiftUI.backgroundColor = .primary.opacity(0.15)
        }
        return shaded
    }
}

private extension AttributedString.Runs.Run {
    var isCode: Bool { self.inlinePresentationIntent?.contains(.code) == true }
}

@available(macOS 15, *)
private struct InlineCode: TextAttribute {}

private extension PresentationIntent.TableColumn.Alignment {
    var horizontal: HorizontalAlignment {
        switch self {
        case .center: .center
        case .right: .trailing
        default: .leading
        }
    }
}

/// An image at its own size, or as wide as there is room for, that opens in the browser. One that
/// can't be loaded shows as a link.
private struct MarkdownImage: View {
    let url: URL
    let alt: String
    @Environment(\.markdownFolder) private var folder
    @State private var image: NSImage?
    @State private var hasFailed = false

    /// Those loaded, as scrolling one out of view and back makes its view again.
    @MainActor private static let loaded = NSCache<NSURL, NSImage>()

    var body: some View {
        Link(destination: url) {
            if let image {
                Image(nsImage: image)
                    .resizable()
                    .scaledToFit()
                    .frame(maxWidth: image.size.width, alignment: .leading)
                    .clipShape(RoundedRectangle(cornerRadius: 4))
            } else if hasFailed {
                Label(alt.isBlank ? url.absoluteString : alt, systemImage: "photo")
            } else {
                ProgressView()
                    .controlSize(.small)
                    .frame(width: 120, height: 80)
                    .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 4))
            }
        }
        .help(alt)
        .accessibilityLabel(alt.isBlank ? "Image" : alt)
        .task(id: url) { await load() }
    }

    private func load() async {
        image = Self.loaded.object(forKey: url as NSURL)
        guard image == nil else { return }
        // Others write these, so one mustn't read a file elsewhere or use a plain connection.
        guard url.scheme == "https" || folder.map(url.isInside) == true,
            let (data, _) = try? await URLSession.shared.data(from: url),
            let read = NSImage(data: data)
        else {
            hasFailed = !Task.isCancelled
            return
        }
        Self.loaded.setObject(read, forKey: url as NSURL)
        image = read
    }
}
