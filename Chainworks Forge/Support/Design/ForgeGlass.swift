import SwiftUI

enum ForgeGlassRole: String, CaseIterable, Sendable {
    case panel, chrome, sidebar, toolbar, prominentAction

    var identifier: String { self == .prominentAction ? "prominent-action" : rawValue }

    var cornerRadius: CGFloat {
        switch self {
        case .panel, .chrome, .sidebar: ForgeRadius.panel
        case .toolbar, .prominentAction: ForgeRadius.card
        }
    }

    var fallbackFill: Color {
        switch self {
        case .panel, .chrome, .sidebar: ForgeColor.Surface.elevated
        case .toolbar, .prominentAction: ForgeColor.Surface.muted
        }
    }

    var fallbackTint: Color {
        self == .prominentAction ? ForgeColor.Brand.accent.opacity(0.35) : ForgeColor.Surface.border
    }
}

struct ForgeGlassSurfaceStyle: ViewModifier {
    let role: ForgeGlassRole
    var tint: Color?
    var fill: Color?

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: role.cornerRadius, style: .continuous)
        content
            .background(fill ?? role.fallbackFill, in: shape)
            .overlay { shape.strokeBorder((tint ?? role.fallbackTint).opacity(0.45), lineWidth: 1) }
            .modifier(PlatformLiquidGlassEffect(role: role))
    }
}

private struct PlatformLiquidGlassEffect: ViewModifier {
    let role: ForgeGlassRole

    func body(content: Content) -> some View {
        if #available(macOS 26.0, *) {
            let glass: Glass = (role == .toolbar || role == .prominentAction) ? .regular.interactive() : .regular
            content.glassEffect(glass, in: RoundedRectangle(cornerRadius: role.cornerRadius, style: .continuous))
        } else {
            content
        }
    }
}

extension View {
    func forgeGlassSurface(_ role: ForgeGlassRole, tint: Color? = nil, fill: Color? = nil) -> some View {
        modifier(ForgeGlassSurfaceStyle(role: role, tint: tint, fill: fill))
    }
}
