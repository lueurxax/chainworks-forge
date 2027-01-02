import Darwin
import Foundation
import Network
import XCTest
@testable import Chainworks_Forge

@MainActor
final class Proposal116HumanPresentationTests: XCTestCase {
    private func vectors() throws -> [[String: Any]] {
        let root = ProcessInfo.processInfo.environment["CHAINWORKS_TEST_SOURCE_ROOT"].map { URL(fileURLWithPath: $0) } ?? testRepositoryRootURL()
        let data = try Data(contentsOf: root.appendingPathComponent("examples/fixtures/p116/manifest-vectors.json"))
        return (try JSONSerialization.jsonObject(with: data) as! [String: Any])["vectors"] as! [[String: Any]]
    }
    private func material(_ vector: [String: Any]) throws -> P116VerifiedMaterial {
        let bytes = Data((vector["manifest_utf8"] as! String).utf8)
        let parts = Dictionary(uniqueKeysWithValues: (vector["components"] as! [[String: Any]]).map { ($0["id"] as! String, Data(($0["utf8"] as! String).utf8)) })
        return try P116VerifiedMaterial.verify(manifestBytes: bytes, bundleSHA256: vector["bundle_sha256"] as! String, components: parts)
    }
    private func row(_ context: P116ApprovalContext, actions: [String] = ["approve", "reject"]) -> P031ApprovalInboxRowPresentation {
        let raw = P031ApprovalReadModel(id: context.approvalID, runID: context.runID, stageID: "state_6_implementation_approval", decision: "requested", freshnessState: .live, disabledReasonCode: nil, writePathState: .available, diagnosticID: nil, serverDebugDetail: nil, availableActions: actions, presentationContract: "immutable_v1", requestVersion: context.requestVersion, bundleSHA256: context.bundleSHA256, humanFileVersionID: context.materialVersionID, presentationState: "ready")
        return P031ApprovalInboxPresenter.rowPresentation(for: raw, writePathGuideState: .unavailable)
    }
    private func nextMaterial() throws -> P116VerifiedMaterial {
        let source = try material(vectors()[1])
        var object = try JSONSerialization.jsonObject(with: source.manifestBytes) as! [String: Any]
        object["request_version"] = 2
        let bytes = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
        return try P116VerifiedMaterial.verify(manifestBytes: bytes, bundleSHA256: P116VerifiedMaterial.digest(bytes), components: source.components)
    }
    private func file(_ context: P116ApprovalContext) -> P116HumanFileRow {
        P116HumanFileRow(versionId: context.materialVersionID, title: "Saved approval", publishedAt: "",
                         approvalId: context.approvalID, mimeType: "application/json", sha256: context.bundleSHA256,
                         byteLength: 0, requestVersion: context.requestVersion, bundleSha256: context.bundleSHA256)
    }

    /// A run waits at this gate before its first rollout check.
    func testRunDetailOpensBeforeTheFirstRolloutCheck() throws {
        func detail(_ readback: String) throws -> P031RunDetailReadModel {
            try JSONDecoder().decode(P031RunDetailReadModel.self, from: Data("""
            {"run":{"id":"run","status":"waiting_approval","workflowTitle":"P116","freshnessState":"live",
                    "rolloutContractReadbackJson":\(readback)}}
            """.utf8))
        }
        let early = try detail(#"{"artifactTransport":"versioned_api","inputGeneration":0,"acceptedGeneration":1,"p117MissingProofs":["E1"]}"#)
        XCTAssertEqual(early.run?.id, "run")
        XCTAssertNil(early.run?.rolloutDecisionSummary)
        XCTAssertThrowsError(try detail(#"{"schemaVersion":"rollout_contract_v1"}"#), "A recorded decision must still be complete")
    }

    func testReadableApprovalWithNoActionsOpensTheSameSavedVersionAsFiles() async throws {
        let saved = try material(vectors()[0])
        let context = try XCTUnwrap(saved.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = P116DecisionStore(directory: directory)
        let transport = ScriptedTransport()
        var reads: [String] = []
        var denied = false
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: store, materialLoader: { version in
            reads.append(version)
            guard !denied else { throw CocoaError(.fileReadNoPermission) }
            return saved
        }, graphQLTransport: transport)
        model.observe(runID: context.runID, rows: [row(context, actions: [])], fresh: true)
        await model.openApproval(context)
        XCTAssertEqual(model.viewedApproval?.approvalContext, context)
        XCTAssertEqual(model.displayedText, saved.text)
        XCTAssertEqual(model.viewedApproval?.manifestBytes, saved.manifestBytes)
        await model.openFile(file(context))
        XCTAssertEqual(model.displayedVersionID, context.materialVersionID)
        XCTAssertEqual(model.displayedText, saved.text)
        XCTAssertEqual(reads, [context.materialVersionID, context.materialVersionID])
        for action in ["approve", "reject"] {
            XCTAssertFalse(model.canDecide(context, action: action))
            let sent = await model.decide(context, action: action, rationale: "Reviewed")
            XCTAssertFalse(sent)
        }
        XCTAssertTrue(transport.requests.isEmpty)
        XCTAssertNil(try store.pending(approvalID: context.approvalID))
        model.observe(runID: context.runID, rows: [row(context)], fresh: true)
        XCTAssertFalse(model.canDecide(context, action: "approve"), "A read-only open cannot become a decision witness when actions return")
        model.observe(runID: context.runID, rows: [row(context, actions: [])], fresh: true)

        denied = true
        await model.openApproval(context)
        XCTAssertNotNil(model.materialError)
        XCTAssertFalse(model.verification.canDecide)
        model.observe(runID: context.runID, rows: [row(context, actions: [])], fresh: false)
        await model.openApproval(context)
        XCTAssertEqual(reads.count, 3, "Stale cards cannot start a read")
    }

    func testFailedFilesReopenInvalidatesOnlyTheMatchingWitness() async throws {
        let first = try material(vectors()[0])
        let second = try nextMaterial()
        let current = try XCTUnwrap(first.approvalContext)
        let history = try XCTUnwrap(second.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var currentFailure: Error?
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), materialLoader: { version in
            guard version == current.materialVersionID else { throw P116PresentationError.unavailable }
            if let currentFailure { throw currentFailure }
            return first
        })
        model.observe(runID: current.runID, rows: [row(current)], fresh: true)
        await model.openFile(file(current))
        XCTAssertTrue(model.canDecide(current, action: "approve"))
        await model.openFile(file(history))
        XCTAssertTrue(model.canDecide(current, action: "approve"), "A historical read failure must leave the current witness intact")

        for failure in [
            CocoaError(.fileReadNoSuchFile), CocoaError(.fileReadCorruptFile), CocoaError(.fileReadNoPermission)
        ] {
            currentFailure = failure
            await model.openFile(file(current))
            XCTAssertEqual(model.verification.current, current)
            XCTAssertFalse(model.canDecide(current, action: "approve"), "Failed current reopen must revoke its witness: \(failure.code)")
            currentFailure = nil
            await model.openFile(file(current))
            XCTAssertTrue(model.canDecide(current, action: "approve"))
        }
    }

    func testSupersessionKeepsOpenedVersionReadOnlyUntilExplicitReplacement() async throws {
        let first = try material(vectors()[0])
        let second = try nextMaterial()
        let a = try XCTUnwrap(first.approvalContext)
        let b = try XCTUnwrap(second.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), materialLoader: {
            $0 == a.materialVersionID ? first : second
        })
        model.observe(runID: a.runID, rows: [row(a)], fresh: true)
        await model.openApproval(a)
        XCTAssertTrue(model.canDecide(a, action: "approve"))
        model.observe(runID: b.runID, rows: [row(b)], fresh: true)
        XCTAssertEqual(model.displayedVersionID, a.materialVersionID)
        XCTAssertEqual(model.displayedText, first.text)
        XCTAssertEqual(model.viewedApproval?.approvalContext, a)
        XCTAssertEqual(model.viewedApproval?.text, first.text)
        XCTAssertEqual(model.verification.current, b)
        XCTAssertFalse(model.canDecide(b, action: "approve"))

        await model.openApproval(b)
        XCTAssertEqual(model.displayedVersionID, b.materialVersionID)
        XCTAssertEqual(model.displayedText, second.text)
        XCTAssertTrue(model.canDecide(b, action: "approve"))
        model.observe(runID: "different-run", rows: [], fresh: true)
        XCTAssertNil(model.displayedText)
        XCTAssertNil(model.displayedVersionID)
        XCTAssertNil(model.viewedApproval)
        XCTAssertNil(model.verification.current)
    }

    func testLateSuccessfulReopenCannotOverwriteExplicitlyOpenedReplacement() async throws {
        let first = try material(vectors()[0])
        let second = try nextMaterial()
        let a = try XCTUnwrap(first.approvalContext)
        let b = try XCTUnwrap(second.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let latch = P116LoadLatch<P116VerifiedMaterial>()
        var reopen = false
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), materialLoader: { version in
            if version == b.materialVersionID { return second }
            if reopen { return try await latch.load() }
            return first
        })
        model.observe(runID: a.runID, rows: [row(a)], fresh: true)
        await model.openApproval(a)
        reopen = true
        let old = Task { await model.openFile(file(a)) }
        await latch.waitUntilStarted()
        model.observe(runID: b.runID, rows: [row(b)], fresh: true)
        await model.openApproval(b)
        latch.finish(first)
        await old.value
        XCTAssertEqual(model.viewedApproval?.approvalContext, b)
        XCTAssertEqual(model.displayedVersionID, b.materialVersionID)
        XCTAssertTrue(model.canDecide(b, action: "approve"))
    }

    func testAWithdrawnFileNeverLeavesAnotherFilesTextOnScreen() async throws {
        let transport = ScriptedTransport()
        let endpoint = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:4000")!, bearerToken: "fixture")
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let model = P116HumanMaterialsModel(endpoint: endpoint, decisions: P116DecisionStore(directory: directory), graphQLTransport: transport)
        model.observe(runID: "run", rows: [], fresh: true)
        transport.responses["P116ApprovalHistory"] = #"{"data":{"approvalHistory":[]}}"#
        transport.responses["P116HumanFiles"] = """
        {"data":{"humanFiles":[
        {"versionId":"kept","title":"Kept","publishedAt":"2026-12-10T12:00:00Z","mimeType":"text/plain","sha256":"aa","byteLength":4},
        {"versionId":"withdrawn","title":"Withdrawn","publishedAt":"2026-12-09T12:00:00Z","mimeType":"text/plain","sha256":"bb","byteLength":4}]}}
        """
        await model.loadList(runID: "run")
        XCTAssertEqual(model.files.map(\.versionId), ["kept", "withdrawn"])
        transport.responses["P116HumanFile"] = #"{"data":{"humanFile":{"versionId":"kept","contentText":"Kept text","components":[]}}}"#
        await model.openFile(model.files[0], runID: "run")
        XCTAssertEqual(model.displayedText, "Kept text")

        transport.responses["P116HumanFile"] = #"{"data":{"humanFile":null}}"#
        await model.openFile(model.files[1], runID: "run")
        XCTAssertNotNil(model.materialError)
        XCTAssertNil(model.displayedText, "The text of another file must not stand under this file's error")
        XCTAssertNil(model.displayedVersionID)
    }

    func testChangingRunDiscardsALateMaterialLoadFromThePreviousRun() async throws {
        let first = try material(vectors()[0])
        let a = try XCTUnwrap(first.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let latch = P116LoadLatch<P116VerifiedMaterial>()
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), materialLoader: { _ in
            try await latch.load()
        })
        model.observe(runID: a.runID, rows: [row(a)], fresh: true)
        let old = Task { await model.openFile(file(a)) }
        await latch.waitUntilStarted()
        model.observe(runID: "different-run", rows: [], fresh: true)
        latch.finish(first)
        await old.value
        XCTAssertNil(model.displayedText)
        XCTAssertNil(model.viewedApproval)
        XCTAssertNil(model.materialError)
    }

    func testListAndHistoryRecoverIndependentlyAndDoNotClearMaterialFailure() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let transport = ScriptedTransport()
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory),
            materialLoader: { _ in throw P116PresentationError.unavailable }, graphQLTransport: transport)
        model.observe(runID: context.runID, rows: [row(context)], fresh: true)
        transport.responses["P116HumanFiles"] = #"{"errors":[{"message":"Files unavailable"}]}"#
        transport.responses["P116ApprovalHistory"] = #"{"data":{"approvalHistory":[]}}"#
        await model.loadList(runID: context.runID)
        guard case .failed = model.fileListStatus else { return XCTFail("Failed discovery must not appear loaded and empty") }
        XCTAssertEqual(model.historyStatus, .loaded, "Files failure must not prevent a successful history read")
        XCTAssertTrue(model.files.isEmpty)
        await model.openApproval(context)
        let materialError = try XCTUnwrap(model.materialError)

        transport.responses["P116HumanFiles"] = #"{"data":{"humanFiles":[]}}"#
        transport.responses["P116ApprovalHistory"] = #"{"errors":[{"message":"History unavailable"}]}"#
        await model.loadList(runID: context.runID)
        XCTAssertEqual(model.fileListStatus, .loaded, "Successful empty discovery must clear its failure")
        XCTAssertTrue(model.files.isEmpty)
        guard case .failed = model.historyStatus else { return XCTFail("A history error must remain visible independently") }

        let readsBeforeRetry = transport.requests.count
        transport.responses["P116HumanFiles"] = #"{"errors":[{"message":"Files offline"}]}"#
        transport.responses["P116ApprovalHistory"] = #"{"data":{"approvalHistory":[]}}"#
        await model.loadHistory(runID: context.runID)
        XCTAssertEqual(transport.requests.dropFirst(readsBeforeRetry).map(\.operationName), ["P116ApprovalHistory"])
        XCTAssertEqual(model.fileListStatus, .loaded, "History retry must preserve existing Files state")
        XCTAssertEqual(model.historyStatus, .loaded)
        XCTAssertTrue(model.decisionHistory.isEmpty)
        XCTAssertEqual(model.materialError, materialError)
    }

    func testHistoryCanRecoverWhileFilesRequestIsStillInFlight() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let transport = ScriptedTransport()
        let files = P116LoadLatch<Data>()
        transport.files = files
        transport.responses["P116ApprovalHistory"] = #"{"errors":[{"message":"history unavailable"}]}"#
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), graphQLTransport: transport)
        model.observe(runID: "run", rows: [], fresh: true)
        let discovery = Task { await model.loadList(runID: "run") }
        await files.waitUntilStarted()
        transport.responses["P116ApprovalHistory"] = #"{"data":{"approvalHistory":[]}}"#
        await model.loadHistory(runID: "run")
        XCTAssertEqual(model.historyStatus, .loaded)
        XCTAssertEqual(model.fileListStatus, .loading)
        XCTAssertEqual(transport.requests.filter { $0.operationName == "P116HumanFiles" }.count, 1)
        files.fail()
        await discovery.value
        XCTAssertEqual(model.historyStatus, .loaded)
        guard case .failed = model.fileListStatus else { return XCTFail("Files failure should remain visible") }
    }

    func testFreshConfigurationSelectsStockImplementationGate() {
        XCTAssertEqual(AppConfiguration.seededDefault().workflowSourceURL.lastPathComponent, "full-mvp-live.yaml")
    }

    func testInstalledStockWinsOverAnOlderCheckoutButNotOverAnExplicitChoice() throws {
        let bundleStock = try XCTUnwrap(Bundle.main.url(forResource: "full-mvp-live", withExtension: "yaml"))
        XCTAssertTrue(try String(contentsOf: bundleStock, encoding: .utf8).contains("presentation_contract: immutable_v1"))
        XCTAssertEqual(AppConfiguration.seededDefault().workflowSourceURL, bundleStock)
        let explicit = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".yaml")
        try Data("# older checkout".utf8).write(to: explicit)
        defer { try? FileManager.default.removeItem(at: explicit) }
        for (configured, expected) in [(nil as URL?, bundleStock), (explicit, explicit)] {
            XCTAssertEqual(AppConfiguration.preferredExampleURL(
                configuredURL: configured, repoRelativePath: "examples/workflows/full-mvp-live.yaml", bundledURL: bundleStock), expected)
        }
    }

    func testCurrentSummaryLoadsOnDemandAndRecoversWithoutPublishingOrReadingFiles() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let transport = ScriptedTransport()
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), graphQLTransport: transport)
        model.observe(runID: "one", rows: [], fresh: true)
        XCTAssertTrue(transport.requests.isEmpty)
        transport.responses["P116RunDiagnostic"] = #"{"errors":[{"message":"internal-machine-body"}]}"#
        await model.loadDiagnostic(runID: "one")
        XCTAssertEqual(model.diagnosticStatus, .failed("The current diagnostic summary could not be loaded."))
        transport.responses["P116RunDiagnostic"] = #"{"data":{"runDiagnosticSummary":{"formedAt":"2026-12-11T12:00:00Z","status":"failed","pendingApprovals":0,"failedStages":1}}}"#
        await model.loadDiagnostic(runID: "one")
        XCTAssertEqual(model.diagnostic?.formedAt, "2026-12-11T12:00:00Z")
        XCTAssertEqual(model.diagnostic?.failedStages, 1)
        XCTAssertEqual(model.diagnosticStatus, .loaded)
        XCTAssertEqual(transport.requests.map(\.operationName), ["P116RunDiagnostic", "P116RunDiagnostic"])
        XCTAssertTrue(model.files.isEmpty)
        model.observe(runID: "two", rows: [], fresh: true)
        XCTAssertNil(model.diagnostic)
        XCTAssertEqual(model.diagnosticStatus, .idle)
    }

    func testSavedRetryUsesExactCommandAfterThePendingRowDisappears() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = P116DecisionStore(directory: directory)
        let endpoint = DaemonClientEndpoint(baseURL: try XCTUnwrap(URL(string: "http://127.0.0.1:4000")), bearerToken: "fixture")
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let intent = try store.prepare(context: context, decision: "reject", rationale: "Original version reason",
                                       endpoint: endpoint.baseURL.absoluteString, principalID: "operator")
        let transport = ScriptedTransport()
        transport.responses["P116ApprovalIdentity"] = #"{"data":{"operatorPrincipalId":"operator","executionStoreId":"store-a"}}"#
        transport.responses["P072RejectApproval"] = """
        {"data":{"rejectApproval":{"approval":{"id":"\(context.approvalID)","runId":"\(context.runID)","stageId":"state_6_implementation_approval","decision":"rejected","freshnessState":"live","writePathState":"available"},"journalId":"journal"}}}
        """
        let model = P116HumanMaterialsModel(endpoint: endpoint, decisions: P116DecisionStore(directory: directory), graphQLTransport: transport)
        model.observe(runID: context.runID, rows: [], fresh: true)
        XCTAssertEqual(model.pendingIntents, [intent])
        let accepted = await model.retry(intent)
        XCTAssertTrue(accepted)
        let mutation = try XCTUnwrap(transport.requests.first { $0.operationName == "P072RejectApproval" })
        XCTAssertEqual(mutation.variables, [
            "approvalId": .string(context.approvalID), "requestId": .string(intent.callerRequestID),
            "requestVersion": .int(context.requestVersion), "bundleSha256": .string(context.bundleSHA256),
            "reason": .string("Original version reason"),
        ])
        XCTAssertTrue(model.pendingIntents.isEmpty)
        XCTAssertNil(try store.pending(approvalID: context.approvalID))
    }

    func testUnverifiedPackagedEndpointCannotPrepareOrSendNewIntent() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let endpoint = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:4000")!, bearerToken: "fixture")
        let unverified = P116DecisionDestination(endpoint: endpoint, record: root.appendingPathComponent("missing-record"))
        let source = try material(vectors()[0])
        let context = try XCTUnwrap(source.approvalContext)
        let store = P116DecisionStore(directory: root)
        let transport = ScriptedTransport()
        transport.responses["P116ApprovalIdentity"] = #"{"data":{"operatorPrincipalId":"operator","executionStoreId":"store-a"}}"#
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: store, materialLoader: { _ in source },
                                          packaged: P116OperatorConnection(discover: { unverified }, transport: { _ in transport }))
        model.observe(runID: context.runID, rows: [row(context)], fresh: true)
        await model.openApproval(context)
        let accepted = await model.decide(context, action: "approve", rationale: nil)
        XCTAssertFalse(accepted)
        XCTAssertNil(try store.pending(approvalID: context.approvalID))
        await model.loadDiagnostic(runID: context.runID)
        XCTAssertEqual(model.diagnosticStatus, .failed("The current diagnostic summary could not be loaded."))
        XCTAssertTrue(transport.requests.isEmpty, "Unverified packaged identity sent a request")
        // Existing URL-bound records retain their original exact-URL/principal replay.
        let legacy = try store.prepare(context: context, decision: "approve", rationale: nil,
                                       endpoint: endpoint.baseURL.absoluteString, principalID: "operator")
        transport.responses["P072ApproveApproval"] = """
        {"data":{"approveApproval":{"approval":{"id":"\(context.approvalID)","runId":"\(context.runID)","stageId":"gate","decision":"granted","freshnessState":"live","writePathState":"available"},"journalId":"journal"}}}
        """
        let recovered = await model.retry(legacy)
        XCTAssertTrue(recovered)
        XCTAssertNil(try store.pending(approvalID: context.approvalID))

        let manual = P116HumanMaterialsModel(endpoint: endpoint, decisions: store, materialLoader: { _ in source },
                                             graphQLTransport: transport)
        manual.observe(runID: context.runID, rows: [row(context)], fresh: true)
        await manual.openApproval(context)
        let manualDecision = await manual.decide(context, action: "approve", rationale: nil)
        XCTAssertTrue(manualDecision, "An explicitly configured manual server remains URL-bound")
    }

    private func identityJSON(principal: String = "operator", store: String = "store-a") -> String {
        #"{"data":{"operatorPrincipalId":"\#(principal)","executionStoreId":"\#(store)"}}"#
    }

    private func query(_ operation: String) throws -> P031GraphQLReadRequest {
        try P031GraphQLReadRequest(operationName: operation, document: "query \(operation) { runs { id } }", variables: [:])
    }

    func testDestinationTrustsOnlyTheLiveRecordedDaemonThatOwnsItsPort() throws {
        let daemon = try P116PackagedDaemonFixture()
        defer { daemon.close() }
        let live = try daemon.restart()
        XCTAssertEqual(live.daemonPID, getpid())
        let record = daemon.directory.appendingPathComponent("daemon-endpoint.json")
        XCTAssertNil(P116DecisionDestination(endpoint: live.endpoint, record: record, isLiveDaemonPID: { _ in false }).daemonPID, "A dead process lends no trust")
        let other = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:1")!, bearerToken: "fixture")
        XCTAssertNil(P116DecisionDestination(endpoint: other, record: record, isLiveDaemonPID: { _ in true }).daemonPID, "The endpoint must equal the discovery record")
        let port = try XCTUnwrap(live.endpoint.baseURL.port)
        daemon.closeListeners()
        XCTAssertNil(try daemon.publish(port: port).daemonPID, "A live daemon that lost its port must not vouch for whoever listens there")
    }

    func testPackagedConnectionFollowsOnlyTheOriginalStoreAndPrincipal() async throws {
        let daemon = try P116PackagedDaemonFixture()
        defer { daemon.close() }
        let first = try daemon.restart()
        var destination = first
        let script = ScriptedTransport()
        script.responses["P116ApprovalIdentity"] = identityJSON()
        var asked: [URL] = []
        let connection = P116OperatorConnection(discover: { destination }, transport: { asked.append($0.baseURL); return script })
        let initial = try await connection.resolve()
        XCTAssertEqual(initial.destination, first)
        XCTAssertTrue(initial.identity.storeBinding.hasPrefix("postgresql-v1/"))
        _ = try await connection.resolve()
        XCTAssertEqual(asked, [first.endpoint.baseURL], "One daemon process is asked once, not before every dashboard read")

        destination = try daemon.restart()
        let moved = try await connection.resolve()
        XCTAssertEqual(moved.destination, destination)
        XCTAssertEqual(moved.identity.storeBinding, initial.identity.storeBinding)
        XCTAssertEqual(asked, [first.endpoint.baseURL, destination.endpoint.baseURL], "Each daemon answers for itself")

        script.responses["P031RunsHome"] = #"{"data":{"runs":[]}}"#
        for changed in [identityJSON(store: "store-b"), identityJSON(principal: "other"), identityJSON(store: "")] {
            destination = try daemon.restart()
            script.responses["P116ApprovalIdentity"] = changed
            let before = script.requests.count
            do {
                _ = try await connection.send(try query("P031RunsHome"))
                XCTFail("Another store or principal must not replace the original one")
            } catch {}
            XCTAssertEqual(script.requests.dropFirst(before).map(\.operationName), ["P116ApprovalIdentity"], "A rejected server receives nothing but the identity question")
        }
        script.responses["P116ApprovalIdentity"] = identityJSON()
        let restored = try await connection.resolve()
        XCTAssertEqual(restored.destination, destination)
    }

    func testDashboardUsesAnUnrecordedDaemonOnlyUntilAPackagedStoreIsKnown() async throws {
        let daemon = try P116PackagedDaemonFixture()
        defer { daemon.close() }
        let unrecorded = P116DecisionDestination(
            endpoint: DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:4000")!, bearerToken: "fixture"),
            record: daemon.directory.appendingPathComponent("missing-record"))
        XCTAssertNil(unrecorded.daemonPID)
        var destination = unrecorded
        let script = ScriptedTransport()
        script.responses["P116ApprovalIdentity"] = identityJSON()
        script.responses["P031RunsHome"] = #"{"data":{"runs":[]}}"#
        script.responses["P031DaemonStatus"] = #"{"data":{}}"#
        let connection = P116OperatorConnection(discover: { destination }, transport: { _ in script })
        let runs = try query("P031RunsHome")
        _ = try await connection.send(runs)
        XCTAssertEqual(script.requests.map(\.operationName), ["P031RunsHome"])
        destination = try daemon.restart()
        _ = try await connection.send(runs)
        XCTAssertEqual(script.requests.map(\.operationName), ["P031RunsHome", "P116ApprovalIdentity", "P031RunsHome"])
        destination = unrecorded
        do { _ = try await connection.send(runs); XCTFail("An unrecorded server must not replace a known packaged store") } catch {}
        XCTAssertEqual(script.requests.count, 3)
        _ = try await connection.send(try query("P031DaemonStatus"))
        XCTAssertEqual(script.requests.last?.operationName, "P031DaemonStatus", "Public lifecycle state stays readable")
    }

    func testSavedMaterialIsNeverReadFromAnUnrecordedDaemon() async throws {
        let daemon = try P116PackagedDaemonFixture()
        defer { daemon.close() }
        var destination = P116DecisionDestination(
            endpoint: DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:4000")!, bearerToken: "fixture"),
            record: daemon.directory.appendingPathComponent("missing-record"))
        let script = ScriptedTransport()
        script.responses["P116ApprovalIdentity"] = identityJSON()
        script.responses["P117HumanFile"] = #"{"data":{"humanFile":null}}"#
        let connection = P116OperatorConnection(discover: { destination }, transport: { _ in script })
        let open = try query("P117HumanFile")
        do { _ = try await connection.send(open); XCTFail("Saved material needs a daemon the discovery record names") } catch {}
        XCTAssertTrue(script.requests.isEmpty)
        destination = try daemon.restart()
        _ = try await connection.send(open)
        XCTAssertEqual(script.requests.map(\.operationName), ["P116ApprovalIdentity", "P117HumanFile"])
    }

    private func subscriptionDashboardFixture() throws -> (ScriptedTransport, P116DashboardSubscriptions, P031ThinReadDashboardModel) {
        let reads = ScriptedTransport()
        let streams = P116DashboardSubscriptions()
        try setDashboardResponses(reads, status: "running")
        let store = P031GraphQLWorkflowReadStore(readTransport: reads, subscriptionTransport: streams)
        return (reads, streams, P031ThinReadDashboardModel(coordinator: P031ThinWorkflowScreenCoordinator(store: store)))
    }

    private func setDashboardResponses(_ reads: ScriptedTransport, status: String, version: Int = 1) throws {
        let run: [String: Any] = ["id": "retained-run", "status": status, "workflowTitle": "Retained workflow", "freshnessState": "live", "totalStages": 1, "completedStages": 0, "failedStages": 0, "pendingApprovals": 2]
        let approvals: [[String: Any]] = [
            ["id": "legacy-approval", "runId": "retained-run", "stageId": "gate", "decision": "requested", "freshnessState": "live", "writePathState": "available", "availableActions": ["approve", "reject"], "presentationContract": "legacy"],
            ["id": "strict-approval", "runId": "retained-run", "stageId": "gate", "decision": "requested", "freshnessState": "live", "writePathState": "available", "availableActions": ["approve", "reject"], "presentationContract": "immutable_v1", "requestVersion": version, "bundleSha256": String(repeating: version == 1 ? "a" : version == 2 ? "b" : "c", count: 64), "humanFileVersionId": "saved-version-\(version)", "presentationState": "ready"]
        ]
        reads.responses["P031RunsHome"] = String(data: try JSONSerialization.data(withJSONObject: ["data": ["runs": [run]]]), encoding: .utf8)
        reads.responses["P031RunDetail"] = String(data: try JSONSerialization.data(withJSONObject: ["data": ["run": run, "stages": [], "artifacts": [], "approvalInbox": approvals]]), encoding: .utf8)
    }

    private func waitForDashboard(_ condition: () -> Bool) async throws {
        let clock = ContinuousClock()
        let deadline = clock.now.advanced(by: .seconds(5))
        while !condition() {
            guard clock.now < deadline else { throw P116PresentationError.unavailable }
            await Task.yield()
        }
    }

    private func assertRetainedDashboardIsReadOnly(_ model: P031ThinReadDashboardModel, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(model.selectedRunID, "retained-run", file: file, line: line)
        XCTAssertEqual(model.runsHome?.rows.map(\.runID), ["retained-run"], file: file, line: line)
        XCTAssertNotNil(model.runsHome?.errorDescription, file: file, line: line)
        XCTAssertNotEqual(model.runsHome?.freshness.state, .live, file: file, line: line)
        XCTAssertEqual(model.runDetail?.runID, "retained-run", file: file, line: line)
        XCTAssertEqual(model.runDetail?.title, "Retained workflow", file: file, line: line)
        XCTAssertNotNil(model.runDetail?.errorDescription, file: file, line: line)
        XCTAssertNotEqual(model.runDetail?.freshness.state, .live, file: file, line: line)
        XCTAssertEqual(model.runDetail?.approvalRows.map(\.approvalID), ["legacy-approval", "strict-approval"], file: file, line: line)
        for row in model.runDetail?.approvalRows ?? [] {
            XCTAssertFalse(row.canApprove, file: file, line: line)
            XCTAssertFalse(row.canReject, file: file, line: line)
            XCTAssertTrue(row.presentationActions.isEmpty, file: file, line: line)
            XCTAssertNotEqual(row.freshnessState, .live, file: file, line: line)
            if case .actionable = row.affordance.approveAvailability { XCTFail("Failed current reads cannot retain an enabled approval", file: file, line: line) }
        }
    }

    private func assertDashboardRecoversAndAllowsAuthoritativeEmpty(_ reads: ScriptedTransport, _ model: P031ThinReadDashboardModel) async throws {
        try setDashboardResponses(reads, status: "completed")
        await model.refreshAll()
        XCTAssertEqual(model.runDetail?.runID, "retained-run")
        XCTAssertEqual(model.runDetail?.rawStatus, "completed")
        XCTAssertNil(model.runDetail?.errorDescription)
        XCTAssertNil(model.runsHome?.errorDescription)
        XCTAssertTrue(model.runDetail?.approvalRows.first?.canApprove == true, "A successful current read restores its actual legacy action availability")
        XCTAssertEqual(model.runDetail?.approvalRows.last?.presentationActions, ["approve", "reject"])
        reads.responses["P031RunsHome"] = #"{"data":{"runs":[]}}"#
        await model.refreshAll()
        XCTAssertEqual(model.runsHome?.rows, [])
        XCTAssertNil(model.selectedRunID)
        XCTAssertNil(model.runDetail)
    }

    func testFailedDashboardRefreshRetainsContentAndDisablesOldActions() async throws {
        let (reads, streams, model) = try subscriptionDashboardFixture()
        defer { streams.finishAll() }
        await model.refreshAll()
        XCTAssertEqual(model.runDetail?.title, "Retained workflow")
        XCTAssertTrue(model.runDetail?.approvalRows.first?.canApprove == true)
        XCTAssertEqual(model.runDetail?.approvalRows.last?.presentationActions, ["approve", "reject"])
        reads.responses.removeValue(forKey: "P031RunsHome")
        await model.refreshAll()
        assertRetainedDashboardIsReadOnly(model)
        try await assertDashboardRecoversAndAllowsAuthoritativeEmpty(reads, model)
    }

    func testFailedAllRunStatusRefreshRetainsTheLastSuccessfulRowsAndDisablesOldActions() async throws {
        let (reads, streams, model) = try subscriptionDashboardFixture()
        defer { streams.finishAll() }
        await model.refreshAll()
        try await waitForDashboard { streams.contains(runID: nil) && streams.contains(runID: "retained-run") }
        XCTAssertEqual(model.runsHome?.rows.map(\.runID), ["retained-run"])
        XCTAssertEqual(model.runDetail?.runID, "retained-run")
        XCTAssertEqual(model.runDetail?.title, "Retained workflow")
        XCTAssertTrue(model.runDetail?.approvalRows.first?.canApprove == true)
        XCTAssertEqual(model.runDetail?.approvalRows.last?.presentationActions, ["approve", "reject"])
        reads.responses.removeValue(forKey: "P031RunsHome")
        streams.yieldAllRuns()
        try await waitForDashboard { model.runsHome?.errorDescription != nil }
        assertRetainedDashboardIsReadOnly(model)
        try await assertDashboardRecoversAndAllowsAuthoritativeEmpty(reads, model)
    }

    func testFailedSelectedRunStatusRefreshRetainsDetailAndRowsUntilASuccessfulReplacement() async throws {
        let (reads, streams, model) = try subscriptionDashboardFixture()
        defer { streams.finishAll() }
        await model.refreshAll()
        try await waitForDashboard { streams.contains(runID: "retained-run") }
        XCTAssertEqual(model.runDetail?.runID, "retained-run")
        XCTAssertEqual(model.runDetail?.title, "Retained workflow")
        XCTAssertTrue(model.runDetail?.approvalRows.first?.canApprove == true)
        XCTAssertEqual(model.runDetail?.approvalRows.last?.presentationActions, ["approve", "reject"])
        reads.responses.removeValue(forKey: "P031RunsHome")
        reads.responses.removeValue(forKey: "P031RunDetail")
        streams.failSelectedRun()
        try await waitForDashboard { model.runDetail?.errorDescription != nil }
        assertRetainedDashboardIsReadOnly(model)
        try await assertDashboardRecoversAndAllowsAuthoritativeEmpty(reads, model)
    }

    private func checkRunFeedReplacement(overlap: String?) async throws {
        let (reads, streams, model) = try subscriptionDashboardFixture()
        defer { streams.finishAll() }
        await model.refreshAll()
        try await waitForDashboard { streams.contains(runID: nil, phase: 0) && streams.contains(runID: "retained-run", phase: 0) }
        XCTAssertEqual(model.runDetail?.approvalRows.last?.presentationContext?.requestVersion, 1)
        let latch = P116LoadLatch<Data>()
        let oldData = Data(#"{"data":{"runs":[{"id":"retained-run","status":"failed","workflowTitle":"Old endpoint","freshnessState":"live"}]}}"#.utf8)
        if let overlap {
            reads.dashboardRuns = latch
            streams.yield(phase: 0, runID: overlap == "selected" ? "retained-run" : nil)
            await latch.waitUntilStarted()
        } else {
            streams.finish(phase: 0)
            try await waitForDashboard { streams.activeCount(phase: 0, runID: nil) == 0 && streams.activeCount(phase: 0, runID: "retained-run") == 0 }
        }
        streams.usePhase(1)
        try setDashboardResponses(reads, status: "running", version: 2)
        await model.refreshAll()
        try? await waitForDashboard { streams.contains(runID: nil, phase: 1) && streams.contains(runID: "retained-run", phase: 1) }
        let rebound = streams.contains(runID: nil, phase: 1) && streams.contains(runID: "retained-run", phase: 1)
        XCTAssertTrue(rebound, "Both independent status feeds must bind the replacement while the same Run stays selected, including overlapping old termination")
        if overlap != nil { latch.finish(oldData) }
        streams.finish(phase: 0)
        guard rebound else { try await assertDashboardRecoversAndAllowsAuthoritativeEmpty(reads, model); return }
        try await waitForDashboard { streams.activeCount(phase: 0, runID: nil) == 0 && streams.activeCount(phase: 0, runID: "retained-run") == 0 }
        XCTAssertEqual(model.selectedRunID, "retained-run")
        XCTAssertEqual(model.runsHome?.rows.first?.rawStatus, "running", "Late old data cannot replace the successful current snapshot")
        XCTAssertEqual(model.runDetail?.approvalRows.last?.presentationContext?.requestVersion, 2)
        XCTAssertEqual(streams.activeCount(phase: 1, runID: nil), 1)
        XCTAssertEqual(streams.activeCount(phase: 1, runID: "retained-run"), 1)
        try setDashboardResponses(reads, status: "completed", version: 3)
        streams.yield(phase: 1, runID: nil)
        try await waitForDashboard { model.runsHome?.rows.first?.rawStatus == "completed" }
        streams.yield(phase: 1, runID: "retained-run")
        try await waitForDashboard { model.runDetail?.approvalRows.last?.presentationContext?.requestVersion == 3 }
        XCTAssertEqual(model.runDetail?.rawStatus, "completed")
        await model.refreshAll()
        try await waitForDashboard { streams.activeCount(phase: 1, runID: nil) == 1 && streams.activeCount(phase: 1, runID: "retained-run") == 1 }
        let allCount=streams.registrationCount(phase: 1, runID: nil)
        let selectedCount=streams.registrationCount(phase: 1, runID: "retained-run")
        streams.finish(phase: 1)
        try await waitForDashboard { streams.activeCount(phase: 1, runID: nil) == 0 && streams.activeCount(phase: 1, runID: "retained-run") == 0 }
        for _ in 0..<32 { await Task.yield() }
        XCTAssertEqual(streams.registrationCount(phase: 1, runID: nil), allCount, "A closed feed cannot start an automatic retry loop")
        XCTAssertEqual(streams.registrationCount(phase: 1, runID: "retained-run"), selectedCount)
        XCTAssertNotNil(model.statusSubscriptionError, "Ended feeds remain visibly distinct from successful current snapshot data")
        try await assertDashboardRecoversAndAllowsAuthoritativeEmpty(reads, model)
    }

    func testRunFeedsRebindAfterBothOldFeedsEnd() async throws { try await checkRunFeedReplacement(overlap: nil) }
    func testRunFeedRefreshOverlapsOldAllRunCallbackAndTermination() async throws { try await checkRunFeedReplacement(overlap: "all") }
    func testRunFeedRefreshOverlapsOldSelectedRunCallbackAndTermination() async throws { try await checkRunFeedReplacement(overlap: "selected") }

    private func checkDefaultHealthFailureIsBounded(_ error: DaemonClientError) async throws {
        P116HealthURLProtocol.reset()
        P116HealthURLProtocol.useSnapshotSequence()
        defer { P116HealthURLProtocol.reset() }
        let endpoint=DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:49101")!, bearerToken: "fixture")
        let connection=P116OperatorConnection(discover: { P116DecisionDestination(endpoint: endpoint, record: URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("missing-public-health-" + UUID().uuidString)) })
        let configuration=URLSessionConfiguration.ephemeral
        configuration.protocolClasses=[P116HealthURLProtocol.self]
        let session=URLSession(configuration: configuration)
        var attempts=0
        var continuations:[AsyncStream<Result<DaemonStatus, DaemonClientError>>.Continuation]=[]
        var model:DaemonStatusViewModel?=DaemonStatusViewModel.bootstrap(connection: connection,client: { DaemonLifecycleClient(endpoint: $0,urlSession: session) }, subscription: { _ in
            attempts += 1
            return AsyncStream { continuation in
                continuations.append(continuation)
                if attempts < 4 { continuation.yield(.failure(error)) }
            }
        })
        weak let observed=model
        await model?.startSnapshotPlusSubscribe(startupRetryDelays: [])
        try await waitForDashboard { (model?.status?.pid ?? 0) >= 49103 }
        XCTAssertEqual(model?.status?.state, .ready, "A healthy HTTP snapshot remains available")
        XCTAssertEqual(attempts, 1, "Persistent policy denial or repeated close must not automatically reopen the same endpoint")
        XCTAssertNil(model?.lastError, "A healthy current snapshot must not become a daemon failure")
        XCTAssertNotNil(model?.subscriptionError, "A successful snapshot must not erase the separate live-feed failure")
        XCTAssertEqual(model?.shouldDisplayBanner, true, "The feed error must remain visible beside valid daemon state")
        model=nil
        try await waitForDashboard { observed == nil }
        for continuation in continuations { continuation.finish() }
        session.invalidateAndCancel()
    }

    func testDefaultHealthPolicyDenialKeepsHealthySnapshotAndVisibleFeedErrorWithoutSpin() async throws {
        try await checkDefaultHealthFailureIsBounded(.graphqlErrors(["subscription not permitted"]))
    }
    func testDefaultHealthRepeatedTransportCloseIsBoundedAndVisible() async throws {
        try await checkDefaultHealthFailureIsBounded(.transport(URLError(.networkConnectionLost)))
    }
    func testDaemonSubscriptionClassifiesPolicyAndProtocolCloses() {
        for code in [1008, 4401, 4403, 1002, 1003] {
            let error = DaemonSubscription.receptionError(closeCode: code, error: URLError(.networkConnectionLost))
            guard case .graphqlErrors = error else { XCTFail("Policy/protocol close must not be a transient transport loss: \(code)"); continue }
        }
        guard case .transport = DaemonSubscription.receptionError(closeCode: 1001, error: URLError(.networkConnectionLost)) else { XCTFail("A normal transport close keeps its transport classification"); return }
    }

    func testCancelledDefaultHealthStartDoesNotOpenAFeed() async throws {
        P116HealthURLProtocol.reset()
        defer { P116HealthURLProtocol.reset() }
        let endpoint=DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:49101")!, bearerToken: "fixture")
        let configuration=URLSessionConfiguration.ephemeral;configuration.protocolClasses=[P116HealthURLProtocol.self]
        let session=URLSession(configuration: configuration)
        var attempts=0
        let model=DaemonStatusViewModel.bootstrap(connection: P116OperatorConnection(discover: { P116DecisionDestination(endpoint: endpoint, record: URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("missing-public-health-" + UUID().uuidString)) }),client: { DaemonLifecycleClient(endpoint: $0,urlSession: session) },subscription: { _ in attempts += 1;return AsyncStream { $0.finish() } })
        let start=Task { await model.startSnapshotPlusSubscribe(startupRetryDelays: []) }
        start.cancel();await start.value
        XCTAssertEqual(attempts,0,"Cancellation cannot outlive startup and open a detached feed")
        session.invalidateAndCancel()
    }

    func testMissingAndStaleSchedulerTelemetryNeverPresentAggregateReadinessAndKeepDaemonStatus() {
        let daemon = P031DaemonLifecyclePresentation(state: .ready, buildSHA: nil, pid: 1, uptimeSeconds: nil,
            title: "Daemon", detailLabel: "Ready", badgeLabels: [], copyItems: [],
            freshness: P031FreshnessSnapshot(state: .live, lastCheckedAt: Date()), refreshFeedbackText: "Current", errorDescription: nil)
        let model = RunsWorkbenchPresentationModel()
        for scheduler in [nil, SchedulerHealthReadback(health: nil, activeProviders: [], queueSummaries: [])] {
            model.populate(daemon: daemon, scheduler: scheduler)
            XCTAssertEqual(model.freshnessAndHealth?.daemonHealth, "Ready")
            XCTAssertEqual(model.freshnessAndHealth?.isReadinessDeferred, true)
            XCTAssertEqual(model.freshnessAndHealth?.isSystemReady, false)
        }
        for stale in [false, true] {
            let health = SchedulerHealthSummaryPayload(queuedCount: 0, oldestQueuedAgeMs: 0, globalQueueDepth: 0,
                activeAgentExecutions: 1, dbWriterWaitP95Ms: nil, commandLatencyP95MsJson: nil,
                lastHostInterruptionEpochId: nil, sustainedBackpressureState: "clear", staleAfterMs: 1000,
                updatedAt: "2026-12-11T00:00:00Z", isStale: stale)
            model.populate(daemon: daemon, scheduler: SchedulerHealthReadback(health: health, activeProviders: [], queueSummaries: []))
            XCTAssertEqual(model.freshnessAndHealth?.daemonHealth, "Ready")
            XCTAssertEqual(model.freshnessAndHealth?.isReadinessDeferred, false)
            XCTAssertEqual(model.freshnessAndHealth?.isSystemReady, !stale)
        }
    }

    func testRetainedDefaultHealthModelsFollowDiscoveryWithoutPrivateIdentityAndRebindTheLiveFeed() async throws {
        let a = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:49101")!, bearerToken: "unset")
        let b = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:49102")!, bearerToken: "unset")
        let absentRecord = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        var endpoint = a
        let identity = ScriptedTransport()
        let connection = P116OperatorConnection(discover: {
            P116DecisionDestination(endpoint: endpoint, record: absentRecord)
        }, transport: { _ in identity })
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [P116HealthURLProtocol.self]
        let session = URLSession(configuration: configuration)
        defer { session.invalidateAndCancel() }
        P116HealthURLProtocol.reset()
        var streams: [URL: AsyncStream<Result<DaemonStatus, DaemonClientError>>.Continuation] = [:]
        var subscribed: [URL] = []
        let status = DaemonStatusViewModel.bootstrap(connection: connection, client: {
            DaemonLifecycleClient(endpoint: $0, urlSession: session)
        }, subscription: { client in
            subscribed.append(client.endpoint.baseURL)
            return AsyncStream { streams[client.endpoint.baseURL] = $0 }
        })
        let scheduler = SchedulerHealthViewModel.bootstrap(connection: connection, client: {
            DaemonLifecycleClient(endpoint: $0, urlSession: session)
        })
        await status.startSnapshotPlusSubscribe(startupRetryDelays: [])
        await scheduler.refresh()
        XCTAssertEqual(status.status?.buildSha, "49101")
        XCTAssertEqual(scheduler.readback?.activeProviders.first?.activeCount, 1)
        let oldStream = try XCTUnwrap(streams[a.baseURL])
        endpoint = b
        P116HealthURLProtocol.fail(port: 49101)
        oldStream.yield(.failure(.transport(URLError(.networkConnectionLost))))
        let deadline = ContinuousClock.now.advanced(by: .seconds(2))
        while status.status?.buildSha != "49102", ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertEqual(status.status?.buildSha, "49102", "A dropped A stream must re-snapshot the discovered B endpoint")
        XCTAssertNil(status.lastError)
        XCTAssertNotNil(status.subscriptionError, "HTTP recovery alone cannot erase the prior feed failure")
        XCTAssertEqual(subscribed, [a.baseURL, b.baseURL], "The same retained default VM must rebind its stream")
        await scheduler.refresh()
        XCTAssertEqual(scheduler.readback?.activeProviders.first?.activeCount, 2)
        XCTAssertNil(scheduler.lastError)
        var stale = try XCTUnwrap(status.status)
        stale = DaemonStatus(state: .failed, schemaVersion: stale.schemaVersion, binarySchemaVersion: stale.binarySchemaVersion,
            buildSha: "stale-A", startedAt: nil, lastStateChangeAt: Date(), degraded: [], failure: nil,
            restartCountSinceBoot: 0, pid: 1)
        oldStream.yield(.success(stale))
        await Task.yield()
        XCTAssertEqual(status.status?.buildSha, "49102", "Retired A callbacks must not overwrite B")
        let newStream = try XCTUnwrap(streams[b.baseURL])
        let live = DaemonStatus(state: .starting, schemaVersion: 147, binarySchemaVersion: 147, buildSha: "live-B",
            startedAt: nil, lastStateChangeAt: Date(), degraded: [], failure: nil, restartCountSinceBoot: 0, pid: 2)
        newStream.yield(.success(live))
        let liveDeadline = ContinuousClock.now.advanced(by: .seconds(2))
        while status.status?.buildSha != "live-B", ContinuousClock.now < liveDeadline { await Task.yield() }
        XCTAssertEqual(status.status?.state, .starting)
        XCTAssertNil(status.subscriptionError, "An actual current B frame clears the feed error")
        await status.refresh()
        XCTAssertEqual(subscribed, [a.baseURL, b.baseURL], "Healthy explicit refreshes keep one existing B feed")
        P116HealthURLProtocol.fail(port: 49102)
        await status.refresh()
        await scheduler.refresh()
        XCTAssertNotNil(status.lastError)
        XCTAssertNotNil(scheduler.lastError)
        XCTAssertNil(scheduler.readback, "An unavailable current endpoint must not retain an old scheduler snapshot")
        P116HealthURLProtocol.restore(port: 49102, state: "failed")
        await status.refresh()
        await scheduler.refresh()
        XCTAssertEqual(status.status?.failure?.kind, .migrationFailed, "Missing principals and an unopened store must not suppress migration diagnostics")
        XCTAssertNil(status.lastError)
        XCTAssertNil(scheduler.lastError)
        XCTAssertTrue(identity.requests.isEmpty, "Public bootstrap health must not perform an operator identity or material read")
        XCTAssertTrue(P116HealthURLProtocol.ports.contains(49102))
        streams.values.forEach { $0.finish() }
    }

    private func approvedJSON(_ context: P116ApprovalContext) -> String {
        """
        {"data":{"approveApproval":{"approval":{"id":"\(context.approvalID)","runId":"\(context.runID)","stageId":"gate","decision":"granted","freshnessState":"live","writePathState":"available"},"journalId":"journal"}}}
        """
    }

    func testPackagedRetryFollowsANewPortOnlyForTheOriginalStoreAndPrincipal() async throws {
        let daemon = try P116PackagedDaemonFixture()
        defer { daemon.close() }
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let decisions = daemon.directory.appendingPathComponent("decisions")
        let store = P116DecisionStore(directory: decisions)
        let binding = P116OperatorIdentity(operatorPrincipalId: "operator", executionStoreId: "store-a").storeBinding
        let intent = try store.prepare(context: context, decision: "approve", rationale: nil, endpoint: binding, principalID: "operator")
        for (identity, succeeds) in [(identityJSON(principal: "other"), false), (identityJSON(store: "store-b"), false), (identityJSON(), true)] {
            // A restarted app remembers nothing but the saved intent.
            let destination = try daemon.restart()
            let transport = ScriptedTransport()
            transport.responses["P116ApprovalIdentity"] = identity
            transport.responses["P072ApproveApproval"] = approvedJSON(context)
            var sentTo: Set<URL> = []
            let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: decisions),
                packaged: P116OperatorConnection(discover: { destination }, transport: { sentTo.insert($0.baseURL); return transport }))
            model.observe(runID: context.runID, rows: [], fresh: true)
            let accepted = await model.retry(intent)
            XCTAssertEqual(accepted, succeeds)
            XCTAssertEqual(sentTo, [destination.endpoint.baseURL])
            if succeeds {
                XCTAssertEqual(transport.requests.map(\.operationName), ["P116ApprovalIdentity", "P116ApprovalIdentity", "P072ApproveApproval"])
                XCTAssertEqual(transport.requests.last?.variables["requestId"], .string(intent.callerRequestID))
                XCTAssertNil(try store.pending(approvalID: context.approvalID))
            } else {
                XCTAssertTrue(transport.requests.allSatisfy { $0.operationName == "P116ApprovalIdentity" })
                XCTAssertEqual(try store.pending(approvalID: context.approvalID), intent)
            }
        }
    }

    func testPackagedDecisionIsNotSavedOrSentWhenTheSecondIdentityReadingDiffers() async throws {
        let daemon = try P116PackagedDaemonFixture()
        defer { daemon.close() }
        let source = try material(vectors()[0])
        let context = try XCTUnwrap(source.approvalContext)
        let store = P116DecisionStore(directory: daemon.directory.appendingPathComponent("decisions"))
        for change in ["store", "destination", "none"] {
            var destination = try daemon.restart()
            let transport = ScriptedTransport()
            transport.responses["P116ApprovalIdentity"] = identityJSON()
            transport.responses["P072ApproveApproval"] = approvedJSON(context)
            let connection = P116OperatorConnection(discover: { destination }, transport: { _ in transport })
            let model = P116HumanMaterialsModel(endpoint: nil, decisions: store, materialLoader: { _ in source }, packaged: connection)
            model.observe(runID: context.runID, rows: [row(context)], fresh: true)
            await model.openApproval(context)
            _ = try await connection.resolve()
            let second = P116LoadLatch<Data>()
            transport.identity = second
            let decision = Task { await model.decide(context, action: "approve", rationale: nil) }
            await second.waitUntilStarted()
            if change == "destination" { destination = try daemon.restart() }
            second.finish(Data(identityJSON(store: change == "store" ? "store-b" : "store-a").utf8))
            let accepted = await decision.value
            XCTAssertEqual(accepted, change == "none", change)
            XCTAssertEqual(transport.requests.contains { $0.operationName == "P072ApproveApproval" }, change == "none", change)
            XCTAssertNil(try store.pending(approvalID: context.approvalID), change)
        }
    }

    func testMaterialStillBeingPreparedIsNotActionable() throws {
        for state in ["preparing", "unavailable"] {
            let raw = Data("""
            {"id":"a","runId":"r","stageId":"s","decision":"requested","freshnessState":"live","writePathState":"available","availableActions":["approve","reject"],"presentationContract":"immutable_v1","requestVersion":1,"bundleSha256":"\(String(repeating: "a", count: 64))","presentationState":"\(state)"}
            """.utf8)
            let row = P031ApprovalInboxPresenter.rowPresentation(for: try JSONDecoder().decode(P031ApprovalReadModel.self, from: raw), writePathGuideState: .unavailable)
            XCTAssertNil(row.presentationContext, state)
            XCTAssertFalse(row.canApprove, state)
            XCTAssertFalse(row.canReject, state)
        }
    }

    func testDecideDoesNotSendAnActionWithdrawnDuringIdentityLookup() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = P116DecisionStore(directory: directory)
        let endpoint = DaemonClientEndpoint(baseURL: try XCTUnwrap(URL(string: "http://127.0.0.1:4000")), bearerToken: "fixture")
        let source = try material(vectors()[0])
        let context = try XCTUnwrap(source.approvalContext)
        let transport = ScriptedTransport()
        let identity = P116LoadLatch<Data>()
        transport.identity = identity
        transport.responses["P072ApproveApproval"] = """
        {"data":{"approveApproval":{"approval":{"id":"\(context.approvalID)","runId":"\(context.runID)","stageId":"state_6_implementation_approval","decision":"granted","freshnessState":"live","writePathState":"available"},"journalId":"journal"}}}
        """
        let model = P116HumanMaterialsModel(endpoint: endpoint, decisions: store, materialLoader: { _ in source }, graphQLTransport: transport)
        model.observe(runID: context.runID, rows: [row(context)], fresh: true)
        await model.openApproval(context)
        XCTAssertTrue(model.canDecide(context, action: "approve"))

        let decision = Task { await model.decide(context, action: "approve", rationale: "Original version") }
        await identity.waitUntilStarted()
        model.observe(runID: context.runID, rows: [row(context, actions: ["reject"])], fresh: true)
        identity.finish(Data(#"{"data":{"operatorPrincipalId":"operator","executionStoreId":"store-a"}}"#.utf8))
        let accepted = await decision.value

        XCTAssertFalse(accepted)
        XCTAssertTrue(model.canDecide(context, action: "reject"))
        XCTAssertEqual(transport.requests.map(\.operationName), ["P116ApprovalIdentity"])
        XCTAssertNil(try store.pending(approvalID: context.approvalID))
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.path))
    }

    func testPrepareSyncsEveryNewDirectoryEntryBeforeReturningTheRetryKey() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try manager.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? manager.removeItem(at: root) }
        let support = root.appendingPathComponent("Application Support")
        let app = support.appendingPathComponent("Chainworks Forge")
        let directory = app.appendingPathComponent("human-approval-intents")
        let recorder = P116DirectorySyncRecorder()
        let store = P116DecisionStore(directory: directory, durabilityRoot: root, syncDirectory: recorder.sync)
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)

        let intent = try store.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")

        XCTAssertEqual(recorder.paths, [root, support, app, directory].map { $0.resolvingSymlinksInPath().path })
        XCTAssertEqual(try P116DecisionStore(directory: directory).pending(approvalID: context.approvalID), intent)
    }

    func testPrepareCanRetryAfterADirectorySyncFailureWithoutPublishingAPendingIntent() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try manager.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? manager.removeItem(at: root) }
        let app = root.appendingPathComponent("Chainworks Forge")
        let directory = app.appendingPathComponent("human-approval-intents")
        let recorder = P116DirectorySyncRecorder(failOnceAt: app)
        let store = P116DecisionStore(directory: directory, durabilityRoot: root, syncDirectory: recorder.sync)
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)

        XCTAssertThrowsError(try store.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator"))
        XCTAssertNil(try store.pending(approvalID: context.approvalID))
        XCTAssertFalse(manager.fileExists(atPath: directory.path))

        let recovered = try store.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")
        XCTAssertEqual(recorder.paths, [root, root, app, directory].map { $0.resolvingSymlinksInPath().path })
        XCTAssertEqual(try store.pending(approvalID: context.approvalID), recovered)
    }

    func testReopenedPrepareSyncsTheEntriesOfAnExistingDirectoryTree() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let support = root.appendingPathComponent("Application Support")
        let app = support.appendingPathComponent("Chainworks Forge")
        let directory = app.appendingPathComponent("human-approval-intents")
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let recorder = P116DirectorySyncRecorder()
        let reopened = P116DecisionStore(directory: directory, durabilityRoot: root, syncDirectory: recorder.sync)

        let intent = try reopened.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")

        XCTAssertEqual(Array(recorder.paths.suffix(4)), [root, support, app, directory].map { $0.resolvingSymlinksInPath().path })
        XCTAssertEqual(try P116DecisionStore(directory: directory).pending(approvalID: context.approvalID), intent)
    }

    func testReopenedPrepareRechecksTheBarrierOfARetainedDirectory() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let app = root.appendingPathComponent("Chainworks Forge")
        try manager.createDirectory(at: app, withIntermediateDirectories: true)
        let directory = app.appendingPathComponent("human-approval-intents")
        let breadcrumb = directory.appendingPathComponent(".retained-fixture")
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let interrupted = P116DirectorySyncRecorder(failOnceAt: app, retainDirectoryWith: breadcrumb)
        let first = P116DecisionStore(directory: directory, durabilityRoot: root, syncDirectory: interrupted.sync)

        XCTAssertThrowsError(try first.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator"))
        XCTAssertTrue(manager.fileExists(atPath: breadcrumb.path), "The nonempty directory survives failed cleanup")
        XCTAssertNil(try first.pending(approvalID: context.approvalID))

        let recorder = P116DirectorySyncRecorder(failOnceAt: app)
        let reopened = P116DecisionStore(directory: directory, durabilityRoot: root, syncDirectory: recorder.sync)
        XCTAssertThrowsError(try reopened.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator"))
        XCTAssertTrue(manager.fileExists(atPath: breadcrumb.path))
        XCTAssertNil(try reopened.pending(approvalID: context.approvalID))

        let intent = try reopened.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")
        XCTAssertEqual(Array(recorder.paths.suffix(3)), [root, app, directory].map { $0.resolvingSymlinksInPath().path })
        XCTAssertEqual(try reopened.pending(approvalID: context.approvalID), intent)
    }

    func testReopenedPendingIntentRequiresTheDirectoryBarriersBeforeRetry() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let app = root.appendingPathComponent("Chainworks Forge")
        let directory = app.appendingPathComponent("human-approval-intents")
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let first = P116DecisionStore(directory: directory)
        let intent = try first.prepare(context: context, decision: "reject", rationale: "Original version", endpoint: "local", principalID: "operator")
        let recorder = P116DirectorySyncRecorder(failOnceAt: app)
        let reopened = P116DecisionStore(directory: directory, durabilityRoot: root, syncDirectory: recorder.sync)

        XCTAssertThrowsError(try reopened.pending(approvalID: context.approvalID))
        XCTAssertEqual(try reopened.pending(approvalID: context.approvalID), intent)
        XCTAssertEqual(Array(recorder.paths.suffix(3)), [root, app, directory].map { $0.resolvingSymlinksInPath().path })
    }

    func testRetryConflictKeepsTheAlreadyVerifiedReplacementWitness() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = P116DecisionStore(directory: directory)
        let endpoint = DaemonClientEndpoint(baseURL: try XCTUnwrap(URL(string: "http://127.0.0.1:4000")), bearerToken: "fixture")
        let first = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let second = try nextMaterial()
        let current = try XCTUnwrap(second.approvalContext)
        let intent = try store.prepare(context: first, decision: "approve", rationale: "Original version",
                                       endpoint: endpoint.baseURL.absoluteString, principalID: "operator")
        let transport = ScriptedTransport()
        transport.responses["P116ApprovalIdentity"] = #"{"data":{"operatorPrincipalId":"operator","executionStoreId":"store-a"}}"#
        transport.responses["P072ApproveApproval"] = #"{"errors":[{"message":"APPROVAL_VERSION_CONFLICT"}]}"#
        let model = P116HumanMaterialsModel(endpoint: endpoint, decisions: store, materialLoader: { _ in second }, graphQLTransport: transport)
        model.observe(runID: current.runID, rows: [row(current)], fresh: true)
        await model.openApproval(current)
        XCTAssertFalse(model.canDecide(current, action: "approve"), "The unresolved attempt must prevent a new decision")
        let accepted = await model.retry(intent)
        XCTAssertFalse(accepted)
        XCTAssertTrue(model.pendingIntents.isEmpty)
        XCTAssertEqual(model.retiredIntents.first?.intent, intent)
        XCTAssertEqual(model.verification.current, current)
        XCTAssertTrue(model.canDecide(current, action: "approve"))
        let decisionError = try XCTUnwrap(model.decisionError)

        transport.responses["P116HumanFiles"] = #"{"data":{"humanFiles":[]}}"#
        transport.responses["P116ApprovalHistory"] = #"{"data":{"approvalHistory":[]}}"#
        await model.loadList(runID: current.runID)
        XCTAssertEqual(model.decisionError, decisionError)
    }

    func testIntentPermissionsRejectAnAliasWithoutChangingTheTarget() throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: directory) }
        let storeDirectory = directory.appendingPathComponent("intents")
        try manager.createDirectory(at: storeDirectory, withIntermediateDirectories: true)
        let outside = directory.appendingPathComponent("ordinary.json")
        let bytes = Data("{}".utf8)
        try bytes.write(to: outside)
        try manager.setAttributes([.posixPermissions: 0o644], ofItemAtPath: outside.path)
        let pending = storeDirectory.appendingPathComponent("pending-v1.json")
        try manager.createSymbolicLink(at: pending, withDestinationURL: outside)

        let store = P116DecisionStore(directory: storeDirectory)
        XCTAssertThrowsError(try store.pending(approvalID: "example"))
        XCTAssertEqual(try Data(contentsOf: outside), bytes)
        let attributes = try manager.attributesOfItem(atPath: outside.path)
        XCTAssertEqual((attributes[.posixPermissions] as? NSNumber)?.intValue, 0o644)
    }

    func testSavedIntentPermissionsArePrivateBeforeAndAfterAtomicReplacementAndRetirement() throws {
        let oldMask = umask(0o022)
        defer { _ = umask(oldMask) }
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let pending = directory.appendingPathComponent("pending-v1.json")
        let history = directory.appendingPathComponent("history")
        let context = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let bucket = history.appendingPathComponent(P116VerifiedMaterial.digest(Data(context.approvalID.utf8)))
        func mode(_ url: URL) throws -> Int {
            let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
            return try XCTUnwrap(attributes[.posixPermissions] as? NSNumber).intValue
        }
        let store = P116DecisionStore(directory: directory)
        let saved = try store.prepare(context: context, decision: "reject", rationale: "Private review reason", endpoint: "local", principalID: "operator")
        XCTAssertEqual(try store.pending(approvalID: context.approvalID), saved)
        XCTAssertEqual(try mode(directory), 0o700)
        XCTAssertEqual(try mode(pending), 0o600)

        try store.supersede(saved)
        let archive = bucket.appendingPathComponent(saved.callerRequestID + ".json")
        XCTAssertNil(try store.pending(approvalID: context.approvalID))
        XCTAssertEqual(try store.history(approvalID: context.approvalID).first?.intent, saved)
        XCTAssertEqual(try mode(history), 0o700)
        XCTAssertEqual(try mode(bucket), 0o700)
        XCTAssertEqual(try mode(archive), 0o600)
        XCTAssertEqual(try mode(pending), 0o600)

        for folder in [directory, history, bucket] {
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
        }
        for file in [pending, archive] {
            try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: file.path)
        }
        let reopened = P116DecisionStore(directory: directory)
        XCTAssertNil(try reopened.pending(approvalID: context.approvalID))
        XCTAssertEqual(try reopened.history(approvalID: context.approvalID).first?.intent, saved)
        for folder in [directory, history, bucket] { XCTAssertEqual(try mode(folder), 0o700) }
        for file in [pending, archive] { XCTAssertEqual(try mode(file), 0o600) }

        let replacement = try reopened.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")
        XCTAssertEqual(try mode(pending), 0o600)
        try reopened.acknowledge(replacement)
        XCTAssertNil(try reopened.pending(approvalID: context.approvalID))
        XCTAssertEqual(try mode(pending), 0o600)
    }

    func testFailedOpenKeepsTheCurrentContextAndCanBeRetried() async throws {
        let source = try material(vectors()[0]); let context = try XCTUnwrap(source.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var loads = 0
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), materialLoader: { _ in
            loads += 1
            if loads == 1 { throw P116PresentationError.unavailable }
            return source
        })
        model.observe(runID: context.runID, rows: [row(context)], fresh: true)
        await model.openApproval(context)
        XCTAssertEqual(model.verification.current, context)
        XCTAssertFalse(model.canDecide(context, action: "approve"))
        await model.openApproval(context)
        XCTAssertTrue(model.canDecide(context, action: "approve"))
    }
    func testLateFailedOpenCannotClearTheReplacementContext() async throws {
        let first = try material(vectors()[0]); let second = try nextMaterial()
        let a = try XCTUnwrap(first.approvalContext); let b = try XCTUnwrap(second.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let latch = P116LoadLatch<P116VerifiedMaterial>()
        let model = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: directory), materialLoader: { version in
            if version == a.materialVersionID { return try await latch.load() }
            return second
        })
        model.observe(runID: a.runID, rows: [row(a)], fresh: true)
        let old = Task { await model.openApproval(a) }
        await latch.waitUntilStarted()
        model.observe(runID: b.runID, rows: [row(b)], fresh: true)
        latch.fail(); await old.value
        XCTAssertEqual(model.verification.current, b)
        await model.openApproval(b)
        XCTAssertTrue(model.canDecide(b, action: "approve"))
    }
    func testSupersededAttemptRetainsTheCompleteIntentAndSurvivesItsCrashWindow() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = P116DecisionStore(directory: directory)
        let first = try XCTUnwrap(material(vectors()[0]).approvalContext)
        let intent = try store.prepare(context: first, decision: "reject", rationale: "Exact rejected version and reason", endpoint: "local", principalID: "operator")
        let pendingBytes = try Data(contentsOf: directory.appendingPathComponent("pending-v1.json"))
        try store.supersede(intent)
        let history = try store.history(approvalID: first.approvalID)
        XCTAssertEqual(history.count, 1)
        XCTAssertEqual(try XCTUnwrap(history.first).intent, intent)
        XCTAssertEqual(history.first?.status, "superseded")
        // Simulate a crash after durable retirement but before pending-file cleanup.
        try pendingBytes.write(to: directory.appendingPathComponent("pending-v1.json"), options: .atomic)
        let reopened = P116DecisionStore(directory: directory)
        XCTAssertNil(try reopened.pending(approvalID: first.approvalID))
        var replacement = first; replacement.requestVersion += 1; replacement.materialVersionID = "replacement"
        let next = try reopened.prepare(context: replacement, decision: "approve", rationale: "New decision", endpoint: "local", principalID: "operator")
        XCTAssertNotEqual(next.callerRequestID, intent.callerRequestID)
        XCTAssertEqual(try reopened.history(approvalID: first.approvalID).first?.intent, intent)
    }
    func testSharedSavedBytesAndRequiredComponents() throws {
        for vector in try vectors() {
            let verified = try material(vector)
            XCTAssertEqual(verified.bundleSHA256, vector["bundle_sha256"] as! String)
            XCTAssertEqual(verified.manifestBytes, Data((vector["manifest_utf8"] as! String).utf8))
            XCTAssertThrowsError(try P116VerifiedMaterial.verify(manifestBytes: verified.manifestBytes + Data(" ".utf8), bundleSHA256: verified.bundleSHA256, components: verified.components))
            var broken = verified.components; broken["presentation"] = Data("wrong".utf8)
            XCTAssertThrowsError(try P116VerifiedMaterial.verify(manifestBytes: verified.manifestBytes, bundleSHA256: verified.bundleSHA256, components: broken))
            var missing = verified.components; missing.removeValue(forKey: "presentation")
            XCTAssertThrowsError(try P116VerifiedMaterial.verify(manifestBytes: verified.manifestBytes, bundleSHA256: verified.bundleSHA256, components: missing))
        }
    }
    func testLateVersionOneLoadCannotEnableVersionTwo() throws {
        let verified = try material(vectors()[0]); let first = try XCTUnwrap(verified.approvalContext)
        var second = first; second.requestVersion += 1; second.materialVersionID = "new-version"
        var state = P116VerificationState()
        state.observe(first); state.observe(second); state.finishLoading(verified)
        XCTAssertFalse(state.canDecide)
        state.observe(first); state.finishLoading(verified); XCTAssertTrue(state.canDecide)
        state.observe(nil); XCTAssertFalse(state.canDecide)
    }
    func testRestartRetriesCompleteIntentAndNewVersionNeedsFreshDecision() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let context = P116ApprovalContext(approvalID: "approval", runID: "run", requestVersion: 1, bundleSHA256: String(repeating: "a", count: 64), materialVersionID: "material")
        let first = try P116DecisionStore(directory: root).prepare(context: context, decision: "reject", rationale: "Needs a revision", endpoint: "local", principalID: "operator")
        let restarted = P116DecisionStore(directory: root)
        XCTAssertEqual(try restarted.prepare(context: context, decision: "reject", rationale: "Needs a revision", endpoint: "local", principalID: "operator"), first)
        XCTAssertThrowsError(try restarted.prepare(context: context, decision: "reject", rationale: "Different reason", endpoint: "local", principalID: "operator"))
        var second = context; second.requestVersion = 2; second.materialVersionID = "material-2"
        XCTAssertThrowsError(try restarted.prepare(context: second, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator"))
        try restarted.acknowledge(first)
        let next = try restarted.prepare(context: second, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")
        XCTAssertNotEqual(first.callerRequestID, next.callerRequestID); XCTAssertEqual(next.context, second)
    }
    func testOversizedCommentCannotDestroyAnotherSavedRetry() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = P116DecisionStore(directory: root)
        let context = P116ApprovalContext(approvalID: "first", runID: "run", requestVersion: 1, bundleSHA256: String(repeating: "a", count: 64), materialVersionID: "material")
        let saved = try store.prepare(context: context, decision: "approve", rationale: "Reviewed", endpoint: "local", principalID: "operator")
        var other = context; other.approvalID = "other"
        XCTAssertThrowsError(try store.prepare(context: other, decision: "reject", rationale: String(repeating: "a", count: 1024 * 1024), endpoint: "local", principalID: "operator"))
        XCTAssertEqual(try store.pending(approvalID: "first"), saved)
    }
    func testReportsUseTheirDedicatedRead() {
        XCTAssertTrue(P031GraphQLDocuments.reportMetadata.contains("reportMetadata(runId:"))
    }
    func testStrictApprovalCannotUseUnverifiedInlineActions() throws {
        let json = Data("""
        {"id":"approval","runId":"run","stageId":"state_6_implementation_approval","decision":"requested","freshnessState":"live","writePathState":"available","availableActions":["approve","reject"],"presentationContract":"immutable_v1","requestVersion":2,"bundleSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","humanFileVersionId":"material","presentationState":"ready"}
        """.utf8)
        let row = try JSONDecoder().decode(P031ApprovalReadModel.self, from: json)
        let affordance = P085AffordancePresenter.approvalAffordance(for: row)
        XCTAssertNotEqual(affordance.approveAvailability, .actionable)
        XCTAssertNotEqual(affordance.rejectAvailability, .actionable)
    }
    func testLegacyApprovalDisclosesMissingPresentedVersion() throws {
        for decision in ["requested", "granted"] {
            let raw = Data("{\"id\":\"a\",\"runId\":\"r\",\"stageId\":\"s\",\"decision\":\"\(decision)\",\"freshnessState\":\"live\",\"writePathState\":\"available\",\"presentationContract\":\"legacy\"}".utf8)
            let approval = try JSONDecoder().decode(P031ApprovalReadModel.self, from: raw)
            let row = P031ApprovalInboxPresenter.rowPresentation(for: approval, writePathGuideState: .unavailable)
            XCTAssertTrue(row.body.contains("Presented version was not saved"))
            XCTAssertTrue(row.accessibilityLabel.contains("Presented version was not saved"))
            XCTAssertNil(row.presentationContext)
        }
    }
    func testDecisionTransportCarriesVerifiedVersionHashAndCompletePayload() async throws {
        let transport = RecordingTransport(response: Data("""
        {"data":{"approveApproval":{"approval":{"id":"a","runId":"r","stageId":"s","decision":"granted","freshnessState":"live","writePathState":"available"},"journalId":"journal"}}}
        """.utf8))
        let client = P072ApprovalMutationClient(transport: transport)
        _ = try await client.approve(approvalID: "a", idempotencyKey: "11111111-1111-4111-8111-111111111111", requestVersion: 2, bundleSHA256: String(repeating: "a", count: 64), comment: "Exact rationale")
        let captured = transport.last()
        let request = try XCTUnwrap(captured)
        XCTAssertEqual(request.variables["requestVersion"], .int(2))
        XCTAssertEqual(request.variables["bundleSha256"], .string(String(repeating: "a", count: 64)))
        XCTAssertEqual(request.variables["comment"], .string("Exact rationale"))
    }
    func testHumanListDoesNotOpenAnyMaterialAndRemoteURLsAreRejected() async throws {
        let transport = RecordingTransport(response: Data("{\"data\":{\"humanFiles\":[]}}".utf8))
        let rows = try await P116HumanReadClient(transport: transport).list(runID: "run")
        XCTAssertTrue(rows.isEmpty)
        let requests = transport.requests()
        XCTAssertEqual(requests.count, 1)
        XCTAssertEqual(requests.first?.operationName, "P116HumanFiles")
        XCTAssertFalse(requests.first?.document.contains("manifestUtf8") ?? true)
        let endpoint = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:4000")!, bearerToken: "secret")
        XCTAssertThrowsError(try P116ComponentDownload.url(path: "https://example.com/part", endpoint: endpoint))
        XCTAssertThrowsError(try P116ComponentDownload.url(path: "//example.com/human-files/part", endpoint: endpoint))
        XCTAssertEqual(try P116ComponentDownload.url(path: "/human-files/version/components/0", endpoint: endpoint).host, "127.0.0.1")
    }
    func testOrdinaryHumanFileOpensWithoutPresentationFields() async throws {
        let transport = RecordingTransport(response: Data("""
        {"data":{"humanFile":{"versionId":"v","manifestUtf8":null,"bundleSha256":null,"requestVersion":null,"approvalId":null,"contentText":"Result",
        "components":[{"componentId":"0","partId":null,"required":null,"title":"Result","mimeType":"text/plain","sha256":"aa","byteLength":6,"streamUrl":"/human-files/v/components/0"}]}}}
        """.utf8))
        let detail = try await P116HumanReadClient(transport: transport).open(versionID: "v")
        XCTAssertEqual(detail.contentText, "Result")
        XCTAssertEqual(detail.components.map(\.partId), [nil])
    }
    func testDecisionHistoryRetainsTheSelectedVersionAndExplainsLegacyBytes() async throws {
        let response = Data("""
        {"data":{"approvalHistory":[
        {"id":"strict","runId":"run","stageId":"gate","decision":"granted","comment":"Reviewed version 2","decidedAt":"2026-12-10T12:00:00Z","presentationContract":"immutable_v1","requestVersion":2,"bundleSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","humanFileVersionId":"v2","presentationState":"ready"},
        {"id":"legacy","runId":"run","stageId":"legacy_gate","decision":"rejected","comment":"Historical decision","decidedAt":"2026-12-09T12:00:00Z","presentationContract":"legacy","presentationState":"legacy"}
        ]}}
        """.utf8)
        let transport = RecordingTransport(response: response)
        let history = try await P116HumanReadClient(transport: transport).history(runID: "run")
        XCTAssertEqual(history[0].context?.requestVersion, 2)
        XCTAssertEqual(history[0].context?.materialVersionID, "v2")
        XCTAssertEqual(history[0].title, "Approved")
        XCTAssertEqual(history[1].materialLabel, "Presented version was not saved.")
        XCTAssertNil(history[1].context)
        XCTAssertFalse(transport.last()?.document.contains("manifestUtf8") ?? true)
    }
    func testAcknowledgementIsIdempotentAndCannotClearANewerAttempt() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = P116DecisionStore(directory: root)
        var context = P116ApprovalContext(approvalID: "approval", runID: "run", requestVersion: 1, bundleSHA256: String(repeating: "a", count: 64), materialVersionID: "material")
        let first = try store.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")
        try store.acknowledge(first)
        XCTAssertNoThrow(try store.acknowledge(first))
        context.requestVersion = 2
        let second = try store.prepare(context: context, decision: "approve", rationale: nil, endpoint: "local", principalID: "operator")
        XCTAssertThrowsError(try store.acknowledge(first))
        XCTAssertEqual(try store.pending(approvalID: "approval"), second)
    }
    func testDownloadedMaterialIsDecidableOnlyWhenManifestAndEveryRequiredPartMatch() async throws {
        let source = try material(vectors()[1])
        let context = try XCTUnwrap(source.approvalContext)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let last = source.manifest.parts.count - 1
        for change in ["none", "manifest", "body", "missing part", "optional part"] {
            var bodies: [String: Data] = [:]
            var parts: [[String: Any]] = []
            for (index, part) in source.manifest.parts.enumerated() {
                let path = "/human-files/\(context.materialVersionID)/components/\(index)"
                let body = try XCTUnwrap(source.components[part.id])
                bodies[path] = change == "body" && index == last ? Data(repeating: 0x78, count: body.count) : body
                if change == "missing part" && index == last { continue }
                parts.append(["componentId": "\(index)", "partId": part.id, "required": !(change == "optional part" && index == last), "title": part.name,
                              "mimeType": part.mimeType, "sha256": part.sha256, "byteLength": part.length, "streamUrl": path])
            }
            let server = try await P116ComponentServer.start(bodies)
            defer { server.stop() }
            let file: [String: Any] = ["versionId": context.materialVersionID, "manifestUtf8": String(decoding: source.manifestBytes, as: UTF8.self) + (change == "manifest" ? " " : ""),
                                       "bundleSha256": source.bundleSHA256, "requestVersion": context.requestVersion, "approvalId": context.approvalID, "components": parts]
            let transport = ScriptedTransport()
            transport.responses["P116HumanFile"] = String(decoding: try JSONSerialization.data(withJSONObject: ["data": ["humanFile": file]]), as: UTF8.self)
            let endpoint = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:\(server.port)")!, bearerToken: "fixture")
            let model = P116HumanMaterialsModel(endpoint: endpoint, decisions: P116DecisionStore(directory: directory), graphQLTransport: transport)
            model.observe(runID: context.runID, rows: [row(context)], fresh: true)
            await model.openApproval(context)
            XCTAssertEqual(model.canDecide(context, action: "approve"), change == "none", "\(change): \(model.materialError ?? "")")
            XCTAssertEqual(model.displayedText, change == "none" ? source.text : nil, change)
        }
    }
    func testUnsupportedPlaybackCannotBecomeActionableByContainingUTF8() throws {
        let vector = try vectors()[0]
        var json = try JSONSerialization.jsonObject(with: Data((vector["manifest_utf8"] as! String).utf8)) as! [String: Any]
        var parts = json["parts"] as! [[String: Any]]; parts[0]["mime_type"] = "video/mp4"; json["parts"] = parts
        let bytes = try JSONSerialization.data(withJSONObject: json)
        let bodies = Dictionary(uniqueKeysWithValues: (vector["components"] as! [[String: Any]]).map { ($0["id"] as! String, Data(($0["utf8"] as! String).utf8)) })
        let material = try P116VerifiedMaterial.verify(manifestBytes: bytes, bundleSHA256: P116VerifiedMaterial.digest(bytes), components: bodies)
        XCTAssertNil(material.text)
    }

    @MainActor private final class ScriptedTransport: P031GraphQLReadTransport {
        var responses: [String: String] = [:]
        var identity: P116LoadLatch<Data>?
        var files: P116LoadLatch<Data>?
        var dashboardRuns: P116LoadLatch<Data>?
        private(set) var requests: [P031GraphQLReadRequest] = []

        func send(_ request: P031GraphQLReadRequest) async throws -> Data {
            requests.append(request)
            if request.operationName == "P031RunsHome", let dashboardRuns {
                self.dashboardRuns = nil
                return try await dashboardRuns.load()
            }
            if request.operationName == "P116HumanFiles", let files {
                self.files = nil
                return try await files.load()
            }
            if request.operationName == "P116ApprovalIdentity", let identity { return try await identity.load() }
            guard let response = responses[request.operationName] else { throw P116PresentationError.unavailable }
            return Data(response.utf8)
        }
    }

    @MainActor private final class RecordingTransport: P031GraphQLReadTransport {
        let response: Data
        private var captured: [P031GraphQLReadRequest] = []
        init(response: Data) { self.response = response }
        func send(_ request: P031GraphQLReadRequest) async throws -> Data { captured.append(request); return response }
        func last() -> P031GraphQLReadRequest? { captured.last }
        func requests() -> [P031GraphQLReadRequest] { captured }
    }
}

/// A packaged daemon stand-in: this process, one real loopback listener and a discovery record.
@MainActor
private final class P116PackagedDaemonFixture {
    let directory: URL
    private var listeners: [Int32] = []

    init() throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
    }
    func close() {
        listeners.forEach { Darwin.close($0) }
        try? FileManager.default.removeItem(at: directory)
    }
    /// Publishes a restart on a fresh port; every call is a new daemon to the client.
    func restart() throws -> P116DecisionDestination { try publish(port: listen()) }

    func publish(port: Int) throws -> P116DecisionDestination {
        let record = directory.appendingPathComponent("daemon-endpoint.json")
        try JSONEncoder().encode(["pid": Int(getpid()), "port": port]).write(to: record, options: .atomic)
        let endpoint = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:\(port)")!, bearerToken: "fixture")
        return P116DecisionDestination(endpoint: endpoint, record: record, isLiveDaemonPID: { $0 == getpid() })
    }
    func listen() throws -> Int {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        var size = socklen_t(MemoryLayout<sockaddr_in>.size)
        let listening = withUnsafeMutablePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fd, $0, size) == 0 && Darwin.listen(fd, 1) == 0 && getsockname(fd, $0, &size) == 0
            }
        }
        guard listening else { Darwin.close(fd); throw POSIXError(.EIO) }
        listeners.append(fd)
        return Int(UInt16(bigEndian: address.sin_port))
    }
    func closeListeners() { listeners.forEach { Darwin.close($0) }; listeners = [] }
}

/// Serves component bodies the way the daemon does: one authenticated GET per connection.
private final class P116ComponentServer: @unchecked Sendable {
    private let listener: NWListener
    var port: UInt16 { listener.port?.rawValue ?? 0 }

    private init(_ listener: NWListener) { self.listener = listener }
    func stop() { listener.cancel() }

    static func start(_ bodies: [String: Data]) async throws -> P116ComponentServer {
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        let listener = try NWListener(using: parameters)
        listener.newConnectionHandler = { connection in
            connection.start(queue: .global())
            connection.receive(minimumIncompleteLength: 1, maximumLength: 16_384) { data, _, _, _ in
                let request = String(decoding: data ?? Data(), as: UTF8.self)
                let path = request.split(separator: " ").dropFirst().first.map(String.init) ?? ""
                let body = request.contains("Authorization: Bearer fixture") ? bodies[path] : nil
                let head = "HTTP/1.1 \(body == nil ? "404 Not Found" : "200 OK")\r\nContent-Length: \(body?.count ?? 0)\r\nConnection: close\r\n\r\n"
                connection.send(content: Data(head.utf8) + (body ?? Data()), completion: .contentProcessed { _ in connection.cancel() })
            }
        }
        try await withCheckedThrowingContinuation { (ready: CheckedContinuation<Void, Error>) in
            listener.stateUpdateHandler = { state in
                switch state {
                case .ready: listener.stateUpdateHandler = nil; ready.resume()
                case .failed(let error): listener.stateUpdateHandler = nil; ready.resume(throwing: error)
                default: break
                }
            }
            listener.start(queue: .global())
        }
        return P116ComponentServer(listener)
    }
}

@MainActor
private final class P116LoadLatch<Value> {
    private var started = false
    private var waiter: CheckedContinuation<Void, Never>?
    private var loadContinuation: CheckedContinuation<Value, Error>?
    func load() async throws -> Value {
        started = true; waiter?.resume(); waiter = nil
        return try await withCheckedThrowingContinuation { loadContinuation = $0 }
    }
    func waitUntilStarted() async {
        if started { return }
        await withCheckedContinuation { waiter = $0 }
    }
    func finish(_ value: Value) { loadContinuation?.resume(returning: value); loadContinuation = nil }
    func fail() { loadContinuation?.resume(throwing: P116PresentationError.unavailable); loadContinuation = nil }
}


nonisolated private final class P116DirectorySyncRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var successfulPaths: [String] = []
    private var failOnceAt: String?
    private let retainedFile: URL?

    init(failOnceAt: URL? = nil, retainDirectoryWith retainedFile: URL? = nil) {
        self.failOnceAt = failOnceAt?.resolvingSymlinksInPath().path
        self.retainedFile = retainedFile
    }

    var paths: [String] { lock.withLock { successfulPaths } }

    func sync(_ url: URL) throws {
        try lock.withLock {
            let path = url.resolvingSymlinksInPath().path
            if failOnceAt == path {
                failOnceAt = nil
                if let retainedFile { try Data().write(to: retainedFile) }
                throw CocoaError(.fileWriteUnknown)
            }
            try P116DecisionStore.synchronizeDirectory(url)
            successfulPaths.append(path)
        }
    }
}

private final class P116HealthURLProtocol: URLProtocol, @unchecked Sendable {
    private static let lock = NSLock()
    private nonisolated(unsafe) static var failed = Set<Int>()
    private nonisolated(unsafe) static var states: [Int: String] = [:]
    private nonisolated(unsafe) static var observed: [Int] = []
    private nonisolated(unsafe) static var snapshotSequence = false
    static var ports: [Int] { lock.withLock { observed } }
    static func reset() { lock.withLock { failed = []; states = [:]; observed = []; snapshotSequence = false } }
    static func useSnapshotSequence() { lock.withLock { snapshotSequence = true } }
    static func fail(port: Int) { _ = lock.withLock { failed.insert(port) } }
    static func restore(port: Int, state: String) { lock.withLock { failed.remove(port); states[port] = state } }
    override class func canInit(with request: URLRequest) -> Bool { request.url?.path == "/graphql" }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let port = request.url!.port!
        let (failed, state, sequence) = Self.lock.withLock { () -> (Bool, String, Int) in
            Self.observed.append(port)
            return (Self.failed.contains(port), Self.states[port] ?? "ready", Self.snapshotSequence ? Self.observed.count : 0)
        }
        if failed { client?.urlProtocol(self, didFailWithError: URLError(.cannotConnectToHost)); return }
        var requestData = request.httpBody ?? Data()
        if requestData.isEmpty, let stream = request.httpBodyStream {
            stream.open()
            defer { stream.close() }
            var bytes = [UInt8](repeating: 0, count: 4096)
            while true {
                let size = stream.read(&bytes, maxLength: bytes.count)
                guard size > 0 else { break }
                requestData.append(contentsOf: bytes.prefix(size))
            }
        }
        let body = (try? JSONSerialization.jsonObject(with: requestData)) as? [String: Any]
        let query = body?["query"] as? String ?? ""
        let payload: [String: Any]
        if query.contains("schedulerHealthSummary") {
            payload = ["schedulerHealthSummary": NSNull(),
                       "activeExecutionCountsByProvider": [["providerFamily": "codex", "activeCount": port == 49101 ? 1 : 2]],
                       "queuedBackpressuredCountsByProviderAndReason": []]
        } else {
            var status: [String: Any] = ["state": state, "schema_version": 147, "binary_schema_version": 147,
                "build_sha": String(port), "last_state_change_at": "2026-12-11T00:00:00Z", "restart_count_since_boot": 0, "pid": port + sequence]
            if state == "failed" { status["failure"] = ["kind": "migration_failed", "detail": "fixture migration failed", "since": "2026-12-11T00:00:00Z", "backup_path": "/fixture/last-good"] }
            payload = ["daemonStatus": ["json": String(data: try! JSONSerialization.data(withJSONObject: status), encoding: .utf8)!]]
        }
        let data = try! JSONSerialization.data(withJSONObject: ["data": payload])
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: data)
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

nonisolated private final class P116DashboardSubscriptions: P031GraphQLSubscriptionTransport, @unchecked Sendable {
    private struct Entry {
        let phase: Int
        let key: String
        let continuation: AsyncThrowingStream<Data, Error>.Continuation
        var active: Bool
    }
    private let lock=NSLock()
    private var entries:[UUID:Entry]=[:]
    private var terminated=Set<UUID>()
    private var phase=0
    private var closed=false
    func usePhase(_ value:Int) { lock.withLock { phase=value } }
    func subscribe(_ request:P031GraphQLReadRequest)->AsyncThrowingStream<Data,Error> {
        let token=UUID();let phase=lock.withLock { self.phase }
        return AsyncThrowingStream { continuation in
            let task=Task { @MainActor in
                guard !Task.isCancelled else { continuation.finish();return }
                let runID:String
                if case .string(let value)?=request.variables["runId"] {runID=value}else{runID="*"}
                let key=request.operationName+":"+runID
                let stopped=self.lock.withLock {
                    let stopped=self.closed || self.terminated.contains(token)
                    self.entries[token]=Entry(phase:phase,key:key,continuation:continuation,active:!stopped)
                    return stopped
                }
                if stopped {continuation.finish()}
            }
            continuation.onTermination={_ in
                task.cancel()
                self.lock.withLock { _=self.terminated.insert(token);self.entries[token]?.active=false }
            }
        }
    }
    func contains(runID:String?,phase:Int?=nil)->Bool { activeCount(phase:phase,runID:runID)>0 }
    func activeCount(phase:Int?,runID:String?)->Int {
        lock.withLock { entries.values.filter{$0.phase==(phase ?? self.phase) && $0.key=="P031RunStatusChanged:"+(runID ?? "*") && $0.active}.count }
    }
    func registrationCount(phase:Int,runID:String?)->Int {
        lock.withLock { entries.values.filter{$0.phase==phase && $0.key=="P031RunStatusChanged:"+(runID ?? "*")}.count }
    }
    func yield(phase:Int,runID:String?) {
        let targets=lock.withLock { entries.values.filter{$0.phase==phase && $0.key=="P031RunStatusChanged:"+(runID ?? "*")}.map(\.continuation) }
        let data=Data(#"{"data":{"runStatusChanged":{"id":"retained-run","status":"running","freshnessState":"live"}}}"#.utf8)
        for continuation in targets {continuation.yield(data)}
    }
    func yieldAllRuns() { yield(phase:lock.withLock{phase},runID:nil) }
    func failSelectedRun() {
        let targets=lock.withLock { entries.values.filter{$0.phase==phase && $0.key=="P031RunStatusChanged:retained-run"}.map(\.continuation) }
        for continuation in targets {continuation.finish(throwing:URLError(.networkConnectionLost))}
    }
    func finish(phase:Int) {
        let targets=lock.withLock { entries.values.filter{$0.phase==phase && $0.key.hasPrefix("P031RunStatusChanged:")}.map(\.continuation) }
        for continuation in targets {continuation.finish()}
    }
    func finishAll() {
        let targets=lock.withLock {closed=true;return entries.values.map(\.continuation)}
        for continuation in targets {continuation.finish()}
    }
}
