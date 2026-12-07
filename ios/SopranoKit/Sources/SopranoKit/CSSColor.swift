// The desktop theme's CSS colors (`#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(…)`, `rgba(…)`).

import Foundation

public struct RGBA: Sendable, Hashable {
    /// Components in 0…1.
    public var red: Double
    public var green: Double
    public var blue: Double
    public var alpha: Double

    public init(red: Double, green: Double, blue: Double, alpha: Double = 1) {
        self.red = red
        self.green = green
        self.blue = blue
        self.alpha = alpha
    }

    /// The color a CSS color string names; nil for anything else.
    public init?(css: String) {
        let text = css.trimmingCharacters(in: .whitespaces).lowercased()
        if text.hasPrefix("#") {
            var hex = String(text.dropFirst())
            if hex.count == 3 || hex.count == 4 { hex = hex.map { "\($0)\($0)" }.joined() }
            guard hex.count == 6 || hex.count == 8, let value = UInt64(hex, radix: 16) else { return nil }
            let channels = hex.count == 8 ? value : value << 8 | 0xff
            self.init(
                red: Double((channels >> 24) & 0xff) / 255, green: Double((channels >> 16) & 0xff) / 255,
                blue: Double((channels >> 8) & 0xff) / 255, alpha: Double(channels & 0xff) / 255)
            return
        }
        guard let open = text.firstIndex(of: "("), text.hasSuffix(")"),
            ["rgb", "rgba"].contains(text[..<open].trimmingCharacters(in: .whitespaces))
        else { return nil }
        let parts = text[text.index(after: open)..<text.index(before: text.endIndex)]
            .split(whereSeparator: { $0 == "," || $0 == "/" || $0 == " " })
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
        guard parts.count == 3 || parts.count == 4 else { return nil }
        func channel(_ part: String) -> Double? {
            if part.hasSuffix("%") { return Double(part.dropLast()).map { $0 / 100 } }
            return Double(part).map { $0 / 255 }
        }
        func alpha(_ part: String) -> Double? {
            if part.hasSuffix("%") { return Double(part.dropLast()).map { $0 / 100 } }
            return Double(part)
        }
        guard let red = channel(parts[0]), let green = channel(parts[1]), let blue = channel(parts[2]),
            let alpha = parts.count == 4 ? alpha(parts[3]) : 1
        else { return nil }
        self.init(
            red: min(max(red, 0), 1), green: min(max(green, 0), 1), blue: min(max(blue, 0), 1),
            alpha: min(max(alpha, 0), 1))
    }
}
