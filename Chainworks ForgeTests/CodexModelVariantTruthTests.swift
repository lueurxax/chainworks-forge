import AppKit
import CryptoKit
import Foundation
import SwiftUI
import Testing
@testable import Chainworks_Forge

@Suite("Codex planned model variant truth", .tags(.fast))
@MainActor
struct CodexModelVariantTruthTests {
    @Test("Pinned policy is present in the built app bundle")
    func bundledPolicyIsBytePinned() throws {
        let url = try #require(Bundle.main.url(forResource: "codex-model-variant-matrix.v1", withExtension: "json"))
        let data = try Data(contentsOf: url)
        #expect(data.count == 2_436)
        #expect(SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined() == "e708303e1acf80e5efced00d4fdae0f07648fe50848c827a807cc8ffc4e10b56")
        guard case .available = CodexModelVariantPolicyLoader.load(data: data) else {
            Issue.record("pinned bundled policy must load")
            return
        }
    }

    @Test("Every resource failure is unavailable without a fallback matrix")
    func policyResourceFailuresFailClosed() throws {
        let pinned = try Data(contentsOf: testRepositoryRootURL().appendingPathComponent("examples/agents/codex-model-variant-matrix.v1.json"))
        var mutated = pinned
        mutated[100] ^= 1

        let failures: [(Data?, CodexModelVariantPolicyUnavailableReason)] = [
            (nil, .missingResource),
            (Data(), .policyBytesMismatch),
            (Data(pinned.dropLast()), .policyBytesMismatch),
            (Data("not-json\n".utf8), .policyBytesMismatch),
            (pinned + Data([0x0a]), .policyBytesMismatch),
            (mutated, .policyBytesMismatch),
        ]
        for (data, reason) in failures {
            #expect(CodexModelVariantPolicyLoader.load(data: data) == .unavailable(reason))
        }

        struct UnreadableResource: Error {}
        #expect(CodexModelVariantPolicyLoader.loadResource(resourceURL: URL(fileURLWithPath: "/does/not/matter"), readData: { _ in throw UnreadableResource() }) == .unavailable(.unreadableResource))
        #expect(CodexModelVariantPolicyLoader.loadResource(resourceURL: nil, readData: { _ in pinned }) == .unavailable(.missingResource))
    }

    @Test("Formatter uses one policy authority for known and legacy tuples")
    func formatterCoversKnownLegacyMissingAndUnavailableStates() throws {
        let policy = try pinnedPolicy()
        func fmt(_ model: String?, _ effort: String? = "high", provider: String = "codex") -> CodexPlannedAssignmentPresentation {
            CodexPlannedAssignmentFormatter.presentation(provider: provider, model: model, effort: effort, policy: policy)
        }

        for (model, token) in [("gpt-6.1-sol", "Sol 6.1"), ("gpt-6-sol", "Sol 6"), ("gpt-6-luna", "Luna 6")] {
            #expect(fmt(model) == .planned(variantToken: token, visualSuffix: "\(model) · high · planned", fullAccessibilityValue: "Codex · \(token) · \(model) · high · planned"))
        }
        #expect(fmt("gpt-6-astra").variantToken == "Astra")
        #expect(fmt("gpt-5.6-sol", "max") == .planned(variantToken: "Sol", visualSuffix: "gpt-5.6-sol · max · planned", fullAccessibilityValue: "Codex · Sol · gpt-5.6-sol · max · planned"))
        #expect(fmt("gpt-5.6-terra").variantToken == "Terra")
        #expect(fmt("gpt-5.6-luna").variantToken == "Luna")
        #expect(fmt("gpt-5.6") == .planned(variantToken: "Codex", visualSuffix: "gpt-5.6 · high · planned", fullAccessibilityValue: "Codex · gpt-5.6 · high · planned"))
        #expect(fmt("gpt-5.6-sol", nil) == .planned(variantToken: "Sol", visualSuffix: "gpt-5.6-sol · Planned effort not recorded", fullAccessibilityValue: "Codex · Sol · gpt-5.6-sol · Planned effort not recorded"))
        #expect(fmt("custom-model") == .unavailable)
        #expect(fmt("opus", provider: "claude_acp") == .nonCodex(existingValue: "claude_acp · opus · high"))
    }

    @Test("Every formatter state stays identical across Overview and Stages copy")
    func formatterSurfaceTableUsesOneAccessibilityTruth() throws {
        let policy = try pinnedPolicy()
        let inputs: [(String, String?, String?)] = [
            ("codex", "gpt-6.1-sol", "high"), ("codex", "gpt-6-sol", "high"), ("codex", "gpt-6-luna", "high"),
            ("codex", "gpt-5.6-sol", "max"), ("codex", "gpt-5.6-terra", "high"), ("codex", "gpt-5.6-luna", "high"),
            ("codex", "gpt-5.6", "high"), ("codex", "gpt-5.6-sol", nil), ("codex", "gpt-5.6-sol", "unknown"),
            ("codex", "unknown-model", "high"), ("claude_acp", "opus", "high"),
        ]
        for (provider, model, effort) in inputs {
            let presentation = CodexPlannedAssignmentFormatter.presentation(provider: provider, model: model, effort: effort, policy: policy)
            let overview = P036PlannedAssignmentAccessibility.overviewLabel(agentTitle: "Agent", status: "running", presentation: presentation, stage: "Stage", task: "Task", session: nil, eventCount: 1)
            let stage = P036PlannedAssignmentAccessibility.stageOccurrenceLabel(agentTitle: "Agent", task: "Task", status: "Running", presentation: presentation, executionCount: "1 attempt")
            #expect(overview.components(separatedBy: presentation.fullAccessibilityValue).count == 2)
            #expect(stage.components(separatedBy: presentation.fullAccessibilityValue).count == 2)
        }
    }

    @Test("Unsafe or unknown Codex values are never interpolated")
    func unsafeInputsUseFixedUnavailableCopy() throws {
        let policy = try pinnedPolicy()
        let unsafeValues = [
            "gpt-5.6-sol\nspoof", "gpt-5.6-sol\u{202E}", "gpt-5.6-sol\u{200B}",
            "gpt-5.6-sol\u{2028}", "gpt-5.6-sol\\nspoof", String(repeating: "x", count: 300),
        ]
        for value in unsafeValues {
            let presentation = CodexPlannedAssignmentFormatter.presentation(provider: "codex", model: value, effort: "high", policy: policy)
            #expect(presentation == .unavailable)
            #expect(presentation.visualSuffix == "Planned assignment unavailable")
            #expect(!presentation.fullAccessibilityValue.contains(value))
        }
    }

    @Test("Candidate matching requires one exact frozen assignment")
    func candidateMatchingFailsClosed() throws {
        let policy = try pinnedPolicy()
        let candidate = P031PlannedAssignmentCandidate(agentID: "proposal_writer", provider: "codex", model: "gpt-5.6-terra", effort: "high")
        let missingEffort = P031PlannedAssignmentCandidate(agentID: "proposal_writer", provider: "codex", model: "gpt-5.6-terra", effort: nil)
        func match(_ candidates: [P031PlannedAssignmentCandidate], model: String = "gpt-5.6-terra") -> CodexPlannedAssignmentPresentation {
            P031PlannedAssignmentMatcher.presentation(agentID: "proposal_writer", provider: "codex", model: model, candidates: candidates, policy: policy)
        }

        #expect(match([candidate]).variantToken == "Terra")
        #expect(match([]) == .unavailable)
        #expect(match([missingEffort]).fullAccessibilityValue == "Codex · Terra · gpt-5.6-terra · Planned effort not recorded")
        #expect(match([candidate, candidate]) == .unavailable)
        #expect(match([candidate], model: "gpt-5.6-sol") == .unavailable)
    }

    @Test("Stage topology uses the shared planned-assignment formatter")
    func stageTopologyUsesSharedFormatter() {
        let presentation = P031StageTopologyPresenter.presentation(
            for: P031RunStageTopologyReadModel(
                stageID: "state_current", label: "Current stage", order: 1,
                ownerAgentID: "lead_orchestrator", ownerAgentTitle: "Lead Orchestrator",
                status: "running", isCurrent: true, iteration: nil, attemptNumber: 1,
                startedAt: nil, completedAt: nil, approvalRequired: false,
                artifactCount: 0, communicationCount: 0,
                occurrences: [P031RunStageTopologyOccurrenceReadModel(
                    agentID: "proposal_writer", agentTitle: "Proposal Writer", taskName: "Draft proposal",
                    status: "running", provider: "codex", model: "gpt-5.6-terra", effort: "high", executionCount: 1
                )],
                transitions: []
            )
        )
        #expect(presentation.occurrences.count == 1)
        #expect(presentation.occurrences.first?.plannedAssignment.variantToken == "Terra")
        #expect(presentation.occurrences.first?.plannedAssignment.fullAccessibilityValue == "Codex · Terra · gpt-5.6-terra · high · planned")
    }

    @Test("Overview exposes only active agents mapped to the current stage")
    func currentStageFilteringFailsClosed() {
        let candidates = [
            activeAgent(id: "current", stageID: "stage-current", selectionOrder: 2),
            activeAgent(id: "noncurrent", stageID: "stage-other", selectionOrder: 0),
            activeAgent(id: "unresolved", stageID: nil, selectionOrder: 0),
            activeAgent(id: "completed", stageID: "stage-current", selectionOrder: 0, status: "completed"),
            activeAgent(id: "current-first", stageID: "stage-current", selectionOrder: 1),
        ]
        #expect(RunsWorkbenchPresentationModel.activeAgents(candidates, forCurrentStageID: nil).isEmpty)
        #expect(RunsWorkbenchPresentationModel.activeAgents(candidates, forCurrentStageID: "stage-current").map(\.id) == ["current-first", "current"])
    }

    @Test("Accessibility labels use the normative component order")
    func accessibilityLabelsUseNormativeOrder() {
        #expect(
            P036PlannedAssignmentAccessibility.overviewLabel(
                agentTitle: "Proposal Writer", status: "running", presentation: plannedTerra,
                stage: "Proposal drafted", task: "Draft proposal", session: "session-1", eventCount: 4
            ) == "Proposal Writer, running, Codex · Terra · gpt-5.6-terra · high · planned, Proposal drafted, Draft proposal, session session-1, 4 events"
        )
        #expect(
            P036PlannedAssignmentAccessibility.stageOccurrenceLabel(
                agentTitle: "Proposal Writer", task: "Draft proposal", status: "Running",
                presentation: plannedTerra, executionCount: "1 attempt"
            ) == "Proposal Writer, Draft proposal, Running, Codex · Terra · gpt-5.6-terra · high · planned, 1 attempt"
        )
        for provider in ["claude_acp", "auggie_acp", "junie_acp", "unknown_provider"] {
            let existingValue = "\(provider) · existing-model · high"
            #expect(
                P036PlannedAssignmentAccessibility.stageOccurrenceLabel(
                    agentTitle: "Agent", task: "Task", status: "Running",
                    presentation: .nonCodex(existingValue: existingValue), executionCount: "1 attempt"
                ) == "Agent, Task, Running, 1 attempt, \(existingValue)"
            )
        }
    }

    @Test("Non-Codex Stage visual metadata preserves the legacy component order")
    func nonCodexStageVisualOrderIsUnchanged() throws {
        for provider in ["claude_acp", "auggie_acp", "junie_acp", "unknown_provider"] {
            let existingValue = "\(provider) · existing-model · high"
            let occurrence = RunsWorkbenchPresentationModel.StageOccurrence(
                id: "\(provider)-occurrence", agentTitle: "Agent", taskName: "Task", statusText: "Running",
                providerLabel: existingValue, plannedAssignment: .nonCodex(existingValue: existingValue), executionCountLabel: "1 attempt"
            )
            let elements = hostedAccessibilityElements(P036StageOccurrenceDetailLine(occurrence: occurrence), width: 292)
            let detail = try #require(elements.first { $0.identifier == "p036-stage-legacy-detail" })
            #expect(detail.text == "Task · Running · 1 attempt · \(existingValue)")
        }
    }

    @Test("Planned variant survives every supported Dynamic Type size")
    func plannedVariantSurvivesDynamicTypeRange() throws {
        let longTask = "Draft a deliberately long proposal metadata suffix"
        let stageRow = P036StageOccurrenceRowContent(occurrence: stageOccurrence(status: "Running", taskName: longTask))
        let overviewRow = P036ActiveAgentReadbackRowContent(agent: activeAgent(id: "proposal-writer", stageID: "stage-current", selectionOrder: 1, taskLabel: longTask, sessionID: "session-with-a-long-readback-identifier"))
        let surfaces: [(String, CGFloat, AnyView)] = [
            ("p036-stage-occurrence-content-occurrence-0", 292, AnyView(stageRow)),
            ("p036-active-agent-content-proposal-writer", 496, AnyView(overviewRow)),
        ]

        for size in [DynamicTypeSize.xSmall, .small, .medium, .large] {
            let plannedOnly = hostedAccessibilityElements(P036PlannedAssignmentLine(presentation: plannedTerra, trailingComponents: []).environment(\.dynamicTypeSize, size), width: 1_000)
            let plannedSuffix = try #require(plannedOnly.first { $0.text == plannedTerra.visualSuffix })
            for (containerID, width, surface) in surfaces {
                let elements = hostedAccessibilityElements(surface.environment(\.dynamicTypeSize, size), width: width, height: 96)
                let container = try #require(elements.first { $0.identifier == containerID })
                let token = try #require(elements.first { $0.text == "Terra" })
                let suffix = try #require(elements.first { $0.text?.hasPrefix(plannedTerra.visualSuffix) == true })
                #expect((suffix.frame?.width ?? 0) + 0.5 >= (plannedSuffix.frame?.width ?? .infinity))
                expectContained(token, in: container)
                expectContained(suffix, in: container)
            }
        }

        let accessibilitySizes: [DynamicTypeSize] = [.xLarge, .xxLarge, .xxxLarge, .accessibility1, .accessibility2, .accessibility3, .accessibility4, .accessibility5]
        for size in accessibilitySizes {
            for (containerID, width, surface) in surfaces {
                let sized = surface.environment(\.dynamicTypeSize, size)
                let natural = hostedAccessibilityElements(sized, width: 1_000, height: 120)
                let constrained = hostedAccessibilityElements(sized, width: width, height: 120)
                let naturalToken = try #require(natural.first { $0.text == "Terra" })
                let naturalSuffix = try #require(natural.first { $0.text?.hasPrefix(plannedTerra.visualSuffix) == true })
                let container = try #require(constrained.first { $0.identifier == containerID })
                let token = try #require(constrained.first { $0.text == "Terra" })
                let suffix = try #require(constrained.first { $0.text?.hasPrefix(plannedTerra.visualSuffix) == true })
                #expect(abs((token.frame?.width ?? 0) - (naturalToken.frame?.width ?? 0)) < 0.5)
                #expect((suffix.frame?.width ?? .infinity) < (naturalSuffix.frame?.width ?? 0))
                expectContained(token, in: container)
                expectContained(suffix, in: container)
            }
            let rowStrings = hostedAccessibilityStrings(P036StageOccurrenceRow(occurrence: stageOccurrence(status: "Running")).environment(\.dynamicTypeSize, size), width: 292)
            #expect(rowStrings.filter { $0.contains(plannedTerra.fullAccessibilityValue) }.count == 1)
        }
    }

    @Test("Hosted rows expose exact help and remain within planned bounds")
    func hostedRowsExposeHelpAndBounds() throws {
        let active = activeAgent(id: "proposal-writer", stageID: "stage-current", selectionOrder: 1)
        let overview = try #require(hostedAccessibilityElements(P036ActiveAgentReadbackRow(agent: active), width: 496).first { $0.identifier == "p036-active-agent-proposal-writer" })
        #expect(overview.help == plannedTerra.fullAccessibilityValue)
        #expect((overview.frame?.width ?? 0) > 0)
        #expect((overview.frame?.width ?? .infinity) <= 496)

        let stage = try #require(hostedAccessibilityElements(P036StageTopologyCard(stage: stageCard(occurrenceCount: 1)), width: 316, height: 234).first { $0.identifier == "p036-stage-occurrence-occurrence-0" })
        #expect(stage.help == plannedTerra.fullAccessibilityValue)
        #expect((stage.frame?.width ?? 0) > 0)
        #expect((stage.frame?.width ?? .infinity) <= 292)
        #expect((stage.frame?.height ?? .infinity) <= 210)
    }

    @Test("Hosted Overview row exposes the combined planned label exactly once")
    func hostedOverviewAccessibilityUsesCombinedLabel() {
        let agent = activeAgent(id: "proposal-writer", stageID: "stage-current", selectionOrder: 1)
        let strings = hostedAccessibilityStrings(P036ActiveAgentReadbackRow(agent: agent), width: 520)
        #expect(strings.contains("proposal-writer, running, Codex · Terra · gpt-5.6-terra · high · planned, stage-current, task, 1 events"))
        #expect(strings.filter { $0.contains(plannedTerra.fullAccessibilityValue) }.count == 1)
    }

    @Test("Hosted topology geometry remains fixed for one two and five occurrences")
    func hostedTopologyGeometryIsStable() {
        for count in [1, 2, 5] {
            let size = hostedSize(P036StageTopologyCard(stage: stageCard(occurrenceCount: count)))
            #expect(abs(size.width - 316) < 0.5)
            #expect(abs(size.height - 234) < 0.5)
        }
        for units in [1, 2, 5] {
            let expectedInner = CGFloat(units) * 210 + CGFloat(units - 1) * 12
            let size = hostedSize(P036StageTopologyCard(stage: stageCard(occurrenceCount: 1), heightUnits: units))
            #expect(abs(size.width - 316) < 0.5)
            #expect(abs(size.height - (expectedInner + 24)) < 0.5)
        }
        let connector = hostedSize(P036StageTopologyConnectorView(style: .primary).frame(width: 34, height: 210))
        #expect(abs(connector.width - 34) < 0.5)
        #expect(abs(connector.height - 210) < 0.5)
    }

    @Test("Hosted Stage card exposes each planned occurrence exactly once")
    func hostedStageAccessibilityHasOneLabelPerOccurrence() {
        let labels = hostedAccessibilityStrings(P036StageTopologyCard(stage: stageCard(occurrenceCount: 2)), width: 316)
        #expect(labels.filter { $0.contains(plannedTerra.fullAccessibilityValue) }.count == 2)
    }

    @Test("Status-only refresh preserves occurrence identity and planned labels")
    func statusOnlyRefreshPreservesPlannedAccessibility() {
        let running = stageCard(occurrenceCount: 2, occurrenceStatus: "Running")
        let paused = stageCard(occurrenceCount: 2, occurrenceStatus: "Paused")
        #expect(running.occurrences.map(\.id) == paused.occurrences.map(\.id))
        #expect(hostedSize(P036StageTopologyCard(stage: running)) == hostedSize(P036StageTopologyCard(stage: paused)))

        withHostedWindow(P036StageTopologyCard(stage: running), width: 316, title: "Codex planned variant status refresh proof") { host, _ in
            let before = accessibilityStrings(from: host)
            host.rootView = P036StageTopologyCard(stage: paused)
            RunLoop.current.run(until: Date().addingTimeInterval(0.05))
            let after = accessibilityStrings(from: host)
            let plannedValue = plannedTerra.fullAccessibilityValue
            #expect(before.filter { $0.contains(plannedValue) }.count == 2)
            #expect(after.filter { $0.contains(plannedValue) }.count == 2)
            #expect(after.filter { $0.contains(", Paused, " + plannedValue + ",") }.count == 2)
        }
    }

    @Test("Production run-detail selection and focus survive status-only refresh")
    func statusRefreshPreservesProductionInteractionState() throws {
        let running = productionRunDetail(status: "Running")
        let paused = productionRunDetail(status: "Paused")
        let model = P031ThinReadDashboardModel.testLoaded(runDetail: running)
        let workbench = RunsWorkbenchPresentationModel()
        workbench.populate(from: running)

        try withHostedWindow(
            RunsHomeView(model: model, workbench: workbench, initialTab: .stages),
            width: 1_200, height: 800, styleMask: [.titled, .resizable], settle: 0.2
        ) { host, window in
            let picker = try #require(descendants(of: NSSegmentedControl.self, in: host).first { $0.segmentCount == P031RunDetailTab.allCases.count })
            #expect(picker.selectedSegment == 1)
            #expect(window.makeFirstResponder(picker))
            let occurrenceID = "p036-stage-occurrence-stage-current-proposal_writer-Draft proposal"
            let before = try #require(accessibilityElements(from: host).first { $0.identifier == occurrenceID })
            #expect(before.label?.contains(", Running, ") == true)

            workbench.populate(from: paused)
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))

            let pickerAfter = try #require(descendants(of: NSSegmentedControl.self, in: host).first { $0.segmentCount == P031RunDetailTab.allCases.count })
            let after = try #require(accessibilityElements(from: host).first { $0.identifier == occurrenceID })
            #expect(pickerAfter.selectedSegment == 1)
            #expect(pickerAfter === picker)
            #expect(pickerAfter.window === window)
            #expect(window.firstResponder === pickerAfter)
            #expect(after.label?.contains(", Paused, ") == true)
            #expect(after.frame == before.frame)
        }
    }

    private func pinnedPolicy() throws -> CodexModelVariantPolicyAvailability {
        let sourceURL = testRepositoryRootURL().appendingPathComponent("examples/agents/codex-model-variant-matrix.v1.json")
        let policy = CodexModelVariantPolicyLoader.load(data: try Data(contentsOf: sourceURL))
        guard case .available = policy else {
            Issue.record("source policy must load")
            return .unavailable(.policySchemaInvalid)
        }
        return policy
    }

    private var plannedTerra: CodexPlannedAssignmentPresentation {
        .planned(variantToken: "Terra", visualSuffix: "gpt-5.6-terra · high · planned", fullAccessibilityValue: "Codex · Terra · gpt-5.6-terra · high · planned")
    }

    private func activeAgent(
        id: String, stageID: String?, selectionOrder: Int?,
        status: String = "running", taskLabel: String = "task", sessionID: String? = nil
    ) -> RunsWorkbenchPresentationModel.ActiveTimelineAgent {
        RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: id, title: id, providerID: "codex", modelID: "gpt-5.6-terra", plannedAssignment: plannedTerra,
            stageID: stageID, stageLabel: stageID, taskLabel: taskLabel, status: status, sessionID: sessionID,
            latestAt: Date(timeIntervalSince1970: 1), eventCount: 1, selectionOrder: selectionOrder, selectionUnavailableReason: nil
        )
    }

    private func stageCard(occurrenceCount: Int, occurrenceStatus: String = "Running") -> RunsWorkbenchPresentationModel.StageCard {
        RunsWorkbenchPresentationModel.StageCard(
            id: "state_current", ordinal: 4, title: "Proposal reviewed", ownerAgentTitle: "Lead Orchestrator",
            status: "active", statusText: "Running", isCurrent: true, iterationText: nil, attemptText: "Attempt 1",
            startedLabel: nil, completedLabel: nil, durationLabel: nil, evidenceLabels: [], artifactCount: 0,
            communicationCount: 0, approvalRequired: false,
            occurrences: (0..<occurrenceCount).map { stageOccurrence(index: $0, status: occurrenceStatus) },
            hiddenOccurrenceCount: 0, transitions: []
        )
    }

    private func stageOccurrence(index: Int = 0, status: String, taskName: String = "Draft proposal") -> RunsWorkbenchPresentationModel.StageOccurrence {
        RunsWorkbenchPresentationModel.StageOccurrence(
            id: "occurrence-\(index)", agentTitle: "Proposal Writer \(index + 1)", taskName: taskName,
            statusText: status, providerLabel: plannedTerra.visualSuffix, plannedAssignment: plannedTerra, executionCountLabel: "1 attempt"
        )
    }

    private func productionRunDetail(status: String) -> P031RunDetailPresentation {
        P031RunDetailPresentation(
            title: "Model variant proof", runID: "run-model-variant-proof", workflowLabel: "model_variant_proof",
            statusLabel: "Running", progressLabel: nil, pendingApprovalsLabel: nil, ideaContext: nil, stageTransitions: [],
            stageTopology: [P031StageTopologyPresentation(
                stageID: "stage-current", ordinal: 4, title: "Proposal reviewed", ownerAgentID: "lead_orchestrator",
                ownerAgentTitle: "Lead Orchestrator", status: "running", statusText: "Running", isCurrent: true,
                iterationText: nil, attemptText: "Attempt 1", startedLabel: nil, completedLabel: nil, durationLabel: nil,
                approvalRequired: false, artifactCount: 0, communicationCount: 1,
                occurrences: [P031StageTopologyOccurrencePresentation(
                    agentID: "proposal_writer", agentTitle: "Proposal Writer", taskName: "Draft proposal",
                    statusText: status, providerLabel: plannedTerra.visualSuffix, plannedAssignment: plannedTerra, executionCountLabel: "1 attempt"
                )],
                transitions: []
            )],
            approvalRows: [], artifactRows: [], artifactViewerRows: [], reportRows: [],
            activeAgentTimelineEntries: [P031ActiveAgentTimelinePresentation(
                id: "proposal-writer", title: "Proposal Writer", detail: "Draft proposal",
                timestamp: Date(timeIntervalSince1970: 1), stageID: "stage-current", providerID: "codex",
                modelID: "gpt-5.6-terra", plannedAssignment: plannedTerra, stageLabel: "Proposal reviewed",
                taskLabel: "Draft proposal", status: status.lowercased(), eventCount: 1, selectionOrder: 1,
                agentID: "proposal_writer", sessionID: nil
            )],
            catalogContext: nil, freshness: P031FreshnessSnapshot(state: .live, lastCheckedAt: Date()),
            refreshFeedbackText: "Live projection", emptyStateTitle: nil, errorDescription: nil, rawStatus: "running", failedStages: 0
        )
    }

    private func hostedSize<Content: View>(_ content: Content) -> CGSize {
        let host = NSHostingView(rootView: content)
        host.layoutSubtreeIfNeeded()
        return host.fittingSize
    }

    private func withHostedWindow<Content: View, R>(
        _ content: Content, width: CGFloat, height: CGFloat = 234,
        title: String = "Codex planned variant hosted proof",
        styleMask: NSWindow.StyleMask = [.titled], settle: TimeInterval = 0.05,
        _ body: (NSHostingView<Content>, NSWindow) throws -> R
    ) rethrows -> R {
        let host = NSHostingView(rootView: content)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: width, height: height), styleMask: styleMask, backing: .buffered, defer: false)
        window.title = title
        window.isReleasedWhenClosed = false
        window.contentView = host
        window.makeKeyAndOrderFront(nil)
        defer { window.orderOut(nil); window.contentView = nil; window.close() }
        let app = NSApplication.shared
        if app.responds(to: NSSelectorFromString("setAccessibilityEnhancedUserInterface:")) {
            app.setValue(true, forKey: "accessibilityEnhancedUserInterface")
        } else {
            Issue.record("AppKit test host cannot enable the SwiftUI accessibility tree")
        }
        RunLoop.current.run(until: Date().addingTimeInterval(settle))
        window.displayIfNeeded()
        return try body(host, window)
    }

    private func hostedAccessibilityStrings<Content: View>(_ content: Content, width: CGFloat) -> [String] {
        withHostedWindow(content, width: width) { host, _ in accessibilityStrings(from: host) }
    }

    private func hostedAccessibilityElements<Content: View>(_ content: Content, width: CGFloat, height: CGFloat = 234) -> [P036AccessibilityElementSnapshot] {
        withHostedWindow(content, width: width, height: height) { host, _ in accessibilityElements(from: host) }
    }

    private func accessibilityStrings(from root: NSView) -> [String] {
        accessibilityElements(from: root).flatMap { [$0.label, $0.value].compactMap { $0 }.filter { !$0.isEmpty } }
    }

    private func accessibilityElements(from root: NSView) -> [P036AccessibilityElementSnapshot] {
        var result: [P036AccessibilityElementSnapshot] = []
        var visited = Set<ObjectIdentifier>()
        func str(_ obj: NSObject, _ key: String) -> String? {
            obj.responds(to: NSSelectorFromString(key)) ? obj.value(forKey: key) as? String : nil
        }
        func visit(_ element: Any) {
            guard let obj = element as? NSObject, visited.insert(ObjectIdentifier(obj)).inserted else { return }
            let frame = obj.responds(to: NSSelectorFromString("accessibilityFrame")) ? (obj.value(forKey: "accessibilityFrame") as? NSValue)?.rectValue : nil
            result.append(P036AccessibilityElementSnapshot(
                identifier: str(obj, "accessibilityIdentifier"), label: str(obj, "accessibilityLabel"),
                value: str(obj, "accessibilityValue"), help: str(obj, "accessibilityHelp"), frame: frame
            ))
            if obj.responds(to: NSSelectorFromString("accessibilityChildren")), let children = obj.value(forKey: "accessibilityChildren") as? [Any] {
                children.forEach(visit)
            }
        }
        visit(root)
        return result
    }

    private func expectContained(_ child: P036AccessibilityElementSnapshot, in container: P036AccessibilityElementSnapshot) {
        guard let childFrame = child.frame, let containerFrame = container.frame else {
            Issue.record("hosted layout proof requires concrete accessibility frames")
            return
        }
        #expect(containerFrame.insetBy(dx: -0.5, dy: -0.5).contains(childFrame))
    }

    private func descendants<T: NSView>(of type: T.Type, in root: NSView) -> [T] {
        ((root as? T).map { [$0] } ?? []) + root.subviews.flatMap { descendants(of: type, in: $0) }
    }
}

private struct P036AccessibilityElementSnapshot {
    let identifier: String?
    let label: String?
    let value: String?
    let help: String?
    let frame: NSRect?
    var text: String? { value ?? label }
}
