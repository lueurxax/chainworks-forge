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

    var stringValue: String {
        "\(stageExecutionID):\(agentExecutionID):\(attemptIndex):\(sessionGenerationID ?? "gen0")"
    }

    init(
        stageExecutionID: String,
        agentExecutionID: String,
        attemptIndex: Int = 1,
        sessionGenerationID: String? = nil
    ) {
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

    var isStreaming: Bool {
        if case .liveWorkTurn(let streaming) = self { return streaming }
        return false
    }

    var isSuperseded: Bool {
        if case .supersededAttempt = self { return true }
        return false
    }

    var isUnattributed: Bool {
        if case .unattributed = self { return true }
        return false
    }

    var isWorking: Bool {
        if case .liveWorkTurn(let streaming) = self {
            return !streaming
        }
        return false
    }

    var isSettled: Bool {
        if case .settledOutput = self {
            return true
        }
        return false
    }

    var description: String {
        switch self {
        case .liveWorkTurn(let streaming):
            return streaming ? "Live streaming" : "Working"
        case .settledOutput(let terminal):
            return terminal ? "Settled (terminal)" : "Settled"
        case .supersededAttempt(let by):
            return "Superseded by Attempt \(by)"
        case .unattributed:
            return "Unattributed"
        }
    }
}

// MARK: - Agent Lane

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
        if let stageLabel, !stageLabel.isEmpty {
            return stageLabel
        }
        if let stageID, !stageID.isEmpty {
            return stageID
        }
        return "Stage"
    }

    init(
        key: ExecutionLaneKey,
        agentID: String,
        title: String,
        providerID: String?,
        modelID: String?,
        stageID: String?,
        stageLabel: String?,
        taskLabel: String?,
        status: String,
        attemptIndex: Int = 1,
        latestAt: Date,
        lastObservedReceiptAt: Date? = nil,
        eventCount: Int,
        turnState: TimelineTurnState,
        escalationSummary: String? = nil,
        isEscalating: Bool = false,
        isPaused: Bool = false,
        entries: [RunsWorkbenchPresentationModel.TimelineEntry]
    ) {
        self.key = key
        self.agentID = agentID
        self.title = title
        self.providerID = providerID
        self.modelID = modelID
        self.stageID = stageID
        self.stageLabel = stageLabel
        self.taskLabel = taskLabel
        self.status = status
        self.attemptIndex = attemptIndex
        self.latestAt = latestAt
        self.lastObservedReceiptAt = lastObservedReceiptAt ?? latestAt
        self.eventCount = eventCount
        self.turnState = turnState
        self.escalationSummary = escalationSummary
        self.isEscalating = isEscalating
        self.isPaused = isPaused
        self.entries = entries
    }

    var isStreaming: Bool { turnState.isStreaming }
    var isSuperseded: Bool { turnState.isSuperseded }
    var isUnattributed: Bool { turnState.isUnattributed }
    var hasActiveStreaming: Bool { turnState.isStreaming }
    var agentExecutionID: String { key.agentExecutionID }
}

// MARK: - Stage Lane Group

struct TimelineStageLaneGroup: Identifiable, Equatable, Sendable {
    let id: String // stageID
    let ordinal: Int
    let title: String
    let status: String
    let isCurrent: Bool
    let agentLanes: [TimelineAgentLane]

    var totalEventCount: Int {
        agentLanes.reduce(0) { $0 + $1.eventCount }
    }

    var hasActiveStreaming: Bool {
        agentLanes.contains(where: { $0.turnState.isStreaming })
    }

    init(
        id: String,
        ordinal: Int,
        title: String,
        status: String,
        isCurrent: Bool,
        agentLanes: [TimelineAgentLane]
    ) {
        self.id = id
        self.ordinal = ordinal
        self.title = title
        self.status = status
        self.isCurrent = isCurrent
        self.agentLanes = agentLanes
    }
}

// MARK: - Silence Formatter (UI-003: Measured strictly from client receipt time, >30s connected)

enum TimelineSilenceFormatter {
    static func silenceLabel(
        since: Date,
        isConnected: Bool = true,
        now: Date = Date()
    ) -> String? {
        silenceLabel(lastObservedReceiptAt: since, isConnected: isConnected, now: now)
    }

    static func silenceLabel(
        lastObservedReceiptAt: Date?,
        isConnected: Bool = true,
        now: Date = Date()
    ) -> String? {
        guard let lastObservedReceiptAt else { return nil }
        return silenceLabel(lastObservedReceiptAt: lastObservedReceiptAt, isConnected: isConnected, now: now)
    }

    static func silenceLabel(
        lastObservedReceiptAt: Date,
        isConnected: Bool = true,
        now: Date = Date()
    ) -> String? {
        guard isConnected else { return nil }
        let elapsed = max(0, Int(now.timeIntervalSince(lastObservedReceiptAt)))
        guard elapsed > 30 else { return nil }
        if elapsed < 60 {
            return "No new observed events (\(elapsed)s)"
        }
        let minutes = elapsed / 60
        let remSeconds = elapsed % 60
        if minutes < 60 {
            if remSeconds == 0 {
                return "No new observed events (\(minutes)m)"
            }
            return "No new observed events (\(minutes)m \(remSeconds)s)"
        }
        let hours = minutes / 60
        let remMinutes = minutes % 60
        if remMinutes == 0 {
            return "No new observed events (\(hours)h)"
        }
        return "No new observed events (\(hours)h \(remMinutes)m)"
    }
}

// MARK: - Observation Connection State (P2-03 & UI-004: Distinguishing silence from observation drop)

enum TimelineObservationState: Equatable, Sendable {
    private static let compactTimestampFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.calendar = Calendar(identifier: .gregorian)
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = "HH:mm"
        return formatter
    }()


    case connecting
    case connected
    case reconnecting(attempt: Int, since: Date)
    case disconnected(reason: String?)

    var isConnected: Bool {
        if case .connected = self { return true }
        return false
    }

    var isReconnecting: Bool {
        if case .reconnecting = self { return true }
        return false
    }

    var connectionWarningLabel: String? {
        switch self {
        case .connecting:
            return "Connecting to runtime..."
        case .connected:
            return nil
        case .reconnecting(let attempt, _):
            return attempt > 1
                ? "Observation interrupted — reconnecting (attempt \(attempt))..."
                : "Observation interrupted — reconnecting..."
        case .disconnected(let reason):
            return "Observation disconnected: \(reason ?? "connection closed")"
        }
    }

    var accessibilityObservationHint: String {
        accessibilityObservationHint(lastObservedReceiptAt: nil)
    }

    func accessibilityObservationHint(lastObservedReceiptAt: Date? = nil) -> String {
        let lastObservedSuffix: String
        if let lastObservedReceiptAt {
            lastObservedSuffix = ". Last event observed at \(Self.compactTimestampFormatter.string(from: lastObservedReceiptAt))"
        } else {
            lastObservedSuffix = ""
        }
        switch self {
        case .connecting:
            return "Connecting to runtime..."
        case .connected:
            return "Live timeline connected"
        case .reconnecting:
            return "Timeline live updates paused, reconnecting to control plane\(lastObservedSuffix)"
        case .disconnected(let reason):
            return "Timeline live updates disconnected. \(reason ?? "")\(lastObservedSuffix)"
        }
    }
}

// MARK: - Scroll Follow State (UI-001: Single follow-anchor & inspection protection)

enum TimelineScrollFollowState: Equatable, Sendable {
    case following(laneKey: ExecutionLaneKey? = nil)
    case inspecting(entryID: String)
    case manualPaused(unseenEventCount: Int)

    var isFollowing: Bool {
        if case .following = self { return true }
        return false
    }

    var isInspecting: Bool {
        if case .inspecting = self { return true }
        return false
    }

    var isManualPaused: Bool {
        if case .manualPaused = self { return true }
        return false
    }
}

// MARK: - Inspection and Focus Hold Protection (UI-001 & UI-002)

struct TimelineInspectionHold: Equatable, Sendable {
    var inspectedEntryID: String?
    var focusedEntryID: String?
    var heldEntrySnapshot: RunsWorkbenchPresentationModel.TimelineEntry?

    var heldEntryIDs: Set<String> {
        var set = Set<String>()
        if let inspected = inspectedEntryID { set.insert(inspected) }
        if let focused = focusedEntryID { set.insert(focused) }
        return set
    }

    var isHolding: Bool {
        !heldEntryIDs.isEmpty
    }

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

    mutating func updateForFocused(entryID: String?) {
        focusedEntryID = entryID
    }

    mutating func transferID(from oldID: String, to newID: String) {
        if inspectedEntryID == oldID {
            inspectedEntryID = newID
        }
        if focusedEntryID == oldID {
            focusedEntryID = newID
        }
    }

    mutating func clear() {
        inspectedEntryID = nil
        focusedEntryID = nil
        heldEntrySnapshot = nil
    }
}

// MARK: - Attempt Attribution & Correlator (REL-002)

enum TimelineAttemptAttribution: Hashable, Equatable, Sendable {
    case attemptIndex(stageID: String, agentID: String, attemptIndex: Int, sessionGenerationID: String?)
    case unattributed(reason: String)

    var isUnattributed: Bool {
        if case .unattributed = self { return true }
        return false
    }

    var attemptNumber: Int? {
        switch self {
        case .attemptIndex(_, _, let idx, _): return idx
        default: return nil
        }
    }

    var unattributedReason: String? {
        switch self {
        case .unattributed(let reason): return reason
        default: return nil
        }
    }

    var sessionGenerationID: String? {
        switch self {
        case .attemptIndex(_, _, _, let gen): return gen
        default: return nil
        }
    }
}

final class TimelineAttemptCorrelator: @unchecked Sendable {
    private var openAttemptIndices: [String: Int] = [:]
    private var activeSessions: Set<String> = []
    private var durableStageAttempts: [String: Int] = [:]
    // stage:agent:generation -> [attemptIndex]
    private var attemptGenerations: [String: [Int]] = [:]
    // stage:agent -> Set of all recorded attempt numbers
    private var recordedAttempts: [String: Set<Int>] = [:]
    private var isHistoryIncomplete: Bool = false
    private var attemptsOpenedPostReconnect: [String: Set<Int>] = [:]

    init() {}

    private func key(stageID: String?, agentID: String) -> String {
        "\(stageID ?? "unknown_stage"):\(agentID)"
    }

    private func genKey(stageID: String?, agentID: String, generationID: String?) -> String {
        "\(stageID ?? "unknown_stage"):\(agentID):\(generationID ?? "nil_gen")"
    }

    /// Seeds or updates the correlator with durable execution readback topology.
    func setDurableStageAttempt(stageID: String, attempt: Int) {
        guard attempt > 0 else { return }
        durableStageAttempts[stageID] = attempt
        isHistoryIncomplete = false
    }

    /// Clears unproven in-memory attribution upon reconnect, stream reset, or cold open.
    func invalidateUnprovenAttribution() {
        openAttemptIndices.removeAll()
        activeSessions.removeAll()
        durableStageAttempts.removeAll()
        attemptGenerations.removeAll()
        recordedAttempts.removeAll()
        attemptsOpenedPostReconnect.removeAll()
        isHistoryIncomplete = true
    }

    func reset() {
        openAttemptIndices.removeAll()
        activeSessions.removeAll()
        durableStageAttempts.removeAll()
        attemptGenerations.removeAll()
        recordedAttempts.removeAll()
        attemptsOpenedPostReconnect.removeAll()
        isHistoryIncomplete = false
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
        let k = key(stageID: stageID, agentID: agentID)
        let gk = genKey(stageID: stageID, agentID: agentID, generationID: sessionGenerationID)

        // API-003: Normalize response finalization semantics consistently.
        // On the wire, GraphQL emits surfaceLabel == "final_response" with isTerminal == false.
        let isFinalizing = isTerminal
            || eventKind == "session_completed"
            || eventKind == "session_failed"
            || surfaceLabel == "final_response"

        // 0. Explicit attempt index provided on the event
        if let explicit = explicitAttemptIndex {
            recordedAttempts[k, default: []].insert(explicit)
            attemptGenerations[gk, default: []].append(explicit)
            if isFinalizing {
                if explicit == openAttemptIndices[k] {
                    activeSessions.remove(k)
                }
            }
            return .attemptIndex(
                stageID: sID,
                agentID: agentID,
                attemptIndex: explicit,
                sessionGenerationID: sessionGenerationID
            )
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
                // REL-003: Cold-open before detail returns: do NOT fabricate Attempt 1!
                return .unattributed(reason: "missing_durable_topology")
            }
            openAttemptIndices[k] = nextIndex
            activeSessions.insert(k)
            recordedAttempts[k, default: []].insert(nextIndex)
            attemptGenerations[gk, default: []].append(nextIndex)
            if isHistoryIncomplete {
                attemptsOpenedPostReconnect[k, default: []].insert(nextIndex)
            }
            return .attemptIndex(
                stageID: sID,
                agentID: agentID,
                attemptIndex: nextIndex,
                sessionGenerationID: sessionGenerationID
            )
        }

        // 2. Terminal or response-finalizing event (session_completed, session_failed, isTerminal, final_response)
        if isFinalizing {
            let allAttempts = recordedAttempts[k] ?? []
            let matchingAttempts = sessionGenerationID != nil ? (attemptGenerations[gk] ?? []) : []

            // REL-004: Positive terminal recovery post-reconnect.
            // If history was invalidated by reconnect or stream reset, only attempts explicitly
            // opened post-reconnect with unambiguous matching generation can settle.
            if isHistoryIncomplete {
                let postReconnectAttempts = attemptsOpenedPostReconnect[k] ?? []
                if !matchingAttempts.isEmpty {
                    if matchingAttempts.count == 1,
                       let uniqueAttempt = matchingAttempts.first,
                       postReconnectAttempts.contains(uniqueAttempt) {
                        if uniqueAttempt == openAttemptIndices[k] {
                            activeSessions.remove(k)
                        }
                        return .attemptIndex(
                            stageID: sID,
                            agentID: agentID,
                            attemptIndex: uniqueAttempt,
                            sessionGenerationID: sessionGenerationID
                        )
                    } else {
                        return .unattributed(reason: "unproven_attempt_lineage")
                    }
                }

                // If no sessionGenerationID was supplied, single open attempt opened post-reconnect
                if let openIndex = openAttemptIndices[k],
                   postReconnectAttempts.contains(openIndex),
                   postReconnectAttempts.count == 1,
                   allAttempts == [openIndex] {
                    activeSessions.remove(k)
                    return .attemptIndex(
                        stageID: sID,
                        agentID: agentID,
                        attemptIndex: openIndex,
                        sessionGenerationID: sessionGenerationID
                    )
                }

                return .unattributed(reason: "unproven_attempt_lineage")
            }

            // A. Explicit disambiguation by known session generation
            if !matchingAttempts.isEmpty {
                if matchingAttempts.count == 1, let uniqueAttempt = matchingAttempts.first {
                    if uniqueAttempt == openAttemptIndices[k] {
                        activeSessions.remove(k)
                    }
                    return .attemptIndex(
                        stageID: sID,
                        agentID: agentID,
                        attemptIndex: uniqueAttempt,
                        sessionGenerationID: sessionGenerationID
                    )
                } else {
                    // Ambiguous / reused generation across multiple attempts:
                    // Fail-closed to unproven/unattributed! Never settle a newly opened attempt.
                    return .unattributed(reason: "ambiguous_late_terminal")
                }
            }

            // B. If multiple attempts are known and generation doesn't uniquely match:
            if allAttempts.count > 1 {
                // Cannot prove which attempt this terminal belongs to.
                // Fail-closed to unattributed! Never settle openAttempt or current topology attempt.
                return .unattributed(reason: "ambiguous_late_terminal")
            }

            // C. Single recorded attempt that matches open session:
            if let singleAttempt = allAttempts.first, singleAttempt == openAttemptIndices[k] {
                activeSessions.remove(k)
                return .attemptIndex(
                    stageID: sID,
                    agentID: agentID,
                    attemptIndex: singleAttempt,
                    sessionGenerationID: sessionGenerationID
                )
            }

            // D. If an attempt is actively open and no other attempt was ever recorded:
            if allAttempts.isEmpty, let openIndex = openAttemptIndices[k] {
                activeSessions.remove(k)
                recordedAttempts[k, default: []].insert(openIndex)
                if sessionGenerationID != nil {
                    attemptGenerations[gk, default: []].append(openIndex)
                }
                return .attemptIndex(
                    stageID: sID,
                    agentID: agentID,
                    attemptIndex: openIndex,
                    sessionGenerationID: sessionGenerationID
                )
            }

            // Otherwise, fail-closed to unattributed (REL-001: never attribute an unproven terminal to current topology)
            return .unattributed(reason: "unproven_attempt_lineage")
        }

        // 3. Active open session for this (stage, agent)
        if activeSessions.contains(k), var currentIndex = openAttemptIndices[k] {
            if let durable = effectiveDurableAttempt, durable > currentIndex {
                currentIndex = durable
                openAttemptIndices[k] = durable
                recordedAttempts[k, default: []].insert(durable)
                if sessionGenerationID != nil {
                    attemptGenerations[gk, default: []].append(durable)
                }
            }

            if let sessionGenerationID {
                let matchingAttempts = attemptGenerations[gk] ?? []
                if matchingAttempts.count == 1, let uniqueAttempt = matchingAttempts.first, uniqueAttempt != currentIndex {
                    return .attemptIndex(
                        stageID: sID,
                        agentID: agentID,
                        attemptIndex: uniqueAttempt,
                        sessionGenerationID: sessionGenerationID
                    )
                }
            }
            return .attemptIndex(
                stageID: sID,
                agentID: agentID,
                attemptIndex: currentIndex,
                sessionGenerationID: sessionGenerationID
            )
        }

        // 4. In-flight event when durable stage attempt is known and unambiguous
        if let durable = effectiveDurableAttempt,
           (recordedAttempts[k] ?? []).isEmpty || recordedAttempts[k] == [durable],
           openAttemptIndices[k] == nil || openAttemptIndices[k] == durable {
            openAttemptIndices[k] = durable
            activeSessions.insert(k)
            recordedAttempts[k, default: []].insert(durable)
            if sessionGenerationID != nil {
                attemptGenerations[gk, default: []].append(durable)
            }
            return .attemptIndex(
                stageID: sID,
                agentID: agentID,
                attemptIndex: durable,
                sessionGenerationID: sessionGenerationID
            )
        }

        // 5. Fail-closed: unproven attempt lineage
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
        summary: String? = nil,
        isEscalating: Bool = false,
        isPaused: Bool = false,
        tierKind: String? = nil,
        pauseReason: String? = nil,
        trigger: String? = nil
    ) {
        self.summary = summary
        self.isEscalating = isEscalating
        self.isPaused = isPaused
        self.tierKind = tierKind
        self.pauseReason = pauseReason
        self.trigger = trigger
    }

    static let empty = TimelineExecutionEscalationStatus()
}

// MARK: - Composer / Presenter Normalizer

enum P103TimelineComposer {
    struct LanePartitionKey: Hashable, Sendable {
        let stageExecutionID: String
        let agentExecutionID: String
        let attemptIndex: Int

        init(stageExecutionID: String, agentExecutionID: String, attemptIndex: Int) {
            self.stageExecutionID = stageExecutionID
            self.agentExecutionID = agentExecutionID
            self.attemptIndex = attemptIndex
        }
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
        // Group entries by agentID and stageID
        var entriesByStageAndAgent: [String: [String: [RunsWorkbenchPresentationModel.TimelineEntry]]] = [:]
        for entry in entries {
            let sID = entry.stageID ?? "unknown_stage"
            let aID = entry.agentID ?? "unknown_agent"
            entriesByStageAndAgent[sID, default: [:]][aID, default: []].append(entry)
        }

        // Group active agents by stageID
        var agentsByStage: [String: [RunsWorkbenchPresentationModel.ActiveTimelineAgent]] = [:]
        for agent in activeAgents {
            let sID = agent.stageID ?? "unknown_stage"
            agentsByStage[sID, default: []].append(agent)
        }

        var groups: [TimelineStageLaneGroup] = []

        if !stages.isEmpty {
            for stage in stages.sorted(by: { $0.ordinal < $1.ordinal }) {
                let sID = stage.id
                let stageAgents = agentsByStage[sID] ?? []
                let stageEntries = entriesByStageAndAgent[sID] ?? [:]

                var lanes: [TimelineAgentLane] = []
                var processedAgentIDs: Set<String> = []

                for agent in stageAgents {
                    processedAgentIDs.insert(agent.id)
                    let agentEntries = stageEntries[agent.id] ?? []

                    lanes.append(contentsOf: createLanes(
                        stageID: sID,
                        stageTitle: stage.title,
                        stageStatus: stage.status,
                        stageStatusText: stage.statusText,
                        agent: agent,
                        entries: agentEntries,
                        escalationChains: escalationChains,
                        receiptWatermarks: receiptWatermarks,
                        stageExecutions: stageExecutions
                    ))
                }

                // Fallback for entries with unlisted agents
                for (aID, unlistedEntries) in stageEntries where !processedAgentIDs.contains(aID) {
                    lanes.append(contentsOf: createFallbackLanes(
                        stageID: sID,
                        stageTitle: stage.title,
                        stageStatus: stage.status,
                        stageStatusText: stage.statusText,
                        agentID: aID,
                        entries: unlistedEntries,
                        escalationChains: escalationChains,
                        receiptWatermarks: receiptWatermarks,
                        durableStageAttempt: stage.attemptNumber,
                        stageExecutions: stageExecutions
                    ))
                }

                groups.append(
                    TimelineStageLaneGroup(
                        id: sID,
                        ordinal: stage.ordinal,
                        title: stage.title,
                        status: stage.statusText,
                        isCurrent: stage.isCurrent,
                        agentLanes: lanes
                    )
                )
            }
        } else {
            // Fallback when stage topology is not yet resolved
            for (sID, stageAgents) in agentsByStage {
                var lanes: [TimelineAgentLane] = []
                for agent in stageAgents {
                    let agentEntries = entriesByStageAndAgent[sID]?[agent.id] ?? []
                    lanes.append(contentsOf: createLanes(
                        stageID: sID,
                        stageTitle: agent.stageLabel ?? sID,
                        stageStatus: agent.status,
                        stageStatusText: nil,
                        agent: agent,
                        entries: agentEntries,
                        escalationChains: escalationChains,
                        receiptWatermarks: receiptWatermarks,
                        stageExecutions: stageExecutions
                    ))
                }
                groups.append(
                    TimelineStageLaneGroup(
                        id: sID,
                        ordinal: 0,
                        title: stageAgents.first?.stageLabel ?? sID,
                        status: "Active",
                        isCurrent: true,
                        agentLanes: lanes
                    )
                )
            }
        }

        // REL-003: Retain unlisted or orphan stage entries in explicit unattached groups
        let handledStageIDs = Set(groups.map(\.id))
        let unhandledStageIDs = entriesByStageAndAgent.keys.filter { !handledStageIDs.contains($0) }.sorted()
        for sID in unhandledStageIDs {
            let unlistedEntriesByAgent = entriesByStageAndAgent[sID] ?? [:]
            var lanes: [TimelineAgentLane] = []
            for (aID, unlistedEntries) in unlistedEntriesByAgent.sorted(by: { $0.key < $1.key }) {
                lanes.append(contentsOf: createFallbackLanes(
                    stageID: sID,
                    stageTitle: sID == "unknown_stage" ? "Unattached Activity" : sID,
                    stageStatus: nil,
                    stageStatusText: nil,
                    agentID: aID,
                    entries: unlistedEntries,
                    escalationChains: escalationChains,
                    receiptWatermarks: receiptWatermarks,
                    durableStageAttempt: nil,
                    stageExecutions: stageExecutions
                ))
            }
            if !lanes.isEmpty {
                groups.append(
                    TimelineStageLaneGroup(
                        id: sID,
                        ordinal: (groups.map(\.ordinal).max() ?? 0) + 1,
                        title: sID == "unknown_stage" ? "Unattached Activity" : sID,
                        status: "Unattached",
                        isCurrent: true,
                        agentLanes: lanes
                    )
                )
            }
        }

        let totalLanes = groups.reduce(0) { $0 + $1.agentLanes.count }
        Task { @MainActor in
            P103UICounters.shared.recordLanesRendered(count: totalLanes)
        }

        return groups
    }

    /// Resolves execution-scoped escalation status for a specific execution lane.
    /// Incomplete metadata yields indeterminate attribution (returns .empty).
    /// Initial untriggered attempts produce no escalation summary (API-001).
    /// Two sequential attempts never inherit each other's status (P2-01).
    /// Search is order-independent across chains (API-002).
    static func resolveEscalation(
        laneKey: ExecutionLaneKey,
        agentID: String,
        chains: [EscalationChainStateDTO],
        isExecutionActive: Bool = true
    ) -> TimelineExecutionEscalationStatus {
        guard !chains.isEmpty else { return .empty }

        // Find the chain that explicitly attributes this lane's agentExecutionID
        // Order-independent: selects candidate by matching execution metadata, breaking ties deterministically (REQ-017)
        let candidateChains = chains.filter { chain in
            chain.agentId == agentID &&
            chain.executionMetas?.contains(where: { $0.agentExecutionId == laneKey.agentExecutionID }) == true
        }
        guard let matchingChain = candidateChains.max(by: { lhs, rhs in
            let lhsActive = lhs.statusRaw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "active" ? 1 : 0
            let rhsActive = rhs.statusRaw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "active" ? 1 : 0
            if lhsActive != rhsActive { return lhsActive < rhsActive }
            return lhs.updatedAt < rhs.updatedAt
        }) else {
            return .empty
        }

        // API-001 & REQ-018: Truncated or incomplete metadata cannot prove current execution ownership; fail closed to .empty.
        if matchingChain.executionMetasTruncated == true {
            return .empty
        }

        guard let metas = matchingChain.executionMetas, !metas.isEmpty else {
            return .empty
        }

        // Match strictly by agentExecutionID
        let matchingMetas = metas.filter { $0.agentExecutionId == laneKey.agentExecutionID }
        guard let matchingMeta = matchingMetas.max(by: { $0.tierAttemptIndex < $1.tierAttemptIndex }) else {
            return .empty
        }

        // BLOCK-2 / API-001: An initial untriggered execution (triggerRaw == nil, tierAttemptIndex <= 1)
        // is NOT in escalation, even if the ledger is active.
        let isTriggered = (matchingMeta.triggerRaw != nil) || (matchingMeta.tierAttemptIndex > 1)
        guard isTriggered else {
            return .empty
        }

        let chainStatus = matchingChain.statusRaw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

        // API-001: Terminal / non-active chain statuses (cancelled, exhausted, settled) never advertise active escalation
        if chainStatus == "cancelled" || chainStatus == "exhausted" || chainStatus == "settled" {
            let tierDisplay = matchingMeta.tierKindRaw.replacingOccurrences(of: "_", with: " ")
            return TimelineExecutionEscalationStatus(
                summary: "Escalation \(chainStatus): \(tierDisplay)",
                isEscalating: false,
                isPaused: false,
                tierKind: matchingMeta.tierKindRaw,
                pauseReason: nil,
                trigger: matchingMeta.triggerRaw
            )
        }

        let isChainPaused = chainStatus == "paused" || (matchingChain.pauseReasonRaw != nil)

        // API-001: Resolve current execution from producer-defined tier and per-tier attempt
        // without equating chainAttemptIndex (chain-wide) with tierAttemptIndex (per-tier).
        let metasForCurrentTier = (matchingChain.executionMetas ?? []).filter { $0.tierId == matchingChain.currentTierId }
        let maxTierAttempt = metasForCurrentTier.map(\.tierAttemptIndex).max() ?? 0
        let isThisExecutionCurrentTierAttempt = (matchingChain.currentTierId == matchingMeta.tierId)
            && (matchingMeta.tierAttemptIndex == maxTierAttempt)

        if isChainPaused && isThisExecutionCurrentTierAttempt {
            let reason = matchingChain.pauseReasonRaw ?? "approval"
            return TimelineExecutionEscalationStatus(
                summary: "Paused: \(reason)",
                isEscalating: false,
                isPaused: true,
                tierKind: matchingMeta.tierKindRaw,
                pauseReason: matchingChain.pauseReasonRaw,
                trigger: matchingMeta.triggerRaw
            )
        }

        // Only if chain is actively running AND this execution is at the current tier/attempt AND execution is active (API-002)
        if chainStatus == "active" && isThisExecutionCurrentTierAttempt && isExecutionActive {
            let tierDisplay = matchingMeta.tierKindRaw.replacingOccurrences(of: "_", with: " ")
            return TimelineExecutionEscalationStatus(
                summary: "Escalating: \(tierDisplay)",
                isEscalating: true,
                isPaused: false,
                tierKind: matchingMeta.tierKindRaw,
                pauseReason: nil,
                trigger: matchingMeta.triggerRaw
            )
        }

        // Historical / earlier tier execution on an active chain, or settled/completed execution
        let tierDisplay = matchingMeta.tierKindRaw.replacingOccurrences(of: "_", with: " ")
        return TimelineExecutionEscalationStatus(
            summary: "Escalation history: \(tierDisplay)",
            isEscalating: false,
            isPaused: false,
            tierKind: matchingMeta.tierKindRaw,
            pauseReason: nil,
            trigger: matchingMeta.triggerRaw
        )
    }

    /// Overload for backwards compatibility with single-chain signature.
    static func resolveEscalation(
        laneKey: ExecutionLaneKey,
        agentID: String,
        chain: EscalationChainStateDTO?
    ) -> TimelineExecutionEscalationStatus {
        guard let chain else { return .empty }
        return resolveEscalation(laneKey: laneKey, agentID: agentID, chains: [chain])
    }

    private static func createLanes(
        stageID: String,
        stageTitle: String,
        stageStatus: String? = nil,
        stageStatusText: String? = nil,
        agent: RunsWorkbenchPresentationModel.ActiveTimelineAgent,
        entries: [RunsWorkbenchPresentationModel.TimelineEntry],
        escalationChains: [EscalationChainStateDTO],
        receiptWatermarks: [LanePartitionKey: Date] = [:],
        stageExecutions: [P031StageAgentExecutionReadModel] = []
    ) -> [TimelineAgentLane] {
        var entriesByPartition: [LanePartitionKey: [RunsWorkbenchPresentationModel.TimelineEntry]] = [:]
        var unattributedEntries: [RunsWorkbenchPresentationModel.TimelineEntry] = []

        let isStageSettled: Bool = {
            guard let status = stageStatus?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() else { return false }
            return status == "completed" || status == "failed" || status == "cancelled" || status == "skipped"
        }()
        let isStageFailed: Bool = {
            guard let status = stageStatus?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() else { return false }
            return status == "failed"
        }()

        // ARCH-002: Active descriptor identity
        let activeStageExecID = agent.stageExecutionID ?? stageID
        let activeAttempt = agent.attemptIndex ?? 1

        // ARCH-001 & API-001: Only partition entries that have a valid attemptIndex.
        // Entries carry their own immutable execution identity; historical attempts must NEVER borrow active descriptor execution IDs.
        for entry in entries {
            if let attempt = entry.attemptIndex, attempt > 0 {
                let stageExecID = entry.stageExecutionID ?? stageID
                let agentExecID = entry.agentExecutionID ?? agent.id
                let key = LanePartitionKey(stageExecutionID: stageExecID, agentExecutionID: agentExecID, attemptIndex: attempt)
                entriesByPartition[key, default: []].append(entry)
            } else {
                unattributedEntries.append(entry)
            }
        }

        let activeKey: LanePartitionKey
        let needsActiveLane: Bool
        if let activeAgentExecID = agent.agentExecutionID {
            activeKey = LanePartitionKey(stageExecutionID: activeStageExecID, agentExecutionID: activeAgentExecID, attemptIndex: activeAttempt)
            needsActiveLane = !entriesByPartition.keys.contains(activeKey)
        } else {
            activeKey = LanePartitionKey(stageExecutionID: activeStageExecID, agentExecutionID: agent.id, attemptIndex: activeAttempt)
            needsActiveLane = !entriesByPartition.keys.contains(where: { $0.attemptIndex == activeAttempt })
        }
        if agent.status.lowercased() == "running", !isStageSettled, needsActiveLane {
            entriesByPartition[activeKey] = []
        }

        var resultLanes: [TimelineAgentLane] = []

        if entriesByPartition.isEmpty {
            // No entries yet, single lane based on agent descriptor
            let agentExecutionID = agent.agentExecutionID ?? agent.id
            let stageExecID = agent.stageExecutionID ?? stageID
            let attempt = agent.attemptIndex ?? 1
            let laneKey = ExecutionLaneKey(
                stageExecutionID: stageExecID,
                agentExecutionID: agentExecutionID,
                attemptIndex: attempt,
                sessionGenerationID: agent.sessionID
            )
            let isLaneExecutionActive = agent.status.lowercased() == "running" && !isStageSettled
            let status = resolveEscalation(laneKey: laneKey, agentID: agent.id, chains: escalationChains, isExecutionActive: isLaneExecutionActive)
            let executionStatus = stageExecutions.first(where: { $0.id == agentExecutionID })?.status?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let laneStatus: String
            if let execStatus = executionStatus, !execStatus.isEmpty {
                laneStatus = execStatus
            } else if isStageFailed {
                laneStatus = "failed"
            } else if isStageSettled {
                laneStatus = stageStatus?.lowercased() == "cancelled" ? "cancelled" : "completed"
            } else {
                laneStatus = agent.status
            }
            let turnState: TimelineTurnState = (isStageSettled || executionStatus == "completed" || executionStatus == "failed" || executionStatus == "cancelled")
                ? .settledOutput(isTerminal: true)
                : .liveWorkTurn(isStreaming: false)
            resultLanes.append(
                TimelineAgentLane(
                    key: laneKey,
                    agentID: agent.id,
                    title: agent.title,
                    providerID: agent.providerID,
                    modelID: agent.modelID,
                    stageID: stageID,
                    stageLabel: agent.stageLabel ?? stageTitle,
                    taskLabel: agent.taskLabel,
                    status: laneStatus,
                    attemptIndex: attempt,
                    latestAt: agent.latestAt,
                    lastObservedReceiptAt: agent.clientObservedAt,
                    eventCount: agent.eventCount,
                    turnState: turnState,
                    escalationSummary: status.summary,
                    isEscalating: status.isEscalating,
                    isPaused: status.isPaused,
                    entries: []
                )
            )
        } else {
            let partitionKeys = entriesByPartition.keys.sorted {
                if $0.attemptIndex != $1.attemptIndex {
                    return $0.attemptIndex < $1.attemptIndex
                }
                return $0.agentExecutionID < $1.agentExecutionID
            }
            let maxAttemptIndex = partitionKeys.map(\.attemptIndex).max() ?? 1

            for key in partitionKeys {
                let attemptEntries = entriesByPartition[key] ?? []
                let isLatestAttempt = (key.attemptIndex == maxAttemptIndex)
                let isCurrentActiveAgent = (agent.status.lowercased() == "running" && key == activeKey)
                    || (isLatestAttempt && (agent.agentExecutionID == nil || agent.agentExecutionID == key.agentExecutionID))
                let laneKey = ExecutionLaneKey(
                    stageExecutionID: key.stageExecutionID,
                    agentExecutionID: key.agentExecutionID,
                    attemptIndex: key.attemptIndex,
                    sessionGenerationID: attemptEntries.first?.sessionID ?? (isCurrentActiveAgent ? agent.sessionID : nil)
                )

                let hasStreaming = attemptEntries.contains(where: { $0.isStreaming })
                let isAgentRunning = isCurrentActiveAgent && agent.status.lowercased() == "running" && !isStageSettled
                let hasSessionFailure = attemptEntries.contains(where: {
                    $0.terminalOutcome == "failed" || $0.eventKind == "session_failed" || $0.surfaceLabel == "session_failed"
                }) || (isCurrentActiveAgent && agent.status.lowercased() == "failed")
                let hasSessionCancel = attemptEntries.contains(where: {
                    $0.terminalOutcome == "cancelled" || $0.eventKind == "session_cancelled" || $0.surfaceLabel == "session_cancelled"
                }) || (isCurrentActiveAgent && agent.status.lowercased() == "cancelled")
                let hasSessionComplete = attemptEntries.contains(where: {
                    $0.terminalOutcome == "completed" || $0.eventKind == "session_completed" || $0.surfaceLabel == "session_completed"
                }) || (isCurrentActiveAgent && agent.status.lowercased() == "completed")

                let isLaneExecutionActive = isAgentRunning && !isStageSettled
                let status = resolveEscalation(laneKey: laneKey, agentID: agent.id, chains: escalationChains, isExecutionActive: isLaneExecutionActive)
                let executionStatus = stageExecutions.first(where: { $0.id == key.agentExecutionID })?.status?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

                let turnState: TimelineTurnState
                if !isLatestAttempt {
                    turnState = .supersededAttempt(supersededByAttempt: maxAttemptIndex)
                } else if isStageSettled || executionStatus == "completed" || executionStatus == "failed" || executionStatus == "cancelled" {
                    turnState = .settledOutput(isTerminal: true)
                } else if isAgentRunning {
                    turnState = .liveWorkTurn(isStreaming: hasStreaming)
                } else if hasSessionFailure || hasSessionCancel || hasSessionComplete {
                    turnState = .settledOutput(isTerminal: true)
                } else if hasStreaming {
                    turnState = .liveWorkTurn(isStreaming: true)
                } else {
                    turnState = .settledOutput(isTerminal: false)
                }

                let title: String
                if maxAttemptIndex > 1 || partitionKeys.count > 1 {
                    if partitionKeys.filter({ $0.attemptIndex == key.attemptIndex }).count > 1 {
                        title = isCurrentActiveAgent
                            ? "\(agent.title) (\(key.agentExecutionID), Attempt \(key.attemptIndex))"
                            : "\(agent.title) (\(key.agentExecutionID), Attempt \(key.attemptIndex) — Superseded)"
                    } else {
                        title = isLatestAttempt
                            ? "\(agent.title) (Attempt \(key.attemptIndex))"
                            : "\(agent.title) (Attempt \(key.attemptIndex) — Superseded)"
                    }
                } else {
                    title = agent.title
                }

                let laneStatus: String
                if !isLatestAttempt {
                    laneStatus = "superseded"
                } else if let execStatus = executionStatus, !execStatus.isEmpty {
                    // API-002: Authoritative durable execution status
                    laneStatus = execStatus
                } else if isStageSettled {
                    if hasSessionFailure {
                        laneStatus = "failed"
                    } else if hasSessionCancel || stageStatus?.lowercased() == "cancelled" {
                        laneStatus = "cancelled"
                    } else if hasSessionComplete {
                        laneStatus = "completed"
                    } else if isStageFailed {
                        laneStatus = "failed"
                    } else {
                        laneStatus = "completed"
                    }
                } else if isAgentRunning {
                    laneStatus = "running"
                } else if hasSessionFailure {
                    laneStatus = "failed"
                } else if hasSessionCancel {
                    laneStatus = "cancelled"
                } else if hasSessionComplete {
                    laneStatus = "completed"
                } else {
                    laneStatus = agent.status.isEmpty ? "settled" : agent.status
                }

                // OPS-001: Monotonic receipt watermark prevents FIFO eviction from rewinding quiet duration
                let watermark = receiptWatermarks[key]
                let entryReceiptMax = attemptEntries.compactMap(\.receivedAt).max()
                let candidateReceipt = [watermark, entryReceiptMax].compactMap { $0 }.max()
                let lastReceipt = candidateReceipt ?? (isCurrentActiveAgent ? agent.clientObservedAt : agent.latestAt)

                resultLanes.append(
                    TimelineAgentLane(
                        key: laneKey,
                        agentID: agent.id,
                        title: title,
                        providerID: agent.providerID,
                        modelID: agent.modelID,
                        stageID: stageID,
                        stageLabel: agent.stageLabel ?? stageTitle,
                        taskLabel: agent.taskLabel,
                        status: laneStatus,
                        attemptIndex: key.attemptIndex,
                        latestAt: attemptEntries.map(\.timestamp).max() ?? agent.latestAt,
                        lastObservedReceiptAt: lastReceipt,
                        eventCount: attemptEntries.count,
                        turnState: turnState,
                        escalationSummary: status.summary,
                        isEscalating: status.isEscalating,
                        isPaused: status.isPaused,
                        entries: attemptEntries.sorted(by: { $0.timestamp > $1.timestamp })
                    )
                )
            }
        }

        // REL-003: Unattributed entries remain explicitly unattached and never join Attempt 1
        if !unattributedEntries.isEmpty {
            let unattachedKey = ExecutionLaneKey(
                stageExecutionID: stageID,
                agentExecutionID: "\(agent.id)_unattached",
                attemptIndex: 0,
                sessionGenerationID: nil
            )
            resultLanes.append(
                TimelineAgentLane(
                    key: unattachedKey,
                    agentID: agent.id,
                    title: "\(agent.title) (Unattached Events)",
                    providerID: agent.providerID,
                    modelID: agent.modelID,
                    stageID: stageID,
                    stageLabel: stageTitle,
                    taskLabel: nil,
                    status: "unattached",
                    attemptIndex: 0,
                    latestAt: unattributedEntries.map(\.timestamp).max() ?? Date(),
                    lastObservedReceiptAt: unattributedEntries.map(\.receivedAt).max() ?? Date(),
                    eventCount: unattributedEntries.count,
                    turnState: .unattributed,
                    escalationSummary: nil,
                    isEscalating: false,
                    isPaused: false,
                    entries: unattributedEntries.sorted(by: { $0.timestamp > $1.timestamp })
                )
            )
        }

        return resultLanes
    }

    private static func createFallbackLanes(
        stageID: String,
        stageTitle: String,
        stageStatus: String? = nil,
        stageStatusText: String? = nil,
        agentID: String,
        entries: [RunsWorkbenchPresentationModel.TimelineEntry],
        escalationChains: [EscalationChainStateDTO] = [],
        receiptWatermarks: [LanePartitionKey: Date] = [:],
        durableStageAttempt: Int? = nil,
        stageExecutions: [P031StageAgentExecutionReadModel] = []
    ) -> [TimelineAgentLane] {
        var entriesByPartition: [LanePartitionKey: [RunsWorkbenchPresentationModel.TimelineEntry]] = [:]
        var unattributedEntries: [RunsWorkbenchPresentationModel.TimelineEntry] = []

        // ARCH-001: Only partition entries with a valid attemptIndex.
        for entry in entries {
            if let attempt = entry.attemptIndex, attempt > 0 {
                let stageExec = entry.stageExecutionID ?? stageID
                let agentExec = entry.agentExecutionID ?? agentID
                let key = LanePartitionKey(stageExecutionID: stageExec, agentExecutionID: agentExec, attemptIndex: attempt)
                entriesByPartition[key, default: []].append(entry)
            } else {
                unattributedEntries.append(entry)
            }
        }

        let isStageSettled: Bool = {
            guard let status = stageStatus?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() else { return false }
            return status == "completed" || status == "failed" || status == "cancelled" || status == "skipped"
        }()
        let isStageFailed: Bool = {
            guard let status = stageStatus?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() else { return false }
            return status == "failed"
        }()

        let partitionKeys = entriesByPartition.keys.sorted {
            if $0.attemptIndex != $1.attemptIndex {
                return $0.attemptIndex < $1.attemptIndex
            }
            return $0.agentExecutionID < $1.agentExecutionID
        }
        let entriesMaxAttempt = partitionKeys.map(\.attemptIndex).max() ?? 1
        let maxAttemptIndex = max(entriesMaxAttempt, durableStageAttempt ?? 1)
        var lanes: [TimelineAgentLane] = []

        for key in partitionKeys {
            let attemptEntries = entriesByPartition[key] ?? []
            let isLatest = (key.attemptIndex == maxAttemptIndex)
            let firstEntry = attemptEntries.first
            let laneKey = ExecutionLaneKey(
                stageExecutionID: key.stageExecutionID,
                agentExecutionID: key.agentExecutionID,
                attemptIndex: key.attemptIndex,
                sessionGenerationID: firstEntry?.sessionID
            )
            let hasStreaming = attemptEntries.contains(where: { $0.isStreaming })
            let hasSessionFailure = attemptEntries.contains(where: {
                $0.terminalOutcome == "failed" || $0.eventKind == "session_failed" || $0.surfaceLabel == "session_failed"
            })
            let hasSessionCancel = attemptEntries.contains(where: {
                $0.terminalOutcome == "cancelled" || $0.eventKind == "session_cancelled" || $0.surfaceLabel == "session_cancelled"
            })
            let hasSessionComplete = attemptEntries.contains(where: {
                $0.terminalOutcome == "completed" || $0.eventKind == "session_completed" || $0.surfaceLabel == "session_completed"
            })

            let isLaneExecutionActive = isLatest && !isStageSettled && !hasSessionFailure && !hasSessionCancel && !hasSessionComplete
            let status = resolveEscalation(laneKey: laneKey, agentID: agentID, chains: escalationChains, isExecutionActive: isLaneExecutionActive)
            let executionStatus = stageExecutions.first(where: { $0.id == key.agentExecutionID })?.status?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

            let turnState: TimelineTurnState
            if !isLatest {
                turnState = .supersededAttempt(supersededByAttempt: maxAttemptIndex)
            } else if isStageSettled || executionStatus == "completed" || executionStatus == "failed" || executionStatus == "cancelled" {
                turnState = .settledOutput(isTerminal: true)
            } else if hasSessionFailure || hasSessionCancel || hasSessionComplete {
                turnState = .settledOutput(isTerminal: true)
            } else if hasStreaming {
                turnState = .liveWorkTurn(isStreaming: true)
            } else {
                turnState = .settledOutput(isTerminal: false)
            }

            let baseTitle = agentID.replacingOccurrences(of: "_", with: " ").capitalized
            let title: String
            if maxAttemptIndex > 1 || partitionKeys.count > 1 {
                if partitionKeys.filter({ $0.attemptIndex == key.attemptIndex }).count > 1 {
                    title = isLatest
                        ? "\(baseTitle) (\(key.agentExecutionID), Attempt \(key.attemptIndex))"
                        : "\(baseTitle) (\(key.agentExecutionID), Attempt \(key.attemptIndex) — Superseded)"
                } else {
                    title = isLatest
                        ? "\(baseTitle) (Attempt \(key.attemptIndex))"
                        : "\(baseTitle) (Attempt \(key.attemptIndex) — Superseded)"
                }
            } else {
                title = baseTitle
            }

            let fallbackStatus: String
            if !isLatest {
                fallbackStatus = "superseded"
            } else if let execStatus = executionStatus, !execStatus.isEmpty {
                // API-002: Authoritative durable execution status
                fallbackStatus = execStatus
            } else if isStageSettled {
                if hasSessionFailure {
                    fallbackStatus = "failed"
                } else if hasSessionCancel || stageStatus?.lowercased() == "cancelled" {
                    fallbackStatus = "cancelled"
                } else if hasSessionComplete {
                    fallbackStatus = "completed"
                } else if isStageFailed {
                    fallbackStatus = "failed"
                } else {
                    fallbackStatus = "completed"
                }
            } else if hasSessionFailure {
                fallbackStatus = "failed"
            } else if hasSessionCancel {
                fallbackStatus = "cancelled"
            } else if hasSessionComplete {
                fallbackStatus = "completed"
            } else if hasStreaming {
                fallbackStatus = "streaming"
            } else {
                fallbackStatus = "settled"
            }

            // OPS-001: Monotonic receipt watermark prevents FIFO eviction from rewinding quiet duration
            let watermark = receiptWatermarks[key]
            let entryReceiptMax = attemptEntries.compactMap(\.receivedAt).max()
            let candidateReceipt = [watermark, entryReceiptMax].compactMap { $0 }.max()
            let lastReceipt = candidateReceipt ?? (firstEntry?.receivedAt ?? Date())

            lanes.append(
                TimelineAgentLane(
                    key: laneKey,
                    agentID: agentID,
                    title: title,
                    providerID: firstEntry?.providerID,
                    modelID: nil,
                    stageID: stageID,
                    stageLabel: stageTitle,
                    taskLabel: nil,
                    status: fallbackStatus,
                    attemptIndex: key.attemptIndex,
                    latestAt: attemptEntries.map(\.timestamp).max() ?? Date(),
                    lastObservedReceiptAt: lastReceipt,
                    eventCount: attemptEntries.count,
                    turnState: turnState,
                    escalationSummary: status.summary,
                    isEscalating: status.isEscalating,
                    isPaused: status.isPaused,
                    entries: attemptEntries.sorted(by: { $0.timestamp > $1.timestamp })
                )
            )
        }

        // REL-003: Unattributed entries remain explicitly unattached and never join Attempt 1
        if !unattributedEntries.isEmpty {
            let unattachedKey = ExecutionLaneKey(
                stageExecutionID: stageID,
                agentExecutionID: "\(agentID)_unattached",
                attemptIndex: 0,
                sessionGenerationID: nil
            )
            let baseTitle = agentID.replacingOccurrences(of: "_", with: " ").capitalized
            lanes.append(
                TimelineAgentLane(
                    key: unattachedKey,
                    agentID: agentID,
                    title: "\(baseTitle) (Unattached Events)",
                    providerID: unattributedEntries.first?.providerID,
                    modelID: nil,
                    stageID: stageID,
                    stageLabel: stageTitle,
                    taskLabel: nil,
                    status: "unattached",
                    attemptIndex: 0,
                    latestAt: unattributedEntries.map(\.timestamp).max() ?? Date(),
                    lastObservedReceiptAt: unattributedEntries.map(\.receivedAt).max() ?? Date(),
                    eventCount: unattributedEntries.count,
                    turnState: .unattributed,
                    escalationSummary: nil,
                    isEscalating: false,
                    isPaused: false,
                    entries: unattributedEntries.sorted(by: { $0.timestamp > $1.timestamp })
                )
            )
        }

        return lanes
    }

    // MARK: - Canonical Artifact Matcher (API-003)

    static func matchesArtifact(
        entry: RunsWorkbenchPresentationModel.TimelineEntry,
        artifact: P031ArtifactViewerPresentation
    ) -> Bool {
        guard let entryAttempt = entry.attemptIndex,
              let artAttempt = artifact.attemptNumber,
              entryAttempt > 0,
              entryAttempt == artAttempt else {
            return false
        }
        guard let entryStage = entry.stageID,
              entryStage == artifact.stageID else {
            return false
        }
        guard let entryAgent = entry.agentID,
              let artAgent = artifact.agentID,
              entryAgent == artAgent else {
            return false
        }
        guard let entryStageExec = entry.stageExecutionID,
              let artStageExec = artifact.stageExecutionID,
              entryStageExec == artStageExec else {
            return false
        }
        guard let entryAgentExec = entry.agentExecutionID,
              let artAgentExec = artifact.sourceAgentExecutionID,
              entryAgentExec == artAgentExec else {
            return false
        }
        return true
    }
}
