import Foundation
import Testing
@testable import Chainworks_Forge

@Suite(.serialized)
@MainActor
struct DaemonLifecycleClientTests {
    private func makeStatusJSON(
        state: String, schemaVersion: Int = 14, binarySchemaVersion: Int = 14,
        buildSha: String = "abc123", startedAt: String? = "2026-04-18T10:00:00Z",
        lastStateChangeAt: String = "2026-04-18T10:00:00Z", pid: Int = 42831, extra: String = ""
    ) -> String {
        let started = startedAt.map { "\"\($0)\"" } ?? "null"
        let tail = extra.isEmpty ? "" : ",\(extra)"
        return #"{"state":"\#(state)","schema_version":\#(schemaVersion),"binary_schema_version":\#(binarySchemaVersion),"build_sha":"\#(buildSha)","started_at":\#(started),"last_state_change_at":"\#(lastStateChangeAt)","restart_count_since_boot":0,"pid":\#(pid)\#(tail)}"#
    }

    private func makeViewModel(
        url: String, timeout: TimeInterval? = nil, protocolClasses: [AnyClass]? = nil
    ) -> DaemonStatusViewModel {
        let config = URLSessionConfiguration.ephemeral
        if let timeout {
            config.timeoutIntervalForRequest = timeout
            config.timeoutIntervalForResource = timeout
        }
        if let protocolClasses { config.protocolClasses = protocolClasses }
        let client = DaemonLifecycleClient(
            endpoint: DaemonClientEndpoint(baseURL: URL(string: url)!, bearerToken: "test"),
            urlSession: URLSession(configuration: config)
        )
        return DaemonStatusViewModel(client: client)
    }

    private var readyEnvelopeData: Data {
        Data(#"{"data":{"daemonStatus":{"json":"{\"state\":\"ready\",\"schema_version\":95,\"binary_schema_version\":95,\"build_sha\":\"test\",\"last_state_change_at\":\"2026-07-25T10:00:00Z\",\"restart_count_since_boot\":0,\"pid\":42}"}}}"#.utf8)
    }

    // MARK: - Wire decoding

    @Test func `DaemonStatus decodes ready snapshot from health json`() throws {
        let status = try decodeJSON(DaemonStatus.self, makeStatusJSON(state: "ready"), decoder: daemonJSONDecoder())
        #expect(status.state == .ready)
        #expect(status.schemaVersion == 14)
        #expect(status.buildSha == "abc123")
        #expect(status.degraded.isEmpty)
        #expect(status.failure == nil)
    }

    @Test func `DaemonStatus decodes xcode broker health snapshot when reported`() throws {
        let broker = #""xcode_broker_health":{"state":"degraded","pool_id":"host-user-xcode","active_leases":8,"queued_leases":2,"max_active_leases":8,"max_queued_leases":16,"broker_disabled":false,"backend_available":true,"observation_persistence_failures":3,"stale_lease_count":1,"backend_session_count":2,"helper_cleanup_reaped_leases_total":4,"reason_code":"xcode_observation_persist_failed","can_acquire_new_xcode_leases":false,"active_lease_count":8,"initialize_queue_depth":2,"last_transition_at":"2026-04-18T10:01:00Z","operator_message":"Xcode broker degraded: observation persistence failures"}"#
        let status = try decodeJSON(DaemonStatus.self, makeStatusJSON(state: "ready", extra: broker), decoder: daemonJSONDecoder())
        #expect(status.xcodeBrokerHealth?.state == .degraded)
        #expect(status.xcodeBrokerHealth?.poolID == "host-user-xcode")
        #expect(status.xcodeBrokerHealth?.activeLeases == 8)
        #expect(status.xcodeBrokerHealth?.queuedLeases == 2)
        #expect(status.xcodeBrokerHealth?.maxActiveLeases == 8)
        #expect(status.xcodeBrokerHealth?.maxQueuedLeases == 16)
        #expect(status.xcodeBrokerHealth?.brokerDisabled == false)
        #expect(status.xcodeBrokerHealth?.backendAvailable == true)
        #expect(status.xcodeBrokerHealth?.observationPersistenceFailures == 3)
        #expect(status.xcodeBrokerHealth?.staleLeaseCount == 1)
        #expect(status.xcodeBrokerHealth?.backendSessionCount == 2)
        #expect(status.xcodeBrokerHealth?.helperCleanupReapedLeasesTotal == 4)
        #expect(status.xcodeBrokerHealth?.reasonCode == "xcode_observation_persist_failed")
        #expect(status.xcodeBrokerHealth?.canAcquireNewXcodeLeases == false)
        #expect(status.xcodeBrokerHealth?.activeLeaseCount == 8)
        #expect(status.xcodeBrokerHealth?.initializeQueueDepth == 2)
        #expect(status.xcodeBrokerHealth?.lastTransitionAt == "2026-04-18T10:01:00Z")
        #expect(status.xcodeBrokerHealth?.operatorMessage == "Xcode broker degraded: observation persistence failures")
    }

    @Test func `DaemonStatus decodes degraded reasons array`() throws {
        let extra = #""degraded":[{"kind":"stale_projection","detail":"projection lag >5s","since":"2026-04-18T10:02:11Z"}]"#
        let status = try decodeJSON(
            DaemonStatus.self,
            makeStatusJSON(state: "degraded", buildSha: "abc", lastStateChangeAt: "2026-04-18T10:02:11Z", extra: extra),
            decoder: daemonJSONDecoder()
        )
        #expect(status.state == .degraded)
        #expect(status.degraded.count == 1)
        #expect(status.degraded.first?.kind == .staleProjection)
    }

    @Test func `DaemonStatus decodes failed snapshot with backup path`() throws {
        let extra = #""failure":{"kind":"migration_failed","detail":"CREATE TABLE foo: unique constraint violation","since":"2026-04-18T10:05:00Z","backup_path":"/Users/op/Library/Application Support/Chainworks Forge/control-plane.db.backup-…sqlite"}"#
        let status = try decodeJSON(
            DaemonStatus.self,
            makeStatusJSON(state: "failed", schemaVersion: 13, buildSha: "abc", startedAt: nil, lastStateChangeAt: "2026-04-18T10:05:00Z", extra: extra),
            decoder: daemonJSONDecoder()
        )
        #expect(status.state == .failed)
        #expect(status.failure?.kind == .migrationFailed)
        #expect(status.failure?.backupPath != nil)
    }

    // MARK: - GraphQL envelope decoding

    @Test func `decodeSnapshot unwraps graphql json field into DaemonStatus`() throws {
        let inner = #"{"state":"ready","schema_version":14,"binary_schema_version":14,"build_sha":"x","last_state_change_at":"2026-04-18T10:00:00Z","restart_count_since_boot":0,"pid":1}"#
        let data = try JSONSerialization.data(withJSONObject: ["data": ["daemonStatus": ["json": inner]]])
        let decoded = try DaemonLifecycleClient.decodeSnapshot(data)
        #expect(decoded.state == .ready)
        #expect(decoded.binarySchemaVersion == 14)
    }

    @Test func `decodeSnapshot reports graphql errors as typed envelope`() throws {
        let data = try JSONSerialization.data(withJSONObject: ["errors": [["message": "forbidden"]]])
        let error = #expect(throws: (any Error).self) { try DaemonLifecycleClient.decodeSnapshot(data) }
        if case DaemonClientError.graphqlErrors(let messages)? = error {
            #expect(messages == ["forbidden"])
        } else {
            Issue.record("expected .graphqlErrors, got \(String(describing: error))")
        }
    }

    @Test func `decodeStorageDiagnosticsSnapshots extracts p075 storage payloads`() throws {
        let envelope: [String: Any] = ["data": ["storageHealth": [
            "updatedAt": "2026-05-08T19:00:00Z", "staleAfterMs": 5000, "isStale": false, "dbState": "HEALTHY",
            "evidenceSpool": [
                "enabled": true, "filesWrittenTotal": 2, "bytesWrittenTotal": 128, "metadataRowsTotal": 2,
                "orphanFiles": 0, "orphanBytes": 0, "recoveredFiles": 0, "checksumMismatchFiles": 0, "pendingDeleteFiles": 0,
            ],
        ]]]
        let snapshots = try DaemonLifecycleClient.decodeStorageDiagnosticsSnapshots(try JSONSerialization.data(withJSONObject: envelope))
        let storage = try jsonDict(snapshots.storageHealthData)
        let summary = try jsonDict(try #require(snapshots.evidenceSpoolSummaryData))
        #expect(storage["dbState"] as? String == "HEALTHY")
        #expect(summary["filesWrittenTotal"] as? Int == 2)
        #expect(summary["bytesWrittenTotal"] as? Int == 128)
    }

    // MARK: - Port & endpoint files

    @Test func `DaemonPortFile reads fallback when file absent`() throws {
        try withTemporaryDirectory(prefix: "daemon-port") { tmp in
            let port = try DaemonPortFile.read(at: tmp.appendingPathComponent("absent.port"))
            #expect(port == DaemonPortFile.defaultPort)
        }
    }

    @Test func `DaemonPortFile reads numeric content`() throws {
        try withTemporaryDirectory(prefix: "daemon-port") { tmp in
            let file = tmp.appendingPathComponent("daemon.port")
            try Data("58743\n".utf8).write(to: file)
            #expect(try DaemonPortFile.read(at: file) == 58743)
        }
    }

    @Test func `DaemonPortFile rejects empty file`() throws {
        try withTemporaryDirectory(prefix: "daemon-port") { tmp in
            let file = tmp.appendingPathComponent("daemon.port")
            try Data().write(to: file)
            let error = #expect(throws: (any Error).self) { try DaemonPortFile.read(at: file) }
            if case DaemonPortFileError.empty? = error {} else { Issue.record("expected .empty, got \(String(describing: error))") }
        }
    }

    @Test func `DaemonPortFile rejects non numeric content`() throws {
        try withTemporaryDirectory(prefix: "daemon-port") { tmp in
            let file = tmp.appendingPathComponent("daemon.port")
            try Data("not-a-port".utf8).write(to: file)
            let error = #expect(throws: (any Error).self) { try DaemonPortFile.read(at: file) }
            if case DaemonPortFileError.invalid? = error {} else { Issue.record("expected .invalid, got \(String(describing: error))") }
        }
    }

    @Test func `DaemonPortFile baseURL builds loopback http`() throws {
        try withTemporaryDirectory(prefix: "daemon-port") { tmp in
            let file = tmp.appendingPathComponent("daemon.port")
            try Data("4321".utf8).write(to: file)
            #expect(try DaemonPortFile.baseURL(at: file).absoluteString == "http://127.0.0.1:4321")
        }
    }

    @Test func `DaemonEndpointFile prefers live endpoint record over port file`() throws {
        try withTemporaryDirectory(prefix: "daemon-ep") { tmp in
            let endpointFile = tmp.appendingPathComponent("daemon-endpoint.json")
            try Data(#"{"pid":4242,"port":64446}"#.utf8).write(to: endpointFile)
            try Data("4000".utf8).write(to: tmp.appendingPathComponent("daemon.port"))
            let endpointURL = try #require(try DaemonEndpointFile.baseURL(at: endpointFile, isLiveDaemonPID: { $0 == 4242 }))
            #expect(endpointURL.absoluteString == "http://127.0.0.1:64446")
        }
    }

    @Test func `DaemonEndpointFile ignores stale record and falls back to port file`() throws {
        try withTemporaryDirectory(prefix: "daemon-ep") { tmp in
            let endpointFile = tmp.appendingPathComponent("daemon-endpoint.json")
            let portFile = tmp.appendingPathComponent("daemon.port")
            try Data(#"{"pid":4242,"port":64446}"#.utf8).write(to: endpointFile)
            try Data("4000".utf8).write(to: portFile)
            #expect(try DaemonEndpointFile.baseURL(at: endpointFile, isLiveDaemonPID: { _ in false }) == nil)
            #expect(try DaemonPortFile.baseURL(at: portFile).absoluteString == "http://127.0.0.1:4000")
        }
    }

    // MARK: - Lifecycle state predicates

    @Test func `DaemonLifecycleState is live matches rust contract`() {
        #expect(DaemonLifecycleState.ready.isLive)
        #expect(DaemonLifecycleState.degraded.isLive)
        #expect(DaemonLifecycleState.starting.isLive)
        #expect(!DaemonLifecycleState.failed.isLive)
    }

    @Test func `DaemonLifecycleState is terminal matches rust contract`() {
        #expect(DaemonLifecycleState.failed.isTerminal)
        #expect(DaemonLifecycleState.shutdown.isTerminal)
        #expect(!DaemonLifecycleState.ready.isTerminal)
        #expect(!DaemonLifecycleState.degraded.isTerminal)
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
        let ready = DaemonStatus(
            state: .ready, schemaVersion: 1, binarySchemaVersion: 1, buildSha: "test-build",
            startedAt: nil, lastStateChangeAt: Date(), degraded: [], failure: nil,
            restartCountSinceBoot: 0, pid: 123
        )
        let vm = makeViewModel(url: "http://127.0.0.1:1", timeout: 0.5)
        vm.apply(frame: ready)
        await vm.refresh()
        #expect(vm.status == nil, "transport failure must not leave stale Ready rendered")
        #expect(vm.isUnavailable, "UI should move to the Unavailable banner")
        #expect(vm.lastError != nil, "the transport error remains visible for diagnostics")
    }

    @Test func `startup bootstrap retries transient graphql 404 and reaches ready`() async {
        DaemonStartupSequenceURLProtocol.configure(responses: [(404, Data()), (200, readyEnvelopeData)])
        let vm = makeViewModel(url: "http://127.0.0.1:4000", protocolClasses: [DaemonStartupSequenceURLProtocol.self])
        await vm.startSnapshotPlusSubscribe(startupRetryDelays: [.zero])
        #expect(vm.status?.state == .ready)
        #expect(vm.lastError == nil)
        #expect(DaemonStartupSequenceURLProtocol.requestCount == 2)
    }

    @Test func `startup bootstrap does not retry unauthorized graphql response`() async {
        DaemonStartupSequenceURLProtocol.configure(responses: [(401, Data("unauthorized".utf8)), (200, readyEnvelopeData)])
        let vm = makeViewModel(url: "http://127.0.0.1:4000", protocolClasses: [DaemonStartupSequenceURLProtocol.self])
        await vm.startSnapshotPlusSubscribe(startupRetryDelays: [.zero])
        #expect(vm.status == nil)
        #expect(vm.isUnavailable)
        #expect(DaemonStartupSequenceURLProtocol.requestCount == 1)
        guard case .httpFailure(status: 401, _)? = vm.lastError else {
            Issue.record("expected HTTP 401, got \(String(describing: vm.lastError))")
            return
        }
    }

    // MARK: - WS URL derivation

    @Test func `endpoint graphqlWSURL rewrites scheme to ws`() {
        let endpoint = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:4000")!, bearerToken: "x")
        #expect(endpoint.graphqlWSURL.absoluteString == "ws://127.0.0.1:4000/graphql/ws")
    }
}

private final class DaemonStartupSequenceURLProtocol: URLProtocol, @unchecked Sendable {
    private static let state = LockedBox<(responses: [(status: Int, body: Data)], count: Int)>(([], 0))
    static var requestCount: Int { state.value.count }
    static func configure(responses: [(status: Int, body: Data)]) { state.withLock { $0 = (responses, 0) } }

    override class func canInit(with request: URLRequest) -> Bool { request.url?.path == "/graphql" }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let response = Self.state.withLock { st -> (status: Int, body: Data) in
            st.count += 1
            return st.responses.isEmpty ? (500, Data()) : st.responses.removeFirst()
        }
        let http = HTTPURLResponse(url: request.url!, statusCode: response.status, httpVersion: "HTTP/1.1", headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: http, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: response.body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}
