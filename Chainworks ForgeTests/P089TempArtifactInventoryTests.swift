import Foundation
import Testing
@testable import Chainworks_Forge

// MARK: - Fixtures

private func makeInventoryJSON(
    status: String, enabledState: String, mode: String, disabledReasonCode: String? = nil,
    generatedAt: String = "2026-06-28T12:00:00Z", scanDeadlineAt: String? = nil, queueWaitMs: Int = 0,
    artifactTreeCount: Int = 0, estimatedBytes: String = "0", activeOrRecentCount: Int = 0,
    dryRunCandidateCount: Int = 0, rows: String = "[]", errors: String = "[]", dryRun: String? = nil,
    mutationGuardStatus: String = "skipped", mutationGuardCheckedAt: String = "2026-06-28T12:00:00Z"
) -> String {
    let reason = disabledReasonCode.map { "\"\($0)\"" } ?? "null"
    let deadline = scanDeadlineAt.map { "\"\($0)\"" } ?? "null"
    let dryRunField = dryRun.map { ",\"dry_run\": \($0)" } ?? ""
    return """
    {"schema_version":"temp_artifact_inventory_v1","status":"\(status)","enabled_state":"\(enabledState)","mode":"\(mode)","disabled_reason_code":\(reason),"generated_at":"\(generatedAt)","limits_applied":{"limit":500,"timeout_ms":5000,"scan_deadline_at":\(deadline),"queue_wait_ms":\(queueWaitMs)},"summary":{"artifact_tree_count":\(artifactTreeCount),"estimated_bytes":"\(estimatedBytes)","active_or_recent_count":\(activeOrRecentCount),"terminal_candidate_count":0,"orphan_candidate_count":0,"legacy_unmanaged_count":0,"scan_error_count":0,"dry_run_candidate_count":\(dryRunCandidateCount),"truncated":false,"queue_wait_ms":\(queueWaitMs)},"rows":\(rows),"errors":\(errors)\(dryRunField),"mutation_guard":{"status":"\(mutationGuardStatus)","checked_at":"\(mutationGuardCheckedAt)","no_delete":true,"no_prune":true,"no_chmod":true,"no_persist":true,"no_retry":true}}
    """
}

private func makeCompleteRowJSON(rootKind: String, lifecycle: String, recommendation: String) -> String {
    """
    [{"path_display":"<redacted>/runs/abc123","path_hash":"aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899","path_hash_short":"aabbccddeeff","correlation_key":"aabbccddeeff","root_kind":"\(rootKind)","artifact_kind":null,"manifest_state":null,"lifecycle_classification":"\(lifecycle)","dry_run_recommendation":"\(recommendation)","estimated_size_bytes":"2147483648","last_touched_at":"2026-06-28T11:00:00Z","active_process_evidence":null,"owner":null,"owner_inference":null,"status_token":"active","generated_at":"2026-06-28T12:00:00Z","partial_errors":[]}]
    """
}

private let disabledPayloadJSON = makeInventoryJSON(
    status: "disabled", enabledState: "disabled", mode: "disabled", disabledReasonCode: "mode_disabled",
    generatedAt: "2026-01-01T00:00:00Z", mutationGuardStatus: "skipped", mutationGuardCheckedAt: "2026-01-01T00:00:00Z"
)

private let completeRowPayloadJSON = makeInventoryJSON(
    status: "complete", enabledState: "enabled", mode: "operator_visible",
    scanDeadlineAt: "2026-06-28T12:00:05Z", queueWaitMs: 10, artifactTreeCount: 1,
    estimatedBytes: "2147483648", activeOrRecentCount: 1, dryRunCandidateCount: 1,
    rows: makeCompleteRowJSON(rootKind: "run_meta_root", lifecycle: "active_or_recent", recommendation: "would_keep_active"),
    dryRun: #"{"generated_at":"2026-06-28T12:00:00Z","mutation_guard":{"status":"pass","checked_at":"2026-06-28T12:00:00Z","no_delete":true,"no_prune":true,"no_chmod":true,"no_persist":true,"no_retry":true},"recommendation_counts":{"would_keep_active":1}}"#,
    mutationGuardStatus: "pass"
)

private let graphqlCasedCompletePayloadJSON = makeInventoryJSON(
    status: "COMPLETE", enabledState: "ENABLED", mode: "OPERATOR_VISIBLE",
    scanDeadlineAt: "2026-06-28T12:00:05Z", queueWaitMs: 10, artifactTreeCount: 1,
    estimatedBytes: "2147483648", activeOrRecentCount: 1, dryRunCandidateCount: 1,
    rows: makeCompleteRowJSON(rootKind: "RUN_META_ROOT", lifecycle: "ACTIVE_OR_RECENT", recommendation: "WOULD_KEEP_ACTIVE"),
    dryRun: #"{"generated_at":"2026-06-28T12:00:00Z","mutation_guard":{"status":"PASS","checked_at":"2026-06-28T12:00:00Z"},"recommendation_counts":{"would_keep_active":1}}"#,
    mutationGuardStatus: "PASS"
)

private func graphqlCasedTerminalPayloadJSON(status: String, errorCode: String?) -> String {
    let errorsJSON = errorCode.map { #"[{"code":"\#($0)","message":"<redacted>","root_kind":null}]"# } ?? "[]"
    return makeInventoryJSON(
        status: status, enabledState: "ENABLED", mode: "OPERATOR_VISIBLE",
        errors: errorsJSON, mutationGuardStatus: "SKIPPED"
    )
}

// MARK: - Fetcher & announcer stubs

private struct SnapshotFetcher: TempArtifactInventoryFetching {
    let payload: String
    func fetchInventory(runID: String) async -> Result<TempArtifactInventoryResponse, Error> {
        .success(try! decodeJSON(TempArtifactInventoryResponse.self, payload))
    }
}

private struct OperatorVisibleCapabilityDisabledRefreshFetcher: TempArtifactInventoryFetching {
    func fetchInventory(runID: String) async -> Result<TempArtifactInventoryResponse, Error> {
        await SnapshotFetcher(payload: disabledPayloadJSON).fetchInventory(runID: runID)
    }
    func fetchInventoryCapability(runID: String) async -> Result<TempArtifactInventoryResponse, Error> {
        await SnapshotFetcher(payload: completeRowPayloadJSON).fetchInventory(runID: runID)
    }
}

private struct NullAnnouncer: TempArtifactAccessibilityAnnouncing { @MainActor func announce(_ message: String) {} }

@MainActor
private final class SpyAnnouncer: TempArtifactAccessibilityAnnouncing {
    private(set) var messages: [String] = []
    func announce(_ message: String) { messages.append(message) }
}

private enum P089TestFetchError: Error { case failed }

private struct CancellationAcknowledgingFetcher: TempArtifactInventoryFetching {
    func fetchInventory(runID: String) async -> Result<TempArtifactInventoryResponse, Error> {
        do { try await Task.sleep(for: .seconds(30)); return .failure(P089TestFetchError.failed) }
        catch { return .failure(error) }
    }
}

@MainActor
private final class SequencedFetcher: TempArtifactInventoryFetching {
    private var results: [Result<TempArtifactInventoryResponse, Error>]
    init(results: [Result<TempArtifactInventoryResponse, Error>]) { self.results = results }
    func fetchInventory(runID: String) async -> Result<TempArtifactInventoryResponse, Error> {
        results.isEmpty ? .failure(P089TestFetchError.failed) : results.removeFirst()
    }
}

// MARK: - Test suite

@MainActor
@Suite("P089TempArtifactInventory", .serialized, .tags(.fast))
struct P089TempArtifactInventoryTests {
    private func makeInventoryModel(
        _ fetcher: any TempArtifactInventoryFetching,
        announcer: (any TempArtifactAccessibilityAnnouncing)? = nil
    ) -> TempArtifactInventoryViewModel {
        TempArtifactInventoryViewModel(fetcher: fetcher, announcer: announcer ?? NullAnnouncer())
    }

    private func decode(_ json: String) throws -> TempArtifactInventoryResponse {
        try decodeJSON(TempArtifactInventoryResponse.self, json)
    }

    private func yieldTwice() async { await Task.yield(); await Task.yield() }

    // MARK: - Visibility store

    @Test("Visibility store defaults to false when key is absent")
    func visibilityStoreDefaultsToFalse() throws {
        try withTemporaryUserDefaults(prefix: "p089-vis-store-test") { defaults in
            #expect(TempArtifactDiagnosticsVisibilityStore(defaults: defaults).isVisible == false)
        }
    }

    @Test("Visibility store reflects setVisible(true)")
    func visibilityStoreSetTrue() throws {
        try withTemporaryUserDefaults(prefix: "p089-vis-store-test") { defaults in
            let store = TempArtifactDiagnosticsVisibilityStore(defaults: defaults)
            store.setVisible(true)
            #expect(store.isVisible == true)
        }
    }

    @Test("Visibility store reflects setVisible(false) after true")
    func visibilityStoreRoundTrip() throws {
        try withTemporaryUserDefaults(prefix: "p089-vis-store-test") { defaults in
            let store = TempArtifactDiagnosticsVisibilityStore(defaults: defaults)
            store.setVisible(true)
            store.setVisible(false)
            #expect(store.isVisible == false)
        }
    }

    @Test("Visibility store domain is com.chainworks.forge")
    func visibilityStoreDomain() { #expect(TempArtifactDiagnosticsVisibilityStore.domain == "com.chainworks.forge") }

    @Test("Visibility store key is TempArtifactDiagnosticsVisible")
    func visibilityStoreKey() { #expect(TempArtifactDiagnosticsVisibilityStore.visibilityKey == "TempArtifactDiagnosticsVisible") }

    @Test("Backend visibility fails closed until capability mode is known")
    func backendVisibilityFailsClosedBeforeCapabilityReadback() {
        let vm = makeInventoryModel(SnapshotFetcher(payload: completeRowPayloadJSON))
        #expect(vm.backendVisibilityMode == nil)
        #expect(vm.isBackendAuthorizedForVisibleSurface == false)
    }

    @Test("operator_visible capability authorizes the surface without accepting scan rows")
    func operatorVisibleCapabilityAuthorizesSurface() async {
        let vm = makeInventoryModel(SnapshotFetcher(payload: completeRowPayloadJSON))
        vm.resolveBackendVisibility(runID: "run-1")
        await yieldTwice()
        #expect(vm.backendVisibilityMode == "operator_visible")
        #expect(vm.isBackendAuthorizedForVisibleSurface)
        #expect(vm.lastAcceptedPayload == nil)
        #expect(vm.viewState == .firstLoad)
    }

    @Test("disabled capability keeps the surface hidden")
    func disabledCapabilityKeepsSurfaceHidden() async {
        let vm = makeInventoryModel(SnapshotFetcher(payload: disabledPayloadJSON))
        vm.resolveBackendVisibility(runID: "run-1")
        await yieldTwice()
        #expect(vm.backendVisibilityMode == "disabled")
        #expect(vm.isBackendAuthorizedForVisibleSurface == false)
    }

    @Test("Accepted refresh mode revokes stale operator-visible capability")
    func acceptedRefreshModeRevokesStaleCapability() async {
        let vm = makeInventoryModel(OperatorVisibleCapabilityDisabledRefreshFetcher())
        vm.resolveBackendVisibility(runID: "run-1")
        for _ in 0..<20 where vm.backendVisibilityMode == nil { await Task.yield() }
        #expect(vm.backendVisibilityMode == "operator_visible")

        vm.beginRefresh(runID: "run-1")
        for _ in 0..<20 where vm.inFlightGenerationID != nil { await Task.yield() }
        #expect(vm.backendVisibilityMode == "disabled")
        #expect(vm.isBackendAuthorizedForVisibleSurface == false)
    }

    // MARK: - DTO decoding

    @Test("Disabled payload decodes to correct fields")
    func disabledPayloadDecodes() throws {
        let response = try decode(disabledPayloadJSON)
        #expect(response.schemaVersion == "temp_artifact_inventory_v1")
        #expect(response.status == "disabled")
        #expect(response.enabledState == "disabled")
        #expect(response.disabledReasonCode == "mode_disabled")
        #expect(response.rows.isEmpty)
        #expect(response.errors.isEmpty)
        #expect(response.dryRun == nil)
        #expect(response.mutationGuard.status == "skipped")
        #expect(response.mutationGuard.noDelete == true)
        #expect(response.mutationGuard.noPersist == true)
    }

    @Test("Complete payload decodes rows with all required fields")
    func completePayloadDecodesRows() throws {
        let response = try decode(completeRowPayloadJSON)
        #expect(response.status == "complete")
        #expect(response.rows.count == 1)
        let row = response.rows[0]
        #expect(row.pathHash.count == 64)
        #expect(row.pathHashShort.count == 12)
        #expect(row.lifecycleClassification == "active_or_recent")
        #expect(row.estimatedSizeBytes == "2147483648")
        #expect(row.dryRunRecommendation == "would_keep_active")
        #expect(row.partialErrors.isEmpty)
    }

    @Test("GraphQL-cased COMPLETE payload decodes to canonical lowercase enum fields")
    func graphqlCasedCompletePayloadDecodesToCanonicalLowercase() throws {
        let response = try decode(graphqlCasedCompletePayloadJSON)
        #expect(response.status == "complete")
        #expect(response.enabledState == "enabled")
        #expect(response.mutationGuard.status == "pass")
        #expect(response.dryRun?.mutationGuard.status == "pass")
        #expect(response.rows.count == 1)
        let row = response.rows[0]
        #expect(row.rootKind == "run_meta_root")
        #expect(row.lifecycleClassification == "active_or_recent")
        #expect(row.dryRunRecommendation == "would_keep_active")
    }

    @Test(
        "GraphQL-cased terminal statuses resolve to the correct ViewModel viewState, not .error/.completeEmpty fallthrough",
        arguments: [
            ("DISABLED", nil as String?, "disabled"),
            ("RESOURCE_EXHAUSTED", nil, "busy"),
            ("TIMEOUT", "DEADLINE_EXCEEDED", "partialTimeoutCancelled"),
            ("CANCELLED", "CANCELLED", "partialTimeoutCancelled"),
        ]
    )
    func graphqlCasedTerminalStatusesResolveCorrectViewState(status: String, errorCode: String?, expectedState: String) async throws {
        let response = try decode(graphqlCasedTerminalPayloadJSON(status: status, errorCode: errorCode))
        #expect(response.status == status.lowercased())
        if let errorCode { #expect(response.errors.first?.code == errorCode.lowercased()) }

        let vm = makeInventoryModel(SequencedFetcher(results: [.success(response)]))
        vm.beginRefresh(runID: "test-run")
        await yieldTwice()

        switch expectedState {
        case "disabled":
            guard case .disabled = vm.viewState else { Issue.record("expected .disabled, got \(vm.viewState)"); return }
        case "busy": #expect(vm.viewState == .busy)
        case "partialTimeoutCancelled": #expect(vm.viewState == .partialTimeoutCancelled)
        default: Issue.record("unhandled expected state \(expectedState)")
        }
    }

    @Test("Decoded row identity uses path_hash when it is a valid 64-char hex string")
    func rowIdentityUsesPathHashWhenValid() throws {
        let row = try decode(completeRowPayloadJSON).rows[0]
        #expect(row.pathHash.count == 64)
        #expect(row.pathHash != row.correlationKey)
        #expect(TempArtifactRowIdentity.from(row: row).value == row.pathHash)
        #expect(row.id == row.pathHash)
    }

    @Test("Decoded row identity falls back to correlationKey when path_hash is not valid 64-char hex")
    func rowIdentityFallsBackToCorrelationKey() {
        #expect(TempArtifactInventoryResponse.Row.stableIdentity(pathHash: "too-short", correlationKey: "fallback-correlation-key") == "fallback-correlation-key")
    }

    @Test("Summary estimated bytes can hold over-2GB decimal string")
    func summaryBytesOver2GB() throws {
        let response = try decode(completeRowPayloadJSON)
        #expect(response.summary.estimatedBytes == "2147483648")
        #expect(UInt64(response.summary.estimatedBytes) == 2_147_483_648)
    }

    @Test("isValidByteCountString accepts zero and positive decimals, rejects malformed values")
    func byteCountStringValidation() {
        for valid in ["0", "1", "2147483648"] { #expect(isValidByteCountString(valid)) }
        for invalid in ["-1", "01", "", " ", "1.5", "1e10"] { #expect(!isValidByteCountString(invalid)) }
    }

    @Test("Decoding rejects malformed estimated_bytes instead of accepting any string", arguments: ["-1", "01", "", " ", "1.5"])
    func decodingRejectsMalformedSummaryByteCount(malformed: String) throws {
        let json = makeInventoryJSON(
            status: "complete", enabledState: "enabled", mode: "operator_visible",
            estimatedBytes: malformed, mutationGuardStatus: "skipped", mutationGuardCheckedAt: "2026-01-01T00:00:00Z"
        )
        #expect(throws: (any Error).self) { try decode(json) }
    }

    @Test("Mutation guard is present in disabled payload")
    func mutationGuardPresentInDisabledPayload() throws {
        let guardInfo = try decode(disabledPayloadJSON).mutationGuard
        #expect(guardInfo.status == "skipped")
        #expect(guardInfo.checkedAt == "2026-01-01T00:00:00Z")
        #expect(guardInfo.noDelete == true)
        #expect(guardInfo.noPrune == true)
        #expect(guardInfo.noChmod == true)
        #expect(guardInfo.noPersist == true)
        #expect(guardInfo.noRetry == true)
    }

    @Test("DryRun mutation guard is pass in complete payload")
    func dryRunMutationGuardPassInCompletePayload() throws {
        let dryRun = try #require(try decode(completeRowPayloadJSON).dryRun)
        #expect(dryRun.mutationGuard.status == "pass")
        #expect(dryRun.mutationGuard.noDelete == true)
        #expect(dryRun.recommendationCounts?["would_keep_active"] == 1)
    }

    @Test("Production GraphQL fetcher requests the full typed canonical projection")
    func graphqlFetcherRequestsTypedProjection() {
        let document = TempArtifactInventoryGraphQLFetcher.document
        #expect(document.contains("temp_artifact_inventory: tempArtifactInventory"))
        #expect(document.contains("estimated_size_bytes: estimatedSizeBytes"))
        #expect(document.contains("partial_errors: partialErrors"))
        #expect(document.contains("mutation_guard: mutationGuard"))
        #expect(!document.contains("canonicalJson"))
    }

    @Test("Right-click targeting prefers context row without changing keyboard selection")
    func rightClickTargetingPrefersContextRow() {
        let keyboardSelection = "keyboard-row"
        let target = TempArtifactContextMenuTargeting.targetID(contextSelection: ["right-click-row"], keyboardSelection: keyboardSelection)
        #expect(target == "right-click-row")
        #expect(keyboardSelection == "keyboard-row")
    }

    @Test("Context copy falls back to keyboard selection when menu has no row")
    func rightClickTargetingFallsBackToKeyboardSelection() {
        #expect(TempArtifactContextMenuTargeting.targetID(contextSelection: [], keyboardSelection: "keyboard-row") == "keyboard-row")
    }

    // MARK: - View model state

    @MainActor
    @Test("View model initial state is firstLoad")
    func viewModelInitialStateIsFirstLoad() {
        let vm = makeInventoryModel(SnapshotFetcher(payload: disabledPayloadJSON))
        #expect(vm.viewState == .firstLoad)
        #expect(vm.acceptedGenerationID == nil)
        #expect(vm.inFlightGenerationID == nil)
        #expect(vm.selectedRowIdentity == nil)
        #expect(vm.focusedCopyCommandEnabled == false)
        #expect(vm.displayRows.isEmpty)
    }

    @MainActor
    @Test("beginRefresh transitions to loading state")
    func beginRefreshTransitionsToLoading() {
        let vm = makeInventoryModel(SnapshotFetcher(payload: disabledPayloadJSON))
        vm.beginRefresh(runID: "run-1")
        #expect(vm.viewState == .loadingWithoutPrior)
        #expect(vm.inFlightGenerationID != nil)
        vm.cancelRefresh()
    }

    @MainActor
    @Test("cancelRefresh clears inFlightGenerationID after task acknowledgement")
    func cancelRefreshClearsInFlight() async {
        let vm = makeInventoryModel(SnapshotFetcher(payload: disabledPayloadJSON))
        vm.beginRefresh(runID: "run-1")
        vm.cancelRefresh()
        for _ in 0..<20 where vm.inFlightGenerationID != nil { await Task.yield() }
        #expect(vm.inFlightGenerationID == nil)
    }

    @MainActor
    @Test("Explicit cancellation waits for acknowledgement and renders cancelled terminal state")
    func explicitCancellationRendersTerminalState() async {
        let announcer = SpyAnnouncer()
        let vm = makeInventoryModel(CancellationAcknowledgingFetcher(), announcer: announcer)
        vm.setSceneActivity(isVisible: true, isFocused: true)
        vm.beginRefresh(runID: "run-1")
        await Task.yield()

        vm.cancelRefresh()
        for _ in 0..<50 where vm.inFlightGenerationID != nil { await Task.yield() }
        #expect(vm.inFlightGenerationID == nil)
        #expect(vm.viewState == .partialTimeoutCancelled)
        #expect(vm.topLevelErrors.map(\.code) == ["cancelled"])
        #expect(announcer.messages == ["Temporary artifact inventory was cancelled."])
    }

    @MainActor
    @Test("selectRow enables copy command")
    func selectRowEnablesCopyCommand() throws {
        let vm = makeInventoryModel(SnapshotFetcher(payload: completeRowPayloadJSON))
        vm.selectRow(try decode(completeRowPayloadJSON).rows[0])
        #expect(vm.focusedCopyCommandEnabled == true)
        #expect(vm.selectedRowIdentity != nil)
    }

    @MainActor
    @Test("selectRow(nil) disables copy command")
    func deselectRowDisablesCopyCommand() throws {
        let vm = makeInventoryModel(SnapshotFetcher(payload: completeRowPayloadJSON))
        vm.selectRow(try decode(completeRowPayloadJSON).rows[0])
        vm.selectRow(nil)
        #expect(vm.focusedCopyCommandEnabled == false)
        #expect(vm.selectedRowIdentity == nil)
    }

    @MainActor
    @Test("onSceneClose cancels refresh and clears state")
    func onSceneCloseClearsState() {
        let vm = makeInventoryModel(SnapshotFetcher(payload: disabledPayloadJSON))
        vm.beginRefresh(runID: "run-1")
        vm.onSceneClose()
        #expect(vm.inFlightGenerationID == nil)
        #expect(vm.selectedRowIdentity == nil)
        #expect(vm.focusedCopyCommandEnabled == false)
    }

    @MainActor
    @Test("onFocusTransfer disables copy command without clearing selection")
    func onFocusTransferDisablesCopyCommand() throws {
        let vm = makeInventoryModel(SnapshotFetcher(payload: completeRowPayloadJSON))
        vm.selectRow(try decode(completeRowPayloadJSON).rows[0])
        vm.onFocusTransfer()
        #expect(vm.focusedCopyCommandEnabled == false)
        #expect(vm.selectedRowIdentity != nil)
    }

    @Test("Focus transfer clears an in-flight refresh without a cancellation banner")
    func focusTransferClearsInFlightRefresh() async {
        let announcer = SpyAnnouncer()
        let vm = makeInventoryModel(CancellationAcknowledgingFetcher(), announcer: announcer)
        vm.setSceneActivity(isVisible: true, isFocused: true)
        vm.beginRefresh(runID: "run-1")
        #expect(vm.inFlightGenerationID != nil)
        vm.onFocusTransfer()
        #expect(vm.inFlightGenerationID == nil)
        #expect(vm.viewState == .firstLoad)
        await yieldTwice()
        #expect(announcer.messages.isEmpty)
    }

    @MainActor
    @Test("beginRefresh preserves selectedRowIdentity — stale rows stay selectable")
    func beginRefreshPreservesSelectedRowIdentity() throws {
        let vm = makeInventoryModel(SnapshotFetcher(payload: completeRowPayloadJSON))
        vm.selectRow(try decode(completeRowPayloadJSON).rows[0])
        #expect(vm.selectedRowIdentity != nil)
        #expect(vm.focusedCopyCommandEnabled == true)
        vm.beginRefresh(runID: "run-1")
        #expect(vm.selectedRowIdentity != nil)
        #expect(vm.focusedCopyCommandEnabled == true)
        vm.cancelRefresh()
    }

    @MainActor
    @Test("cancelRefresh preserves selectedRowIdentity — stale rows stay selectable")
    func cancelRefreshPreservesSelectedRowIdentity() throws {
        let vm = makeInventoryModel(SnapshotFetcher(payload: completeRowPayloadJSON))
        vm.selectRow(try decode(completeRowPayloadJSON).rows[0])
        vm.beginRefresh(runID: "run-1")
        vm.cancelRefresh()
        #expect(vm.selectedRowIdentity != nil)
    }

    @MainActor
    @Test("Failed refresh preserves prior rows as stale")
    func failedRefreshPreservesPriorRowsAsStale() async throws {
        let response = try decode(completeRowPayloadJSON)
        let vm = makeInventoryModel(SequencedFetcher(results: [.success(response), .failure(P089TestFetchError.failed)]))

        vm.beginRefresh(runID: "run-1")
        await yieldTwice()
        #expect(vm.viewState == .completeWithRows)
        #expect(vm.displayRows.count == 1)

        vm.beginRefresh(runID: "run-1")
        #expect(vm.viewState == .loadingOverStale)
        await yieldTwice()
        #expect(vm.viewState == .error)
        #expect(vm.displayRows.count == 1)
        #expect(vm.displayRows.first?.pathHash == response.rows[0].pathHash)
        #expect(vm.isDisplayingStaleRows == true)
    }

    // MARK: - Pasteboard writer spy & disabled stub

    @MainActor
    @Test("Pasteboard writer spy records write call")
    func pasteboardWriterSpyRecordsCall() throws {
        let spy = TempArtifactRowPasteboardWriterSpy()
        spy.writeRedactedRow(try decode(completeRowPayloadJSON).rows[0], stale: false)
        #expect(spy.writeCalls.count == 1)
        #expect(spy.writeCalls[0].stale == false)
    }

    @MainActor
    @Test("Pasteboard writer spy records stale flag")
    func pasteboardWriterSpyRecordsStaleFlag() throws {
        let spy = TempArtifactRowPasteboardWriterSpy()
        spy.writeRedactedRow(try decode(completeRowPayloadJSON).rows[0], stale: true)
        #expect(spy.writeCalls[0].stale == true)
    }

    @Test("Disabled stub fetcher returns disabled status payload")
    func disabledStubFetcherReturnsDisabledPayload() async throws {
        switch await TempArtifactInventoryFetcherDisabledStub().fetchInventory(runID: "test-run") {
        case .success(let response):
            #expect(response.status == "disabled")
            #expect(response.enabledState == "disabled")
            #expect(response.schemaVersion == "temp_artifact_inventory_v1")
            #expect(response.mutationGuard.status == "skipped")
            #expect(response.mutationGuard.noDelete == true)
        case .failure(let error):
            Issue.record("Expected success, got failure: \(error)")
        }
    }

    // MARK: - Status-specific accessibility announcements

    private func assertAnnouncement(fetcher: any TempArtifactInventoryFetching, active: Bool = true, expected: [String]) async {
        let announcer = SpyAnnouncer()
        let vm = makeInventoryModel(fetcher, announcer: announcer)
        if active { vm.setSceneActivity(isVisible: true, isFocused: true) }
        vm.beginRefresh(runID: "run-1")
        await yieldTwice()
        #expect(announcer.messages == expected)
    }

    @MainActor
    @Test("Complete payload announces item count, not a generic success message")
    func completeAnnouncementIncludesItemCount() async throws {
        await assertAnnouncement(fetcher: SnapshotFetcher(payload: completeRowPayloadJSON), expected: ["Temporary artifact inventory complete. 1 item found."])
    }

    @MainActor
    @Test("Disabled payload announces disabled, not inventory-complete")
    func disabledAnnouncementDoesNotClaimSuccess() async throws {
        await assertAnnouncement(fetcher: SnapshotFetcher(payload: disabledPayloadJSON), expected: ["Temporary artifact inventory is disabled."])
    }

    @MainActor
    @Test("Transport failure announces a terminal failure, not silence")
    func transportFailureAnnouncesFailure() async {
        await assertAnnouncement(fetcher: SequencedFetcher(results: [.failure(P089TestFetchError.failed)]), expected: ["Temporary artifact inventory failed to load."])
    }

    @MainActor
    @Test("Terminal announcement is suppressed when the scene cannot announce")
    func announcementSuppressedWhenSceneCannotAnnounce() async {
        await assertAnnouncement(fetcher: SnapshotFetcher(payload: completeRowPayloadJSON), active: false, expected: [])
    }
}
