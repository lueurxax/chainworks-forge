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

        let meta = category.presentationMeta(inProgress: evidence.status == .inProgress)
        return OutputContractRepairPresentation(
            compactSignalLabel: "Contract Repair: \(meta.compact)",
            statusLabel: meta.status,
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

    private static func staleSinceDisplayLabel(_ rawValue: String?) -> String? {
        guard let rawValue, !rawValue.isEmpty else { return nil }
        guard let parsed = P031ReadBoundaryDateParser.date(from: rawValue) else { return rawValue }
        let relative = RelativeDateTimeFormatter()
        relative.unitsStyle = .full
        return "\(relative.localizedString(for: parsed, relativeTo: Date())) · \(rawValue)"
    }
}

extension PresentationCategory {
    fileprivate nonisolated func presentationMeta(inProgress: Bool = false) -> (compact: String, status: String, symbol: String, a11y: String) {
        switch self {
        case .informational: (inProgress ? "in progress" : "not attempted", inProgress ? "Repair in progress" : "No repair attempted", "info.circle", "informational")
        case .recovered: ("recovered", "Output recovered", "checkmark.shield", "recovered")
        case .blocked: ("blocked", "Contract blocked — operator action required", "exclamationmark.octagon", "blocked: operator action required")
        case .skipped: ("skipped", "Repair skipped", "slash.circle", "skipped")
        case .failed: ("failed", "Repair failed", "xmark.octagon", "failed")
        case .cancelled: ("cancelled", "Repair cancelled", "xmark.circle", "cancelled")
        case .unknownDiagnostic: ("unknown", "Unknown repair state", "questionmark.diamond", "unknown diagnostic")
        }
    }

    var sfSymbolName: String { presentationMeta().symbol }

    func accessibilityLabel(status: OutputContractRepairStatus) -> String {
        let base = presentationMeta().a11y
        switch self {
        case .informational, .unknownDiagnostic: return "Contract repair \(base): \(status.rawValue)"
        default: return "Contract repair \(base)"
        }
    }

    var accessibilityIdentifier: String { "p079-repair-badge-\(rawValue)" }
}
