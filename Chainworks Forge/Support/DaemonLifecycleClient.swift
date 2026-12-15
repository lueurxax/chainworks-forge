// P042 Swift daemon lifecycle client (§5.2 / §5.3 / §7.3).
import Combine
import Darwin
import Foundation

// MARK: - Wire types (mirror domain::lifecycle)

nonisolated enum DaemonLifecycleState: String, Codable, Sendable, CaseIterable {
    case notStarted = "not_started"
    case starting, ready, degraded, restarting, failed, shutdown

    var isLive: Bool {
        switch self {
        case .starting, .ready, .degraded: return true
        default: return false
        }
    }

    var isTerminal: Bool { self == .failed || self == .shutdown }
}

nonisolated enum DegradedKind: String, Codable, Sendable {
    case backgroundExecutorStalled = "background_executor_stalled"
    case acpRuntimeUnavailable = "acp_runtime_unavailable"
    case staleProjection = "stale_projection"
    case authPrincipalTableUnreadable = "auth_principal_table_unreadable"
    case diskSpaceLow = "disk_space_low"
}

nonisolated enum FailureKind: String, Codable, Sendable {
    case migrationFailed = "migration_failed"
    case schemaNewerThanBinary = "schema_newer_than_binary"
    case backupFailed = "backup_failed"
    case crashLoopBudgetExhausted = "crash_loop_budget_exhausted"
}

nonisolated struct DegradedReason: Codable, Sendable, Equatable {
    let kind: DegradedKind
    let detail: String
    let since: Date
}

nonisolated struct FailureReason: Codable, Sendable, Equatable {
    let kind: FailureKind
    let detail: String
    let since: Date
    let backupPath: String?

    enum CodingKeys: String, CodingKey {
        case kind, detail, since, backupPath = "backup_path"
    }
}

nonisolated enum XcodeBrokerHealthState: String, Codable, Sendable {
    case disabled, healthy, degraded, failed
}

nonisolated struct XcodeBrokerHealthSnapshot: Codable, Sendable, Equatable {
    let state: XcodeBrokerHealthState
    let reasonCode: String
    let canAcquireNewXcodeLeases: Bool
    let activeLeaseCount: Int
    let initializeQueueDepth: Int
    let lastTransitionAt: String
    let operatorMessage: String
    let poolID: String
    let activeLeases: Int
    let queuedLeases: Int
    let maxActiveLeases: Int
    let maxQueuedLeases: Int
    let brokerDisabled: Bool
    let backendAvailable: Bool
    let observationPersistenceFailures: Int
    let staleLeaseCount: Int
    let backendSessionCount: Int
    let helperCleanupReapedLeasesTotal: Int

    enum CodingKeys: String, CodingKey {
        case state
        case reasonCode = "reason_code", canAcquireNewXcodeLeases = "can_acquire_new_xcode_leases"
        case activeLeaseCount = "active_lease_count", initializeQueueDepth = "initialize_queue_depth"
        case lastTransitionAt = "last_transition_at", operatorMessage = "operator_message"
        case poolID = "pool_id", activeLeases = "active_leases", queuedLeases = "queued_leases"
        case maxActiveLeases = "max_active_leases", maxQueuedLeases = "max_queued_leases"
        case brokerDisabled = "broker_disabled", backendAvailable = "backend_available"
        case observationPersistenceFailures = "observation_persistence_failures"
        case staleLeaseCount = "stale_lease_count", backendSessionCount = "backend_session_count"
        case helperCleanupReapedLeasesTotal = "helper_cleanup_reaped_leases_total"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        state = try c.decode(XcodeBrokerHealthState.self, forKey: .state)
        reasonCode = try c.decodeIfPresent(String.self, forKey: .reasonCode) ?? state.rawValue
        canAcquireNewXcodeLeases = try c.decodeIfPresent(Bool.self, forKey: .canAcquireNewXcodeLeases) ?? (state == .healthy)
        poolID = try c.decode(String.self, forKey: .poolID)
        activeLeases = try c.decode(Int.self, forKey: .activeLeases)
        queuedLeases = try c.decode(Int.self, forKey: .queuedLeases)
        activeLeaseCount = try c.decodeIfPresent(Int.self, forKey: .activeLeaseCount) ?? activeLeases
        initializeQueueDepth = try c.decodeIfPresent(Int.self, forKey: .initializeQueueDepth) ?? queuedLeases
        lastTransitionAt = try c.decodeIfPresent(String.self, forKey: .lastTransitionAt) ?? ""
        operatorMessage = try c.decodeIfPresent(String.self, forKey: .operatorMessage) ?? ""
        maxActiveLeases = try c.decode(Int.self, forKey: .maxActiveLeases)
        maxQueuedLeases = try c.decode(Int.self, forKey: .maxQueuedLeases)
        brokerDisabled = try c.decode(Bool.self, forKey: .brokerDisabled)
        backendAvailable = try c.decodeIfPresent(Bool.self, forKey: .backendAvailable) ?? true
        observationPersistenceFailures = try c.decodeIfPresent(Int.self, forKey: .observationPersistenceFailures) ?? 0
        staleLeaseCount = try c.decodeIfPresent(Int.self, forKey: .staleLeaseCount) ?? 0
        backendSessionCount = try c.decodeIfPresent(Int.self, forKey: .backendSessionCount) ?? 0
        helperCleanupReapedLeasesTotal = try c.decodeIfPresent(Int.self, forKey: .helperCleanupReapedLeasesTotal) ?? 0
    }
}

nonisolated struct DaemonStatus: Codable, Sendable, Equatable {
    let state: DaemonLifecycleState
    let schemaVersion: Int
    let binarySchemaVersion: Int
    let buildSha: String
    let startedAt: Date?
    let lastStateChangeAt: Date
    let degraded: [DegradedReason]
    let startupPhase: String?
    let startupPhaseStartedAt: Date?
    let failure: FailureReason?
    let restartCountSinceBoot: Int
    let pid: Int
    let xcodeBrokerHealth: XcodeBrokerHealthSnapshot?

    var mode: String { state.rawValue }
    var uptimeSeconds: Int { startedAt.map { Int(Date().timeIntervalSince($0)) } ?? 0 }

    enum CodingKeys: String, CodingKey {
        case state, degraded, failure, pid
        case schemaVersion = "schema_version", binarySchemaVersion = "binary_schema_version"
        case buildSha = "build_sha", startedAt = "started_at", lastStateChangeAt = "last_state_change_at"
        case startupPhase = "startup_phase", startupPhaseStartedAt = "startup_phase_started_at"
        case restartCountSinceBoot = "restart_count_since_boot", xcodeBrokerHealth = "xcode_broker_health"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        state = try c.decode(DaemonLifecycleState.self, forKey: .state)
        schemaVersion = try c.decode(Int.self, forKey: .schemaVersion)
        binarySchemaVersion = try c.decode(Int.self, forKey: .binarySchemaVersion)
        buildSha = try c.decode(String.self, forKey: .buildSha)
        startedAt = try c.decodeIfPresent(Date.self, forKey: .startedAt)
        lastStateChangeAt = try c.decode(Date.self, forKey: .lastStateChangeAt)
        degraded = (try? c.decode([DegradedReason].self, forKey: .degraded)) ?? []
        startupPhase = try c.decodeIfPresent(String.self, forKey: .startupPhase)
        startupPhaseStartedAt = try c.decodeIfPresent(Date.self, forKey: .startupPhaseStartedAt)
        failure = try c.decodeIfPresent(FailureReason.self, forKey: .failure)
        restartCountSinceBoot = try c.decode(Int.self, forKey: .restartCountSinceBoot)
        pid = try c.decode(Int.self, forKey: .pid)
        xcodeBrokerHealth = try c.decodeIfPresent(XcodeBrokerHealthSnapshot.self, forKey: .xcodeBrokerHealth)
    }

    init(
        state: DaemonLifecycleState, schemaVersion: Int, binarySchemaVersion: Int, buildSha: String,
        startedAt: Date?, lastStateChangeAt: Date, degraded: [DegradedReason],
        startupPhase: String? = nil, startupPhaseStartedAt: Date? = nil, failure: FailureReason?,
        restartCountSinceBoot: Int, pid: Int, xcodeBrokerHealth: XcodeBrokerHealthSnapshot? = nil
    ) {
        self.state = state; self.schemaVersion = schemaVersion; self.binarySchemaVersion = binarySchemaVersion
        self.buildSha = buildSha; self.startedAt = startedAt; self.lastStateChangeAt = lastStateChangeAt
        self.degraded = degraded; self.startupPhase = startupPhase; self.startupPhaseStartedAt = startupPhaseStartedAt
        self.failure = failure; self.restartCountSinceBoot = restartCountSinceBoot; self.pid = pid
        self.xcodeBrokerHealth = xcodeBrokerHealth
    }
}

func daemonJSONDecoder() -> JSONDecoder {
    let decoder = JSONDecoder()
    decoder.dateDecodingStrategy = .custom { d in
        let container = try d.singleValueContainer()
        let string = try container.decode(String.self)
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = f.date(from: string) { return date }
        f.formatOptions = [.withInternetDateTime]
        if let date = f.date(from: string) { return date }
        throw DecodingError.dataCorruptedError(in: container, debugDescription: "expected ISO-8601 date; got \(string)")
    }
    return decoder
}

// MARK: - Port & endpoint files (§7.3)

private enum ChainworksUserHome {
    nonisolated static func url() -> URL {
        if let entry = getpwuid(getuid()) {
            return URL(fileURLWithPath: String(cString: entry.pointee.pw_dir), isDirectory: true)
        }
        return FileManager.default.homeDirectoryForCurrentUser
    }
}

nonisolated enum DaemonPortFileError: Error, Equatable, CustomStringConvertible {
    case empty(url: URL)
    case nonUtf8(url: URL)
    case invalid(url: URL, text: String)

    var description: String {
        switch self {
        case .empty(let url): return "daemon.port is empty at \(url.path)"
        case .nonUtf8(let url): return "daemon.port is not valid UTF-8 at \(url.path)"
        case .invalid(let url, let text): return "daemon.port contents are not a valid port number (\(text)) at \(url.path)"
        }
    }
}

nonisolated struct DaemonPortFile {
    static let defaultPort: Int = 4000

    static func defaultURL() -> URL { appSupportDirectory().appendingPathComponent("daemon.port", isDirectory: false) }

    static func appSupportDirectory() -> URL {
        ChainworksUserHome.url()
            .appendingPathComponent("Library", isDirectory: true)
            .appendingPathComponent("Application Support", isDirectory: true)
            .appendingPathComponent("Chainworks Forge", isDirectory: true)
    }

    static func read(at url: URL = defaultURL()) throws -> Int {
        guard let data = try? Data(contentsOf: url) else { return defaultPort }
        guard let text = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) else {
            throw DaemonPortFileError.nonUtf8(url: url)
        }
        guard !text.isEmpty else { throw DaemonPortFileError.empty(url: url) }
        guard let port = Int(text), (1...65_535).contains(port) else {
            throw DaemonPortFileError.invalid(url: url, text: text)
        }
        return port
    }

    static func baseURL(at url: URL = defaultURL()) throws -> URL {
        URL(string: "http://127.0.0.1:\(try read(at: url))")!
    }

    static func write(_ port: Int, at url: URL = defaultURL()) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("\(port)".utf8).write(to: url, options: .atomic)
    }
}

nonisolated struct DaemonEndpointRecord: Decodable, Sendable {
    let pid: Int32
    let port: Int
}

nonisolated enum DaemonEndpointFile {
    static func defaultURL() -> URL {
        DaemonPortFile.appSupportDirectory().appendingPathComponent("daemon-endpoint.json", isDirectory: false)
    }

    static func baseURL(at url: URL = defaultURL(), isLiveDaemonPID: (Int32) -> Bool = defaultIsLiveDaemonPID) throws -> URL? {
        try readLivePort(at: url, isLiveDaemonPID: isLiveDaemonPID).map { URL(string: "http://127.0.0.1:\($0)")! }
    }

    static func readLivePort(at url: URL = defaultURL(), isLiveDaemonPID: (Int32) -> Bool = defaultIsLiveDaemonPID) throws -> Int? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        let record = try JSONDecoder().decode(DaemonEndpointRecord.self, from: data)
        guard (1...65_535).contains(record.port), isLiveDaemonPID(record.pid) else { return nil }
        return record.port
    }

    static func defaultIsLiveDaemonPID(_ pid: Int32) -> Bool {
        guard pid > 0, kill(pid, 0) == 0 else { return false }
        var buffer = [CChar](repeating: 0, count: 4096)
        let length = proc_pidpath(pid, &buffer, UInt32(buffer.count))
        guard length > 0 else { return false }
        let bytes = buffer.prefix(Int(length)).prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }
        return String(decoding: bytes, as: UTF8.self).hasSuffix("/chainworks-forge-daemon")
    }
}

// MARK: - HTTP & WebSocket client

enum DaemonClientError: Error, CustomStringConvertible {
    case httpFailure(status: Int, body: String)
    case graphqlErrors([String])
    case decoding(Error)
    case malformedURL(String)
    case transport(Error)

    var description: String {
        switch self {
        case .httpFailure(let status, let body): return "daemon HTTP \(status): \(body)"
        case .graphqlErrors(let errors): return "daemon GraphQL errors: \(errors.joined(separator: "; "))"
        case .decoding(let error): return "daemon response decode: \(error)"
        case .malformedURL(let s): return "malformed daemon URL: \(s)"
        case .transport(let error): return "daemon transport: \(error)"
        }
    }
}

struct DaemonClientEndpoint: Sendable, Equatable {
    var baseURL: URL
    var bearerToken: String

    nonisolated var graphqlURL: URL { baseURL.appendingPathComponent("graphql", isDirectory: false) }

    nonisolated var graphqlWSURL: URL {
        var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false)!
        components.scheme = baseURL.scheme == "https" ? "wss" : "ws"
        components.path = "/graphql/ws"
        return components.url!
    }

    static func operatorDefault() -> DaemonClientEndpoint {
        #if DEBUG
        if let fixturePath = uiTestFixturePath {
            let fixture = (try? Data(contentsOf: URL(fileURLWithPath: fixturePath)))
                .flatMap { try? JSONDecoder().decode(UITestDaemonFixture.self, from: $0) }
            let port = fixture?.port ?? 0
            return DaemonClientEndpoint(
                baseURL: URL(string: "http://127.0.0.1:\((1...65_535).contains(port) ? port : 0)")!,
                bearerToken: fixture?.operatorToken ?? "unset"
            )
        }
        #endif
        let bearer = DaemonOperatorTokenStore.resolveOperatorToken() ?? "unset"
        let base = (try? DaemonEndpointFile.baseURL() ?? DaemonPortFile.baseURL())
            ?? URL(string: "http://127.0.0.1:\(DaemonPortFile.defaultPort)")!
        return DaemonClientEndpoint(baseURL: base, bearerToken: bearer)
    }

    #if DEBUG
    static var uiTestFixturePath: String? {
        let env = ProcessInfo.processInfo.environment
        guard env["CHAINWORKS_UI_TEST_SESSION_ID"]?.isEmpty == false else { return nil }
        return env["CHAINWORKS_UI_TEST_DAEMON_FIXTURE_PATH"]
    }

    private struct UITestDaemonFixture: Decodable {
        let port: Int
        let operatorToken: String
    }
    #endif
}

struct DaemonLifecycleClient {
    var endpoint: DaemonClientEndpoint
    var urlSession: URLSession

    init(endpoint: DaemonClientEndpoint, urlSession: URLSession = .shared) {
        self.endpoint = endpoint
        self.urlSession = urlSession
    }

    private func postGraphQL(query: String) async throws -> Data {
        var request = URLRequest(url: endpoint.graphqlURL)
        request.httpMethod = "POST"
        request.httpBody = try JSONSerialization.data(withJSONObject: ["query": query])
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("Bearer \(endpoint.bearerToken)", forHTTPHeaderField: "Authorization")

        let (respData, response): (Data, URLResponse)
        do {
            (respData, response) = try await urlSession.data(for: request)
        } catch {
            throw DaemonClientError.transport(error)
        }
        guard let http = response as? HTTPURLResponse else {
            throw DaemonClientError.httpFailure(status: -1, body: "no HTTP response")
        }
        guard (200..<300).contains(http.statusCode) else {
            throw DaemonClientError.httpFailure(status: http.statusCode, body: String(data: respData, encoding: .utf8) ?? "<binary>")
        }
        return respData
    }

    func snapshot() async throws -> DaemonStatus { try Self.decodeSnapshot(await postGraphQL(query: Self.snapshotQuery)) }
    func schedulerReadback() async throws -> SchedulerHealthReadback { try Self.decodeSchedulerReadback(await postGraphQL(query: Self.schedulerReadbackQuery)) }
    func storageDiagnosticsSnapshots() async throws -> DaemonStorageDiagnosticsSnapshots { try Self.decodeStorageDiagnosticsSnapshots(await postGraphQL(query: Self.storageDiagnosticsQuery)) }

    private static func decodingError(_ message: String) -> DaemonClientError {
        .decoding(NSError(domain: "DaemonClient", code: -1, userInfo: [NSLocalizedDescriptionKey: message]))
    }

    static func decodeSnapshot(_ data: Data) throws -> DaemonStatus {
        let envelope: SnapshotEnvelope
        do { envelope = try JSONDecoder().decode(SnapshotEnvelope.self, from: data) } catch { throw DaemonClientError.decoding(error) }
        if let errors = envelope.errors, !errors.isEmpty { throw DaemonClientError.graphqlErrors(errors.map(\.message)) }
        guard let snapshot = envelope.data?.daemonStatus else { throw decodingError("data.daemonStatus missing") }
        guard let jsonData = snapshot.json.data(using: .utf8) else { throw decodingError("snapshot.json not UTF-8") }
        do { return try daemonJSONDecoder().decode(DaemonStatus.self, from: jsonData) } catch { throw DaemonClientError.decoding(error) }
    }

    static func decodeStorageDiagnosticsSnapshots(_ data: Data) throws -> DaemonStorageDiagnosticsSnapshots {
        let object = try JSONSerialization.jsonObject(with: data) as? [String: Any]
        if let errors = object?["errors"] as? [[String: Any]], !errors.isEmpty {
            throw DaemonClientError.graphqlErrors(errors.compactMap { $0["message"] as? String })
        }
        guard let dataObject = object?["data"] as? [String: Any],
              let storageHealth = dataObject["storageHealth"] as? [String: Any]
        else { throw decodingError("data.storageHealth missing") }

        let storageData = try JSONSerialization.data(withJSONObject: storageHealth, options: [.prettyPrinted, .sortedKeys])
        let evidenceData = try (storageHealth["evidenceSpool"] as? [String: Any]).map {
            try JSONSerialization.data(withJSONObject: $0, options: [.prettyPrinted, .sortedKeys])
        }
        return DaemonStorageDiagnosticsSnapshots(storageHealthData: storageData, evidenceSpoolSummaryData: evidenceData)
    }

    static let snapshotQuery = "{ daemonStatus { json } }"

    static let schedulerReadbackQuery = """
    {
      schedulerHealthSummary {
        queuedCount oldestQueuedAgeMs globalQueueDepth activeAgentExecutions
        dbWriterWaitP95Ms commandLatencyP95MsJson lastHostInterruptionEpochId
        sustainedBackpressureState staleAfterMs updatedAt isStale
      }
      activeExecutionCountsByProvider { providerFamily activeCount }
      queuedBackpressuredCountsByProviderAndReason {
        providerFamily topReason queuedCount oldestQueuedAgeMs
        globalQueueDepth staleAfterMs updatedAt isStale
      }
    }
    """

    static let storageDiagnosticsQuery = """
    {
      storageHealth {
        updatedAt staleAfterMs isStale dbState
        writer {
          alive lastHeartbeatAt lastDrainAt totalQueued
          lanes { lane capacity queuedDepth queuedDepthRatio oldestQueuedAgeMs rejectedTotal droppedTotal }
          writeLockWaitP50Ms writeLockWaitP95Ms transactionDurationP95Ms
          busyRetryRatePerMinute busyRetryExhaustedTotal rejectedTotal droppedTelemetryTotal
        }
        wal { available unavailableReason sizeBytes warnSizeBytes criticalSizeBytes lastCheckpointAt checkpointDurationP95Ms }
        projections { pendingInvalidations projectionLagMs coalescedKeysPending coalescedMergedTotal coalescedFlushAgeP95Ms }
        evidenceSpool {
          enabled filesWrittenTotal bytesWrittenTotal metadataRowsTotal
          orphanFiles orphanBytes recoveredFiles checksumMismatchFiles pendingDeleteFiles
        }
        killSwitches { dbWriterBypassClasses coalescingDisabledKeys evidenceSpoolDisabledKinds }
        thresholds { metric warn critical unit action }
        projectionFreshness {
          projectionName sourceName watermarkMs isPoisoned lastError
          updatedAtMs throttledUntilMs backlogRows backlogBytes
        }
        hotReadGuards {
          governedSurface circuitStatus consecutiveSuccesses lastViolationKind
          wouldOpen lastOpenedAtMs updatedAtMs latencyMs
        }
        maintenanceOperations {
          id operationKind status idempotencyKey slotGeneration
          startedAtMs completedAtMs error createdAtMs updatedAtMs
        }
        degraded { severity reason message }
        rollout
      }
    }
    """

    static func decodeSchedulerReadback(_ data: Data) throws -> SchedulerHealthReadback {
        let envelope: SchedulerReadbackEnvelope
        do { envelope = try JSONDecoder().decode(SchedulerReadbackEnvelope.self, from: data) } catch { throw DaemonClientError.decoding(error) }
        if let errors = envelope.errors, !errors.isEmpty { throw DaemonClientError.graphqlErrors(errors.map(\.message)) }
        guard let data = envelope.data else { throw decodingError("scheduler readback data missing") }
        return SchedulerHealthReadback(
            health: data.schedulerHealthSummary,
            activeProviders: data.activeExecutionCountsByProvider,
            queueSummaries: data.queuedBackpressuredCountsByProviderAndReason
        )
    }

    func subscribe() -> DaemonSubscription {
        DaemonSubscription(socket: urlSession.webSocketTask(with: Self.subscribeRequest(for: endpoint)), bearerToken: endpoint.bearerToken)
    }

    static func subscribeRequest(for endpoint: DaemonClientEndpoint) -> URLRequest {
        var request = URLRequest(url: endpoint.graphqlWSURL)
        request.setValue("graphql-transport-ws", forHTTPHeaderField: "Sec-WebSocket-Protocol")
        return request
    }
}

struct DaemonStorageDiagnosticsSnapshots: Sendable, Equatable {
    let storageHealthData: Data
    let evidenceSpoolSummaryData: Data?
}

final class DaemonSubscription {
    let stream: AsyncStream<Result<DaemonStatus, DaemonClientError>>

    private let socket: URLSessionWebSocketTask
    private let continuation: AsyncStream<Result<DaemonStatus, DaemonClientError>>.Continuation
    private let readerTask: Task<Void, Never>

    init(socket: URLSessionWebSocketTask, bearerToken: String) {
        self.socket = socket
        var cont: AsyncStream<Result<DaemonStatus, DaemonClientError>>.Continuation!
        self.stream = AsyncStream { cont = $0 }
        self.continuation = cont
        self.readerTask = Task { await Self.drive(socket: socket, bearerToken: bearerToken, continuation: cont) }
    }

    deinit {
        readerTask.cancel()
        socket.cancel(with: .goingAway, reason: nil)
    }

    private static func drive(
        socket: URLSessionWebSocketTask,
        bearerToken: String,
        continuation: AsyncStream<Result<DaemonStatus, DaemonClientError>>.Continuation
    ) async {
        func failTransport(_ error: Error) {
            continuation.yield(.failure(.transport(error)))
            continuation.finish()
        }
        socket.resume()
        do {
            try await socket.send(.string(encodeJSON(["type": "connection_init", "payload": ["Authorization": "Bearer \(bearerToken)"]])))
        } catch { failTransport(error); return }

        while !Task.isCancelled {
            let msg: URLSessionWebSocketTask.Message
            do { msg = try await socket.receive() } catch { failTransport(error); return }
            guard case .string(let text) = msg,
                  let data = text.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let type = obj["type"] as? String
            else { continue }

            switch type {
            case "connection_ack":
                let subscribe: [String: Any] = [
                    "id": "daemon-status-1", "type": "subscribe",
                    "payload": ["query": "subscription { daemonStatusChanged { json } }"],
                ]
                do { try await socket.send(.string(encodeJSON(subscribe))) } catch { failTransport(error); return }
            case "next":
                guard let payload = obj["payload"] as? [String: Any],
                      let data = payload["data"] as? [String: Any],
                      let status = data["daemonStatusChanged"] as? [String: Any],
                      let json = status["json"] as? String,
                      let jsonData = json.data(using: .utf8)
                else { continue }
                do { continuation.yield(.success(try daemonJSONDecoder().decode(DaemonStatus.self, from: jsonData))) }
                catch { continuation.yield(.failure(.decoding(error))) }
            case "complete":
                continuation.finish(); return
            case "error":
                let messages = (obj["payload"] as? [[String: Any]])?.compactMap { $0["message"] as? String } ?? []
                continuation.yield(.failure(.graphqlErrors(messages)))
                continuation.finish(); return
            case "ping":
                _ = try? await socket.send(.string(encodeJSON(["type": "pong"])))
            default: continue
            }
        }
    }

    private static func encodeJSON(_ value: [String: Any]) -> String {
        let data = (try? JSONSerialization.data(withJSONObject: value)) ?? Data()
        return String(data: data, encoding: .utf8) ?? "{}"
    }
}

private struct SnapshotEnvelope: Decodable { let data: SnapshotData?; let errors: [GraphQLError]? }
private struct SnapshotData: Decodable { let daemonStatus: SnapshotPayload }
private struct SnapshotPayload: Decodable { let json: String }
private struct GraphQLError: Decodable { let message: String }

struct SchedulerHealthReadback: Sendable, Equatable {
    let health: SchedulerHealthSummaryPayload?
    let activeProviders: [SchedulerProviderActiveCountPayload]
    let queueSummaries: [SchedulerQueueSummaryPayload]
}

struct SchedulerHealthSummaryPayload: Decodable, Sendable, Equatable {
    let queuedCount: Int, oldestQueuedAgeMs: Int, globalQueueDepth: Int, activeAgentExecutions: Int
    let dbWriterWaitP95Ms: Int?, commandLatencyP95MsJson: String?, lastHostInterruptionEpochId: String?
    let sustainedBackpressureState: String, staleAfterMs: Int, updatedAt: String, isStale: Bool
}

struct SchedulerProviderActiveCountPayload: Decodable, Sendable, Equatable, Identifiable {
    var id: String { providerFamily }
    let providerFamily: String
    let activeCount: Int
}

struct SchedulerQueueSummaryPayload: Decodable, Sendable, Equatable, Identifiable {
    var id: String { "\(providerFamily ?? "all")-\(topReason)" }
    let providerFamily: String?, topReason: String
    let queuedCount: Int, oldestQueuedAgeMs: Int, globalQueueDepth: Int
    let staleAfterMs: Int, updatedAt: String, isStale: Bool
}

struct SchedulerHealthBannerIssue: Sendable, Equatable {
    enum Kind: String, Sendable { case sustainedBackpressure, staleProjection, dbWriterPressure }
    let kind: Kind, title: String, detail: String, systemImage: String
}

private struct SchedulerReadbackEnvelope: Decodable { let data: SchedulerReadbackData?; let errors: [GraphQLError]? }
private struct SchedulerReadbackData: Decodable {
    let schedulerHealthSummary: SchedulerHealthSummaryPayload?
    let activeExecutionCountsByProvider: [SchedulerProviderActiveCountPayload]
    let queuedBackpressuredCountsByProviderAndReason: [SchedulerQueueSummaryPayload]
}

@MainActor
final class SchedulerHealthViewModel: ObservableObject {
    @Published private(set) var readback: SchedulerHealthReadback?
    @Published private(set) var lastError: DaemonClientError?
    private let client: DaemonLifecycleClient

    init(client: DaemonLifecycleClient) { self.client = client }

    func refresh() async {
        do {
            readback = try await client.schedulerReadback()
            lastError = nil
        } catch let error as DaemonClientError {
            lastError = error
        } catch {
            lastError = .transport(error)
        }
    }

    static func bootstrap() -> SchedulerHealthViewModel {
        SchedulerHealthViewModel(client: DaemonLifecycleClient(endpoint: .operatorDefault()))
    }

    var bannerIssue: SchedulerHealthBannerIssue? { SchedulerHealthPresentation.bannerIssue(for: readback) }
}

enum SchedulerHealthPresentation {
    static func bannerIssue(for readback: SchedulerHealthReadback?) -> SchedulerHealthBannerIssue? {
        guard let health = readback?.health else { return nil }
        if health.isStale {
            return SchedulerHealthBannerIssue(kind: .staleProjection, title: "Scheduler projection stale", detail: "Open Scheduler Health", systemImage: "clock.badge.exclamationmark")
        }
        if isSustainedBackpressure(health) {
            return SchedulerHealthBannerIssue(
                kind: .sustainedBackpressure, title: "System Busy - queued agents",
                detail: "\(health.queuedCount) queued, oldest \(durationLabel(milliseconds: health.oldestQueuedAgeMs))",
                systemImage: "hourglass.circle"
            )
        }
        if let wait = health.dbWriterWaitP95Ms, wait > 0 {
            return SchedulerHealthBannerIssue(kind: .dbWriterPressure, title: "Database writer busy", detail: "p95 wait \(wait) ms", systemImage: "externaldrive.badge.exclamationmark")
        }
        return nil
    }

    private static func isSustainedBackpressure(_ health: SchedulerHealthSummaryPayload) -> Bool {
        guard health.queuedCount > 0 else { return false }
        let state = health.sustainedBackpressureState.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return !["", "none", "clear", "healthy", "idle"].contains(state) || health.oldestQueuedAgeMs >= 5 * 60 * 1000
    }

    static func durationLabel(milliseconds: Int) -> String {
        guard milliseconds > 0 else { return "0s" }
        let seconds = milliseconds / 1000
        if seconds < 60 { return "\(seconds)s" }
        let (m, r) = (seconds / 60, seconds % 60)
        return r == 0 ? "\(m)m" : "\(m)m \(r)s"
    }

    static func reasonLabel(_ reason: String) -> String {
        switch reason {
        case "run_capacity": return "Run at agent limit"
        case "xcode_mcp_capacity": return "Waiting for Xcode MCP slot"
        case "provider_capacity": return "Waiting for provider slot"
        case "global_capacity": return "System agent limit reached"
        case "startup_recovery_backpressure": return "Recovering queued work"
        case "db_writer_capacity": return "Database writer busy"
        default: return reason.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }

    static func hostInterruptionLabel(_ kind: String) -> String {
        switch kind {
        case "system_sleep", "wall_clock_gap": return "Recovering from system sleep"
        case "network_migration": return "Resuming after network change"
        default: return "Recovering interrupted work"
        }
    }

    static func hostInterruptionSymbol(_ kind: String) -> String {
        switch kind {
        case "system_sleep", "wall_clock_gap": return "moon.zzz"
        case "network_migration": return "wifi.exclamationmark"
        default: return "arrow.clockwise.circle"
        }
    }
}

enum DaemonOperatorTokenStore {
    static func resolveOperatorToken() -> String? {
        if let token = ProcessInfo.processInfo.environment["CHAINWORKS_OPERATOR_BEARER_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           !token.isEmpty {
            return token
        }
        let path = ChainworksUserHome.url()
            .appendingPathComponent(".chainworks", isDirectory: true)
            .appendingPathComponent("auth", isDirectory: true)
            .appendingPathComponent("principals.json", isDirectory: false)
        guard let data = try? Data(contentsOf: path),
              let root = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let list = root["principals"] as? [[String: Any]]
        else { return nil }
        return list.first { ($0["class"] as? String) == "operator" && (($0["token"] as? String)?.isEmpty == false) }?["token"] as? String
    }
}

// MARK: - View model

@MainActor
final class DaemonStatusViewModel: ObservableObject {
    @Published private(set) var status: DaemonStatus?
    @Published private(set) var lastError: DaemonClientError?

    private static let defaultStartupRetryDelays =
        Array(repeating: Duration.milliseconds(250), count: 8) + Array(repeating: Duration.seconds(1), count: 28)

    var isUnavailable: Bool { status == nil }
    var shouldDisplayBanner: Bool { status.map { $0.state != .ready } ?? true }

    private let client: DaemonLifecycleClient
    private var subscriptionTask: Task<Void, Never>?

    init(client: DaemonLifecycleClient) { self.client = client }
    deinit { subscriptionTask?.cancel() }

    func refresh() async {
        do {
            status = try await client.snapshot()
            lastError = nil
        } catch let error as DaemonClientError {
            status = nil; lastError = error
        } catch {
            status = nil; lastError = .transport(error)
        }
    }

    func startSnapshotPlusSubscribe(startupRetryDelays: [Duration]? = nil) async {
        subscriptionTask?.cancel()
        await refresh()
        for delay in startupRetryDelays ?? Self.defaultStartupRetryDelays {
            guard status == nil, Self.isTransientStartupError(lastError) else { break }
            do { try await ContinuousClock().sleep(for: delay) } catch { return }
            guard !Task.isCancelled else { return }
            await refresh()
        }

        let subscription = client.subscribe()
        subscriptionTask = Task { [weak self] in
            for await frame in subscription.stream {
                guard !Task.isCancelled, let self else { break }
                switch frame {
                case .success(let status):
                    await MainActor.run { self.apply(frame: status) }
                case .failure(let error):
                    await MainActor.run { self.lastError = error }
                    await self.refresh()
                    return
                }
            }
        }
    }

    private static func isTransientStartupError(_ error: DaemonClientError?) -> Bool {
        switch error {
        case .transport: return true
        case .httpFailure(let status, _): return status == -1 || status == 404 || (502...504).contains(status)
        case .graphqlErrors, .decoding, .malformedURL, .none: return false
        }
    }

    func apply(frame: DaemonStatus) { status = frame; lastError = nil }

    @MainActor
    static func bootstrap() -> DaemonStatusViewModel {
        DaemonStatusViewModel(client: DaemonLifecycleClient(endpoint: .operatorDefault()))
    }
}
