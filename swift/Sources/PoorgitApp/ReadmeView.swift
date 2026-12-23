import SwiftUI

struct Readme: Equatable {
    let folder: URL
    let text: String

    /// The Markdown README at the top of the repository that `path` is in, if it has one.
    init?(repositoryAt path: String) {
        let files = FileManager.default
        var folder = URL(fileURLWithPath: path, isDirectory: true).standardizedFileURL
        while !files.fileExists(atPath: folder.appending(path: ".git").path) {
            guard folder.pathComponents.count > 1 else { return nil }
            folder.deleteLastPathComponent()
        }
        guard let names = try? files.contentsOfDirectory(atPath: folder.path),
            let name = names.first(where: { ["readme.md", "readme.markdown"].contains($0.lowercased()) }),
            let text = try? String(contentsOf: folder.appending(path: name), encoding: .utf8),
            !text.isBlank
        else { return nil }
        self.folder = folder
        self.text = text
    }
}

struct ReadmeView: View {
    let readme: Readme

    var body: some View {
        ScrollView {
            MarkdownText(readme.text, folder: readme.folder)
                .frame(maxWidth: 820, alignment: .leading)
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

extension URL {
    /// Whether it is a file in `folder`, wherever symbolic links lead.
    func isInside(_ folder: URL) -> Bool {
        let folder = folder.resolvingSymlinksInPath().pathComponents
        let file = absoluteURL.resolvingSymlinksInPath().pathComponents
        return isFileURL && file.count > folder.count && file.starts(with: folder)
    }
}
