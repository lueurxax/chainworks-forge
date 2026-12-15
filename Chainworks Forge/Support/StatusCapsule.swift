import SwiftUI

/// Reusable badge component that replaces fragmented badge implementations.
struct StatusCapsule: View {
    @Environment(\.uiTestAccessibilitySettings) private var uiTestAccessibilitySettings

    let text: String
    let color: Color
    var icon: String?
    var size: Size = .regular
    var accessibilityIdentifier: String?

    enum Size { case small, regular }

    private var activeModes: [(label: String, suffix: String)] {
        [
            (uiTestAccessibilitySettings.differentiateWithoutColor, ("differentiate without color", "differentiate-without-color")),
            (uiTestAccessibilitySettings.increaseContrast, ("increase contrast", "increase-contrast")),
            (uiTestAccessibilitySettings.reduceTransparency, ("reduce transparency", "reduce-transparency")),
        ].compactMap { $0.0 ? $0.1 : nil }
    }

    var body: some View {
        let font = size == .small ? ForgeTypography.statusCapsuleSmall : ForgeTypography.statusCapsule
        let sanitized = (accessibilityIdentifier ?? text).lowercased().replacingOccurrences(of: " ", with: "-").replacingOccurrences(of: "/", with: "-")
        HStack(spacing: size == .small ? 3 : 4) {
            if let icon { Image(systemName: icon).font(font) }
            Text(text).font(font)
        }
        .padding(.horizontal, size == .small ? 6 : 8)
        .padding(.vertical, size == .small ? 2 : 3)
        .background(backgroundFill, in: Capsule())
        .overlay { Capsule().strokeBorder(activeModes.isEmpty ? .clear : color, lineWidth: borderLineWidth) }
        .overlay(alignment: .topLeading) {
            VStack(alignment: .leading, spacing: 1) {
                ForEach(activeModes.map { "\(sanitized)-\($0.suffix)" }, id: \.self) { identifier in
                    Color.clear.frame(width: 1, height: 1).accessibilityIdentifier(identifier)
                }
            }
        }
        .foregroundStyle(color)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isStaticText)
        .accessibilityLabel(text)
        .accessibilityValue(activeModes.isEmpty ? "standard accessibility display settings" : activeModes.map(\.label).joined(separator: ", "))
        .accessibilityIdentifier(accessibilityIdentifier ?? text)
    }

    private var backgroundFill: Color {
        let increaseContrast = uiTestAccessibilitySettings.increaseContrast
        if uiTestAccessibilitySettings.reduceTransparency { return color.opacity(increaseContrast ? 0.34 : 0.28) }
        return color.opacity(increaseContrast ? 0.24 : ForgeColor.Badge.backgroundOpacity)
    }

    private var borderLineWidth: CGFloat {
        if uiTestAccessibilitySettings.differentiateWithoutColor && uiTestAccessibilitySettings.increaseContrast { return 2 }
        return activeModes.isEmpty ? 0 : 1
    }
}

#Preview("StatusCapsule Sizes") {
    VStack(spacing: 12) {
        HStack(spacing: 8) {
            StatusCapsule(text: "Running", color: ForgeStatusColor.running, icon: "play.circle.fill", size: .small)
            StatusCapsule(text: "Completed", color: ForgeStatusColor.success, icon: "checkmark.circle.fill", size: .small)
            StatusCapsule(text: "Failed", color: ForgeStatusColor.error, icon: "xmark.circle.fill", size: .small)
        }
        HStack(spacing: 8) {
            StatusCapsule(text: "Awaiting Approval", color: ForgeStatusColor.warning, icon: "checkmark.seal")
            StatusCapsule(text: "Blocked", color: ForgeStatusColor.error, icon: "exclamationmark.triangle.fill")
            StatusCapsule(text: "Cancelled", color: ForgeStatusColor.cancelled)
        }
    }
    .padding()
}
