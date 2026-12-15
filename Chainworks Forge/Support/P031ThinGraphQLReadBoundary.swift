import Foundation

enum P031GraphQLReadBoundaryError: Error, Equatable, CustomStringConvertible, LocalizedError {
  case emptyDocument, unsupportedOperation(String), queryOperationRequired(String)
  case subscriptionOperationRequired(String), mutationOperationForbidden(String)
  case forbiddenOperationName(String), operationNameNotFound(String)
  case httpFailure(status: Int, body: String), graphqlErrors([String])
  case missingData(String), decodingFailed(String), transportFailed(String)

  var description: String {
    switch self {
    case .emptyDocument: return "P031 GraphQL read request is empty"
    case .unsupportedOperation(let k): return "P031 GraphQL request must be a query or subscription, got \(k)"
    case .queryOperationRequired(let n): return "P031 GraphQL HTTP read client requires a query operation, got \(n)"
    case .subscriptionOperationRequired(let n): return "P031 GraphQL subscription client requires a subscription operation, got \(n)"
    case .mutationOperationForbidden(let n): return "P031/P072 UI must not execute forbidden GraphQL mutation operation \(n)"
    case .forbiddenOperationName(let n): return "P031 UI read operation name looks like removed write/control plumbing: \(n)"
    case .operationNameNotFound(let n): return "P031 GraphQL document does not contain named operation \(n)"
    case .httpFailure(let status, let body): return "P031 GraphQL read HTTP \(status): \(body)"
    case .graphqlErrors(let errors): return "P031 GraphQL read errors: \(errors.joined(separator: "; "))"
    case .missingData(let n): return "P031 GraphQL read response for \(n) did not include data"
    case .decodingFailed(let msg): return "P031 GraphQL read response decode failed: \(msg)"
    case .transportFailed(let msg): return "P031 GraphQL read transport failed: \(msg)"
    }
  }

  var errorDescription: String? { description }
}

enum P031GraphQLOperationKind: String, Codable, Equatable, Sendable {
  case query, subscription, mutation
}

struct P031GraphQLReadRequest: Equatable, Sendable {
  let operationName: String
  let document: String
  let variables: [String: P031GraphQLVariableValue]
  let operationKind: P031GraphQLOperationKind

  nonisolated init(
    operationName: String,
    document: String,
    variables: [String: P031GraphQLVariableValue] = [:]
  ) throws {
    let normalizedName = operationName.trimmingCharacters(in: .whitespacesAndNewlines)
    let normalizedDocument = document.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !normalizedName.isEmpty, !normalizedDocument.isEmpty else {
      throw P031GraphQLReadBoundaryError.emptyDocument
    }
    if Self.isForbiddenOperationName(normalizedName) {
      throw P031GraphQLReadBoundaryError.forbiddenOperationName(normalizedName)
    }

    let operations = try Self.operations(in: normalizedDocument)
    if let forbidden = operations.compactMap(\.name).first(where: Self.isForbiddenOperationName) {
      throw P031GraphQLReadBoundaryError.forbiddenOperationName(forbidden)
    }
    guard let requested = operations.first(where: { $0.name == normalizedName }) else {
      throw P031GraphQLReadBoundaryError.operationNameNotFound(normalizedName)
    }
    switch requested.keyword {
    case "query": operationKind = .query
    case "subscription": operationKind = .subscription
    case "mutation":
      // Reject documents with more than one mutation to prevent multi-operation allowlist bypass.
      guard operations.filter({ $0.keyword == "mutation" }).count == 1,
            Self.isAllowedApprovalMutationDocument(normalizedDocument)
      else {
        throw P031GraphQLReadBoundaryError.mutationOperationForbidden(normalizedName)
      }
      operationKind = .mutation
    default:
      throw P031GraphQLReadBoundaryError.unsupportedOperation(requested.keyword)
    }

    self.operationName = normalizedName
    self.document = normalizedDocument
    self.variables = variables
  }

  nonisolated private static func readName(in s: String, from index: inout String.Index) -> String {
    let start = index
    index = s.index(after: index)
    while index < s.endIndex, isGraphQLNameContinue(s[index]) { index = s.index(after: index) }
    return String(s[start..<index])
  }

  nonisolated private static func operations(in document: String) throws -> [(keyword: String, name: String?)] {
    let scan = document.maskingGraphQLIgnoredTextForP031OperationScan()
    var ops: [(keyword: String, name: String?)] = []
    var index = scan.startIndex
    var braceDepth = 0
    var acceptingDefinition = true

    while index < scan.endIndex {
      let c = scan[index]
      if c == "{" {
        braceDepth += 1; acceptingDefinition = false; index = scan.index(after: index); continue
      }
      if c == "}" {
        braceDepth = max(0, braceDepth - 1); acceptingDefinition = braceDepth == 0
        index = scan.index(after: index); continue
      }
      guard isGraphQLNameStart(c) else { index = scan.index(after: index); continue }
      let token = readName(in: scan, from: &index).lowercased()
      guard braceDepth == 0, acceptingDefinition else { continue }
      switch token {
      case "query", "subscription", "mutation":
        var nameIdx = index
        while nameIdx < scan.endIndex, scan[nameIdx].isWhitespace { nameIdx = scan.index(after: nameIdx) }
        let opName = (nameIdx < scan.endIndex && isGraphQLNameStart(scan[nameIdx])) ? readName(in: scan, from: &nameIdx) : nil
        ops.append((token, opName))
        acceptingDefinition = false
      case "fragment": acceptingDefinition = false
      default: continue
      }
    }

    guard !ops.isEmpty else {
      throw P031GraphQLReadBoundaryError.unsupportedOperation("missing operation keyword")
    }
    return ops
  }

  nonisolated fileprivate static func isGraphQLNameStart(_ character: Character) -> Bool {
    guard let s = character.unicodeScalars.first, character.unicodeScalars.count == 1 else { return false }
    return s.value == 95 || (65...90).contains(s.value) || (97...122).contains(s.value)
  }

  nonisolated fileprivate static func isGraphQLNameContinue(_ character: Character) -> Bool {
    guard let s = character.unicodeScalars.first, character.unicodeScalars.count == 1 else { return false }
    return isGraphQLNameStart(character) || (48...57).contains(s.value)
  }

  nonisolated private static func isForbiddenOperationName(_ operationName: String) -> Bool {
    let lower = operationName.lowercased()
    return [
      "mutation", "createidea", "startrun", "cancelrun", "retrystage", "resolveapproval",
      "runsteward", "resetsession", "resumerun", "clonerun", "comparerun", "launchexperiment",
      "runtimehealth", "agentreset", "resetagent", "commandreceipt", "clientcommandid",
    ].contains { lower.contains($0) }
  }

  nonisolated private static func isAllowedApprovalMutationDocument(_ document: String) -> Bool {
    let scan = document.maskingGraphQLIgnoredTextForP031OperationScan()
    let allowed: Set<String> = ["approveApproval", "rejectApproval"]
    guard let rootFields = mutationRootSelectionFields(in: scan), rootFields.count == 1 else { return false }
    return allowed.contains(rootFields[0])
  }

  // Extracts root-level selection field names from the single mutation body (rejects aliases and fragments).
  nonisolated private static func mutationRootSelectionFields(in scan: String) -> [String]? {
    var index = scan.startIndex
    var globalDepth = 0

    while index < scan.endIndex {
      let c = scan[index]
      if c == "{" { globalDepth += 1; index = scan.index(after: index); continue }
      if c == "}" { globalDepth = max(0, globalDepth - 1); index = scan.index(after: index); continue }
      guard isGraphQLNameStart(c) else { index = scan.index(after: index); continue }

      let token = readName(in: scan, from: &index).lowercased()
      guard globalDepth == 0, token == "mutation" else { continue }

      var parenDepth = 0
      var foundBody = false
      while index < scan.endIndex {
        let bc = scan[index]
        if bc == "(" { parenDepth += 1 }
        else if bc == ")" { parenDepth = max(0, parenDepth - 1) }
        else if bc == "{", parenDepth == 0 {
          index = scan.index(after: index); foundBody = true; globalDepth = 1; break
        }
        index = scan.index(after: index)
      }
      guard foundBody else { continue }

      var fields: [String] = []
      var bodyParenDepth = 0
      while index < scan.endIndex, globalDepth > 0 {
        let bc = scan[index]
        if bc == "(" { bodyParenDepth += 1; index = scan.index(after: index); continue }
        if bc == ")" { bodyParenDepth = max(0, bodyParenDepth - 1); index = scan.index(after: index); continue }
        if bc == "{" { if bodyParenDepth == 0 { globalDepth += 1 }; index = scan.index(after: index); continue }
        if bc == "}" {
          if bodyParenDepth == 0 { globalDepth -= 1; if globalDepth == 0 { break } }
          index = scan.index(after: index); continue
        }
        if globalDepth == 1, bodyParenDepth == 0, bc == "." { return nil }
        guard globalDepth == 1, bodyParenDepth == 0, isGraphQLNameStart(bc) else {
          index = scan.index(after: index); continue
        }
        let fieldToken = readName(in: scan, from: &index)
        var peekIdx = index
        while peekIdx < scan.endIndex, scan[peekIdx].isWhitespace { peekIdx = scan.index(after: peekIdx) }
        if peekIdx < scan.endIndex, scan[peekIdx] == ":" { return nil }
        if fieldToken != "on" { fields.append(fieldToken) }
      }
      return fields.isEmpty ? nil : fields
    }
    return nil
  }
}

extension String {
  nonisolated fileprivate func maskingGraphQLIgnoredTextForP031OperationScan() -> String {
    var masked = ""
    masked.reserveCapacity(count)
    var index = startIndex

    func maskOne() {
      masked.append(self[index] == "\n" ? "\n" : " ")
      index = self.index(after: index)
    }

    func isTripleQuote(at pos: String.Index) -> Bool {
      guard pos < endIndex, self[pos] == "\"" else { return false }
      let s2 = self.index(after: pos)
      guard s2 < endIndex, self[s2] == "\"" else { return false }
      let s3 = self.index(after: s2)
      return s3 < endIndex && self[s3] == "\""
    }

    while index < endIndex {
      let c = self[index]
      if c == "#" {
        while index < endIndex, self[index] != "\n" { maskOne() }
        continue
      }
      if c == "\"" {
        if isTripleQuote(at: index) {
          for _ in 0..<3 { maskOne() }
          while index < endIndex {
            if isTripleQuote(at: index) { for _ in 0..<3 { maskOne() }; break }
            maskOne()
          }
          continue
        }
        maskOne()
        while index < endIndex {
          let sc = self[index]
          maskOne()
          if sc == "\\" { if index < endIndex { maskOne() } else { break } }
          else if sc == "\"" { break }
        }
        continue
      }
      masked.append(c)
      index = self.index(after: index)
    }
    return masked
  }
}

indirect enum P031GraphQLVariableValue: Equatable, Sendable {
  case string(String), int(Int), double(Double), bool(Bool), null
  case array([P031GraphQLVariableValue]), object([String: P031GraphQLVariableValue])

  var jsonValue: Any {
    switch self {
    case .string(let v): return v
    case .int(let v): return v
    case .double(let v): return v
    case .bool(let v): return v
    case .null: return NSNull()
    case .array(let vs): return vs.map(\.jsonValue)
    case .object(let vs): return vs.mapValues(\.jsonValue)
    }
  }
}

extension P031GraphQLVariableValue:
  ExpressibleByStringLiteral, ExpressibleByIntegerLiteral, ExpressibleByFloatLiteral,
  ExpressibleByBooleanLiteral, ExpressibleByNilLiteral, ExpressibleByArrayLiteral,
  ExpressibleByDictionaryLiteral
{
  init(stringLiteral value: String) { self = .string(value) }
  init(integerLiteral value: Int) { self = .int(value) }
  init(floatLiteral value: Double) { self = .double(value) }
  init(booleanLiteral value: Bool) { self = .bool(value) }
  init(nilLiteral: ()) { self = .null }
  init(arrayLiteral elements: P031GraphQLVariableValue...) { self = .array(elements) }
  init(dictionaryLiteral elements: (String, P031GraphQLVariableValue)...) {
    self = .object(Dictionary(uniqueKeysWithValues: elements))
  }
}

extension Dictionary where Key == String, Value == P031GraphQLVariableValue {
  var p031JSONObject: [String: Any] { mapValues(\.jsonValue) }
}

protocol P031GraphQLReadTransport: Sendable {
  func send(_ request: P031GraphQLReadRequest) async throws -> Data
}

protocol P031GraphQLSubscriptionTransport: Sendable {
  nonisolated func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error>
}

enum P031GraphQLWebSocketFrameAction: Equatable, Sendable {
  case acknowledge, next(Data), complete, ignore
}

struct P031GraphQLReadClient<Transport: P031GraphQLReadTransport>: Sendable {
  let transport: Transport

  func execute(
    operationName: String,
    document: String,
    variables: [String: P031GraphQLVariableValue] = [:]
  ) async throws -> Data {
    let request = try P031GraphQLReadRequest(operationName: operationName, document: document, variables: variables)
    guard request.operationKind == .query else {
      throw P031GraphQLReadBoundaryError.queryOperationRequired(operationName)
    }
    return try await transport.send(request)
  }

  func execute<Payload: Decodable>(
    _ payloadType: Payload.Type,
    operationName: String,
    document: String,
    variables: [String: P031GraphQLVariableValue] = [:]
  ) async throws -> Payload {
    let data = try await execute(operationName: operationName, document: document, variables: variables)
    return try P031GraphQLResponseDecoder.decode(payloadType, from: data, operationName: operationName)
  }
}

enum P072ApprovalDecisionAction: Equatable, Sendable {
  case approve
  case reject(reason: String)
}

struct P072ApprovalMutationResult: Decodable, Equatable, Sendable {
  let approval: P031ApprovalReadModel
  let journalID: String
  /// Typed conflict/idempotency result code when the server supports it; nil for success.
  let conflictResultCode: P085MutationConflictResultCode?

  enum CodingKeys: String, CodingKey {
    case approval, journalID = "journalId", conflictResultCodeRaw = "conflictResultCode"
  }

  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    approval = try c.decode(P031ApprovalReadModel.self, forKey: .approval)
    journalID = try c.decode(String.self, forKey: .journalID)
    conflictResultCode = try c.decodeIfPresent(String.self, forKey: .conflictResultCodeRaw)
      .map(P085MutationConflictResultCode.fromRaw)
  }
}

struct P072ApprovalMutationClient<Transport: P031GraphQLReadTransport>: Sendable {
  let transport: Transport

  func approve(approvalID: String, idempotencyKey: String) async throws -> P072ApprovalMutationResult {
    try await execute(
      P072ApproveApprovalPayload.self,
      operationName: "P072ApproveApproval",
      document: P031GraphQLDocuments.approveApproval,
      variables: ["approvalId": .string(approvalID), "requestId": .string(idempotencyKey)]
    ).approveApproval
  }

  func reject(approvalID: String, reason: String, idempotencyKey: String) async throws -> P072ApprovalMutationResult {
    try await execute(
      P072RejectApprovalPayload.self,
      operationName: "P072RejectApproval",
      document: P031GraphQLDocuments.rejectApproval,
      variables: [
        "approvalId": .string(approvalID),
        "reason": .string(reason),
        "requestId": .string(idempotencyKey),
      ]
    ).rejectApproval
  }

  private func execute<Payload: Decodable>(
    _ payloadType: Payload.Type,
    operationName: String,
    document: String,
    variables: [String: P031GraphQLVariableValue]
  ) async throws -> Payload {
    let request = try P031GraphQLReadRequest(operationName: operationName, document: document, variables: variables)
    guard request.operationKind == .mutation else {
      throw P031GraphQLReadBoundaryError.mutationOperationForbidden(operationName)
    }
    return try P031GraphQLResponseDecoder.decode(payloadType, from: try await transport.send(request), operationName: operationName)
  }

  private struct P072ApproveApprovalPayload: Decodable { let approveApproval: P072ApprovalMutationResult }
  private struct P072RejectApprovalPayload: Decodable { let rejectApproval: P072ApprovalMutationResult }
}

struct P031GraphQLSubscriptionClient<Transport: P031GraphQLSubscriptionTransport>: Sendable {
  let transport: Transport

  nonisolated func subscribe(
    operationName: String,
    document: String,
    variables: [String: P031GraphQLVariableValue] = [:]
  ) throws -> AsyncThrowingStream<Data, Error> {
    let request = try P031GraphQLReadRequest(operationName: operationName, document: document, variables: variables)
    guard request.operationKind == .subscription else {
      throw P031GraphQLReadBoundaryError.subscriptionOperationRequired(operationName)
    }
    return transport.subscribe(request)
  }

  nonisolated func subscribe<Payload: Decodable & Sendable>(
    _ payloadType: Payload.Type,
    operationName: String,
    document: String,
    variables: [String: P031GraphQLVariableValue] = [:]
  ) throws -> AsyncThrowingStream<Payload, Error> {
    try subscribe(operationName: operationName, document: document, variables: variables).compactMap { data in
      guard !data.isEmpty else { return nil }
      return try P031GraphQLResponseDecoder.decode(payloadType, from: data, operationName: operationName)
    }
  }
}

struct P031URLSessionGraphQLReadTransport: P031GraphQLReadTransport, @unchecked Sendable {
  let endpoint: DaemonClientEndpoint
  let urlSession: URLSession

  init(endpoint: DaemonClientEndpoint, urlSession: URLSession = .shared) {
    self.endpoint = endpoint; self.urlSession = urlSession
  }

  func send(_ request: P031GraphQLReadRequest) async throws -> Data {
    let body: [String: Any] = [
      "operationName": request.operationName,
      "query": request.document,
      "variables": request.variables.p031JSONObject,
    ]
    let encodedBody: Data
    do { encodedBody = try JSONSerialization.data(withJSONObject: body) }
    catch { throw P031GraphQLReadBoundaryError.decodingFailed(error.localizedDescription) }

    var urlRequest = URLRequest(url: endpoint.graphqlURL)
    urlRequest.httpMethod = "POST"
    urlRequest.httpBody = encodedBody
    urlRequest.setValue("application/json", forHTTPHeaderField: "Content-Type")
    urlRequest.setValue("Bearer \(endpoint.bearerToken)", forHTTPHeaderField: "Authorization")

    let data: Data
    let response: URLResponse
    do { (data, response) = try await urlSession.data(for: urlRequest) }
    catch { throw P031GraphQLReadBoundaryError.transportFailed(error.localizedDescription) }
    guard let http = response as? HTTPURLResponse else {
      throw P031GraphQLReadBoundaryError.httpFailure(status: -1, body: "no HTTP response")
    }
    guard (200..<300).contains(http.statusCode) else {
      throw P031GraphQLReadBoundaryError.httpFailure(status: http.statusCode, body: String(data: data, encoding: .utf8) ?? "<binary>")
    }
    return data
  }
}

struct P031URLSessionGraphQLSubscriptionTransport: P031GraphQLSubscriptionTransport, @unchecked Sendable {
  let endpoint: DaemonClientEndpoint
  let urlSession: URLSession

  init(endpoint: DaemonClientEndpoint, urlSession: URLSession = .shared) {
    self.endpoint = endpoint; self.urlSession = urlSession
  }

  nonisolated func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error> {
    let socket = urlSession.webSocketTask(with: Self.subscribeRequest(for: endpoint))
    return AsyncThrowingStream(bufferingPolicy: .bufferingNewest(256)) { continuation in
      let task = Task {
        await Self.drive(socket: socket, bearerToken: endpoint.bearerToken, request: request, continuation: continuation)
      }
      continuation.onTermination = { _ in
        task.cancel()
        socket.cancel(with: .goingAway, reason: nil)
      }
    }
  }

  nonisolated static func subscribeRequest(for endpoint: DaemonClientEndpoint) -> URLRequest {
    var request = URLRequest(url: endpoint.graphqlWSURL)
    request.setValue("graphql-transport-ws", forHTTPHeaderField: "Sec-WebSocket-Protocol")
    return request
  }

  static func connectionInitFrame(bearerToken: String) throws -> String {
    try encodeJSON(["type": "connection_init", "payload": ["Authorization": "Bearer \(bearerToken)"]])
  }

  static func subscribeFrame(for request: P031GraphQLReadRequest) throws -> String {
    try encodeJSON([
      "id": request.operationName,
      "type": "subscribe",
      "payload": [
        "operationName": request.operationName,
        "query": request.document,
        "variables": request.variables.p031JSONObject,
      ],
    ])
  }

  static func decodeFrame(_ text: String) throws -> P031GraphQLWebSocketFrameAction {
    guard let data = text.data(using: .utf8),
          let object = try JSONSerialization.jsonObject(with: data) as? [String: Any],
          let type = object["type"] as? String
    else { return .ignore }

    switch type {
    case "connection_ack": return .acknowledge
    case "next":
      guard let payload = object["payload"] as? [String: Any] else { return .ignore }
      return .next(try JSONSerialization.data(withJSONObject: payload))
    case "complete": return .complete
    case "error": throw P031GraphQLReadBoundaryError.graphqlErrors(graphQLErrorMessages(from: object))
    default: return .ignore
    }
  }

  private static func drive(
    socket: URLSessionWebSocketTask,
    bearerToken: String,
    request: P031GraphQLReadRequest,
    continuation: AsyncThrowingStream<Data, Error>.Continuation
  ) async {
    socket.resume()
    do { try await socket.send(.string(try connectionInitFrame(bearerToken: bearerToken))) }
    catch {
      continuation.finish(throwing: P031GraphQLReadBoundaryError.transportFailed(error.localizedDescription))
      return
    }

    while !Task.isCancelled {
      let message: URLSessionWebSocketTask.Message
      do { message = try await socket.receive() }
      catch {
        continuation.finish(throwing: P031GraphQLReadBoundaryError.transportFailed(error.localizedDescription))
        return
      }
      guard let text = message.stringValue else { continue }
      let frame: P031GraphQLWebSocketFrameAction
      do { frame = try decodeFrame(text) }
      catch { continuation.finish(throwing: error); return }

      switch frame {
      case .acknowledge:
        do {
          try await socket.send(.string(try subscribeFrame(for: request)))
          continuation.yield(Data())
        } catch {
          continuation.finish(throwing: P031GraphQLReadBoundaryError.transportFailed(error.localizedDescription))
          return
        }
      case .next(let payload):
        if case .dropped = continuation.yield(payload) {
          continuation.finish(throwing: P031GraphQLReadBoundaryError.transportFailed("buffer_overflow"))
          return
        }
      case .complete:
        continuation.finish(); return
      case .ignore:
        _ = try? await socket.send(.string(try encodeJSON(["type": "pong"])))
      }
    }
  }

  private static func graphQLErrorMessages(from object: [String: Any]) -> [String] {
    let messages = (object["payload"] as? [[String: Any]])?.compactMap { $0["message"] as? String } ?? []
    return messages.isEmpty ? ["subscription error"] : messages
  }

  private static func encodeJSON(_ object: [String: Any]) throws -> String {
    String(data: try JSONSerialization.data(withJSONObject: object), encoding: .utf8) ?? "{}"
  }
}

extension URLSessionWebSocketTask.Message {
  fileprivate var stringValue: String? {
    switch self {
    case .string(let text): return text
    case .data(let data): return String(data: data, encoding: .utf8)
    @unknown default: return nil
    }
  }
}

nonisolated private struct P031GraphQLResponseEnvelope<Payload: Decodable>: Decodable {
  let data: Payload?
  let errors: [P031GraphQLResponseError]?
  let extensions: P081GraphQLResponseExtensions?
}

nonisolated private struct P031GraphQLResponseError: Decodable {
  let message: String
}

nonisolated struct P081GraphQLRedaction: Decodable, Equatable, Sendable {
  let path: [String]
  let reasonCode: String
  let rowId: String?
  let redactionMode: String
  let callerClass: String?
  let redactionId: String
}

nonisolated struct P081GraphQLResponseExtensions: Decodable, Equatable, Sendable {
  let redactions: [P081GraphQLRedaction]

  init(redactions: [P081GraphQLRedaction] = []) {
    self.redactions = redactions
  }

  init(from decoder: Decoder) throws {
    let container = try decoder.container(keyedBy: CodingKeys.self)
    self.redactions = try container.decodeIfPresent([P081GraphQLRedaction].self, forKey: .redactions) ?? []
  }

  private enum CodingKeys: String, CodingKey {
    case redactions
  }
}

struct P081OperatorAlert: Decodable, Equatable, Sendable {
  let id: String
  let dedupeKey: String
  let severity: String
  let title: String
  let message: String
  let active: Bool
  let silenceable: Bool
  let acknowledgedAtMs: Int?
  let silencedUntilMs: Int?
  let nativeDelivery: P081OperatorAlertNativeDelivery?
  let lifecycle: P081OperatorAlertLifecycle?

  var accessibilityLabel: String {
    "\(title), \(severity)"
  }

  var accessibilityValue: String {
    if let lifecycle {
      return lifecycle.state
    }
    return active ? "active" : "cleared"
  }

  var accessibilityHint: String {
    "Boundary alert. Copy diagnostics for \(dedupeKey)."
  }
}

struct P081OperatorAlertNativeDelivery: Decodable, Equatable, Sendable {
  let deliveryKey: String
  let dockBadgeContribution: Int
  let requestUserAttention: String
  let notificationCategory: String
  let dedupePolicy: String
}

struct P081OperatorAlertLifecycle: Decodable, Equatable, Sendable {
  let state: String
  let dedupeKey: String
  let ackRequired: Bool
  let clearCondition: String
}

enum P031GraphQLResponseDecoder {
  nonisolated static func decodeExtensions(from data: Data) throws -> P081GraphQLResponseExtensions {
    let envelope: P031GraphQLResponseEnvelope<P031EmptyGraphQLPayload>
    do {
      envelope = try JSONDecoder().decode(P031GraphQLResponseEnvelope<P031EmptyGraphQLPayload>.self, from: data)
    } catch {
      throw P031GraphQLReadBoundaryError.decodingFailed(error.localizedDescription)
    }
    return envelope.extensions ?? P081GraphQLResponseExtensions()
  }

  nonisolated static func decode<Payload: Decodable>(
    _ payloadType: Payload.Type,
    from data: Data,
    operationName: String
  ) throws -> Payload {
    let envelope: P031GraphQLResponseEnvelope<Payload>
    do {
      envelope = try JSONDecoder().decode(P031GraphQLResponseEnvelope<Payload>.self, from: data)
    } catch {
      throw P031GraphQLReadBoundaryError.decodingFailed(error.localizedDescription)
    }
    if let errors = envelope.errors, !errors.isEmpty {
      throw P031GraphQLReadBoundaryError.graphqlErrors(errors.map(\.message))
    }
    guard let payload = envelope.data else {
      throw P031GraphQLReadBoundaryError.missingData(operationName)
    }
    return payload
  }
}

nonisolated private struct P031EmptyGraphQLPayload: Decodable {}

enum P031ReadErrorPresenter {
  nonisolated static let schemaMismatchTitle = "Daemon schema mismatch"

  nonisolated static func description(for error: Error) -> String {
    if isSchemaMismatch(error) {
      return "\(schemaMismatchTitle): restart daemon to load the bundled GraphQL schema. \(rawDescription(for: error))"
    }
    return error.localizedDescription
  }

  nonisolated static func isSchemaMismatchDescription(_ description: String?) -> Bool {
    guard let description else { return false }
    return description.contains(schemaMismatchTitle)
      || isSchemaMismatchMessage(description)
  }

  nonisolated private static func isSchemaMismatch(_ error: Error) -> Bool {
    guard case .graphqlErrors(let messages) = error as? P031GraphQLReadBoundaryError else {
      return false
    }
    return messages.contains(where: isSchemaMismatchMessage)
  }

  nonisolated private static func isSchemaMismatchMessage(_ message: String) -> Bool {
    let lowercased = message.lowercased()
    return (lowercased.contains("unknown field") || lowercased.contains("cannot query field"))
      && (lowercased.contains("gql") || lowercased.contains("type"))
  }

  nonisolated private static func rawDescription(for error: Error) -> String {
    (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
  }
}

private protocol P031FailClosedRawDecodable: RawRepresentable, Decodable where RawValue == String {
  nonisolated static var failClosedFallback: Self { get }
}

extension P031FailClosedRawDecodable {
  nonisolated init(from decoder: Decoder) throws {
    let raw = try decoder.singleValueContainer().decode(String.self)
    self = Self(rawValue: raw) ?? Self.failClosedFallback
  }
}

enum P031FreshnessState: String, Codable, CaseIterable, Equatable, Sendable, P031FailClosedRawDecodable {
  case live, refreshing, projectionLag = "projection_lag", stale, unavailable, unauthorized
  nonisolated static var failClosedFallback: Self { .unavailable }
}

enum P031DisabledReasonCode: String, Codable, CaseIterable, Equatable, Sendable, P031FailClosedRawDecodable {
  case writePathNotAvailable = "WRITE_PATH_NOT_AVAILABLE"
  case managedOutsideUI = "MANAGED_OUTSIDE_UI"
  case ambiguousApprovalIdentity = "AMBIGUOUS_APPROVAL_IDENTITY"
  case staleRead = "STALE_READ", projectionLag = "PROJECTION_LAG", unauthorized = "UNAUTHORIZED"
  case unsupportedAction = "UNSUPPORTED_ACTION", redacted = "REDACTED"
  case conflict = "CONFLICT", duplicate = "DUPLICATE", alreadyResolved = "ALREADY_RESOLVED"
  case approvalNotActionable = "APPROVAL_NOT_ACTIONABLE", observerScope = "OBSERVER_SCOPE"
  case nonApprovalMutation = "NON_APPROVAL_MUTATION", capabilityOutOfScope = "CAPABILITY_OUT_OF_SCOPE"
  nonisolated static var failClosedFallback: Self { .writePathNotAvailable }
}

enum P031WritePathState: String, Codable, CaseIterable, Equatable, Sendable, P031FailClosedRawDecodable {
  case available, readOnlyDiagnostic = "read_only_diagnostic"
  case writePathNotAvailable = "write_path_not_available"
  case externalTransportRequired = "external_transport_required", hidden
  nonisolated static var failClosedFallback: Self { .writePathNotAvailable }
}

enum P031PayloadAvailabilityState: String, Codable, CaseIterable, Equatable, Sendable, P031FailClosedRawDecodable {
  case available, metadataOnly = "metadata_only", payloadDeferred = "payload_deferred", generating, unavailable
  nonisolated static var failClosedFallback: Self { .unavailable }
}

enum P031PayloadUnavailableReasonCode: String, Codable, CaseIterable, Equatable, Sendable, P031FailClosedRawDecodable {
  case payloadDeferredByP031 = "PAYLOAD_DEFERRED_BY_P031", generating = "GENERATING"
  case notIndexed = "NOT_INDEXED", notAuthorized = "NOT_AUTHORIZED"
  case notAvailable = "NOT_AVAILABLE", unknown = "UNKNOWN"
  nonisolated static var failClosedFallback: Self { .unknown }
}

struct P031FreshnessSnapshot: Equatable, Sendable {
  let state: P031FreshnessState
  private(set) var lastCheckedAt: Date?
  private(set) var reason: String?
}

enum P031FreshnessEvent: Equatable, Sendable {
  case refreshStarted(at: Date)
  case serverStateReceived(P031FreshnessState, checkedAt: Date, reason: String?)
  case refreshCompletedWithoutNewProjection(checkedAt: Date, reason: String?)
  case refreshFailed(checkedAt: Date, reason: String)
}

enum WorkflowFreshnessReducer {
  nonisolated static func reduce(_ snapshot: P031FreshnessSnapshot, event: P031FreshnessEvent) -> P031FreshnessSnapshot {
    switch event {
    case .refreshStarted(let at): return P031FreshnessSnapshot(state: .refreshing, lastCheckedAt: at, reason: snapshot.reason)
    case .serverStateReceived(let state, let at, let reason): return P031FreshnessSnapshot(state: state, lastCheckedAt: at, reason: reason)
    case .refreshCompletedWithoutNewProjection(let at, let reason): return P031FreshnessSnapshot(state: snapshot.state, lastCheckedAt: at, reason: reason)
    case .refreshFailed(let at, let reason): return P031FreshnessSnapshot(state: .unavailable, lastCheckedAt: at, reason: reason)
    }
  }
}

enum P031ReadRefreshSurface: Equatable, Sendable {
  case runsHome, runDetail, stageDetail, stages, approvalsQueue, artifacts, reportMetadata, daemonLifecycle, visibleSurface
}

enum P031ReadRefreshPresenter {
  nonisolated static func feedbackText(for surface: P031ReadRefreshSurface) -> String {
    switch surface {
    case .runsHome, .runDetail, .visibleSurface: return "Checking latest data"
    case .stageDetail: return "Updating stage"
    case .stages: return "Updating stages"
    case .approvalsQueue: return "Updating approvals"
    case .artifacts: return "Refreshing artifacts"
    case .reportMetadata: return "Refreshing reports"
    case .daemonLifecycle: return "Checking daemon status"
    }
  }
}

enum P031FreshnessAggregator {
  nonisolated static func mostConservativeState(from states: [P031FreshnessState]) -> P031FreshnessState? {
    let priority: [P031FreshnessState] = [.unauthorized, .unavailable, .stale, .projectionLag, .refreshing, .live]
    return priority.first { states.contains($0) }
  }
}

struct P031ApprovalReadModel: Decodable, Equatable, Sendable {
  let id: String
  let runID: String
  let stageID: String
  let decision: String?
  let freshnessState: P031FreshnessState
  let disabledReasonCode: P031DisabledReasonCode?
  let writePathState: P031WritePathState
  let diagnosticID: String?
  let serverDebugDetail: String?
  private(set) var availableActions: [String] = []
  private(set) var disabledReason: String?

  enum CodingKeys: String, CodingKey {
    case id, runID = "runId", stageID = "stageId", decision, freshnessState, disabledReasonCode
    case writePathState, diagnosticID = "diagnosticId", serverDebugDetail, availableActions, disabledReason
  }

  nonisolated var canApprove: Bool {
    isActionableDecision && availableActions.contains("approve") && writePathState == .available
  }

  nonisolated var canReject: Bool {
    isActionableDecision && availableActions.contains("reject") && writePathState == .available
  }

  private nonisolated var isActionableDecision: Bool {
    decision == nil || decision == "pending" || decision == "requested"
  }
}

extension P031ApprovalReadModel {
  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    id = try c.decode(String.self, forKey: .id)
    runID = try c.decode(String.self, forKey: .runID)
    stageID = try c.decode(String.self, forKey: .stageID)
    decision = try c.decodeIfPresent(String.self, forKey: .decision)
    freshnessState = try c.decode(P031FreshnessState.self, forKey: .freshnessState)
    disabledReasonCode = try c.decodeIfPresent(P031DisabledReasonCode.self, forKey: .disabledReasonCode)
    writePathState = try c.decode(P031WritePathState.self, forKey: .writePathState)
    diagnosticID = try c.decodeIfPresent(String.self, forKey: .diagnosticID)
    serverDebugDetail = try c.decodeIfPresent(String.self, forKey: .serverDebugDetail)
    availableActions = try c.decodeIfPresent([String].self, forKey: .availableActions) ?? []
    disabledReason = try c.decodeIfPresent(String.self, forKey: .disabledReason)
  }
}

struct P031ReportMetadataReadModel: Decodable, Equatable, Sendable {
  let id: String
  let name: String?
  let format: String?
  let reportKind: String?
  let reportVersion: Int?
  let freshnessState: P031FreshnessState
  let payloadAvailabilityState: P031PayloadAvailabilityState
  let payloadUnavailableReasonCode: P031PayloadUnavailableReasonCode?
  let diagnosticID: String?
  let serverDebugDetail: String?

  nonisolated var isReportMetadata: Bool {
    let f = format?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return f == "report" || P031ThinPresentationFormatting.trimmed(reportKind) != nil
  }

  enum CodingKeys: String, CodingKey {
    case id, name, format, reportKind, reportVersion, freshnessState
    case payloadAvailabilityState, payloadUnavailableReasonCode
    case diagnosticID = "diagnosticId", serverDebugDetail
  }
}

struct P088PublicEnumReadback: Decodable, Equatable, Sendable {
  let value: String
  private(set) var raw: String?
  let known: Bool

  nonisolated static func known(value: String) -> P088PublicEnumReadback {
    P088PublicEnumReadback(value: value, raw: value, known: true)
  }
}

struct P088ImplementationCompletionTextCaptureReadModel: Decodable, Equatable, Sendable {
  let promptKind: String
  let turnIndex: Int
  let terminalResponseStatus: String?
  let completionTextStatus: String
  let completionTextCaptureSource: String?
  let completionTextRawByteLimit: Int?
  let completionTextCapturedByteCount: Int?
  let completionTextTruncated: Bool
  let extractionInputTruncated: Bool
  let extractionInputSha256: String?
  let redactedTextArtifactPath: String?
  let textAbsenceReason: String?
  let createdAt: String?
}

struct P088ImplementationCompletionReadModel: Decodable, Equatable, Sendable {
  let status: P088PublicEnumReadback
  let failureClass: String?
  let workChangeKind: String?
  let activationSource: String?
  let ingestionBoundaryFailure: P088PublicEnumReadback
  let completionTurnAttempted: Bool
  let completionTurnResult: P088PublicEnumReadback
  let terminalResponseStatus: String?
  let completionTextCaptures: [P088ImplementationCompletionTextCaptureReadModel]
  let freshRequiredOutputCount: Int
  let staleRequiredOutputCount: Int
  let missingRequiredOutputCount: Int
  let controlPlaneOutputCount: Int
  let receiptArtifactPath: String?
  let failedStageEvidencePath: String?
  let nextOperatorAction: P088PublicEnumReadback

}

enum P088ImplementationCompletionVisualState: Equatable, Sendable {
  case neutral
  case positive
  case warning
  case blocking
}

struct P088ImplementationCompletionPresentation: Equatable, Sendable {
  let compactSignalLabel: String
  let statusLabel: String
  let failureClassLabel: String?
  let workChangeKindLabel: String?
  let outputFreshnessLabel: String
  let primaryEvidencePath: String?
  let evidencePathLabel: String?
  let nextOperatorActionLabel: String
  let diagnosticRows: [String]
  let copyItems: [P031DiagnosticCopyItem]
  let accessibilityLabel: String
  let visualState: P088ImplementationCompletionVisualState
}

enum P088ImplementationCompletionPresenter {
  nonisolated static func presentationIfPresent(
    for readback: P088ImplementationCompletionReadModel?
  ) -> P088ImplementationCompletionPresentation? {
    guard let readback, readback.status.value != "not_attempted" else {
      return nil
    }
    return presentation(for: readback)
  }

  nonisolated static func presentation(
    for readback: P088ImplementationCompletionReadModel
  ) -> P088ImplementationCompletionPresentation {
    let statusLabel = P031ThinPresentationFormatting.titleCase(readback.status.value)
    let compactSignalLabel = "Implementation Completion: \(statusLabel)"
    let failureClassLabel = normalizedText(readback.failureClass).map { "Failure class: \($0)" }
    let workChangeKindLabel = normalizedText(readback.workChangeKind).map { "Work change: \($0)" }
    let outputFreshnessLabel = [
      "\(readback.freshRequiredOutputCount) fresh",
      "\(readback.staleRequiredOutputCount) stale",
      "\(readback.missingRequiredOutputCount) missing",
      "\(readback.controlPlaneOutputCount) control-plane",
    ].joined(separator: ", ")
    let evidencePath = normalizedText(readback.receiptArtifactPath)
      ?? normalizedText(readback.failedStageEvidencePath)
    let evidencePathLabel = evidencePath.map { "Evidence: \($0)" }
    let nextOperatorActionLabel =
      "Next: \(P031ThinPresentationFormatting.titleCase(readback.nextOperatorAction.value))"
    let capturedCount = readback.completionTextCaptures.filter {
      $0.completionTextStatus == "captured"
    }.count
    let absentCount = readback.completionTextCaptures.filter {
      $0.completionTextStatus != "captured"
    }.count

    let diagnosticRows = [
      failureClassLabel,
      workChangeKindLabel,
      normalizedText(readback.activationSource).map { "Activation: \($0)" },
      "Ingestion boundary: \(readback.ingestionBoundaryFailure.value)",
      "Completion turn: \(readback.completionTurnAttempted ? "attempted" : "not attempted") / \(readback.completionTurnResult.value)",
      normalizedText(readback.terminalResponseStatus).map { "Terminal response: \($0)" },
      "Outputs: \(readback.freshRequiredOutputCount) fresh, \(readback.staleRequiredOutputCount) stale, \(readback.missingRequiredOutputCount) missing, \(readback.controlPlaneOutputCount) control-plane",
      "Capture: \(capturedCount) captured, \(absentCount) absent",
      evidencePathLabel,
      nextOperatorActionLabel,
    ].compactMap { $0 }

    let copyItems = [
      readback.receiptArtifactPath.map {
        P031DiagnosticCopyItem(label: "Receipt path", value: $0)
      },
      readback.failedStageEvidencePath.map {
        P031DiagnosticCopyItem(label: "Failed-stage evidence path", value: $0)
      },
    ].compactMap { $0 }

    return P088ImplementationCompletionPresentation(
      compactSignalLabel: compactSignalLabel,
      statusLabel: statusLabel,
      failureClassLabel: failureClassLabel,
      workChangeKindLabel: workChangeKindLabel,
      outputFreshnessLabel: "Outputs: \(outputFreshnessLabel)",
      primaryEvidencePath: evidencePath,
      evidencePathLabel: evidencePathLabel,
      nextOperatorActionLabel: nextOperatorActionLabel,
      diagnosticRows: diagnosticRows,
      copyItems: copyItems,
      accessibilityLabel: ([compactSignalLabel, failureClassLabel, workChangeKindLabel,
                            "Outputs: \(outputFreshnessLabel)", evidencePathLabel,
                            nextOperatorActionLabel] as [String?]).compactMap { $0 }.joined(separator: ", "),
      visualState: visualState(for: readback.status.value)
    )
  }

  private nonisolated static func visualState(for status: String) -> P088ImplementationCompletionVisualState {
    switch status {
    case "succeeded", "not_attempted":
      return .positive
    case "partial_evidence", "repair_succeeded":
      return .warning
    case "failed", "repair_failed":
      return .blocking
    default:
      return .neutral
    }
  }

  private nonisolated static func normalizedText(_ value: String?) -> String? {
    let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed?.isEmpty == false ? trimmed : nil
  }
}

enum P078SideEffectReadbackVisualState: Equatable, Sendable {
  case neutral
  case blocking
}

struct P078SideEffectReadbackPresentation: Equatable, Sendable {
  let compactSignalLabel: String
  let statusLabel: String
  let nextOperatorActionLabel: String
  let diagnosticRows: [String]
  let copyItems: [P031DiagnosticCopyItem]
  let accessibilityLabel: String
  let visualState: P078SideEffectReadbackVisualState
}

enum P078SideEffectReadbackPresenter {
  nonisolated static func presentationIfPresent(
    for readback: SideEffectReadbackSummary?
  ) -> P078SideEffectReadbackPresentation? {
    guard let readback, readback.blocked || readback.unresolvedCount > 0 else {
      return nil
    }
    return presentation(for: readback)
  }

  nonisolated static func presentation(
    for readback: SideEffectReadbackSummary
  ) -> P078SideEffectReadbackPresentation {
    let first = readback.effects.first
    let action = first?.operatorNextAction ?? "effects.inspect"
    let compact = "Release Side Effects: \(readback.unresolvedCount) unresolved"
    let rows = readback.effects.flatMap { effect in
      [
        "\(effect.effectKind): \(effect.status)",
        "Blocked: \(effect.blockedReason)",
        "Next: \(effect.operatorNextAction)",
        effect.reportPath.map { "Evidence: \($0)" },
      ].compactMap { $0 }
    }
    let copyItems = readback.effects.flatMap { effect in
      [
        P031DiagnosticCopyItem(label: "Effect ID", value: effect.id),
        effect.reportPath.map { P031DiagnosticCopyItem(label: "Evidence path", value: $0) },
      ].compactMap { $0 }
    }

    return P078SideEffectReadbackPresentation(
      compactSignalLabel: compact,
      statusLabel: readback.blocked ? "Release blocked" : "Release side effects clear",
      nextOperatorActionLabel: "Next: \(action)",
      diagnosticRows: rows,
      copyItems: copyItems,
      accessibilityLabel: ([compact, first?.blockedReason, "Next: \(action)"] as [String?])
        .compactMap { $0 }
        .joined(separator: ", "),
      visualState: readback.blocked ? .blocking : .neutral
    )
  }
}

struct P031RunRowReadModel: Decodable, Equatable, Sendable {
  let id: String
  let status: String
  private(set) var ideaID: String?
  private(set) var ideaTitle: String?
  private(set) var projectKey: String?
  let workflowTitle: String
  private(set) var workflowID: String?
  private(set) var workflowSnapshotHash: String?
  private(set) var catalogSnapshotHash: String?
  let freshnessState: P031FreshnessState
  let totalStages: Int?
  let completedStages: Int?
  let failedStages: Int?
  let pendingApprovals: Int?
  private(set) var closeoutReadinessSummary: P077CloseoutReadinessSummaryReadModel?
  private(set) var rolloutDecisionSummary: RolloutDecisionSummary?
  private(set) var implementationCompletion: P088ImplementationCompletionReadModel?
  private(set) var sideEffectReadback: SideEffectReadbackSummary?

  enum CodingKeys: String, CodingKey {
    case id, status, ideaID = "ideaId", ideaTitle, projectKey, workflowTitle, workflowID = "workflowId"
    case workflowSnapshotHash, catalogSnapshotHash, freshnessState
    case totalStages, completedStages, failedStages, pendingApprovals
    case implementationCompletion, implementationCloseoutReadinessSummary, closeoutReadinessSummaryJson
    case rolloutDecisionSummary = "rolloutContractReadbackJson"
    case sideEffectReadback = "sideEffectReadbackJson"
  }

  nonisolated func withIdeaTitle(_ title: String?) -> P031RunRowReadModel {
    var copy = self
    copy.ideaTitle = title ?? ideaTitle
    return copy
  }

  nonisolated var lane: P036RunLane {
    P036RunLane.classify(rawStatus: status, pendingApprovals: pendingApprovals ?? 0)
  }
}

extension P031RunRowReadModel {
  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    self.init(
      id: try c.decode(String.self, forKey: .id),
      status: try c.decode(String.self, forKey: .status),
      ideaID: try c.decodeIfPresent(String.self, forKey: .ideaID),
      ideaTitle: try c.decodeIfPresent(String.self, forKey: .ideaTitle),
      projectKey: try c.decodeIfPresent(String.self, forKey: .projectKey),
      workflowTitle: try c.decode(String.self, forKey: .workflowTitle),
      workflowID: try c.decodeIfPresent(String.self, forKey: .workflowID),
      workflowSnapshotHash: try c.decodeIfPresent(String.self, forKey: .workflowSnapshotHash),
      catalogSnapshotHash: try c.decodeIfPresent(String.self, forKey: .catalogSnapshotHash),
      freshnessState: try c.decode(P031FreshnessState.self, forKey: .freshnessState),
      totalStages: try c.decodeIfPresent(Int.self, forKey: .totalStages),
      completedStages: try c.decodeIfPresent(Int.self, forKey: .completedStages),
      failedStages: try c.decodeIfPresent(Int.self, forKey: .failedStages),
      pendingApprovals: try c.decodeIfPresent(Int.self, forKey: .pendingApprovals),
      closeoutReadinessSummary: try c.decodeIfPresent(P077CloseoutReadinessSummaryReadModel.self, forKey: .implementationCloseoutReadinessSummary)
        ?? c.decodeIfPresent(P077CloseoutReadinessSummaryReadModel.self, forKey: .closeoutReadinessSummaryJson),
      rolloutDecisionSummary: try c.decodeIfPresent(RolloutDecisionSummary.self, forKey: .rolloutDecisionSummary),
      implementationCompletion: try c.decodeIfPresent(P088ImplementationCompletionReadModel.self, forKey: .implementationCompletion),
      sideEffectReadback: try c.decodeIfPresent(SideEffectReadbackSummary.self, forKey: .sideEffectReadback)
    )
  }
}

struct P031IdeaReadModel: Decodable, Equatable, Sendable {
  let id: String
  let title: String
  private(set) var body: String?
  private(set) var workspaceRootPath: String?
  private(set) var projectKey: String?
  private(set) var status: String?
  private(set) var createdAt: String?
  private(set) var archivedAt: String?
}

struct P031RunStatusChangedReadModel: Decodable, Equatable, Sendable {
  let id: String
  let status: String
  let freshnessState: P031FreshnessState
  let projectionUpdatedAt: String?
  let projectionLag: Bool?
}

struct P031RuntimeTimelineEventReadModel: Decodable, Equatable, Sendable {
  private(set) var id: String?
  let runID: String
  let stageID: String
  let agentID: String
  let provider: String
  let eventKind: String
  private(set) var title: String?
  private(set) var detail: String?
  private(set) var surfaceLabel: String?
  private(set) var sessionGenerationID: String?
  let timestamp: String
  private(set) var rawDetail: String?
  private(set) var rawDetailBytes: Int?
  private(set) var rawDetailTruncated: Bool?
  private(set) var rawDetailHandle: String?
  private(set) var rawDetailDigest: String?
  private(set) var fullRawAvailable: Bool?
  private(set) var detailDigest: String?
  private(set) var detailCharCount: Int?
  private(set) var chunkCount: Int?
  private(set) var isStreaming: Bool?
  private(set) var isTerminal: Bool?
  private(set) var stateLabel: String?
  private(set) var terminalOutcome: String?
  private(set) var gapDetected: Bool?
  private(set) var requiresFullRefetch: Bool?

  enum CodingKeys: String, CodingKey {
    case id, runID = "runId", stageID = "stageId", agentID = "agentId", provider, eventKind
    case title, detail, surfaceLabel, sessionGenerationID = "sessionGenerationId", timestamp
    case rawDetail, rawDetailBytes, rawDetailTruncated, rawDetailHandle, rawDetailDigest
    case fullRawAvailable, detailDigest, detailCharCount, chunkCount, isStreaming, isTerminal
    case stateLabel, terminalOutcome, gapDetected, requiresFullRefetch
  }
}

enum P031TimelineRawDetailStatus: String, Decodable, Equatable, Sendable {
  case available, missing, stale, unauthorized, unavailable, digestMismatch = "digest_mismatch"
}

enum P031TimelineRawDetailErrorReason: String, Decodable, Equatable, Sendable {
  case handleNotFound = "handle_not_found", handleExpired = "handle_expired"
  case runNotAuthorized = "run_not_authorized", eventNotAuthorized = "event_not_authorized"
  case storageUnavailable = "storage_unavailable", digestValidationFailed = "digest_validation_failed"
}

struct P031TimelineRawDetailReadModel: Decodable, Equatable, Sendable {
  let status: P031TimelineRawDetailStatus
  let rawDetail: String?
  let rawDetailBytes: Int?
  let rawDetailDigest: String?
  let errorReason: P031TimelineRawDetailErrorReason?
}

enum P031DaemonLifecycleState: String, CaseIterable, Equatable, Sendable {
  case notStarted = "not_started", starting, ready, degraded, restarting, failed, shutdown
}

struct P031DaemonStatusReadModel: Equatable, Sendable {
  let state: P031DaemonLifecycleState
  let schemaVersion: Int?
  let binarySchemaVersion: Int?
  let buildSHA: String?
  let startedAt: String?
  let lastStateChangeAt: String?
  let restartCountSinceBoot: Int?
  let pid: Int?
  let rawJSON: String
}

enum P077CloseoutReadinessStatus: String, Equatable, Sendable, Decodable {
  case ready, readyWithRisks = "ready_with_risks", handoffRequired = "handoff_required"
  case notReady = "not_ready", blocked, invalid, unknown
}

struct P077CloseoutReadinessSummaryReadModel: Decodable, Equatable, Sendable {
  let runID: String
  let stageID: String
  let readinessStatus: P077CloseoutReadinessStatus
  let readinessDecision: String
  let readinessGenerationID: String
  let readinessMode: String
  let gateStatus: String
  let gateGenerationID: String
  let auditStatus: String?
  let diagnosticReason: String?
  let primaryUnblock: String?
  let codeBlockerCount: Int
  let handoffCount: Int
  let handoffOwner: String?
  let riskSettlementRequired: Bool
  let acceptedRiskCount: Int
  let fingerprintHash: String?
  let summary: String?
  let synthesizedAt: String?
  let isApplicable: Bool

  nonisolated var generationDisplayID: String {
    readinessGenerationID.isEmpty ? "none" : String(readinessGenerationID.prefix(8))
  }

  nonisolated var hasGenerationID: Bool {
    P031ThinPresentationFormatting.trimmed(readinessGenerationID) != nil
  }

  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: P031FlexibleCodingKey.self)
    runID = try c.decodeFlexible(String.self, keys: ["run_id", "runId"])
    stageID = try c.decodeFlexible(String.self, keys: ["stage_id", "stageId"])
    readinessStatus = try c.decodeFlexible(P077CloseoutReadinessStatus.self, keys: ["readiness_status", "readinessStatus"])
    readinessDecision = try c.decodeFlexible(String.self, keys: ["readiness_decision", "readinessDecision"])
    readinessGenerationID = try c.decodeFlexibleIfPresent(String.self, keys: ["readiness_generation_id", "readinessGenerationId", "readinessGenerationID"]) ?? ""
    readinessMode = try c.decodeFlexibleIfPresent(String.self, keys: ["readiness_mode", "readinessMode"]) ?? "advisory"
    gateStatus = try c.decodeFlexibleIfPresent(String.self, keys: ["gate_status", "gateStatus"]) ?? "missing_definition"
    gateGenerationID = try c.decodeFlexibleIfPresent(String.self, keys: ["gate_generation_id", "gateGenerationId", "gateGenerationID"]) ?? ""
    auditStatus = try c.decodeFlexibleIfPresent(String.self, keys: ["audit_status", "auditStatus"])
    diagnosticReason = try c.decodeFlexibleIfPresent(String.self, keys: ["diagnostic_reason", "diagnosticReason"])
    primaryUnblock = try c.decodeFlexibleIfPresent(String.self, keys: ["primary_unblock", "primaryUnblock"])
    codeBlockerCount = try c.decodeFlexibleIfPresent(Int.self, keys: ["code_blocker_count", "codeBlockerCount"]) ?? 0
    handoffCount = try c.decodeFlexibleIfPresent(Int.self, keys: ["handoff_count", "handoffCount"]) ?? 0
    handoffOwner = try c.decodeFlexibleIfPresent(String.self, keys: ["handoff_owner", "handoffOwner"])
    riskSettlementRequired = try c.decodeFlexibleIfPresent(Bool.self, keys: ["risk_settlement_required", "riskSettlementRequired"]) ?? false
    acceptedRiskCount = try c.decodeFlexibleIfPresent(Int.self, keys: ["accepted_risk_count", "acceptedRiskCount"]) ?? 0
    fingerprintHash = try c.decodeFlexibleIfPresent(String.self, keys: ["fingerprint_hash", "fingerprintHash"])
    summary = try c.decodeFlexibleIfPresent(String.self, keys: ["summary"])
    synthesizedAt = try c.decodeFlexibleIfPresent(String.self, keys: ["synthesized_at", "synthesizedAt"])
    isApplicable = try c.decodeFlexibleIfPresent(Bool.self, keys: ["is_applicable", "isApplicable"]) ?? true
  }
}

struct P031FlexibleCodingKey: CodingKey {
  let stringValue: String
  let intValue: Int?
  init?(stringValue: String) { self.stringValue = stringValue; intValue = nil }
  init?(intValue: Int) { stringValue = String(intValue); self.intValue = intValue }
}

extension KeyedDecodingContainer where Key == P031FlexibleCodingKey {
  func decodeFlexible<Value: Decodable>(_ type: Value.Type, keys: [String]) throws -> Value {
    for key in keys {
      if let ck = P031FlexibleCodingKey(stringValue: key), contains(ck) { return try decode(type, forKey: ck) }
    }
    throw DecodingError.keyNotFound(
      P031FlexibleCodingKey(stringValue: keys.first ?? "<empty>")!,
      DecodingError.Context(codingPath: codingPath, debugDescription: "Missing any of keys: \(keys.joined(separator: ", "))")
    )
  }

  func decodeFlexibleIfPresent<Value: Decodable>(_ type: Value.Type, keys: [String]) throws -> Value? {
    for key in keys {
      if let ck = P031FlexibleCodingKey(stringValue: key), contains(ck) { return try decodeIfPresent(type, forKey: ck) }
    }
    return nil
  }
}

struct P031StageReadModel: Decodable, Equatable, Sendable {
  let id: String
  let runID: String
  let stageID: String
  let label: String
  let status: String
  let iteration: Int?
  let attemptNumber: Int?
  private(set) var startedAt: String?
  private(set) var completedAt: String?
  let settlementKind: String?
  let hasArtifacts: Bool?
  let hasPendingApproval: Bool?
  let hasValidationFailure: Bool?
  let projectionPresent: Bool
  let projectionUpdatedAt: String?
  let projectionLag: Bool
  let freshnessState: P031FreshnessState
  private(set) var executions: [P031StageAgentExecutionReadModel] = []

  enum CodingKeys: String, CodingKey {
    case id, runID = "runId", stageID = "stageId", label, status, iteration, attemptNumber
    case startedAt, completedAt, settlementKind, hasArtifacts, hasPendingApproval, hasValidationFailure
    case projectionPresent, projectionUpdatedAt, projectionLag, freshnessState, executions
  }
}

extension P031StageReadModel {
  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    self.init(
      id: try c.decode(String.self, forKey: .id),
      runID: try c.decode(String.self, forKey: .runID),
      stageID: try c.decode(String.self, forKey: .stageID),
      label: try c.decode(String.self, forKey: .label),
      status: try c.decode(String.self, forKey: .status),
      iteration: try c.decodeIfPresent(Int.self, forKey: .iteration),
      attemptNumber: try c.decodeIfPresent(Int.self, forKey: .attemptNumber),
      startedAt: try c.decodeIfPresent(String.self, forKey: .startedAt),
      completedAt: try c.decodeIfPresent(String.self, forKey: .completedAt),
      settlementKind: try c.decodeIfPresent(String.self, forKey: .settlementKind),
      hasArtifacts: try c.decodeIfPresent(Bool.self, forKey: .hasArtifacts),
      hasPendingApproval: try c.decodeIfPresent(Bool.self, forKey: .hasPendingApproval),
      hasValidationFailure: try c.decodeIfPresent(Bool.self, forKey: .hasValidationFailure),
      projectionPresent: try c.decode(Bool.self, forKey: .projectionPresent),
      projectionUpdatedAt: try c.decodeIfPresent(String.self, forKey: .projectionUpdatedAt),
      projectionLag: try c.decode(Bool.self, forKey: .projectionLag),
      freshnessState: try c.decode(P031FreshnessState.self, forKey: .freshnessState),
      executions: try c.decodeIfPresent([P031StageAgentExecutionReadModel].self, forKey: .executions) ?? []
    )
  }
}

struct P031StageAgentExecutionReadModel: Decodable, Equatable, Sendable {
  let id: String
  private(set) var agentID: String?
  private(set) var status: String?
  private(set) var outputContractRepair: OutputContractRepairEvidence?

  enum CodingKeys: String, CodingKey {
    case id, agentID = "agentId", status, outputContractRepair = "output_contract_repair"
  }
}

struct P031ArtifactReadModel: Decodable, Equatable, Sendable {
  let id: String
  let runID: String
  let stageID: String
  private(set) var sourceStageExecutionID: String?
  private(set) var sourceAgentExecutionID: String?
  private(set) var createdAt: String?
  private(set) var agentID: String?
  let name: String
  let contractID: String
  let format: String
  private(set) var isPinned: Bool?
  private(set) var reportKind: String?
  private(set) var reportVersion: Int?
  private(set) var outputSettlement: String?
  private(set) var sourceGenerationVerified: Bool?
  let freshnessState: P031FreshnessState
  let payloadAvailabilityState: P031PayloadAvailabilityState
  private(set) var payloadUnavailableReasonCode: P031PayloadUnavailableReasonCode?
  private(set) var payloadText: String?
  private(set) var diagnosticID: String?
  private(set) var serverDebugDetail: String?

  nonisolated var isReportMetadata: Bool {
    format.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "report"
      || P031ThinPresentationFormatting.trimmed(reportKind) != nil
  }

  nonisolated var reportMetadataReadModel: P031ReportMetadataReadModel {
    P031ReportMetadataReadModel(
      id: id, name: name, format: format, reportKind: reportKind, reportVersion: reportVersion,
      freshnessState: freshnessState, payloadAvailabilityState: payloadAvailabilityState,
      payloadUnavailableReasonCode: payloadUnavailableReasonCode, diagnosticID: diagnosticID,
      serverDebugDetail: serverDebugDetail
    )
  }

  enum CodingKeys: String, CodingKey {
    case id, runID = "runId", stageID = "stageId"
    case sourceStageExecutionID = "sourceStageExecutionId", sourceAgentExecutionID = "sourceAgentExecutionId"
    case createdAt, agentID = "agentId", name, contractID = "contractId", format, isPinned
    case reportKind, reportVersion, outputSettlement, sourceGenerationVerified, freshnessState
    case payloadAvailabilityState, payloadUnavailableReasonCode, payloadText
    case diagnosticID = "diagnosticId", serverDebugDetail
  }
}

struct P031ActiveAgentExecutionReadModel: Decodable, Equatable, Sendable {
  let id: String
  let stageExecutionID: String
  let agentID: String
  private(set) var agentTitle: String?
  let provider: String
  private(set) var model: String?
  let status: String
  private(set) var startedAt: String?
  private(set) var completedAt: String?
  private(set) var stageLabel: String?
  private(set) var taskLabel: String?
  private(set) var lastEventAt: String?
  private(set) var eventCount: Int?
  private(set) var selectionOrder: Int?
  private(set) var selectionUnavailableReason: String?
  private(set) var sessionLineageID: String?
  private(set) var sessionGenerationID: String?

  enum CodingKeys: String, CodingKey {
    case id, stageExecutionID = "stageExecutionId", agentID = "agentId", agentTitle, provider, model
    case status, startedAt, completedAt, stageLabel, taskLabel, lastEventAt, eventCount
    case selectionOrder, selectionUnavailableReason
    case sessionLineageID = "sessionLineageId", sessionGenerationID = "sessionGenerationId"
  }
}

struct P031RunStageTopologyOccurrenceReadModel: Decodable, Equatable, Sendable {
  let agentID: String
  let agentTitle: String
  let taskName: String
  let status: String
  let provider: String
  let model: String?
  let effort: String?
  let executionCount: Int

  enum CodingKeys: String, CodingKey {
    case agentID = "agentId", agentTitle, taskName, status, provider, model, effort, executionCount
  }
}

struct P031RunStageTopologyTransitionReadModel: Decodable, Equatable, Sendable {
  let toStageID: String
  let toLabel: String?
  let detail: String?

  enum CodingKeys: String, CodingKey {
    case toStageID = "toStageId", toLabel, detail
  }
}

struct P031RunStageTopologyReadModel: Decodable, Equatable, Sendable {
  let stageID: String
  let label: String
  let order: Int
  let ownerAgentID: String
  let ownerAgentTitle: String
  let status: String
  let isCurrent: Bool
  let iteration: Int?
  let attemptNumber: Int?
  let startedAt: String?
  let completedAt: String?
  let approvalRequired: Bool
  let artifactCount: Int
  let communicationCount: Int
  let occurrences: [P031RunStageTopologyOccurrenceReadModel]
  let transitions: [P031RunStageTopologyTransitionReadModel]

  enum CodingKeys: String, CodingKey {
    case stageID = "stageId", label, order, ownerAgentID = "ownerAgentId", ownerAgentTitle
    case status, isCurrent, iteration, attemptNumber, startedAt, completedAt
    case approvalRequired, artifactCount, communicationCount, occurrences, transitions
  }
}

struct P031RunDetailReadModel: Decodable, Equatable, Sendable {
  let run: P031RunRowReadModel?
  private(set) var idea: P031IdeaReadModel?
  let stages: [P031StageReadModel]
  let artifacts: [P031ArtifactReadModel]
  private(set) var approvalInbox: [P031ApprovalReadModel] = []
  private(set) var activeAgentExecutions: [P031ActiveAgentExecutionReadModel] = []
  private(set) var runStageTopology: [P031RunStageTopologyReadModel] = []
  private(set) var continuations: [P086ContinuationRecordReadModel] = []
  private(set) var continuationMetricsSummary: P086ContinuationMetricsSummaryReadModel?
  private(set) var runEscalationReadback: P058EscalationRunReadbackReadModel?

  nonisolated var freshnessStates: [P031FreshnessState] {
    [run?.freshnessState].compactMap { $0 }
      + stages.map(\.freshnessState)
      + artifacts.map(\.freshnessState)
      + approvalInbox.map(\.freshnessState)
      + continuations.map(\.freshnessState)
  }

  nonisolated var ordinaryArtifacts: [P031ArtifactReadModel] { artifacts.filter { !$0.isReportMetadata } }
  nonisolated var reportMetadata: [P031ReportMetadataReadModel] { artifacts.filter(\.isReportMetadata).map(\.reportMetadataReadModel) }

  nonisolated var approvalsForRun: [P031ApprovalReadModel] {
    guard let runID = run?.id else { return [] }
    return approvalInbox.filter { $0.runID == runID }
  }

  nonisolated func with(run: P031RunRowReadModel?, idea: P031IdeaReadModel?) -> P031RunDetailReadModel {
    P031RunDetailReadModel(
      run: run, idea: idea, stages: stages, artifacts: artifacts, approvalInbox: approvalInbox,
      activeAgentExecutions: activeAgentExecutions, runStageTopology: runStageTopology,
      continuations: continuations, continuationMetricsSummary: continuationMetricsSummary,
      runEscalationReadback: runEscalationReadback
    )
  }

  enum CodingKeys: String, CodingKey {
    case run, idea, stages, artifacts, approvalInbox, activeAgentExecutions
    case runStageTopology, continuations, continuationMetricsSummary, runEscalationReadback
  }
}

extension P031RunDetailReadModel {
  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    run = try c.decodeIfPresent(P031RunRowReadModel.self, forKey: .run)
    idea = try c.decodeIfPresent(P031IdeaReadModel.self, forKey: .idea)
    stages = try c.decodeIfPresent([P031StageReadModel].self, forKey: .stages) ?? []
    artifacts = try c.decodeIfPresent([P031ArtifactReadModel].self, forKey: .artifacts) ?? []
    approvalInbox = try c.decodeIfPresent([P031ApprovalReadModel].self, forKey: .approvalInbox) ?? []
    activeAgentExecutions = try c.decodeIfPresent([P031ActiveAgentExecutionReadModel].self, forKey: .activeAgentExecutions) ?? []
    runStageTopology = try c.decodeIfPresent([P031RunStageTopologyReadModel].self, forKey: .runStageTopology) ?? []
    continuations = try c.decodeIfPresent([P086ContinuationRecordReadModel].self, forKey: .continuations) ?? []
    continuationMetricsSummary = try c.decodeIfPresent(P086ContinuationMetricsSummaryReadModel.self, forKey: .continuationMetricsSummary)
    runEscalationReadback = try c.decodeIfPresent(P058EscalationRunReadbackReadModel.self, forKey: .runEscalationReadback)
  }
}

struct P086ContinuationRecordReadModel: Decodable, Equatable, Sendable {
  let id: String
  let runID: String
  let stageExecutionID: String
  let agentExecutionID: String
  let modeRaw: String
  let modeDisplay: String
  let triggerKindRaw: String
  let triggerKindDisplay: String
  let statusRaw: String
  let statusDisplay: String
  let isTerminal: Bool
  let failureReason: String?
  let reconciliationStatus: String?
  let requestFingerprintSHA256: String
  let canonicalRequestArtifactID: String?
  let attachReceiptArtifactID: String?
  let evidenceBundleArtifactID: String?
  let worktreeReadbackArtifactID: String?
  let continuationReportArtifactID: String?
  let responseFingerprintSHA256: String?
  let responseArtifactID: String?
  let resultOrNoProgressArtifactID: String?
  let conflictCount: Int
  let createdAt: String
  let updatedAt: String
  let freshnessState: P031FreshnessState
  let projectionLagMS: Int?

  enum CodingKeys: String, CodingKey {
    case id, runID = "runId", stageExecutionID = "stageExecutionId", agentExecutionID = "agentExecutionId"
    case modeRaw, modeDisplay, triggerKindRaw, triggerKindDisplay, statusRaw, statusDisplay
    case isTerminal, failureReason, reconciliationStatus
    case requestFingerprintSHA256 = "requestFingerprintSha256"
    case canonicalRequestArtifactID = "canonicalRequestArtifactId"
    case attachReceiptArtifactID = "attachReceiptArtifactId"
    case evidenceBundleArtifactID = "evidenceBundleArtifactId"
    case worktreeReadbackArtifactID = "worktreeReadbackArtifactId"
    case continuationReportArtifactID = "continuationReportArtifactId"
    case responseFingerprintSHA256 = "responseFingerprintSha256"
    case responseArtifactID = "responseArtifactId"
    case resultOrNoProgressArtifactID = "resultOrNoProgressArtifactId"
    case conflictCount, createdAt, updatedAt, freshnessState, projectionLagMS = "projectionLagMs"
  }
}

struct P086ContinuationMetricsSummaryReadModel: Decodable, Equatable, Sendable {
  let runID: String
  let admissionTotal: Int
  let acceptedTotal: Int
  let rejectedTotal: Int
  let replayTotal: Int
  let successTotal: Int
  let noProgressTotal: Int
  let failedTotal: Int
  let cancelledTotal: Int
  let freshSessionAvoidedTotal: Int
  let leadAutoTotal: Int
  let operatorMCPTotal: Int
  let changedFilesTotal: Int
  let testsOrGatesTotal: Int
  let terminalTotal: Int
  let usefulProgressTotal: Int
  let usefulProgressRate: Double
  let noProgressRate: Double
  let testsPassedAfterContinuationTotal: Int
  let followupValidationTotal: Int
  let followupValidationSuccessTotal: Int
  let followupValidationSuccessRate: Double
  let leadAutoSuccessTotal: Int
  let leadAutoSuccessRate: Double
  let operatorMCPSuccessTotal: Int
  let operatorMCPSuccessRate: Double
  let timeSavedSecondsTotal: Int
  let timeSavedSampleCount: Int
  let averageTimeSavedSeconds: Double
  let providerSessionBudgetInputTokensTotal: Int
  let providerSessionBudgetOutputTokensTotal: Int
  let providerSessionBudgetCachedInputTokensTotal: Int
  let providerSessionBudgetCostCentsTotal: Int
  let providerSessionResurrectionAttachSuccessTotal: Int
  let providerSessionResurrectionAttachFailureTotal: Int
  let providerSessionResurrectionPromptSentTotal: Int
  let orphanReapAttemptedTotal: Int
  let orphanReapVerifiedTotal: Int
  let resurrectionUnsupportedTotal: Int

  enum CodingKeys: String, CodingKey {
    case runID = "runId", admissionTotal, acceptedTotal, rejectedTotal, replayTotal, successTotal
    case noProgressTotal, failedTotal, cancelledTotal, freshSessionAvoidedTotal, leadAutoTotal
    case operatorMCPTotal = "operatorMcpTotal", changedFilesTotal, testsOrGatesTotal, terminalTotal
    case usefulProgressTotal, usefulProgressRate, noProgressRate, testsPassedAfterContinuationTotal
    case followupValidationTotal, followupValidationSuccessTotal, followupValidationSuccessRate
    case leadAutoSuccessTotal, leadAutoSuccessRate
    case operatorMCPSuccessTotal = "operatorMcpSuccessTotal", operatorMCPSuccessRate = "operatorMcpSuccessRate"
    case timeSavedSecondsTotal, timeSavedSampleCount, averageTimeSavedSeconds
    case providerSessionBudgetInputTokensTotal, providerSessionBudgetOutputTokensTotal
    case providerSessionBudgetCachedInputTokensTotal, providerSessionBudgetCostCentsTotal
    case providerSessionResurrectionAttachSuccessTotal, providerSessionResurrectionAttachFailureTotal
    case providerSessionResurrectionPromptSentTotal, orphanReapAttemptedTotal
    case orphanReapVerifiedTotal, resurrectionUnsupportedTotal
  }
}

struct P058EscalationRunReadbackReadModel: Decodable, Equatable, Sendable {
  let runID: String
  let chains: [EscalationChainStateDTO]
  let chainsTruncated: Bool
  let chainsTotal: Int
  let pausedChainCount: Int
  let hasActiveEscalation: Bool
  let dominantPauseReasonRaw: String?

  enum CodingKeys: String, CodingKey {
    case runID = "runId", chains, chainsTruncated, chainsTotal
    case pausedChainCount, hasActiveEscalation, dominantPauseReasonRaw
  }
}

struct P031StageDetailReadModel: Decodable, Equatable, Sendable {
  let stage: P031StageReadModel?

  nonisolated var freshnessStates: [P031FreshnessState] {
    [stage?.freshnessState].compactMap { $0 }
  }
}

protocol P031WorkflowReadStore: Sendable {
  func fetchIdeas(includeArchived: Bool) async throws -> [P031IdeaReadModel]
  func fetchRuns() async throws -> [P031RunRowReadModel]
  func fetchRunDetail(runID: String) async throws -> P031RunDetailReadModel
  func fetchIdea(id: String) async throws -> P031IdeaReadModel?
  func fetchStageDetail(stageExecutionID: String) async throws -> P031StageDetailReadModel
  func fetchStages(runID: String) async throws -> [P031StageReadModel]
  func fetchApprovalInbox() async throws -> [P031ApprovalReadModel]
  func fetchArtifacts(runID: String) async throws -> [P031ArtifactReadModel]
  func fetchArtifactPayload(artifactID: String) async throws -> P031ArtifactReadModel
  func fetchTimelineRawDetail(handle: String) async throws -> P031TimelineRawDetailReadModel
  func fetchReportMetadata(runID: String) async throws -> [P031ReportMetadataReadModel]
  func fetchDaemonStatus() async throws -> P031DaemonStatusReadModel
  nonisolated func subscribeToRunStatus(runID: String) throws -> AsyncThrowingStream<
    P031RunStatusChangedReadModel, Error
  >
  nonisolated func subscribeToRunStatusChanges(runID: String?) throws -> AsyncThrowingStream<
    P031RunStatusChangedReadModel, Error
  >
  nonisolated func subscribeToRuntimeTimeline(runID: String) throws -> AsyncThrowingStream<
    P031RuntimeTimelineEventReadModel, Error
  >
  nonisolated func subscribeToRuntimeTimelineStream(runID: String) throws -> AsyncThrowingStream<
    P031RuntimeTimelineStreamItem, Error
  >
  nonisolated func subscribeToDaemonStatus() throws -> AsyncThrowingStream<P031DaemonStatusReadModel, Error>
}

enum P031RuntimeTimelineStreamItem: Sendable {
  case ready
  case event(P031RuntimeTimelineEventPresentation)
}

struct P031GraphQLDocumentSet: Equatable, Sendable {
  let ideas: String
  let runsHome: String
  let runDetail: String
  let stageDetail: String
  let stages: String
  let approvalInbox: String
  let artifacts: String
  let artifactPayload: String
  let timelineRawDetail: String
  let reportMetadata: String
  let daemonStatus: String
  let ideaTitle: String
  let runStatusChanged: String
  let runtimeStatusChanged: String
  let daemonStatusChanged: String
}

enum P031GraphQLDocuments {
  nonisolated private static let ideaFields =
    "id title body workspaceRootPath projectKey status createdAt archivedAt"

  nonisolated private static let runSummaryFields = """
    id status ideaId projectKey workflowId workflowTitle workflowSnapshotHash catalogSnapshotHash freshnessState
    totalStages completedStages failedStages pendingApprovals
    implementationCompletion {
      status { value raw known } failureClass workChangeKind activationSource
      ingestionBoundaryFailure { value raw known } completionTurnAttempted
      completionTurnResult { value raw known } terminalResponseStatus
      completionTextCaptures {
        promptKind turnIndex terminalResponseStatus completionTextStatus completionTextCaptureSource
        completionTextRawByteLimit completionTextCapturedByteCount completionTextTruncated
        extractionInputTruncated extractionInputSha256 redactedTextArtifactPath textAbsenceReason createdAt
      }
      freshRequiredOutputCount staleRequiredOutputCount missingRequiredOutputCount controlPlaneOutputCount
      receiptArtifactPath failedStageEvidencePath nextOperatorAction { value raw known }
    }
    implementationCloseoutReadinessSummary: closeoutReadinessSummaryJson
    rolloutContractReadbackJson sideEffectReadbackJson
    """

  nonisolated private static let stageFields = """
    id runId stageId label status iteration attemptNumber startedAt completedAt settlementKind
    hasArtifacts hasPendingApproval hasValidationFailure projectionPresent projectionUpdatedAt projectionLag freshnessState
    """

  nonisolated private static let approvalFields = """
    id runId stageId decision freshnessState disabledReasonCode writePathState
    availableActions disabledReason diagnosticId serverDebugDetail
    """

  nonisolated private static let artifactMetadataFields = """
    createdAt agentId name contractId format isPinned reportKind reportVersion
    outputSettlement sourceGenerationVerified freshnessState payloadAvailabilityState payloadUnavailableReasonCode
    """

  nonisolated static let ideas =
    "query P031Ideas($includeArchived: Boolean) { ideas(includeArchived: $includeArchived) { \(ideaFields) } }"

  nonisolated static let runsHome =
    "query P031RunsHome { runs(includeTerminal: true) { \(runSummaryFields) } }"

  nonisolated static let runDetail = """
    query P031RunDetail($runId: ID!) {
      run(id: $runId) { \(runSummaryFields) }
      stages(runId: $runId) {
        \(stageFields)
        executions {
          id agentId status
          output_contract_repair: outputContractRepair {
            schema_version: schemaVersion repair_attempt_id: repairAttemptId run_id: runId
            stage_execution_id: stageExecutionId agent_execution_id: agentExecutionId
            session_generation_id: sessionGenerationId role provider_family: providerFamilyRaw
            adapter_family: adapterFamilyRaw required_output_mode: requiredOutputMode
            initial_failure_class: initialFailureClass initial_failure_subtype: initialFailureSubtype
            status presentation_category: presentationCategory recommended_next_action: recommendedNextAction
            required_outputs: requiredOutputs { name contract_id: contractId canonical_path: canonicalPath }
            same_session_repair: sameSessionRepair { result turn_count: turnCount deadline_seconds: deadlineSeconds reason repair_attempt_id: repairAttemptId }
            transcript_recovery: transcriptRecovery { result result_subtype: resultSubtype recovery_source: recoverySource bytes_examined: bytesExamined max_recovery_payload_bytes: maxRecoveryPayloadBytes max_json_depth: maxJsonDepth max_chunks_examined: maxChunksExamined recovery_parser_version: recoveryParserVersion }
            provider_fallback: providerFallback { result fallback_profile: fallbackProfile fallback_agent_execution_id: fallbackAgentExecutionId parent_failed_agent_execution_id: parentFailedAgentExecutionId fallback_packet_hash: fallbackPacketHash fallback_principal_id: fallbackPrincipalId fallback_principal_capability_hash: fallbackPrincipalCapabilityHash deadline_seconds: deadlineSeconds }
            provider_plan_evidence: providerPlanEvidence { paths redactions_applied: redactionsApplied truncated_at_cap: truncatedAtCap accepted_as_output: acceptedAsOutput }
            permission_decisions: permissionDecisions { method resource_kind: resourceKind decision reason }
            budget { repair_consumed: repairConsumed fallback_consumed: fallbackConsumed repair_max_per_invocation: repairMaxPerInvocation fallback_max_per_invocation: fallbackMaxPerInvocation }
            lease { key kind state settled_result: settledResult reclamation_reason: reclamationReason owner_principal_id: ownerPrincipalId acquired_at: acquiredAt expires_at: expiresAt lease_seconds: leaseSeconds }
            policy_feature_flags: policyFeatureFlags repair_prompt_template_version: repairPromptTemplateVersion
            recovery_parser_version: recoveryParserVersion final_output_settlement: finalOutputSettlement
            evidence_artifact_path: evidenceArtifactPath evidence_version: evidenceVersion
            projection_integrity: projectionIntegrity projection_stale_since: projectionStaleSince
            recorded_at: recordedAt created_at: createdAt updated_at: updatedAt
          }
        }
      }
      runStageTopology(runId: $runId) {
        stageId label order ownerAgentId ownerAgentTitle status isCurrent iteration attemptNumber
        startedAt completedAt approvalRequired artifactCount communicationCount
        occurrences { agentId agentTitle taskName status provider model effort executionCount }
        transitions { toStageId toLabel detail }
      }
      activeAgentExecutions(runId: $runId) {
        id stageExecutionId agentId agentTitle provider model status startedAt completedAt stageLabel taskLabel
        lastEventAt eventCount selectionOrder selectionUnavailableReason sessionLineageId sessionGenerationId
      }
      continuations(runId: $runId) {
        id runId stageExecutionId agentExecutionId modeRaw modeDisplay triggerKindRaw triggerKindDisplay
        statusRaw statusDisplay isTerminal failureReason reconciliationStatus requestFingerprintSha256
        canonicalRequestArtifactId attachReceiptArtifactId evidenceBundleArtifactId worktreeReadbackArtifactId
        continuationReportArtifactId responseFingerprintSha256 responseArtifactId resultOrNoProgressArtifactId
        conflictCount createdAt updatedAt freshnessState projectionLagMs
      }
      continuationMetricsSummary(runId: $runId) {
        runId admissionTotal acceptedTotal rejectedTotal replayTotal successTotal noProgressTotal failedTotal
        cancelledTotal freshSessionAvoidedTotal leadAutoTotal operatorMcpTotal changedFilesTotal testsOrGatesTotal
        terminalTotal usefulProgressTotal usefulProgressRate noProgressRate testsPassedAfterContinuationTotal
        followupValidationTotal followupValidationSuccessTotal followupValidationSuccessRate leadAutoSuccessTotal
        leadAutoSuccessRate operatorMcpSuccessTotal operatorMcpSuccessRate timeSavedSecondsTotal timeSavedSampleCount
        averageTimeSavedSeconds providerSessionBudgetInputTokensTotal providerSessionBudgetOutputTokensTotal
        providerSessionBudgetCachedInputTokensTotal providerSessionBudgetCostCentsTotal
        providerSessionResurrectionAttachSuccessTotal providerSessionResurrectionAttachFailureTotal
        providerSessionResurrectionPromptSentTotal orphanReapAttemptedTotal orphanReapVerifiedTotal resurrectionUnsupportedTotal
      }
      runEscalationReadback(runId: $runId) {
        runId chainsTotal chainsTruncated pausedChainCount hasActiveEscalation dominantPauseReasonRaw
        chains {
          id runId stageId agentId policyId policyHash statusRaw currentTierId currentTierKindRaw chainAttemptIndex
          triggerRaw pauseReasonRaw waitingRetryAfterUntil traceUnavailableReasonRaw escalationTraceJsonRedacted
          policyDriftState externalAcknowledgementRef featureFlagState operatorActionHint runbookAnchor
          createdAt updatedAt executionMetasTruncated
          executionMetas { agentExecutionId escalationLedgerId tierId tierKindRaw tierAttemptIndex triggerRaw digestVersion capacityProbeCounter createdAt updatedAt }
        }
      }
      artifacts(runId: $runId) { id runId stageId sourceStageExecutionId sourceAgentExecutionId \(artifactMetadataFields) diagnosticId serverDebugDetail }
      approvalInbox(runId: $runId) { \(approvalFields) }
    }
    """

  nonisolated static let stageDetail =
    "query P031StageDetail($stageExecutionId: ID!) { stage(id: $stageExecutionId) { \(stageFields) } }"

  nonisolated static let stages =
    "query P031Stages($runId: ID!) { stages(runId: $runId) { \(stageFields) } }"

  nonisolated static let approvalInbox =
    "query P031ApprovalInbox { approvalInbox { \(approvalFields) } }"

  static let approveApproval =
    "mutation P072ApproveApproval($approvalId: ID!, $requestId: String!) { approveApproval(approvalId: $approvalId, requestId: $requestId) { approval { \(approvalFields) } journalId conflictResultCode } }"

  static let rejectApproval =
    "mutation P072RejectApproval($approvalId: ID!, $reason: String!, $requestId: String!) { rejectApproval(approvalId: $approvalId, reason: $reason, requestId: $requestId) { approval { \(approvalFields) } journalId conflictResultCode } }"

  nonisolated static let artifacts =
    "query P031Artifacts($runId: ID!) { artifacts(runId: $runId) { id runId stageId sourceStageExecutionId \(artifactMetadataFields) diagnosticId serverDebugDetail } }"

  nonisolated static let artifactPayload =
    "query P031ArtifactPayload($artifactId: ID!) { artifact(id: $artifactId) { id runId stageId sourceStageExecutionId \(artifactMetadataFields) payloadText diagnosticId serverDebugDetail } }"

  nonisolated static let timelineRawDetail =
    "query P031TimelineRawDetail($handle: ID!) { timelineRawDetail(handle: $handle) { status rawDetail rawDetailBytes rawDetailDigest errorReason } }"

  nonisolated static let reportMetadata =
    "query P031ReportMetadata($runId: ID!) { artifacts(runId: $runId) { id name format reportKind reportVersion freshnessState payloadAvailabilityState payloadUnavailableReasonCode diagnosticId serverDebugDetail } }"

  nonisolated static let runStatusChanged =
    "subscription P031RunStatusChanged($runId: ID) { runStatusChanged(runId: $runId) { id status freshnessState projectionUpdatedAt projectionLag } }"

  nonisolated static let runtimeStatusChanged = """
    subscription P031RuntimeStatusChanged($runId: ID!) {
      runtimeStatusChanged(runId: $runId) {
        id runId stageId agentId provider eventKind title detail surfaceLabel sessionGenerationId timestamp
        rawDetail rawDetailBytes rawDetailTruncated rawDetailHandle rawDetailDigest fullRawAvailable
        detailDigest detailCharCount chunkCount isStreaming isTerminal stateLabel
        gapDetected
        requiresFullRefetch
      }
    }
    """

  nonisolated static let daemonStatus = "query P031DaemonStatus { daemonStatus { json } }"
  nonisolated static let ideaTitle = "query P031IdeaTitle($ideaId: ID!) { idea(id: $ideaId) { \(ideaFields) } }"
  nonisolated static let daemonStatusChanged = "subscription P031DaemonStatusChanged { daemonStatusChanged { json } }"

  nonisolated static let defaultSet = P031GraphQLDocumentSet(
    ideas: ideas, runsHome: runsHome, runDetail: runDetail, stageDetail: stageDetail, stages: stages,
    approvalInbox: approvalInbox, artifacts: artifacts, artifactPayload: artifactPayload,
    timelineRawDetail: timelineRawDetail, reportMetadata: reportMetadata, daemonStatus: daemonStatus,
    ideaTitle: ideaTitle, runStatusChanged: runStatusChanged, runtimeStatusChanged: runtimeStatusChanged,
    daemonStatusChanged: daemonStatusChanged
  )
}

struct P031GraphQLWorkflowReadStore<
  ReadTransport: P031GraphQLReadTransport, SubscriptionTransport: P031GraphQLSubscriptionTransport
>: P031WorkflowReadStore {
  private let readClient: P031GraphQLReadClient<ReadTransport>
  private let subscriptionClient: P031GraphQLSubscriptionClient<SubscriptionTransport>
  private let documents: P031GraphQLDocumentSet

  nonisolated init(
    readTransport: ReadTransport,
    subscriptionTransport: SubscriptionTransport,
    documents: P031GraphQLDocumentSet = P031GraphQLDocuments.defaultSet
  ) {
    self.readClient = P031GraphQLReadClient(transport: readTransport)
    self.subscriptionClient = P031GraphQLSubscriptionClient(transport: subscriptionTransport)
    self.documents = documents
  }

  func fetchIdeas(includeArchived: Bool = false) async throws -> [P031IdeaReadModel] {
    try await readClient.execute(IdeasPayload.self, operationName: "P031Ideas", document: documents.ideas, variables: ["includeArchived": .bool(includeArchived)]).ideas
  }

  func fetchRuns() async throws -> [P031RunRowReadModel] {
    let payload = try await readClient.execute(RunsPayload.self, operationName: "P031RunsHome", document: documents.runsHome)
    return await enrichRunsWithIdeaTitles(payload.runs)
  }

  func fetchRunDetail(runID: String) async throws -> P031RunDetailReadModel {
    let detail = try await readClient.execute(P031RunDetailReadModel.self, operationName: "P031RunDetail", document: documents.runDetail, variables: ["runId": .string(runID)])
    guard let run = detail.run, let ideaID = run.ideaID, run.ideaTitle == nil,
          let ideaTitle = await fetchIdeaTitle(ideaID: ideaID)
    else { return detail }
    return detail.with(run: run.withIdeaTitle(ideaTitle), idea: detail.idea)
  }

  func fetchIdea(id: String) async throws -> P031IdeaReadModel? {
    try await readClient.execute(IdeaPayload.self, operationName: "P031IdeaTitle", document: documents.ideaTitle, variables: ["ideaId": .string(id)]).idea
  }

  func fetchStageDetail(stageExecutionID: String) async throws -> P031StageDetailReadModel {
    try await readClient.execute(P031StageDetailReadModel.self, operationName: "P031StageDetail", document: documents.stageDetail, variables: ["stageExecutionId": .string(stageExecutionID)])
  }

  func fetchStages(runID: String) async throws -> [P031StageReadModel] {
    try await readClient.execute(StagesPayload.self, operationName: "P031Stages", document: documents.stages, variables: ["runId": .string(runID)]).stages
  }

  func fetchApprovalInbox() async throws -> [P031ApprovalReadModel] {
    try await readClient.execute(ApprovalInboxPayload.self, operationName: "P031ApprovalInbox", document: documents.approvalInbox).approvalInbox
  }

  func fetchArtifacts(runID: String) async throws -> [P031ArtifactReadModel] {
    try await readClient.execute(ArtifactsPayload.self, operationName: "P031Artifacts", document: documents.artifacts, variables: ["runId": .string(runID)]).artifacts
  }

  func fetchArtifactPayload(artifactID: String) async throws -> P031ArtifactReadModel {
    ForgeLogger.ui.info("P031ArtifactPayload request artifactID=\(artifactID)")
    do {
      let payload = try await readClient.execute(ArtifactPayload.self, operationName: "P031ArtifactPayload", document: documents.artifactPayload, variables: ["artifactId": .string(artifactID)])
      guard let artifact = payload.artifact else {
        ForgeLogger.ui.error("P031ArtifactPayload missing artifact artifactID=\(artifactID)")
        throw P031GraphQLReadBoundaryError.missingData("P031ArtifactPayload")
      }
      ForgeLogger.ui.info("P031ArtifactPayload response artifactID=\(artifact.id) payloadState=\(artifact.payloadAvailabilityState.rawValue) hasPayload=\((artifact.payloadText?.isEmpty == false)) reason=\(artifact.payloadUnavailableReasonCode?.rawValue ?? "nil")")
      return artifact
    } catch {
      ForgeLogger.ui.error("P031ArtifactPayload failed artifactID=\(artifactID) error=\(String(describing: error))")
      throw error
    }
  }

  func fetchTimelineRawDetail(handle: String) async throws -> P031TimelineRawDetailReadModel {
    try await readClient.execute(TimelineRawDetailPayload.self, operationName: "P031TimelineRawDetail", document: documents.timelineRawDetail, variables: ["handle": .string(handle)]).timelineRawDetail
  }

  func fetchReportMetadata(runID: String) async throws -> [P031ReportMetadataReadModel] {
    try await readClient.execute(ReportMetadataPayload.self, operationName: "P031ReportMetadata", document: documents.reportMetadata, variables: ["runId": .string(runID)]).artifacts.filter(\.isReportMetadata)
  }

  func fetchDaemonStatus() async throws -> P031DaemonStatusReadModel {
    let payload = try await readClient.execute(DaemonStatusPayload.self, operationName: "P031DaemonStatus", document: documents.daemonStatus)
    return try Self.decodeDaemonStatusJSON(payload.daemonStatus.json)
  }

  nonisolated func subscribeToRunStatus(runID: String) throws -> AsyncThrowingStream<P031RunStatusChangedReadModel, Error> {
    try subscribeToRunStatusChanges(runID: runID)
  }

  nonisolated func subscribeToRunStatusChanges(runID: String?) throws -> AsyncThrowingStream<P031RunStatusChangedReadModel, Error> {
    let variables = runID.map { ["runId": P031GraphQLVariableValue.string($0)] } ?? [:]
    return try subscriptionClient.subscribe(RunStatusChangedPayload.self, operationName: "P031RunStatusChanged", document: documents.runStatusChanged, variables: variables)
      .map(\.runStatusChanged)
  }

  nonisolated func subscribeToRuntimeTimeline(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineEventReadModel, Error> {
    try subscriptionClient.subscribe(RuntimeStatusChangedPayload.self, operationName: "P031RuntimeStatusChanged", document: documents.runtimeStatusChanged, variables: ["runId": .string(runID)])
      .map(\.runtimeStatusChanged)
  }

  nonisolated func subscribeToRuntimeTimelineStream(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineStreamItem, Error> {
    let rawStream = try subscriptionClient.subscribe(operationName: "P031RuntimeStatusChanged", document: documents.runtimeStatusChanged, variables: ["runId": .string(runID)])
    return AsyncThrowingStream(bufferingPolicy: .bufferingNewest(256)) { continuation in
      let task = Task {
        do {
          for try await data in rawStream {
            if data.isEmpty { continuation.yield(.ready); continue }
            let payload = try P031GraphQLResponseDecoder.decode(RuntimeStatusChangedPayload.self, from: data, operationName: "P031RuntimeStatusChanged")
            if let presentation = P031RuntimeTimelineEventPresenter.presentation(for: payload.runtimeStatusChanged) {
              if case .dropped = continuation.yield(.event(presentation)) {
                continuation.finish(throwing: P031GraphQLReadBoundaryError.transportFailed("timeline_buffer_overflow"))
                return
              }
            }
          }
          continuation.finish()
        } catch {
          continuation.finish(throwing: error)
        }
      }
      continuation.onTermination = { _ in task.cancel() }
    }
  }

  nonisolated func subscribeToDaemonStatus() throws -> AsyncThrowingStream<P031DaemonStatusReadModel, Error> {
    try subscriptionClient.subscribe(DaemonStatusChangedPayload.self, operationName: "P031DaemonStatusChanged", document: documents.daemonStatusChanged)
      .map { try Self.decodeDaemonStatusJSON($0.daemonStatusChanged.json) }
  }

  nonisolated private static func decodeDaemonStatusJSON(_ json: String) throws -> P031DaemonStatusReadModel {
    guard let data = json.data(using: .utf8) else {
      throw P031GraphQLReadBoundaryError.decodingFailed("daemonStatus.json was not UTF-8")
    }
    do {
      guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any],
            let rawState = object["state"] as? String,
            let state = P031DaemonLifecycleState(rawValue: rawState)
      else {
        throw P031GraphQLReadBoundaryError.decodingFailed("daemonStatus.json did not include a valid state")
      }
      return P031DaemonStatusReadModel(
        state: state,
        schemaVersion: object["schema_version"] as? Int,
        binarySchemaVersion: object["binary_schema_version"] as? Int,
        buildSHA: object["build_sha"] as? String,
        startedAt: object["started_at"] as? String,
        lastStateChangeAt: object["last_state_change_at"] as? String,
        restartCountSinceBoot: object["restart_count_since_boot"] as? Int,
        pid: object["pid"] as? Int,
        rawJSON: json
      )
    } catch {
      throw P031GraphQLReadBoundaryError.decodingFailed(error.localizedDescription)
    }
  }

  private func enrichRunsWithIdeaTitles(_ runs: [P031RunRowReadModel]) async -> [P031RunRowReadModel] {
    var ideaTitles: [String: String] = [:]
    for ideaID in Set(runs.compactMap(\.ideaID)) { ideaTitles[ideaID] = await fetchIdeaTitle(ideaID: ideaID) }
    return runs.map { run in run.ideaID.map { run.withIdeaTitle(ideaTitles[$0]) } ?? run }
  }

  private func fetchIdeaTitle(ideaID: String) async -> String? { (try? await fetchIdea(id: ideaID))?.title }

  private struct RunsPayload: Decodable { let runs: [P031RunRowReadModel] }
  private struct IdeasPayload: Decodable { let ideas: [P031IdeaReadModel] }
  private struct IdeaPayload: Decodable { let idea: P031IdeaReadModel? }
  private struct StagesPayload: Decodable { let stages: [P031StageReadModel] }
  private struct ApprovalInboxPayload: Decodable { let approvalInbox: [P031ApprovalReadModel] }
  private struct ArtifactsPayload: Decodable { let artifacts: [P031ArtifactReadModel] }
  private struct ArtifactPayload: Decodable { let artifact: P031ArtifactReadModel? }
  private struct TimelineRawDetailPayload: Decodable { let timelineRawDetail: P031TimelineRawDetailReadModel }
  private struct ReportMetadataPayload: Decodable { let artifacts: [P031ReportMetadataReadModel] }
  private struct DaemonStatusPayload: Decodable { let daemonStatus: DaemonStatusJSONPayload }
  nonisolated private struct RunStatusChangedPayload: Decodable { let runStatusChanged: P031RunStatusChangedReadModel }
  nonisolated private struct RuntimeStatusChangedPayload: Decodable { let runtimeStatusChanged: P031RuntimeTimelineEventReadModel }
  nonisolated private struct DaemonStatusChangedPayload: Decodable { let daemonStatusChanged: DaemonStatusJSONPayload }
  nonisolated private struct DaemonStatusJSONPayload: Decodable { let json: String }
}

// MARK: - P046 session observability store conformance

extension P031GraphQLWorkflowReadStore: P046SessionStore {
  private nonisolated struct P046CapabilityPayload: Decodable, Sendable { let sessionObservabilityAvailable: Bool }
  private nonisolated struct P046LineagesPayload: Decodable, Sendable { let sessionLineages: P046SessionLineageConnectionReadModel }
  private nonisolated struct P046KpiPayload: Decodable, Sendable { let sessionKpiSummary: P046SessionKpiSummaryReadModel }
  private nonisolated struct P046HealthPayload: Decodable, Sendable { let sessionHealth: P046SessionHealthReadModel }
  private nonisolated struct P046StatusChangedPayload: Decodable, Sendable { let sessionStatusChanged: P046SessionStatusChangedReadModel }

  func checkP046SchemaAvailability() async throws -> Bool {
    try await readClient.execute(P046CapabilityPayload.self, operationName: "P046CapabilityCheck", document: P046GraphQLDocuments.capabilityCheck, variables: [:]).sessionObservabilityAvailable
  }

  func fetchP046SessionLineages(runID: String) async throws -> P046SessionLineageConnectionReadModel {
    try await readClient.execute(P046LineagesPayload.self, operationName: "P046SessionLineages", document: P046GraphQLDocuments.sessionLineages, variables: ["runId": .string(runID), "first": .int(100)]).sessionLineages
  }

  func fetchP046SessionKpiSummary(runID: String) async throws -> P046SessionKpiSummaryReadModel {
    try await readClient.execute(P046KpiPayload.self, operationName: "P046SessionKpiSummary", document: P046GraphQLDocuments.sessionKpiSummary, variables: ["runId": .string(runID)]).sessionKpiSummary
  }

  func fetchP046SessionHealth(runID: String) async throws -> P046SessionHealthReadModel {
    try await readClient.execute(P046HealthPayload.self, operationName: "P046SessionHealth", document: P046GraphQLDocuments.sessionHealth, variables: ["runId": .string(runID)]).sessionHealth
  }

  nonisolated func subscribeP046SessionStatusChanged(runID: String) throws -> AsyncThrowingStream<P046SessionStatusChangedReadModel, Error> {
    try subscriptionClient.subscribe(P046StatusChangedPayload.self, operationName: "P046SessionStatusChanged", document: P046GraphQLDocuments.sessionStatusChanged, variables: ["runId": .string(runID)])
      .map(\.sessionStatusChanged)
  }
}

extension AsyncThrowingStream where Element: Sendable {
  nonisolated fileprivate func map<Mapped: Sendable>(
    _ transform: @escaping @Sendable (Element) throws -> Mapped
  ) -> AsyncThrowingStream<Mapped, Error> {
    compactMap { try transform($0) }
  }

  nonisolated fileprivate func compactMap<Mapped: Sendable>(
    _ transform: @escaping @Sendable (Element) throws -> Mapped?
  ) -> AsyncThrowingStream<Mapped, Error> {
    AsyncThrowingStream<Mapped, Error> { continuation in
      let task = Task {
        do {
          for try await element in self {
            if let mapped = try transform(element) { continuation.yield(mapped) }
          }
          continuation.finish()
        } catch {
          continuation.finish(throwing: error)
        }
      }
      continuation.onTermination = { _ in task.cancel() }
    }
  }
}

struct P031DiagnosticCopyItem: Equatable, Sendable {
  let label: String
  let value: String
}

struct P031ApprovalDiagnosticPresentation: Equatable, Sendable {
  let title: String
  let body: String
  let actionLabel: String?
  let followUpID: String?
  let copyItems: [P031DiagnosticCopyItem]
}

enum P031ExternalWriteWorkflow: String, Equatable, Sendable {
  case cli, mcpTerminal, automation, nonP031UI
}

enum P031ExternalWritePathGuideState: Equatable, Sendable {
  case unavailable
  case documented(P031ExternalWriteWorkflow)

  nonisolated var cliWorkflowDocumented: Bool {
    if case .documented(.cli) = self { return true }
    return false
  }

  nonisolated var guideAvailable: Bool {
    if case .documented = self { return true }
    return false
  }
}

struct P031OperatorWritePathGuideSummaryPresentation: Equatable, Sendable {
  let rows: [P031OperatorWritePathGuideRowPresentation]
  let availableExternalWorkflowCount: Int
  let unavailableCount: Int
  let pendingOrInvalidCount: Int
  let emptyStateTitle: String?
}

struct P031OperatorWritePathGuideResolution: Equatable, Sendable {
  let guide: P031OperatorWritePathGuide?
  let approvalResolutionState: P031ExternalWritePathGuideState
  let summaryPresentation: P031OperatorWritePathGuideSummaryPresentation
  let errorDescription: String?

  nonisolated static var unavailable: P031OperatorWritePathGuideResolution {
    P031OperatorWritePathGuideResolution(
      guide: nil, approvalResolutionState: .unavailable,
      summaryPresentation: P031OperatorWritePathGuidePresenter.unavailablePresentation(),
      errorDescription: nil
    )
  }
}

struct P031OperatorWritePathGuideRowPresentation: Equatable, Sendable {
  let removedControlID: String
  let title: String
  let statusLabel: String
  let workflowLabel: String
  let toolLabel: String?
  let requiredIdentifierLabels: [String]
  let followUpID: String?
  let canExecuteFromUI: Bool
  let accessibilityLabel: String
}

struct P031OperatorWritePathGuide: Decodable, Equatable, Sendable {
  nonisolated static let requiredSchemaVersion = "p031-operator-write-path-guide-v1"
  nonisolated static let requiredRemovedControlIdentifierRequirements:
    [(controlID: String, requiredIdentifiers: Set<String>)] = [
      ("ideas.create", []), ("runs.start", ["idea_id"]), ("runs.cancel", ["run_id"]),
      ("stages.retry", ["run_id", "stage_id"]),
      ("approvals.resolve", ["approval_id", "run_id", "stage_id"]),
      ("steward.run_analysis", ["run_id"]), ("session.reset", ["run_id"]),
      ("session.resume", ["run_id"]), ("runs.clone", ["run_id"]),
      ("runs.compare", ["run_id"]), ("experiments.launch", ["run_id"]),
      ("runtime.health", ["run_id"]), ("agents.reset", ["run_id"]),
    ]

  let schemaVersion: String?
  let rows: [P031OperatorWritePathGuideRow]

  enum CodingKeys: String, CodingKey { case schemaVersion = "schema_version", rows }

  nonisolated func approvalResolutionState() -> P031ExternalWritePathGuideState {
    state(forRemovedControlID: "approvals.resolve", requiringIdentifiers: ["approval_id", "run_id", "stage_id"])
  }

  nonisolated func state(
    forRemovedControlID removedControlID: String,
    requiringIdentifiers requiredIdentifiers: Set<String>
  ) -> P031ExternalWritePathGuideState {
    let target = P031OperatorWritePathGuideRow.normalizedIdentifier(removedControlID)
    guard schemaVersion == Self.requiredSchemaVersion,
          hasCompleteRemovedControlCoverage,
          let row = rows.first(where: { P031OperatorWritePathGuideRow.normalizedIdentifier($0.removedControlID) == target }),
          row.isGateCompatible,
          row.supportsExternalWorkflow(requiringIdentifiers: requiredIdentifiers)
    else { return .unavailable }

    switch row.externalWorkflowKind {
    case .cli: return .documented(.cli)
    case .mcpTerminal: return .documented(.mcpTerminal)
    case .automation: return .documented(.automation)
    case .nonP031UI: return .documented(.nonP031UI)
    case .temporarilyUnavailable, .unknown: return .unavailable
    }
  }

  nonisolated var isCurrentSchema: Bool { schemaVersion == Self.requiredSchemaVersion }
  nonisolated var hasCompleteRemovedControlCoverage: Bool {
    missingRemovedControlCoverage.isEmpty && unknownRemovedControlIDs.isEmpty
  }

  nonisolated var missingRemovedControlCoverage: [String] {
    let rowsByControlID = Dictionary(grouping: rows) { P031OperatorWritePathGuideRow.normalizedIdentifier($0.removedControlID) }
    return Self.requiredRemovedControlIdentifierRequirements.compactMap { req in
      let key = P031OperatorWritePathGuideRow.normalizedIdentifier(req.controlID)
      guard let matching = rowsByControlID[key], matching.count == 1 else { return req.controlID }
      let ids = Set(matching[0].normalizedRequiredIdentifiers)
      return (!ids.isEmpty && req.requiredIdentifiers.isSubset(of: ids)) ? nil : req.controlID
    }
  }

  nonisolated var unknownRemovedControlIDs: [String] {
    let required = Set(Self.requiredRemovedControlIdentifierRequirements.map { P031OperatorWritePathGuideRow.normalizedIdentifier($0.controlID) })
    let present = Set(rows.map { P031OperatorWritePathGuideRow.normalizedIdentifier($0.removedControlID) })
    return Array(present.subtracting(required)).sorted()
  }
}

enum P031OperatorWritePathGuideResolver {
  static func resolve(from data: Data?) -> P031OperatorWritePathGuideResolution {
    guard let data else { return .unavailable }
    func failed(_ guide: P031OperatorWritePathGuide?, _ message: String) -> P031OperatorWritePathGuideResolution {
      P031OperatorWritePathGuideResolution(
        guide: guide, approvalResolutionState: .unavailable,
        summaryPresentation: P031OperatorWritePathGuidePresenter.unavailablePresentation(),
        errorDescription: message
      )
    }
    do {
      let guide = try JSONDecoder().decode(P031OperatorWritePathGuide.self, from: data)
      guard guide.isCurrentSchema else { return failed(guide, "External write-path guide schema is unavailable") }
      guard guide.hasCompleteRemovedControlCoverage else { return failed(guide, "External write-path guide coverage is incomplete") }
      guard guide.rows.allSatisfy(\.isGateCompatible) else { return failed(guide, "External write-path guide row contract is incomplete") }
      return P031OperatorWritePathGuideResolution(
        guide: guide, approvalResolutionState: guide.approvalResolutionState(),
        summaryPresentation: P031OperatorWritePathGuidePresenter.presentation(for: guide),
        errorDescription: nil
      )
    } catch {
      return failed(nil, P031ReadErrorPresenter.description(for: error))
    }
  }
}

struct P031OperatorWritePathGuideRow: Decodable, Equatable, Sendable {
  let removedControlID: String
  let removedControlLabel: String
  let externalWorkflowKind: P031OperatorWritePathExternalWorkflowKind
  let externalWorkflowNameOrTool: String?
  let requiredIdentifiers: [String]
  let minimumParameterShape: String?
  let unavailableReason: String?
  let expectedSuccessOutput: String?
  let followUpID: String?
  let operatorNotes: String?
  let validationStatus: P031OperatorWritePathValidationStatus
  private let presentContractKeys: Set<String>

  enum CodingKeys: String, CodingKey, CaseIterable {
    case removedControlID = "removed_control_id", removedControlLabel = "removed_control_label"
    case externalWorkflowKind = "external_workflow_kind", externalWorkflowNameOrTool = "external_workflow_name_or_tool"
    case requiredIdentifiers = "required_identifiers", minimumParameterShape = "minimum_parameter_shape"
    case unavailableReason = "unavailable_reason", expectedSuccessOutput = "expected_success_output"
    case followUpID = "follow_up_id", operatorNotes = "operator_notes", validationStatus = "validation_status"
  }

  nonisolated static let requiredContractKeys: Set<String> = Set(CodingKeys.allCases.map(\.rawValue))

  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    presentContractKeys = Set(c.allKeys.map(\.rawValue))
    removedControlID = try c.decode(String.self, forKey: .removedControlID)
    removedControlLabel = try c.decode(String.self, forKey: .removedControlLabel)
    externalWorkflowKind = try c.decode(P031OperatorWritePathExternalWorkflowKind.self, forKey: .externalWorkflowKind)
    externalWorkflowNameOrTool = try c.decodeIfPresent(String.self, forKey: .externalWorkflowNameOrTool)
    requiredIdentifiers = try c.decode([String].self, forKey: .requiredIdentifiers)
    minimumParameterShape = try c.decodeIfPresent(String.self, forKey: .minimumParameterShape)
    unavailableReason = try c.decodeIfPresent(String.self, forKey: .unavailableReason)
    expectedSuccessOutput = try c.decodeIfPresent(String.self, forKey: .expectedSuccessOutput)
    followUpID = try c.decodeIfPresent(String.self, forKey: .followUpID)
    operatorNotes = try c.decodeIfPresent(String.self, forKey: .operatorNotes)
    validationStatus = try c.decode(P031OperatorWritePathValidationStatus.self, forKey: .validationStatus)
  }

  nonisolated static func normalizedIdentifier(_ value: String) -> String {
    value.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
      .replacingOccurrences(of: "-", with: "_")
      .replacingOccurrences(of: " ", with: "_")
      .replacingOccurrences(of: ".", with: "_")
  }

  nonisolated var isGateCompatible: Bool {
    guard missingContractKeys.isEmpty,
          P031ThinPresentationFormatting.trimmed(removedControlID) != nil,
          P031ThinPresentationFormatting.trimmed(removedControlLabel) != nil,
          externalWorkflowKind.isKnown, validationStatus.isKnown,
          !normalizedRequiredIdentifiers.isEmpty,
          requiredIdentifiers.allSatisfy({ P031ThinPresentationFormatting.trimmed($0) != nil }),
          P031ThinPresentationFormatting.trimmed(minimumParameterShape) != nil
            || P031ThinPresentationFormatting.trimmed(unavailableReason) != nil,
          P031ThinPresentationFormatting.trimmed(expectedSuccessOutput) != nil
            || P031ThinPresentationFormatting.trimmed(followUpID) != nil
    else { return false }

    switch externalWorkflowKind {
    case .temporarilyUnavailable:
      return P031ThinPresentationFormatting.trimmed(unavailableReason) != nil
        && P031ThinPresentationFormatting.trimmed(followUpID) != nil
    case .cli, .mcpTerminal, .automation, .nonP031UI:
      return P031ThinPresentationFormatting.trimmed(externalWorkflowNameOrTool) != nil
        && P031ThinPresentationFormatting.trimmed(expectedSuccessOutput) != nil
    case .unknown: return false
    }
  }

  nonisolated var missingContractKeys: [String] { Self.requiredContractKeys.subtracting(presentContractKeys).sorted() }

  nonisolated func supportsExternalWorkflow(requiringIdentifiers requiredIdentifiers: Set<String>) -> Bool {
    guard validationStatus.isValidated,
          P031ThinPresentationFormatting.trimmed(externalWorkflowNameOrTool) != nil,
          P031ThinPresentationFormatting.trimmed(expectedSuccessOutput) != nil,
          !normalizedRequiredIdentifiers.isEmpty,
          requiredIdentifiers.isSubset(of: Set(normalizedRequiredIdentifiers))
    else { return false }
    switch externalWorkflowKind {
    case .cli, .mcpTerminal, .automation, .nonP031UI: return true
    case .temporarilyUnavailable, .unknown: return false
    }
  }

  nonisolated var trimmedExternalWorkflowNameOrTool: String? { P031ThinPresentationFormatting.trimmed(externalWorkflowNameOrTool) }
  nonisolated var trimmedFollowUpID: String? { P031ThinPresentationFormatting.trimmed(followUpID) }
  nonisolated var normalizedRequiredIdentifiers: [String] { requiredIdentifiers.map(Self.normalizedIdentifier) }
}

enum P031OperatorWritePathGuidePresenter {
  nonisolated static func unavailablePresentation() -> P031OperatorWritePathGuideSummaryPresentation {
    P031OperatorWritePathGuideSummaryPresentation(
      rows: [], availableExternalWorkflowCount: 0, unavailableCount: 0, pendingOrInvalidCount: 0,
      emptyStateTitle: "External write-path guide unavailable"
    )
  }

  nonisolated static func presentation(for guide: P031OperatorWritePathGuide) -> P031OperatorWritePathGuideSummaryPresentation {
    guard guide.isCurrentSchema else { return unavailablePresentation() }
    let rows = guide.rows.map(rowPresentation)
    let available = rows.filter { $0.statusLabel == "External workflow documented" }.count
    let unavailable = rows.filter { $0.statusLabel == "Temporarily unavailable" }.count
    return P031OperatorWritePathGuideSummaryPresentation(
      rows: rows, availableExternalWorkflowCount: available, unavailableCount: unavailable,
      pendingOrInvalidCount: rows.count - available - unavailable,
      emptyStateTitle: rows.isEmpty ? "No removed controls documented" : nil
    )
  }

  nonisolated private static func rowPresentation(for row: P031OperatorWritePathGuideRow) -> P031OperatorWritePathGuideRowPresentation {
    let statusLabel = statusLabel(for: row)
    let displayTitle = P031ThinPresentationFormatting.trimmed(row.removedControlLabel) ?? row.removedControlID
    let workflowLabel = row.externalWorkflowKind.presentationLabel
    let toolLabel = row.trimmedExternalWorkflowNameOrTool
    return P031OperatorWritePathGuideRowPresentation(
      removedControlID: row.removedControlID, title: displayTitle, statusLabel: statusLabel,
      workflowLabel: workflowLabel, toolLabel: toolLabel,
      requiredIdentifierLabels: row.requiredIdentifiers.compactMap(P031ThinPresentationFormatting.trimmed),
      followUpID: row.trimmedFollowUpID, canExecuteFromUI: false,
      accessibilityLabel: [displayTitle, statusLabel, workflowLabel, toolLabel].compactMap { $0 }.joined(separator: ", ")
    )
  }

  nonisolated private static func statusLabel(for row: P031OperatorWritePathGuideRow) -> String {
    if case .temporarilyUnavailable = row.externalWorkflowKind { return "Temporarily unavailable" }
    if row.supportsExternalWorkflow(requiringIdentifiers: Set(row.normalizedRequiredIdentifiers)) {
      return "External workflow documented"
    }
    return row.validationStatus.incompleteGuideStatusLabel
  }
}

enum P031OperatorWritePathExternalWorkflowKind: Equatable, Sendable, Decodable {
  case cli, mcpTerminal, automation, nonP031UI, temporarilyUnavailable, unknown(String)

  nonisolated var presentationLabel: String {
    switch self {
    case .cli: return "CLI"
    case .mcpTerminal: return "MCP terminal"
    case .automation: return "Automation"
    case .nonP031UI: return "Non-P031 UI"
    case .temporarilyUnavailable: return "Temporarily unavailable"
    case .unknown(let raw): return P031ThinPresentationFormatting.trimmed(raw) ?? "Unknown workflow"
    }
  }

  nonisolated var isKnown: Bool {
    if case .unknown = self { return false }
    return true
  }

  init(from decoder: Decoder) throws {
    let raw = try decoder.singleValueContainer().decode(String.self)
    switch P031OperatorWritePathGuideRow.normalizedIdentifier(raw) {
    case "cli": self = .cli
    case "mcp_terminal": self = .mcpTerminal
    case "automation": self = .automation
    case "non_p031_ui": self = .nonP031UI
    case "temporarily_unavailable": self = .temporarilyUnavailable
    default: self = .unknown(raw)
    }
  }
}

enum P031OperatorWritePathValidationStatus: Equatable, Sendable, Decodable {
  case validated, pending, failed, unknown(String)

  nonisolated var isValidated: Bool { if case .validated = self { return true }; return false }
  nonisolated var isKnown: Bool { if case .unknown = self { return false }; return true }

  nonisolated var incompleteGuideStatusLabel: String {
    switch self {
    case .validated: return "Guide row incomplete"
    case .pending: return "Pending validation"
    case .failed: return "Validation failed"
    case .unknown: return "Unknown validation"
    }
  }

  init(from decoder: Decoder) throws {
    let raw = try decoder.singleValueContainer().decode(String.self)
    switch P031OperatorWritePathGuideRow.normalizedIdentifier(raw) {
    case "validated": self = .validated
    case "pending", "not_validated", "unvalidated": self = .pending
    case "failed", "invalid": self = .failed
    default: self = .unknown(raw)
    }
  }
}

enum DisabledReasonPresenter {
  nonisolated static func title(for reason: P031DisabledReasonCode?) -> String {
    switch reason {
    case nil: return "Ready for approval"
    case .writePathNotAvailable: return "Write path unavailable"
    case .managedOutsideUI: return "Managed outside UI"
    case .ambiguousApprovalIdentity: return "Ambiguous approval identity"
    case .staleRead: return "Stale read"
    case .projectionLag: return "Projection lag"
    case .unauthorized: return "Unauthorized"
    case .unsupportedAction: return "Unsupported action"
    case .redacted: return "Redacted"
    case .conflict: return "Conflict"
    case .duplicate: return "Duplicate"
    case .alreadyResolved: return "Already resolved"
    case .approvalNotActionable: return "Approval Not Actionable"
    case .observerScope: return "Read-Only Access"
    case .nonApprovalMutation: return "GraphQL Action Blocked"
    case .capabilityOutOfScope: return "Action Not Available"
    }
  }
}

enum ApprovalDiagnosticPresenter {
  nonisolated static func presentation(
    for approval: P031ApprovalReadModel,
    externalWritePathGuideState: P031ExternalWritePathGuideState = .unavailable
  ) -> P031ApprovalDiagnosticPresentation {
    let actionLabel = (approval.writePathState == .externalTransportRequired && externalWritePathGuideState.cliWorkflowDocumented)
      ? "Execute via CLI" : nil
    let followUpID = (approval.writePathState == .available || externalWritePathGuideState.guideAvailable)
      ? nil : "P031-FOLLOWUP-APPROVAL-WRITE-PATH"
    let copyItems = [
      P031DiagnosticCopyItem(label: "approval_id", value: approval.id),
      P031DiagnosticCopyItem(label: "run_id", value: approval.runID),
      P031DiagnosticCopyItem(label: "stage_id", value: approval.stageID),
      approval.diagnosticID.map { P031DiagnosticCopyItem(label: "diagnostic_id", value: $0) },
    ].compactMap { $0 }

    return P031ApprovalDiagnosticPresentation(
      title: approval.writePathState == .available ? "Approval ready"
        : (externalWritePathGuideState.guideAvailable ? "Approval managed outside UI" : "Approval write path unavailable"),
      body: approval.disabledReason ?? DisabledReasonPresenter.title(for: approval.disabledReasonCode),
      actionLabel: actionLabel, followUpID: followUpID, copyItems: copyItems
    )
  }
}

struct P031PayloadAvailabilityPresentation: Equatable, Sendable {
  let title: String
  let detail: String
  let symbolName: String
  let canOpenPayload: Bool
  let copyItems: [P031DiagnosticCopyItem]
}

struct P031ReportMetadataRowPresentation: Equatable, Sendable {
  let title: String
  let availabilityLabel: String
  let availabilitySymbolName: String
  let payloadIndicatorSlotWidth: Double
  let canOpenPayload: Bool
  let accessibilityLabel: String
  let copyItems: [P031DiagnosticCopyItem]
}

enum PayloadUnavailableReasonPresenter {
  nonisolated static func presentation(for report: P031ReportMetadataReadModel) -> P031PayloadAvailabilityPresentation {
    let (title, detail, symbolName, canOpen): (String, String, String, Bool)
    switch report.payloadAvailabilityState {
    case .available: (title, detail, symbolName, canOpen) = ("Payload", "Report payload available", "doc.text.fill", true)
    case .metadataOnly: (title, detail, symbolName, canOpen) = ("Metadata", detailForReason(report.payloadUnavailableReasonCode), "doc.text", false)
    case .payloadDeferred: (title, detail, symbolName, canOpen) = ("Deferred", detailForReason(report.payloadUnavailableReasonCode), "clock.badge.exclamationmark", false)
    case .generating: (title, detail, symbolName, canOpen) = ("Generating", "Report payload is still generating", "arrow.triangle.2.circlepath", false)
    case .unavailable: (title, detail, symbolName, canOpen) = ("Unavailable", detailForReason(report.payloadUnavailableReasonCode), "exclamationmark.triangle", false)
    }
    let copyItems = report.diagnosticID.map { [P031DiagnosticCopyItem(label: "diagnostic_id", value: $0)] } ?? []
    return P031PayloadAvailabilityPresentation(title: title, detail: detail, symbolName: symbolName, canOpenPayload: canOpen, copyItems: copyItems)
  }

  nonisolated private static func detailForReason(_ reason: P031PayloadUnavailableReasonCode?) -> String {
    switch reason {
    case .payloadDeferredByP031: return "Payload rendering is deferred by P031"
    case .generating: return "Report payload is still generating"
    case .notIndexed: return "Report payload is not indexed"
    case .notAuthorized: return "Report payload is not authorized"
    case .notAvailable: return "Report payload is not available"
    case .unknown, nil: return "Report payload availability is unknown"
    }
  }
}

enum ReportMetadataRowPresenter {
  nonisolated static let payloadIndicatorSlotWidth: Double = 96

  nonisolated static func presentation(for report: P031ReportMetadataReadModel) -> P031ReportMetadataRowPresentation {
    let availability = PayloadUnavailableReasonPresenter.presentation(for: report)
    let displayTitle = P031ThinPresentationFormatting.trimmed(report.name) ?? "Untitled report"
    return P031ReportMetadataRowPresentation(
      title: displayTitle, availabilityLabel: availability.title, availabilitySymbolName: availability.symbolName,
      payloadIndicatorSlotWidth: payloadIndicatorSlotWidth, canOpenPayload: availability.canOpenPayload,
      accessibilityLabel: "\(displayTitle), \(availability.title). \(availability.detail)",
      copyItems: availability.copyItems
    )
  }
}

enum DiagnosticDetailsPresenter {
  static func operatorDebugDetail(_ detail: String?, operatorAuthorized: Bool) -> String? {
    operatorAuthorized ? detail : nil
  }
}

struct P031FirstRunOrientationPresentation: Equatable, Sendable {
  let title: String
  let body: String
  let externalWritePathLabel: String
  let canDismiss: Bool
}

enum P031FirstRunOrientationPresenter {
  nonisolated static func presentation(writePathGuideState: P031ExternalWritePathGuideState) -> P031FirstRunOrientationPresentation {
    P031FirstRunOrientationPresentation(
      title: "GraphQL-only read mode",
      body: "Workflow screens show server projections only. Writes are handled outside this UI until an approved write transport is available.",
      externalWritePathLabel: writePathGuideState.guideAvailable ? "Open external write-path guide" : "External write-path guide unavailable",
      canDismiss: true
    )
  }
}

struct P031RunsHomeRowPresentation: Equatable, Sendable {
  let runID: String
  let title: String
  let workflowLabel: String?
  let statusLabel: String
  let progressLabel: String?
  let pendingApprovalsLabel: String?
  let closeoutReadinessSignalLabel: String?
  let implementationCompletionSignalLabel: String?
  let sideEffectSignalLabel: String?
  let freshnessState: P031FreshnessState
  let accessibilityLabel: String
  let rawStatus: String
  let failedStages: Int
  let pendingApprovals: Int
  let lane: P036RunLane

  nonisolated init(
    runID: String, title: String, workflowLabel: String?, statusLabel: String,
    progressLabel: String?, pendingApprovalsLabel: String?,
    closeoutReadinessSignalLabel: String? = nil, implementationCompletionSignalLabel: String? = nil,
    sideEffectSignalLabel: String? = nil, freshnessState: P031FreshnessState,
    accessibilityLabel: String, rawStatus: String, failedStages: Int, pendingApprovals: Int
  ) {
    self.runID = runID; self.title = title; self.workflowLabel = workflowLabel
    self.statusLabel = statusLabel; self.progressLabel = progressLabel
    self.pendingApprovalsLabel = pendingApprovalsLabel
    self.closeoutReadinessSignalLabel = closeoutReadinessSignalLabel
    self.implementationCompletionSignalLabel = implementationCompletionSignalLabel
    self.sideEffectSignalLabel = sideEffectSignalLabel
    self.freshnessState = freshnessState; self.accessibilityLabel = accessibilityLabel
    self.rawStatus = rawStatus; self.failedStages = failedStages; self.pendingApprovals = pendingApprovals
    self.lane = P036RunLane.classify(rawStatus: rawStatus, pendingApprovals: pendingApprovals)
  }
}

enum P036RunLane: String, Codable, Sendable, CaseIterable {
  case waiting, blocked, running, completed, deferred

  nonisolated static func classify(rawStatus: String, pendingApprovals: Int) -> P036RunLane {
    if pendingApprovals > 0 { return .waiting }
    guard let status = RunStatus.from(serverValue: rawStatus) else { return .deferred }
    switch status {
    case .failed, .blocked: return .blocked
    case .running, .cancelling, .pending, .ready, .waitingApproval: return .running
    case .completed, .cancelled: return .completed
    }
  }
}

struct P031RunsHomePresentation: Equatable, Sendable {
  let orientation: P031FirstRunOrientationPresentation?
  let rows: [P031RunsHomeRowPresentation]
  let freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String
  let emptyStateTitle: String?
  let errorDescription: String?
}

struct P031RunStatusSubscriptionPresentation: Equatable, Sendable {
  let runID: String
  let statusLabel: String
  let badgeLabels: [String]
  let freshness: P031FreshnessSnapshot
  let accessibilityLabel: String
}

struct P031RuntimeTimelineEventPresentation: Identifiable, Equatable, Sendable {
  let id: String
  let runID: String
  let stageID: String?
  let agentID: String
  let provider: String
  let eventKind: String
  let title: String
  let detail: String
  let surfaceLabel: String
  let sessionGenerationID: String?
  let timestamp: Date
  private(set) var rawDetail: String?
  private(set) var rawDetailBytes: Int?
  private(set) var rawDetailTruncated: Bool = false
  private(set) var rawDetailHandle: String?
  private(set) var rawDetailDigest: String?
  private(set) var fullRawAvailable: Bool = true
  private(set) var detailDigest: String?
  private(set) var detailCharCount: Int?
  private(set) var chunkCount: Int?
  private(set) var isStreaming: Bool = false
  private(set) var isTerminal: Bool = false
  private(set) var stateLabel: String?
  private(set) var terminalOutcome: String?
  private(set) var attemptIndex: Int?
  private(set) var agentExecutionID: String?
  private(set) var stageExecutionID: String?
  private(set) var receivedAt: Date = Date()
  private(set) var gapDetected: Bool = false
  private(set) var requiresFullRefetch: Bool = false

  func withAttemptIndex(_ attempt: Int?) -> P031RuntimeTimelineEventPresentation {
    var copy = self
    copy.attemptIndex = attempt
    return copy
  }

  func withExecutionLineage(
    stageExecutionID: String?,
    agentExecutionID: String?
  ) -> P031RuntimeTimelineEventPresentation {
    var copy = self
    copy.agentExecutionID = agentExecutionID ?? self.agentExecutionID
    copy.stageExecutionID = stageExecutionID ?? self.stageExecutionID
    return copy
  }
}

struct P031ApprovalInboxRowPresentation: Equatable, Sendable {
  let approvalID: String
  let title: String
  let body: String
  let canApprove: Bool
  let canReject: Bool
  let actionLabel: String?
  let followUpID: String?
  let copyItems: [P031DiagnosticCopyItem]
  let freshnessState: P031FreshnessState
  let accessibilityLabel: String
  // P036: Expose P085 affordance for workbench integration
  let affordance: P085ApprovalAffordanceState

  // M3: gated accessor — views must use this instead of reading `.affordance` directly
  var deferredState: P036DeferredState? { P036DeferredState(from: affordance) }
}

struct P031ApprovalInboxPresentation: Equatable, Sendable {
  let rows: [P031ApprovalInboxRowPresentation]
  let freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String
  let emptyStateTitle: String?
  let errorDescription: String?
}

struct P031StageSummaryPresentation: Equatable, Sendable {
  let stageExecutionID: String
  let title: String
  let statusLabel: String
  let iterationLabel: String?
  let startedLabel: String?
  let completedLabel: String?
  let durationLabel: String?
  let badgeLabels: [String]
  let freshnessState: P031FreshnessState
  let accessibilityLabel: String
}

struct P031ArtifactSummaryPresentation: Equatable, Sendable {
  let artifactID: String
  let title: String
  let detailLabel: String
  let payloadAvailabilityLabel: String
  let payloadAvailabilitySymbolName: String
  let canOpenPayload: Bool
  let diagnosticCopyItems: [P031DiagnosticCopyItem]
  let freshnessState: P031FreshnessState
  let accessibilityLabel: String
  // P036: Expose P085 affordance for workbench integration
  let affordance: P085ArtifactAffordanceState
}

struct P031IdeaContextPresentation: Equatable, Sendable {
  let id: String
  let title: String
  let statusLabel: String?
  let projectKey: String?
  let body: String?
  let createdAt: String?
  let archivedAt: String?
  let accessibilityLabel: String
}

enum P031StageConnectorState: Equatable, Sendable {
  case completed
  case blocked
  case running
  case pending
  case unavailable
}

struct P031StageTransitionPresentation: Equatable, Sendable {
  let stageExecutionID: String
  let stageTitle: String
  let statusText: String
  let attemptText: String?
  let startedLabel: String?
  let completedLabel: String?
  let durationLabel: String?
  let connectorState: P031StageConnectorState
  let evidenceLabels: [String]
  let accessibilityLabel: String
}

enum P031ArtifactRenderMode: Equatable, Sendable {
  case markdown
  case json
  case diff
  case plainText
  case metadataOnly
  case unavailable
}

struct P031ArtifactViewerPresentation: Equatable, Sendable {
  let artifactID: String
  let stageID: String
  let stageExecutionID: String?
  let stageLabel: String?
  let iteration: Int?
  let attemptNumber: Int?
  let agentID: String?
  private(set) var sourceAgentExecutionID: String?
  let contractID: String
  let format: String
  let title: String
  let subtitle: String
  let renderMode: P031ArtifactRenderMode
  let payloadState: P031PayloadAvailabilityState
  let preparedPreview: ArtifactPreparedPreview?
  let unavailableReason: String?
  let freshnessState: P031FreshnessState
  let accessibilityLabel: String

}

struct P031CatalogContextPresentation: Equatable, Sendable {
  let workflowID: String?
  let workflowTitle: String
  let workflowSnapshotHash: String?
  let catalogSnapshotHash: String?
  let statusText: String
  let accessibilityLabel: String
}

enum P077CloseoutReadinessVisualState: Equatable, Sendable {
  case positive, warning, blocking, neutral
}

struct P077CloseoutReadinessPresentation: Equatable, Sendable {
  let statusLabel: String
  let compactSignalLabel: String
  let detailText: String
  let primaryUnblockText: String
  let secondaryBlockerRows: [String]
  let modeLabel: String
  let modeExplainerText: String
  let diagnosticRows: [String]
  let recoveryLifecycleText: String
  let recoveryLifecycleAcknowledgementText: String
  let recoveryLifecycleCorrelationText: String
  let recoveryLifecycleFreshnessBudgetText: String
  let recoveryLifecycleActionRows: [String]
  let recoveryLifecycleCopyTemplate: String
  let recoveryLifecycleAccessibilityLabel: String
  let backlinkRouteLabel: String
  let backlinkRouteAccessibilityLabel: String
  let focusReturnLabel: String
  let copyFailureFallbackText: String
  let voiceOverAnnouncementPolicy: String
  let keyboardTraversalOrder: [String]
  let generationDisplayID: String
  let generationCopyValue: String?
  let generationCopyAccessibilityLabel: String
  let diagnosticsAccessibilityLabel: String
  let compactActivationAccessibilityLabel: String
  let cardAccessibilityLabel: String
  let modeExplainerAccessibilityLabel: String
  let visualState: P077CloseoutReadinessVisualState
}

struct P031ActiveAgentTimelinePresentation: Equatable, Sendable {
  let id: String
  let title: String
  let detail: String
  let timestamp: Date
  let stageID: String?
  private(set) var providerID: String?
  private(set) var modelID: String?
  private(set) var plannedAssignment: CodexPlannedAssignmentPresentation = .unavailable
  private(set) var stageLabel: String?
  private(set) var taskLabel: String?
  private(set) var status: String = "running"
  private(set) var eventCount: Int?
  private(set) var selectionOrder: Int?
  private(set) var selectionUnavailableReason: String?
  let agentID: String
  let sessionID: String?
  private(set) var agentExecutionID: String?
  private(set) var stageExecutionID: String?
  private(set) var attemptIndex: Int?
  var clientObservedAt: Date = Date()

  func withClientObservedAt(_ date: Date) -> P031ActiveAgentTimelinePresentation {
    var copy = self
    copy.clientObservedAt = date
    return copy
  }
}

struct P031StageTopologyOccurrencePresentation: Equatable, Sendable {
  let agentID: String
  let agentTitle: String
  let taskName: String
  let statusText: String
  let providerLabel: String
  let plannedAssignment: CodexPlannedAssignmentPresentation
  let executionCountLabel: String?
}

struct P031StageTopologyTransitionPresentation: Equatable, Sendable {
  let toStageID: String
  let toLabel: String
  let detail: String?
}

struct P031StageTopologyPresentation: Equatable, Sendable {
  let stageID: String
  let ordinal: Int
  let title: String
  let ownerAgentID: String
  let ownerAgentTitle: String
  let status: String
  let statusText: String
  let isCurrent: Bool
  private(set) var iterationText: String?
  private(set) var attemptText: String?
  private(set) var attemptNumber: Int?
  private(set) var startedLabel: String?
  private(set) var completedLabel: String?
  private(set) var durationLabel: String?
  private(set) var approvalRequired: Bool = false
  private(set) var artifactCount: Int = 0
  private(set) var communicationCount: Int = 0
  private(set) var occurrences: [P031StageTopologyOccurrencePresentation] = []
  private(set) var transitions: [P031StageTopologyTransitionPresentation] = []

}

struct P031RunDetailPresentation: Equatable, Sendable {
  let title: String
  private(set) var runID: String?
  let workflowLabel: String?
  let statusLabel: String
  let progressLabel: String?
  let pendingApprovalsLabel: String?
  private(set) var rolloutDecisionSummary: RolloutDecisionSummary?
  let ideaContext: P031IdeaContextPresentation?
  let stageTransitions: [P031StageTransitionPresentation]
  private(set) var stageTopology: [P031StageTopologyPresentation] = []
  let approvalRows: [P031ApprovalInboxRowPresentation]
  let artifactRows: [P031ArtifactSummaryPresentation]
  let artifactViewerRows: [P031ArtifactViewerPresentation]
  let reportRows: [P031ReportMetadataRowPresentation]
  private(set) var activeAgentTimelineEntries: [P031ActiveAgentTimelinePresentation] = []
  let catalogContext: P031CatalogContextPresentation?
  private(set) var closeoutReadiness: P077CloseoutReadinessPresentation?
  private(set) var implementationCompletion: P088ImplementationCompletionPresentation?
  private(set) var sideEffectReadback: P078SideEffectReadbackPresentation?
  private(set) var continuationReadback: P086ContinuationReadbackPresentation?
  private(set) var outputContractRepair: OutputContractRepairPresentation?
  private(set) var escalationChains: [EscalationChainStateDTO] = []
  private(set) var escalationTraceJSONRedacted: String?
  private(set) var stageExecutions: [P031StageAgentExecutionReadModel] = []
  let freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String
  let emptyStateTitle: String?
  let errorDescription: String?
  // P036: Expose typed fields for workbench classification
  let rawStatus: String
  let failedStages: Int

  func withActiveAgentTimelineEntries(_ entries: [P031ActiveAgentTimelinePresentation]) -> P031RunDetailPresentation {
    var copy = self
    copy.activeAgentTimelineEntries = entries
    return copy
  }
}

struct P086ContinuationReadbackPresentation: Equatable, Sendable {
  let title: String
  let summary: String
  let latestStatus: String
  let latestMode: String
  let latestTrigger: String
  let latestContinuationID: String?
  let latestAgentExecutionID: String?
  let latestStageExecutionID: String?
  let artifactSummary: String
  let metricSummary: String
  let accessibilityLabel: String
}

enum P086ContinuationReadbackPresenter {
  nonisolated static func presentationIfPresent(
    records: [P086ContinuationRecordReadModel],
    metrics: P086ContinuationMetricsSummaryReadModel?
  ) -> P086ContinuationReadbackPresentation? {
    guard !records.isEmpty || metrics.map({ $0.admissionTotal > 0 }) == true else {
      return nil
    }

    let latest = records.sorted { lhs, rhs in
      lhs.updatedAt.localizedStandardCompare(rhs.updatedAt) == .orderedDescending
    }.first
    let artifactCount = latest.map { record in
      [
        record.canonicalRequestArtifactID,
        record.attachReceiptArtifactID,
        record.evidenceBundleArtifactID,
        record.worktreeReadbackArtifactID,
        record.continuationReportArtifactID,
        record.responseArtifactID,
        record.resultOrNoProgressArtifactID,
      ].compactMap { $0 }.count
    } ?? 0

    let total = metrics?.admissionTotal ?? records.count
    let succeeded = metrics?.successTotal ?? records.filter { $0.statusRaw == "succeeded" }.count
    let noProgress = metrics?.noProgressTotal ?? records.filter { $0.statusRaw == "no_progress" }.count
    let failed = metrics?.failedTotal ?? records.filter { $0.statusRaw == "failed" }.count
    let cancelled = metrics?.cancelledTotal ?? records.filter { $0.statusRaw == "cancelled" }.count
    let freshAvoided = metrics?.freshSessionAvoidedTotal ?? 0
    let orphanReaped = metrics?.orphanReapVerifiedTotal ?? 0
    let leadAuto = metrics?.leadAutoTotal ?? records.filter { $0.triggerKindRaw == "lead_auto" }.count
    let usefulProgressPercent = metrics.map { Int(($0.usefulProgressRate * 100).rounded()) }
    let followupValidationPercent = metrics.map {
      Int(($0.followupValidationSuccessRate * 100).rounded())
    }
    let averageTimeSavedSeconds = metrics?.averageTimeSavedSeconds ?? 0
    let providerBudgetTokens =
      (metrics?.providerSessionBudgetInputTokensTotal ?? 0)
      + (metrics?.providerSessionBudgetOutputTokensTotal ?? 0)
    let resurrectionFailures = metrics?.providerSessionResurrectionAttachFailureTotal ?? 0

    let status = latest?.statusDisplay ?? "No continuation history"
    let mode = latest?.modeDisplay ?? "Unavailable"
    let trigger = latest?.triggerKindDisplay ?? "Unavailable"
    let summary = [
      "\(total) admission\(total == 1 ? "" : "s")",
      "\(succeeded) succeeded",
      noProgress > 0 ? "\(noProgress) no progress" : nil,
      failed > 0 ? "\(failed) failed" : nil,
      cancelled > 0 ? "\(cancelled) cancelled" : nil,
    ].compactMap { $0 }.joined(separator: " · ")
    let metricSummary = [
      freshAvoided > 0 ? "\(freshAvoided) fresh session avoided" : nil,
      leadAuto > 0 ? "\(leadAuto) lead-auto" : nil,
      usefulProgressPercent.map { "useful progress \($0)%" },
      followupValidationPercent.map { "follow-up validation \($0)%" },
      averageTimeSavedSeconds > 0
        ? "avg \(Int(averageTimeSavedSeconds.rounded()))s saved" : nil,
      providerBudgetTokens > 0 ? "\(providerBudgetTokens) provider tokens" : nil,
      resurrectionFailures > 0 ? "\(resurrectionFailures) resurrection failed" : nil,
      orphanReaped > 0 ? "\(orphanReaped) orphan reaped" : nil,
    ].compactMap { $0 }.joined(separator: " · ")
    let artifacts = artifactCount > 0 ? "\(artifactCount) evidence artifact\(artifactCount == 1 ? "" : "s")" : "No terminal evidence artifacts"
    return P086ContinuationReadbackPresentation(
      title: "Agent Continuation",
      summary: summary.isEmpty ? status : summary,
      latestStatus: status,
      latestMode: mode,
      latestTrigger: trigger,
      latestContinuationID: latest?.id,
      latestAgentExecutionID: latest?.agentExecutionID,
      latestStageExecutionID: latest?.stageExecutionID,
      artifactSummary: artifacts,
      metricSummary: metricSummary.isEmpty ? "No rollout metrics yet" : metricSummary,
      accessibilityLabel: "P086 continuation readback, latest status \(status), \(summary)"
    )
  }
}

enum P077CloseoutReadinessPresenter {
  nonisolated static func presentation(
    for summary: P077CloseoutReadinessSummaryReadModel
  ) -> P077CloseoutReadinessPresentation {
    let state = displayState(for: summary)
    let statusLabel = statusText(for: state, summary: summary)
    let primaryUnblockText = primaryUnblock(for: state, summary: summary)
    let modeLabel = "Mode: \(P031ThinPresentationFormatting.titleCase(summary.readinessMode))"
    let modeExplainerText =
      "Closeout readiness mode: \(P031ThinPresentationFormatting.titleCase(summary.readinessMode)). This view is read-only; closeout actions run through governed CLI, MCP, orchestrator, or approval paths."
    let generationCopyValue = summary.hasGenerationID ? summary.readinessGenerationID : nil
    let generationText = generationCopyValue == nil
      ? "No generation yet"
      : "Generation \(summary.generationDisplayID)"
    let detailText = detailText(for: state, summary: summary, generationText: generationText)
    let secondaryBlockerRows = secondaryBlockers(for: state, summary: summary)
    let diagnosticRows = diagnostics(for: state, summary: summary, generationText: generationText)
    let recoveryLifecycleText = recoveryLifecycle(for: state, summary: summary)
    let recoveryLifecycleAcknowledgementText = recoveryAcknowledgement(for: state, summary: summary)
    let recoveryLifecycleCorrelationText = recoveryCorrelation(for: summary)
    let recoveryLifecycleFreshnessBudgetText = recoveryFreshnessBudget(for: state, summary: summary)
    let recoveryLifecycleActionRows = recoveryActions(for: state, summary: summary)
    let recoveryLifecycleCopyTemplate = recoveryCopyTemplate(
      for: state,
      summary: summary,
      primaryUnblockText: primaryUnblockText
    )
    let recoveryLifecycleAccessibilityLabel = [
      "Recovery lifecycle, non-dismissible",
      recoveryLifecycleText,
      recoveryLifecycleAcknowledgementText,
      recoveryLifecycleCorrelationText,
      recoveryLifecycleFreshnessBudgetText,
      "Actions: \(recoveryLifecycleActionRows.joined(separator: ", "))",
    ].joined(separator: ". ")
    let backlinkRouteLabel = backlinkRoute(for: state, summary: summary)
    let backlinkRouteAccessibilityLabel =
      "Closeout readiness readback route: \(backlinkRouteLabel)"
    let focusReturnLabel = "Returns focus to Closeout Readiness after copy or diagnostics dismissal."
    let copyFailureFallbackText =
      "Copy failed. Generation \(summary.generationDisplayID) remains visible in diagnostics."
    let voiceOverAnnouncementPolicy =
      "No automatic repeating announcements; VoiceOver reads compact signal, card summary, and diagnostics on demand."
    let keyboardTraversalOrder = [
      "compact signal",
      "diagnostics",
      "copy generation id",
      "primary unblock",
      "recovery lifecycle",
      "copy recovery template",
      "readback route",
      "mode explainer",
    ]
    let compactSignalLabel = "Closeout: \(statusLabel)"
    let cardAccessibilityParts = [
      "Closeout readiness",
      statusLabel,
      primaryUnblockText,
      modeLabel,
      generationText,
      recoveryLifecycleText,
    ]

    return P077CloseoutReadinessPresentation(
      statusLabel: statusLabel,
      compactSignalLabel: compactSignalLabel,
      detailText: detailText,
      primaryUnblockText: primaryUnblockText,
      secondaryBlockerRows: secondaryBlockerRows,
      modeLabel: modeLabel,
      modeExplainerText: modeExplainerText,
      diagnosticRows: diagnosticRows,
      recoveryLifecycleText: recoveryLifecycleText,
      recoveryLifecycleAcknowledgementText: recoveryLifecycleAcknowledgementText,
      recoveryLifecycleCorrelationText: recoveryLifecycleCorrelationText,
      recoveryLifecycleFreshnessBudgetText: recoveryLifecycleFreshnessBudgetText,
      recoveryLifecycleActionRows: recoveryLifecycleActionRows,
      recoveryLifecycleCopyTemplate: recoveryLifecycleCopyTemplate,
      recoveryLifecycleAccessibilityLabel: recoveryLifecycleAccessibilityLabel,
      backlinkRouteLabel: backlinkRouteLabel,
      backlinkRouteAccessibilityLabel: backlinkRouteAccessibilityLabel,
      focusReturnLabel: focusReturnLabel,
      copyFailureFallbackText: copyFailureFallbackText,
      voiceOverAnnouncementPolicy: voiceOverAnnouncementPolicy,
      keyboardTraversalOrder: keyboardTraversalOrder,
      generationDisplayID: summary.generationDisplayID,
      generationCopyValue: generationCopyValue,
      generationCopyAccessibilityLabel: generationCopyValue == nil
        ? "No closeout readiness generation id to copy"
        : "Copy closeout readiness generation id \(summary.generationDisplayID)",
      diagnosticsAccessibilityLabel:
        "Show closeout readiness diagnostics for \(statusLabel)",
      compactActivationAccessibilityLabel:
        "Closeout readiness compact signal, \(statusLabel), \(primaryUnblockText)",
      cardAccessibilityLabel: cardAccessibilityParts.joined(separator: ", "),
      modeExplainerAccessibilityLabel: modeExplainerText,
      visualState: visualState(for: state, summary: summary)
    )
  }

  private enum DisplayState: Equatable {
    case applicable(P077CloseoutReadinessStatus), awaitingFirstGeneration, notApplicable
  }

  private nonisolated static func displayState(for summary: P077CloseoutReadinessSummaryReadModel) -> DisplayState {
    guard summary.isApplicable else { return .notApplicable }
    return summary.diagnosticReason == "awaiting_first_generation" ? .awaitingFirstGeneration : .applicable(summary.readinessStatus)
  }

  private nonisolated static func statusText(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> String {
    switch state {
    case .notApplicable: return "Not Applicable"
    case .awaitingFirstGeneration: return "Awaiting First Generation"
    case .applicable(.ready): return "Ready"
    case .applicable(.readyWithRisks): return "Ready with Risks"
    case .applicable(.handoffRequired): return "Handoff Required"
    case .applicable(.notReady): return "Not Ready"
    case .applicable(.blocked): return "Blocked"
    case .applicable(.invalid): return "Invalid"
    case .applicable(.unknown): return "Unknown"
    }
  }

  private nonisolated static func primaryUnblock(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> String {
    let explicit = [summary.primaryUnblock, summary.summary, summary.diagnosticReason]
      .compactMap(P031ThinPresentationFormatting.trimmed).first
    switch state {
    case .notApplicable: return "Closeout readiness not applicable for this run."
    case .awaitingFirstGeneration: return explicit ?? "Awaiting first readiness check."
    case .applicable(.ready): return explicit ?? "Ready for manual release."
    case .applicable(.readyWithRisks):
      return explicit ?? (summary.acceptedRiskCount > 0 ? "Accepted risks: \(summary.acceptedRiskCount)" : "Accepted risks require release-owner review.")
    case .applicable(.handoffRequired): return explicit ?? "Complete non-code handoff before release."
    case .applicable(.notReady): return explicit ?? "Resolve code blockers before closeout."
    case .applicable(.blocked): return explicit ?? "Resolve blocking closeout evidence."
    case .applicable(.invalid): return explicit ?? "Regenerate valid closeout readiness evidence."
    case .applicable(.unknown): return explicit ?? "Closeout readiness is unknown."
    }
  }

  private nonisolated static func detailText(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel, generationText: String) -> String {
    switch state {
    case .notApplicable: return "Closeout readiness not applicable for this run. \(generationText)."
    case .awaitingFirstGeneration: return "Awaiting first readiness check. \(generationText)."
    case .applicable:
      let blockerText = [
        summary.codeBlockerCount > 0 ? "\(summary.codeBlockerCount) code blockers" : nil,
        summary.handoffCount > 0 ? "\(summary.handoffCount) handoff items" : nil,
        summary.acceptedRiskCount > 0 ? "\(summary.acceptedRiskCount) accepted risks" : nil,
      ].compactMap { $0 }.joined(separator: ", ")
      return "\(summary.readinessDecision) via \(summary.gateStatus). \(blockerText.isEmpty ? "No counted blockers" : blockerText). \(generationText)."
    }
  }

  private nonisolated static func secondaryBlockers(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> [String] {
    var rows: [String] = []
    if summary.codeBlockerCount > 0 { rows.append("\(summary.codeBlockerCount) code blocker\(summary.codeBlockerCount == 1 ? "" : "s") remain") }
    if summary.handoffCount > 0 {
      let owner = P031ThinPresentationFormatting.trimmed(summary.handoffOwner).map { " for \($0)" } ?? ""
      rows.append("\(summary.handoffCount) handoff item\(summary.handoffCount == 1 ? "" : "s")\(owner)")
    }
    if summary.riskSettlementRequired { rows.append("Risk settlement is required before release") }
    if summary.acceptedRiskCount > 0 { rows.append("\(summary.acceptedRiskCount) accepted risk\(summary.acceptedRiskCount == 1 ? "" : "s") recorded") }
    if case .awaitingFirstGeneration = state { rows.append("No active readiness generation has been published yet") }
    if case .notApplicable = state { rows.append("This run is outside the P077 closeout-readiness scope") }
    return rows
  }

  private nonisolated static func diagnostics(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel, generationText: String) -> [String] {
    [
      "Decision: \(summary.readinessDecision)", "Gate: \(summary.gateStatus)",
      P031ThinPresentationFormatting.trimmed(summary.auditStatus).map { "Audit: \($0)" },
      P031ThinPresentationFormatting.trimmed(summary.diagnosticReason).map { "Diagnostic: \($0)" },
      P031ThinPresentationFormatting.trimmed(summary.fingerprintHash).map { "Fingerprint: \($0)" },
      "Mode: \(summary.readinessMode)", generationText,
    ].compactMap { $0 }
  }

  private nonisolated static func recoveryLifecycle(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> String {
    switch state {
    case .applicable(.ready), .applicable(.readyWithRisks): return "Recovery lifecycle: enter manual release through governed control surfaces."
    case .applicable(.notReady): return "Recovery lifecycle: return to code refine and rerun closeout readiness."
    case .applicable(.handoffRequired): return "Recovery lifecycle: complete handoff owner action, then rerun closeout readiness."
    case .applicable(.blocked), .applicable(.invalid), .applicable(.unknown), .awaitingFirstGeneration:
      return "Recovery lifecycle: inspect diagnostics, settle the gate, or rerun the readiness check."
    case .notApplicable: return "Recovery lifecycle: no P077 action is available for this run."
    }
  }

  private nonisolated static func recoveryAcknowledgement(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> String {
    switch state {
    case .notApplicable: return "Acknowledgement: not applicable for this run."
    case .applicable(.ready), .applicable(.readyWithRisks): return "Acknowledgement: current generation is settled for release review."
    case .awaitingFirstGeneration: return "Acknowledgement: no governed recovery acknowledgement has been recorded yet."
    case .applicable:
      let ts = P031ThinPresentationFormatting.trimmed(summary.synthesizedAt) ?? "unknown time"
      return "Acknowledgement: blocker observed at \(ts); wait for governed channel acknowledgement before release."
    }
  }

  private nonisolated static func recoveryCorrelation(for summary: P077CloseoutReadinessSummaryReadModel) -> String {
    let gate = P031ThinPresentationFormatting.trimmed(summary.gateGenerationID) ?? "missing gate generation"
    let fp = P031ThinPresentationFormatting.trimmed(summary.fingerprintHash) ?? "missing fingerprint"
    return "Correlation: run \(summary.runID), stage \(summary.stageID), readiness generation \(summary.generationDisplayID), gate \(gate), fingerprint \(fp)."
  }

  private nonisolated static func recoveryFreshnessBudget(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> String {
    switch state {
    case .applicable(.ready), .applicable(.readyWithRisks): return "Freshness budget: keep release evidence current before manual release."
    case .notApplicable: return "Freshness budget: no P077 freshness budget applies."
    case .awaitingFirstGeneration: return "Freshness budget: publish the first closeout readiness generation before release review."
    case .applicable:
      let ts = P031ThinPresentationFormatting.trimmed(summary.synthesizedAt) ?? "unknown generation time"
      return "Freshness budget: if no new generation replaces this blocker after \(ts), treat recovery as stalled and re-issue through governed control."
    }
  }

  private nonisolated static func recoveryActions(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> [String] {
    switch state {
    case .notApplicable: return ["Return to run detail"]
    case .applicable(.ready), .applicable(.readyWithRisks): return ["Re-copy generation id", "Open manual-release evidence route"]
    case .applicable(.handoffRequired):
      let owner = P031ThinPresentationFormatting.trimmed(summary.handoffOwner) ?? "handoff owner"
      return ["Re-copy generation id", "Re-issue closeout readiness after handoff settlement", "Escalate to \(owner)"]
    case .awaitingFirstGeneration: return ["Re-issue closeout readiness", "Escalate missing generation to release owner"]
    case .applicable: return ["Re-copy generation id", "Re-issue closeout readiness after recovery action", "Escalate to release owner"]
    }
  }

  private nonisolated static func recoveryCopyTemplate(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel, primaryUnblockText: String) -> String {
    let owner = P031ThinPresentationFormatting.trimmed(summary.handoffOwner) ?? "release owner"
    let commandLabel: String
    switch state {
    case .applicable(.notReady): commandLabel = "return to code refine and rerun closeout readiness"
    case .applicable(.handoffRequired): commandLabel = "complete handoff settlement and rerun closeout readiness"
    case .applicable(.ready), .applicable(.readyWithRisks): commandLabel = "enter manual release through governed control"
    case .applicable(.blocked), .applicable(.invalid), .applicable(.unknown), .awaitingFirstGeneration:
      commandLabel = "settle proposal gate or rerun readiness check"
    case .notApplicable: commandLabel = "no P077 action"
    }
    return [
      "P077 recovery escalation", "run=\(summary.runID)", "stage=\(summary.stageID)",
      "generation=\(summary.generationDisplayID)", "decision=\(summary.readinessDecision)",
      "status=\(summary.readinessStatus.rawValue)", "command=\(commandLabel)", "owner=\(owner)",
      "primary_unblock=\(primaryUnblockText)",
      "diagnostic=\(P031ThinPresentationFormatting.trimmed(summary.diagnosticReason) ?? "none")",
      "fingerprint=\(P031ThinPresentationFormatting.trimmed(summary.fingerprintHash) ?? "missing")",
    ].joined(separator: "; ")
  }

  private nonisolated static func backlinkRoute(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> String {
    switch state {
    case .applicable(.ready), .applicable(.readyWithRisks): return "Manual release evidence"
    case .applicable(.handoffRequired): return P031ThinPresentationFormatting.trimmed(summary.handoffOwner).map { "Handoff owner: \($0)" } ?? "Handoff owner"
    case .applicable(.notReady), .applicable(.blocked), .applicable(.invalid), .applicable(.unknown), .awaitingFirstGeneration:
      return "Closeout diagnostics"
    case .notApplicable: return "Run detail"
    }
  }

  private nonisolated static func visualState(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> P077CloseoutReadinessVisualState {
    switch state {
    case .notApplicable: return .neutral
    case .applicable(.ready): return .positive
    case .awaitingFirstGeneration, .applicable(.readyWithRisks), .applicable(.handoffRequired), .applicable(.unknown): return .warning
    case .applicable(.notReady), .applicable(.blocked), .applicable(.invalid): return .blocking
    }
  }
}

struct P031StageDetailPresentation: Equatable, Sendable {
  let stage: P031StageSummaryPresentation?
  let freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String
  let emptyStateTitle: String?
  let errorDescription: String?
}

struct P031ArtifactListPresentation: Equatable, Sendable {
  let rows: [P031ArtifactSummaryPresentation]
  let freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String
  let emptyStateTitle: String?
  let errorDescription: String?
}

struct P031ReportMetadataListPresentation: Equatable, Sendable {
  let rows: [P031ReportMetadataRowPresentation]
  let freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String
  let emptyStateTitle: String?
  let errorDescription: String?
}

struct P031DaemonLifecyclePresentation: Equatable, Sendable {
  let state: P031DaemonLifecycleState?
  let buildSHA: String?
  let pid: Int?
  let uptimeSeconds: Int?
  let title: String
  let detailLabel: String?
  let badgeLabels: [String]
  let copyItems: [P031DiagnosticCopyItem]
  let freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String
  let errorDescription: String?
}

enum P031RunsHomePresenter {
  nonisolated static func presentation(
    for runs: [P031RunRowReadModel],
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState,
    showFirstRunOrientation: Bool
  ) -> P031RunsHomePresentation {
    let rows = runs.map(rowPresentation)
    let freshness = P031ThinPresentationFormatting.freshnessSnapshot(
      currentFreshness: currentFreshness,
      checkedAt: checkedAt,
      states: runs.map(\.freshnessState)
    )
    return P031RunsHomePresentation(
      orientation: showFirstRunOrientation
        ? P031FirstRunOrientationPresenter.presentation(writePathGuideState: writePathGuideState)
        : nil,
      rows: rows,
      freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runsHome),
      emptyStateTitle: rows.isEmpty ? "No runs" : nil,
      errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(
    error: Error,
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState,
    showFirstRunOrientation: Bool
  ) -> P031RunsHomePresentation {
    P031RunsHomePresentation(
      orientation: showFirstRunOrientation
        ? P031FirstRunOrientationPresenter.presentation(writePathGuideState: writePathGuideState)
        : nil,
      rows: [],
      freshness: WorkflowFreshnessReducer.reduce(
        currentFreshness,
        event: .refreshFailed(checkedAt: checkedAt, reason: P031ReadErrorPresenter.description(for: error))
      ),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runsHome),
      emptyStateTitle: nil,
      errorDescription: P031ReadErrorPresenter.description(for: error)
    )
  }

  nonisolated static func rowPresentation(for run: P031RunRowReadModel)
    -> P031RunsHomeRowPresentation
  {
    let trimmedIdeaTitle = run.ideaTitle?.trimmingCharacters(in: .whitespacesAndNewlines)
    let workflowTitle = run.workflowTitle.trimmingCharacters(in: .whitespacesAndNewlines)
    let ideaTitle = trimmedIdeaTitle.flatMap { $0.isEmpty ? nil : $0 }
    let displayTitle =
      ideaTitle ?? (workflowTitle.isEmpty ? "Untitled workflow" : workflowTitle)
    let workflowLabel =
      ideaTitle != nil && !workflowTitle.isEmpty
      ? "Workflow: \(workflowTitle)"
      : nil
    let statusLabel = P031ThinPresentationFormatting.titleCase(run.status)
    let progressLabel: String?
    if let completedStages = run.completedStages, let totalStages = run.totalStages {
      progressLabel = "\(completedStages)/\(totalStages) stages"
    } else {
      progressLabel = nil
    }
    let pendingApprovals = run.pendingApprovals ?? 0
    let pendingApprovalsLabel =
      pendingApprovals > 0
      ? "\(pendingApprovals) approvals pending"
      : nil
    let closeoutReadiness = run.closeoutReadinessSummary.map {
      P077CloseoutReadinessPresenter.presentation(for: $0)
    }
    let implementationCompletion = P088ImplementationCompletionPresenter.presentationIfPresent(
      for: run.implementationCompletion
    )
    let sideEffectReadback = P078SideEffectReadbackPresenter.presentationIfPresent(
      for: run.sideEffectReadback
    )
    let accessibilityParts = [
      displayTitle,
      workflowLabel,
      statusLabel,
      progressLabel,
      pendingApprovalsLabel,
      closeoutReadiness?.compactSignalLabel,
      implementationCompletion?.compactSignalLabel,
      sideEffectReadback?.compactSignalLabel,
      P031ThinPresentationFormatting.freshnessAccessibilityLabel(run.freshnessState),
    ].compactMap { $0 }

    return P031RunsHomeRowPresentation(
      runID: run.id,
      title: displayTitle,
      workflowLabel: workflowLabel,
      statusLabel: statusLabel,
      progressLabel: progressLabel,
      pendingApprovalsLabel: pendingApprovalsLabel,
      closeoutReadinessSignalLabel: closeoutReadiness?.compactSignalLabel,
      implementationCompletionSignalLabel: implementationCompletion?.compactSignalLabel,
      sideEffectSignalLabel: sideEffectReadback?.compactSignalLabel,
      freshnessState: run.freshnessState,
      accessibilityLabel: accessibilityParts.joined(separator: ", "),
      rawStatus: run.status,
      failedStages: run.failedStages ?? 0,
      pendingApprovals: pendingApprovals
    )
  }
}

enum P031RunStatusSubscriptionPresenter {
  nonisolated static func presentation(
    for event: P031RunStatusChangedReadModel,
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date
  ) -> P031RunStatusSubscriptionPresentation {
    let statusLabel = P031ThinPresentationFormatting.titleCase(event.status)
    let badgeLabels = P031ThinPresentationFormatting.uniqueLabels(
      [
        event.projectionLag == true ? "Projection lag" : nil,
        P031ThinPresentationFormatting.freshnessAccessibilityLabel(event.freshnessState),
      ].compactMap { $0 })
    let freshness = WorkflowFreshnessReducer.reduce(
      currentFreshness,
      event: .serverStateReceived(event.freshnessState, checkedAt: checkedAt, reason: nil)
    )
    let accessibilityParts =
      [
        event.id,
        statusLabel,
      ] + badgeLabels

    return P031RunStatusSubscriptionPresentation(
      runID: event.id,
      statusLabel: statusLabel,
      badgeLabels: badgeLabels,
      freshness: freshness,
      accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }
}

enum P031RuntimeTimelineEventPresenter {
  nonisolated static func presentation(
    for event: P031RuntimeTimelineEventReadModel
  ) -> P031RuntimeTimelineEventPresentation? {
    guard let timestamp = P031ReadBoundaryDateParser.date(from: event.timestamp) else {
      return nil
    }
    let title = normalized(event.title) ?? title(for: event.eventKind)
    let detail = normalized(event.detail) ?? event.eventKind
    let rawDetail = normalized(event.rawDetail) ?? detail
    let surfaceLabel = normalized(event.surfaceLabel) ?? event.eventKind
    return P031RuntimeTimelineEventPresentation(
      id: normalized(event.id) ?? [
        event.runID,
        event.stageID,
        event.agentID,
        event.sessionGenerationID ?? "session",
        event.eventKind,
        event.timestamp,
      ].joined(separator: ":"),
      runID: event.runID,
      stageID: normalized(event.stageID),
      agentID: event.agentID,
      provider: event.provider,
      eventKind: event.eventKind,
      title: title,
      detail: detail,
      surfaceLabel: surfaceLabel,
      sessionGenerationID: normalized(event.sessionGenerationID),
      timestamp: timestamp,
      rawDetail: rawDetail,
      rawDetailBytes: event.rawDetailBytes,
      rawDetailTruncated: event.rawDetailTruncated ?? false,
      rawDetailHandle: normalized(event.rawDetailHandle),
      rawDetailDigest: normalized(event.rawDetailDigest),
      fullRawAvailable: event.fullRawAvailable ?? false,
      detailDigest: normalized(event.detailDigest),
      detailCharCount: event.detailCharCount ?? detail.count,
      chunkCount: event.chunkCount,
      isStreaming: event.isStreaming ?? Self.isStreaming(eventKind: event.eventKind, surfaceLabel: surfaceLabel),
      isTerminal: event.isTerminal ?? Self.isTerminal(eventKind: event.eventKind, surfaceLabel: surfaceLabel),
      stateLabel: normalized(event.stateLabel),
      terminalOutcome: event.terminalOutcome ?? (event.eventKind == "session_failed" ? "failed" : (event.eventKind == "session_cancelled" ? "cancelled" : (event.eventKind == "session_completed" ? "completed" : nil))),
      receivedAt: Date(),
      gapDetected: event.gapDetected ?? false,
      requiresFullRefetch: event.requiresFullRefetch ?? false
    )
  }

  nonisolated private static func isStreaming(eventKind: String, surfaceLabel: String) -> Bool {
    surfaceLabel == "text_chunk"
      || surfaceLabel == "agent_message_chunk"
      || eventKind == "meaningful_progress"
  }

  nonisolated private static func isTerminal(eventKind: String, surfaceLabel: String) -> Bool {
    surfaceLabel == "final_response"
      || surfaceLabel == "agent_summary"
      || eventKind == "session_completed"
      || eventKind == "session_failed"
  }

  nonisolated private static func title(for eventKind: String) -> String {
    switch eventKind {
    case "prompt_sent": return "Prompt sent"
    case "meaningful_progress": return "Runtime update"
    case "session_completed": return "Session completed"
    case "session_failed": return "Session failed"
    default:
      return eventKind
        .replacingOccurrences(of: "_", with: " ")
        .capitalized
    }
  }

  nonisolated private static func normalized(_ value: String?) -> String? {
    let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed?.isEmpty == false ? trimmed : nil
  }
}

enum P031ApprovalInboxPresenter {
  nonisolated static func presentation(
    for approvals: [P031ApprovalReadModel],
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState
  ) -> P031ApprovalInboxPresentation {
    let rows = approvals.map {
      rowPresentation(for: $0, writePathGuideState: writePathGuideState)
    }
    return P031ApprovalInboxPresentation(
      rows: rows,
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(
        currentFreshness: currentFreshness,
        checkedAt: checkedAt,
        states: approvals.map(\.freshnessState)
      ),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .approvalsQueue),
      emptyStateTitle: rows.isEmpty ? "No pending approvals" : nil,
      errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(
    error: Error,
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date
  ) -> P031ApprovalInboxPresentation {
    P031ApprovalInboxPresentation(
      rows: [],
      freshness: WorkflowFreshnessReducer.reduce(
        currentFreshness,
        event: .refreshFailed(checkedAt: checkedAt, reason: P031ReadErrorPresenter.description(for: error))
      ),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .approvalsQueue),
      emptyStateTitle: nil,
      errorDescription: P031ReadErrorPresenter.description(for: error)
    )
  }

  nonisolated static func rowPresentation(
    for approval: P031ApprovalReadModel,
    writePathGuideState: P031ExternalWritePathGuideState
  ) -> P031ApprovalInboxRowPresentation {
    let diagnostic = ApprovalDiagnosticPresenter.presentation(
      for: approval,
      externalWritePathGuideState: writePathGuideState
    )
    let accessibilityParts = [
      diagnostic.title,
      diagnostic.body,
      approval.runID,
      approval.stageID,
    ]
    // P085: derive actionability through the canonical affordance presenter, which checks
    // durable decision state, writePathState, and availableActions before granting actionable.
    let p085Affordance = P085AffordancePresenter.approvalAffordance(for: approval)
    let canApprove: Bool
    if case .actionable = p085Affordance.approveAvailability { canApprove = true } else { canApprove = false }
    let canReject: Bool
    if case .actionable = p085Affordance.rejectAvailability { canReject = true } else { canReject = false }

    return P031ApprovalInboxRowPresentation(
      approvalID: approval.id,
      title: diagnostic.title,
      body: diagnostic.body,
      canApprove: canApprove,
      canReject: canReject,
      actionLabel: diagnostic.actionLabel,
      followUpID: diagnostic.followUpID,
      copyItems: diagnostic.copyItems,
      freshnessState: approval.freshnessState,
      accessibilityLabel: accessibilityParts.joined(separator: ", "),
      affordance: p085Affordance
    )
  }
}

enum P031RunDetailPresenter {
  nonisolated static func presentation(
    for detail: P031RunDetailReadModel,
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState = .unavailable
  ) -> P031RunDetailPresentation {
    let run = detail.run
    let runRow = run.map(P031RunsHomePresenter.rowPresentation)
    let title = runRow?.title ?? "Run unavailable"
    let workflowLabel = runRow?.workflowLabel
    let statusLabel =
      run.map { P031ThinPresentationFormatting.titleCase($0.status) } ?? "Unavailable"
    let stageTransitions = detail.stages.map { P031StageTransitionPresenter.presentation(for: $0) }
    let stageTopology = detail.runStageTopology.map(P031StageTopologyPresenter.presentation)
    let approvalRows = detail.approvalsForRun.map {
      P031ApprovalInboxPresenter.rowPresentation(
        for: $0,
        writePathGuideState: writePathGuideState
      )
    }
    let artifactRows = detail.ordinaryArtifacts.map(P031ArtifactPresenter.presentation)
    let stageByExecutionID = Dictionary(uniqueKeysWithValues: detail.stages.map { ($0.id, $0) })
    let stageWindowsByStageID = stageExecutionWindowsByStageID(detail.stages)
    let artifactViewerRows = detail.ordinaryArtifacts.map { artifact in
      let sourceStage = artifact.sourceStageExecutionID.flatMap { stageByExecutionID[$0] }
      return P031ArtifactViewerPresenter.presentation(
        for: artifact,
        stage: sourceStage ?? stageExecution(for: artifact, windowsByStageID: stageWindowsByStageID)
      )
    }
    let reportRows = detail.reportMetadata.map(ReportMetadataRowPresenter.presentation)
    let activeAgentTimelineEntries = activeAgentTimelineEntries(
      from: detail.activeAgentExecutions,
      stageByExecutionID: stageByExecutionID,
      topology: detail.runStageTopology
    )
    let progressLabel: String?
    if let completedStages = run?.completedStages, let totalStages = run?.totalStages {
      progressLabel = "\(completedStages)/\(totalStages) stages"
    } else {
      progressLabel = nil
    }
    let pendingApprovals = run?.pendingApprovals ?? 0
    let pendingApprovalsLabel = pendingApprovals > 0 ? "\(pendingApprovals) approvals pending" : nil
    let closeoutReadiness = run?.closeoutReadinessSummary.map {
      P077CloseoutReadinessPresenter.presentation(for: $0)
    }
    let implementationCompletion = P088ImplementationCompletionPresenter.presentationIfPresent(
      for: run?.implementationCompletion
    )
    let sideEffectReadback = P078SideEffectReadbackPresenter.presentationIfPresent(
      for: run?.sideEffectReadback
    )
    let continuationReadback = P086ContinuationReadbackPresenter.presentationIfPresent(
      records: detail.continuations,
      metrics: detail.continuationMetricsSummary
    )
    let outputContractRepair = P031OutputContractRepairReadbackPresenter.presentationIfPresent(
      from: detail.stages
    )
    let escalationChains = detail.runEscalationReadback?.chains ?? []
    let escalationTraceJSONRedacted = detail.runEscalationReadback?.chains.compactMap {
      $0.escalationTraceJSONRedacted
    }.first
    let emptyStateTitle: String?
    switch run {
    case .some:
      emptyStateTitle = nil
    case .none:
      emptyStateTitle = "Run unavailable"
    }

    return P031RunDetailPresentation(
      title: title,
      runID: run?.id,
      workflowLabel: workflowLabel,
      statusLabel: statusLabel,
      progressLabel: progressLabel,
      pendingApprovalsLabel: pendingApprovalsLabel,
      rolloutDecisionSummary: run?.rolloutDecisionSummary,
      ideaContext: P031IdeaContextPresenter.presentation(for: detail.idea, fallbackRun: run),
      stageTransitions: stageTransitions,
      stageTopology: stageTopology,
      approvalRows: approvalRows,
      artifactRows: artifactRows,
      artifactViewerRows: artifactViewerRows,
      reportRows: reportRows,
      activeAgentTimelineEntries: activeAgentTimelineEntries,
      catalogContext: run.map(P031CatalogContextPresenter.presentation),
      closeoutReadiness: closeoutReadiness,
      implementationCompletion: implementationCompletion,
      sideEffectReadback: sideEffectReadback,
      continuationReadback: continuationReadback,
      outputContractRepair: outputContractRepair,
      escalationChains: escalationChains,
      escalationTraceJSONRedacted: escalationTraceJSONRedacted,
      stageExecutions: detail.stages.flatMap(\.executions),
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(
        currentFreshness: currentFreshness,
        checkedAt: checkedAt,
        states: detail.freshnessStates
      ),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runDetail),
      emptyStateTitle: emptyStateTitle,
      errorDescription: nil,
      rawStatus: run?.status ?? "unavailable",
      failedStages: run?.failedStages ?? 0
    )
  }

  nonisolated private enum P031OutputContractRepairReadbackPresenter {
    static func presentationIfPresent(
      from stages: [P031StageReadModel]
    ) -> OutputContractRepairPresentation? {
      stages
        .flatMap(\.executions)
        .compactMap { $0.outputContractRepair }
        .sorted { lhs, rhs in
          severityRank(lhs.status) < severityRank(rhs.status)
        }
        .first
        .map(OutputContractRepairPresenter.presentation)
    }

    private static func severityRank(_ status: OutputContractRepairStatus) -> Int {
      switch status {
      case .blocked: return 0
      case .failed: return 1
      case .inProgress: return 2
      case .recovered: return 3
      case .skipped: return 4
      case .cancelled: return 5
      case .notAttempted: return 6
      case .unknownDiagnostic: return 7
      }
    }
  }

  nonisolated private static func activeAgentTimelineEntries(
    from executions: [P031ActiveAgentExecutionReadModel],
    stageByExecutionID: [String: P031StageReadModel],
    topology: [P031RunStageTopologyReadModel]
  ) -> [P031ActiveAgentTimelinePresentation] {
    let policy = CodexModelVariantPolicyLoader.loadBundled()
    return executions.compactMap { execution in
      guard execution.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "running",
        execution.completedAt == nil,
        let startedAt = P031ReadBoundaryDateParser.date(from: execution.startedAt)
      else {
        return nil
      }

      let stage = stageByExecutionID[execution.stageExecutionID]
      let providerModel = [execution.provider, execution.model]
        .compactMap { value -> String? in
          let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
          return trimmed.isEmpty ? nil : trimmed
        }
        .joined(separator: " ")
      let stageLabel = execution.stageLabel?.trimmingCharacters(in: .whitespacesAndNewlines)
        ?? stage?.label.trimmingCharacters(in: .whitespacesAndNewlines)
      let detail = [
        providerModel.isEmpty ? nil : "Running via \(providerModel)",
        stageLabel?.isEmpty == false ? "Active in \(stageLabel!)" : nil,
      ]
        .compactMap { $0 }
        .joined(separator: " · ")
      let derivedTitle = execution.agentID
        .replacingOccurrences(of: "_", with: " ")
        .split(separator: " ")
        .map { $0.prefix(1).uppercased() + $0.dropFirst() }
        .joined(separator: " ")
      let title = execution.agentTitle?.trimmingCharacters(in: .whitespacesAndNewlines)
      let timestamp = P031ReadBoundaryDateParser.date(from: execution.lastEventAt) ?? startedAt
      let candidates: [P031PlannedAssignmentCandidate]
      if let stageID = stage?.stageID {
        candidates = topology
          .filter { $0.stageID == stageID }
          .flatMap(\.occurrences)
          .map {
            P031PlannedAssignmentCandidate(
              agentID: $0.agentID,
              provider: $0.provider,
              model: $0.model,
              effort: $0.effort
            )
          }
      } else {
        candidates = []
      }
      let plannedAssignment = P031PlannedAssignmentMatcher.presentation(
        agentID: execution.agentID,
        provider: execution.provider,
        model: execution.model,
        candidates: candidates,
        policy: policy
      )

      return P031ActiveAgentTimelinePresentation(
        id: "active-agent-\(execution.id)",
        title: title?.isEmpty == false ? title! : (derivedTitle.isEmpty ? execution.agentID : derivedTitle),
        detail: detail.isEmpty ? "Agent is running" : detail,
        timestamp: timestamp,
        stageID: stage?.stageID,
        providerID: execution.provider,
        modelID: execution.model,
        plannedAssignment: plannedAssignment,
        stageLabel: stageLabel?.isEmpty == false ? stageLabel : nil,
        taskLabel: execution.taskLabel,
        status: execution.status,
        eventCount: execution.eventCount,
        selectionOrder: execution.selectionOrder,
        selectionUnavailableReason: execution.selectionUnavailableReason,
        agentID: execution.agentID,
        sessionID: execution.sessionGenerationID ?? execution.sessionLineageID,
        agentExecutionID: execution.id,
        stageExecutionID: execution.stageExecutionID,
        attemptIndex: stage?.attemptNumber ?? 1
      )
    }
  }

  nonisolated static func errorPresentation(
    error: Error,
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date
  ) -> P031RunDetailPresentation {
    P031RunDetailPresentation(
      title: "Run unavailable",
      runID: nil,
      workflowLabel: nil,
      statusLabel: "Unavailable",
      progressLabel: nil,
      pendingApprovalsLabel: nil,
      rolloutDecisionSummary: nil,
      ideaContext: nil,
      stageTransitions: [],
      approvalRows: [],
      artifactRows: [],
      artifactViewerRows: [],
      reportRows: [],
      catalogContext: nil,
      closeoutReadiness: nil,
      implementationCompletion: nil,
      sideEffectReadback: nil,
      continuationReadback: nil,
      freshness: WorkflowFreshnessReducer.reduce(
        currentFreshness,
        event: .refreshFailed(checkedAt: checkedAt, reason: P031ReadErrorPresenter.description(for: error))
      ),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runDetail),
      emptyStateTitle: nil,
      errorDescription: P031ReadErrorPresenter.description(for: error),
      rawStatus: "unavailable",
      failedStages: 0
    )
  }

  private nonisolated static func stageExecutionWindowsByStageID(
    _ stages: [P031StageReadModel]
  ) -> [String: [P031StageExecutionWindow]] {
    let stagesWithStart = stages.compactMap { stage -> (stage: P031StageReadModel, startedAt: Date)? in
      guard let startedAt = P031ReadBoundaryDateParser.date(from: stage.startedAt) else {
        return nil
      }
      return (stage, startedAt)
    }
    let grouped = Dictionary(grouping: stagesWithStart, by: { $0.stage.stageID })
    return grouped.mapValues { entries in
      let sorted = entries.sorted {
        if $0.startedAt != $1.startedAt {
          return $0.startedAt < $1.startedAt
        }
        return $0.stage.isEarlierExecution(than: $1.stage)
      }
      return sorted.enumerated().map { index, entry in
        P031StageExecutionWindow(
          stage: entry.stage,
          startedAt: entry.startedAt,
          nextStartedAt: sorted.indices.contains(index + 1) ? sorted[index + 1].startedAt : nil
        )
      }
    }
  }

  private nonisolated static func stageExecution(
    for artifact: P031ArtifactReadModel,
    windowsByStageID: [String: [P031StageExecutionWindow]]
  ) -> P031StageReadModel? {
    guard let createdAt = P031ReadBoundaryDateParser.date(from: artifact.createdAt),
      let windows = windowsByStageID[artifact.stageID]
    else {
      return nil
    }
    return windows.last(where: { $0.contains(createdAt) })?.stage
  }
}

private struct P031StageExecutionWindow: Equatable, Sendable {
  let stage: P031StageReadModel
  let startedAt: Date
  let nextStartedAt: Date?

  nonisolated func contains(_ date: Date) -> Bool {
    guard date >= startedAt else {
      return false
    }
    if let nextStartedAt {
      return date < nextStartedAt
    }
    return true
  }
}

private enum P031ReadBoundaryDateParser {
  nonisolated private static let fractionalFormatterKey = "chainworks.p031.readBoundaryDateParser.fractional"
  nonisolated private static let standardFormatterKey = "chainworks.p031.readBoundaryDateParser.standard"

  nonisolated static func date(from value: String?) -> Date? {
    guard let value, !value.isEmpty else {
      return nil
    }
    if let date = formatter(for: fractionalFormatterKey, options: [.withInternetDateTime, .withFractionalSeconds])
      .date(from: value)
    {
      return date
    }
    return formatter(for: standardFormatterKey, options: [.withInternetDateTime]).date(from: value)
  }

  nonisolated private static func formatter(
    for key: String,
    options: ISO8601DateFormatter.Options
  ) -> ISO8601DateFormatter {
    if let cached = Thread.current.threadDictionary[key] as? ISO8601DateFormatter {
      return cached
    }
    let formatter = ISO8601DateFormatter()
    formatter.formatOptions = options
    Thread.current.threadDictionary[key] = formatter
    return formatter
  }
}

private extension P031StageReadModel {
  nonisolated func isEarlierExecution(than other: P031StageReadModel) -> Bool {
    let lhsIteration = iteration ?? Int.min
    let rhsIteration = other.iteration ?? Int.min
    if lhsIteration != rhsIteration {
      return lhsIteration < rhsIteration
    }
    let lhsAttempt = attemptNumber ?? Int.min
    let rhsAttempt = other.attemptNumber ?? Int.min
    if lhsAttempt != rhsAttempt {
      return lhsAttempt < rhsAttempt
    }
    return id.localizedStandardCompare(other.id) == .orderedAscending
  }
}

enum P031StageDetailPresenter {
  nonisolated static func presentation(
    for detail: P031StageDetailReadModel,
    currentFreshness: P031FreshnessSnapshot,
    checkedAt: Date
  ) -> P031StageDetailPresentation {
    P031StageDetailPresentation(
      stage: detail.stage.map { P031StagePresenter.presentation(for: $0) },
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(
        currentFreshness: currentFreshness, checkedAt: checkedAt, states: detail.freshnessStates
      ),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .stageDetail),
      emptyStateTitle: detail.stage.map { _ in nil } ?? "Stage unavailable",
      errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(
    error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date
  ) -> P031StageDetailPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return P031StageDetailPresentation(
      stage: nil, freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .stageDetail),
      emptyStateTitle: nil, errorDescription: desc
    )
  }
}

enum P031StagePresenter {
  nonisolated static func presentation(for stage: P031StageReadModel, now: Date = Date()) -> P031StageSummaryPresentation {
    let iterationLabel = P031ThinPresentationFormatting.iterationAttemptLabel(iteration: stage.iteration, attemptNumber: stage.attemptNumber)
    let badgeLabels = [
      stage.hasPendingApproval == true ? "Approval pending" : nil,
      stage.hasValidationFailure == true ? "Validation failure" : nil,
      stage.hasArtifacts == true ? "Artifacts" : nil,
      stage.projectionLag ? "Projection lag" : nil,
    ].compactMap { $0 }
    let statusLabel = P031ThinPresentationFormatting.titleCase(stage.status)
    let timing = P031ThinPresentationFormatting.stageTimingLabels(startedAt: stage.startedAt, completedAt: stage.completedAt, now: now)
    let accessibilityParts = ([stage.label, statusLabel, iterationLabel, timing.started, timing.completed, timing.duration] as [String?])
      .compactMap { $0 } + badgeLabels

    return P031StageSummaryPresentation(
      stageExecutionID: stage.id, title: stage.label, statusLabel: statusLabel,
      iterationLabel: iterationLabel, startedLabel: timing.started, completedLabel: timing.completed,
      durationLabel: timing.duration, badgeLabels: badgeLabels, freshnessState: stage.freshnessState,
      accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }
}

enum P031IdeaContextPresenter {
  nonisolated static func presentation(for idea: P031IdeaReadModel?, fallbackRun run: P031RunRowReadModel?) -> P031IdeaContextPresentation? {
    guard let ideaID = idea?.id ?? run?.ideaID else { return nil }
    let rawTitle = idea?.title ?? run?.ideaTitle ?? "Idea \(ideaID)"
    let title = rawTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "Idea \(ideaID)" : rawTitle
    let statusLabel = idea?.status.map(P031ThinPresentationFormatting.titleCase)
    let projectKey = idea?.projectKey ?? run?.projectKey
    let accessibilityParts = [title, statusLabel, projectKey.map { "Project \($0)" }].compactMap { $0 }
    return P031IdeaContextPresentation(
      id: ideaID, title: title, statusLabel: statusLabel, projectKey: projectKey,
      body: idea?.body, createdAt: idea?.createdAt, archivedAt: idea?.archivedAt,
      accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }
}

enum P031StageTransitionPresenter {
  nonisolated static func presentation(for stage: P031StageReadModel, now: Date = Date()) -> P031StageTransitionPresentation {
    let statusText = P031ThinPresentationFormatting.titleCase(stage.status)
    let attemptText = P031ThinPresentationFormatting.iterationAttemptLabel(iteration: stage.iteration, attemptNumber: stage.attemptNumber)
    let timing = P031ThinPresentationFormatting.stageTimingLabels(startedAt: stage.startedAt, completedAt: stage.completedAt, now: now)
    let evidenceLabels = [
      stage.hasArtifacts == true ? "Artifacts" : nil,
      stage.hasPendingApproval == true ? "Approval" : nil,
      stage.hasValidationFailure == true ? "Validation" : nil,
      stage.settlementKind.map(P031ThinPresentationFormatting.titleCase),
    ].compactMap { $0 }
    let accessibilityParts = [stage.label, statusText, attemptText, timing.started, timing.completed, timing.duration].compactMap { $0 } + evidenceLabels
    return P031StageTransitionPresentation(
      stageExecutionID: stage.id, stageTitle: stage.label, statusText: statusText,
      attemptText: attemptText, startedLabel: timing.started, completedLabel: timing.completed,
      durationLabel: timing.duration, connectorState: connectorState(for: stage),
      evidenceLabels: P031ThinPresentationFormatting.uniqueLabels(evidenceLabels),
      accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }

  nonisolated private static func connectorState(for stage: P031StageReadModel) -> P031StageConnectorState {
    let status = stage.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    if stage.projectionLag || !stage.projectionPresent { return .unavailable }
    if status.contains("complete") || status == "succeeded" || status == "approved" { return .completed }
    if status.contains("block") || status.contains("fail") || stage.hasValidationFailure == true { return .blocked }
    if status.contains("running") || status.contains("active") || status.contains("in_progress") { return .running }
    if status.contains("pending") || status.contains("waiting") || stage.hasPendingApproval == true { return .pending }
    return .unavailable
  }
}

enum P031StageTopologyPresenter {
  nonisolated static func presentation(for node: P031RunStageTopologyReadModel) -> P031StageTopologyPresentation {
    let policy = CodexModelVariantPolicyLoader.loadBundled()
    let startedAt = P031ReadBoundaryDateParser.date(from: node.startedAt)
    let completedAt = P031ReadBoundaryDateParser.date(from: node.completedAt)
    return P031StageTopologyPresentation(
      stageID: node.stageID, ordinal: node.order, title: node.label,
      ownerAgentID: node.ownerAgentID, ownerAgentTitle: node.ownerAgentTitle,
      status: node.status, statusText: P031ThinPresentationFormatting.titleCase(node.status),
      isCurrent: node.isCurrent,
      iterationText: node.iteration.map { "Iteration \($0)" },
      attemptText: node.attemptNumber.map { "Attempt \($0)" },
      attemptNumber: node.attemptNumber,
      startedLabel: startedAt.map { "Started \(P031ThinPresentationFormatting.compactTimestamp($0))" },
      completedLabel: completedAt.map { "\(terminalTimestampVerb(for: node.status)) \(P031ThinPresentationFormatting.compactTimestamp($0))" },
      durationLabel: P031ThinPresentationFormatting.durationLabel(startedAt: startedAt, completedAt: completedAt, now: Date()),
      approvalRequired: node.approvalRequired, artifactCount: node.artifactCount, communicationCount: node.communicationCount,
      occurrences: node.occurrences.map { occ in
        let planned = CodexPlannedAssignmentFormatter.presentation(provider: occ.provider, model: occ.model, effort: occ.effort, policy: policy)
        return P031StageTopologyOccurrencePresentation(
          agentID: occ.agentID, agentTitle: occ.agentTitle, taskName: occ.taskName,
          statusText: P031ThinPresentationFormatting.titleCase(occ.status),
          providerLabel: planned.visualSuffix, plannedAssignment: planned,
          executionCountLabel: occ.executionCount > 0 ? "\(occ.executionCount) attempt\(occ.executionCount == 1 ? "" : "s")" : nil
        )
      },
      transitions: node.transitions.map {
        P031StageTopologyTransitionPresentation(toStageID: $0.toStageID, toLabel: $0.toLabel ?? $0.toStageID, detail: $0.detail)
      }
    )
  }

  nonisolated private static func terminalTimestampVerb(for status: String) -> String {
    let s = status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    if s.contains("fail") || s.contains("block") || s.contains("error") { return "Failed" }
    if s.contains("cancel") { return "Canceled" }
    if s.contains("skip") { return "Skipped" }
    return "Done"
  }
}

enum P031ArtifactViewerPresenter {
  nonisolated static func presentation(
    for artifact: P031ArtifactReadModel,
    stage: P031StageReadModel? = nil
  ) -> P031ArtifactViewerPresentation {
    let normalizedFormat = artifact.format.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    let payloadText = P031ThinPresentationFormatting.trimmed(artifact.payloadText)
    let renderMode: P031ArtifactRenderMode
    let preparedPreview: ArtifactPreparedPreview?
    switch artifact.payloadAvailabilityState {
    case .metadataOnly, .payloadDeferred:
      renderMode = .metadataOnly; preparedPreview = nil
    case .generating, .unavailable:
      renderMode = .unavailable; preparedPreview = nil
    case .available:
      if let payloadText {
        let preview = makePreparedPreview(forPayload: payloadText, normalizedFormat: normalizedFormat, artifactName: artifact.name)
        renderMode = Self.renderMode(forIntent: preview.intent); preparedPreview = preview
      } else {
        renderMode = .unavailable; preparedPreview = nil
      }
    }
    let subtitle = [artifact.contractID, artifact.format, artifact.agentID]
      .compactMap(P031ThinPresentationFormatting.trimmed).joined(separator: " / ")
    let diagnostic = P085AffordancePresenter.diagnosticAffordance(
      diagnosticID: artifact.diagnosticID, serverDebugDetail: artifact.serverDebugDetail,
      freshnessState: P085FreshnessState(artifact.freshnessState)
    )
    let guardedDebugDetail = (diagnostic.isAvailable && artifact.payloadUnavailableReasonCode != .notAuthorized)
      ? diagnostic.serverDebugDetail : nil
    let payloadUnavailableReason = guardedDebugDetail
      ?? artifact.payloadUnavailableReasonCode?.rawValue
      ?? (payloadText != nil ? nil : "Payload content is not exposed through GraphQL")
    let accessibilityParts = [
      artifact.name, subtitle,
      P031ThinPresentationFormatting.titleCase(artifact.payloadAvailabilityState.rawValue),
      payloadUnavailableReason,
    ].compactMap { $0 }.filter { !$0.isEmpty }
    return P031ArtifactViewerPresentation(
      artifactID: artifact.id, stageID: artifact.stageID,
      stageExecutionID: stage?.id ?? artifact.sourceStageExecutionID,
      stageLabel: stage?.label, iteration: stage?.iteration, attemptNumber: stage?.attemptNumber,
      agentID: artifact.agentID, sourceAgentExecutionID: artifact.sourceAgentExecutionID,
      contractID: artifact.contractID, format: artifact.format, title: artifact.name, subtitle: subtitle,
      renderMode: renderMode, payloadState: artifact.payloadAvailabilityState, preparedPreview: preparedPreview,
      unavailableReason: { switch renderMode { case .metadataOnly, .unavailable: payloadUnavailableReason; default: nil } }(),
      freshnessState: artifact.freshnessState, accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }

  nonisolated private static func makePreparedPreview(forPayload payloadText: String, normalizedFormat: String, artifactName: String) -> ArtifactPreparedPreview {
    let format: ArtifactFormat
    switch normalizedFormat {
    case "markdown", "md": format = .markdown
    case "diff", "patch": format = .diff
    case "report": format = .report
    default: format = .json
    }
    let context = ArtifactRenderContext.explicitNamed(format: format, artifactName: artifactName)
    return ArtifactPreviewPolicy.prepare(content: payloadText, intent: ArtifactPresentationIntent.resolve(content: payloadText, context: context))
  }

  nonisolated private static func renderMode(forIntent intent: ArtifactPresentationIntent) -> P031ArtifactRenderMode {
    switch intent {
    case .markdownDocument: return .markdown
    case .jsonTree: return .json
    case .diff: return .diff
    case .plainText: return .plainText
    }
  }
}

enum P031CatalogContextPresenter {
  nonisolated static func presentation(for run: P031RunRowReadModel) -> P031CatalogContextPresentation {
    let workflowTitle = run.workflowTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
      ? "Workflow unavailable" : run.workflowTitle
    let statusText = (run.workflowSnapshotHash == nil && run.catalogSnapshotHash == nil)
      ? "Catalog snapshot content unavailable through GraphQL" : "Snapshot metadata available"
    let accessibilityParts = [
      run.workflowID, workflowTitle,
      run.workflowSnapshotHash.map { "Workflow snapshot \($0)" },
      run.catalogSnapshotHash.map { "Catalog snapshot \($0)" },
      statusText,
    ].compactMap { $0 }
    return P031CatalogContextPresentation(
      workflowID: run.workflowID, workflowTitle: workflowTitle,
      workflowSnapshotHash: run.workflowSnapshotHash, catalogSnapshotHash: run.catalogSnapshotHash,
      statusText: statusText, accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }
}

enum P031ArtifactPresenter {
  nonisolated static func presentation(for artifact: P031ArtifactReadModel) -> P031ArtifactSummaryPresentation {
    let payload = PayloadUnavailableReasonPresenter.presentation(for: artifact.reportMetadataReadModel)
    let detailLabel = [artifact.contractID, artifact.format, artifact.agentID]
      .compactMap(P031ThinPresentationFormatting.trimmed).joined(separator: " / ")
    let p085Affordance = P085AffordancePresenter.artifactListAffordance(for: artifact)
    let accessibilityParts = [
      artifact.name, detailLabel, p085Affordance.label,
      P031ThinPresentationFormatting.freshnessAccessibilityLabel(artifact.freshnessState),
    ].compactMap { $0 }.filter { !$0.isEmpty }
    return P031ArtifactSummaryPresentation(
      artifactID: artifact.id, title: artifact.name, detailLabel: detailLabel,
      payloadAvailabilityLabel: p085Affordance.label, payloadAvailabilitySymbolName: payload.symbolName,
      canOpenPayload: payload.canOpenPayload, diagnosticCopyItems: payload.copyItems,
      freshnessState: artifact.freshnessState, accessibilityLabel: accessibilityParts.joined(separator: ", "),
      affordance: p085Affordance
    )
  }
}

enum P031ArtifactListPresenter {
  nonisolated static func presentation(for artifacts: [P031ArtifactReadModel], currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ArtifactListPresentation {
    let rows = artifacts.map(P031ArtifactPresenter.presentation)
    return P031ArtifactListPresentation(
      rows: rows,
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: artifacts.map(\.freshnessState)),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .artifacts),
      emptyStateTitle: rows.isEmpty ? "No artifacts" : nil, errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ArtifactListPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return P031ArtifactListPresentation(
      rows: [], freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .artifacts),
      emptyStateTitle: nil, errorDescription: desc
    )
  }
}

enum P031ReportMetadataListPresenter {
  nonisolated static func presentation(for reports: [P031ReportMetadataReadModel], currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ReportMetadataListPresentation {
    let rows = reports.map(ReportMetadataRowPresenter.presentation)
    return P031ReportMetadataListPresentation(
      rows: rows,
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: reports.map(\.freshnessState)),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .reportMetadata),
      emptyStateTitle: rows.isEmpty ? "No report metadata" : nil, errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ReportMetadataListPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return P031ReportMetadataListPresentation(
      rows: [], freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .reportMetadata),
      emptyStateTitle: nil, errorDescription: desc
    )
  }
}

enum P031DaemonLifecyclePresenter {
  nonisolated static func presentation(for status: P031DaemonStatusReadModel, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031DaemonLifecyclePresentation {
    let detailParts = [
      status.pid.map { "PID \($0)" },
      status.restartCountSinceBoot.map { "\($0) restarts since boot" },
      status.buildSHA.map { "Build \($0)" },
    ].compactMap { $0 }
    let copyItems = [
      status.buildSHA.map { P031DiagnosticCopyItem(label: "build_sha", value: $0) },
      status.pid.map { P031DiagnosticCopyItem(label: "pid", value: "\($0)") },
      status.schemaVersion.map { P031DiagnosticCopyItem(label: "schema_version", value: "\($0)") },
      status.binarySchemaVersion.map { P031DiagnosticCopyItem(label: "binary_schema_version", value: "\($0)") },
    ].compactMap { $0 }
    return P031DaemonLifecyclePresentation(
      state: status.state, buildSHA: status.buildSHA, pid: status.pid, uptimeSeconds: nil,
      title: "Daemon \(P031ThinPresentationFormatting.titleCase(status.state.rawValue))",
      detailLabel: detailParts.isEmpty ? nil : detailParts.joined(separator: " / "),
      badgeLabels: [status.state == .notStarted ? "Not started" : P031ThinPresentationFormatting.titleCase(status.state.rawValue)],
      copyItems: copyItems,
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: [.live]),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .daemonLifecycle), errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031DaemonLifecyclePresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return P031DaemonLifecyclePresentation(
      state: nil, buildSHA: nil, pid: nil, uptimeSeconds: nil, title: "Daemon unavailable",
      detailLabel: nil, badgeLabels: ["Unavailable"], copyItems: [], freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .daemonLifecycle), errorDescription: desc
    )
  }
}

struct P031ThinWorkflowScreenCoordinator<Store: P031WorkflowReadStore>: Sendable {
  let store: Store
  let writePathGuideState: P031ExternalWritePathGuideState
  let writePathGuideSummary: P031OperatorWritePathGuideSummaryPresentation
  let writePathGuideErrorDescription: String?

  init(store: Store, writePathGuideState: P031ExternalWritePathGuideState = .unavailable) {
    self.store = store
    self.writePathGuideState = writePathGuideState
    self.writePathGuideSummary = P031OperatorWritePathGuidePresenter.unavailablePresentation()
    self.writePathGuideErrorDescription = nil
  }

  init(store: Store, writePathGuideData: Data?) {
    let r = P031OperatorWritePathGuideResolver.resolve(from: writePathGuideData)
    self.store = store
    self.writePathGuideState = r.approvalResolutionState
    self.writePathGuideSummary = r.summaryPresentation
    self.writePathGuideErrorDescription = r.errorDescription
  }

  nonisolated func loadOperatorWritePathGuideSummary() -> P031OperatorWritePathGuideSummaryPresentation { writePathGuideSummary }

  nonisolated func loadRunsHome(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date(), showFirstRunOrientation: Bool = false) async -> P031RunsHomePresentation {
    do {
      return P031RunsHomePresenter.presentation(
        for: try await store.fetchRuns(), currentFreshness: currentFreshness, checkedAt: checkedAt,
        writePathGuideState: writePathGuideState, showFirstRunOrientation: showFirstRunOrientation
      )
    } catch {
      return P031RunsHomePresenter.errorPresentation(
        error: error, currentFreshness: currentFreshness, checkedAt: checkedAt,
        writePathGuideState: writePathGuideState, showFirstRunOrientation: showFirstRunOrientation
      )
    }
  }

  nonisolated func loadRunDetail(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031RunDetailPresentation {
    do {
      let detail = try await store.fetchRunDetail(runID: runID)
      let hydrated: P031RunDetailReadModel
      if detail.idea == nil, let ideaID = detail.run?.ideaID {
        let idea = try? await store.fetchIdea(id: ideaID)
        hydrated = detail.with(run: detail.run.map { $0.withIdeaTitle(idea?.title) }, idea: idea)
      } else {
        hydrated = detail
      }
      return P031RunDetailPresenter.presentation(for: hydrated, currentFreshness: currentFreshness, checkedAt: checkedAt, writePathGuideState: writePathGuideState)
    } catch {
      return P031RunDetailPresenter.errorPresentation(error: error, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }

  nonisolated func loadStageDetail(stageExecutionID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031StageDetailPresentation {
    do {
      return P031StageDetailPresenter.presentation(for: try await store.fetchStageDetail(stageExecutionID: stageExecutionID), currentFreshness: currentFreshness, checkedAt: checkedAt)
    } catch {
      return P031StageDetailPresenter.errorPresentation(error: error, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }

  nonisolated func loadApprovalInbox(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031ApprovalInboxPresentation {
    do {
      return P031ApprovalInboxPresenter.presentation(for: try await store.fetchApprovalInbox(), currentFreshness: currentFreshness, checkedAt: checkedAt, writePathGuideState: writePathGuideState)
    } catch {
      return P031ApprovalInboxPresenter.errorPresentation(error: error, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }

  nonisolated func loadArtifacts(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031ArtifactListPresentation {
    do {
      return P031ArtifactListPresenter.presentation(for: try await store.fetchArtifacts(runID: runID), currentFreshness: currentFreshness, checkedAt: checkedAt)
    } catch {
      return P031ArtifactListPresenter.errorPresentation(error: error, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }

  nonisolated func loadArtifactPreview(artifactID: String) async -> P031ArtifactViewerPresentation? {
    ForgeLogger.ui.info("P031 artifact preview load start artifactID=\(artifactID)")
    do {
      let presentation = P031ArtifactViewerPresenter.presentation(for: try await store.fetchArtifactPayload(artifactID: artifactID))
      ForgeLogger.ui.info("P031 artifact preview load success artifactID=\(artifactID) payloadState=\(presentation.payloadState.rawValue) renderMode=\(String(describing: presentation.renderMode)) hasPreview=\((presentation.preparedPreview != nil)) reason=\(presentation.unavailableReason ?? "nil")")
      return presentation
    } catch {
      ForgeLogger.ui.error("P031 artifact preview load failed artifactID=\(artifactID) error=\(String(describing: error))")
      return nil
    }
  }

  nonisolated func resolveTimelineRawDetail(handle: String) async -> P031TimelineRawDetailReadModel {
    do { return try await store.fetchTimelineRawDetail(handle: handle) }
    catch {
      return P031TimelineRawDetailReadModel(status: .unavailable, rawDetail: nil, rawDetailBytes: nil, rawDetailDigest: nil, errorReason: .storageUnavailable)
    }
  }

  nonisolated func loadReportMetadata(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031ReportMetadataListPresentation {
    do {
      return P031ReportMetadataListPresenter.presentation(for: try await store.fetchReportMetadata(runID: runID), currentFreshness: currentFreshness, checkedAt: checkedAt)
    } catch {
      return P031ReportMetadataListPresenter.errorPresentation(error: error, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }

  nonisolated func loadDaemonLifecycle(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031DaemonLifecyclePresentation {
    do {
      return P031DaemonLifecyclePresenter.presentation(for: try await store.fetchDaemonStatus(), currentFreshness: currentFreshness, checkedAt: checkedAt)
    } catch {
      return P031DaemonLifecyclePresenter.errorPresentation(error: error, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }
}

struct P031ThinWorkflowSubscriptionCoordinator<Store: P031WorkflowReadStore>: Sendable {
  let store: Store

  nonisolated func runStatusPresentations(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) throws -> AsyncThrowingStream<P031RunStatusSubscriptionPresentation, Error> {
    try store.subscribeToRunStatusChanges(runID: runID).map {
      P031RunStatusSubscriptionPresenter.presentation(for: $0, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }

  nonisolated func allRunStatusPresentations(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) throws -> AsyncThrowingStream<P031RunStatusSubscriptionPresentation, Error> {
    try store.subscribeToRunStatusChanges(runID: nil).map {
      P031RunStatusSubscriptionPresenter.presentation(for: $0, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }

  nonisolated func runtimeTimelinePresentations(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineEventPresentation, Error> {
    try store.subscribeToRuntimeTimeline(runID: runID).compactMap(P031RuntimeTimelineEventPresenter.presentation)
  }

  nonisolated func runtimeTimelineStream(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineStreamItem, Error> {
    try store.subscribeToRuntimeTimelineStream(runID: runID)
  }

  nonisolated func daemonLifecyclePresentations(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) throws -> AsyncThrowingStream<P031DaemonLifecyclePresentation, Error> {
    try store.subscribeToDaemonStatus().map {
      P031DaemonLifecyclePresenter.presentation(for: $0, currentFreshness: currentFreshness, checkedAt: checkedAt)
    }
  }
}

private enum P031ThinPresentationFormatting {
  nonisolated private static let timestampFormatter = makeUTCFormatter("yyyy-MM-dd HH:mm")
  nonisolated private static let compactTimestampFormatter = makeUTCFormatter("HH:mm")

  nonisolated private static func makeUTCFormatter(_ format: String) -> DateFormatter {
    let f = DateFormatter()
    f.calendar = Calendar(identifier: .gregorian)
    f.locale = Locale(identifier: "en_US_POSIX")
    f.timeZone = TimeZone(secondsFromGMT: 0)
    f.dateFormat = format
    return f
  }

  nonisolated static func trimmed(_ value: String?) -> String? {
    guard let t = value?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }
    return t
  }

  nonisolated static func failedFreshness(
    error: Error, current: P031FreshnessSnapshot, checkedAt: Date
  ) -> (P031FreshnessSnapshot, String) {
    let desc = P031ReadErrorPresenter.description(for: error)
    return (WorkflowFreshnessReducer.reduce(current, event: .refreshFailed(checkedAt: checkedAt, reason: desc)), desc)
  }

  nonisolated static func iterationAttemptLabel(iteration: Int?, attemptNumber: Int?) -> String? {
    if let i = iteration, let a = attemptNumber { return "Iteration \(i), attempt \(a)" }
    return iteration.map { "Iteration \($0)" }
  }

  nonisolated static func stageTimingLabels(startedAt rawStart: String?, completedAt rawEnd: String?, now: Date) -> (started: String?, completed: String?, duration: String?) {
    let s = P031ReadBoundaryDateParser.date(from: rawStart)
    let c = P031ReadBoundaryDateParser.date(from: rawEnd)
    return (
      s.map { "Started: \(timestamp($0))" },
      c.map { "Completed: \(timestamp($0))" },
      durationLabel(startedAt: s, completedAt: c, now: now)
    )
  }

  nonisolated static func freshnessSnapshot(currentFreshness: P031FreshnessSnapshot, checkedAt: Date, states: [P031FreshnessState]) -> P031FreshnessSnapshot {
    guard let state = P031FreshnessAggregator.mostConservativeState(from: states) else {
      return WorkflowFreshnessReducer.reduce(currentFreshness, event: .refreshCompletedWithoutNewProjection(checkedAt: checkedAt, reason: "No newer projection returned"))
    }
    return WorkflowFreshnessReducer.reduce(currentFreshness, event: .serverStateReceived(state, checkedAt: checkedAt, reason: nil))
  }

  nonisolated static func titleCase(_ raw: String) -> String {
    raw.replacingOccurrences(of: "_", with: " ").split(separator: " ")
      .map { $0.prefix(1).uppercased() + $0.dropFirst().lowercased() }.joined(separator: " ")
  }

  nonisolated static func freshnessAccessibilityLabel(_ state: P031FreshnessState) -> String? {
    switch state {
    case .live: return nil
    case .refreshing: return "Refreshing"
    case .stale: return "Stale read"
    case .projectionLag: return "Projection lag"
    case .unauthorized: return "Unauthorized"
    case .unavailable: return "Unavailable"
    }
  }

  nonisolated static func uniqueLabels(_ labels: [String]) -> [String] {
    var seen: Set<String> = []
    return labels.filter { seen.insert($0).inserted }
  }

  nonisolated static func timestamp(_ date: Date) -> String { timestampFormatter.string(from: date) }
  nonisolated static func compactTimestamp(_ date: Date) -> String { compactTimestampFormatter.string(from: date) }

  nonisolated static func durationLabel(startedAt: Date?, completedAt: Date?, now: Date) -> String? {
    guard let startedAt else { return nil }
    let end = completedAt ?? now
    guard end >= startedAt else { return nil }
    let total = Int(end.timeIntervalSince(startedAt).rounded(.down))
    let h = total / 3600, m = (total % 3600) / 60, s = total % 60
    return "Duration: " + (h > 0 ? "\(h)h \(m)m \(s)s" : (m > 0 ? "\(m)m \(s)s" : "\(s)s"))
  }
}
