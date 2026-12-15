import Foundation

/// P103: Live Agent Timeline presentation model and compound execution identity.
/// Strictly read-only over GraphQL read models and P046/P058 subscriptions.

// MARK: - Compound Execution Identity

struct ExecutionLaneKey: Hashable, Equatable, Sendable, Identifiable {
    let stageExecutionID: String
    let agentExecutionID: String
    let attemptIndex: Int
    let sessionGenerationID: String?

    var id: String { stringValue }
    var stringValue: String { "\(stageExecutionID):\(agentExecutionID):\(attemptIndex):\(sessionGenerationID ?? "gen0")" }

    init(stageExecutionID: String, agentExecutionID: String, attemptIndex: Int = 1, sessionGenerationID: String? = nil) {
        self.stageExecutionID = stageExecutionID
        self.agentExecutionID = agentExecutionID
        self.attemptIndex = attemptIndex
        self.sessionGenerationID = sessionGenerationID
    }
}

// MARK: - Turn State

enum TimelineTurnState: Equatable, Sendable {
    case liveWorkTurn(isStreaming: Bool)
    case settledOutput(isTerminal: Bool)
    case supersededAttempt(supersededByAttempt: Int)
    case unattributed

    var isStreaming: Bool { if case .liveWorkTurn(let s) = self { return s }; return false }
    var isSuperseded: Bool { if case .supersededAttempt = self { return true }; return false }
    var isUnattributed: Bool { if case .unattributed = self { return true }; return false }
    var isWorking: Bool { if case .liveWorkTurn(let s) = self { return !s }; return false }
    var isSettled: Bool { if case .settledOutput = self { return true }; return false }

    var description: String {
        switch self {
        case .liveWorkTurn(let streaming): return streaming ? "Live streaming" : "Working"
        case .settledOutput(let terminal): return terminal ? "Settled (terminal)" : "Settled"
        case .supersededAttempt(let by): return "Superseded by Attempt \(by)"
        case .unattributed: return "Unattributed"
        }
    }
}

// MARK: - Agent Lane & Stage Lane Group

struct TimelineAgentLane: Identifiable, Equatable, Sendable {
    let key: ExecutionLaneKey
    var id: String { key.stringValue }
    let agentID: String
    let title: String
    let providerID: String?
    let modelID: String?
    let stageID: String?
    let stageLabel: String?
    let taskLabel: String?
    let status: String
    let attemptIndex: Int
    let latestAt: Date
    let lastObservedReceiptAt: Date
    let eventCount: Int
    let turnState: TimelineTurnState
    let escalationSummary: String?
    let isEscalating: Bool
    let isPaused: Bool
    let entries: [RunsWorkbenchPresentationModel.TimelineEntry]

    var effectiveStageLabel: String {
        if let stageLabel, !stageLabel.isEmpty { return stageLabel }
        if let stageID, !stageID.isEmpty { return stageID }
        return "Stage"
    }

    init(
        key: ExecutionLaneKey, agentID: String, title: String, providerID: String?, modelID: String?,
        stageID: String?, stageLabel: String?, taskLabel: String?, status: String, attemptIndex: Int = 1,
        latestAt: Date, lastObservedReceiptAt: Date? = nil, eventCount: Int, turnState: TimelineTurnState,
        escalationSummary: String? = nil, isEscalating: Bool = false, isPaused: Bool = false,
        entries: [RunsWorkbenchPresentationModel.TimelineEntry]
    ) {
        self.key = key; self.agentID = agentID; self.title = title; self.providerID = providerID
        self.modelID = modelID; self.stageID = stageID; self.stageLabel = stageLabel; self.taskLabel = taskLabel
        self.status = status; self.attemptIndex = attemptIndex; self.latestAt = latestAt
        self.lastObservedReceiptAt = lastObservedReceiptAt ?? latestAt; self.eventCount = eventCount
        self.turnState = turnState; self.escalationSummary = escalationSummary
        self.isEscalating = isEscalating; self.isPaused = isPaused; self.entries = entries
    }

    var isStreaming: Bool { turnState.isStreaming }
    var isSuperseded: Bool { turnState.isSuperseded }
    var isUnattributed: Bool { turnState.isUnattributed }
    var hasActiveStreaming: Bool { turnState.isStreaming }
    var agentExecutionID: String { key.agentExecutionID }
}

struct TimelineStageLaneGroup: Identifiable, Equatable, Sendable {
    let id: String
    let ordinal: Int
    let title: String
    let status: String
    let isCurrent: Bool
    let agentLanes: [TimelineAgentLane]

    var totalEventCount: Int { agentLanes.reduce(0) { $0 + $1.eventCount } }
    var hasActiveStreaming: Bool { agentLanes.contains { $0.turnState.isStreaming } }
}

// MARK: - Silence Formatter (UI-003: client receipt time, >30s connected)

enum TimelineSilenceFormatter {
    static func silenceLabel(since: Date, isConnected: Bool = true, now: Date = Date()) -> String? {
        silenceLabel(lastObservedReceiptAt: since, isConnected: isConnected, now: now)
    }

    static func silenceLabel(lastObservedReceiptAt: Date?, isConnected: Bool = true, now: Date = Date()) -> String? {
        guard let lastObservedReceiptAt else { return nil }
        return silenceLabel(lastObservedReceiptAt: lastObservedReceiptAt, isConnected: isConnected, now: now)
    }

    static func silenceLabel(lastObservedReceiptAt: Date, isConnected: Bool = true, now: Date = Date()) -> String? {
        guard isConnected else { return nil }
        let elapsed = max(0, Int(now.timeIntervalSince(lastObservedReceiptAt)))
        guard elapsed > 30 else { return nil }
        let unit: String
        if elapsed < 60 {
            unit = "\(elapsed)s"
        } else if elapsed < 3600 {
            let (m, s) = (elapsed / 60, elapsed % 60)
            unit = s == 0 ? "\(m)m" : "\(m)m \(s)s"
        } else {
            let (h, m) = (elapsed / 3600, (elapsed % 3600) / 60)
            unit = m == 0 ? "\(h)h" : "\(h)h \(m)m"
        }
        return "No new observed events (\(unit))"
    }
}

// MARK: - Observation Connection State & Scroll Follow / Inspection Hold

enum TimelineObservationState: Equatable, Sendable {
    private static let compactTimestampFormatter: DateFormatter = {
        let f = DateFormatter()
        f.calendar = Calendar(identifier: .gregorian)
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(secondsFromGMT: 0)
        f.dateFormat = "HH:mm"
        return f
    }()

    case connecting
    case connected
    case reconnecting(attempt: Int, since: Date)
    case disconnected(reason: String?)

    var isConnected: Bool { if case .connected = self { return true }; return false }
    var isReconnecting: Bool { if case .reconnecting = self { return true }; return false }

    var connectionWarningLabel: String? {
        switch self {
        case .connecting: return "Connecting to runtime..."
        case .connected: return nil
        case .reconnecting(let attempt, _):
            return attempt > 1
                ? "Observation interrupted — reconnecting (attempt \(attempt))..."
                : "Observation interrupted — reconnecting..."
        case .disconnected(let reason):
            return "Observation disconnected: \(reason ?? "connection closed")"
        }
    }

    var accessibilityObservationHint: String { accessibilityObservationHint(lastObservedReceiptAt: nil) }

    func accessibilityObservationHint(lastObservedReceiptAt: Date? = nil) -> String {
        let suffix = lastObservedReceiptAt.map { ". Last event observed at \(Self.compactTimestampFormatter.string(from: $0))" } ?? ""
        switch self {
        case .connecting: return "Connecting to runtime..."
        case .connected: return "Live timeline connected"
        case .reconnecting: return "Timeline live updates paused, reconnecting to control plane\(suffix)"
        case .disconnected(let reason): return "Timeline live updates disconnected. \(reason ?? "")\(suffix)"
        }
    }
}

enum TimelineScrollFollowState: Equatable, Sendable {
    case following(laneKey: ExecutionLaneKey? = nil)
    case inspecting(entryID: String)
    case manualPaused(unseenEventCount: Int)

    var isFollowing: Bool { if case .following = self { return true }; return false }
    var isInspecting: Bool { if case .inspecting = self { return true }; return false }
    var isManualPaused: Bool { if case .manualPaused = self { return true }; return false }
}

struct TimelineInspectionHold: Equatable, Sendable {
    var inspectedEntryID: String?
    var focusedEntryID: String?
    var heldEntrySnapshot: RunsWorkbenchPresentationModel.TimelineEntry?

    var heldEntryIDs: Set<String> { Set([inspectedEntryID, focusedEntryID].compactMap { $0 }) }
    var isHolding: Bool { !heldEntryIDs.isEmpty }

    init(
        inspectedEntryID: String? = nil,
        focusedEntryID: String? = nil,
        heldEntrySnapshot: RunsWorkbenchPresentationModel.TimelineEntry? = nil
    ) {
        self.inspectedEntryID = inspectedEntryID
        self.focusedEntryID = focusedEntryID
        self.heldEntrySnapshot = heldEntrySnapshot
    }

    mutating func updateForInspected(entry: RunsWorkbenchPresentationModel.TimelineEntry?) {
        inspectedEntryID = entry?.id
        heldEntrySnapshot = entry
    }

    mutating func updateForFocused(entryID: String?) { focusedEntryID = entryID }

    mutating func transferID(from oldID: String, to newID: String) {
        if inspectedEntryID == oldID { inspectedEntryID = newID }
        if focusedEntryID == oldID { focusedEntryID = newID }
    }

    mutating func clear() {
        inspectedEntryID = nil; focusedEntryID = nil; heldEntrySnapshot = nil
    }
}

// MARK: - Attempt Attribution & Correlator (REL-002)

enum TimelineAttemptAttribution: Hashable, Equatable, Sendable {
    case attemptIndex(stageID: String, agentID: String, attemptIndex: Int, sessionGenerationID: String?)
    case unattributed(reason: String)

    var isUnattributed: Bool { if case .unattributed = self { return true }; return false }
    var attemptNumber: Int? { if case .attemptIndex(_, _, let idx, _) = self { return idx }; return nil }
    var unattributedReason: String? { if case .unattributed(let r) = self { return r }; return nil }
    var sessionGenerationID: String? { if case .attemptIndex(_, _, _, let g) = self { return g }; return nil }
}

final class TimelineAttemptCorrelator: @unchecked Sendable {
    private var openAttemptIndices: [String: Int] = [:]
    private var activeSessions: Set<String> = []
    private var durableStageAttempts: [String: Int] = [:]
    private var attemptGenerations: [String: [Int]] = [:]
    private var recordedAttempts: [String: Set<Int>] = [:]
    private var isHistoryIncomplete = false
    private var attemptsOpenedPostReconnect: [String: Set<Int>] = [:]

    init() {}

    func setDurableStageAttempt(stageID: String, attempt: Int) {
        guard attempt > 0 else { return }
        durableStageAttempts[stageID] = attempt
        isHistoryIncomplete = false
    }

    func invalidateUnprovenAttribution() { clearAll(incomplete: true) }
    func reset() { clearAll(incomplete: false) }

    private func clearAll(incomplete: Bool) {
        openAttemptIndices.removeAll()
        activeSessions.removeAll()
        durableStageAttempts.removeAll()
        attemptGenerations.removeAll()
        recordedAttempts.removeAll()
        attemptsOpenedPostReconnect.removeAll()
        isHistoryIncomplete = incomplete
    }

    func attribute(
        stageID: String?,
        agentID: String,
        sessionGenerationID: String?,
        eventKind: String,
        isTerminal: Bool,
        surfaceLabel: String? = nil,
        durableStageAttempt: Int? = nil,
        explicitAttemptIndex: Int? = nil
    ) -> TimelineAttemptAttribution {
        let sID = stageID ?? "unknown_stage"
        let effectiveDurableAttempt = durableStageAttempt ?? durableStageAttempts[sID]
        let k = "\(sID):\(agentID)"
        let gk = "\(k):\(sessionGenerationID ?? "nil_gen")"
        let isFinalizing = isTerminal || eventKind == "session_completed" || eventKind == "session_failed" || surfaceLabel == "final_response"

        func attributed(_ index: Int) -> TimelineAttemptAttribution {
            .attemptIndex(stageID: sID, agentID: agentID, attemptIndex: index, sessionGenerationID: sessionGenerationID)
        }

        // 0. Explicit attempt index on event
        if let explicit = explicitAttemptIndex {
            recordedAttempts[k, default: []].insert(explicit)
            attemptGenerations[gk, default: []].append(explicit)
            if isFinalizing, explicit == openAttemptIndices[k] { activeSessions.remove(k) }
            return attributed(explicit)
        }

        // 1. Explicit lifecycle start opens a new attempt epoch
        if eventKind == "session_started" {
            let nextIndex: Int
            if let durable = effectiveDurableAttempt, durable > (openAttemptIndices[k] ?? 0) {
                nextIndex = durable
            } else if let open = openAttemptIndices[k] {
                nextIndex = open + 1
            } else if let durable = effectiveDurableAttempt {
                nextIndex = durable
            } else if !isHistoryIncomplete {
                nextIndex = 1
            } else {
                return .unattributed(reason: "missing_durable_topology")
            }
            openAttemptIndices[k] = nextIndex
            activeSessions.insert(k)
            recordedAttempts[k, default: []].insert(nextIndex)
            attemptGenerations[gk, default: []].append(nextIndex)
            if isHistoryIncomplete { attemptsOpenedPostReconnect[k, default: []].insert(nextIndex) }
            return attributed(nextIndex)
        }

        // 2. Terminal or response-finalizing event
        if isFinalizing {
            let allAttempts = recordedAttempts[k] ?? []
            let matchingAttempts = sessionGenerationID != nil ? (attemptGenerations[gk] ?? []) : []

            if isHistoryIncomplete {
                let postReconnectAttempts = attemptsOpenedPostReconnect[k] ?? []
                if !matchingAttempts.isEmpty {
                    guard matchingAttempts.count == 1, let uniqueAttempt = matchingAttempts.first, postReconnectAttempts.contains(uniqueAttempt) else {
                        return .unattributed(reason: "unproven_attempt_lineage")
                    }
                    if uniqueAttempt == openAttemptIndices[k] { activeSessions.remove(k) }
                    return attributed(uniqueAttempt)
                }
                if let openIndex = openAttemptIndices[k], postReconnectAttempts == [openIndex], allAttempts == [openIndex] {
                    activeSessions.remove(k)
                    return attributed(openIndex)
                }
                return .unattributed(reason: "unproven_attempt_lineage")
            }

            if !matchingAttempts.isEmpty {
                guard matchingAttempts.count == 1, let uniqueAttempt = matchingAttempts.first else {
                    return .unattributed(reason: "ambiguous_late_terminal")
                }
                if uniqueAttempt == openAttemptIndices[k] { activeSessions.remove(k) }
                return attributed(uniqueAttempt)
            }
            if allAttempts.count > 1 { return .unattributed(reason: "ambiguous_late_terminal") }
            if let singleAttempt = allAttempts.first, singleAttempt == openAttemptIndices[k] {
                activeSessions.remove(k)
                return attributed(singleAttempt)
            }
            if allAttempts.isEmpty, let openIndex = openAttemptIndices[k] {
                activeSessions.remove(k)
                recordedAttempts[k, default: []].insert(openIndex)
                if sessionGenerationID != nil { attemptGenerations[gk, default: []].append(openIndex) }
                return attributed(openIndex)
            }
            return .unattributed(reason: "unproven_attempt_lineage")
        }

        // 3. Active open session for this (stage, agent)
        if activeSessions.contains(k), var currentIndex = openAttemptIndices[k] {
            if let durable = effectiveDurableAttempt, durable > currentIndex {
                currentIndex = durable
                openAttemptIndices[k] = durable
                recordedAttempts[k, default: []].insert(durable)
                if sessionGenerationID != nil { attemptGenerations[gk, default: []].append(durable) }
            }
            if sessionGenerationID != nil {
                let matchingAttempts = attemptGenerations[gk] ?? []
                if matchingAttempts.count == 1, let uniqueAttempt = matchingAttempts.first, uniqueAttempt != currentIndex {
                    return attributed(uniqueAttempt)
                }
            }
            return attributed(currentIndex)
        }

        // 4. In-flight event when durable stage attempt is known and unambiguous
        if let durable = effectiveDurableAttempt,
           (recordedAttempts[k] ?? []).isEmpty || recordedAttempts[k] == [durable],
           openAttemptIndices[k] == nil || openAttemptIndices[k] == durable {
            openAttemptIndices[k] = durable
            activeSessions.insert(k)
            recordedAttempts[k, default: []].insert(durable)
            if sessionGenerationID != nil { attemptGenerations[gk, default: []].append(durable) }
            return attributed(durable)
        }

        return .unattributed(reason: "unproven_attempt_lineage")
    }
}

// MARK: - Escalation Status (API-001 & API-002)

struct TimelineExecutionEscalationStatus: Equatable, Sendable {
    let summary: String?
    let isEscalating: Bool
    let isPaused: Bool
    let tierKind: String?
    let pauseReason: String?
    let trigger: String?

    init(
        summary: String? = nil, isEscalating: Bool = false, isPaused: Bool = false,
        tierKind: String? = nil, pauseReason: String? = nil, trigger: String? = nil
    ) {
        self.summary = summary; self.isEscalating = isEscalating; self.isPaused = isPaused
        self.tierKind = tierKind; self.pauseReason = pauseReason; self.trigger = trigger
    }

    static let empty = TimelineExecutionEscalationStatus()
}

// MARK: - Composer / Presenter Normalizer

enum P103TimelineComposer {
    struct LanePartitionKey: Hashable, Sendable {
        let stageExecutionID: String
        let agentExecutionID: String
        let attemptIndex: Int
    }

    private struct EntrySignals {
        let hasStreaming: Bool
        let hasFailure: Bool
        let hasCancel: Bool
        let hasComplete: Bool
    }

    static func composeStageGroups(
        stages: [RunsWorkbenchPresentationModel.StageCard],
        activeAgents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent],
        entries: [RunsWorkbenchPresentationModel.TimelineEntry],
        escalationChains: [EscalationChainStateDTO] = [],
        observationState: TimelineObservationState = .connected,
        receiptWatermarks: [LanePartitionKey: Date] = [:],
        stageExecutions: [P031StageAgentExecutionReadModel] = []
    ) -> [TimelineStageLaneGroup] {
        var entriesByStageAndAgent: [String: [String: [RunsWorkbenchPresentationModel.TimelineEntry]]] = [:]
        for entry in entries {
            entriesByStageAndAgent[entry.stageID ?? "unknown_stage", default: [:]][entry.agentID ?? "unknown_agent", default: []].append(entry)
        }
        var agentsByStage: [String: [RunsWorkbenchPresentationModel.ActiveTimelineAgent]] = [:]
        for agent in activeAgents {
            agentsByStage[agent.stageID ?? "unknown_stage", default: []].append(agent)
        }

        var groups: [TimelineStageLaneGroup] = []
        if !stages.isEmpty {
            for stage in stages.sorted(by: { $0.ordinal < $1.ordinal }) {
                let sID = stage.id
                let stageEntries = entriesByStageAndAgent[sID] ?? [:]
                var lanes: [TimelineAgentLane] = []
                var processedAgentIDs: Set<String> = []
                for agent in agentsByStage[sID] ?? [] {
                    processedAgentIDs.insert(agent.id)
                    lanes.append(contentsOf: createLanes(
                        stageID: sID, stageTitle: stage.title, stageStatus: stage.status, stageStatusText: stage.statusText,
                        agent: agent, entries: stageEntries[agent.id] ?? [], escalationChains: escalationChains,
                        receiptWatermarks: receiptWatermarks, stageExecutions: stageExecutions
                    ))
                }
                for (aID, unlistedEntries) in stageEntries where !processedAgentIDs.contains(aID) {
                    lanes.append(contentsOf: createFallbackLanes(
                        stageID: sID, stageTitle: stage.title, stageStatus: stage.status, stageStatusText: stage.statusText,
                        agentID: aID, entries: unlistedEntries, escalationChains: escalationChains,
                        receiptWatermarks: receiptWatermarks, durableStageAttempt: stage.attemptNumber, stageExecutions: stageExecutions
                    ))
                }
                groups.append(TimelineStageLaneGroup(
                    id: sID, ordinal: stage.ordinal, title: stage.title,
                    status: stage.statusText, isCurrent: stage.isCurrent, agentLanes: lanes
                ))
            }
        } else {
            for (sID, stageAgents) in agentsByStage {
                let lanes = stageAgents.flatMap { agent in
                    createLanes(
                        stageID: sID, stageTitle: agent.stageLabel ?? sID, stageStatus: agent.status, stageStatusText: nil,
                        agent: agent, entries: entriesByStageAndAgent[sID]?[agent.id] ?? [], escalationChains: escalationChains,
                        receiptWatermarks: receiptWatermarks, stageExecutions: stageExecutions
                    )
                }
                groups.append(TimelineStageLaneGroup(
                    id: sID, ordinal: 0, title: stageAgents.first?.stageLabel ?? sID,
                    status: "Active", isCurrent: true, agentLanes: lanes
                ))
            }
        }

        // REL-003: Retain unlisted or orphan stage entries in explicit unattached groups
        let handledStageIDs = Set(groups.map(\.id))
        for sID in entriesByStageAndAgent.keys.filter({ !handledStageIDs.contains($0) }).sorted() {
            let stageTitle = sID == "unknown_stage" ? "Unattached Activity" : sID
            let lanes = (entriesByStageAndAgent[sID] ?? [:]).sorted { $0.key < $1.key }.flatMap { aID, unlistedEntries in
                createFallbackLanes(
                    stageID: sID, stageTitle: stageTitle, stageStatus: nil, stageStatusText: nil,
                    agentID: aID, entries: unlistedEntries, escalationChains: escalationChains,
                    receiptWatermarks: receiptWatermarks, durableStageAttempt: nil, stageExecutions: stageExecutions
                )
            }
            if !lanes.isEmpty {
                groups.append(TimelineStageLaneGroup(
                    id: sID, ordinal: (groups.map(\.ordinal).max() ?? 0) + 1, title: stageTitle,
                    status: "Unattached", isCurrent: true, agentLanes: lanes
                ))
            }
        }

        let totalLanes = groups.reduce(0) { $0 + $1.agentLanes.count }
        Task { @MainActor in P103UICounters.shared.recordLanesRendered(count: totalLanes) }
        return groups
    }

    static func resolveEscalation(
        laneKey: ExecutionLaneKey,
        agentID: String,
        chains: [EscalationChainStateDTO],
        isExecutionActive: Bool = true
    ) -> TimelineExecutionEscalationStatus {
        guard !chains.isEmpty else { return .empty }
        let candidateChains = chains.filter {
            $0.agentId == agentID && $0.executionMetas?.contains { $0.agentExecutionId == laneKey.agentExecutionID } == true
        }
        guard let matchingChain = candidateChains.max(by: { lhs, rhs in
            let lActive = lhs.statusRaw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "active" ? 1 : 0
            let rActive = rhs.statusRaw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "active" ? 1 : 0
            return lActive != rActive ? lActive < rActive : lhs.updatedAt < rhs.updatedAt
        }),
            matchingChain.executionMetasTruncated != true,
            let metas = matchingChain.executionMetas, !metas.isEmpty,
            let matchingMeta = metas.filter({ $0.agentExecutionId == laneKey.agentExecutionID }).max(by: { $0.tierAttemptIndex < $1.tierAttemptIndex }),
            (matchingMeta.triggerRaw != nil) || (matchingMeta.tierAttemptIndex > 1)
        else { return .empty }

        let chainStatus = matchingChain.statusRaw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let tierDisplay = matchingMeta.tierKindRaw.replacingOccurrences(of: "_", with: " ")
        if ["cancelled", "exhausted", "settled"].contains(chainStatus) {
            return TimelineExecutionEscalationStatus(
                summary: "Escalation \(chainStatus): \(tierDisplay)",
                tierKind: matchingMeta.tierKindRaw, trigger: matchingMeta.triggerRaw
            )
        }

        let maxTierAttempt = metas.filter { $0.tierId == matchingChain.currentTierId }.map(\.tierAttemptIndex).max() ?? 0
        let isCurrentTierAttempt = matchingChain.currentTierId == matchingMeta.tierId && matchingMeta.tierAttemptIndex == maxTierAttempt
        if (chainStatus == "paused" || matchingChain.pauseReasonRaw != nil) && isCurrentTierAttempt {
            return TimelineExecutionEscalationStatus(
                summary: "Paused: \(matchingChain.pauseReasonRaw ?? "approval")",
                isPaused: true, tierKind: matchingMeta.tierKindRaw,
                pauseReason: matchingChain.pauseReasonRaw, trigger: matchingMeta.triggerRaw
            )
        }
        if chainStatus == "active" && isCurrentTierAttempt && isExecutionActive {
            return TimelineExecutionEscalationStatus(
                summary: "Escalating: \(tierDisplay)",
                isEscalating: true, tierKind: matchingMeta.tierKindRaw, trigger: matchingMeta.triggerRaw
            )
        }
        return TimelineExecutionEscalationStatus(
            summary: "Escalation history: \(tierDisplay)",
            tierKind: matchingMeta.tierKindRaw, trigger: matchingMeta.triggerRaw
        )
    }

    static func resolveEscalation(laneKey: ExecutionLaneKey, agentID: String, chain: EscalationChainStateDTO?) -> TimelineExecutionEscalationStatus {
        guard let chain else { return .empty }
        return resolveEscalation(laneKey: laneKey, agentID: agentID, chains: [chain])
    }

    // MARK: - Shared Lane Helpers

    private static func stageFlags(_ stageStatus: String?) -> (settled: Bool, failed: Bool, cancelled: Bool) {
        guard let s = stageStatus?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() else { return (false, false, false) }
        return (["completed", "failed", "cancelled", "skipped"].contains(s), s == "failed", s == "cancelled")
    }

    private static func partitionEntries(
        _ entries: [RunsWorkbenchPresentationModel.TimelineEntry],
        stageID: String,
        defaultAgentExecID: String
    ) -> (byPartition: [LanePartitionKey: [RunsWorkbenchPresentationModel.TimelineEntry]], unattributed: [RunsWorkbenchPresentationModel.TimelineEntry]) {
        var byPartition: [LanePartitionKey: [RunsWorkbenchPresentationModel.TimelineEntry]] = [:]
        var unattributed: [RunsWorkbenchPresentationModel.TimelineEntry] = []
        for entry in entries {
            if let attempt = entry.attemptIndex, attempt > 0 {
                let key = LanePartitionKey(
                    stageExecutionID: entry.stageExecutionID ?? stageID,
                    agentExecutionID: entry.agentExecutionID ?? defaultAgentExecID,
                    attemptIndex: attempt
                )
                byPartition[key, default: []].append(entry)
            } else {
                unattributed.append(entry)
            }
        }
        return (byPartition, unattributed)
    }

    private static func sortedKeys(_ keys: Dictionary<LanePartitionKey, [RunsWorkbenchPresentationModel.TimelineEntry]>.Keys) -> [LanePartitionKey] {
        keys.sorted { $0.attemptIndex != $1.attemptIndex ? $0.attemptIndex < $1.attemptIndex : $0.agentExecutionID < $1.agentExecutionID }
    }

    private static func entrySignals(
        in entries: [RunsWorkbenchPresentationModel.TimelineEntry],
        currentAgentStatus: String? = nil
    ) -> EntrySignals {
        func has(_ outcome: String, _ kind: String) -> Bool {
            entries.contains { $0.terminalOutcome == outcome || $0.eventKind == kind || $0.surfaceLabel == kind }
                || currentAgentStatus == outcome
        }
        return EntrySignals(
            hasStreaming: entries.contains { $0.isStreaming },
            hasFailure: has("failed", "session_failed"),
            hasCancel: has("cancelled", "session_cancelled"),
            hasComplete: has("completed", "session_completed")
        )
    }

    private static func executionStatus(for agentExecutionID: String, in stageExecutions: [P031StageAgentExecutionReadModel]) -> String? {
        stageExecutions.first { $0.id == agentExecutionID }?.status?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    private static func resolveTurnState(
        isLatest: Bool, maxAttemptIndex: Int, isStageSettled: Bool, executionStatus: String?,
        isAgentRunning: Bool, signals: EntrySignals
    ) -> TimelineTurnState {
        if !isLatest { return .supersededAttempt(supersededByAttempt: maxAttemptIndex) }
        if isStageSettled || ["completed", "failed", "cancelled"].contains(executionStatus ?? "") { return .settledOutput(isTerminal: true) }
        if isAgentRunning { return .liveWorkTurn(isStreaming: signals.hasStreaming) }
        if signals.hasFailure || signals.hasCancel || signals.hasComplete { return .settledOutput(isTerminal: true) }
        return signals.hasStreaming ? .liveWorkTurn(isStreaming: true) : .settledOutput(isTerminal: false)
    }

    private static func resolveLaneStatus(
        isLatest: Bool, executionStatus: String?, stage: (settled: Bool, failed: Bool, cancelled: Bool),
        isAgentRunning: Bool, signals: EntrySignals, defaultStatus: String
    ) -> String {
        if !isLatest { return "superseded" }
        if let execStatus = executionStatus, !execStatus.isEmpty { return execStatus }
        if stage.settled {
            if signals.hasFailure { return "failed" }
            if signals.hasCancel || stage.cancelled { return "cancelled" }
            if signals.hasComplete { return "completed" }
            return stage.failed ? "failed" : "completed"
        }
        if isAgentRunning { return "running" }
        if signals.hasFailure { return "failed" }
        if signals.hasCancel { return "cancelled" }
        if signals.hasComplete { return "completed" }
        return defaultStatus
    }

    private static func formattedLaneTitle(
        base: String, key: LanePartitionKey, partitionKeys: [LanePartitionKey],
        maxAttemptIndex: Int, isActiveMultiExec: Bool, isLatestAttempt: Bool
    ) -> String {
        guard maxAttemptIndex > 1 || partitionKeys.count > 1 else { return base }
        if partitionKeys.filter({ $0.attemptIndex == key.attemptIndex }).count > 1 {
            return isActiveMultiExec
                ? "\(base) (\(key.agentExecutionID), Attempt \(key.attemptIndex))"
                : "\(base) (\(key.agentExecutionID), Attempt \(key.attemptIndex) — Superseded)"
        }
        return isLatestAttempt
            ? "\(base) (Attempt \(key.attemptIndex))"
            : "\(base) (Attempt \(key.attemptIndex) — Superseded)"
    }

    private static func makeUnattachedLane(
        stageID: String, stageTitle: String, agentID: String, titlePrefix: String,
        providerID: String?, modelID: String?, entries: [RunsWorkbenchPresentationModel.TimelineEntry]
    ) -> TimelineAgentLane {
        TimelineAgentLane(
            key: ExecutionLaneKey(stageExecutionID: stageID, agentExecutionID: "\(agentID)_unattached", attemptIndex: 0, sessionGenerationID: nil),
            agentID: agentID, title: "\(titlePrefix) (Unattached Events)",
            providerID: providerID, modelID: modelID, stageID: stageID, stageLabel: stageTitle, taskLabel: nil,
            status: "unattached", attemptIndex: 0,
            latestAt: entries.map(\.timestamp).max() ?? Date(),
            lastObservedReceiptAt: entries.map(\.receivedAt).max() ?? Date(),
            eventCount: entries.count, turnState: .unattributed,
            entries: entries.sorted { $0.timestamp > $1.timestamp }
        )
    }

    private static func createLanes(
        stageID: String, stageTitle: String, stageStatus: String? = nil, stageStatusText: String? = nil,
        agent: RunsWorkbenchPresentationModel.ActiveTimelineAgent,
        entries: [RunsWorkbenchPresentationModel.TimelineEntry],
        escalationChains: [EscalationChainStateDTO],
        receiptWatermarks: [LanePartitionKey: Date] = [:],
        stageExecutions: [P031StageAgentExecutionReadModel] = []
    ) -> [TimelineAgentLane] {
        let stage = stageFlags(stageStatus)
        var (entriesByPartition, unattributedEntries) = partitionEntries(entries, stageID: stageID, defaultAgentExecID: agent.id)
        let activeStageExecID = agent.stageExecutionID ?? stageID
        let activeAttempt = agent.attemptIndex ?? 1
        let activeKey: LanePartitionKey
        let needsActiveLane: Bool
        if let activeAgentExecID = agent.agentExecutionID {
            activeKey = LanePartitionKey(stageExecutionID: activeStageExecID, agentExecutionID: activeAgentExecID, attemptIndex: activeAttempt)
            needsActiveLane = !entriesByPartition.keys.contains(activeKey)
        } else {
            activeKey = LanePartitionKey(stageExecutionID: activeStageExecID, agentExecutionID: agent.id, attemptIndex: activeAttempt)
            needsActiveLane = !entriesByPartition.keys.contains { $0.attemptIndex == activeAttempt }
        }
        if agent.status.lowercased() == "running", !stage.settled, needsActiveLane {
            entriesByPartition[activeKey] = []
        }

        var resultLanes: [TimelineAgentLane] = []
        if entriesByPartition.isEmpty {
            let agentExecID = agent.agentExecutionID ?? agent.id
            let laneKey = ExecutionLaneKey(
                stageExecutionID: activeStageExecID, agentExecutionID: agentExecID,
                attemptIndex: activeAttempt, sessionGenerationID: agent.sessionID
            )
            let esc = resolveEscalation(laneKey: laneKey, agentID: agent.id, chains: escalationChains, isExecutionActive: agent.status.lowercased() == "running" && !stage.settled)
            let execStatus = executionStatus(for: agentExecID, in: stageExecutions)
            let laneStatus: String = {
                if let s = execStatus, !s.isEmpty { return s }
                if stage.failed { return "failed" }
                if stage.settled { return stage.cancelled ? "cancelled" : "completed" }
                return agent.status
            }()
            let turnState: TimelineTurnState = (stage.settled || ["completed", "failed", "cancelled"].contains(execStatus ?? ""))
                ? .settledOutput(isTerminal: true) : .liveWorkTurn(isStreaming: false)
            resultLanes.append(TimelineAgentLane(
                key: laneKey, agentID: agent.id, title: agent.title, providerID: agent.providerID, modelID: agent.modelID,
                stageID: stageID, stageLabel: agent.stageLabel ?? stageTitle, taskLabel: agent.taskLabel,
                status: laneStatus, attemptIndex: activeAttempt, latestAt: agent.latestAt,
                lastObservedReceiptAt: agent.clientObservedAt, eventCount: agent.eventCount, turnState: turnState,
                escalationSummary: esc.summary, isEscalating: esc.isEscalating, isPaused: esc.isPaused, entries: []
            ))
        } else {
            let partitionKeys = sortedKeys(entriesByPartition.keys)
            let maxAttemptIndex = partitionKeys.map(\.attemptIndex).max() ?? 1
            for key in partitionKeys {
                let attemptEntries = entriesByPartition[key] ?? []
                let isLatestAttempt = key.attemptIndex == maxAttemptIndex
                let isCurrentActiveAgent = (agent.status.lowercased() == "running" && key == activeKey)
                    || (isLatestAttempt && (agent.agentExecutionID == nil || agent.agentExecutionID == key.agentExecutionID))
                let laneKey = ExecutionLaneKey(
                    stageExecutionID: key.stageExecutionID, agentExecutionID: key.agentExecutionID, attemptIndex: key.attemptIndex,
                    sessionGenerationID: attemptEntries.first?.sessionID ?? (isCurrentActiveAgent ? agent.sessionID : nil)
                )
                let signals = entrySignals(in: attemptEntries, currentAgentStatus: isCurrentActiveAgent ? agent.status.lowercased() : nil)
                let isAgentRunning = isCurrentActiveAgent && agent.status.lowercased() == "running" && !stage.settled
                let esc = resolveEscalation(laneKey: laneKey, agentID: agent.id, chains: escalationChains, isExecutionActive: isAgentRunning)
                let execStatus = executionStatus(for: key.agentExecutionID, in: stageExecutions)
                let turnState = resolveTurnState(
                    isLatest: isLatestAttempt, maxAttemptIndex: maxAttemptIndex, isStageSettled: stage.settled,
                    executionStatus: execStatus, isAgentRunning: isAgentRunning, signals: signals
                )
                let title = formattedLaneTitle(
                    base: agent.title, key: key, partitionKeys: partitionKeys, maxAttemptIndex: maxAttemptIndex,
                    isActiveMultiExec: isCurrentActiveAgent, isLatestAttempt: isLatestAttempt
                )
                let laneStatus = resolveLaneStatus(
                    isLatest: isLatestAttempt, executionStatus: execStatus, stage: stage, isAgentRunning: isAgentRunning,
                    signals: signals, defaultStatus: agent.status.isEmpty ? "settled" : agent.status
                )
                let lastReceipt = [receiptWatermarks[key], attemptEntries.compactMap(\.receivedAt).max()].compactMap { $0 }.max()
                    ?? (isCurrentActiveAgent ? agent.clientObservedAt : agent.latestAt)
                resultLanes.append(TimelineAgentLane(
                    key: laneKey, agentID: agent.id, title: title, providerID: agent.providerID, modelID: agent.modelID,
                    stageID: stageID, stageLabel: agent.stageLabel ?? stageTitle, taskLabel: agent.taskLabel,
                    status: laneStatus, attemptIndex: key.attemptIndex,
                    latestAt: attemptEntries.map(\.timestamp).max() ?? agent.latestAt,
                    lastObservedReceiptAt: lastReceipt, eventCount: attemptEntries.count, turnState: turnState,
                    escalationSummary: esc.summary, isEscalating: esc.isEscalating, isPaused: esc.isPaused,
                    entries: attemptEntries.sorted { $0.timestamp > $1.timestamp }
                ))
            }
        }

        if !unattributedEntries.isEmpty {
            resultLanes.append(makeUnattachedLane(
                stageID: stageID, stageTitle: stageTitle, agentID: agent.id, titlePrefix: agent.title,
                providerID: agent.providerID, modelID: agent.modelID, entries: unattributedEntries
            ))
        }
        return resultLanes
    }

    private static func createFallbackLanes(
        stageID: String, stageTitle: String, stageStatus: String? = nil, stageStatusText: String? = nil,
        agentID: String, entries: [RunsWorkbenchPresentationModel.TimelineEntry],
        escalationChains: [EscalationChainStateDTO] = [],
        receiptWatermarks: [LanePartitionKey: Date] = [:],
        durableStageAttempt: Int? = nil,
        stageExecutions: [P031StageAgentExecutionReadModel] = []
    ) -> [TimelineAgentLane] {
        let stage = stageFlags(stageStatus)
        let (entriesByPartition, unattributedEntries) = partitionEntries(entries, stageID: stageID, defaultAgentExecID: agentID)
        let partitionKeys = sortedKeys(entriesByPartition.keys)
        let maxAttemptIndex = max(partitionKeys.map(\.attemptIndex).max() ?? 1, durableStageAttempt ?? 1)
        let baseTitle = agentID.replacingOccurrences(of: "_", with: " ").capitalized

        var lanes: [TimelineAgentLane] = partitionKeys.map { key in
            let attemptEntries = entriesByPartition[key] ?? []
            let isLatest = key.attemptIndex == maxAttemptIndex
            let firstEntry = attemptEntries.first
            let laneKey = ExecutionLaneKey(
                stageExecutionID: key.stageExecutionID, agentExecutionID: key.agentExecutionID,
                attemptIndex: key.attemptIndex, sessionGenerationID: firstEntry?.sessionID
            )
            let signals = entrySignals(in: attemptEntries)
            let isActive = isLatest && !stage.settled && !signals.hasFailure && !signals.hasCancel && !signals.hasComplete
            let esc = resolveEscalation(laneKey: laneKey, agentID: agentID, chains: escalationChains, isExecutionActive: isActive)
            let execStatus = executionStatus(for: key.agentExecutionID, in: stageExecutions)
            let turnState = resolveTurnState(
                isLatest: isLatest, maxAttemptIndex: maxAttemptIndex, isStageSettled: stage.settled,
                executionStatus: execStatus, isAgentRunning: false, signals: signals
            )
            let title = formattedLaneTitle(
                base: baseTitle, key: key, partitionKeys: partitionKeys, maxAttemptIndex: maxAttemptIndex,
                isActiveMultiExec: isLatest, isLatestAttempt: isLatest
            )
            let laneStatus = resolveLaneStatus(
                isLatest: isLatest, executionStatus: execStatus, stage: stage, isAgentRunning: false,
                signals: signals, defaultStatus: signals.hasStreaming ? "streaming" : "settled"
            )
            let lastReceipt = [receiptWatermarks[key], attemptEntries.compactMap(\.receivedAt).max()].compactMap { $0 }.max()
                ?? (firstEntry?.receivedAt ?? Date())
            return TimelineAgentLane(
                key: laneKey, agentID: agentID, title: title, providerID: firstEntry?.providerID, modelID: nil,
                stageID: stageID, stageLabel: stageTitle, taskLabel: nil, status: laneStatus,
                attemptIndex: key.attemptIndex, latestAt: attemptEntries.map(\.timestamp).max() ?? Date(),
                lastObservedReceiptAt: lastReceipt, eventCount: attemptEntries.count, turnState: turnState,
                escalationSummary: esc.summary, isEscalating: esc.isEscalating, isPaused: esc.isPaused,
                entries: attemptEntries.sorted { $0.timestamp > $1.timestamp }
            )
        }

        if !unattributedEntries.isEmpty {
            lanes.append(makeUnattachedLane(
                stageID: stageID, stageTitle: stageTitle, agentID: agentID, titlePrefix: baseTitle,
                providerID: unattributedEntries.first?.providerID, modelID: nil, entries: unattributedEntries
            ))
        }
        return lanes
    }

    // MARK: - Canonical Artifact Matcher (API-003)

    static func matchesArtifact(
        entry: RunsWorkbenchPresentationModel.TimelineEntry,
        artifact: P031ArtifactViewerPresentation
    ) -> Bool {
        guard let entryAttempt = entry.attemptIndex, let artAttempt = artifact.attemptNumber,
              entryAttempt > 0, entryAttempt == artAttempt,
              let entryStage = entry.stageID, entryStage == artifact.stageID,
              let entryAgent = entry.agentID, let artAgent = artifact.agentID, entryAgent == artAgent,
              let entryStageExec = entry.stageExecutionID, let artStageExec = artifact.stageExecutionID, entryStageExec == artStageExec,
              let entryAgentExec = entry.agentExecutionID, let artAgentExec = artifact.sourceAgentExecutionID, entryAgentExec == artAgentExec
        else { return false }
        return true
    }
}
