import Darwin
import Foundation

/// A manually configured server stays bound to its URL. The packaged daemon may
/// change port after restart, so its endpoint counts only while the live discovery
/// record names it. Which store it serves is answered by the daemon itself.
struct P116DecisionDestination: Equatable {
    let endpoint: DaemonClientEndpoint
    /// The live packaged daemon behind `endpoint`, or nil when discovery cannot confirm one.
    let daemonPID: Int32?

    init(endpoint: DaemonClientEndpoint, record: URL, isLiveDaemonPID: (Int32) -> Bool = DaemonEndpointFile.defaultIsLiveDaemonPID) {
        self.endpoint = endpoint
        guard let data = try? Data(contentsOf: record),
              let daemon = try? JSONDecoder().decode(DaemonEndpointRecord.self, from: data),
              (1...65_535).contains(daemon.port),
              endpoint.baseURL.absoluteString == "http://127.0.0.1:\(daemon.port)",
              isLiveDaemonPID(daemon.pid), Self.ownsListener(daemon) else {
            daemonPID = nil
            return
        }
        daemonPID = daemon.pid
    }

    static func current() -> Self { Self(endpoint: .operatorDefault(), record: DaemonEndpointFile.defaultURL()) }

    /// A live daemon that lost its port must not lend its trust to whoever listens there now.
    private static func ownsListener(_ daemon: DaemonEndpointRecord) -> Bool {
        let stride = MemoryLayout<proc_fdinfo>.stride
        let size = proc_pidinfo(daemon.pid, PROC_PIDLISTFDS, 0, nil, 0)
        guard size > 0 else { return false }
        var entries = [proc_fdinfo](repeating: proc_fdinfo(), count: Int(size) / stride + 16)
        let bytes = entries.withUnsafeMutableBytes { proc_pidinfo(daemon.pid, PROC_PIDLISTFDS, 0, $0.baseAddress, Int32($0.count)) }
        guard bytes > 0 else { return false }
        return entries.prefix(Int(bytes) / stride).contains { entry in
            var socket = socket_fdinfo()
            let length = Int32(MemoryLayout.size(ofValue: socket))
            guard Int32(entry.proc_fdtype) == PROX_FDTYPE_SOCKET,
                  proc_pidfdinfo(daemon.pid, entry.proc_fd, PROC_PIDFDSOCKETINFO, &socket, length) == length,
                  socket.psi.soi_family == AF_INET, socket.psi.soi_kind == SOCKINFO_TCP else { return false }
            let tcp = socket.psi.soi_proto.pri_tcp
            return tcp.tcpsi_state == TSI_S_LISTEN
                && tcp.tcpsi_ini.insi_laddr.ina_46.i46a_addr4.s_addr == inet_addr("127.0.0.1")
                && Int(UInt16(bigEndian: UInt16(truncatingIfNeeded: tcp.tcpsi_ini.insi_lport))) == daemon.port
        }
    }
}

/// Follows the packaged daemon across restarts, but only to the store and principal
/// this app saw first.
@MainActor
final class P116OperatorConnection {
    let discover: @MainActor () -> P116DecisionDestination
    let transport: @MainActor (DaemonClientEndpoint) -> any P031GraphQLReadTransport
    private var accepted: (destination: P116DecisionDestination, identity: P116OperatorIdentity)?

    init(discover: @escaping @MainActor () -> P116DecisionDestination = P116DecisionDestination.current,
         transport: @escaping @MainActor (DaemonClientEndpoint) -> any P031GraphQLReadTransport = { P031URLSessionGraphQLReadTransport(endpoint: $0) }) {
        self.discover = discover
        self.transport = transport
    }

    /// Always asks `destination` itself. Discovery must still name it once the answer arrives.
    func identify(_ destination: P116DecisionDestination) async throws -> P116OperatorIdentity {
        let identity = try await P116HumanReadClient(transport: transport(destination.endpoint)).identity()
        guard discover() == destination, accepted == nil || accepted?.identity == identity else { throw P116PresentationError.unverifiedServer }
        if destination.daemonPID != nil { accepted = (destination, identity) }
        return identity
    }

    /// One process keeps one store, so its identity is read again only after discovery changes.
    func resolve() async throws -> (destination: P116DecisionDestination, identity: P116OperatorIdentity) {
        let destination = discover()
        guard destination.daemonPID != nil else { throw P116PresentationError.unverifiedServer }
        if let accepted, accepted.destination == destination { return accepted }
        return (destination, try await identify(destination))
    }

    /// Development and fixture daemons publish no discovery record. Ordinary reads may use
    /// them until a packaged store has been seen; saved material and its decisions never do.
    func readable() async throws -> P116DecisionDestination {
        let destination = discover()
        return destination.daemonPID == nil && accepted == nil ? destination : try await resolve().destination
    }

    // Public lifecycle reads must also work before the store and principals exist.
    func lifecycleEndpoint() -> DaemonClientEndpoint { discover().endpoint }

    func send(_ request: P031GraphQLReadRequest) async throws -> Data {
        if request.operationName == "P031DaemonStatus" { return try await transport(lifecycleEndpoint()).send(request) }
        let destination = request.operationName == "P117HumanFile" ? try await resolve().destination : try await readable()
        let data = try await transport(destination.endpoint).send(request)
        guard discover() == destination else { throw P116PresentationError.unverifiedServer }
        return data
    }
}

nonisolated struct P116ManagedGraphQLReadTransport: P031GraphQLReadTransport {
    let connection: P116OperatorConnection
    func send(_ request: P031GraphQLReadRequest) async throws -> Data { try await connection.send(request) }
}

nonisolated struct P116ManagedGraphQLSubscriptionTransport: P031GraphQLSubscriptionTransport {
    let connection: P116OperatorConnection
    /// The socket stays with the process that was resolved, so frames need no further checks.
    func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error> {
        AsyncThrowingStream(bufferingPolicy: .bufferingNewest(256)) { continuation in
            let task = Task { @MainActor in
                do {
                    let destination = try await connection.readable()
                    for try await data in P031URLSessionGraphQLSubscriptionTransport(endpoint: destination.endpoint).subscribe(request) {
                        continuation.yield(data)
                    }
                    continuation.finish()
                } catch { continuation.finish(throwing: error) }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}
