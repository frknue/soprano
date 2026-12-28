// Wire types for Git, diff review, worktrees, and repository file browsing.

import Foundation

public struct GitStatus: Decodable, Sendable, Hashable {
    public var repoRoot: String
    public var branch: String
    public var ahead: Int
    public var behind: Int
    public var changes: [GitChange]
    public var branches: [String]
    public var worktrees: [GitWorktree]

    enum CodingKeys: String, CodingKey {
        case branch, ahead, behind, changes, branches, worktrees
        case repoRoot = "repo_root"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        repoRoot = c.lenient(.repoRoot, "")
        branch = c.lenient(.branch, "HEAD")
        ahead = c.lenient(.ahead, 0)
        behind = c.lenient(.behind, 0)
        changes = c.lenient(.changes, [])
        branches = c.lenient(.branches, [])
        worktrees = c.lenient(.worktrees, [])
    }

    public init(
        repoRoot: String = "", branch: String = "main", ahead: Int = 0, behind: Int = 0,
        changes: [GitChange] = [], branches: [String] = [], worktrees: [GitWorktree] = []
    ) {
        self.repoRoot = repoRoot
        self.branch = branch
        self.ahead = ahead
        self.behind = behind
        self.changes = changes
        self.branches = branches
        self.worktrees = worktrees
    }
}

public struct GitChange: Decodable, Sendable, Hashable, Identifiable {
    public var path: String
    /// `staged | unstaged | untracked`
    public var area: String
    /// Single-letter git status (`M`, `A`, `D`, `R`, `?`, `U`).
    public var status: String
    public var added: Int?
    public var deleted: Int?

    public var id: String { "\(area):\(path)" }
    public var isStaged: Bool { area == "staged" }

    enum CodingKeys: String, CodingKey { case path, area, status, added, deleted }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = c.lenient(.path, "")
        area = c.lenient(.area, "unstaged")
        status = c.lenient(.status, "M")
        added = c.optional(.added)
        deleted = c.optional(.deleted)
    }

    public init(path: String, area: String, status: String = "M", added: Int? = nil, deleted: Int? = nil) {
        self.path = path
        self.area = area
        self.status = status
        self.added = added
        self.deleted = deleted
    }
}

public struct GitWorktree: Decodable, Sendable, Hashable, Identifiable {
    public var path: String
    public var branch: String
    public var isCurrent: Bool

    public var id: String { path }

    enum CodingKeys: String, CodingKey {
        case path, branch
        case isCurrent = "is_current"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = c.lenient(.path, "")
        branch = c.lenient(.branch, "")
        isCurrent = c.lenient(.isCurrent, false)
    }
}

public struct GitDiff: Decodable, Sendable, Hashable {
    public var path: String
    public var staged: Bool
    public var diff: String
    public var isBinary: Bool
    public var tooLarge: Bool

    enum CodingKeys: String, CodingKey {
        case path, staged, diff
        case isBinary = "is_binary"
        case tooLarge = "too_large"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = c.lenient(.path, "")
        staged = c.lenient(.staged, false)
        diff = c.lenient(.diff, "")
        isBinary = c.lenient(.isBinary, false)
        tooLarge = c.lenient(.tooLarge, false)
    }
}

public struct GitActionResult: Decodable, Sendable, Hashable {
    public var ok: Bool
    public var message: String

    enum CodingKeys: String, CodingKey { case ok, message }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = c.lenient(.ok, true)
        message = c.lenient(.message, "")
    }
}

public struct WorktreeCreated: Decodable, Sendable, Hashable {
    public var ok: Bool
    public var path: String
    public var branch: String

    enum CodingKeys: String, CodingKey { case ok, path, branch }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = c.lenient(.ok, true)
        path = c.lenient(.path, "")
        branch = c.lenient(.branch, "")
    }
}

public struct DirListing: Decodable, Sendable, Hashable {
    public var root: String
    public var path: String
    public var entries: [FileEntry]

    enum CodingKeys: String, CodingKey { case root, path, entries }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        root = c.lenient(.root, "")
        path = c.lenient(.path, "")
        entries = c.lenient(.entries, [])
    }
}

public struct FileEntry: Decodable, Sendable, Hashable, Identifiable {
    public var name: String
    public var path: String
    public var isDir: Bool
    public var size: UInt64
    public var gitStatus: String?

    public var id: String { path }

    enum CodingKeys: String, CodingKey {
        case name, path, size
        case isDir = "is_dir"
        case gitStatus = "git_status"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = c.lenient(.name, "")
        path = c.lenient(.path, "")
        isDir = c.lenient(.isDir, false)
        size = c.lenient(.size, 0)
        gitStatus = c.optional(.gitStatus)
    }
}

public struct FileSearchResult: Decodable, Sendable, Hashable {
    public var root: String
    public var query: String
    public var matches: [String]

    enum CodingKeys: String, CodingKey { case root, query, matches }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        root = c.lenient(.root, "")
        query = c.lenient(.query, "")
        matches = c.lenient(.matches, [])
    }
}

public struct FileContent: Decodable, Sendable, Hashable {
    public var path: String
    public var size: UInt64
    public var isBinary: Bool
    public var isImage: Bool
    public var truncated: Bool
    public var content: String?
    public var base64: String?
    public var mimeType: String?

    enum CodingKeys: String, CodingKey {
        case path, size, truncated, content, base64
        case isBinary = "is_binary"
        case isImage = "is_image"
        case mimeType = "mime_type"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = c.lenient(.path, "")
        size = c.lenient(.size, 0)
        isBinary = c.lenient(.isBinary, false)
        isImage = c.lenient(.isImage, false)
        truncated = c.lenient(.truncated, false)
        content = c.optional(.content)
        base64 = c.optional(.base64)
        mimeType = c.optional(.mimeType)
    }
}

public struct UploadedAttachment: Decodable, Sendable, Hashable {
    public var path: String
    public var name: String

    enum CodingKeys: String, CodingKey { case path, name }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = c.lenient(.path, "")
        name = c.lenient(.name, "")
    }
}

public struct PreviewPort: Decodable, Sendable, Hashable, Identifiable {
    public var port: Int
    public var process: String

    public var id: Int { port }

    enum CodingKeys: String, CodingKey { case port, process }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        port = c.lenient(.port, 0)
        process = c.lenient(.process, "")
    }
}

public struct PreviewPortsResponse: Decodable, Sendable, Hashable {
    public var ports: [PreviewPort]

    enum CodingKeys: String, CodingKey { case ports }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ports = c.lenient(.ports, [])
    }
}

public enum TerminalServerEvent: Decodable, Sendable {
    case output(String)
    case exit(Int)
    case error(String)
    case unknown

    enum CodingKeys: String, CodingKey { case type, data, code, message }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch c.lenient(.type, "") {
        case "output": self = .output(c.lenient(.data, ""))
        case "exit": self = .exit(c.lenient(.code, 0))
        case "error": self = .error(c.lenient(.message, "Terminal error."))
        default: self = .unknown
        }
    }
}
