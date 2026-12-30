import Foundation
import CryptoKit

nonisolated enum P116PresentationError: Error, LocalizedError {
    case unavailable, unsupported, unverifiedServer, unresolvedIntent, corruptIntentStore, intentTooLarge
    var errorDescription: String? {
        switch self {
        case .unavailable: return "The saved material is incomplete or failed verification."
        case .unsupported: return "This presentation requires a supported client."
        case .unverifiedServer: return "The running control plane could not be matched to the one this app opened. Refresh to check again."
        case .unresolvedIntent: return "Retry the saved decision to confirm its outcome before making another decision."
        case .corruptIntentStore: return "The saved decision could not be read. Its outcome must be reconciled before another decision."
        case .intentTooLarge: return "The decision is too large to save. Shorten the comment or confirm pending decisions first."
        }
    }
}

nonisolated struct P116ApprovalContext: Codable, Equatable, Sendable {
    var approvalID: String
    var runID: String
    var requestVersion: Int
    var bundleSHA256: String
    var materialVersionID: String
}

nonisolated struct P116Manifest: Decodable, Sendable {
    struct Part: Decodable, Sendable {
        let id: String; let name: String; let mimeType: String
        let length: UInt64; let sha256: String; let required: Bool
        enum CodingKeys: String, CodingKey { case id, name, mimeType = "mime_type", length, sha256, required }
    }
    struct Input: Decodable, Sendable {
        let name: String; let generation: Int; let sha256: String
        let sourceStageExecutionID: String; let iteration: Int
        enum CodingKeys: String, CodingKey { case name, generation, sha256, sourceStageExecutionID = "source_stage_execution_id", iteration }
    }
    let schemaVersion: String; let versionID: String; let runID: String
    let approvalID: String?; let requestVersion: Int?
    let stageExecutionID: String; let stageID: String; let iteration: Int
    let proposalSHA256: String?; let question: String
    let parts: [Part]; let playbackOrder: [String]; let dependencies: [String]; let inputs: [Input]
    let rendererVersion: String; let disclosurePolicyVersion: String
    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version", versionID = "version_id", runID = "run_id"
        case approvalID = "approval_id", requestVersion = "request_version"
        case stageExecutionID = "stage_execution_id", stageID = "stage_id", iteration
        case proposalSHA256 = "proposal_sha256", question, parts, playbackOrder = "playback_order", dependencies, inputs
        case rendererVersion = "renderer_version", disclosurePolicyVersion = "disclosure_policy_version"
    }
}

nonisolated struct P116VerifiedMaterial: Sendable {
    let manifestBytes: Data
    let bundleSHA256: String
    let manifest: P116Manifest
    let components: [String: Data]
    var approvalContext: P116ApprovalContext? {
        guard let approval = manifest.approvalID, let version = manifest.requestVersion else { return nil }
        return P116ApprovalContext(approvalID: approval, runID: manifest.runID, requestVersion: version, bundleSHA256: bundleSHA256, materialVersionID: manifest.versionID)
    }
    var text: String? {
        guard manifest.rendererVersion == "p116_text.v1" else { return nil }
        var sections: [String] = []
        for id in manifest.playbackOrder {
            guard let part = manifest.parts.first(where: { $0.id == id }),
                  part.mimeType.hasPrefix("text/") || part.mimeType == "application/json",
                  let bytes = components[id], let text = String(data: bytes, encoding: .utf8) else { return nil }
            sections.append(text)
        }
        return sections.isEmpty ? nil : sections.joined(separator: "\n\n")
    }
    static func digest(_ bytes: Data) -> String { SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined() }
    static func validHash(_ hash: String) -> Bool { hash.count == 64 && hash.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) } }
    static func verify(manifestBytes: Data, bundleSHA256: String, components: [String: Data]) throws -> Self {
        guard manifestBytes.count <= 256 * 1024, validHash(bundleSHA256), digest(manifestBytes) == bundleSHA256 else { throw P116PresentationError.unavailable }
        let manifest = try JSONDecoder().decode(P116Manifest.self, from: manifestBytes)
        guard manifest.schemaVersion == "human-presentation-manifest.v1", manifest.disclosurePolicyVersion == "operator_run_scope.v1" else { throw P116PresentationError.unsupported }
        let raw = try JSONSerialization.jsonObject(with: manifestBytes) as? [String: Any]
        let known = Set(P116Manifest.CodingKeys.allKeys)
        guard let raw, Set(raw.keys) == known, !manifest.versionID.isEmpty, !manifest.runID.isEmpty,
              !manifest.stageExecutionID.isEmpty, !manifest.stageID.isEmpty, !manifest.question.isEmpty,
              !manifest.parts.isEmpty, manifest.parts.count <= 128, !manifest.playbackOrder.isEmpty,
              (manifest.approvalID == nil) == (manifest.requestVersion == nil),
              manifest.requestVersion.map({ $0 > 0 }) ?? true,
              manifest.proposalSHA256.map(validHash) ?? true else { throw P116PresentationError.unavailable }
        var ids = Set<String>(); var total: UInt64 = 0
        for part in manifest.parts {
            let (next, overflow) = total.addingReportingOverflow(part.length); total = next
            guard !overflow, total <= 64 * 1024 * 1024, !part.id.isEmpty, part.id.utf8.count <= 256,
                  !part.id.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains),
                  !part.name.isEmpty, !part.mimeType.isEmpty, validHash(part.sha256), ids.insert(part.id).inserted else { throw P116PresentationError.unavailable }
            if let bytes = components[part.id] {
                guard bytes.count == part.length, digest(bytes) == part.sha256 else { throw P116PresentationError.unavailable }
            } else if part.required { throw P116PresentationError.unavailable }
        }
        let references = manifest.playbackOrder + manifest.dependencies
        guard Set(references).count == references.count, references.allSatisfy({ id in manifest.parts.contains { $0.id == id && $0.required } }),
              Set(manifest.inputs.map(\.name)).count == manifest.inputs.count,
              manifest.inputs.allSatisfy({ !$0.name.isEmpty && $0.generation > 0 && validHash($0.sha256) && !$0.sourceStageExecutionID.isEmpty }) else { throw P116PresentationError.unavailable }
        return Self(manifestBytes: manifestBytes, bundleSHA256: bundleSHA256, manifest: manifest, components: components)
    }
}
private extension P116Manifest.CodingKeys {
    static var allKeys: [String] { ["schema_version", "version_id", "run_id", "approval_id", "request_version", "stage_execution_id", "stage_id", "iteration", "proposal_sha256", "question", "parts", "playback_order", "dependencies", "inputs", "renderer_version", "disclosure_policy_version"] }
}

nonisolated struct P116VerificationState: Sendable {
    private(set) var current: P116ApprovalContext?
    private(set) var verified: P116VerifiedMaterial?
    var canDecide: Bool { current != nil && verified?.approvalContext == current && verified?.text != nil && verified?.manifest.rendererVersion == "p116_text.v1" }
    mutating func observe(_ context: P116ApprovalContext?) {
        if current != context { verified = nil }; current = context
    }
    mutating func finishLoading(_ material: P116VerifiedMaterial) {
        guard material.approvalContext == current, current != nil else { return }
        verified = material
    }
    mutating func failLoading(_ context: P116ApprovalContext) {
        guard current == context else { return }
        verified = nil
    }
}
