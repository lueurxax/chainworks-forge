// P042 Swift daemon lifecycle client (§5.2 / §5.3 / §7.3).
import Combine
import Darwin
import Foundation

// MARK: - Wire types (mirror domain::lifecycle)

nonisolated enum DaemonLifecycleState: String, Codable, Sendable, CaseIterable {
    case notStarted = "not_started"
    case starting, ready, degraded, restarting, failed, shutdown

    var isLive: Bool { self == .starting || self == .ready || self == .degraded }
    var isTerminal: Bool { self == .failed || self == .shutdown }
}

nonisolated enum DegradedKind: String, Codable, Sendable {
    case backgroundExecutorStalled = "background_executor_stalled", acpRuntimeUnavailable = "acp_runtime_unavailable"
    case staleProjection = "stale_projection", authPrincipalTableUnreadable = "auth_principal_table_unreadable"
    case diskSpaceLow = "disk_space_low"
}

nonisolated enum FailureKind: String, Codable, Sendable {
    case migrationFailed = "migration_failed", schemaNewerThanBinary = "schema_newer_than_binary"
    case backupFailed = "backup_failed", crashLoopBudgetExhausted = "crash_loop_budget_exhausted"
}

nonisolated struct DegradedReason: Codable, Sendable, Equatable {
    let kind: DegradedKind, detail: String, since: Date
}

nonisolated struct FailureReason: Codable, Sendable, Equatable {
    let kind: FailureKind, detail: String, since: Date, backupPath: String?
    enum CodingKeys: String, CodingKey { case kind, detail, since, backupPath = "backup_path" }
}

nonisolated enum XcodeBrokerHealthState: String, Codable, Sendable {
    case disabled, healthy, degraded, failed
}

nonisolated struct XcodeBrokerHealthSnapshot: Codable, Sendable, Equatable {
    let state: XcodeBrokerHealthState, reasonCode: String, canAcquireNewXcodeLeases: Bool
    let activeLeaseCount: Int, initializeQueueDepth: Int, lastTransitionAt: String, operatorMessage: String
    let poolID: String, activeLeases: Int, queuedLeases: Int, maxActiveLeases: Int, maxQueuedLeases: Int
    let brokerDisabled: Bool, backendAvailable: Bool, observationPersistenceFailures: Int
    let staleLeaseCount: Int, backendSessionCount: Int, helperCleanupReapedLeasesTotal: Int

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
    let state: DaemonLifecycleState, schemaVersion: Int, binarySchemaVersion: Int, buildSha: String
    let startedAt: Date?, lastStateChangeAt: Date, degraded: [DegradedReason]
    let startupPhase: String?, startupPhaseStartedAt: Date?, failure: FailureReason?
    let restartCountSinceBoot: Int, pid: Int, xcodeBrokerHealth: XcodeBrokerHealthSnapshot?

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
        if let date = P031ReadBoundaryDateParser.date(from: string) { return date }
        throw DecodingError.dataCorruptedError(in: container, debugDescription: "expected ISO-8601 date; got \(string)")
    }
    return decoder
}

// MARK: - Port & endpoint files (§7.3)

private enum ChainworksUserHome {
    nonisolated static func url() -> URL {
        getpwuid(getuid()).map { URL(fileURLWithPath: String(cString: $0.pointee.pw_dir), isDirectory: true) }
            ?? FileManager.default.homeDirectoryForCurrentUser
    }
}

nonisolated enum DaemonPortFileError: Error, Equatable, CustomStringConvertible {
    case empty(url: URL), nonUtf8(url: URL), invalid(url: URL, text: String)

    var description: String {
        switch self {
        case .empty(let url): "daemon.port is empty at \(url.path)"
        case .nonUtf8(let url): "daemon.port is not valid UTF-8 at \(url.path)"
        case .invalid(let url, let text): "daemon.port contents are not a valid port number (\(text)) at \(url.path)"
        }
    }
}

nonisolated struct DaemonPortFile {
    static let defaultPort: Int = 4000
    static func defaultURL() -> URL { appSupportDirectory().appendingPathComponent("daemon.port", isDirectory: false) }
    static func appSupportDirectory() -> URL { ChainworksUserHome.url().appendingPathComponent("Library/Application Support/Chainworks Forge", isDirectory: true) }

    static func read(at url: URL = defaultURL()) throws -> Int {
        guard let data = try? Data(contentsOf: url) else { return defaultPort }
        guard let text = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) else { throw DaemonPortFileError.nonUtf8(url: url) }
        guard !text.isEmpty else { throw DaemonPortFileError.empty(url: url) }
        guard let port = Int(text), (1...65_535).contains(port) else { throw DaemonPortFileError.invalid(url: url, text: text) }
        return port
    }

    static func baseURL(at url: URL = defaultURL()) throws -> URL { URL(string: "http://127.0.0.1:\(try read(at: url))")! }

    static func write(_ port: Int, at url: URL = defaultURL()) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("\(port)".utf8).write(to: url, options: .atomic)
    }
}

nonisolated struct DaemonEndpointRecord: Decodable, Sendable { let pid: Int32, port: Int }

nonisolated enum DaemonEndpointFile {
    static func defaultURL() -> URL { DaemonPortFile.appSupportDirectory().appendingPathComponent("daemon-endpoint.json", isDirectory: false) }

    static func baseURL(at url: URL = defaultURL(), isLiveDaemonPID: (Int32) -> Bool = defaultIsLiveDaemonPID) throws -> URL? {
        try readLivePort(at: url, isLiveDaemonPID: isLiveDaemonPID).map { URL(string: "http://127.0.0.1:\($0)")! }
    }

    static func readLivePort(at url: URL = defaultURL(), isLiveDaemonPID: (Int32) -> Bool = defaultIsLiveDaemonPID) throws -> Int? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        let record = try JSONDecoder().decode(DaemonEndpointRecord.self, from: data)
        return (1...65_535).contains(record.port) && isLiveDaemonPID(record.pid) ? record.port : nil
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
    case httpFailure(status: Int, body: String), graphqlErrors([String]), decoding(Error), malformedURL(String), transport(Error)

    var description: String {
        switch self {
        case .httpFailure(let status, let body): "daemon HTTP \(status): \(body)"
        case .graphqlErrors(let errors): "daemon GraphQL errors: \(errors.joined(separator: "; "))"
        case .decoding(let error): "daemon response decode: \(error)"
        case .malformedURL(let s): "malformed daemon URL: \(s)"
        case .transport(let error): "daemon transport: \(error)"
        }
    }
}

struct DaemonClientEndpoint: Sendable, Equatable {
    var baseURL: URL, bearerToken: String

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
        return env["CHAINWORKS_UI_TEST_SESSION_ID"]?.isEmpty == false ? env["CHAINWORKS_UI_TEST_DAEMON_FIXTURE_PATH"] : nil
    }
    private struct UITestDaemonFixture: Decodable { let port: Int, operatorToken: String }
    #endif
}

nonisolated enum DaemonGraphQLTransportError: Error {
    case transport(Error), httpFailure(status: Int, body: String)
}

extension DaemonClientEndpoint {
    nonisolated func graphqlWebSocketRequest() -> URLRequest {
        var request = URLRequest(url: graphqlWSURL)
        request.setValue("graphql-transport-ws", forHTTPHeaderField: "Sec-WebSocket-Protocol")
        return request
    }

    nonisolated static func postGraphQL(to endpoint: DaemonClientEndpoint, body: Data, urlSession: URLSession) async throws -> Data {
        var request = URLRequest(url: endpoint.graphqlURL)
        request.httpMethod = "POST"
        request.httpBody = body
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("Bearer \(endpoint.bearerToken)", forHTTPHeaderField: "Authorization")
        let (data, response): (Data, URLResponse)
        do { (data, response) = try await urlSession.data(for: request) }
        catch { throw DaemonGraphQLTransportError.transport(error) }
        guard let http = response as? HTTPURLResponse else {
            throw DaemonGraphQLTransportError.httpFailure(status: -1, body: "no HTTP response")
        }
        guard (200..<300).contains(http.statusCode) else {
            throw DaemonGraphQLTransportError.httpFailure(status: http.statusCode, body: String(data: data, encoding: .utf8) ?? "<binary>")
        }
        return data
    }

    nonisolated static func graphqlConnectionInitFrame(bearerToken: String) throws -> String {
        try encodeJSONString(["type": "connection_init", "payload": ["Authorization": "Bearer \(bearerToken)"]])
    }

    nonisolated static func encodeJSONString(_ object: [String: Any]) throws -> String {
        String(data: try JSONSerialization.data(withJSONObject: object), encoding: .utf8) ?? "{}"
    }

    nonisolated static func graphqlErrorMessages(from object: [String: Any]) -> [String] {
        (object["payload"] as? [[String: Any]])?.compactMap { $0["message"] as? String } ?? []
    }
}

struct DaemonLifecycleClient {
    var endpoint: DaemonClientEndpoint, urlSession: URLSession

    init(endpoint: DaemonClientEndpoint, urlSession: URLSession = .shared) {
        self.endpoint = endpoint; self.urlSession = urlSession
    }

    private func postGraphQL(query: String) async throws -> Data {
        let body = try JSONSerialization.data(withJSONObject: ["query": query])
        do { return try await DaemonClientEndpoint.postGraphQL(to: endpoint, body: body, urlSession: urlSession) }
        catch DaemonGraphQLTransportError.transport(let error) { throw DaemonClientError.transport(error) }
        catch DaemonGraphQLTransportError.httpFailure(let status, let body) { throw DaemonClientError.httpFailure(status: status, body: body) }
    }

    func snapshot() async throws -> DaemonStatus { try Self.decodeSnapshot(await postGraphQL(query: Self.snapshotQuery)) }
    func schedulerReadback() async throws -> SchedulerHealthReadback { try Self.decodeSchedulerReadback(await postGraphQL(query: Self.schedulerReadbackQuery)) }
    func storageDiagnosticsSnapshots() async throws -> DaemonStorageDiagnosticsSnapshots { try Self.decodeStorageDiagnosticsSnapshots(await postGraphQL(query: Self.storageDiagnosticsQuery)) }

    private static func decodingError(_ message: String) -> DaemonClientError {
        .decoding(NSError(domain: "DaemonClient", code: -1, userInfo: [NSLocalizedDescriptionKey: message]))
    }

    private static func decodeEnvelope<T: Decodable>(_ type: T.Type, from data: Data, missingMessage: String) throws -> T {
        let envelope: GraphQLEnvelope<T>
        do { envelope = try JSONDecoder().decode(GraphQLEnvelope<T>.self, from: data) } catch { throw DaemonClientError.decoding(error) }
        if let errors = envelope.errors, !errors.isEmpty { throw DaemonClientError.graphqlErrors(errors.map(\.message)) }
        guard let payload = envelope.data else { throw decodingError(missingMessage) }
        return payload
    }

    static func decodeSnapshot(_ data: Data) throws -> DaemonStatus {
        let snapshot = try decodeEnvelope(SnapshotData.self, from: data, missingMessage: "data.daemonStatus missing").daemonStatus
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
        let payload = try decodeEnvelope(SchedulerReadbackData.self, from: data, missingMessage: "scheduler readback data missing")
        return SchedulerHealthReadback(
            health: payload.schedulerHealthSummary,
            activeProviders: payload.activeExecutionCountsByProvider,
            queueSummaries: payload.queuedBackpressuredCountsByProviderAndReason
        )
    }

    func subscribe() -> DaemonSubscription {
        DaemonSubscription(socket: urlSession.webSocketTask(with: Self.subscribeRequest(for: endpoint)), bearerToken: endpoint.bearerToken)
    }

    static func subscribeRequest(for endpoint: DaemonClientEndpoint) -> URLRequest {
        endpoint.graphqlWebSocketRequest()
    }
}

struct DaemonStorageDiagnosticsSnapshots: Sendable, Equatable { let storageHealthData: Data, evidenceSpoolSummaryData: Data? }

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

    deinit { readerTask.cancel(); socket.cancel(with: .goingAway, reason: nil) }

    /// A refused feed must not look like a lost connection, which is worth one reconnect.
    static func receptionError(closeCode: Int, error: Error) -> DaemonClientError {
        switch closeCode {
        case 1008, 4401, 4403: .graphqlErrors(["daemon subscriptions not permitted"])
        case 1002, 1003: .graphqlErrors(["daemon subscription protocol error"])
        default: .transport(error)
        }
    }

    private static func drive(
        socket: URLSessionWebSocketTask, bearerToken: String,
        continuation: AsyncStream<Result<DaemonStatus, DaemonClientError>>.Continuation
    ) async {
        func failTransport(_ error: Error) { continuation.yield(.failure(.transport(error))); continuation.finish() }
        socket.resume()
        do { try await socket.send(.string(DaemonClientEndpoint.graphqlConnectionInitFrame(bearerToken: bearerToken))) }
        catch { failTransport(error); return }

        while !Task.isCancelled {
            let msg: URLSessionWebSocketTask.Message
            do { msg = try await socket.receive() } catch {
                continuation.yield(.failure(receptionError(closeCode: socket.closeCode.rawValue, error: error)))
                continuation.finish(); return
            }
            guard case .string(let text) = msg, let data = text.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let type = obj["type"] as? String else { continue }

            switch type {
            case "connection_ack":
                let subscribe: [String: Any] = ["id": "daemon-status-1", "type": "subscribe", "payload": ["query": "subscription { daemonStatusChanged { json } }"]]
                do { try await socket.send(.string(DaemonClientEndpoint.encodeJSONString(subscribe))) } catch { failTransport(error); return }
            case "next":
                guard let payload = obj["payload"] as? [String: Any], let data = payload["data"] as? [String: Any],
                      let status = data["daemonStatusChanged"] as? [String: Any], let json = status["json"] as? String,
                      let jsonData = json.data(using: .utf8) else { continue }
                do { continuation.yield(.success(try daemonJSONDecoder().decode(DaemonStatus.self, from: jsonData))) }
                catch { continuation.yield(.failure(.decoding(error))) }
            case "complete":
                continuation.finish(); return
            case "error":
                let messages = DaemonClientEndpoint.graphqlErrorMessages(from: obj)
                continuation.yield(.failure(.graphqlErrors(messages))); continuation.finish(); return
            case "ping":
                if let pong = try? DaemonClientEndpoint.encodeJSONString(["type": "pong"]) {
                    _ = try? await socket.send(.string(pong))
                }
            default: continue
            }
        }
    }
}

private struct GraphQLEnvelope<T: Decodable>: Decodable { let data: T?, errors: [GraphQLError]? }
private struct SnapshotData: Decodable { let daemonStatus: SnapshotPayload }
private struct SnapshotPayload: Decodable { let json: String }
private struct GraphQLError: Decodable { let message: String }

struct SchedulerHealthReadback: Sendable, Equatable {
    let health: SchedulerHealthSummaryPayload?, activeProviders: [SchedulerProviderActiveCountPayload], queueSummaries: [SchedulerQueueSummaryPayload]
}

struct SchedulerHealthSummaryPayload: Decodable, Sendable, Equatable {
    let queuedCount: Int, oldestQueuedAgeMs: Int, globalQueueDepth: Int, activeAgentExecutions: Int
    let dbWriterWaitP95Ms: Int?, commandLatencyP95MsJson: String?, lastHostInterruptionEpochId: String?
    let sustainedBackpressureState: String, staleAfterMs: Int, updatedAt: String, isStale: Bool
}

struct SchedulerProviderActiveCountPayload: Decodable, Sendable, Equatable, Identifiable {
    var id: String { providerFamily }
    let providerFamily: String, activeCount: Int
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

private struct SchedulerReadbackData: Decodable {
    let schedulerHealthSummary: SchedulerHealthSummaryPayload?
    let activeExecutionCountsByProvider: [SchedulerProviderActiveCountPayload]
    let queuedBackpressuredCountsByProviderAndReason: [SchedulerQueueSummaryPayload]
}

@MainActor
final class SchedulerHealthViewModel: ObservableObject {
    @Published private(set) var readback: SchedulerHealthReadback?
    @Published private(set) var lastError: DaemonClientError?
    private let makeClient: @MainActor () -> DaemonLifecycleClient
    private var readEpoch = UUID()

    init(client: DaemonLifecycleClient) { makeClient = { client } }
    private init(makeClient: @escaping @MainActor () -> DaemonLifecycleClient) { self.makeClient = makeClient }

    func refresh() async {
        let epoch = UUID()
        readEpoch = epoch
        do {
            let result = try await makeClient().schedulerReadback()
            guard readEpoch == epoch else { return }
            readback = result; lastError = nil
        } catch {
            guard readEpoch == epoch else { return }
            readback = nil; lastError = (error as? DaemonClientError) ?? .transport(error)
        }
    }

    static func bootstrap(
        connection: P116OperatorConnection = P116OperatorConnection(),
        client: @escaping @MainActor (DaemonClientEndpoint) -> DaemonLifecycleClient = { DaemonLifecycleClient(endpoint: $0) }
    ) -> SchedulerHealthViewModel {
        SchedulerHealthViewModel(makeClient: { client(connection.lifecycleEndpoint()) })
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
        case "run_capacity": "Run at agent limit"
        case "xcode_mcp_capacity": "Waiting for Xcode MCP slot"
        case "provider_capacity": "Waiting for provider slot"
        case "global_capacity": "System agent limit reached"
        case "startup_recovery_backpressure": "Recovering queued work"
        case "db_writer_capacity": "Database writer busy"
        default: reason.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }

    static func hostInterruptionLabel(_ kind: String) -> String {
        switch kind {
        case "system_sleep", "wall_clock_gap": "Recovering from system sleep"
        case "network_migration": "Resuming after network change"
        default: "Recovering interrupted work"
        }
    }

    static func hostInterruptionSymbol(_ kind: String) -> String {
        switch kind {
        case "system_sleep", "wall_clock_gap": "moon.zzz"
        case "network_migration": "wifi.exclamationmark"
        default: "arrow.clockwise.circle"
        }
    }
}

enum DaemonOperatorTokenStore {
    static func resolveOperatorToken() -> String? {
        if let token = ProcessInfo.processInfo.environment["CHAINWORKS_OPERATOR_BEARER_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            return token
        }
        let path = ChainworksUserHome.url().appendingPathComponent(".chainworks/auth/principals.json", isDirectory: false)
        guard let data = try? Data(contentsOf: path),
              let root = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let list = root["principals"] as? [[String: Any]] else { return nil }
        return list.first { ($0["class"] as? String) == "operator" && (($0["token"] as? String)?.isEmpty == false) }?["token"] as? String
    }
}

// MARK: - View model

@MainActor
final class DaemonStatusViewModel: ObservableObject {
    @Published private(set) var status: DaemonStatus?
    @Published private(set) var lastError: DaemonClientError?
    /// Separate from `lastError`: a healthy snapshot does not mean the live feed is back.
    @Published private(set) var subscriptionError: DaemonClientError?
    private static let defaultStartupRetryDelays = Array(repeating: Duration.milliseconds(250), count: 8) + Array(repeating: Duration.seconds(1), count: 28)

    var isUnavailable: Bool { status == nil }
    var shouldDisplayBanner: Bool { status.map { $0.state != .ready || subscriptionError != nil } ?? true }

    private let makeClient: @MainActor () -> DaemonLifecycleClient
    private let subscribe: @MainActor (DaemonLifecycleClient) -> AsyncStream<Result<DaemonStatus, DaemonClientError>>
    private let followsDiscovery: Bool
    private var subscriptionTask: Task<Void, Never>?
    private var subscriptionEndpoint: DaemonClientEndpoint?
    private var wantsSubscription = false
    private var streamEpoch = UUID()
    private var readEpoch = UUID()
    private var canRebind = true

    init(client: DaemonLifecycleClient) {
        makeClient = { client }; subscribe = Self.liveFrames; followsDiscovery = false
    }
    private init(
        makeClient: @escaping @MainActor () -> DaemonLifecycleClient,
        subscribe: @escaping @MainActor (DaemonLifecycleClient) -> AsyncStream<Result<DaemonStatus, DaemonClientError>>
    ) {
        self.makeClient = makeClient; self.subscribe = subscribe; followsDiscovery = true
    }
    deinit { subscriptionTask?.cancel() }

    func refresh() async {
        canRebind = true
        guard let client = await refreshSnapshot(), followsDiscovery, wantsSubscription else { return }
        if subscriptionTask == nil || subscriptionEndpoint != client.endpoint { openSubscription(client) }
    }

    /// The client that answered, or nil when the read failed or a newer one took over.
    private func refreshSnapshot() async -> DaemonLifecycleClient? {
        let epoch = UUID(), client = makeClient()
        readEpoch = epoch
        do {
            let result = try await client.snapshot()
            guard readEpoch == epoch else { return nil }
            status = result; lastError = nil
            return client
        } catch {
            guard readEpoch == epoch else { return nil }
            status = nil; lastError = (error as? DaemonClientError) ?? .transport(error)
            return nil
        }
    }

    func startSnapshotPlusSubscribe(startupRetryDelays: [Duration]? = nil) async {
        let startupEpoch = UUID()
        streamEpoch = startupEpoch; wantsSubscription = false
        subscriptionTask?.cancel(); subscriptionTask = nil; subscriptionError = nil
        await refresh()
        for delay in startupRetryDelays ?? Self.defaultStartupRetryDelays {
            guard streamEpoch == startupEpoch, status == nil, Self.isTransientStartupError(lastError) else { break }
            do { try await ContinuousClock().sleep(for: delay) } catch { return }
            guard !Task.isCancelled else { return }
            await refresh()
        }
        guard !Task.isCancelled, streamEpoch == startupEpoch else { return }
        wantsSubscription = true
        openSubscription(makeClient())
    }

    private func openSubscription(_ client: DaemonLifecycleClient) {
        subscriptionTask?.cancel()
        let epoch = UUID(), frames = subscribe(client)
        streamEpoch = epoch; subscriptionEndpoint = client.endpoint
        subscriptionTask = Task { [weak self] in
            var ending = DaemonClientError.transport(URLError(.networkConnectionLost))
            read: for await frame in frames {
                guard !Task.isCancelled, let self, self.streamEpoch == epoch else { return }
                switch frame {
                case .success(let status): self.apply(frame: status)
                case .failure(let error): ending = error; break read
                }
            }
            await self?.feedEnded(ending, epoch: epoch, endpoint: client.endpoint)
        }
    }

    /// Reopens the feed at most once, and only when the daemon moved to another endpoint.
    private func feedEnded(_ error: DaemonClientError, epoch: UUID, endpoint: DaemonClientEndpoint) async {
        guard !Task.isCancelled, streamEpoch == epoch else { return }
        subscriptionError = error; subscriptionTask = nil
        let current = await refreshSnapshot()
        guard !Task.isCancelled, streamEpoch == epoch, followsDiscovery, wantsSubscription, canRebind,
              Self.isTransientStartupError(error), let current, current.endpoint != endpoint else { return }
        canRebind = false
        openSubscription(current)
    }

    static func liveFrames(_ client: DaemonLifecycleClient) -> AsyncStream<Result<DaemonStatus, DaemonClientError>> {
        let subscription = client.subscribe()
        return AsyncStream { continuation in
            let task = Task {
                for await frame in subscription.stream { continuation.yield(frame) }
                continuation.finish()
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    private static func isTransientStartupError(_ error: DaemonClientError?) -> Bool {
        switch error {
        case .transport: true
        case .httpFailure(let status, _): status == -1 || status == 404 || (502...504).contains(status)
        case .graphqlErrors, .decoding, .malformedURL, .none: false
        }
    }

    func apply(frame: DaemonStatus) { status = frame; lastError = nil; subscriptionError = nil }

    static func bootstrap(
        connection: P116OperatorConnection = P116OperatorConnection(),
        client: @escaping @MainActor (DaemonClientEndpoint) -> DaemonLifecycleClient = { DaemonLifecycleClient(endpoint: $0) },
        subscription: @escaping @MainActor (DaemonLifecycleClient) -> AsyncStream<Result<DaemonStatus, DaemonClientError>> = DaemonStatusViewModel.liveFrames
    ) -> DaemonStatusViewModel {
        DaemonStatusViewModel(makeClient: { client(connection.lifecycleEndpoint()) }, subscribe: subscription)
    }
}
