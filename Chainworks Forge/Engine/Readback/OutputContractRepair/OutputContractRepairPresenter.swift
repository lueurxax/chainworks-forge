import Foundation

nonisolated struct OutputContractRepairPresentation: Sendable, Equatable {
    let compactSignalLabel, statusLabel: String
    let category: PresentationCategory
    let showProgressChip, isStale: Bool
    let staleSinceLabel: String?
    let diagnosticRows: [String]
    let evidenceArtifactPath: String?
    let planEvidencePaths: [String]
    let permissionDecisions: [OutputContractPermissionDecision]
    let repairAttemptId: String
}

nonisolated enum OutputContractRepairPresenter {
    static func presentationIfPresent(for evidence: OutputContractRepairEvidence?) -> OutputContractRepairPresentation? {
        evidence.map(presentation(for:))
    }

    static func presentation(for evidence: OutputContractRepairEvidence) -> OutputContractRepairPresentation {
        let category = evidence.status.presentationCategory
        let showProgressChip = evidence.status == .inProgress
            && (evidence.lease?.state == .reserved || evidence.lease?.state == .promptSent)
        let isStale = evidence.projectionIntegrity == "stale" || evidence.projectionIntegrity == "permanently_stale"

        var rows: [String] = []
        if case .unknownDiagnostic(let raw) = evidence.providerFamily { rows.append("Provider family: Unknown (\(raw))") }
        if case .unknownDiagnostic(let raw) = evidence.adapterFamily { rows.append("Adapter family: Unknown (\(raw))") }
        rows.append("Failure: \(evidence.initialFailureClass.rawValue)")
        if let subtype = evidence.initialFailureSubtype { rows.append("Subtype: \(subtype)") }
        if let repair = evidence.sameSessionRepair { rows.append("Repair: \(repair.result.rawValue)") }
        if let recovery = evidence.transcriptRecovery { rows.append("Recovery: \(recovery.result.rawValue)") }
        if let fallback = evidence.providerFallback { rows.append("Fallback: \(fallback.result.rawValue)") }
        if let settlement = evidence.finalOutputSettlement { rows.append("Settlement: \(settlement)") }
        if evidence.projectionIntegrity == "stale" { rows.append("Stale · retrying…") }
        else if evidence.projectionIntegrity == "permanently_stale" { rows.append("Projection permanently stale — manual investigation required") }

        return OutputContractRepairPresentation(
            compactSignalLabel: compactSignalLabel(for: evidence, category: category),
            statusLabel: inspectorStatusLabel(for: evidence, category: category),
            category: category,
            showProgressChip: showProgressChip,
            isStale: isStale,
            staleSinceLabel: isStale ? staleSinceDisplayLabel(evidence.projectionStaleSince) : nil,
            diagnosticRows: rows,
            evidenceArtifactPath: Self.safeRelativePath(evidence.evidenceArtifactPath),
            planEvidencePaths: (evidence.providerPlanEvidence?.paths ?? []).filter { Self.safeRelativePath($0) != nil },
            permissionDecisions: evidence.permissionDecisions,
            repairAttemptId: evidence.repairAttemptId
        )
    }

    static func safeRelativePath(_ path: String?) -> String? {
        guard let path, !path.hasPrefix("/"), !path.contains("\\") else { return nil }
        let lower = path.lowercased()
        guard !lower.contains("%2e%2e"), !lower.contains("%2f"), !lower.contains("%5c"),
              !path.components(separatedBy: "/").contains("..") else { return nil }
        return path
    }

    private static func compactSignalLabel(for evidence: OutputContractRepairEvidence, category: PresentationCategory) -> String {
        switch category {
        case .informational: evidence.status == .inProgress ? "Contract Repair: in progress" : "Contract Repair: not attempted"
        case .recovered: "Contract Repair: recovered"
        case .blocked: "Contract Repair: blocked"
        case .skipped: "Contract Repair: skipped"
        case .failed: "Contract Repair: failed"
        case .cancelled: "Contract Repair: cancelled"
        case .unknownDiagnostic: "Contract Repair: unknown"
        }
    }

    private static func inspectorStatusLabel(for evidence: OutputContractRepairEvidence, category: PresentationCategory) -> String {
        switch category {
        case .informational: evidence.status == .inProgress ? "Repair in progress" : "No repair attempted"
        case .recovered: "Output recovered"
        case .blocked: "Contract blocked — operator action required"
        case .skipped: "Repair skipped"
        case .failed: "Repair failed"
        case .cancelled: "Repair cancelled"
        case .unknownDiagnostic: "Unknown repair state"
        }
    }

    private static func staleSinceDisplayLabel(_ rawValue: String?) -> String? {
        guard let rawValue, !rawValue.isEmpty else { return nil }
        let parser = ISO8601DateFormatter()
        parser.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let parsed = parser.date(from: rawValue) ?? {
            let fallback = ISO8601DateFormatter()
            fallback.formatOptions = [.withInternetDateTime]
            return fallback.date(from: rawValue)
        }()
        guard let parsed else { return rawValue }
        let relative = RelativeDateTimeFormatter()
        relative.unitsStyle = .full
        return "\(relative.localizedString(for: parsed, relativeTo: Date())) · \(rawValue)"
    }
}

extension PresentationCategory {
    var sfSymbolName: String {
        switch self {
        case .informational: "info.circle"
        case .recovered: "checkmark.shield"
        case .blocked: "exclamationmark.octagon"
        case .skipped: "slash.circle"
        case .failed: "xmark.octagon"
        case .cancelled: "xmark.circle"
        case .unknownDiagnostic: "questionmark.diamond"
        }
    }

    func accessibilityLabel(status: OutputContractRepairStatus) -> String {
        switch self {
        case .informational: "Contract repair informational: \(status.rawValue)"
        case .recovered: "Contract repair recovered"
        case .blocked: "Contract repair blocked: operator action required"
        case .skipped: "Contract repair skipped"
        case .failed: "Contract repair failed"
        case .cancelled: "Contract repair cancelled"
        case .unknownDiagnostic: "Contract repair unknown diagnostic: \(status.rawValue)"
        }
    }

    var accessibilityIdentifier: String { "p079-repair-badge-\(rawValue)" }
}
