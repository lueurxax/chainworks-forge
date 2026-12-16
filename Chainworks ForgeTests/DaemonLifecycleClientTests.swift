import Foundation
import Testing
@testable import Chainworks_Forge

@Suite(.serialized)
@MainActor
struct DaemonLifecycleClientTests {
    private func decodeStatus(
        _ state: String, schemaVersion: Int = 14, binarySchemaVersion: Int = 14,
        buildSha: String = "abc123", startedAt: String? = "2026-04-18T10:00:00Z",
        lastStateChangeAt: String = "2026-04-18T10:00:00Z", pid: Int = 42831, extra: String = ""
    ) throws -> DaemonStatus {
        let started = startedAt.map { "\"\($0)\"" } ?? "null", tail = extra.isEmpty ? "" : ",\(extra)"
        let json = #"{"state":"\#(state)","schema_version":\#(schemaVersion),"binary_schema_version":\#(binarySchemaVersion),"build_sha":"\#(buildSha)","started_at":\#(started),"last_state_change_at":"\#(lastStateChangeAt)","restart_count_since_boot":0,"pid":\#(pid)\#(tail)}"#
        return try decodeJSON(DaemonStatus.self, json, decoder: daemonJSONDecoder())
    }

    private func makeViewModel(url: String, timeout: TimeInterval? = nil, protocolClasses: [AnyClass]? = nil) -> DaemonStatusViewModel {
        let config = URLSessionConfiguration.ephemeral
        if let timeout { config.timeoutIntervalForRequest = timeout; config.timeoutIntervalForResource = timeout }
        if let protocolClasses { config.protocolClasses = protocolClasses }
        return DaemonStatusViewModel(client: DaemonLifecycleClient(endpoint: DaemonClientEndpoint(baseURL: URL(string: url)!, bearerToken: "test"), urlSession: URLSession(configuration: config)))
    }

    private func withPortFile(_ content: String?, _ body: (URL) throws -> Void) throws {
        try withTemporaryDirectory(prefix: "daemon-port") { tmp in
            let file = tmp.appendingPathComponent(content == nil ? "absent.port" : "daemon.port")
            if let content { try Data(content.utf8).write(to: file) }
            try body(file)
        }
    }

    private func runBootstrap(responses: [(status: Int, body: Data)]) async -> DaemonStatusViewModel {
        DaemonStartupSequenceURLProtocol.configure(responses: responses)
        let vm = makeViewModel(url: "http://127.0.0.1:4000", protocolClasses: [DaemonStartupSequenceURLProtocol.self])
        await vm.startSnapshotPlusSubscribe(startupRetryDelays: [.zero])
        return vm
    }

    private var readyEnvelopeData: Data {
        Data(#"{"data":{"daemonStatus":{"json":"{\"state\":\"ready\",\"schema_version\":95,\"binary_schema_version\":95,\"build_sha\":\"test\",\"last_state_change_at\":\"2026-07-25T10:00:00Z\",\"restart_count_since_boot\":0,\"pid\":42}"}}}"#.utf8)
    }

    // MARK: - Wire decoding

    @Test func `DaemonStatus decodes ready snapshot from health json`() throws {
        let s = try decodeStatus("ready")
        #expect(s.state == .ready && s.schemaVersion == 14 && s.buildSha == "abc123" && s.degraded.isEmpty && s.failure == nil)
    }

    @Test func `DaemonStatus decodes xcode broker health snapshot when reported`() throws {
        let broker = #""xcode_broker_health":{"state":"degraded","pool_id":"host-user-xcode","active_leases":8,"queued_leases":2,"max_active_leases":8,"max_queued_leases":16,"broker_disabled":false,"backend_available":true,"observation_persistence_failures":3,"stale_lease_count":1,"backend_session_count":2,"helper_cleanup_reaped_leases_total":4,"reason_code":"xcode_observation_persist_failed","can_acquire_new_xcode_leases":false,"active_lease_count":8,"initialize_queue_depth":2,"last_transition_at":"2026-04-18T10:01:00Z","operator_message":"Xcode broker degraded: observation persistence failures"}"#
        let h = try #require(try decodeStatus("ready", extra: broker).xcodeBrokerHealth)
        #expect(h.state == .degraded && h.poolID == "host-user-xcode" && h.activeLeases == 8 && h.queuedLeases == 2 && h.maxActiveLeases == 8 && h.maxQueuedLeases == 16)
        #expect(!h.brokerDisabled && h.backendAvailable && h.observationPersistenceFailures == 3 && h.staleLeaseCount == 1 && h.backendSessionCount == 2 && h.helperCleanupReapedLeasesTotal == 4)
        #expect(h.reasonCode == "xcode_observation_persist_failed" && !h.canAcquireNewXcodeLeases && h.activeLeaseCount == 8 && h.initializeQueueDepth == 2 && h.lastTransitionAt == "2026-04-18T10:01:00Z")
        #expect(h.operatorMessage == "Xcode broker degraded: observation persistence failures")
    }

    @Test func `DaemonStatus decodes degraded reasons array`() throws {
        let s = try decodeStatus("degraded", buildSha: "abc", lastStateChangeAt: "2026-04-18T10:02:11Z", extra: #""degraded":[{"kind":"stale_projection","detail":"projection lag >5s","since":"2026-04-18T10:02:11Z"}]"#)
        #expect(s.state == .degraded && s.degraded.count == 1 && s.degraded.first?.kind == .staleProjection)
    }

    @Test func `DaemonStatus decodes failed snapshot with backup path`() throws {
        let s = try decodeStatus("failed", schemaVersion: 13, buildSha: "abc", startedAt: nil, lastStateChangeAt: "2026-04-18T10:05:00Z", extra: #""failure":{"kind":"migration_failed","detail":"CREATE TABLE foo: unique constraint violation","since":"2026-04-18T10:05:00Z","backup_path":"/Users/op/Library/Application Support/Chainworks Forge/control-plane.db.backup-…sqlite"}"#)
        #expect(s.state == .failed && s.failure?.kind == .migrationFailed && s.failure?.backupPath != nil)
    }

    // MARK: - GraphQL envelope decoding

    @Test func `decodeSnapshot unwraps graphql json field into DaemonStatus`() throws {
        let inner = #"{"state":"ready","schema_version":14,"binary_schema_version":14,"build_sha":"x","last_state_change_at":"2026-04-18T10:00:00Z","restart_count_since_boot":0,"pid":1}"#
        let decoded = try DaemonLifecycleClient.decodeSnapshot(try JSONSerialization.data(withJSONObject: ["data": ["daemonStatus": ["json": inner]]]))
        #expect(decoded.state == .ready && decoded.binarySchemaVersion == 14)
    }

    @Test func `decodeSnapshot reports graphql errors as typed envelope`() throws {
        let data = try JSONSerialization.data(withJSONObject: ["errors": [["message": "forbidden"]]])
        let error = #expect(throws: (any Error).self) { try DaemonLifecycleClient.decodeSnapshot(data) }
        if case DaemonClientError.graphqlErrors(let messages)? = error { #expect(messages == ["forbidden"]) }
        else { Issue.record("expected .graphqlErrors, got \(String(describing: error))") }
    }

    @Test func `decodeStorageDiagnosticsSnapshots extracts p075 storage payloads`() throws {
        let envelope: [String: Any] = ["data": ["storageHealth": [
            "updatedAt": "2026-05-08T19:00:00Z", "staleAfterMs": 5000, "isStale": false, "dbState": "HEALTHY",
            "evidenceSpool": ["enabled": true, "filesWrittenTotal": 2, "bytesWrittenTotal": 128, "metadataRowsTotal": 2, "orphanFiles": 0, "orphanBytes": 0, "recoveredFiles": 0, "checksumMismatchFiles": 0, "pendingDeleteFiles": 0],
        ]]]
        let snapshots = try DaemonLifecycleClient.decodeStorageDiagnosticsSnapshots(try JSONSerialization.data(withJSONObject: envelope))
        let storage = try jsonDict(snapshots.storageHealthData), summary = try jsonDict(try #require(snapshots.evidenceSpoolSummaryData))
        #expect(storage["dbState"] as? String == "HEALTHY" && summary["filesWrittenTotal"] as? Int == 2 && summary["bytesWrittenTotal"] as? Int == 128)
    }

    // MARK: - Port & endpoint files

    @Test func `DaemonPortFile reads fallback when file absent`() throws {
        try withPortFile(nil) { file in let port = try DaemonPortFile.read(at: file); #expect(port == DaemonPortFile.defaultPort) }
    }

    @Test func `DaemonPortFile reads numeric content`() throws {
        try withPortFile("58743\n") { file in let port = try DaemonPortFile.read(at: file); #expect(port == 58743) }
    }

    @Test func `DaemonPortFile rejects empty file`() throws {
        try withPortFile("") { file in
            let error = #expect(throws: (any Error).self) { try DaemonPortFile.read(at: file) }
            if case DaemonPortFileError.empty? = error {} else { Issue.record("expected .empty, got \(String(describing: error))") }
        }
    }

    @Test func `DaemonPortFile rejects non numeric content`() throws {
        try withPortFile("not-a-port") { file in
            let error = #expect(throws: (any Error).self) { try DaemonPortFile.read(at: file) }
            if case DaemonPortFileError.invalid? = error {} else { Issue.record("expected .invalid, got \(String(describing: error))") }
        }
    }

    @Test func `DaemonPortFile baseURL builds loopback http`() throws {
        try withPortFile("4321") { file in let url = try DaemonPortFile.baseURL(at: file); #expect(url.absoluteString == "http://127.0.0.1:4321") }
    }

    @Test func `DaemonEndpointFile prefers live endpoint record over port file`() throws {
        try withTemporaryDirectory(prefix: "daemon-ep") { tmp in
            let endpointFile = tmp.appendingPathComponent("daemon-endpoint.json")
            try writeFile(#"{"pid":4242,"port":64446}"#, at: endpointFile)
            try writeFile("4000", at: tmp.appendingPathComponent("daemon.port"))
            let endpointURL = try #require(try DaemonEndpointFile.baseURL(at: endpointFile, isLiveDaemonPID: { $0 == 4242 }))
            #expect(endpointURL.absoluteString == "http://127.0.0.1:64446")
        }
    }

    @Test func `DaemonEndpointFile ignores stale record and falls back to port file`() throws {
        try withTemporaryDirectory(prefix: "daemon-ep") { tmp in
            let endpointFile = tmp.appendingPathComponent("daemon-endpoint.json"), portFile = tmp.appendingPathComponent("daemon.port")
            try writeFile(#"{"pid":4242,"port":64446}"#, at: endpointFile)
            try writeFile("4000", at: portFile)
            let staleURL = try DaemonEndpointFile.baseURL(at: endpointFile, isLiveDaemonPID: { _ in false })
            let fallbackURL = try DaemonPortFile.baseURL(at: portFile)
            #expect(staleURL == nil && fallbackURL.absoluteString == "http://127.0.0.1:4000")
        }
    }

    // MARK: - Lifecycle state predicates

    @Test func `DaemonLifecycleState is live matches rust contract`() {
        #expect(DaemonLifecycleState.ready.isLive && DaemonLifecycleState.degraded.isLive && DaemonLifecycleState.starting.isLive && !DaemonLifecycleState.failed.isLive)
    }

    @Test func `DaemonLifecycleState is terminal matches rust contract`() {
        #expect(DaemonLifecycleState.failed.isTerminal && DaemonLifecycleState.shutdown.isTerminal && !DaemonLifecycleState.ready.isTerminal && !DaemonLifecycleState.degraded.isTerminal)
    }

    // MARK: - No-inference contract

    @Test func `Client never infers state outside contract`() async {
        let vm = makeViewModel(url: "http://127.0.0.1:1", timeout: 0.5)
        await vm.refresh()
        #expect(vm.status == nil, "no synthetic status on transport failure")
        #expect(vm.isUnavailable, "UI must render Unavailable, not Ready/Failed")
        #expect(vm.lastError != nil, "transport error is surfaced as-is")
    }

    @Test func `refresh clears stale ready snapshot on transport failure`() async {
        let vm = makeViewModel(url: "http://127.0.0.1:1", timeout: 0.5)
        vm.apply(frame: DaemonStatus(state: .ready, schemaVersion: 1, binarySchemaVersion: 1, buildSha: "test-build", startedAt: nil, lastStateChangeAt: Date(), degraded: [], failure: nil, restartCountSinceBoot: 0, pid: 123))
        await vm.refresh()
        #expect(vm.status == nil, "transport failure must not leave stale Ready rendered")
        #expect(vm.isUnavailable, "UI should move to the Unavailable banner")
        #expect(vm.lastError != nil, "the transport error remains visible for diagnostics")
    }

    @Test func `startup bootstrap retries transient graphql 404 and reaches ready`() async {
        let vm = await runBootstrap(responses: [(404, Data()), (200, readyEnvelopeData)])
        #expect(vm.status?.state == .ready && vm.lastError == nil && DaemonStartupSequenceURLProtocol.requestCount == 2)
    }

    @Test func `startup bootstrap does not retry unauthorized graphql response`() async {
        let vm = await runBootstrap(responses: [(401, Data("unauthorized".utf8)), (200, readyEnvelopeData)])
        #expect(vm.status == nil && vm.isUnavailable && DaemonStartupSequenceURLProtocol.requestCount == 1)
        guard case .httpFailure(status: 401, _)? = vm.lastError else { Issue.record("expected HTTP 401, got \(String(describing: vm.lastError))"); return }
    }

    // MARK: - WS URL derivation

    @Test func `endpoint graphqlWSURL rewrites scheme to ws`() {
        #expect(DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:4000")!, bearerToken: "x").graphqlWSURL.absoluteString == "ws://127.0.0.1:4000/graphql/ws")
    }
}

private final class DaemonStartupSequenceURLProtocol: URLProtocol, @unchecked Sendable {
    private static let state = LockedBox<(responses: [(status: Int, body: Data)], count: Int)>(([], 0))
    static var requestCount: Int { state.value.count }
    static func configure(responses: [(status: Int, body: Data)]) { state.withLock { $0 = (responses, 0) } }
    override class func canInit(with request: URLRequest) -> Bool { request.url?.path == "/graphql" }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let r = Self.state.withLock { st -> (status: Int, body: Data) in st.count += 1; return st.responses.isEmpty ? (500, Data()) : st.responses.removeFirst() }
        let http = HTTPURLResponse(url: request.url!, statusCode: r.status, httpVersion: "HTTP/1.1", headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: http, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: r.body)
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}
