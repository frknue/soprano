import SopranoKit
import SwiftUI

/// The desktop theme's tokens as SwiftUI colors; views take every color from here.
struct Palette: Equatable {
    var dark: Bool
    var background: Color
    var canvas: Color
    var popover: Color
    var raised: Color
    var hover: Color
    var border: Color
    var foreground: Color
    var muted: Color
    var dim: Color
    var accent: Color
    var solid: Color
    var solidForeground: Color
    var working: Color
    var approval: Color
    var input: Color
    var failed: Color
    var done: Color
    var diffAdd: Color
    var diffDelete: Color
    var diffAddWord: Color
    var diffDeleteWord: Color
    var diffAddForeground: Color
    var diffDeleteForeground: Color

    init(_ theme: DesktopTheme) {
        let standIn = DesktopTheme.standIn
        func color(_ value: KeyPath<DesktopTheme, String>) -> Color {
            let rgba = RGBA(css: theme[keyPath: value]) ?? RGBA(css: standIn[keyPath: value]) ?? RGBA(red: 0.5, green: 0.5, blue: 0.5)
            return Color(.sRGB, red: rgba.red, green: rgba.green, blue: rgba.blue, opacity: rgba.alpha)
        }
        dark = theme.dark
        background = color(\.background)
        canvas = color(\.canvas)
        popover = color(\.popover)
        raised = color(\.raised)
        hover = color(\.hover)
        border = color(\.border)
        foreground = color(\.foreground)
        muted = color(\.muted)
        dim = color(\.dim)
        accent = color(\.accent)
        solid = color(\.solid)
        solidForeground = color(\.solidForeground)
        working = color(\.working)
        approval = color(\.approval)
        input = color(\.input)
        failed = color(\.failed)
        done = color(\.done)
        diffAdd = color(\.diffAdd)
        diffDelete = color(\.diffDelete)
        diffAddWord = color(\.diffAddWord)
        diffDeleteWord = color(\.diffDeleteWord)
        diffAddForeground = color(\.diffAddForeground)
        diffDeleteForeground = color(\.diffDeleteForeground)
    }

    func tone(_ tone: PillTone) -> Color {
        switch tone {
        case .working: working
        case .approval: approval
        case .input: input
        case .failed: failed
        case .done: done
        case .muted: muted
        }
    }

    func syntax(_ kind: SyntaxTokenKind) -> Color {
        switch kind {
        case .plain: foreground
        case .keyword: input
        case .type: approval
        case .string: done
        case .comment: dim
        case .number: failed
        case .preprocessor: accent
        case .function: accent
        }
    }

    func highlight(_ code: String, language: String) -> AttributedString {
        guard !language.isEmpty else { return AttributedString(code) }
        let tokens = SyntaxHighlight.tokenize(code, language: language)
        var result = AttributedString()
        for token in tokens {
            var part = AttributedString(token.text)
            if token.kind != .plain {
                part.foregroundColor = syntax(token.kind)
            }
            result.append(part)
        }
        return result
    }
}

extension EnvironmentValues {
    @Entry var palette = Palette(.standIn)
}

extension Font {
    static let mono = Font.system(.footnote, design: .monospaced)
}
