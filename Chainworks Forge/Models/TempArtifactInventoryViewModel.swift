import Foundation
import Observation
import AppKit

protocol TempArtifactInventoryFetching: Sendable {
    func fetchInventory(runID: String) async -> Result<TempArtifactInventoryResponse, Error>
    func fetchInventoryCapability(runID: String) async -> Result<TempArtifactInventoryResponse, Error>
}

extension TempArtifactInventoryFetching {
    func fetchInventoryCapability(runID: String) async -> Result<TempArtifactInventoryResponse, Error> {
        await fetchInventory(runID: runID)
    }
}

protocol TempArtifactAccessibilityAnnouncing: Sendable {
    @MainActor func announce(_ message: String)
}

extension TempArtifactInventoryViewModel {
    enum ViewState: Equatable {
        case firstLoad, loadingWithoutPrior, loadingOverStale, completeWithRows, completeEmpty
        case partialTimeoutCancelled, error, disabled(reasonCode: String?), busy
    }
}

@MainActor
@Observable
final class TempArtifactInventoryViewModel {
    private(set) var acceptedGenerationID: String?
    private(set) var inFlightGenerationID: String?
    private(set) var selectedRowIdentity: TempArtifactRowIdentity?
    private(set) var staleSnapshot: TempArtifactInventoryResponse?
    private(set) var lastAcceptedPayload: TempArtifactInventoryResponse?
    private(set) var lastTerminalAnnouncementGenerationID: String?
    private(set) var focusedCopyCommandEnabled = false
    private(set) var backendVisibilityMode: String?

    private var refreshTaskHandle: Task<Void, Never>?
    private var visibilityTaskHandle: Task<Void, Never>?
    private var lastRefreshFailed = false
    private var lastRefreshCancelled = false
    private var explicitCancellationGenerationID: String?
    private var sceneCanAnnounce = false

    private let fetcher: any TempArtifactInventoryFetching
    private let announcer: any TempArtifactAccessibilityAnnouncing

    var viewState: ViewState {
        if inFlightGenerationID != nil { return staleSnapshot != nil ? .loadingOverStale : .loadingWithoutPrior }
        if lastRefreshFailed { return .error }
        if lastRefreshCancelled { return .partialTimeoutCancelled }
        guard let response = lastAcceptedPayload else { return .firstLoad }
        switch response.status {
        case "disabled": return .disabled(reasonCode: response.disabledReasonCode)
        case "resource_exhausted": return .busy
        case "partial", "timeout", "cancelled": return .partialTimeoutCancelled
        case "error": return .error
        default: return response.rows.isEmpty ? .completeEmpty : .completeWithRows
        }
    }

    var displayRows: [TempArtifactInventoryResponse.Row] {
        if let live = lastAcceptedPayload, !live.rows.isEmpty { return live.rows }
        return staleSnapshot?.rows ?? []
    }

    var displayPayload: TempArtifactInventoryResponse? {
        if let live = lastAcceptedPayload, !live.rows.isEmpty { return live }
        return staleSnapshot ?? lastAcceptedPayload
    }

    var isDisplayingStaleRows: Bool {
        guard staleSnapshot != nil else { return false }
        return inFlightGenerationID != nil || lastRefreshFailed || lastRefreshCancelled
            || lastAcceptedPayload?.status == "resource_exhausted" || lastAcceptedPayload?.status == "error"
    }

    var selectedRow: TempArtifactInventoryResponse.Row? {
        selectedRowIdentity.flatMap { id in displayRows.first { TempArtifactRowIdentity.from(row: $0) == id } }
    }

    var topLevelErrors: [TempArtifactInventoryResponse.ErrorEntry] {
        lastRefreshCancelled
            ? [.init(code: "cancelled", message: "<redacted>", rootKind: nil)]
            : (lastAcceptedPayload?.errors ?? [])
    }

    var isBackendAuthorizedForVisibleSurface: Bool { backendVisibilityMode == "operator_visible" }

    init(
        fetcher: any TempArtifactInventoryFetching = TempArtifactInventoryGraphQLFetcher(),
        announcer: any TempArtifactAccessibilityAnnouncing = TempArtifactAccessibilityAnnouncer()
    ) {
        self.fetcher = fetcher
        self.announcer = announcer
    }

    func resolveBackendVisibility(runID: String) {
        visibilityTaskHandle?.cancel()
        visibilityTaskHandle = Task { [weak self, fetcher] in
            let result = await fetcher.fetchInventoryCapability(runID: runID)
            guard let self, !Task.isCancelled else { return }
            self.backendVisibilityMode = (try? result.get())?.mode
        }
    }

    func beginRefresh(runID: String) {
        let generationID = UUID().uuidString
        if let current = lastAcceptedPayload { staleSnapshot = current }
        lastRefreshFailed = false
        lastRefreshCancelled = false
        explicitCancellationGenerationID = nil
        inFlightGenerationID = generationID

        refreshTaskHandle?.cancel()
        refreshTaskHandle = Task { [weak self, fetcher] in
            let result = await fetcher.fetchInventory(runID: runID)
            guard let self else { return }
            if Task.isCancelled {
                if self.inFlightGenerationID == generationID, self.explicitCancellationGenerationID == generationID {
                    self.acceptCancellationAcknowledgement(generationID: generationID)
                }
                return
            }
            guard self.inFlightGenerationID == generationID else { return }
            self.acceptResult(generationID: generationID, result: result)
        }
    }

    func cancelRefresh() {
        guard let generationID = inFlightGenerationID else { return }
        explicitCancellationGenerationID = generationID
        refreshTaskHandle?.cancel()
        lastRefreshFailed = false
    }

    func selectRow(_ row: TempArtifactInventoryResponse.Row?) {
        selectedRowIdentity = row.map(TempArtifactRowIdentity.from(row:))
        focusedCopyCommandEnabled = row != nil
    }

    func onSceneClose() {
        sceneCanAnnounce = false
        visibilityTaskHandle?.cancel(); visibilityTaskHandle = nil
        cancelRefresh()
        inFlightGenerationID = nil; explicitCancellationGenerationID = nil
        staleSnapshot = nil; selectedRowIdentity = nil
        focusedCopyCommandEnabled = false; lastRefreshFailed = false; lastRefreshCancelled = false
    }

    func onFocusTransfer() {
        sceneCanAnnounce = false
        focusedCopyCommandEnabled = false
        refreshTaskHandle?.cancel(); refreshTaskHandle = nil
        inFlightGenerationID = nil; explicitCancellationGenerationID = nil
    }

    func setSceneActivity(isVisible: Bool, isFocused: Bool) {
        sceneCanAnnounce = isVisible && isFocused
        if sceneCanAnnounce { updateCopyEnablement() } else { onFocusTransfer() }
    }

    private func acceptResult(generationID: String, result: Result<TempArtifactInventoryResponse, Error>) {
        inFlightGenerationID = nil
        explicitCancellationGenerationID = nil
        lastRefreshCancelled = false
        switch result {
        case .success(let payload):
            backendVisibilityMode = payload.mode
            let preserveStale = payload.rows.isEmpty
                && (payload.status == "resource_exhausted" || payload.status == "error")
                && staleSnapshot != nil
            if !preserveStale { staleSnapshot = nil }
            lastRefreshFailed = false
            lastAcceptedPayload = payload
            acceptedGenerationID = generationID
            updateCopyEnablement()
            if acceptedGenerationID == generationID { announceOnce(generationID: generationID, message: terminalAnnouncementMessage()) }
        case .failure:
            if staleSnapshot == nil { staleSnapshot = lastAcceptedPayload }
            lastRefreshFailed = true
            updateCopyEnablement()
            announceOnce(generationID: generationID, message: "Temporary artifact inventory failed to load.")
        }
    }

    private func acceptCancellationAcknowledgement(generationID: String) {
        inFlightGenerationID = nil; explicitCancellationGenerationID = nil; refreshTaskHandle = nil
        lastRefreshFailed = false; lastRefreshCancelled = true
        acceptedGenerationID = generationID
        updateCopyEnablement()
        announceOnce(generationID: generationID, message: "Temporary artifact inventory was cancelled.")
    }

    private func updateCopyEnablement() {
        focusedCopyCommandEnabled = selectedRowIdentity != nil && selectedRow != nil
    }

    private func announceOnce(generationID: String, message: String) {
        guard sceneCanAnnounce, lastTerminalAnnouncementGenerationID != generationID else { return }
        lastTerminalAnnouncementGenerationID = generationID
        announcer.announce(message)
    }

    private func terminalAnnouncementMessage() -> String {
        guard let response = lastAcceptedPayload else { return "Temporary artifact inventory failed to load." }
        let itemsFound = "\(response.rows.count) item\(response.rows.count == 1 ? "" : "s") found."
        switch response.status {
        case "complete": return "Temporary artifact inventory complete. \(itemsFound)"
        case "disabled": return "Temporary artifact inventory is disabled."
        case "partial": return "Temporary artifact inventory partially completed. \(itemsFound)"
        case "timeout": return "Temporary artifact inventory timed out."
        case "cancelled": return "Temporary artifact inventory was cancelled."
        case "resource_exhausted": return "Temporary artifact inventory is busy. Try again shortly."
        case "error": return "Temporary artifact inventory failed to load."
        default: return "Temporary artifact inventory finished with status \(response.status)."
        }
    }
}

struct TempArtifactInventoryGraphQLFetcher: TempArtifactInventoryFetching {
    private let client: P031GraphQLReadClient<P031URLSessionGraphQLReadTransport>

    init(endpoint: DaemonClientEndpoint = .operatorDefault(), urlSession: URLSession = .shared) {
        client = P031GraphQLReadClient(transport: P031URLSessionGraphQLReadTransport(endpoint: endpoint, urlSession: urlSession))
    }

    func fetchInventory(runID: String) async -> Result<TempArtifactInventoryResponse, Error> { await fetchInventory(runID: runID, limit: 500) }
    func fetchInventoryCapability(runID: String) async -> Result<TempArtifactInventoryResponse, Error> { await fetchInventory(runID: runID, limit: 0) }

    private func fetchInventory(runID: String, limit: Int) async -> Result<TempArtifactInventoryResponse, Error> {
        do {
            let payload = try await client.execute(
                GraphQLPayload.self,
                operationName: "TempArtifactInventoryPreview",
                document: Self.document,
                variables: ["runId": .string(runID), "limit": .int(limit)]
            )
            return .success(payload.inventory)
        } catch {
            return .failure(error)
        }
    }

    private struct GraphQLPayload: Decodable {
        let inventory: TempArtifactInventoryResponse
        enum CodingKeys: String, CodingKey { case inventory = "temp_artifact_inventory" }
    }

    static let document = """
        query TempArtifactInventoryPreview($runId: ID!, $limit: Int!) {
          temp_artifact_inventory: tempArtifactInventory(
            input: {
              runId: $runId
              limit: $limit
              timeoutMs: 5000
              includeDryRun: true
            }
          ) {
            schema_version: schemaVersion
            status
            enabled_state: enabledState
            mode
            disabled_reason_code: disabledReasonCode
            generated_at: generatedAt
            limits_applied: limitsApplied {
              limit
              timeout_ms: timeoutMs
              scan_deadline_at: scanDeadlineAt
              queue_wait_ms: queueWaitMs
            }
            summary {
              artifact_tree_count: artifactTreeCount
              estimated_bytes: estimatedBytes
              active_or_recent_count: activeOrRecentCount
              terminal_candidate_count: terminalCandidateCount
              orphan_candidate_count: orphanCandidateCount
              legacy_unmanaged_count: legacyUnmanagedCount
              scan_error_count: scanErrorCount
              dry_run_candidate_count: dryRunCandidateCount
              truncated
              queue_wait_ms: queueWaitMs
            }
            rows {
              path_display: pathDisplay
              path_hash: pathHash
              path_hash_short: pathHashShort
              correlation_key: correlationKey
              root_kind: rootKind
              artifact_kind: artifactKind
              manifest_state: manifestState
              lifecycle_classification: lifecycleClassification
              dry_run_recommendation: dryRunRecommendation
              estimated_size_bytes: estimatedSizeBytes
              last_touched_at: lastTouchedAt
              active_process_evidence: activeProcessEvidence
              owner
              owner_inference: ownerInference
              status_token: statusToken
              generated_at: generatedAt
              partial_errors: partialErrors
            }
            errors {
              code
              message
              root_kind: rootKind
              phase
            }
            dry_run: dryRun {
              generated_at: generatedAt
              recommendation_counts: recommendationCounts
              mutation_guard: mutationGuard {
                status
                checked_at: checkedAt
              }
            }
            mutation_guard: mutationGuard {
              status
              checked_at: checkedAt
              no_delete: noDelete
              no_prune: noPrune
              no_chmod: noChmod
              no_persist: noPersist
              no_retry: noRetry
            }
          }
        }
        """
}

struct TempArtifactInventoryFetcherDisabledStub: TempArtifactInventoryFetching {
    func fetchInventory(runID: String) async -> Result<TempArtifactInventoryResponse, Error> {
        let json = #"{"schema_version":"temp_artifact_inventory_v1","status":"disabled","enabled_state":"disabled","mode":"disabled","disabled_reason_code":"mode_disabled","generated_at":"2026-01-01T00:00:00Z","limits_applied":{"limit":500,"timeout_ms":5000,"scan_deadline_at":null,"queue_wait_ms":0},"summary":{"artifact_tree_count":0,"estimated_bytes":"0","active_or_recent_count":0,"terminal_candidate_count":0,"orphan_candidate_count":0,"legacy_unmanaged_count":0,"scan_error_count":0,"dry_run_candidate_count":0,"truncated":false,"queue_wait_ms":0},"rows":[],"errors":[],"mutation_guard":{"status":"skipped","checked_at":"2026-01-01T00:00:00Z","no_delete":true,"no_prune":true,"no_chmod":true,"no_persist":true,"no_retry":true}}"#
        return Result { try JSONDecoder().decode(TempArtifactInventoryResponse.self, from: Data(json.utf8)) }
    }
}

struct TempArtifactAccessibilityAnnouncer: TempArtifactAccessibilityAnnouncing {
    @MainActor
    func announce(_ message: String) {
        NSAccessibility.post(
            element: NSApp as AnyObject,
            notification: .announcementRequested,
            userInfo: [NSAccessibility.NotificationUserInfoKey.announcement: message as NSString]
        )
    }
}
