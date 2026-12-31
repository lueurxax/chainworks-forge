import Darwin
import Foundation
import XCTest
@testable import Chainworks_Forge

@MainActor
final class Proposal116DaemonPortRecoveryTests: XCTestCase {
    @MainActor private final class LostResponse: P031GraphQLReadTransport {
        let wire: P031URLSessionGraphQLReadTransport
        var committedJournal: String?
        private(set) var operations: [String] = []

        init(_ endpoint: DaemonClientEndpoint) {
            wire = P031URLSessionGraphQLReadTransport(endpoint: endpoint)
        }

        func send(_ request: P031GraphQLReadRequest) async throws -> Data {
            operations.append(request.operationName)
            let response = try await wire.send(request)
            guard request.operationName == "P072ApproveApproval" else { return response }
            let json = try JSONSerialization.jsonObject(with: response) as? [String: Any]
            let data = json?["data"] as? [String: Any]
            let accepted = data?["approveApproval"] as? [String: Any]
            committedJournal = accepted?["journalId"] as? String
            throw URLError(.networkConnectionLost)
        }
    }

    private func stop(_ process: Process) {
        if process.isRunning { kill(process.processIdentifier, SIGKILL) }
        process.waitUntilExit()
    }

    func testRealSavedSwiftDecisionFollowsTheRestartedDaemonToAnotherPort() async throws {
        guard let source = ProcessInfo.processInfo.environment["CHAINWORKS_P116_SWIFT_FIXTURE"] else {
            throw XCTSkip("The proposal-116 gate supplies the isolated Rust process fixture.")
        }
        let replayNonce = try XCTUnwrap(ProcessInfo.processInfo.environment["CHAINWORKS_P116_SWIFT_REPLAY_NONCE"])
        XCTAssertFalse(replayNonce.isEmpty)
        let seed = URL(fileURLWithPath: source)
        let fm = FileManager.default
        let root = URL(fileURLWithPath: "/tmp").appendingPathComponent("p116s-" + UUID().uuidString.prefix(12))
        try fm.createDirectory(at: root, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        defer { try? fm.removeItem(at: root) }
        let support = root.appendingPathComponent("chainworks-test-app-support")
        // The exported support directory holds the object root of the same PostgreSQL store.
        try fm.copyItem(at: seed.appendingPathComponent("chainworks-test-app-support"), to: support)
        // The test launcher accepts only a private profile that lies next to its principals.
        let profile = root.appendingPathComponent("isolated-postgres.json")
        try fm.copyItem(at: seed.appendingPathComponent("isolated-postgres.json"), to: profile)
        try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: profile.path)
        let context = try JSONDecoder().decode(P116ApprovalContext.self, from: Data(contentsOf: seed.appendingPathComponent("context.json")))
        let seedContext = try JSONSerialization.jsonObject(with: Data(contentsOf: seed.appendingPathComponent("context.json"))) as! [String: Any]
        let previewID = try XCTUnwrap(seedContext["previewArtifactID"] as? String)
        let previewText = try XCTUnwrap(seedContext["previewText"] as? String)
        XCTAssertEqual(previewText, "Accepted score_lift_backlog\n")
        let renderedPreviewText = "Accepted score_lift_backlog"
        let token = UUID().uuidString
        let principal = root.appendingPathComponent("principals.json")
        let principals: [String: Any] = ["schema_version": 3, "principals": [[
            "id": "p116-fixture-operator", "token": token, "class": "operator",
            "surface_policies": ["graphql": ["allow_queries": true, "allow_subscriptions": true,
                                             "allowed_mutations": ["approveApproval"]]]
        ]]]
        try JSONSerialization.data(withJSONObject: principals).write(to: principal)
        try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: principal.path)
        let record = support.appendingPathComponent("daemon-endpoint.json")
        func discover() -> P116DecisionDestination {
            let url = (try? DaemonEndpointFile.baseURL(at: record)) ?? URL(string: "http://127.0.0.1:0")!
            return P116DecisionDestination(endpoint: DaemonClientEndpoint(baseURL: url, bearerToken: token), record: record)
        }
        func launch(readOnly: Bool = false) async throws -> Process {
            let process = Process()
            process.executableURL = seed.appendingPathComponent("chainworks-forge-daemon")
            process.currentDirectoryURL = root
            process.standardInput = FileHandle.nullDevice
            process.standardOutput = FileHandle.nullDevice
            process.standardError = FileHandle.nullDevice
            process.environment = ["PATH": "/usr/bin:/bin", "MODE": "test", "HOME": root.path, "TMPDIR": root.path,
                                   // Both daemons must open the same gate-owned PostgreSQL store.
                                   "CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG": profile.path, "CHAINWORKS_TEST_TRANSPORT": "dev",
                                   "GRAPHQL_ADDR": "127.0.0.1:0",
                                   "CHAINWORKS_AUTH_PRINCIPALS_PATH": principal.path, "CHAINWORKS_META_ROOT": root.appendingPathComponent("meta").path,
                                   "AGENT_CATALOG_PATH": seed.appendingPathComponent("agents/agents.yaml").path,
                                   "STEWARD_CONFIG_PATH": seed.appendingPathComponent("steward/steward_config.yaml").path,
                                   "CHAINWORKS_XCODE_BROKER_DISABLED": "1"]
            if readOnly { process.environment?["CHAINWORKS_BOUNDARY_POLICY"] = "read_only_safe_mode" }
            try process.run()
            let clock = ContinuousClock()
            let deadline = clock.now.advanced(by: .seconds(90))
            do {
                while process.isRunning, clock.now < deadline {
                    let target = discover()
                    if target.daemonPID == process.processIdentifier {
                        let client = P116HumanReadClient(transport: P031URLSessionGraphQLReadTransport(endpoint: target.endpoint))
                        if (try? await client.identity())?.operatorPrincipalId == "p116-fixture-operator" { return process }
                    }
                    try await Task.sleep(for: .milliseconds(50))
                }
                throw P116PresentationError.unavailable
            } catch {
                stop(process)
                throw error
            }
        }

        let readOnlyDaemon = try await launch(readOnly: true)
        do {
            defer { stop(readOnlyDaemon) }
            let reads = LostResponse(discover().endpoint)
            let store = P116DecisionStore(directory: root.appendingPathComponent("read-only-decisions"), durabilityRoot: root)
            let model = P116HumanMaterialsModel(endpoint: nil, decisions: store,
                                                packaged: P116OperatorConnection(discover: discover, transport: { _ in reads }))
            let dashboard = P031ThinReadDashboardModel.bootstrap(connection: P116OperatorConnection(discover: discover))
            await dashboard.refreshAll()
            let detail = try XCTUnwrap(dashboard.runDetail)
            XCTAssertNil(detail.errorDescription)
            let row = try XCTUnwrap(detail.approvalRows.first { $0.approvalID == context.approvalID })
            XCTAssertEqual(row.presentationContext, context)
            XCTAssertTrue(row.presentationActions.isEmpty)
            model.observe(runID: context.runID, rows: [row], fresh: detail.errorDescription == nil)
            await model.openApproval(context)
            let opened = try XCTUnwrap(model.viewedApproval)
            XCTAssertEqual(opened.approvalContext, context)
            XCTAssertEqual(model.displayedText, opened.text)
            XCTAssertTrue(opened.text?.contains(previewText.trimmingCharacters(in: .whitespacesAndNewlines)) == true)
            await model.loadList(runID: context.runID)
            let file = try XCTUnwrap(model.files.first { $0.versionId == context.materialVersionID })
            await model.openFile(file)
            XCTAssertNil(model.materialError)
            XCTAssertEqual(model.viewedApproval?.manifestBytes, opened.manifestBytes)
            XCTAssertEqual(model.viewedApproval?.components, opened.components)
            XCTAssertEqual(model.displayedText, opened.text)
            XCTAssertEqual(reads.operations.filter { $0 == "P116HumanFile" }.count, 2)
            let before = reads.operations
            for action in ["approve", "reject"] {
                XCTAssertFalse(model.canDecide(context, action: action))
                let sent = await model.decide(context, action: action, rationale: "Read-only")
                XCTAssertFalse(sent)
            }
            XCTAssertEqual(reads.operations, before)
            XCTAssertNil(try store.pending(approvalID: context.approvalID))
        }

        let first = try await launch()
        var active: Process? = first
        defer { if let active { stop(active) } }
        let original = discover()
        let connection = P116OperatorConnection(discover: discover)
        let dashboard = P031ThinReadDashboardModel.bootstrap(connection: connection)
        let health = DaemonStatusViewModel.bootstrap(connection: connection)
        let scheduler = SchedulerHealthViewModel.bootstrap(connection: connection)
        await dashboard.refreshAll()
        await health.startSnapshotPlusSubscribe(startupRetryDelays: [])
        await scheduler.refresh()
        assertDaemonAnswered(scheduler, "before restart")
        XCTAssertEqual(dashboard.selectedRunID, context.runID)
        XCTAssertEqual(dashboard.runDetail?.runID, context.runID)
        XCTAssertNil(dashboard.runDetail?.errorDescription)
        let originalPreview = await dashboard.loadArtifactPreview(artifactID: previewID)
        XCTAssertEqual(originalPreview?.preparedPreview?.content, renderedPreviewText)
        let loss = LostResponse(original.endpoint)
        let saved = root.appendingPathComponent("decisions")
        let store = P116DecisionStore(directory: saved, durabilityRoot: root)
        let initial = P116HumanMaterialsModel(endpoint: nil, decisions: store, packaged: P116OperatorConnection(discover: discover, transport: { _ in loss }))
        let originalIdentity = try await P116HumanReadClient(transport: P031URLSessionGraphQLReadTransport(endpoint: original.endpoint)).identity()
        let row = P031ApprovalReadModel(id: context.approvalID, runID: context.runID, stageID: "state_6_implementation_approval", decision: "requested", freshnessState: .live, disabledReasonCode: nil, writePathState: .available, diagnosticID: nil, serverDebugDetail: nil, availableActions: ["approve"], presentationContract: "immutable_v1", requestVersion: context.requestVersion, bundleSHA256: context.bundleSHA256, humanFileVersionID: context.materialVersionID, presentationState: "ready")
        initial.observe(runID: context.runID, rows: [P031ApprovalInboxPresenter.rowPresentation(for: row, writePathGuideState: .unavailable)], fresh: true)
        await initial.openApproval(context)
        XCTAssertTrue(initial.canDecide(context, action: "approve"), initial.materialError ?? "waiting for material")
        let observedAcceptance = await initial.decide(context, action: "approve", rationale: nil)
        XCTAssertFalse(observedAcceptance)
        let committed = loss.committedJournal
        let journal = try XCTUnwrap(committed)
        let intent = try XCTUnwrap(store.pending(approvalID: context.approvalID))
        XCTAssertEqual(intent.endpoint, originalIdentity.storeBinding)
        await dashboard.refreshAll()
        let lastSuccessfulRows = try XCTUnwrap(dashboard.runsHome).rows.map(\.runID)
        let lastSuccessfulDetail = try XCTUnwrap(dashboard.runDetail)
        XCTAssertNil(dashboard.runsHome?.errorDescription)
        XCTAssertNil(lastSuccessfulDetail.errorDescription)
        XCTAssertEqual(lastSuccessfulRows, [context.runID])
        XCTAssertEqual(lastSuccessfulDetail.runID, context.runID)
        print("P116_DASHBOARD_LAST_SUCCESS selectedRunPresent=true detailPresent=true rowsPresent=true")
        stop(first)
        active = nil
        await dashboard.refreshAll()
        XCTAssertEqual(dashboard.selectedRunID, context.runID, "Failed discovery must preserve the selected Run until a successful refresh")
        XCTAssertEqual(dashboard.runDetail?.runID, context.runID)
        XCTAssertTrue(dashboard.runsHome?.rows.contains { $0.runID == context.runID } == true)
        XCTAssertEqual(dashboard.runsHome?.rows.map(\.runID), lastSuccessfulRows)
        XCTAssertEqual(dashboard.runDetail?.title, lastSuccessfulDetail.title)
        XCTAssertNotNil(dashboard.runsHome?.errorDescription)
        let originalPort = try XCTUnwrap(original.endpoint.baseURL.port)
        let reservation = socket(AF_INET, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(reservation, 0)
        defer { close(reservation) }
        var reuse: Int32 = 1
        XCTAssertEqual(setsockopt(reservation, SOL_SOCKET, SO_REUSEADDR, &reuse, socklen_t(MemoryLayout<Int32>.size)), 0)
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = in_port_t(originalPort).bigEndian
        address.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
        let reserved = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(reservation, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        XCTAssertEqual(reserved, 0, "Reserve the original listener port until restart has bound another port")
        XCTAssertEqual(listen(reservation, 1), 0)
        active = try await launch()
        let restarted = discover()
        XCTAssertNotEqual(original.endpoint.baseURL, restarted.endpoint.baseURL)
        let restartedIdentity = try await P116HumanReadClient(transport: P031URLSessionGraphQLReadTransport(endpoint: restarted.endpoint)).identity()
        XCTAssertEqual(originalIdentity, restartedIdentity)
        let restored = P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: saved, durabilityRoot: root),
                                               packaged: P116OperatorConnection(discover: discover))
        restored.observe(runID: context.runID, rows: [], fresh: true)
        let recovered = await restored.retry(intent)
        XCTAssertTrue(recovered, restored.decisionError ?? "retry failed")
        XCTAssertNil(try store.pending(approvalID: context.approvalID))
        // HumanFilesView retries the saved intent, then awaits this retained
        // production dashboard refresh before reloading the current material.
        await dashboard.refreshAll()
        await health.refresh()
        await scheduler.refresh()
        XCTAssertEqual(dashboard.selectedRunID, context.runID)
        XCTAssertEqual(dashboard.runDetail?.runID, context.runID)
        XCTAssertNil(dashboard.runsHome?.errorDescription)
        XCTAssertNil(dashboard.runDetail?.errorDescription)
        XCTAssertEqual(health.status?.pid, Int(active!.processIdentifier))
        XCTAssertNil(health.lastError)
        if health.subscriptionError != nil {
            XCTAssertTrue(health.shouldDisplayBanner, "A current healthy snapshot must not hide an unavailable live feed")
        }
        assertDaemonAnswered(scheduler, "from current B after the port changes")
        let workbench = RunsWorkbenchPresentationModel()
        workbench.populate(daemon: dashboard.daemonLifecycle, scheduler: scheduler.readback)
        if scheduler.readback?.health == nil {
            XCTAssertEqual(workbench.freshnessAndHealth?.isReadinessDeferred, true)
            XCTAssertEqual(workbench.freshnessAndHealth?.isSystemReady, false)
        }
        // A refresh does not read machine artifacts. They load when Stages or Timeline opens.
        let machineArtifacts = await dashboard.loadMachineArtifacts(context.runID, section: .stages)
        XCTAssertTrue(machineArtifacts?.contains { $0.artifactID == previewID } == true)
        let recoveredPreview = await dashboard.loadArtifactPreview(artifactID: previewID)
        XCTAssertEqual(recoveredPreview?.preparedPreview?.content, renderedPreviewText)
        await restored.loadHistory(runID: context.runID)
        XCTAssertEqual(restored.historyStatus, .loaded)
        XCTAssertTrue(restored.decisionHistory.contains { $0.id == context.approvalID })
        await restored.loadDiagnostic(runID: context.runID)
        XCTAssertEqual(restored.diagnosticStatus, .loaded)
        XCTAssertNotNil(restored.diagnostic?.formedAt)
        let wire = P072ApprovalMutationClient(transport: P031URLSessionGraphQLReadTransport(endpoint: restarted.endpoint))
        let receipt = try await wire.approve(approvalID: context.approvalID, idempotencyKey: intent.callerRequestID,
                                             requestVersion: context.requestVersion, bundleSHA256: context.bundleSHA256)
        XCTAssertEqual(receipt.journalID, journal)
        try Data("verified:\(replayNonce)".utf8).write(to: seed.appendingPathComponent("swift-replay-receipt"), options: .atomic)
        print("P116_SWIFT_PROCESS_REPLAY originalJournalRecovered=true portChanged=true savedCommandAcknowledged=true currentHistoryAndDiagnosticRecovered=true")
    }

    /// The daemon does not expose the scheduler readback yet (see the query contract
    /// reference). Its refusal still shows that the client reached a live daemon:
    /// a client left on the old port gets a transport error instead.
    private func assertDaemonAnswered(_ scheduler: SchedulerHealthViewModel, _ moment: String, line: UInt = #line) {
        if scheduler.readback != nil { XCTAssertNil(scheduler.lastError, moment, line: line); return }
        guard case .graphqlErrors(let messages)? = scheduler.lastError else {
            return XCTFail("No daemon answered the retained scheduler \(moment): \(String(describing: scheduler.lastError))", line: line)
        }
        XCTAssertTrue(messages.allSatisfy { $0.hasPrefix("Unknown field") }, "\(moment): \(messages)", line: line)
    }
}
