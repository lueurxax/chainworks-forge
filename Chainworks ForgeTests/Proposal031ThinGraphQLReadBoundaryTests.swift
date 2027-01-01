import Foundation
import Synchronization
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite("Proposal 031 thin GraphQL read boundary", .tags(.fast))
struct Proposal031ThinGraphQLReadBoundaryTests {
    #if DEBUG
    @Test("The P117 UI proof uses only its own server")
    func testP117FixtureSkipsPackagedDaemon() {
        let session = UUID().uuidString
        for (surface, id, shouldRegister) in [
            ("p117_files_proof", session, false),
            ("p117_files_proof", "", true),
            ("other", session, true)
        ] {
            var registered = false
            let issue = Chainworks_ForgeApp.preparePackagedStartup(environment: [
                "CHAINWORKS_UI_TEST_DIRECT_SURFACE": surface,
                "CHAINWORKS_UI_TEST_SESSION_ID": id
            ]) { registered = true }
            #expect(issue == nil)
            #expect(registered == shouldRegister)
        }
    }
    #endif

    private func escalationChainJSON(id: String, extra: String = "", metas: String = "[]") -> String {
        #"{"id":"\#(id)","runId":"run-001","stageId":"stage-implement","agentId":"agent-coder","policyId":"policy-default","policyHash":"hash123","statusRaw":"active","chainAttemptIndex":2,"createdAt":"2026-09-20T12:00:00Z","updatedAt":"2026-09-20T12:05:00Z"\#(extra.isEmpty ? "" : ",\(extra)"),"executionMetas":\#(metas)}"#
    }

    @Test("Stage read model decodes authoritative attemptNumber from GraphQL JSON")
    func testStageTopologyParsesAuthoritativeAttemptNumber() throws {
        let stage = try decodeJSON(P031StageReadModel.self, #"{"id":"stage-exec-001","runId":"run-001","stageId":"stage-implement","label":"Implement feature","status":"running","iteration":1,"attemptNumber":3,"projectionPresent":true,"projectionLag":false,"freshnessState":"fresh","executions":[]}"#)
        #expect(stage.attemptNumber == 3 && stage.iteration == 1 && stage.stageID == "stage-implement")
    }

    @Test("Stage read model handles null or missing attemptNumber gracefully")
    func testStageTopologyHandlesMissingAttemptNumber() throws {
        let stage = try decodeJSON(P031StageReadModel.self, #"{"id":"stage-exec-002","runId":"run-001","stageId":"stage-review","label":"Review","status":"completed","projectionPresent":true,"projectionLag":false,"freshnessState":"fresh","executions":[]}"#)
        #expect(stage.attemptNumber == nil)
    }

    @Test("Runtime timeline event presentation preserves execution identity and lineage")
    func testRuntimeTimelineEventPreservesExecutionIdentity() {
        let original = P031RuntimeTimelineEventPresentation(id: "event-001", runID: "run-001", stageID: "stage-implement", agentID: "agent-coder", provider: "codex", eventKind: "model_response", title: "Code generated", detail: "Generated code snippet", surfaceLabel: "response_chunk", sessionGenerationID: "gen-1", timestamp: Date(timeIntervalSince1970: 1_700_000_000), agentExecutionID: "exec-coder-1", stageExecutionID: "stage-exec-1")
        #expect(original.agentExecutionID == "exec-coder-1" && original.stageExecutionID == "stage-exec-1")
        let updated = original.withExecutionLineage(stageExecutionID: "stage-exec-2", agentExecutionID: "exec-coder-2")
        #expect(updated.stageExecutionID == "stage-exec-2" && updated.agentExecutionID == "exec-coder-2" && updated.id == original.id)
    }

    @Test("Escalation chain state decodes executionMetas with multi-attempt metadata")
    func testEscalationChainsIncludeExecutionMetas() throws {
        let metas = #"[{"agentExecutionId":"exec-coder-attempt-1","escalationLedgerId":"ledger-001","tierId":"tier-profile-retry","tierKindRaw":"same_backend_retry","tierAttemptIndex":1,"triggerRaw":"rate_limit","digestVersion":"v1","capacityProbeCounter":0,"createdAt":"2026-09-20T12:01:00Z","updatedAt":"2026-09-20T12:02:00Z"},{"agentExecutionId":"exec-coder-attempt-2","escalationLedgerId":"ledger-002","tierId":"tier-fallback","tierKindRaw":"backend_profile","tierAttemptIndex":2,"triggerRaw":"model_unavailable","digestVersion":"v1","capacityProbeCounter":1,"createdAt":"2026-09-20T12:03:00Z","updatedAt":"2026-09-20T12:04:00Z"}]"#
        let chain = try decodeJSON(EscalationChainStateDTO.self, escalationChainJSON(id: "chain-001", metas: metas))
        #expect(chain.id == "chain-001" && chain.executionMetas?.count == 2)
        #expect(chain.executionMetas?[0].agentExecutionId == "exec-coder-attempt-1" && chain.executionMetas?[0].tierAttemptIndex == 1)
        #expect(chain.executionMetas?[1].agentExecutionId == "exec-coder-attempt-2" && chain.executionMetas?[1].tierAttemptIndex == 2)
    }

    @Test("Escalation chain state decodes executionMetasTruncated flag (API-001)")
    func testEscalationChainDecodesExecutionMetasTruncated() throws {
        #expect(try decodeJSON(EscalationChainStateDTO.self, escalationChainJSON(id: "chain-trunc", extra: #""executionMetasTruncated":true"#)).executionMetasTruncated == true)
        #expect(try decodeJSON(EscalationChainStateDTO.self, escalationChainJSON(id: "chain-norm")).executionMetasTruncated == nil)
    }

    @Test("Runtime timeline subscription selects replay gap recovery fields")
    func testRuntimeTimelineSubscriptionSelectsReplayGapFields() {
        let selection = P031GraphQLDocuments.runtimeStatusChanged.split(whereSeparator: \.isNewline).map { String($0).trimmingCharacters(in: .whitespaces) }
        #expect(selection.contains("gapDetected") && selection.contains("requiresFullRefetch"))
    }

    @Test("Read boundary rejects forbidden mutation requests")
    func testReadBoundaryRejectsMutations() {
        #expect(throws: P031GraphQLReadBoundaryError.self) {
            _ = try P031GraphQLReadRequest(operationName: "ModifyRun", document: "mutation ModifyRun($runId: String!) { abortRun(runId: $runId) { success } }")
        }
    }
}

extension Proposal031ThinGraphQLReadBoundaryTests {
    @Test("General run detail works without reading Files, artifacts, or report metadata")
    func testP117RunDetailReadsOnlyGeneralData() async throws {
        let server = P117ReadServer()
        let store = P031GraphQLWorkflowReadStore(readTransport: server, subscriptionTransport: server)

        let detail = try await store.fetchRunDetail(runID: "run-01")

        #expect(detail.artifacts.isEmpty)
        let requests = server.requests
        #expect(requests.map(\.operationName) == ["P031RunDetail"])
        #expect(requests.first?.variables == ["runId": .string("run-01")])
    }

    @Test("Reports load authoritative metadata from the dedicated operation")
    func testP117ReportsUseDedicatedRead() async throws {
        let server = P117ReadServer()
        let store = P031GraphQLWorkflowReadStore(readTransport: server, subscriptionTransport: server)
        let coordinator = P031ThinWorkflowScreenCoordinator(store: store)

        let presentation = await coordinator.loadReportMetadata(
            runID: "run-01", currentFreshness: P031FreshnessSnapshot(state: .refreshing)
        )

        #expect(presentation.rows.map(\.title) == ["Completion record"])
        #expect(presentation.rows.first?.canOpenPayload == false)
        #expect(presentation.rows.first?.copyItems.map(\.value) == ["diagnostic-01"])
        #expect(presentation.freshness.state == .live)
        let requests = server.requests
        #expect(requests.map(\.operationName) == ["P031ReportMetadata"])
        #expect(requests.first?.variables == ["runId": .string("run-01")])
    }
}

@MainActor
private final class P117ReadServer: P031GraphQLReadTransport, P031GraphQLSubscriptionTransport {
    private(set) var requests: [P031GraphQLReadRequest] = []
    var knownStageArtifactCount = 0
    var hasMachineOutput = false
    var machineArtifactID = "machine-01"
    var artifactsPause: P117WirePause?
    var runsHomePause: P117WirePause?
    var visibleRunIDs: [String] = []
    var runDetailPauses: [String: P117WirePause] = [:]
    var humanFilePause: P117WirePause?
    var reportTitle = "Completion record"
    private(set) var reportTitlesReturned: [String] = []

    func send(_ request: P031GraphQLReadRequest) async throws -> Data {
        requests.append(request)
        let query = request.document
        let response: String
        switch request.operationName {
        case "P031RunsHome":
            let pause = runsHomePause
            runsHomePause = nil
            await pause?.hold()
            response = """
            {"data":{"runs":[\(visibleRunIDs.map(Self.runFields).joined(separator: ","))]}}
            """
        case "P031ApprovalInbox":
            response = #"{"data":{"approvalInbox":[]}}"#
        case "P031RunDetail" where !query.contains("artifacts(")
            && !query.contains("humanFiles(") && !query.contains("reportMetadata("):
            let run: String
            if case .string(let runID) = request.variables["runId"], visibleRunIDs.contains(runID) {
                await runDetailPauses.removeValue(forKey: runID)?.hold()
                run = Self.runFields(runID)
            } else {
                run = "null"
            }
            let topology = knownStageArtifactCount == 0 ? "" : """
              {"stageId":"diagnostics","label":"Diagnostics","order":1,"ownerAgentId":"codex","ownerAgentTitle":"Codex",
               "status":"completed","isCurrent":false,"approvalRequired":false,"artifactCount":\(knownStageArtifactCount),
               "communicationCount":0,"occurrences":[],"transitions":[]}
              """
            response = """
            {"data":{"run":\(run),"stages":[],"approvalInbox":[],"runStageTopology":[\(topology)]}}
            """
        case "P031ReportMetadata" where query.contains("reportMetadata(runId: $runId)")
            && !query.contains("artifacts(") && !query.contains("payloadText"):
            reportTitlesReturned.append(reportTitle)
            response = """
            {"data":{"reportMetadata":[{
                "id":"report-01","name":"\(reportTitle)","format":"json","reportKind":null,
                "reportVersion":3,"freshnessState":"live","payloadAvailabilityState":"metadata_only",
                "payloadUnavailableReasonCode":"PAYLOAD_DEFERRED_BY_P031","diagnosticId":"diagnostic-01"
            }]}}
            """
        case "P031Artifacts" where query.contains("artifacts(runId: $runId)") && hasMachineOutput:
            let pause = artifactsPause
            artifactsPause = nil
            await pause?.hold()
            let agentExecutionField = query.contains("sourceAgentExecutionId")
                ? #", "sourceAgentExecutionId":"agent-exec-02""# : ""
            response = """
            {"data":{"artifacts":[{"id":"\(machineArtifactID)","runId":"run-01","stageId":"diagnostics",
             "sourceStageExecutionId":"stage-exec-02","agentId":"codex",
             "name":"Machine output","contractId":"test","format":"json","freshnessState":"live",
             "payloadAvailabilityState":"metadata_only"\(agentExecutionField)}]}}
            """
        case "P031Stages" where query.contains("stages(runId: $runId)") && query.contains("attemptNumber"):
            response = #"""
            {"data":{"stages":[
               {"id":"stage-exec-01","runId":"run-01","stageId":"diagnostics","label":"Diagnostics",
                "status":"completed","iteration":1,"attemptNumber":1,"projectionPresent":true,
                "projectionLag":false,"freshnessState":"live"},
               {"id":"stage-exec-02","runId":"run-01","stageId":"diagnostics","label":"Diagnostics",
                "status":"completed","iteration":1,"attemptNumber":2,"projectionPresent":true,
                "projectionLag":false,"freshnessState":"live"}]}}
            """#
        case "P116HumanFiles" where query.contains("humanFiles(runId: $runId)")
            && !query.contains("contentText") && !query.contains("components") && !query.contains("artifacts("):
            switch request.variables["runId"] {
            case .string("run-01"):
                response = """
                {"data":{"humanFiles":[{\(Self.publishedFields)},
                  {"versionId":"other-02","title":"Result","publishedAt":"2026-12-09T12:00:00Z",
                   "mimeType":"text/plain","sha256":"result-hash","byteLength":6}]}}
                """
            case .string("run-empty"):
                response = #"{"data":{"humanFiles":[]}}"#
            case .string("run-private"):
                response = #"{"errors":[{"message":"not_found"}]}"#
            case .string("run-forbidden"):
                response = Self.denialEnvelope(field: "humanFiles")
            default:
                response = #"{"errors":[{"message":"material_unavailable"}]}"#
            }
        case "P117HumanFile" where query.contains("humanFile(versionId: $versionId)")
            && query.contains("contentText") && query.contains("streamUrl") && !query.contains("artifact("):
            switch request.variables["versionId"] {
            case .string("approval-01"), .string("wrong-version"):
                let pause = humanFilePause
                humanFilePause = nil
                await pause?.hold()
                response = """
                {"data":{"humanFile":{\(Self.publishedFields),"contentText":null,"components":[
                  {"componentId":"0","title":"Narration","mimeType":"audio/mpeg","sha256":"audio-hash",
                   "byteLength":75000,"streamUrl":"/human-files/approval-01/components/0"},
                  {"componentId":"1","title":"Captions","mimeType":"text/vtt","sha256":"captions-hash",
                   "byteLength":512,"streamUrl":"/human-files/approval-01/components/1"}]}}}
                """
            case .string("saved-version-07"):
                response = """
                {"data":{"humanFile":{"versionId":"saved-version-07","title":"Implementation plan",
                  "publishedAt":"2026-12-31T12:00:00Z","approvalId":"approval-saved","mimeType":"text/markdown",
                  "sha256":"plan-hash","byteLength":4,"contentText":"Plan","components":[
                  {"componentId":"0","title":"Plan","mimeType":"text/markdown","sha256":"plan-hash",
                   "byteLength":4,"streamUrl":"/human-files/saved-version-07/components/0"}]}}}
                """
            case .string("old-missing"), .string("known-hidden"), .string("approval-saved"),
                 .string("approval-preparing"), .string("approval-mismatched"):
                response = #"{"data":{"humanFile":null}}"#
            case .string("version-forbidden"):
                response = Self.denialEnvelope(field: "humanFile")
            default:
                response = #"{"errors":[{"message":"material_unavailable"}]}"#
            }
        case "P117ApprovalMaterial" where query.contains("approval(approvalId: $approvalId)"):
            switch request.variables["approvalId"] {
            case .string("approval-saved"), .string("approval-mismatched"):
                response = #"{"data":{"approval":{"humanFileVersionId":"saved-version-07"}}}"#
            case .string("approval-preparing"):
                response = #"{"data":{"approval":{"humanFileVersionId":null}}}"#
            default:
                response = #"{"data":{"approval":null}}"#
            }
        default:
            response = #"{"errors":[{"message":"Unexpected operator read"}]}"#
        }
        return Data(response.utf8)
    }

    private static let publishedFields = """
    "versionId":"approval-01","title":"Presented proposal","publishedAt":"2026-12-10T12:00:00Z",
    "approvalId":"approval-01","mimeType":"application/vnd.chainworks.human-file-manifest+json",
    "sha256":"manifest-hash","byteLength":546
    """

    private static func runFields(_ runID: String) -> String {
        """
        {"id":"\(runID)","status":"running","workflowTitle":"P117","freshnessState":"live"}
        """
    }

    private static func denialEnvelope(field: String) -> String {
        """
        {"data":null,"errors":[{"message":"forbidden","path":["\(field)"],
         "extensions":{"code":"FORBIDDEN","reasonCode":"OBSERVER_SCOPE","callerClass":"observer"}}]}
        """
    }

    nonisolated func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error> {
        AsyncThrowingStream { $0.finish(throwing: CancellationError()) }
    }
}

extension Proposal031ThinGraphQLReadBoundaryTests {
    @Test("The Files list loads metadata, then opens only the selected immutable version")
    func testP117HumanFilesLoadLazily() async throws {
        let server = P117ReadServer()
        let coordinator = makeP117Coordinator(server)
        _ = try await coordinator.store.fetchRunDetail(runID: "run-01")
        #expect(server.requests.map(\.operationName) == ["P031RunDetail"])

        let publications = try await P116HumanReadClient(transport: server).list(runID: "run-01")
        #expect(publications.map(\.versionId) == ["approval-01", "other-02"])
        #expect(publications.first?.approvalId == "approval-01")
        #expect(publications.first?.publishedAt == "2026-12-10T12:00:00Z")
        #expect(server.requests.map(\.operationName) == ["P031RunDetail", "P116HumanFiles"])

        let detail = await coordinator.loadHumanFile(.publication("approval-01"))
        guard case .value(let file) = detail else {
            Issue.record("Expected the selected immutable material")
            return
        }
        #expect(file.metadata.versionID == publications.first?.versionId)
        #expect(file.metadata.sha256 == publications.first?.sha256)
        #expect(file.contentText == nil)
        #expect(file.components.map(\.title) == ["Narration", "Captions"])
        #expect(file.components.map(\.componentID) == ["0", "1"])
        let requests = server.requests
        #expect(requests.map(\.operationName) == ["P031RunDetail", "P116HumanFiles", "P117HumanFile"])
        #expect(requests.last?.variables == ["versionId": .string("approval-01")])
    }

    @Test("New machine outputs only appear in the separately requested diagnostics")
    func testP117MachineOutputsDoNotChangeFilesListing() async throws {
        let server = P117ReadServer()
        let coordinator = makeP117Coordinator(server)
        let files = P116HumanReadClient(transport: server)
        let before = try await files.list(runID: "run-01")
        #expect(before.count == 2)

        server.hasMachineOutput = true
        #expect(try await files.list(runID: "run-01").map(\.versionId) == before.map(\.versionId))
        #expect(server.requests.map(\.operationName) == ["P116HumanFiles", "P116HumanFiles"])
        #expect(server.requests.first == server.requests.last)

        let diagnostics = await coordinator.loadTimelineArtifactRows(runID: "run-01")
        #expect(diagnostics?.map(\.artifactID) == ["machine-01"])
        #expect(server.requests.map(\.operationName) == ["P116HumanFiles", "P116HumanFiles", "P031Artifacts", "P031Stages"])
    }

    @Test("An older approval link opens the same immutable version without listing Files")
    func testP117OldApprovalLinkSharesHumanFileRead() async throws {
        let server = P117ReadServer()
        let coordinator = makeP117Coordinator(server)
        let approvalURL = try #require(URL(string: "chainworks://approvals/approval-01"))
        let reference = try #require(P117HumanFileReference.approvalLink(approvalURL))
        #expect(reference == .approval("approval-01"))
        let inboxURL = try #require(URL(string: "chainworks://approvals/inbox"))
        #expect(P117HumanFileReference.approvalLink(inboxURL) == nil)

        let fromApproval = await coordinator.loadHumanFile(reference)
        guard case .value = fromApproval else {
            Issue.record("Expected version pinned to approval")
            return
        }
        #expect(server.requests.map(\.operationName) == ["P117HumanFile"])
        let fromFiles = await coordinator.loadHumanFile(.publication(reference.versionID))
        #expect(fromApproval == fromFiles)
    }

    @Test("Saved material distinguishes hidden versions from read failures")
    func testP117ExplicitUnavailableAndFailureStates() async {
        let server = P117ReadServer()
        let coordinator = makeP117Coordinator(server)
        #expect(await coordinator.loadHumanFile(.approval("old-missing")) == .unavailable)
        #expect(await coordinator.loadHumanFile(.publication("known-hidden")) == .unavailable)
        #expect(await coordinator.loadHumanFile(.publication("version-failed")) == .failed)
        #expect(await coordinator.loadHumanFile(.publication("wrong-version")) == .failed)
        // Only the approval link asks whether the approval names another version.
        #expect(server.requests.map(\.operationName)
            == ["P117HumanFile", "P117ApprovalMaterial", "P117HumanFile", "P117HumanFile", "P117HumanFile"])
    }

    @Test("A late response for one version cannot replace the version opened after it")
    func testP117StaleFileReadCannotReplaceCurrentVersion() async {
        let slowVersion = P117DelayedFileRead()
        let coordinator = makeP117Coordinator(P117ReadServer())
        let slot = P117SelectedRead<String, P117HumanReadResult<P117HumanFile>>()
        let first = Task {
            await slot.load("slow-version") { _ in await slowVersion.waitForRelease() }
        }
        await slowVersion.waitUntilStarted()
        #expect(slot.result(for: "slow-version") == nil)
        await slot.load("approval-01") { await coordinator.loadHumanFile(.publication($0)) }
        let current = slot.result(for: "approval-01")
        #expect(slot.result(for: "slow-version") == nil)
        await slowVersion.release(.unavailable)
        await first.value
        #expect(current != nil)
        #expect(slot.result(for: "approval-01") == current)
        #expect(slot.result(for: "slow-version") == nil)
    }

    @Test("Component reads require the pinned same-daemon route and operator bearer")
    func testP117ComponentRequestStaysBoundToSelectedVersion() async throws {
        let coordinator = makeP117Coordinator(P117ReadServer())
        let detail = await coordinator.loadHumanFile(.publication("approval-01"))
        guard case .value(let file) = detail else {
            Issue.record("Expected a component manifest")
            return
        }
        let component = try #require(file.components.first)
        let endpoint = DaemonClientEndpoint(
            baseURL: try #require(URL(string: "http://127.0.0.1:4123")), bearerToken: "fixture-token"
        )
        let downloader = P117HumanFileDownloader(endpoint: endpoint)
        let request = try downloader.request(versionID: file.metadata.versionID, component: component)
        #expect(request.url?.absoluteString == "http://127.0.0.1:4123/human-files/approval-01/components/0")
        #expect(request.httpMethod == "GET")
        #expect(request.value(forHTTPHeaderField: "Authorization") == "Bearer fixture-token")
        #expect(throws: P117HumanFileDownloadError.self) {
            _ = try downloader.request(versionID: "unselected-version", component: component)
        }
        let redirected = P117HumanFileComponent(
            componentID: component.componentID, title: component.title, mimeType: component.mimeType,
            sha256: component.sha256, byteLength: component.byteLength, streamURL: "//other.invalid/material"
        )
        #expect(throws: P117HumanFileDownloadError.self) {
            _ = try downloader.request(versionID: file.metadata.versionID, component: redirected)
        }
    }

    @Test("The component integrity check rejects truncated and mismatched downloads")
    func testP117RejectsIncompleteDownload() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: url) }
        let component = P117HumanFileComponent(
            componentID: "0", title: "Sample", mimeType: "text/plain",
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            byteLength: 3, streamURL: "/human-files/version-01/components/0"
        )
        try Data("abc".utf8).write(to: url)
        try P117HumanFileDownloader.verify(url, component: component)
        try Data("ab".utf8).write(to: url)
        #expect(throws: P117HumanFileDownloadError.self) {
            try P117HumanFileDownloader.verify(url, component: component)
        }
        try Data("xyz".utf8).write(to: url)
        #expect(throws: P117HumanFileDownloadError.self) {
            try P117HumanFileDownloader.verify(url, component: component)
        }
    }

    private func makeP117Coordinator(_ server: P117ReadServer) -> P031ThinWorkflowScreenCoordinator<
        P031GraphQLWorkflowReadStore<P117ReadServer, P117ReadServer>
    > {
        P031ThinWorkflowScreenCoordinator(
            store: P031GraphQLWorkflowReadStore(readTransport: server, subscriptionTransport: server)
        )
    }
}

private actor P117DelayedFileRead {
    private var completion: CheckedContinuation<P117HumanReadResult<P117HumanFile>, Never>?
    private var started: CheckedContinuation<Void, Never>?

    func waitForRelease() async -> P117HumanReadResult<P117HumanFile> {
        await withCheckedContinuation { completion in
            self.completion = completion
            started?.resume()
            started = nil
        }
    }

    func waitUntilStarted() async {
        guard completion == nil else { return }
        await withCheckedContinuation { started = $0 }
    }

    func release(_ response: P117HumanReadResult<P117HumanFile>) {
        completion?.resume(returning: response)
        completion = nil
    }
}


extension Proposal031ThinGraphQLReadBoundaryTests {
    @Test("Wire-derived Timeline artifacts match the exact stage and agent attempt")
    func testP117TimelineMatchesWireArtifactLineage() async throws {
        let server = P117ReadServer()
        server.hasMachineOutput = true
        let coordinator = makeP117Coordinator(server)
        let rows = await coordinator.loadTimelineArtifactRows(runID: "run-01")
        let artifact = try #require(rows?.first)

        #expect(artifact.sourceAgentExecutionID == "agent-exec-02")
        #expect(artifact.attemptNumber == 2)
        #expect(P103TimelineComposer.matchesArtifact(entry: timelineEntry(attempt: 2), artifact: artifact))
        #expect(!P103TimelineComposer.matchesArtifact(entry: timelineEntry(attempt: 1), artifact: artifact))
        #expect(!P103TimelineComposer.matchesArtifact(entry: timelineEntry(attempt: 2, agentExecutionID: "other-agent"), artifact: artifact))
        #expect(Set(server.requests.map(\.operationName)) == ["P031Artifacts", "P031Stages"])
    }

    @Test("Explicit refresh reads only the currently opened lazy run section")
    func testP117RefreshReloadsOpenSectionOnly() async {
        let server = P117ReadServer()
        server.visibleRunIDs = ["run-01"]
        let model = P031ThinReadDashboardModel(coordinator: makeP117Coordinator(server))
        await model.refreshAll()
        #expect(model.selectedRunID == "run-01")
        #expect(lazyOperations(server.requests).isEmpty)

        _ = await model.loadReportMetadata("run-01")
        server.reportTitle = "Updated completion record"
        await model.refreshAll()
        #expect(server.reportTitlesReturned == ["Completion record", "Updated completion record"])
        #expect(model.reportMetadataRead?.rows.map(\.title) == ["Updated completion record"])
        let reportReads = ["P031ReportMetadata", "P031ReportMetadata"]
        #expect(lazyOperations(server.requests) == reportReads)

        server.hasMachineOutput = true
        var reads = reportReads
        for section in [P031RunDetailTab.stages, .timeline] {
            model.clearRunSection(unlessOpen: section)
            #expect(model.reportMetadataRead == nil)
            #expect(model.machineArtifactsRead == nil)
            _ = await model.loadMachineArtifacts("run-01", section: section)
            await model.refreshAll()
            #expect(model.machineArtifactsRead?.map(\.artifactID) == ["machine-01"])
            reads += ["P031Artifacts", "P031Stages", "P031Artifacts", "P031Stages"]
            #expect(lazyOperations(server.requests) == reads)
        }

        model.clearRunSection(unlessOpen: .overview)
        await model.refreshAll()
        #expect(lazyOperations(server.requests) == reads)
    }

    @Test("Overview offers diagnostics for an unloaded completed-stage artifact")
    func testP117OverviewOffersKnownUnloadedStageArtifacts() async throws {
        let server = P117ReadServer()
        server.visibleRunIDs = ["run-01"]
        server.knownStageArtifactCount = 1
        let model = P031ThinReadDashboardModel(coordinator: makeP117Coordinator(server))
        await model.refreshAll()
        let workbench = RunsWorkbenchPresentationModel()
        let detail = try #require(model.runDetail)
        workbench.populate(from: detail)
        let stage = try #require(workbench.stageMap?.stages.first)
        #expect(stage.diagnosticArtifactsLabel == "View 1 artifact in Timeline")
        #expect(workbench.artifactsAndReports.isEmpty)
        #expect(lazyOperations(server.requests).isEmpty)
    }

    @Test("A failed Timeline refresh does not report a successful empty index")
    func testP117TimelineIndexOutageAfterSuccess() async {
        let server = P117ReadServer()
        server.visibleRunIDs = ["run-01"]
        server.hasMachineOutput = true
        let model = P031ThinReadDashboardModel(coordinator: makeP117Coordinator(server))
        await model.refreshAll()
        _ = await model.loadMachineArtifacts("run-01", section: .timeline)
        #expect(model.machineArtifactsRead?.count == 1)
        server.hasMachineOutput = false
        await model.refreshAll()
        #expect(model.machineArtifactsRead == nil)
        #expect(model.machineArtifactsUnavailable)
    }

    @Test("Automatic run replacement dismisses old material and fences its pending response")
    func testP117RefreshReplacingRunClearsPriorPresentation() async throws {
        let server = P117ReadServer()
        server.visibleRunIDs = ["run-01"]
        let model = P031ThinReadDashboardModel(coordinator: makeP117Coordinator(server))
        await model.refreshAll()
        try #require(model.runDetail?.runID == "run-01")

        _ = await model.loadReportMetadata("run-01")
        #expect(model.reportMetadataRead != nil)
        let reference = P117HumanFileReference.publication("approval-01")
        model.presentedHumanFile = reference
        let filePause = P117WirePause()
        server.humanFilePause = filePause
        let fileRead = Task { await model.loadHumanFile(reference) }
        await filePause.waitUntilHeld()

        let detailPause = P117WirePause()
        server.visibleRunIDs = ["run-02"]
        server.runDetailPauses["run-02"] = detailPause
        let refresh = Task { await model.refreshAll() }
        await detailPause.waitUntilHeld()
        #expect(model.selectedRunID == "run-02")
        #expect(model.runDetail == nil)
        #expect(model.reportMetadataRead == nil)
        #expect(model.presentedHumanFile == nil)

        filePause.release()
        #expect(await fileRead.value == .unavailable)
        detailPause.release()
        await refresh.value
        #expect(model.runDetail?.runID == "run-02")
    }

    @Test("An empty refresh dismisses prior approval material and rejects its pending result")
    func testP117RefreshRemovingAllRunsClearsPriorPresentation() async throws {
        let server = P117ReadServer()
        server.visibleRunIDs = ["run-01"]
        let model = P031ThinReadDashboardModel(coordinator: makeP117Coordinator(server))
        await model.refreshAll()
        try #require(model.runDetail?.runID == "run-01")

        let reference = P117HumanFileReference.approval("approval-01")
        model.presentedHumanFile = reference
        let filePause = P117WirePause()
        server.humanFilePause = filePause
        let fileRead = Task { await model.loadHumanFile(reference) }
        await filePause.waitUntilHeld()

        server.visibleRunIDs = []
        await model.refreshAll()
        #expect(model.selectedRunID == nil)
        #expect(model.runDetail == nil)
        #expect(model.presentedHumanFile == nil)
        filePause.release()
        #expect(await fileRead.value == .unavailable)
    }

    @Test("An independent approval link survives the first automatic selection and its pending read")
    func testP117FirstRunDoesNotDismissIndependentApprovalLink() async throws {
        let server = P117ReadServer()
        server.visibleRunIDs = ["run-01"]
        let model = P031ThinReadDashboardModel(coordinator: makeP117Coordinator(server))
        let url = try #require(URL(string: "chainworks://approvals/approval-01"))
        let reference = try #require(P117HumanFileReference.approvalLink(url))
        model.openIndependentHumanFile(reference)
        let filePause = P117WirePause()
        server.humanFilePause = filePause
        let fileRead = Task { await model.loadHumanFile(reference) }
        await filePause.waitUntilHeld()

        await model.refreshAll()
        #expect(model.selectedRunID == "run-01")
        #expect(model.presentedHumanFile == reference)
        filePause.release()
        guard case .value(let file) = await fileRead.value else {
            Issue.record("Expected the in-flight independent approval material")
            return
        }
        #expect(file.metadata.versionID == "approval-01")
    }

    @Test("Both human material queries surface the GraphQL boundary denial as unavailable")
    func testP117GraphQLForbiddenIsUnavailable() async throws {
        let coordinator = makeP117Coordinator(P117ReadServer())
        let files = P116HumanReadClient(transport: P117ReadServer())
        for run in ["run-private", "run-forbidden", "run-failed"] {
            await #expect(throws: P031GraphQLReadBoundaryError.self) { _ = try await files.list(runID: run) }
        }
        #expect(try await files.list(runID: "run-empty").isEmpty)
        #expect(await coordinator.loadHumanFile(.publication("version-forbidden")) == .unavailable)
        #expect(await coordinator.loadHumanFile(.publication("version-failed")) == .failed)
    }

    private func timelineEntry(attempt: Int, agentExecutionID: String = "agent-exec-02") -> RunsWorkbenchPresentationModel.TimelineEntry {
        RunsWorkbenchPresentationModel.TimelineEntry(
            id: "timeline-event", kind: .sessionEvent, title: "Settled", detail: "Machine output",
            timestamp: Date(timeIntervalSince1970: 0), displayTime: nil, stageID: "diagnostics",
            surfaceLabel: "session_event", agentID: "codex", sessionID: nil, isCollapsed: false,
            isTerminal: true, attemptIndex: attempt, agentExecutionID: agentExecutionID,
            stageExecutionID: "stage-exec-0\(attempt)"
        )
    }

    private func lazyOperations(_ requests: [P031GraphQLReadRequest]) -> [String] {
        requests.map(\.operationName).filter {
            ["P116HumanFiles", "P117HumanFile", "P031ReportMetadata", "P031Artifacts", "P031Stages"].contains($0)
        }
    }
}

/// A run-status feed that the test drives. Events go to the latest subscription. Every other feed ends at once.
nonisolated private final class P117StatusFeed: P031GraphQLSubscriptionTransport, Sendable {
    private let current = Mutex<AsyncThrowingStream<Data, Error>.Continuation?>(nil)

    func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error> {
        // The model subscribes from the main actor.
        let isSelectedRun = MainActor.assumeIsolated {
            request.operationName == "P031RunStatusChanged" && request.variables["runId"] == .string("run-01")
        }
        let feed = AsyncThrowingStream<Data, Error>.makeStream()
        if isSelectedRun {
            current.withLock { $0 = feed.continuation }
        } else {
            feed.continuation.finish(throwing: CancellationError())
        }
        return feed.stream
    }

    func runChanged() {
        let event = Data(#"{"data":{"runStatusChanged":{"id":"run-01","status":"running","freshnessState":"live"}}}"#.utf8)
        current.withLock { _ = $0?.yield(event) }
    }

    var isSubscribed: Bool { current.withLock { $0 != nil } }

    func finish() { current.withLock { $0?.finish() } }
}

@MainActor
private final class P117WirePause {
    private var arrived: CheckedContinuation<Void, Never>?
    private var released: CheckedContinuation<Void, Never>?

    var isHeld: Bool { released != nil }

    func hold() async {
        await withCheckedContinuation { continuation in
            released = continuation
            arrived?.resume()
            arrived = nil
        }
    }

    func waitUntilHeld() async {
        guard released == nil else { return }
        await withCheckedContinuation { arrived = $0 }
    }

    func release() {
        released?.resume()
        released = nil
    }
}

extension Proposal031ThinGraphQLReadBoundaryTests {
    @Test("An approval link opens material that was saved under its own version")
    func testP117ApprovalLinkOpensSeparatelySavedVersion() async throws {
        let server = P117ReadServer()
        let coordinator = makeP117Coordinator(server)
        let url = try #require(URL(string: "chainworks://approvals/approval-saved"))
        let reference = try #require(P117HumanFileReference.approvalLink(url))
        guard case .value(let file) = await coordinator.loadHumanFile(reference) else {
            Issue.record("Expected the saved material of the approval")
            return
        }
        #expect(file.metadata.versionID == "saved-version-07")
        #expect(file.metadata.approvalID == "approval-saved")
        #expect(server.requests.map(\.operationName) == ["P117HumanFile", "P117ApprovalMaterial", "P117HumanFile"])

        // A part is downloaded from the version on screen, not from the approval's ID.
        let saved = P117SavedVersions()
        let model = P031ThinReadDashboardModel(
            coordinator: coordinator, saveHumanFileComponentAction: { version, _, _ in await saved.add(version) }
        )
        let part = try #require(file.components.first)
        try await model.saveHumanFileComponent(file, part, URL(fileURLWithPath: "/dev/null"))
        #expect(await saved.versions == ["saved-version-07"])
    }

    @Test("An approval link never opens other or unfinished material")
    func testP117ApprovalLinkRefusesOtherMaterial() async {
        let server = P117ReadServer()
        let coordinator = makeP117Coordinator(server)
        #expect(await coordinator.loadHumanFile(.approval("approval-preparing")) == .unavailable)
        #expect(await coordinator.loadHumanFile(.approval("old-missing")) == .unavailable)
        #expect(await coordinator.loadHumanFile(.approval("approval-mismatched")) == .failed)
        let before = server.requests.count
        #expect(await coordinator.loadHumanFile(.publication("known-hidden")) == .unavailable)
        #expect(server.requests.dropFirst(before).map(\.operationName) == ["P117HumanFile"])
    }

    @Test("A live run update refreshes the open artifact section and keeps the old rows until then",
          arguments: [P031RunDetailTab.stages, .timeline])
    func testP117LiveUpdateRefreshesOpenArtifactSection(section: P031RunDetailTab) async throws {
        let (server, feed, model) = try await liveDashboard()
        defer { feed.finish() }
        _ = await model.loadMachineArtifacts("run-01", section: section)
        #expect(model.machineArtifactsRead?.map(\.artifactID) == ["machine-01"])

        // The daemon cannot answer this read. The last rows stay on screen.
        server.hasMachineOutput = false
        feed.runChanged()
        try await waitUntil { self.artifactReads(server) == 2 }

        server.hasMachineOutput = true
        server.machineArtifactID = "machine-02"
        let pause = P117WirePause()
        server.artifactsPause = pause
        feed.runChanged()
        try await waitUntil { pause.isHeld }
        #expect(model.machineArtifactsRead?.map(\.artifactID) == ["machine-01"])
        pause.release()
        try await waitUntil { model.machineArtifactsRead?.map(\.artifactID) == ["machine-02"] }
    }

    @Test("A live run update refreshes open reports and reads no closed section")
    func testP117LiveUpdateRefreshesOnlyTheOpenSection() async throws {
        let (server, feed, model) = try await liveDashboard()
        defer { feed.finish() }
        _ = await model.loadReportMetadata("run-01")
        server.reportTitle = "Updated completion record"
        feed.runChanged()
        try await waitUntil { model.reportMetadataRead?.rows.map(\.title) == ["Updated completion record"] }
        #expect(artifactReads(server) == 0)

        model.clearRunSection()
        let lazy = lazyOperations(server.requests)
        let details = server.requests.filter { $0.operationName == "P031RunDetail" }.count
        feed.runChanged()
        feed.runChanged()
        try await waitUntil { server.requests.filter { $0.operationName == "P031RunDetail" }.count >= details + 2 }
        #expect(lazyOperations(server.requests) == lazy)
    }

    @Test("A manual refresh replaces a live section read that it interrupts")
    func testP117ManualRefreshReplacesInterruptedLiveRead() async throws {
        let (server, feed, model) = try await liveDashboard()
        defer { feed.finish() }
        _ = await model.loadMachineArtifacts("run-01", section: .timeline)

        let core = P117WirePause()
        server.runsHomePause = core
        let refresh = Task { await model.refreshAll() }
        await core.waitUntilHeld()
        let liveRead = P117WirePause()
        server.artifactsPause = liveRead
        feed.runChanged()
        try await waitUntil { liveRead.isHeld }

        server.machineArtifactID = "machine-02"
        core.release()
        await refresh.value
        liveRead.release()
        #expect(model.machineArtifactsRead?.map(\.artifactID) == ["machine-02"])
    }

    private func liveDashboard() async throws -> (P117ReadServer, P117StatusFeed, P031ThinReadDashboardModel) {
        let server = P117ReadServer()
        server.visibleRunIDs = ["run-01"]
        server.hasMachineOutput = true
        let feed = P117StatusFeed()
        let store = P031GraphQLWorkflowReadStore(readTransport: server, subscriptionTransport: feed)
        let model = P031ThinReadDashboardModel(coordinator: P031ThinWorkflowScreenCoordinator(store: store))
        await model.refreshAll()
        // The model subscribes in a task of its own. An event sent before that would be lost.
        try await waitUntil { feed.isSubscribed }
        return (server, feed, model)
    }

    private func artifactReads(_ server: P117ReadServer) -> Int {
        server.requests.filter { $0.operationName == "P031Artifacts" }.count
    }

    private func waitUntil(
        sourceLocation: SourceLocation = #_sourceLocation, _ condition: () -> Bool
    ) async throws {
        let deadline = ContinuousClock.now.advanced(by: .seconds(5))
        while !condition() {
            try #require(ContinuousClock.now < deadline, "The live update did not arrive", sourceLocation: sourceLocation)
            await Task.yield()
        }
    }
}

private actor P117SavedVersions {
    private(set) var versions: [String] = []
    func add(_ version: String) { versions.append(version) }
}
