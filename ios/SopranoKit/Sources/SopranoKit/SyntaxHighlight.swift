// Lightweight, Foundation-only syntax tokenizer for code blocks, diffs, and the file viewer.

import Foundation

public enum SyntaxTokenKind: Sendable, Hashable {
    case plain
    case keyword
    case type
    case string
    case comment
    case number
    case preprocessor
    case function
}

public struct SyntaxToken: Sendable, Hashable {
    public var text: String
    public var kind: SyntaxTokenKind

    public init(_ text: String, _ kind: SyntaxTokenKind) {
        self.text = text
        self.kind = kind
    }
}

public enum SyntaxHighlight {
    /// Infers a canonical language name from a file path or extension.
    public static func language(forPath path: String) -> String {
        let base = (path as NSString).lastPathComponent.lowercased()
        if base == "dockerfile" || base.hasPrefix("dockerfile.") { return "bash" }
        if base == "makefile" || base == "justfile" { return "bash" }
        let ext = (base as NSString).pathExtension
        switch ext {
        case "swift": return "swift"
        case "rs": return "rust"
        case "ts", "mts", "cts": return "ts"
        case "tsx": return "tsx"
        case "js", "mjs", "cjs": return "js"
        case "jsx": return "jsx"
        case "py", "pyi": return "python"
        case "go": return "go"
        case "json", "jsonc", "webmanifest": return "json"
        case "yml", "yaml": return "yaml"
        case "toml": return "toml"
        case "sh", "bash", "zsh", "fish": return "bash"
        case "sql": return "sql"
        case "html", "htm", "xml", "svg", "liquid", "astro", "erb": return "html"
        case "css", "scss", "less": return "css"
        case "c", "h", "cc", "cpp", "cxx", "hpp", "m", "mm": return "c"
        case "rb": return "ruby"
        case "java", "kt", "kts": return "kotlin"
        case "tf", "hcl": return "hcl"
        case "proto": return "proto"
        case "nix": return "nix"
        default: return ext
        }
    }

    public static func tokenize(_ source: String, language rawLanguage: String) -> [SyntaxToken] {
        guard !source.isEmpty else { return [] }
        let lang = normalize(rawLanguage)
        guard let spec = specs[lang] else { return [SyntaxToken(source, .plain)] }
        return scan(source, spec: spec)
    }

    private struct Spec: Sendable {
        let keywords: Set<String>
        let lineComment: String?
        let blockComments: Bool
        let hashComment: Bool
        let backtickString: Bool
        let singleQuoteString: Bool
        let highlightTypes: Bool
        let isJSON: Bool
        let isMarkup: Bool
    }

    private static func normalize(_ raw: String) -> String {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "swift": "swift"
        case "rs", "rust": "rust"
        case "ts", "tsx", "typescript", "js", "jsx", "javascript", "mjs", "cjs": "js"
        case "py", "python": "python"
        case "go", "golang": "go"
        case "json", "jsonc": "json"
        case "yml", "yaml", "toml": "yaml"
        case "sh", "bash", "zsh", "shell", "fish": "bash"
        case "sql": "sql"
        case "html", "xml", "svg", "liquid", "astro", "erb": "html"
        case "css", "scss", "less": "css"
        case "c", "h", "cpp", "c++", "cc", "hpp", "objc", "m", "mm", "java", "kt", "kotlin", "proto": "c"
        case "rb", "ruby": "ruby"
        case "tf", "hcl", "nix": "hcl"
        default: raw.lowercased()
        }
    }

    private static let specs: [String: Spec] = [
        "swift": Spec(
            keywords: [
                "actor", "as", "async", "await", "break", "case", "catch", "class", "continue", "default",
                "defer", "do", "else", "enum", "extension", "fallthrough", "false", "fileprivate", "for",
                "func", "guard", "if", "import", "in", "init", "inout", "internal", "is", "let", "nil",
                "nonisolated", "open", "operator", "private", "protocol", "public", "repeat", "rethrows",
                "return", "self", "Self", "some", "static", "struct", "subscript", "super", "switch",
                "throw", "throws", "true", "try", "typealias", "var", "where", "while", "any", "sending",
            ],
            lineComment: "//", blockComments: true, hashComment: false, backtickString: false,
            singleQuoteString: false, highlightTypes: true, isJSON: false, isMarkup: false
        ),
        "rust": Spec(
            keywords: [
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
                "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
                "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
                "type", "unsafe", "use", "where", "while", "Some", "None", "Ok", "Err",
            ],
            lineComment: "//", blockComments: true, hashComment: false, backtickString: false,
            singleQuoteString: false, highlightTypes: true, isJSON: false, isMarkup: false
        ),
        "js": Spec(
            keywords: [
                "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
                "default", "delete", "do", "else", "enum", "export", "extends", "false", "finally", "for",
                "from", "function", "if", "implements", "import", "in", "instanceof", "interface", "let",
                "new", "null", "of", "private", "protected", "public", "readonly", "return", "static",
                "super", "switch", "this", "throw", "true", "try", "type", "typeof", "undefined", "var",
                "void", "while", "yield",
            ],
            lineComment: "//", blockComments: true, hashComment: false, backtickString: true,
            singleQuoteString: true, highlightTypes: true, isJSON: false, isMarkup: false
        ),
        "python": Spec(
            keywords: [
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
                "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is",
                "lambda", "match", "None", "nonlocal", "not", "or", "pass", "raise", "return", "self",
                "True", "try", "while", "with", "yield",
            ],
            lineComment: nil, blockComments: false, hashComment: true, backtickString: false,
            singleQuoteString: true, highlightTypes: true, isJSON: false, isMarkup: false
        ),
        "go": Spec(
            keywords: [
                "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough",
                "false", "for", "func", "go", "goto", "if", "import", "interface", "map", "nil", "package",
                "range", "return", "select", "struct", "switch", "true", "type", "var",
            ],
            lineComment: "//", blockComments: true, hashComment: false, backtickString: true,
            singleQuoteString: true, highlightTypes: true, isJSON: false, isMarkup: false
        ),
        "json": Spec(
            keywords: ["true", "false", "null"],
            lineComment: "//", blockComments: true, hashComment: false, backtickString: false,
            singleQuoteString: false, highlightTypes: false, isJSON: true, isMarkup: false
        ),
        "yaml": Spec(
            keywords: ["true", "false", "null", "yes", "no"],
            lineComment: nil, blockComments: false, hashComment: true, backtickString: false,
            singleQuoteString: true, highlightTypes: false, isJSON: false, isMarkup: false
        ),
        "bash": Spec(
            keywords: [
                "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if",
                "in", "local", "readonly", "return", "set", "shift", "then", "trap", "unset", "until",
                "while", "true", "false",
            ],
            lineComment: nil, blockComments: false, hashComment: true, backtickString: true,
            singleQuoteString: true, highlightTypes: false, isJSON: false, isMarkup: false
        ),
        "sql": Spec(
            keywords: [
                "SELECT", "FROM", "WHERE", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "ON", "AS", "AND",
                "OR", "NOT", "IN", "IS", "NULL", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE",
                "CREATE", "TABLE", "INDEX", "ALTER", "DROP", "ORDER", "BY", "GROUP", "HAVING", "LIMIT",
                "DISTINCT", "CASE", "WHEN", "THEN", "ELSE", "END", "select", "from", "where", "join",
                "left", "right", "inner", "on", "as", "and", "or", "not", "in", "is", "null", "insert",
                "into", "values", "update", "set", "delete", "create", "table", "order", "by", "group",
                "limit", "case", "when", "then", "else", "end",
            ],
            lineComment: "--", blockComments: true, hashComment: false, backtickString: true,
            singleQuoteString: true, highlightTypes: false, isJSON: false, isMarkup: false
        ),
        "c": Spec(
            keywords: [
                "auto", "bool", "break", "case", "catch", "char", "class", "const", "constexpr", "continue",
                "default", "delete", "do", "double", "else", "enum", "extern", "false", "final", "float",
                "for", "fun", "if", "import", "in", "inline", "int", "interface", "long", "message",
                "namespace", "new", "nil", "null", "nullptr", "override", "package", "private", "protected",
                "public", "return", "short", "signed", "sizeof", "static", "struct", "super", "switch",
                "template", "this", "throw", "true", "try", "typedef", "typename", "union", "unsigned",
                "using", "val", "var", "virtual", "void", "volatile", "while",
            ],
            lineComment: "//", blockComments: true, hashComment: false, backtickString: false,
            singleQuoteString: true, highlightTypes: true, isJSON: false, isMarkup: false
        ),
        "css": Spec(
            keywords: [
                "important", "from", "to", "inherit", "initial", "unset", "none", "auto", "flex", "grid",
                "block", "inline", "relative", "absolute", "fixed", "sticky", "solid", "transparent",
            ],
            lineComment: "//", blockComments: true, hashComment: false, backtickString: false,
            singleQuoteString: true, highlightTypes: false, isJSON: false, isMarkup: false
        ),
        "html": Spec(
            keywords: ["if", "elsif", "else", "endif", "for", "endfor", "assign", "capture", "endcapture", "render", "include", "unless", "endunless"],
            lineComment: nil, blockComments: false, hashComment: false, backtickString: false,
            singleQuoteString: true, highlightTypes: false, isJSON: false, isMarkup: true
        ),
        "ruby": Spec(
            keywords: [
                "alias", "and", "begin", "break", "case", "class", "def", "do", "else", "elsif", "end",
                "ensure", "false", "for", "if", "in", "module", "next", "nil", "not", "or", "redo",
                "rescue", "retry", "return", "self", "super", "then", "true", "undef", "unless", "until",
                "when", "while", "yield",
            ],
            lineComment: nil, blockComments: false, hashComment: true, backtickString: true,
            singleQuoteString: true, highlightTypes: true, isJSON: false, isMarkup: false
        ),
        "hcl": Spec(
            keywords: [
                "resource", "data", "variable", "output", "locals", "module", "provider", "terraform",
                "for", "in", "if", "then", "else", "let", "with", "inherit", "true", "false", "null",
            ],
            lineComment: "//", blockComments: true, hashComment: true, backtickString: false,
            singleQuoteString: false, highlightTypes: false, isJSON: false, isMarkup: false
        ),
    ]

    private static func scan(_ source: String, spec: Spec) -> [SyntaxToken] {
        var tokens: [SyntaxToken] = []
        let chars = Array(source)
        let count = chars.count
        var i = 0
        var plainStart = 0

        func flushPlain(_ end: Int) {
            if end > plainStart {
                append(String(chars[plainStart..<end]), .plain, to: &tokens)
            }
        }

        while i < count {
            let ch = chars[i]

            // HTML comments: <!-- ... -->
            if spec.isMarkup && ch == "<" && i + 3 < count
                && chars[i + 1] == "!" && chars[i + 2] == "-" && chars[i + 3] == "-"
            {
                flushPlain(i)
                let start = i
                i += 4
                while i + 2 < count && !(chars[i] == "-" && chars[i + 1] == "-" && chars[i + 2] == ">") {
                    i += 1
                }
                i = min(count, i + 3)
                append(String(chars[start..<i]), .comment, to: &tokens)
                plainStart = i
                continue
            }

            // Line comments (// or --)
            if let lc = spec.lineComment, matches(chars, at: i, lc) {
                flushPlain(i)
                let start = i
                while i < count && chars[i] != "\n" { i += 1 }
                append(String(chars[start..<i]), .comment, to: &tokens)
                plainStart = i
                continue
            }

            // Block comments (/* ... */)
            if spec.blockComments && ch == "/" && i + 1 < count && chars[i + 1] == "*" {
                flushPlain(i)
                let start = i
                i += 2
                while i + 1 < count && !(chars[i] == "*" && chars[i + 1] == "/") { i += 1 }
                i = min(count, i + 2)
                append(String(chars[start..<i]), .comment, to: &tokens)
                plainStart = i
                continue
            }

            // Hash comments (# ...)
            if spec.hashComment && ch == "#" {
                flushPlain(i)
                let start = i
                while i < count && chars[i] != "\n" { i += 1 }
                append(String(chars[start..<i]), .comment, to: &tokens)
                plainStart = i
                continue
            }

            // Preprocessor / attributes (@MainActor, #if, #[derive])
            if (ch == "@" || (ch == "#" && !spec.hashComment)) && i + 1 < count && isIdentStart(chars[i + 1]) {
                flushPlain(i)
                let start = i
                i += 1
                while i < count && isIdentContinue(chars[i]) { i += 1 }
                append(String(chars[start..<i]), .preprocessor, to: &tokens)
                plainStart = i
                continue
            }

            // Strings ("...", '...', `...`)
            if ch == "\"" || (spec.singleQuoteString && ch == "'") || (spec.backtickString && ch == "`") {
                flushPlain(i)
                let quote = ch
                let start = i
                i += 1
                while i < count {
                    if chars[i] == "\\" && i + 1 < count {
                        i += 2
                        continue
                    }
                    if chars[i] == quote {
                        i += 1
                        break
                    }
                    if chars[i] == "\n" && quote != "`" { break }
                    i += 1
                }
                var kind: SyntaxTokenKind = .string
                if spec.isJSON {
                    var look = i
                    while look < count && (chars[look] == " " || chars[look] == "\t") { look += 1 }
                    if look < count && chars[look] == ":" { kind = .preprocessor }
                }
                append(String(chars[start..<i]), kind, to: &tokens)
                plainStart = i
                continue
            }

            // HTML / XML tags: <tagName or </tagName
            if spec.isMarkup && ch == "<" {
                var j = i + 1
                if j < count && chars[j] == "/" { j += 1 }
                if j < count && isIdentStart(chars[j]) {
                    flushPlain(j)
                    let start = j
                    while j < count && (isIdentContinue(chars[j]) || chars[j] == "-" || chars[j] == ":") { j += 1 }
                    append(String(chars[start..<j]), .keyword, to: &tokens)
                    i = j
                    plainStart = i
                    continue
                }
            }

            // Numbers
            if ch.isASCII && ch.isNumber && (i == 0 || !isIdentContinue(chars[i - 1])) {
                flushPlain(i)
                let start = i
                i += 1
                while i < count && (chars[i].isHexDigit || chars[i] == "." || chars[i] == "_" || chars[i] == "x" || chars[i] == "X") {
                    i += 1
                }
                append(String(chars[start..<i]), .number, to: &tokens)
                plainStart = i
                continue
            }

            // Identifiers, keywords, types, functions
            if isIdentStart(ch) {
                let start = i
                i += 1
                while i < count && isIdentContinue(chars[i]) { i += 1 }
                let word = String(chars[start..<i])
                let kind: SyntaxTokenKind?
                if spec.keywords.contains(word) {
                    kind = .keyword
                } else if spec.highlightTypes, let first = word.first, first.isUppercase, word.count > 1,
                    word.contains(where: \.isLowercase)
                {
                    kind = .type
                } else if i < count && chars[i] == "(" {
                    kind = .function
                } else {
                    kind = nil
                }
                if let kind {
                    flushPlain(start)
                    append(word, kind, to: &tokens)
                    plainStart = i
                }
                continue
            }

            i += 1
        }
        flushPlain(count)
        return tokens
    }

    private static func append(_ text: String, _ kind: SyntaxTokenKind, to tokens: inout [SyntaxToken]) {
        if let last = tokens.last, last.kind == kind {
            tokens[tokens.count - 1].text += text
        } else {
            tokens.append(SyntaxToken(text, kind))
        }
    }

    private static func matches(_ chars: [Character], at index: Int, _ pattern: String) -> Bool {
        let pat = Array(pattern)
        guard index + pat.count <= chars.count else { return false }
        for offset in 0..<pat.count where chars[index + offset] != pat[offset] { return false }
        return true
    }

    private static func isIdentStart(_ c: Character) -> Bool {
        c == "_" || c == "$" || c.isLetter
    }

    private static func isIdentContinue(_ c: Character) -> Bool {
        c == "_" || c == "$" || c.isLetter || c.isNumber
    }
}
