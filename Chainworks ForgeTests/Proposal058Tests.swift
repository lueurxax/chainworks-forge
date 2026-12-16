import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite("Proposal 058 escalation readback", .tags(.fast))
struct Proposal058Tests {
    @Test("Elapsed deadline pause decodes without losing operator recovery context")
    func elapsedDeadlinePauseDecodes() throws {
        let payload = #"{"id":"ledger-1","runId":"run-1","stageId":"state_5_proposal_refined","agentId":"proposal_writer","policyId":"proposal_writer_escalation","policyHash":"sha256:policy","statusRaw":"paused","currentTierId":"auggie_reasoning_fallback","currentTierKindRaw":"backend_profile","chainAttemptIndex":2,"triggerRaw":"provider_capacity_exhausted","pauseReasonRaw":"escalation_deadline_elapsed","operatorActionHint":"An operator may open a new deadline window.","runbookAnchor":"escalation/deadline-elapsed","createdAt":"2026-08-09T06:32:55Z","updatedAt":"2026-08-09T18:45:53Z"}"#
        let c = try decodeJSON(EscalationChainStateDTO.self, payload)
        #expect(c.statusRaw == "paused" && c.pauseReasonRaw == EscalationPauseReasonCode.escalationDeadlineElapsed.rawValue && c.currentTierId == "auggie_reasoning_fallback")
        #expect(c.currentTierKindRaw == EscalationTierKindCode.backendProfile.rawValue && c.chainAttemptIndex == 2 && c.createdAt == "2026-08-09T06:32:55Z")
    }

    @Test("Elapsed deadline remains paused in the passive read model")
    func elapsedDeadlineDoesNotAppearAutomaticallyResumed() {
        let s = EscalationSnapshot.build(runId: "run-1", chains: [makeDeadlinePausedChain()])
        #expect(s.pausedChainCount == 1 && s.pauseReasonRaw == EscalationPauseReasonCode.escalationDeadlineElapsed.rawValue && s.hasActiveEscalation && EscalationPresentationStyle.stateLabel(for: s) == "Paused")
    }

    @Test("Adapter publishes deadline pause and frozen fallback tier")
    func adapterPublishesDeadlinePause() {
        let adapter = EscalationReadAdapter(runId: "run-1")
        adapter.applyChains([makeDeadlinePausedChain()])
        #expect(adapter.snapshot.readPipelineState == .ready && adapter.snapshot.activeChains.first?.currentTierId == "auggie_reasoning_fallback")
        #expect(adapter.snapshot.pauseReasonRaw == EscalationPauseReasonCode.escalationDeadlineElapsed.rawValue && adapter.lastOperatorNotice?.requiresUserAttention == true && adapter.dockBadgeEscalationCount == 1)
    }

    @Test("Detailed status presentation exposes paused tier and trigger")
    func detailedStatusPresentationIncludesRecoveryContext() throws {
        let p = EscalationStatusCapsulePresentation.presentation(for: EscalationSnapshot.build(runId: "run-1", chains: [makeDeadlinePausedChain()]), density: .detailed)
        #expect(p.stateLabel == "Paused" && p.tierLabel == "auggie_reas...ing_fallback" && p.triggerLabel == "provider_ca...ty_exhausted")
        #expect(p.accessibilityLabel.contains("ledger-1") && p.helpText.contains("auggie_reasoning_fallback"))
    }

    @Test("P058 pause reason vocabulary retains elapsed deadline and non-resumable reasons")
    func pauseReasonVocabularyRetainsRecoveryBoundary() {
        let reasons = Set(EscalationPauseReasonCode.allCases.map(\.rawValue))
        #expect(reasons.count == 13 && reasons.contains("escalation_deadline_elapsed") && reasons.contains("provider_session_force_detached") && reasons.contains("escalation_policy_drift"))
    }

    private func makeDeadlinePausedChain() -> EscalationChainStateDTO {
        EscalationChainStateDTO(
            id: "ledger-1", runId: "run-1", stageId: "state_5_proposal_refined", agentId: "proposal_writer",
            policyId: "proposal_writer_escalation", policyHash: "sha256:policy", statusRaw: "paused",
            currentTierId: "auggie_reasoning_fallback", currentTierKindRaw: EscalationTierKindCode.backendProfile.rawValue,
            chainAttemptIndex: 2, triggerRaw: "provider_capacity_exhausted",
            pauseReasonRaw: EscalationPauseReasonCode.escalationDeadlineElapsed.rawValue,
            operatorActionHint: "An operator may open a new deadline window.",
            runbookAnchor: "escalation/deadline-elapsed", createdAt: "2026-08-09T06:32:55Z", updatedAt: "2026-08-09T18:45:53Z"
        )
    }
}
