import Foundation

enum MVPBoundaryPolicy {
    static let canonicalProviderFamilies: Set<String> = ["codex_acp", "claude_acp", "antigravity_acp", "auggie", "junie"]
    static let providerLabels: [String: String] = [
        "codex_acp": "Codex ACP", "claude_acp": "Claude ACP", "antigravity_acp": "Antigravity", "auggie": "Auggie", "junie": "Junie",
    ]

    static func isWithinMVPBoundary(_ providerFamily: String) -> Bool {
        canonicalProviderFamilies.contains(providerFamily.lowercased())
    }

    static let supportedAttachmentExtensions: Set<String> = [
        "md", "txt", "pdf", "png", "jpg", "jpeg", "json", "yaml", "yml", "swift", "diff", "patch",
    ]

    enum AttachmentStatus: String, Codable, Sendable {
        case referenceOnly = "reference_only"
        case rejected
    }

    struct AttachmentValidationResult: Sendable {
        let status: AttachmentStatus
        let rejectionReason: String?
    }

    static func validateAttachment(path: String) -> AttachmentValidationResult {
        let ext = URL(fileURLWithPath: path).pathExtension.lowercased()
        if ext.isEmpty {
            return .init(status: .rejected, rejectionReason: "File has no extension. Rename it to include a supported extension (e.g. .md, .txt, .json).")
        }
        if !supportedAttachmentExtensions.contains(ext) {
            return .init(status: .rejected, rejectionReason: "Unsupported extension .\(ext). Supported: \(supportedAttachmentExtensions.sorted().joined(separator: ", ")).")
        }
        return .init(status: .referenceOnly, rejectionReason: nil)
    }

    enum CostDisplayLevel: String, Sendable { case overview, breakdown }

    static let outputRetrievalSLO_p95Seconds: Double = 2.0
    static let benchmarkCohortSize = 6
    static let ideasPerRepository = 3
    static let repositoryCount = 2
}
