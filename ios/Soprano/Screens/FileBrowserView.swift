import SopranoKit
import SwiftUI
import UIKit

/// Repository file explorer with folder breadcrumbs, fuzzy file search, and syntax-highlighted /
/// markdown / image previews.
struct FileBrowserSheet: View {
    let cwd: String
    let title: String
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette

    var body: some View {
        NavigationStack {
            FileDirectoryView(cwd: cwd, relativePath: "", title: title)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Done") { dismiss() }
                    }
                }
        }
    }
}

struct FileDirectoryView: View {
    let cwd: String
    let relativePath: String
    let title: String
    @Environment(AppModel.self) private var model
    @Environment(\.palette) private var palette
    @State private var listing: DirListing?
    @State private var searchResults: [String]?
    @State private var query = ""
    @State private var error: String?
    @State private var loading = true

    var body: some View {
        Group {
            if let matches = searchResults, !query.trimmingCharacters(in: .whitespaces).isEmpty {
                List {
                    if matches.isEmpty {
                        Placeholder(systemImage: "magnifyingglass", message: "No matching files.")
                            .listRowBackground(Color.clear)
                    } else {
                        ForEach(matches, id: \.self) { path in
                            NavigationLink {
                                FilePreviewView(cwd: cwd, relativePath: path)
                            } label: {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text((path as NSString).lastPathComponent)
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(palette.foreground)
                                    Text(path)
                                        .font(.caption.monospaced())
                                        .foregroundStyle(palette.dim)
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                }
                            }
                            .listRowBackground(palette.background)
                        }
                    }
                }
                .listStyle(.plain)
                .scrollContentBackground(.hidden)
            } else if loading && listing == nil {
                Placeholder(loading: true, message: "Loading files…")
            } else if let error, listing == nil {
                Placeholder(systemImage: "exclamationmark.triangle", message: error) {
                    Button("Try again") { Task { await load() } }.buttonStyle(QuietButtonStyle())
                }
            } else if let listing {
                List(listing.entries) { entry in
                    NavigationLink {
                        if entry.isDir {
                            FileDirectoryView(cwd: cwd, relativePath: entry.path, title: entry.name)
                        } else {
                            FilePreviewView(cwd: cwd, relativePath: entry.path)
                        }
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: entry.isDir ? "folder.fill" : fileIcon(entry.name))
                                .foregroundStyle(entry.isDir ? palette.accent : palette.muted)
                                .frame(width: 20)
                            Text(entry.name)
                                .font(.body)
                                .foregroundStyle(palette.foreground)
                                .lineLimit(1)
                            Spacer()
                            if let status = entry.gitStatus {
                                Text(status)
                                    .font(.caption.weight(.bold).monospaced())
                                    .foregroundStyle(status == "?" || status == "A" ? palette.done : palette.approval)
                            }
                            if !entry.isDir && entry.size > 0 {
                                Text(ByteCountFormatter.string(fromByteCount: Int64(entry.size), countStyle: .file))
                                    .font(.caption)
                                    .foregroundStyle(palette.dim)
                            }
                        }
                    }
                    .listRowBackground(palette.background)
                    .listRowSeparatorTint(palette.border)
                }
                .listStyle(.plain)
                .scrollContentBackground(.hidden)
                .refreshable { await load() }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(palette.background.ignoresSafeArea())
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
        .searchable(text: $query, prompt: "Search files in repo")
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .task { await load() }
        .task(id: query) {
            let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else {
                searchResults = nil
                return
            }
            try? await Task.sleep(for: .milliseconds(200))
            guard !Task.isCancelled else { return }
            if let result = try? await model.withService({ try await $0.searchFiles(cwd: cwd, query: trimmed) }) {
                searchResults = result.matches
            }
        }
    }

    private func load() async {
        loading = true
        error = nil
        do {
            listing = try await model.withService { try await $0.listFiles(cwd: cwd, path: relativePath) }
        } catch {
            self.error = error.localizedDescription
        }
        loading = false
    }

    private func fileIcon(_ name: String) -> String {
        let ext = (name as NSString).pathExtension.lowercased()
        switch ext {
        case "png", "jpg", "jpeg", "gif", "webp", "heic", "svg": return "photo"
        case "md", "txt", "rst": return "doc.richtext"
        case "json", "yaml", "yml", "toml": return "curlybraces"
        case "sh", "bash", "zsh": return "terminal"
        default: return "doc.text"
        }
    }
}

struct FilePreviewView: View {
    let cwd: String
    let relativePath: String
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var file: FileContent?
    @State private var error: String?
    @State private var loading = true
    @State private var renderMarkdown = true

    private var isMarkdown: Bool {
        let ext = (relativePath as NSString).pathExtension.lowercased()
        return ext == "md" || ext == "markdown"
    }

    var body: some View {
        Group {
            if loading {
                Placeholder(loading: true, message: "Reading file…")
            } else if let error {
                Placeholder(systemImage: "exclamationmark.triangle", message: error)
            } else if let file {
                if file.isImage, let b64 = file.base64, let data = Data(base64Encoded: b64), let uiImage = UIImage(data: data) {
                    ScrollView([.horizontal, .vertical]) {
                        Image(uiImage: uiImage)
                            .resizable()
                            .scaledToFit()
                            .padding(16)
                    }
                } else if file.isBinary {
                    Placeholder(
                        systemImage: "doc.zipper",
                        message: "Binary file (\(ByteCountFormatter.string(fromByteCount: Int64(file.size), countStyle: .file)))."
                    )
                } else if let text = file.content {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 10) {
                            if isMarkdown && renderMarkdown {
                                MarkdownView(text)
                            } else {
                                let lang = SyntaxHighlight.language(forPath: file.path)
                                let lines = text.split(separator: "\n", omittingEmptySubsequences: false).map {
                                    DiffLine(kind: .context, text: String($0))
                                }
                                DiffView(lines: lines, plain: true, language: lang)
                            }
                            if file.truncated {
                                Text("File truncated at 256 KB on mobile.")
                                    .font(.caption)
                                    .foregroundStyle(palette.dim)
                            }
                        }
                        .padding(14)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(palette.background.ignoresSafeArea())
        .navigationTitle((relativePath as NSString).lastPathComponent)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if isMarkdown {
                    Button {
                        renderMarkdown.toggle()
                    } label: {
                        Image(systemName: renderMarkdown ? "chevron.left.forwardslash.chevron.right" : "doc.richtext")
                    }
                    .accessibilityLabel(renderMarkdown ? "Show source" : "Render Markdown")
                }
                if let text = file?.content {
                    Button {
                        UIPasteboard.general.string = text
                        toasts.show("Copied file contents")
                    } label: {
                        Image(systemName: "doc.on.doc")
                    }
                    .accessibilityLabel("Copy")
                }
            }
        }
        .task { await load() }
    }

    private func load() async {
        loading = true
        error = nil
        do {
            file = try await model.withService { try await $0.readFile(cwd: cwd, path: relativePath) }
        } catch {
            self.error = error.localizedDescription
        }
        loading = false
    }
}
