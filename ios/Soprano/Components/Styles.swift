import SwiftUI

/// The primary action: the theme's solid color.
struct SolidButtonStyle: ButtonStyle {
    @Environment(\.palette) private var palette
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold))
            .padding(.horizontal, 16)
            .frame(minHeight: 44)
            .foregroundStyle(palette.solidForeground)
            .background(palette.solid.opacity(configuration.isPressed ? 0.8 : 1), in: RoundedRectangle(cornerRadius: 10))
            .opacity(isEnabled ? 1 : 0.45)
    }
}

/// A secondary action on a raised surface; `ghost` drops the surface.
struct QuietButtonStyle: ButtonStyle {
    var ghost = false
    var compact = false
    @Environment(\.palette) private var palette
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font((compact ? Font.subheadline : .body).weight(.medium))
            .padding(.horizontal, compact ? 12 : 16)
            .frame(minHeight: compact ? 36 : 44)
            .foregroundStyle(palette.foreground)
            .background(
                ghost
                    ? (configuration.isPressed ? palette.hover : .clear)
                    : (configuration.isPressed ? palette.popover : palette.raised),
                in: RoundedRectangle(cornerRadius: 10)
            )
            .overlay(ghost ? RoundedRectangle(cornerRadius: 10).strokeBorder(palette.border) : nil)
            .opacity(isEnabled ? 1 : 0.45)
    }
}

extension View {
    /// A text field drawn on the theme's raised surface.
    func fieldStyle() -> some View {
        modifier(FieldStyle())
    }
}

private struct FieldStyle: ViewModifier {
    @Environment(\.palette) private var palette

    func body(content: Content) -> some View {
        content
            .padding(.horizontal, 12)
            .padding(.vertical, 11)
            .background(palette.raised, in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(palette.border))
            .foregroundStyle(palette.foreground)
    }
}
