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
  let operationName: String, document: String, variables: [String: P031GraphQLVariableValue], operationKind: P031GraphQLOperationKind

  nonisolated init(operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]) throws {
    let normalizedName = operationName.trimmingCharacters(in: .whitespacesAndNewlines)
    let normalizedDocument = document.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !normalizedName.isEmpty, !normalizedDocument.isEmpty else { throw P031GraphQLReadBoundaryError.emptyDocument }
    if Self.isForbiddenOperationName(normalizedName) { throw P031GraphQLReadBoundaryError.forbiddenOperationName(normalizedName) }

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
      else { throw P031GraphQLReadBoundaryError.mutationOperationForbidden(normalizedName) }
      operationKind = .mutation
    default: throw P031GraphQLReadBoundaryError.unsupportedOperation(requested.keyword)
    }
    self.operationName = normalizedName; self.document = normalizedDocument; self.variables = variables
  }

  var jsonPayload: [String: Any] {
    ["operationName": operationName, "query": document, "variables": variables.p031JSONObject]
  }

  nonisolated private static func skipWhitespace(in s: String, from index: inout String.Index) {
    while index < s.endIndex, s[index].isWhitespace { index = s.index(after: index) }
  }

  nonisolated private static func readName(in s: String, from index: inout String.Index) -> String {
    let start = index
    index = s.index(after: index)
    while index < s.endIndex, isGraphQLNameContinue(s[index]) { index = s.index(after: index) }
    return String(s[start..<index])
  }

  nonisolated private static func operations(in document: String) throws -> [(keyword: String, name: String?)] {
    let scan = document.maskingGraphQLIgnoredTextForP031OperationScan()
    var ops: [(keyword: String, name: String?)] = [], index = scan.startIndex, braceDepth = 0, acceptingDefinition = true
    while index < scan.endIndex {
      let c = scan[index]
      if c == "{" { braceDepth += 1; acceptingDefinition = false; index = scan.index(after: index); continue }
      if c == "}" { braceDepth = max(0, braceDepth - 1); acceptingDefinition = braceDepth == 0; index = scan.index(after: index); continue }
      guard isGraphQLNameStart(c) else { index = scan.index(after: index); continue }
      let token = readName(in: scan, from: &index).lowercased()
      guard braceDepth == 0, acceptingDefinition else { continue }
      switch token {
      case "query", "subscription", "mutation":
        var nameIdx = index
        skipWhitespace(in: scan, from: &nameIdx)
        let opName = (nameIdx < scan.endIndex && isGraphQLNameStart(scan[nameIdx])) ? readName(in: scan, from: &nameIdx) : nil
        ops.append((token, opName)); acceptingDefinition = false
      case "fragment": acceptingDefinition = false
      default: continue
      }
    }
    guard !ops.isEmpty else { throw P031GraphQLReadBoundaryError.unsupportedOperation("missing operation keyword") }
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
    guard let rootFields = mutationRootSelectionFields(in: scan), rootFields.count == 1 else { return false }
    return rootFields[0] == "approveApproval" || rootFields[0] == "rejectApproval"
  }

  // Extracts root-level selection field names from the single mutation body (rejects aliases and fragments).
  nonisolated private static func mutationRootSelectionFields(in scan: String) -> [String]? {
    var index = scan.startIndex, globalDepth = 0
    while index < scan.endIndex {
      let c = scan[index]
      if c == "{" { globalDepth += 1; index = scan.index(after: index); continue }
      if c == "}" { globalDepth = max(0, globalDepth - 1); index = scan.index(after: index); continue }
      guard isGraphQLNameStart(c) else { index = scan.index(after: index); continue }
      let token = readName(in: scan, from: &index).lowercased()
      guard globalDepth == 0, token == "mutation" else { continue }

      var parenDepth = 0, foundBody = false
      while index < scan.endIndex {
        let bc = scan[index]
        if bc == "(" { parenDepth += 1 }
        else if bc == ")" { parenDepth = max(0, parenDepth - 1) }
        else if bc == "{", parenDepth == 0 { index = scan.index(after: index); foundBody = true; globalDepth = 1; break }
        index = scan.index(after: index)
      }
      guard foundBody else { continue }

      var fields: [String] = [], bodyParenDepth = 0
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
        guard globalDepth == 1, bodyParenDepth == 0, isGraphQLNameStart(bc) else { index = scan.index(after: index); continue }
        let fieldToken = readName(in: scan, from: &index)
        var peekIdx = index
        skipWhitespace(in: scan, from: &peekIdx)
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
    var masked = ""; masked.reserveCapacity(count); var index = startIndex
    func maskOne() { masked.append(self[index] == "\n" ? "\n" : " "); index = self.index(after: index) }
    while index < endIndex {
      let c = self[index]
      if c == "#" { while index < endIndex, self[index] != "\n" { maskOne() }; continue }
      if c == "\"" {
        if self[index...].hasPrefix("\"\"\"") {
          for _ in 0..<3 { maskOne() }
          while index < endIndex {
            if self[index...].hasPrefix("\"\"\"") { for _ in 0..<3 { maskOne() }; break }
            maskOne()
          }
          continue
        }
        maskOne()
        while index < endIndex {
          let sc = self[index]; maskOne()
          if sc == "\\" { if index < endIndex { maskOne() } else { break } } else if sc == "\"" { break }
        }
        continue
      }
      masked.append(c); index = self.index(after: index)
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
  ExpressibleByBooleanLiteral, ExpressibleByNilLiteral, ExpressibleByArrayLiteral, ExpressibleByDictionaryLiteral
{
  init(stringLiteral value: String) { self = .string(value) }
  init(integerLiteral value: Int) { self = .int(value) }
  init(floatLiteral value: Double) { self = .double(value) }
  init(booleanLiteral value: Bool) { self = .bool(value) }
  init(nilLiteral: ()) { self = .null }
  init(arrayLiteral elements: P031GraphQLVariableValue...) { self = .array(elements) }
  init(dictionaryLiteral elements: (String, P031GraphQLVariableValue)...) { self = .object(Dictionary(uniqueKeysWithValues: elements)) }
}

extension Dictionary where Key == String, Value == P031GraphQLVariableValue {
  var p031JSONObject: [String: Any] { mapValues(\.jsonValue) }
}

protocol P031GraphQLReadTransport: Sendable { func send(_ request: P031GraphQLReadRequest) async throws -> Data }
protocol P031GraphQLSubscriptionTransport: Sendable { nonisolated func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error> }
enum P031GraphQLWebSocketFrameAction: Equatable, Sendable { case acknowledge, next(Data), complete, ignore }

struct P031GraphQLReadClient<Transport: P031GraphQLReadTransport>: Sendable {
  let transport: Transport

  func execute(operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]) async throws -> Data {
    let request = try P031GraphQLReadRequest(operationName: operationName, document: document, variables: variables)
    guard request.operationKind == .query else { throw P031GraphQLReadBoundaryError.queryOperationRequired(operationName) }
    return try await transport.send(request)
  }

  func execute<Payload: Decodable>(
    _ payloadType: Payload.Type, operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]
  ) async throws -> Payload {
    try P031GraphQLResponseDecoder.decode(payloadType, from: try await execute(operationName: operationName, document: document, variables: variables), operationName: operationName)
  }

  func executeField<Value: Decodable>(_ type: Value.Type, field: String, operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]) async throws -> Value {
    try P031GraphQLResponseDecoder.decodeField(type, field: field, from: try await execute(operationName: operationName, document: document, variables: variables), operationName: operationName)
  }

  func executeOptionalField<Value: Decodable>(_ type: Value.Type, field: String, operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]) async throws -> Value? {
    try P031GraphQLResponseDecoder.decodeOptionalField(type, field: field, from: try await execute(operationName: operationName, document: document, variables: variables), operationName: operationName)
  }
}

enum P072ApprovalDecisionAction: Equatable, Sendable { case approve, reject(reason: String) }

struct P072ApprovalMutationResult: Decodable, Equatable, Sendable {
  let approval: P031ApprovalReadModel, journalID: String
  /// Typed conflict/idempotency result code when the server supports it; nil for success.
  let conflictResultCode: P085MutationConflictResultCode?

  enum CodingKeys: String, CodingKey { case approval, journalID = "journalId", conflictResultCodeRaw = "conflictResultCode" }

  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    approval = try c.decode(P031ApprovalReadModel.self, forKey: .approval)
    journalID = try c.decode(String.self, forKey: .journalID)
    conflictResultCode = try c.decodeIfPresent(String.self, forKey: .conflictResultCodeRaw).map(P085MutationConflictResultCode.fromRaw)
  }
}

struct P072ApprovalMutationClient: Sendable {
  let transport: any P031GraphQLReadTransport

  func approve(approvalID: String, idempotencyKey: String, requestVersion: Int? = nil, bundleSHA256: String? = nil, comment: String? = nil) async throws -> P072ApprovalMutationResult {
    var variables = Self.variables(approvalID: approvalID, idempotencyKey: idempotencyKey, requestVersion: requestVersion, bundleSHA256: bundleSHA256)
    if let comment { variables["comment"] = .string(comment) }
    return try await executeMutation(field: "approveApproval", operationName: "P072ApproveApproval", document: P031GraphQLDocuments.approveApproval, variables: variables)
  }

  func reject(approvalID: String, reason: String, idempotencyKey: String, requestVersion: Int? = nil, bundleSHA256: String? = nil) async throws -> P072ApprovalMutationResult {
    var variables = Self.variables(approvalID: approvalID, idempotencyKey: idempotencyKey, requestVersion: requestVersion, bundleSHA256: bundleSHA256)
    variables["reason"] = .string(reason)
    return try await executeMutation(field: "rejectApproval", operationName: "P072RejectApproval", document: P031GraphQLDocuments.rejectApproval, variables: variables)
  }

  /// A legacy request rejects a presentation witness, so it is sent only when present.
  private static func variables(approvalID: String, idempotencyKey: String, requestVersion: Int?, bundleSHA256: String?) -> [String: P031GraphQLVariableValue] {
    var variables: [String: P031GraphQLVariableValue] = ["approvalId": .string(approvalID), "requestId": .string(idempotencyKey)]
    if let requestVersion { variables["requestVersion"] = .int(requestVersion) }
    if let bundleSHA256 { variables["bundleSha256"] = .string(bundleSHA256) }
    return variables
  }

  private func executeMutation(field: String, operationName: String, document: String, variables: [String: P031GraphQLVariableValue]) async throws -> P072ApprovalMutationResult {
    let request = try P031GraphQLReadRequest(operationName: operationName, document: document, variables: variables)
    guard request.operationKind == .mutation else { throw P031GraphQLReadBoundaryError.mutationOperationForbidden(operationName) }
    return try P031GraphQLResponseDecoder.decodeField(P072ApprovalMutationResult.self, field: field, from: try await transport.send(request), operationName: operationName)
  }
}

struct P031GraphQLSubscriptionClient<Transport: P031GraphQLSubscriptionTransport>: Sendable {
  let transport: Transport

  nonisolated func subscribe(operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]) throws -> AsyncThrowingStream<Data, Error> {
    let request = try P031GraphQLReadRequest(operationName: operationName, document: document, variables: variables)
    guard request.operationKind == .subscription else { throw P031GraphQLReadBoundaryError.subscriptionOperationRequired(operationName) }
    return transport.subscribe(request)
  }

  nonisolated func subscribe<Payload: Decodable & Sendable>(
    _ payloadType: Payload.Type, operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]
  ) throws -> AsyncThrowingStream<Payload, Error> {
    try subscribe(operationName: operationName, document: document, variables: variables).compactMap { data in
      data.isEmpty ? nil : try P031GraphQLResponseDecoder.decode(payloadType, from: data, operationName: operationName)
    }
  }

  nonisolated func subscribeField<Value: Decodable & Sendable>(_ type: Value.Type, field: String, operationName: String, document: String, variables: [String: P031GraphQLVariableValue] = [:]) throws -> AsyncThrowingStream<Value, Error> {
    try subscribe(operationName: operationName, document: document, variables: variables).compactMap { data in
      data.isEmpty ? nil : try P031GraphQLResponseDecoder.decodeField(type, field: field, from: data, operationName: operationName)
    }
  }
}

struct P031URLSessionGraphQLReadTransport: P031GraphQLReadTransport, @unchecked Sendable {
  let endpoint: DaemonClientEndpoint, urlSession: URLSession

  init(endpoint: DaemonClientEndpoint, urlSession: URLSession = .shared) { self.endpoint = endpoint; self.urlSession = urlSession }

  func send(_ request: P031GraphQLReadRequest) async throws -> Data {
    let encodedBody: Data
    do { encodedBody = try JSONSerialization.data(withJSONObject: request.jsonPayload) }
    catch { throw P031GraphQLReadBoundaryError.decodingFailed(error.localizedDescription) }
    do { return try await DaemonClientEndpoint.postGraphQL(to: endpoint, body: encodedBody, urlSession: urlSession) }
    catch DaemonGraphQLTransportError.transport(let error) {
      throw P031GraphQLReadBoundaryError.transportFailed(error.localizedDescription)
    }
    catch DaemonGraphQLTransportError.httpFailure(let status, let body) {
      throw P031GraphQLReadBoundaryError.httpFailure(status: status, body: body)
    }
  }
}

struct P031URLSessionGraphQLSubscriptionTransport: P031GraphQLSubscriptionTransport, @unchecked Sendable {
  let endpoint: DaemonClientEndpoint, urlSession: URLSession

  init(endpoint: DaemonClientEndpoint, urlSession: URLSession = .shared) { self.endpoint = endpoint; self.urlSession = urlSession }

  nonisolated func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error> {
    let socket = urlSession.webSocketTask(with: Self.subscribeRequest(for: endpoint))
    return AsyncThrowingStream(bufferingPolicy: .bufferingNewest(256)) { continuation in
      let task = Task { await Self.drive(socket: socket, bearerToken: endpoint.bearerToken, request: request, continuation: continuation) }
      continuation.onTermination = { _ in task.cancel(); socket.cancel(with: .goingAway, reason: nil) }
    }
  }

  nonisolated static func subscribeRequest(for endpoint: DaemonClientEndpoint) -> URLRequest {
    endpoint.graphqlWebSocketRequest()
  }

  static func connectionInitFrame(bearerToken: String) throws -> String {
    try DaemonClientEndpoint.graphqlConnectionInitFrame(bearerToken: bearerToken)
  }

  static func subscribeFrame(for request: P031GraphQLReadRequest) throws -> String {
    try DaemonClientEndpoint.encodeJSONString(["id": request.operationName, "type": "subscribe", "payload": request.jsonPayload])
  }

  static func decodeFrame(_ text: String) throws -> P031GraphQLWebSocketFrameAction {
    guard let data = text.data(using: .utf8),
          let object = try JSONSerialization.jsonObject(with: data) as? [String: Any],
          let type = object["type"] as? String else { return .ignore }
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
    socket: URLSessionWebSocketTask, bearerToken: String, request: P031GraphQLReadRequest,
    continuation: AsyncThrowingStream<Data, Error>.Continuation
  ) async {
    func transport<T>(_ op: () async throws -> T) async throws -> T {
      do { return try await op() } catch { throw P031GraphQLReadBoundaryError.transportFailed(error.localizedDescription) }
    }
    socket.resume()
    do {
      try await transport { try await socket.send(.string(try connectionInitFrame(bearerToken: bearerToken))) }
      while !Task.isCancelled {
        guard let text = try await transport({ try await socket.receive() }).stringValue else { continue }
        switch try decodeFrame(text) {
        case .acknowledge:
          try await transport { try await socket.send(.string(try subscribeFrame(for: request))) }
          continuation.yield(Data())
        case .next(let payload):
          if case .dropped = continuation.yield(payload) { throw P031GraphQLReadBoundaryError.transportFailed("buffer_overflow") }
        case .complete: continuation.finish(); return
        case .ignore: _ = try? await socket.send(.string(try DaemonClientEndpoint.encodeJSONString(["type": "pong"])))
        }
      }
    } catch { continuation.finish(throwing: error) }
  }

  private static func graphQLErrorMessages(from object: [String: Any]) -> [String] {
    let messages = DaemonClientEndpoint.graphqlErrorMessages(from: object)
    return messages.isEmpty ? ["subscription error"] : messages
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
  let data: Payload?, errors: [P031GraphQLResponseError]?, extensions: P081GraphQLResponseExtensions?
}
nonisolated private struct P031GraphQLResponseError: Decodable { let message: String }

nonisolated struct P081GraphQLRedaction: Decodable, Equatable, Sendable {
  let path: [String], reasonCode: String, rowId: String?, redactionMode: String, callerClass: String?, redactionId: String
}

nonisolated struct P081GraphQLResponseExtensions: Decodable, Equatable, Sendable {
  let redactions: [P081GraphQLRedaction]
  init(redactions: [P081GraphQLRedaction] = []) { self.redactions = redactions }
  init(from decoder: Decoder) throws {
    let container = try decoder.container(keyedBy: CodingKeys.self)
    self.redactions = try container.decodeIfPresent([P081GraphQLRedaction].self, forKey: .redactions) ?? []
  }
  private enum CodingKeys: String, CodingKey { case redactions }
}

struct P081OperatorAlert: Decodable, Equatable, Sendable {
  let id: String, dedupeKey: String, severity: String, title: String, message: String, active: Bool, silenceable: Bool
  let acknowledgedAtMs: Int?, silencedUntilMs: Int?
  let nativeDelivery: P081OperatorAlertNativeDelivery?, lifecycle: P081OperatorAlertLifecycle?

  var accessibilityLabel: String { "\(title), \(severity)" }
  var accessibilityValue: String { lifecycle?.state ?? (active ? "active" : "cleared") }
  var accessibilityHint: String { "Boundary alert. Copy diagnostics for \(dedupeKey)." }
}

struct P081OperatorAlertNativeDelivery: Decodable, Equatable, Sendable {
  let deliveryKey: String, dockBadgeContribution: Int, requestUserAttention: String, notificationCategory: String, dedupePolicy: String
}

struct P081OperatorAlertLifecycle: Decodable, Equatable, Sendable {
  let state: String, dedupeKey: String, ackRequired: Bool, clearCondition: String
}

nonisolated private struct P031GraphQLRootField<Value: Decodable>: Decodable {
  let value: Value
  init(from decoder: Decoder) throws {
    value = try decoder.container(keyedBy: P031FlexibleCodingKey.self).decode(Value.self, forKey: P031GraphQLResponseDecoder.rootKey(in: decoder))
  }
}

nonisolated private struct P031GraphQLOptionalRootField<Value: Decodable>: Decodable {
  let value: Value?
  init(from decoder: Decoder) throws {
    value = try decoder.container(keyedBy: P031FlexibleCodingKey.self).decodeIfPresent(Value.self, forKey: P031GraphQLResponseDecoder.rootKey(in: decoder))
  }
}

enum P031GraphQLResponseDecoder {
  nonisolated private static let rootFieldKey = CodingUserInfoKey(rawValue: "p031.rootField")!
  nonisolated fileprivate static func rootKey(in decoder: Decoder) -> P031FlexibleCodingKey {
    P031FlexibleCodingKey((decoder.userInfo[rootFieldKey] as? String) ?? "")
  }

  nonisolated private static func decodeEnvelope<Payload: Decodable>(_ type: Payload.Type, from data: Data, rootField: String? = nil) throws -> P031GraphQLResponseEnvelope<Payload> {
    let decoder = JSONDecoder()
    if let rootField { decoder.userInfo[rootFieldKey] = rootField }
    do { return try decoder.decode(P031GraphQLResponseEnvelope<Payload>.self, from: data) }
    catch { throw P031GraphQLReadBoundaryError.decodingFailed(error.localizedDescription) }
  }

  nonisolated static func decodeExtensions(from data: Data) throws -> P081GraphQLResponseExtensions {
    try decodeEnvelope(P031EmptyGraphQLPayload.self, from: data).extensions ?? P081GraphQLResponseExtensions()
  }

  nonisolated static func decode<Payload: Decodable>(_ payloadType: Payload.Type, from data: Data, operationName: String, rootField: String? = nil) throws -> Payload {
    let envelope = try decodeEnvelope(payloadType, from: data, rootField: rootField)
    if let errors = envelope.errors, !errors.isEmpty { throw P031GraphQLReadBoundaryError.graphqlErrors(errors.map(\.message)) }
    guard let payload = envelope.data else { throw P031GraphQLReadBoundaryError.missingData(operationName) }
    return payload
  }

  nonisolated static func decodeField<Value: Decodable>(_ type: Value.Type, field: String, from data: Data, operationName: String) throws -> Value {
    try decode(P031GraphQLRootField<Value>.self, from: data, operationName: operationName, rootField: field).value
  }

  nonisolated static func decodeOptionalField<Value: Decodable>(_ type: Value.Type, field: String, from data: Data, operationName: String) throws -> Value? {
    try decode(P031GraphQLOptionalRootField<Value>.self, from: data, operationName: operationName, rootField: field).value
  }
}

nonisolated private struct P031EmptyGraphQLPayload: Decodable {}

enum P031ReadErrorPresenter {
  nonisolated static let schemaMismatchTitle = "Daemon schema mismatch"

  nonisolated static func description(for error: Error) -> String {
    isSchemaMismatch(error) ? "\(schemaMismatchTitle): restart daemon to load the bundled GraphQL schema. \(rawDescription(for: error))" : error.localizedDescription
  }

  nonisolated static func isSchemaMismatchDescription(_ description: String?) -> Bool {
    guard let description else { return false }
    return description.contains(schemaMismatchTitle) || isSchemaMismatchMessage(description)
  }

  nonisolated private static func isSchemaMismatch(_ error: Error) -> Bool {
    guard case .graphqlErrors(let messages) = error as? P031GraphQLReadBoundaryError else { return false }
    return messages.contains(where: isSchemaMismatchMessage)
  }

  nonisolated private static func isSchemaMismatchMessage(_ message: String) -> Bool {
    let lower = message.lowercased()
    return (lower.contains("unknown field") || lower.contains("cannot query field")) && (lower.contains("gql") || lower.contains("type"))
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
  private(set) var lastCheckedAt: Date?, reason: String?
}

enum P031FreshnessEvent: Equatable, Sendable {
  case refreshStarted(at: Date), serverStateReceived(P031FreshnessState, checkedAt: Date, reason: String?)
  case refreshCompletedWithoutNewProjection(checkedAt: Date, reason: String?), refreshFailed(checkedAt: Date, reason: String)
}

enum WorkflowFreshnessReducer {
  nonisolated static func reduce(_ snapshot: P031FreshnessSnapshot, event: P031FreshnessEvent) -> P031FreshnessSnapshot {
    switch event {
    case .refreshStarted(let at): P031FreshnessSnapshot(state: .refreshing, lastCheckedAt: at, reason: snapshot.reason)
    case .serverStateReceived(let state, let at, let reason): P031FreshnessSnapshot(state: state, lastCheckedAt: at, reason: reason)
    case .refreshCompletedWithoutNewProjection(let at, let reason): P031FreshnessSnapshot(state: snapshot.state, lastCheckedAt: at, reason: reason)
    case .refreshFailed(let at, let reason): P031FreshnessSnapshot(state: .unavailable, lastCheckedAt: at, reason: reason)
    }
  }
}

enum P031ReadRefreshSurface: Equatable, Sendable {
  case runsHome, runDetail, stageDetail, stages, approvalsQueue, artifacts, reportMetadata, daemonLifecycle, visibleSurface
}

enum P031ReadRefreshPresenter {
  nonisolated static func feedbackText(for surface: P031ReadRefreshSurface) -> String {
    switch surface {
    case .runsHome, .runDetail, .visibleSurface: "Checking latest data"
    case .stageDetail: "Updating stage"
    case .stages: "Updating stages"
    case .approvalsQueue: "Updating approvals"
    case .artifacts: "Refreshing artifacts"
    case .reportMetadata: "Refreshing reports"
    case .daemonLifecycle: "Checking daemon status"
    }
  }
}

enum P031FreshnessAggregator {
  nonisolated static func mostConservativeState(from states: [P031FreshnessState]) -> P031FreshnessState? {
    ([.unauthorized, .unavailable, .stale, .projectionLag, .refreshing, .live] as [P031FreshnessState]).first(where: states.contains)
  }
}

struct P031ApprovalReadModel: Decodable, Equatable, Sendable {
  let id: String, runID: String, stageID: String, decision: String?
  let freshnessState: P031FreshnessState, disabledReasonCode: P031DisabledReasonCode?
  let writePathState: P031WritePathState, diagnosticID: String?, serverDebugDetail: String?
  private(set) var availableActions: [String] = [], disabledReason: String?
  private(set) var presentationContract: String?, requestVersion: Int?, bundleSHA256: String?
  private(set) var humanFileVersionID: String?, presentationState: String?

  enum CodingKeys: String, CodingKey {
    case id, runID = "runId", stageID = "stageId", decision, freshnessState, disabledReasonCode
    case writePathState, diagnosticID = "diagnosticId", serverDebugDetail, availableActions, disabledReason
    case presentationContract, requestVersion, bundleSHA256 = "bundleSha256", humanFileVersionID = "humanFileVersionId", presentationState
  }

  nonisolated var canApprove: Bool { !requiresVerifiedMaterial && isActionableDecision && availableActions.contains("approve") && writePathState == .available }
  nonisolated var canReject: Bool { !requiresVerifiedMaterial && isActionableDecision && availableActions.contains("reject") && writePathState == .available }
  /// Such a request is decided only from its opened and verified material, never inline.
  nonisolated var requiresVerifiedMaterial: Bool { presentationContract.map { $0 != "legacy" } ?? false }
  nonisolated var presentationContext: P116ApprovalContext? {
    guard presentationContract == "immutable_v1", presentationState == "ready", let requestVersion, requestVersion > 0,
          let bundleSHA256, P116VerifiedMaterial.validHash(bundleSHA256), let humanFileVersionID else { return nil }
    return P116ApprovalContext(approvalID: id, runID: runID, requestVersion: requestVersion, bundleSHA256: bundleSHA256, materialVersionID: humanFileVersionID)
  }
  private nonisolated var isActionableDecision: Bool { decision == nil || decision == "pending" || decision == "requested" }
}

extension P031ApprovalReadModel {
  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    id = try c.decode(String.self, forKey: .id); runID = try c.decode(String.self, forKey: .runID)
    stageID = try c.decode(String.self, forKey: .stageID); decision = try c.decodeIfPresent(String.self, forKey: .decision)
    freshnessState = try c.decode(P031FreshnessState.self, forKey: .freshnessState)
    disabledReasonCode = try c.decodeIfPresent(P031DisabledReasonCode.self, forKey: .disabledReasonCode)
    writePathState = try c.decode(P031WritePathState.self, forKey: .writePathState)
    diagnosticID = try c.decodeIfPresent(String.self, forKey: .diagnosticID)
    serverDebugDetail = try c.decodeIfPresent(String.self, forKey: .serverDebugDetail)
    availableActions = try c.decodeIfPresent([String].self, forKey: .availableActions) ?? []
    disabledReason = try c.decodeIfPresent(String.self, forKey: .disabledReason)
    presentationContract = try c.decodeIfPresent(String.self, forKey: .presentationContract)
    requestVersion = try c.decodeIfPresent(Int.self, forKey: .requestVersion)
    bundleSHA256 = try c.decodeIfPresent(String.self, forKey: .bundleSHA256)
    humanFileVersionID = try c.decodeIfPresent(String.self, forKey: .humanFileVersionID)
    presentationState = try c.decodeIfPresent(String.self, forKey: .presentationState)
  }
}

struct P031ReportMetadataReadModel: Decodable, Equatable, Sendable {
  let id: String, name: String?, format: String?, reportKind: String?, reportVersion: Int?
  let freshnessState: P031FreshnessState, payloadAvailabilityState: P031PayloadAvailabilityState
  let payloadUnavailableReasonCode: P031PayloadUnavailableReasonCode?, diagnosticID: String?, serverDebugDetail: String?

  nonisolated var isReportMetadata: Bool { P031ThinPresentationFormatting.isReportMetadata(format: format, reportKind: reportKind) }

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
  nonisolated static func known(value: String) -> P088PublicEnumReadback { .init(value: value, raw: value, known: true) }
}

struct P088ImplementationCompletionTextCaptureReadModel: Decodable, Equatable, Sendable {
  let promptKind: String, turnIndex: Int, terminalResponseStatus: String?, completionTextStatus: String
  let completionTextCaptureSource: String?, completionTextRawByteLimit: Int?, completionTextCapturedByteCount: Int?
  let completionTextTruncated: Bool, extractionInputTruncated: Bool, extractionInputSha256: String?
  let redactedTextArtifactPath: String?, textAbsenceReason: String?, createdAt: String?
}

struct P088ImplementationCompletionReadModel: Decodable, Equatable, Sendable {
  let status: P088PublicEnumReadback, failureClass: String?, workChangeKind: String?, activationSource: String?
  let ingestionBoundaryFailure: P088PublicEnumReadback, completionTurnAttempted: Bool, completionTurnResult: P088PublicEnumReadback
  let terminalResponseStatus: String?, completionTextCaptures: [P088ImplementationCompletionTextCaptureReadModel]
  let freshRequiredOutputCount: Int, staleRequiredOutputCount: Int, missingRequiredOutputCount: Int, controlPlaneOutputCount: Int
  let receiptArtifactPath: String?, failedStageEvidencePath: String?, nextOperatorAction: P088PublicEnumReadback
}

enum P088ImplementationCompletionVisualState: Equatable, Sendable { case neutral, positive, warning, blocking }

struct P088ImplementationCompletionPresentation: Equatable, Sendable {
  let compactSignalLabel: String, statusLabel: String, failureClassLabel: String?, workChangeKindLabel: String?
  let outputFreshnessLabel: String, primaryEvidencePath: String?, evidencePathLabel: String?, nextOperatorActionLabel: String
  let diagnosticRows: [String], copyItems: [P031DiagnosticCopyItem], accessibilityLabel: String, visualState: P088ImplementationCompletionVisualState
}

enum P088ImplementationCompletionPresenter {
  nonisolated static func presentationIfPresent(for readback: P088ImplementationCompletionReadModel?) -> P088ImplementationCompletionPresentation? {
    guard let readback, readback.status.value != "not_attempted" else { return nil }
    return presentation(for: readback)
  }

  nonisolated static func presentation(for readback: P088ImplementationCompletionReadModel) -> P088ImplementationCompletionPresentation {
    let trim = P031ThinPresentationFormatting.trimmed
    let statusLabel = P031ThinPresentationFormatting.titleCase(readback.status.value)
    let compactSignalLabel = "Implementation Completion: \(statusLabel)"
    let failureClassLabel = trim(readback.failureClass).map { "Failure class: \($0)" }
    let workChangeKindLabel = trim(readback.workChangeKind).map { "Work change: \($0)" }
    let outputFreshness = "\(readback.freshRequiredOutputCount) fresh, \(readback.staleRequiredOutputCount) stale, \(readback.missingRequiredOutputCount) missing, \(readback.controlPlaneOutputCount) control-plane"
    let evidencePath = trim(readback.receiptArtifactPath) ?? trim(readback.failedStageEvidencePath)
    let evidencePathLabel = evidencePath.map { "Evidence: \($0)" }
    let nextOperatorActionLabel = "Next: \(P031ThinPresentationFormatting.titleCase(readback.nextOperatorAction.value))"
    let capturedCount = readback.completionTextCaptures.filter { $0.completionTextStatus == "captured" }.count
    let absentCount = readback.completionTextCaptures.count - capturedCount

    let diagnosticRows = [
      failureClassLabel, workChangeKindLabel,
      trim(readback.activationSource).map { "Activation: \($0)" },
      "Ingestion boundary: \(readback.ingestionBoundaryFailure.value)",
      "Completion turn: \(readback.completionTurnAttempted ? "attempted" : "not attempted") / \(readback.completionTurnResult.value)",
      trim(readback.terminalResponseStatus).map { "Terminal response: \($0)" },
      "Outputs: \(outputFreshness)",
      "Capture: \(capturedCount) captured, \(absentCount) absent",
      evidencePathLabel, nextOperatorActionLabel,
    ].compactMap { $0 }

    let copyItems = [
      readback.receiptArtifactPath.map { P031DiagnosticCopyItem(label: "Receipt path", value: $0) },
      readback.failedStageEvidencePath.map { P031DiagnosticCopyItem(label: "Failed-stage evidence path", value: $0) },
    ].compactMap { $0 }

    return P088ImplementationCompletionPresentation(
      compactSignalLabel: compactSignalLabel, statusLabel: statusLabel,
      failureClassLabel: failureClassLabel, workChangeKindLabel: workChangeKindLabel,
      outputFreshnessLabel: "Outputs: \(outputFreshness)", primaryEvidencePath: evidencePath,
      evidencePathLabel: evidencePathLabel, nextOperatorActionLabel: nextOperatorActionLabel,
      diagnosticRows: diagnosticRows, copyItems: copyItems,
      accessibilityLabel: [compactSignalLabel, failureClassLabel, workChangeKindLabel, "Outputs: \(outputFreshness)", evidencePathLabel, nextOperatorActionLabel].compactMap { $0 }.joined(separator: ", "),
      visualState: visualState(for: readback.status.value)
    )
  }

  private nonisolated static func visualState(for status: String) -> P088ImplementationCompletionVisualState {
    switch status {
    case "succeeded", "not_attempted": .positive
    case "partial_evidence", "repair_succeeded": .warning
    case "failed", "repair_failed": .blocking
    default: .neutral
    }
  }
}

enum P078SideEffectReadbackVisualState: Equatable, Sendable { case neutral, blocking }

struct P078SideEffectReadbackPresentation: Equatable, Sendable {
  let compactSignalLabel, statusLabel, nextOperatorActionLabel: String
  let diagnosticRows: [String]
  let copyItems: [P031DiagnosticCopyItem]
  let accessibilityLabel: String
  let visualState: P078SideEffectReadbackVisualState
}

enum P078SideEffectReadbackPresenter {
  nonisolated static func presentationIfPresent(for readback: SideEffectReadbackSummary?) -> P078SideEffectReadbackPresentation? {
    guard let readback, readback.blocked || readback.unresolvedCount > 0 else { return nil }
    return presentation(for: readback)
  }

  nonisolated static func presentation(for readback: SideEffectReadbackSummary) -> P078SideEffectReadbackPresentation {
    let first = readback.effects.first
    let action = first?.operatorNextAction ?? "effects.inspect"
    let compact = "Release Side Effects: \(readback.unresolvedCount) unresolved"
    return P078SideEffectReadbackPresentation(
      compactSignalLabel: compact,
      statusLabel: readback.blocked ? "Release blocked" : "Release side effects clear",
      nextOperatorActionLabel: "Next: \(action)",
      diagnosticRows: readback.effects.flatMap { e in
        ["\(e.effectKind): \(e.status)", "Blocked: \(e.blockedReason)", "Next: \(e.operatorNextAction)", e.reportPath.map { "Evidence: \($0)" }].compactMap { $0 }
      },
      copyItems: readback.effects.flatMap { e in
        [P031DiagnosticCopyItem(label: "Effect ID", value: e.id), e.reportPath.map { P031DiagnosticCopyItem(label: "Evidence path", value: $0) }].compactMap { $0 }
      },
      accessibilityLabel: [compact, first?.blockedReason, "Next: \(action)"].compactMap { $0 }.joined(separator: ", "),
      visualState: readback.blocked ? .blocking : .neutral
    )
  }
}

struct P031RunRowReadModel: Decodable, Equatable, Sendable {
  let id: String, status: String
  private(set) var ideaID: String?, ideaTitle: String?, projectKey: String?
  let workflowTitle: String
  private(set) var workflowID: String?, workflowSnapshotHash: String?, catalogSnapshotHash: String?
  let freshnessState: P031FreshnessState, totalStages: Int?, completedStages: Int?, failedStages: Int?, pendingApprovals: Int?
  private(set) var closeoutReadinessSummary: P077CloseoutReadinessSummaryReadModel?, rolloutDecisionSummary: RolloutDecisionSummary?
  private(set) var implementationCompletion: P088ImplementationCompletionReadModel?, sideEffectReadback: SideEffectReadbackSummary?

  enum CodingKeys: String, CodingKey {
    case id, status, ideaID = "ideaId", ideaTitle, projectKey, workflowTitle, workflowID = "workflowId"
    case workflowSnapshotHash, catalogSnapshotHash, freshnessState
    case totalStages, completedStages, failedStages, pendingApprovals
    case implementationCompletion, implementationCloseoutReadinessSummary, closeoutReadinessSummaryJson
    case rolloutDecisionSummary = "rolloutContractReadbackJson"
    case sideEffectReadback = "sideEffectReadbackJson"
  }

  nonisolated func withIdeaTitle(_ title: String?) -> P031RunRowReadModel { var copy = self; copy.ideaTitle = title ?? ideaTitle; return copy }
  nonisolated var lane: P036RunLane { P036RunLane.classify(rawStatus: status, pendingApprovals: pendingApprovals ?? 0) }
}

extension P031RunRowReadModel {
  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    self.init(
      id: try c.decode(String.self, forKey: .id), status: try c.decode(String.self, forKey: .status),
      ideaID: try c.decodeIfPresent(String.self, forKey: .ideaID), ideaTitle: try c.decodeIfPresent(String.self, forKey: .ideaTitle),
      projectKey: try c.decodeIfPresent(String.self, forKey: .projectKey), workflowTitle: try c.decode(String.self, forKey: .workflowTitle),
      workflowID: try c.decodeIfPresent(String.self, forKey: .workflowID), workflowSnapshotHash: try c.decodeIfPresent(String.self, forKey: .workflowSnapshotHash),
      catalogSnapshotHash: try c.decodeIfPresent(String.self, forKey: .catalogSnapshotHash), freshnessState: try c.decode(P031FreshnessState.self, forKey: .freshnessState),
      totalStages: try c.decodeIfPresent(Int.self, forKey: .totalStages), completedStages: try c.decodeIfPresent(Int.self, forKey: .completedStages),
      failedStages: try c.decodeIfPresent(Int.self, forKey: .failedStages), pendingApprovals: try c.decodeIfPresent(Int.self, forKey: .pendingApprovals),
      closeoutReadinessSummary: try c.decodeIfPresent(P077CloseoutReadinessSummaryReadModel.self, forKey: .implementationCloseoutReadinessSummary)
        ?? c.decodeIfPresent(P077CloseoutReadinessSummaryReadModel.self, forKey: .closeoutReadinessSummaryJson),
      rolloutDecisionSummary: try c.decodeRolloutDecisionIfRecorded(forKey: .rolloutDecisionSummary),
      implementationCompletion: try c.decodeIfPresent(P088ImplementationCompletionReadModel.self, forKey: .implementationCompletion),
      sideEffectReadback: try c.decodeIfPresent(SideEffectReadbackSummary.self, forKey: .sideEffectReadback)
    )
  }
}

struct P031IdeaReadModel: Decodable, Equatable, Sendable {
  let id: String, title: String
  private(set) var body: String?, workspaceRootPath: String?, projectKey: String?, status: String?, createdAt: String?, archivedAt: String?
}

struct P031RunStatusChangedReadModel: Decodable, Equatable, Sendable {
  let id: String, status: String, freshnessState: P031FreshnessState, projectionUpdatedAt: String?, projectionLag: Bool?
}

struct P031RuntimeTimelineEventReadModel: Decodable, Equatable, Sendable {
  private(set) var id: String?
  let runID: String, stageID: String, agentID: String, provider: String, eventKind: String
  private(set) var title: String?, detail: String?, surfaceLabel: String?, sessionGenerationID: String?
  let timestamp: String
  private(set) var rawDetail: String?, rawDetailBytes: Int?, rawDetailTruncated: Bool?, rawDetailHandle: String?, rawDetailDigest: String?
  private(set) var fullRawAvailable: Bool?, detailDigest: String?, detailCharCount: Int?, chunkCount: Int?
  private(set) var isStreaming: Bool?, isTerminal: Bool?, stateLabel: String?, terminalOutcome: String?, gapDetected: Bool?, requiresFullRefetch: Bool?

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
  let status: P031TimelineRawDetailStatus, rawDetail: String?, rawDetailBytes: Int?, rawDetailDigest: String?, errorReason: P031TimelineRawDetailErrorReason?
}

enum P031DaemonLifecycleState: String, CaseIterable, Equatable, Sendable {
  case notStarted = "not_started", starting, ready, degraded, restarting, failed, shutdown
}

struct P031DaemonStatusReadModel: Equatable, Sendable {
  let state: P031DaemonLifecycleState, schemaVersion: Int?, binarySchemaVersion: Int?, buildSHA: String?
  let startedAt: String?, lastStateChangeAt: String?, restartCountSinceBoot: Int?, pid: Int?, rawJSON: String
}

enum P077CloseoutReadinessStatus: String, Equatable, Sendable, Decodable {
  case ready, readyWithRisks = "ready_with_risks", handoffRequired = "handoff_required"
  case notReady = "not_ready", blocked, invalid, unknown
}

struct P077CloseoutReadinessSummaryReadModel: Decodable, Equatable, Sendable {
  let runID: String, stageID: String, readinessStatus: P077CloseoutReadinessStatus, readinessDecision: String
  let readinessGenerationID: String, readinessMode: String, gateStatus: String, gateGenerationID: String
  let auditStatus: String?, diagnosticReason: String?, primaryUnblock: String?
  let codeBlockerCount: Int, handoffCount: Int, handoffOwner: String?, riskSettlementRequired: Bool, acceptedRiskCount: Int
  let fingerprintHash: String?, summary: String?, synthesizedAt: String?, isApplicable: Bool

  nonisolated var generationDisplayID: String { readinessGenerationID.isEmpty ? "none" : String(readinessGenerationID.prefix(8)) }
  nonisolated var hasGenerationID: Bool { P031ThinPresentationFormatting.trimmed(readinessGenerationID) != nil }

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

nonisolated struct P031FlexibleCodingKey: CodingKey {
  let stringValue: String, intValue: Int?
  init?(stringValue: String) { self.stringValue = stringValue; intValue = nil }
  init?(intValue: Int) { stringValue = String(intValue); self.intValue = intValue }
  init(_ raw: String) { self.stringValue = raw; intValue = nil }
}

extension KeyedDecodingContainer where Key == P031FlexibleCodingKey {
  nonisolated private func firstKey(in keys: [String]) -> P031FlexibleCodingKey? {
    keys.lazy.map(P031FlexibleCodingKey.init).first(where: contains)
  }

  nonisolated func decodeFlexible<Value: Decodable>(_ type: Value.Type, keys: [String]) throws -> Value {
    if let ck = firstKey(in: keys) { return try decode(type, forKey: ck) }
    throw DecodingError.keyNotFound(
      P031FlexibleCodingKey(keys.first ?? "<empty>"),
      DecodingError.Context(codingPath: codingPath, debugDescription: "Missing any of keys: \(keys.joined(separator: ", "))")
    )
  }

  nonisolated func decodeFlexibleIfPresent<Value: Decodable>(_ type: Value.Type, keys: [String]) throws -> Value? {
    guard let ck = firstKey(in: keys) else { return nil }
    return try decodeIfPresent(type, forKey: ck)
  }
}

struct P031StageReadModel: Decodable, Equatable, Sendable {
  let id: String, runID: String, stageID: String, label: String, status: String, iteration: Int?, attemptNumber: Int?
  private(set) var startedAt: String?, completedAt: String?
  let settlementKind: String?, hasArtifacts: Bool?, hasPendingApproval: Bool?, hasValidationFailure: Bool?
  let projectionPresent: Bool, projectionUpdatedAt: String?, projectionLag: Bool, freshnessState: P031FreshnessState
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
      id: try c.decode(String.self, forKey: .id), runID: try c.decode(String.self, forKey: .runID),
      stageID: try c.decode(String.self, forKey: .stageID), label: try c.decode(String.self, forKey: .label),
      status: try c.decode(String.self, forKey: .status), iteration: try c.decodeIfPresent(Int.self, forKey: .iteration),
      attemptNumber: try c.decodeIfPresent(Int.self, forKey: .attemptNumber), startedAt: try c.decodeIfPresent(String.self, forKey: .startedAt),
      completedAt: try c.decodeIfPresent(String.self, forKey: .completedAt), settlementKind: try c.decodeIfPresent(String.self, forKey: .settlementKind),
      hasArtifacts: try c.decodeIfPresent(Bool.self, forKey: .hasArtifacts), hasPendingApproval: try c.decodeIfPresent(Bool.self, forKey: .hasPendingApproval),
      hasValidationFailure: try c.decodeIfPresent(Bool.self, forKey: .hasValidationFailure), projectionPresent: try c.decode(Bool.self, forKey: .projectionPresent),
      projectionUpdatedAt: try c.decodeIfPresent(String.self, forKey: .projectionUpdatedAt), projectionLag: try c.decode(Bool.self, forKey: .projectionLag),
      freshnessState: try c.decode(P031FreshnessState.self, forKey: .freshnessState),
      executions: try c.decodeIfPresent([P031StageAgentExecutionReadModel].self, forKey: .executions) ?? []
    )
  }
}

struct P031StageAgentExecutionReadModel: Decodable, Equatable, Sendable {
  let id: String
  private(set) var agentID: String?, status: String?, outputContractRepair: OutputContractRepairEvidence?
  enum CodingKeys: String, CodingKey { case id, agentID = "agentId", status, outputContractRepair = "output_contract_repair" }
}

struct P031ArtifactReadModel: Decodable, Equatable, Sendable {
  let id: String, runID: String, stageID: String
  private(set) var sourceStageExecutionID: String?, sourceAgentExecutionID: String?, createdAt: String?, agentID: String?
  let name: String, contractID: String, format: String
  private(set) var isPinned: Bool?, reportKind: String?, reportVersion: Int?, outputSettlement: String?, sourceGenerationVerified: Bool?
  let freshnessState: P031FreshnessState, payloadAvailabilityState: P031PayloadAvailabilityState
  private(set) var payloadUnavailableReasonCode: P031PayloadUnavailableReasonCode?, payloadText: String?, diagnosticID: String?, serverDebugDetail: String?

  nonisolated var isReportMetadata: Bool { P031ThinPresentationFormatting.isReportMetadata(format: format, reportKind: reportKind) }
  nonisolated var detailSubtitle: String { [contractID, format, agentID].compactMap(P031ThinPresentationFormatting.trimmed).joined(separator: " / ") }

  nonisolated var reportMetadataReadModel: P031ReportMetadataReadModel {
    P031ReportMetadataReadModel(
      id: id, name: name, format: format, reportKind: reportKind, reportVersion: reportVersion,
      freshnessState: freshnessState, payloadAvailabilityState: payloadAvailabilityState,
      payloadUnavailableReasonCode: payloadUnavailableReasonCode, diagnosticID: diagnosticID, serverDebugDetail: serverDebugDetail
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
  let id: String, stageExecutionID: String, agentID: String
  private(set) var agentTitle: String?
  let provider: String
  private(set) var model: String?
  let status: String
  private(set) var startedAt: String?, completedAt: String?, stageLabel: String?, taskLabel: String?, lastEventAt: String?
  private(set) var eventCount: Int?, selectionOrder: Int?, selectionUnavailableReason: String?, sessionLineageID: String?, sessionGenerationID: String?

  enum CodingKeys: String, CodingKey {
    case id, stageExecutionID = "stageExecutionId", agentID = "agentId", agentTitle, provider, model
    case status, startedAt, completedAt, stageLabel, taskLabel, lastEventAt, eventCount
    case selectionOrder, selectionUnavailableReason
    case sessionLineageID = "sessionLineageId", sessionGenerationID = "sessionGenerationId"
  }
}

struct P031RunStageTopologyOccurrenceReadModel: Decodable, Equatable, Sendable {
  let agentID: String, agentTitle: String, taskName: String, status: String, provider: String, model: String?, effort: String?, executionCount: Int
  enum CodingKeys: String, CodingKey { case agentID = "agentId", agentTitle, taskName, status, provider, model, effort, executionCount }
}

struct P031RunStageTopologyTransitionReadModel: Decodable, Equatable, Sendable {
  let toStageID: String, toLabel: String?, detail: String?
  enum CodingKeys: String, CodingKey { case toStageID = "toStageId", toLabel, detail }
}

struct P031RunStageTopologyReadModel: Decodable, Equatable, Sendable {
  let stageID: String, label: String, order: Int, ownerAgentID: String, ownerAgentTitle: String, status: String, isCurrent: Bool
  let iteration: Int?, attemptNumber: Int?, startedAt: String?, completedAt: String?, approvalRequired: Bool
  let artifactCount: Int, communicationCount: Int
  let occurrences: [P031RunStageTopologyOccurrenceReadModel], transitions: [P031RunStageTopologyTransitionReadModel]

  enum CodingKeys: String, CodingKey {
    case stageID = "stageId", label, order, ownerAgentID = "ownerAgentId", ownerAgentTitle
    case status, isCurrent, iteration, attemptNumber, startedAt, completedAt
    case approvalRequired, artifactCount, communicationCount, occurrences, transitions
  }
}

struct P031RunDetailReadModel: Decodable, Equatable, Sendable {
  let run: P031RunRowReadModel?
  private(set) var idea: P031IdeaReadModel?
  let stages: [P031StageReadModel], artifacts: [P031ArtifactReadModel]
  private(set) var approvalInbox: [P031ApprovalReadModel] = [], activeAgentExecutions: [P031ActiveAgentExecutionReadModel] = []
  private(set) var runStageTopology: [P031RunStageTopologyReadModel] = [], continuations: [P086ContinuationRecordReadModel] = []
  private(set) var continuationMetricsSummary: P086ContinuationMetricsSummaryReadModel?, runEscalationReadback: P058EscalationRunReadbackReadModel?

  nonisolated var freshnessStates: [P031FreshnessState] {
    [run?.freshnessState].compactMap { $0 } + stages.map(\.freshnessState) + artifacts.map(\.freshnessState)
      + approvalInbox.map(\.freshnessState) + continuations.map(\.freshnessState)
  }

  nonisolated var ordinaryArtifacts: [P031ArtifactReadModel] { artifacts.filter { !$0.isReportMetadata } }
  nonisolated var reportMetadata: [P031ReportMetadataReadModel] { artifacts.filter(\.isReportMetadata).map(\.reportMetadataReadModel) }
  nonisolated var approvalsForRun: [P031ApprovalReadModel] { run.map { r in approvalInbox.filter { $0.runID == r.id } } ?? [] }

  nonisolated func with(run: P031RunRowReadModel?, idea: P031IdeaReadModel?) -> P031RunDetailReadModel {
    P031RunDetailReadModel(
      run: run, idea: idea, stages: stages, artifacts: artifacts, approvalInbox: approvalInbox,
      activeAgentExecutions: activeAgentExecutions, runStageTopology: runStageTopology,
      continuations: continuations, continuationMetricsSummary: continuationMetricsSummary, runEscalationReadback: runEscalationReadback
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
  let id: String, runID: String, stageExecutionID: String, agentExecutionID: String
  let modeRaw: String, modeDisplay: String, triggerKindRaw: String, triggerKindDisplay: String
  let statusRaw: String, statusDisplay: String, isTerminal: Bool, failureReason: String?, reconciliationStatus: String?
  let requestFingerprintSHA256: String, canonicalRequestArtifactID: String?, attachReceiptArtifactID: String?
  let evidenceBundleArtifactID: String?, worktreeReadbackArtifactID: String?, continuationReportArtifactID: String?
  let responseFingerprintSHA256: String?, responseArtifactID: String?, resultOrNoProgressArtifactID: String?
  let conflictCount: Int, createdAt: String, updatedAt: String, freshnessState: P031FreshnessState, projectionLagMS: Int?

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
  let runID: String, admissionTotal: Int, acceptedTotal: Int, rejectedTotal: Int, replayTotal: Int, successTotal: Int
  let noProgressTotal: Int, failedTotal: Int, cancelledTotal: Int, freshSessionAvoidedTotal: Int, leadAutoTotal: Int
  let operatorMCPTotal: Int, changedFilesTotal: Int, testsOrGatesTotal: Int, terminalTotal: Int, usefulProgressTotal: Int
  let usefulProgressRate: Double, noProgressRate: Double, testsPassedAfterContinuationTotal: Int
  let followupValidationTotal: Int, followupValidationSuccessTotal: Int, followupValidationSuccessRate: Double
  let leadAutoSuccessTotal: Int, leadAutoSuccessRate: Double, operatorMCPSuccessTotal: Int, operatorMCPSuccessRate: Double
  let timeSavedSecondsTotal: Int, timeSavedSampleCount: Int, averageTimeSavedSeconds: Double
  let providerSessionBudgetInputTokensTotal: Int, providerSessionBudgetOutputTokensTotal: Int
  let providerSessionBudgetCachedInputTokensTotal: Int, providerSessionBudgetCostCentsTotal: Int
  let providerSessionResurrectionAttachSuccessTotal: Int, providerSessionResurrectionAttachFailureTotal: Int
  let providerSessionResurrectionPromptSentTotal: Int, orphanReapAttemptedTotal: Int, orphanReapVerifiedTotal: Int, resurrectionUnsupportedTotal: Int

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
  let runID: String, chains: [EscalationChainStateDTO], chainsTruncated: Bool, chainsTotal: Int
  let pausedChainCount: Int, hasActiveEscalation: Bool, dominantPauseReasonRaw: String?

  enum CodingKeys: String, CodingKey {
    case runID = "runId", chains, chainsTruncated, chainsTotal
    case pausedChainCount, hasActiveEscalation, dominantPauseReasonRaw
  }
}

struct P031StageDetailReadModel: Decodable, Equatable, Sendable {
  let stage: P031StageReadModel?
  nonisolated var freshnessStates: [P031FreshnessState] { [stage?.freshnessState].compactMap { $0 } }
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
  func fetchHumanFile(versionID: String) async throws -> P117HumanFile?
  /// The saved version of one approval. `nil` while it has none to open.
  func fetchApprovalMaterialVersion(approvalID: String) async throws -> String?
  func fetchReportMetadata(runID: String) async throws -> [P031ReportMetadataReadModel]
  func fetchDaemonStatus() async throws -> P031DaemonStatusReadModel
  nonisolated func subscribeToRunStatus(runID: String) throws -> AsyncThrowingStream<P031RunStatusChangedReadModel, Error>
  nonisolated func subscribeToRunStatusChanges(runID: String?) throws -> AsyncThrowingStream<P031RunStatusChangedReadModel, Error>
  nonisolated func subscribeToRuntimeTimeline(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineEventReadModel, Error>
  nonisolated func subscribeToRuntimeTimelineStream(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineStreamItem, Error>
  nonisolated func subscribeToDaemonStatus() throws -> AsyncThrowingStream<P031DaemonStatusReadModel, Error>
}
extension P031WorkflowReadStore {
  func fetchHumanFile(versionID: String) async throws -> P117HumanFile? {
    throw P031GraphQLReadBoundaryError.missingData("P117HumanFile")
  }
  func fetchApprovalMaterialVersion(approvalID: String) async throws -> String? { nil }
}


enum P031RuntimeTimelineStreamItem: Sendable { case ready, event(P031RuntimeTimelineEventPresentation) }

struct P031GraphQLDocumentSet: Equatable, Sendable {
  let ideas: String, runsHome: String, runDetail: String, stageDetail: String, stages: String
  let approvalInbox: String, artifacts: String, artifactPayload: String, timelineRawDetail: String
  let humanFile: String, approvalMaterial: String
  let reportMetadata: String, daemonStatus: String, ideaTitle: String
  let runStatusChanged: String, runtimeStatusChanged: String, daemonStatusChanged: String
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
    presentationContract requestVersion bundleSha256 humanFileVersionId presentationState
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
    "mutation P072ApproveApproval($approvalId: ID!, $requestId: String!, $requestVersion: Int, $bundleSha256: String, $comment: String) { approveApproval(approvalId: $approvalId, requestId: $requestId, requestVersion: $requestVersion, bundleSha256: $bundleSha256, comment: $comment) { approval { \(approvalFields) } journalId conflictResultCode } }"

  static let rejectApproval =
    "mutation P072RejectApproval($approvalId: ID!, $reason: String!, $requestId: String!, $requestVersion: Int, $bundleSha256: String) { rejectApproval(approvalId: $approvalId, reason: $reason, requestId: $requestId, requestVersion: $requestVersion, bundleSha256: $bundleSha256) { approval { \(approvalFields) } journalId conflictResultCode } }"

  nonisolated static let artifacts =
    "query P031Artifacts($runId: ID!) { artifacts(runId: $runId) { id runId stageId sourceStageExecutionId sourceAgentExecutionId \(artifactMetadataFields) diagnosticId serverDebugDetail } }"

  nonisolated static let artifactPayload =
    "query P031ArtifactPayload($artifactId: ID!) { artifact(id: $artifactId) { id runId stageId sourceStageExecutionId sourceAgentExecutionId \(artifactMetadataFields) payloadText diagnosticId serverDebugDetail } }"

  nonisolated static let timelineRawDetail =
    "query P031TimelineRawDetail($handle: ID!) { timelineRawDetail(handle: $handle) { status rawDetail rawDetailBytes rawDetailDigest errorReason } }"

  nonisolated static let approvalMaterial =
    "query P117ApprovalMaterial($approvalId: ID!) { approval(approvalId: $approvalId) { humanFileVersionId } }"

  nonisolated static let humanFile = """
    query P117HumanFile($versionId: ID!) {
      humanFile(versionId: $versionId) {
        versionId
        title
        publishedAt
        approvalId
        mimeType
        sha256
        byteLength
        contentText
        components {
          componentId
          title
          mimeType
          sha256
          byteLength
          streamUrl
        }
      }
    }
    """

  nonisolated static let reportMetadata =
    "query P031ReportMetadata($runId: ID!) { reportMetadata(runId: $runId) { id name format reportKind reportVersion freshnessState payloadAvailabilityState payloadUnavailableReasonCode diagnosticId serverDebugDetail } }"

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
    timelineRawDetail: timelineRawDetail, humanFile: humanFile, approvalMaterial: approvalMaterial,
    reportMetadata: reportMetadata, daemonStatus: daemonStatus,
    ideaTitle: ideaTitle, runStatusChanged: runStatusChanged, runtimeStatusChanged: runtimeStatusChanged,
    daemonStatusChanged: daemonStatusChanged
  )
}

struct P031GraphQLWorkflowReadStore<ReadTransport: P031GraphQLReadTransport, SubscriptionTransport: P031GraphQLSubscriptionTransport>: P031WorkflowReadStore {
  private let readClient: P031GraphQLReadClient<ReadTransport>
  private let subscriptionClient: P031GraphQLSubscriptionClient<SubscriptionTransport>
  private let documents: P031GraphQLDocumentSet

  nonisolated init(readTransport: ReadTransport, subscriptionTransport: SubscriptionTransport, documents: P031GraphQLDocumentSet = P031GraphQLDocuments.defaultSet) {
    self.readClient = P031GraphQLReadClient(transport: readTransport)
    self.subscriptionClient = P031GraphQLSubscriptionClient(transport: subscriptionTransport)
    self.documents = documents
  }

  func fetchIdeas(includeArchived: Bool = false) async throws -> [P031IdeaReadModel] {
    try await readClient.executeField([P031IdeaReadModel].self, field: "ideas", operationName: "P031Ideas", document: documents.ideas, variables: ["includeArchived": .bool(includeArchived)])
  }

  func fetchRuns() async throws -> [P031RunRowReadModel] {
    await enrichRunsWithIdeaTitles(try await readClient.executeField([P031RunRowReadModel].self, field: "runs", operationName: "P031RunsHome", document: documents.runsHome))
  }

  func fetchRunDetail(runID: String) async throws -> P031RunDetailReadModel {
    let detail = try await readClient.execute(P031RunDetailReadModel.self, operationName: "P031RunDetail", document: documents.runDetail, variables: ["runId": .string(runID)])
    guard let run = detail.run, let ideaID = run.ideaID, run.ideaTitle == nil, let ideaTitle = await fetchIdeaTitle(ideaID: ideaID) else { return detail }
    return detail.with(run: run.withIdeaTitle(ideaTitle), idea: detail.idea)
  }

  func fetchIdea(id: String) async throws -> P031IdeaReadModel? {
    try await readClient.executeOptionalField(P031IdeaReadModel.self, field: "idea", operationName: "P031IdeaTitle", document: documents.ideaTitle, variables: ["ideaId": .string(id)])
  }

  func fetchStageDetail(stageExecutionID: String) async throws -> P031StageDetailReadModel {
    try await readClient.execute(P031StageDetailReadModel.self, operationName: "P031StageDetail", document: documents.stageDetail, variables: ["stageExecutionId": .string(stageExecutionID)])
  }

  func fetchStages(runID: String) async throws -> [P031StageReadModel] {
    try await readClient.executeField([P031StageReadModel].self, field: "stages", operationName: "P031Stages", document: documents.stages, variables: ["runId": .string(runID)])
  }

  func fetchApprovalInbox() async throws -> [P031ApprovalReadModel] {
    try await readClient.executeField([P031ApprovalReadModel].self, field: "approvalInbox", operationName: "P031ApprovalInbox", document: documents.approvalInbox)
  }

  func fetchArtifacts(runID: String) async throws -> [P031ArtifactReadModel] {
    try await readClient.executeField([P031ArtifactReadModel].self, field: "artifacts", operationName: "P031Artifacts", document: documents.artifacts, variables: ["runId": .string(runID)])
  }

  func fetchArtifactPayload(artifactID: String) async throws -> P031ArtifactReadModel {
    ForgeLogger.ui.info("P031ArtifactPayload request artifactID=\(artifactID)")
    do {
      guard let artifact = try await readClient.executeOptionalField(P031ArtifactReadModel.self, field: "artifact", operationName: "P031ArtifactPayload", document: documents.artifactPayload, variables: ["artifactId": .string(artifactID)]) else {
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
    try await readClient.executeField(P031TimelineRawDetailReadModel.self, field: "timelineRawDetail", operationName: "P031TimelineRawDetail", document: documents.timelineRawDetail, variables: ["handle": .string(handle)])
  }

  func fetchHumanFile(versionID: String) async throws -> P117HumanFile? {
    try await readClient.execute(HumanFilePayload.self, operationName: "P117HumanFile", document: documents.humanFile, variables: ["versionId": .string(versionID)]).humanFile
  }

  func fetchApprovalMaterialVersion(approvalID: String) async throws -> String? {
    try await readClient.executeOptionalField(ApprovalMaterial.self, field: "approval", operationName: "P117ApprovalMaterial", document: documents.approvalMaterial, variables: ["approvalId": .string(approvalID)])?.humanFileVersionId
  }

  private struct ApprovalMaterial: Decodable { let humanFileVersionId: String? }

  private struct HumanFilePayload: Decodable {
    let humanFile: P117HumanFile?

    private enum CodingKeys: String, CodingKey {
      case humanFile
    }

    init(from decoder: Decoder) throws {
      let container = try decoder.container(keyedBy: CodingKeys.self)
      humanFile = try container.decode(P117HumanFile?.self, forKey: .humanFile)
    }
  }

  func fetchReportMetadata(runID: String) async throws -> [P031ReportMetadataReadModel] {
    // The dedicated reportMetadata field also returns JSON records with no reportKind.
    try await readClient.executeField([P031ReportMetadataReadModel].self, field: "reportMetadata", operationName: "P031ReportMetadata", document: documents.reportMetadata, variables: ["runId": .string(runID)])
  }

  func fetchDaemonStatus() async throws -> P031DaemonStatusReadModel {
    try Self.decodeDaemonStatusJSON(try await readClient.executeField(DaemonStatusJSONPayload.self, field: "daemonStatus", operationName: "P031DaemonStatus", document: documents.daemonStatus).json)
  }

  nonisolated func subscribeToRunStatus(runID: String) throws -> AsyncThrowingStream<P031RunStatusChangedReadModel, Error> {
    try subscribeToRunStatusChanges(runID: runID)
  }

  nonisolated func subscribeToRunStatusChanges(runID: String?) throws -> AsyncThrowingStream<P031RunStatusChangedReadModel, Error> {
    try subscriptionClient.subscribe(RunStatusChangedPayload.self, operationName: "P031RunStatusChanged", document: documents.runStatusChanged, variables: runID.map { ["runId": .string($0)] } ?? [:]).map(\.runStatusChanged)
  }

  nonisolated func subscribeToRuntimeTimeline(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineEventReadModel, Error> {
    try subscriptionClient.subscribe(RuntimeStatusChangedPayload.self, operationName: "P031RuntimeStatusChanged", document: documents.runtimeStatusChanged, variables: ["runId": .string(runID)]).map(\.runtimeStatusChanged)
  }

  nonisolated func subscribeToRuntimeTimelineStream(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineStreamItem, Error> {
    let rawStream = try subscriptionClient.subscribe(operationName: "P031RuntimeStatusChanged", document: documents.runtimeStatusChanged, variables: ["runId": .string(runID)])
    return AsyncThrowingStream(bufferingPolicy: .bufferingNewest(256)) { continuation in
      let task = Task {
        do {
          for try await data in rawStream {
            if data.isEmpty { continuation.yield(.ready); continue }
            let payload = try P031GraphQLResponseDecoder.decode(RuntimeStatusChangedPayload.self, from: data, operationName: "P031RuntimeStatusChanged")
            if let presentation = P031RuntimeTimelineEventPresenter.presentation(for: payload.runtimeStatusChanged),
               case .dropped = continuation.yield(.event(presentation)) {
              continuation.finish(throwing: P031GraphQLReadBoundaryError.transportFailed("timeline_buffer_overflow")); return
            }
          }
          continuation.finish()
        } catch { continuation.finish(throwing: error) }
      }
      continuation.onTermination = { _ in task.cancel() }
    }
  }

  nonisolated func subscribeToDaemonStatus() throws -> AsyncThrowingStream<P031DaemonStatusReadModel, Error> {
    try subscriptionClient.subscribeField(DaemonStatusJSONPayload.self, field: "daemonStatusChanged", operationName: "P031DaemonStatusChanged", document: documents.daemonStatusChanged)
      .map { try Self.decodeDaemonStatusJSON($0.json) }
  }

  nonisolated private static func decodeDaemonStatusJSON(_ json: String) throws -> P031DaemonStatusReadModel {
    guard let data = json.data(using: .utf8) else { throw P031GraphQLReadBoundaryError.decodingFailed("daemonStatus.json was not UTF-8") }
    do {
      guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any],
            let rawState = object["state"] as? String, let state = P031DaemonLifecycleState(rawValue: rawState)
      else { throw P031GraphQLReadBoundaryError.decodingFailed("daemonStatus.json did not include a valid state") }
      return P031DaemonStatusReadModel(
        state: state, schemaVersion: object["schema_version"] as? Int, binarySchemaVersion: object["binary_schema_version"] as? Int,
        buildSHA: object["build_sha"] as? String, startedAt: object["started_at"] as? String,
        lastStateChangeAt: object["last_state_change_at"] as? String, restartCountSinceBoot: object["restart_count_since_boot"] as? Int,
        pid: object["pid"] as? Int, rawJSON: json
      )
    } catch { throw P031GraphQLReadBoundaryError.decodingFailed(error.localizedDescription) }
  }

  private func enrichRunsWithIdeaTitles(_ runs: [P031RunRowReadModel]) async -> [P031RunRowReadModel] {
    var ideaTitles: [String: String] = [:]
    for ideaID in Set(runs.compactMap(\.ideaID)) { ideaTitles[ideaID] = await fetchIdeaTitle(ideaID: ideaID) }
    return runs.map { run in run.ideaID.map { run.withIdeaTitle(ideaTitles[$0]) } ?? run }
  }

  private func fetchIdeaTitle(ideaID: String) async -> String? { (try? await fetchIdea(id: ideaID))?.title }

  nonisolated private struct RunStatusChangedPayload: Decodable { let runStatusChanged: P031RunStatusChangedReadModel }
  nonisolated private struct RuntimeStatusChangedPayload: Decodable { let runtimeStatusChanged: P031RuntimeTimelineEventReadModel }
  nonisolated private struct DaemonStatusJSONPayload: Decodable, Sendable { let json: String }
}

// MARK: - P046 session observability store conformance

extension P031GraphQLWorkflowReadStore: P046SessionStore {
  private nonisolated struct P046StatusChangedPayload: Decodable, Sendable { let sessionStatusChanged: P046SessionStatusChangedReadModel }
  func checkP046SchemaAvailability() async throws -> Bool {
    try await readClient.executeField(Bool.self, field: "sessionObservabilityAvailable", operationName: "P046CapabilityCheck", document: P046GraphQLDocuments.capabilityCheck)
  }
  func fetchP046SessionLineages(runID: String) async throws -> P046SessionLineageConnectionReadModel {
    try await readClient.executeField(P046SessionLineageConnectionReadModel.self, field: "sessionLineages", operationName: "P046SessionLineages", document: P046GraphQLDocuments.sessionLineages, variables: ["runId": .string(runID), "first": .int(100)])
  }
  func fetchP046SessionKpiSummary(runID: String) async throws -> P046SessionKpiSummaryReadModel {
    try await readClient.executeField(P046SessionKpiSummaryReadModel.self, field: "sessionKpiSummary", operationName: "P046SessionKpiSummary", document: P046GraphQLDocuments.sessionKpiSummary, variables: ["runId": .string(runID)])
  }
  func fetchP046SessionHealth(runID: String) async throws -> P046SessionHealthReadModel {
    try await readClient.executeField(P046SessionHealthReadModel.self, field: "sessionHealth", operationName: "P046SessionHealth", document: P046GraphQLDocuments.sessionHealth, variables: ["runId": .string(runID)])
  }
  nonisolated func subscribeP046SessionStatusChanged(runID: String) throws -> AsyncThrowingStream<P046SessionStatusChangedReadModel, Error> {
    try subscriptionClient.subscribe(P046StatusChangedPayload.self, operationName: "P046SessionStatusChanged", document: P046GraphQLDocuments.sessionStatusChanged, variables: ["runId": .string(runID)]).map(\.sessionStatusChanged)
  }
}

extension AsyncThrowingStream where Element: Sendable {
  nonisolated fileprivate func map<Mapped: Sendable>(_ transform: @escaping @Sendable (Element) throws -> Mapped) -> AsyncThrowingStream<Mapped, Error> {
    compactMap { try transform($0) }
  }

  nonisolated fileprivate func compactMap<Mapped: Sendable>(_ transform: @escaping @Sendable (Element) throws -> Mapped?) -> AsyncThrowingStream<Mapped, Error> {
    AsyncThrowingStream<Mapped, Error> { continuation in
      let task = Task {
        do { for try await element in self { if let mapped = try transform(element) { continuation.yield(mapped) } }; continuation.finish() }
        catch { continuation.finish(throwing: error) }
      }
      continuation.onTermination = { _ in task.cancel() }
    }
  }
}

struct P031DiagnosticCopyItem: Equatable, Sendable { let label: String, value: String }

struct P031ApprovalDiagnosticPresentation: Equatable, Sendable {
  let title: String, body: String, actionLabel: String?, followUpID: String?, copyItems: [P031DiagnosticCopyItem]
}

enum P031ExternalWriteWorkflow: String, Equatable, Sendable { case cli, mcpTerminal, automation, nonP031UI }

enum P031ExternalWritePathGuideState: Equatable, Sendable {
  case unavailable, documented(P031ExternalWriteWorkflow)
  nonisolated var cliWorkflowDocumented: Bool { if case .documented(.cli) = self { return true }; return false }
  nonisolated var guideAvailable: Bool { if case .documented = self { return true }; return false }
}

struct P031OperatorWritePathGuideSummaryPresentation: Equatable, Sendable {
  let rows: [P031OperatorWritePathGuideRowPresentation], availableExternalWorkflowCount: Int
  let unavailableCount: Int, pendingOrInvalidCount: Int, emptyStateTitle: String?
}

struct P031OperatorWritePathGuideResolution: Equatable, Sendable {
  let guide: P031OperatorWritePathGuide?, approvalResolutionState: P031ExternalWritePathGuideState
  let summaryPresentation: P031OperatorWritePathGuideSummaryPresentation, errorDescription: String?

  nonisolated static var unavailable: P031OperatorWritePathGuideResolution {
    .init(guide: nil, approvalResolutionState: .unavailable, summaryPresentation: P031OperatorWritePathGuidePresenter.unavailablePresentation(), errorDescription: nil)
  }
}

struct P031OperatorWritePathGuideRowPresentation: Equatable, Sendable {
  let removedControlID: String, title: String, statusLabel: String, workflowLabel: String, toolLabel: String?
  let requiredIdentifierLabels: [String], followUpID: String?, canExecuteFromUI: Bool, accessibilityLabel: String
}

struct P031OperatorWritePathGuide: Decodable, Equatable, Sendable {
  nonisolated static let requiredSchemaVersion = "p031-operator-write-path-guide-v1"
  nonisolated static let requiredRemovedControlIdentifierRequirements: [(controlID: String, requiredIdentifiers: Set<String>)] = [
    ("ideas.create", []), ("runs.start", ["idea_id"]), ("runs.cancel", ["run_id"]),
    ("stages.retry", ["run_id", "stage_id"]), ("approvals.resolve", ["approval_id", "run_id", "stage_id"]),
    ("steward.run_analysis", ["run_id"]), ("session.reset", ["run_id"]), ("session.resume", ["run_id"]),
    ("runs.clone", ["run_id"]), ("runs.compare", ["run_id"]), ("experiments.launch", ["run_id"]),
    ("runtime.health", ["run_id"]), ("agents.reset", ["run_id"]),
  ]

  let schemaVersion: String?, rows: [P031OperatorWritePathGuideRow]
  enum CodingKeys: String, CodingKey { case schemaVersion = "schema_version", rows }

  nonisolated func approvalResolutionState() -> P031ExternalWritePathGuideState {
    state(forRemovedControlID: "approvals.resolve", requiringIdentifiers: ["approval_id", "run_id", "stage_id"])
  }

  nonisolated func state(forRemovedControlID removedControlID: String, requiringIdentifiers requiredIdentifiers: Set<String>) -> P031ExternalWritePathGuideState {
    let target = P031OperatorWritePathGuideRow.normalizedIdentifier(removedControlID)
    guard schemaVersion == Self.requiredSchemaVersion, hasCompleteRemovedControlCoverage,
          let row = rows.first(where: { P031OperatorWritePathGuideRow.normalizedIdentifier($0.removedControlID) == target }),
          row.isGateCompatible, row.supportsExternalWorkflow(requiringIdentifiers: requiredIdentifiers),
          let workflow = row.externalWorkflowKind.externalWorkflow
    else { return .unavailable }
    return .documented(workflow)
  }

  nonisolated var isCurrentSchema: Bool { schemaVersion == Self.requiredSchemaVersion }
  nonisolated var hasCompleteRemovedControlCoverage: Bool { missingRemovedControlCoverage.isEmpty && unknownRemovedControlIDs.isEmpty }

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
      .init(guide: guide, approvalResolutionState: .unavailable, summaryPresentation: P031OperatorWritePathGuidePresenter.unavailablePresentation(), errorDescription: message)
    }
    do {
      let guide = try JSONDecoder().decode(P031OperatorWritePathGuide.self, from: data)
      guard guide.isCurrentSchema else { return failed(guide, "External write-path guide schema is unavailable") }
      guard guide.hasCompleteRemovedControlCoverage else { return failed(guide, "External write-path guide coverage is incomplete") }
      guard guide.rows.allSatisfy(\.isGateCompatible) else { return failed(guide, "External write-path guide row contract is incomplete") }
      return .init(guide: guide, approvalResolutionState: guide.approvalResolutionState(), summaryPresentation: P031OperatorWritePathGuidePresenter.presentation(for: guide), errorDescription: nil)
    } catch { return failed(nil, P031ReadErrorPresenter.description(for: error)) }
  }
}

struct P031OperatorWritePathGuideRow: Decodable, Equatable, Sendable {
  let removedControlID: String, removedControlLabel: String, externalWorkflowKind: P031OperatorWritePathExternalWorkflowKind
  let externalWorkflowNameOrTool: String?, requiredIdentifiers: [String], minimumParameterShape: String?, unavailableReason: String?
  let expectedSuccessOutput: String?, followUpID: String?, operatorNotes: String?, validationStatus: P031OperatorWritePathValidationStatus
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
      .replacingOccurrences(of: "-", with: "_").replacingOccurrences(of: " ", with: "_").replacingOccurrences(of: ".", with: "_")
  }

  nonisolated var isGateCompatible: Bool {
    let trim = P031ThinPresentationFormatting.trimmed
    guard missingContractKeys.isEmpty, trim(removedControlID) != nil, trim(removedControlLabel) != nil,
          externalWorkflowKind.isKnown, validationStatus.isKnown, !normalizedRequiredIdentifiers.isEmpty,
          requiredIdentifiers.allSatisfy({ trim($0) != nil }),
          trim(minimumParameterShape) != nil || trim(unavailableReason) != nil,
          trim(expectedSuccessOutput) != nil || trim(followUpID) != nil
    else { return false }
    if case .temporarilyUnavailable = externalWorkflowKind { return trim(unavailableReason) != nil && trim(followUpID) != nil }
    guard case .some = externalWorkflowKind.externalWorkflow else { return false }
    return trim(externalWorkflowNameOrTool) != nil && trim(expectedSuccessOutput) != nil
  }

  nonisolated var missingContractKeys: [String] { Self.requiredContractKeys.subtracting(presentContractKeys).sorted() }

  nonisolated func supportsExternalWorkflow(requiringIdentifiers requiredIdentifiers: Set<String>) -> Bool {
    let trim = P031ThinPresentationFormatting.trimmed
    guard case .some = externalWorkflowKind.externalWorkflow else { return false }
    return validationStatus.isValidated
      && trim(externalWorkflowNameOrTool) != nil && trim(expectedSuccessOutput) != nil
      && !normalizedRequiredIdentifiers.isEmpty && requiredIdentifiers.isSubset(of: Set(normalizedRequiredIdentifiers))
  }

  nonisolated var trimmedExternalWorkflowNameOrTool: String? { P031ThinPresentationFormatting.trimmed(externalWorkflowNameOrTool) }
  nonisolated var trimmedFollowUpID: String? { P031ThinPresentationFormatting.trimmed(followUpID) }
  nonisolated var normalizedRequiredIdentifiers: [String] { requiredIdentifiers.map(Self.normalizedIdentifier) }
}

enum P031OperatorWritePathGuidePresenter {
  nonisolated static func unavailablePresentation() -> P031OperatorWritePathGuideSummaryPresentation {
    .init(rows: [], availableExternalWorkflowCount: 0, unavailableCount: 0, pendingOrInvalidCount: 0, emptyStateTitle: "External write-path guide unavailable")
  }

  nonisolated static func presentation(for guide: P031OperatorWritePathGuide) -> P031OperatorWritePathGuideSummaryPresentation {
    guard guide.isCurrentSchema else { return unavailablePresentation() }
    let rows = guide.rows.map(rowPresentation)
    let available = rows.filter { $0.statusLabel == "External workflow documented" }.count
    let unavailable = rows.filter { $0.statusLabel == "Temporarily unavailable" }.count
    return .init(rows: rows, availableExternalWorkflowCount: available, unavailableCount: unavailable, pendingOrInvalidCount: rows.count - available - unavailable, emptyStateTitle: rows.isEmpty ? "No removed controls documented" : nil)
  }

  nonisolated private static func rowPresentation(for row: P031OperatorWritePathGuideRow) -> P031OperatorWritePathGuideRowPresentation {
    let statusLabel = statusLabel(for: row)
    let displayTitle = P031ThinPresentationFormatting.trimmed(row.removedControlLabel) ?? row.removedControlID
    let workflowLabel = row.externalWorkflowKind.presentationLabel, toolLabel = row.trimmedExternalWorkflowNameOrTool
    return .init(
      removedControlID: row.removedControlID, title: displayTitle, statusLabel: statusLabel,
      workflowLabel: workflowLabel, toolLabel: toolLabel,
      requiredIdentifierLabels: row.requiredIdentifiers.compactMap(P031ThinPresentationFormatting.trimmed),
      followUpID: row.trimmedFollowUpID, canExecuteFromUI: false,
      accessibilityLabel: [displayTitle, statusLabel, workflowLabel, toolLabel].compactMap { $0 }.joined(separator: ", ")
    )
  }

  nonisolated private static func statusLabel(for row: P031OperatorWritePathGuideRow) -> String {
    if case .temporarilyUnavailable = row.externalWorkflowKind { return "Temporarily unavailable" }
    if row.supportsExternalWorkflow(requiringIdentifiers: Set(row.normalizedRequiredIdentifiers)) { return "External workflow documented" }
    return row.validationStatus.incompleteGuideStatusLabel
  }
}

enum P031OperatorWritePathExternalWorkflowKind: Equatable, Sendable, Decodable {
  case cli, mcpTerminal, automation, nonP031UI, temporarilyUnavailable, unknown(String)

  nonisolated var presentationLabel: String {
    switch self {
    case .cli: "CLI"
    case .mcpTerminal: "MCP terminal"
    case .automation: "Automation"
    case .nonP031UI: "Non-P031 UI"
    case .temporarilyUnavailable: "Temporarily unavailable"
    case .unknown(let raw): P031ThinPresentationFormatting.trimmed(raw) ?? "Unknown workflow"
    }
  }

  nonisolated var isKnown: Bool { if case .unknown = self { return false }; return true }

  nonisolated var externalWorkflow: P031ExternalWriteWorkflow? {
    switch self {
    case .cli: .cli
    case .mcpTerminal: .mcpTerminal
    case .automation: .automation
    case .nonP031UI: .nonP031UI
    case .temporarilyUnavailable, .unknown: nil
    }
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
    case .validated: "Guide row incomplete"
    case .pending: "Pending validation"
    case .failed: "Validation failed"
    case .unknown: "Unknown validation"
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
    case nil: "Ready for approval"
    case .writePathNotAvailable: "Write path unavailable"
    case .managedOutsideUI: "Managed outside UI"
    case .ambiguousApprovalIdentity: "Ambiguous approval identity"
    case .staleRead: "Stale read"
    case .projectionLag: "Projection lag"
    case .unauthorized: "Unauthorized"
    case .unsupportedAction: "Unsupported action"
    case .redacted: "Redacted"
    case .conflict: "Conflict"
    case .duplicate: "Duplicate"
    case .alreadyResolved: "Already resolved"
    case .approvalNotActionable: "Approval Not Actionable"
    case .observerScope: "Read-Only Access"
    case .nonApprovalMutation: "GraphQL Action Blocked"
    case .capabilityOutOfScope: "Action Not Available"
    }
  }
}

enum ApprovalDiagnosticPresenter {
  nonisolated static func presentation(for approval: P031ApprovalReadModel, externalWritePathGuideState: P031ExternalWritePathGuideState = .unavailable) -> P031ApprovalDiagnosticPresentation {
    let actionLabel = (approval.writePathState == .externalTransportRequired && externalWritePathGuideState.cliWorkflowDocumented) ? "Execute via CLI" : nil
    let followUpID = (approval.writePathState == .available || externalWritePathGuideState.guideAvailable) ? nil : "P031-FOLLOWUP-APPROVAL-WRITE-PATH"
    let copyItems = [
      P031DiagnosticCopyItem(label: "approval_id", value: approval.id),
      P031DiagnosticCopyItem(label: "run_id", value: approval.runID),
      P031DiagnosticCopyItem(label: "stage_id", value: approval.stageID),
      approval.diagnosticID.map { P031DiagnosticCopyItem(label: "diagnostic_id", value: $0) },
    ].compactMap { $0 }
    return P031ApprovalDiagnosticPresentation(
      title: approval.writePathState == .available ? "Approval ready" : (externalWritePathGuideState.guideAvailable ? "Approval managed outside UI" : "Approval write path unavailable"),
      body: approval.disabledReason ?? DisabledReasonPresenter.title(for: approval.disabledReasonCode),
      actionLabel: actionLabel, followUpID: followUpID, copyItems: copyItems
    )
  }
}

struct P031PayloadAvailabilityPresentation: Equatable, Sendable {
  let title: String, detail: String, symbolName: String, canOpenPayload: Bool, copyItems: [P031DiagnosticCopyItem]
}

struct P031ReportMetadataRowPresentation: Equatable, Sendable {
  let title: String, availabilityLabel: String, availabilitySymbolName: String, payloadIndicatorSlotWidth: Double
  let canOpenPayload: Bool, accessibilityLabel: String, copyItems: [P031DiagnosticCopyItem]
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

struct P031FirstRunOrientationPresentation: Equatable, Sendable {
  let title: String, body: String, externalWritePathLabel: String, canDismiss: Bool
}

enum P031FirstRunOrientationPresenter {
  nonisolated static func presentation(writePathGuideState: P031ExternalWritePathGuideState) -> P031FirstRunOrientationPresentation {
    .init(
      title: "GraphQL-only read mode",
      body: "Workflow screens show server projections only. Writes are handled outside this UI until an approved write transport is available.",
      externalWritePathLabel: writePathGuideState.guideAvailable ? "Open external write-path guide" : "External write-path guide unavailable",
      canDismiss: true
    )
  }
}

struct P031RunsHomeRowPresentation: Equatable, Sendable {
  let runID: String, title: String, workflowLabel: String?, statusLabel: String, progressLabel: String?, pendingApprovalsLabel: String?
  let closeoutReadinessSignalLabel: String?, implementationCompletionSignalLabel: String?, sideEffectSignalLabel: String?
  let freshnessState: P031FreshnessState, accessibilityLabel: String, rawStatus: String, failedStages: Int, pendingApprovals: Int, lane: P036RunLane

  nonisolated init(
    runID: String, title: String, workflowLabel: String?, statusLabel: String,
    progressLabel: String?, pendingApprovalsLabel: String?,
    closeoutReadinessSignalLabel: String? = nil, implementationCompletionSignalLabel: String? = nil,
    sideEffectSignalLabel: String? = nil, freshnessState: P031FreshnessState,
    accessibilityLabel: String, rawStatus: String, failedStages: Int, pendingApprovals: Int
  ) {
    self.runID = runID; self.title = title; self.workflowLabel = workflowLabel
    self.statusLabel = statusLabel; self.progressLabel = progressLabel; self.pendingApprovalsLabel = pendingApprovalsLabel
    self.closeoutReadinessSignalLabel = closeoutReadinessSignalLabel; self.implementationCompletionSignalLabel = implementationCompletionSignalLabel
    self.sideEffectSignalLabel = sideEffectSignalLabel; self.freshnessState = freshnessState; self.accessibilityLabel = accessibilityLabel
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
  let orientation: P031FirstRunOrientationPresentation?, rows: [P031RunsHomeRowPresentation], freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String, emptyStateTitle: String?, errorDescription: String?
}

struct P031RunStatusSubscriptionPresentation: Equatable, Sendable {
  let runID: String, statusLabel: String, badgeLabels: [String], freshness: P031FreshnessSnapshot, accessibilityLabel: String
}

struct P031RuntimeTimelineEventPresentation: Identifiable, Equatable, Sendable {
  let id: String, runID: String, stageID: String?, agentID: String, provider: String, eventKind: String
  let title: String, detail: String, surfaceLabel: String, sessionGenerationID: String?, timestamp: Date
  private(set) var rawDetail: String?, rawDetailBytes: Int?, rawDetailTruncated: Bool = false
  private(set) var rawDetailHandle: String?, rawDetailDigest: String?, fullRawAvailable: Bool = true
  private(set) var detailDigest: String?, detailCharCount: Int?, chunkCount: Int?
  private(set) var isStreaming: Bool = false, isTerminal: Bool = false, stateLabel: String?, terminalOutcome: String?
  private(set) var attemptIndex: Int?, agentExecutionID: String?, stageExecutionID: String?
  private(set) var receivedAt: Date = Date(), gapDetected: Bool = false, requiresFullRefetch: Bool = false

  func withAttemptIndex(_ attempt: Int?) -> P031RuntimeTimelineEventPresentation { var copy = self; copy.attemptIndex = attempt; return copy }

  func withExecutionLineage(stageExecutionID: String?, agentExecutionID: String?) -> P031RuntimeTimelineEventPresentation {
    var copy = self
    copy.agentExecutionID = agentExecutionID ?? self.agentExecutionID
    copy.stageExecutionID = stageExecutionID ?? self.stageExecutionID
    return copy
  }
}

struct P031ApprovalInboxRowPresentation: Equatable, Sendable {
  let approvalID: String, title: String, body: String, canApprove: Bool, canReject: Bool
  let actionLabel: String?, followUpID: String?, copyItems: [P031DiagnosticCopyItem]
  let freshnessState: P031FreshnessState, accessibilityLabel: String
  // P036: Expose P085 affordance for workbench integration
  let affordance: P085ApprovalAffordanceState
  private(set) var presentationContract: String?, presentationContext: P116ApprovalContext?
  private(set) var presentationState: String?, presentationActions: [String] = []
  // M3: gated accessor — views must use this instead of reading `.affordance` directly
  var deferredState: P036DeferredState? { P036DeferredState(from: affordance) }

  /// Keeps the last row readable after a failed read, with nothing left to act on.
  func withFailedRead(freshnessState: P031FreshnessState, errorDescription: String) -> Self {
    let freshness = P085FreshnessState(freshnessState)
    let unavailable = P085ApprovalActionAvailability.disabled(
      reasonCode: freshnessState == .unauthorized ? .unauthorized : .staleRead, helpText: errorDescription
    )
    return Self(
      approvalID: approvalID, title: title, body: body, canApprove: false, canReject: false,
      actionLabel: actionLabel, followUpID: followUpID, copyItems: copyItems,
      freshnessState: freshnessState, accessibilityLabel: accessibilityLabel,
      affordance: P085ApprovalAffordanceState(
        approvalID: approvalID, approveAvailability: unavailable, rejectAvailability: unavailable, freshnessState: freshness,
        diagnostic: P085AffordancePresenter.diagnosticAffordance(diagnosticID: nil, serverDebugDetail: nil, freshnessState: freshness),
        projectionLagIsOnlyConstraint: false
      ),
      presentationContract: presentationContract, presentationContext: presentationContext, presentationState: presentationState
    )
  }
}

struct P031ApprovalInboxPresentation: Equatable, Sendable {
  let rows: [P031ApprovalInboxRowPresentation], freshness: P031FreshnessSnapshot
  let refreshFeedbackText: String, emptyStateTitle: String?, errorDescription: String?
}

struct P031StageSummaryPresentation: Equatable, Sendable {
  let stageExecutionID: String, title: String, statusLabel: String, iterationLabel: String?
  let startedLabel: String?, completedLabel: String?, durationLabel: String?, badgeLabels: [String]
  let freshnessState: P031FreshnessState, accessibilityLabel: String
}

struct P031ArtifactSummaryPresentation: Equatable, Sendable {
  let artifactID: String, title: String, detailLabel: String, payloadAvailabilityLabel: String
  let payloadAvailabilitySymbolName: String, canOpenPayload: Bool, diagnosticCopyItems: [P031DiagnosticCopyItem]
  let freshnessState: P031FreshnessState, accessibilityLabel: String
  // P036: Expose P085 affordance for workbench integration
  let affordance: P085ArtifactAffordanceState
}

struct P031IdeaContextPresentation: Equatable, Sendable {
  let id: String, title: String, statusLabel: String?, projectKey: String?, body: String?, createdAt: String?, archivedAt: String?, accessibilityLabel: String
}

enum P031StageConnectorState: Equatable, Sendable { case completed, blocked, running, pending, unavailable }

struct P031StageTransitionPresentation: Equatable, Sendable {
  let stageExecutionID: String, stageTitle: String, statusText: String, attemptText: String?
  let startedLabel: String?, completedLabel: String?, durationLabel: String?
  let connectorState: P031StageConnectorState, evidenceLabels: [String], accessibilityLabel: String
}

enum P031ArtifactRenderMode: Equatable, Sendable { case markdown, json, diff, plainText, metadataOnly, unavailable }

struct P031ArtifactViewerPresentation: Equatable, Sendable {
  let artifactID: String, stageID: String, stageExecutionID: String?, stageLabel: String?, iteration: Int?, attemptNumber: Int?, agentID: String?
  private(set) var sourceAgentExecutionID: String?
  let contractID: String, format: String, title: String, subtitle: String, renderMode: P031ArtifactRenderMode
  let payloadState: P031PayloadAvailabilityState, preparedPreview: ArtifactPreparedPreview?, unavailableReason: String?
  let freshnessState: P031FreshnessState, accessibilityLabel: String
}

struct P031CatalogContextPresentation: Equatable, Sendable {
  let workflowID: String?, workflowTitle: String, workflowSnapshotHash: String?, catalogSnapshotHash: String?, statusText: String, accessibilityLabel: String
}

enum P077CloseoutReadinessVisualState: Equatable, Sendable { case positive, warning, blocking, neutral }

struct P077CloseoutReadinessPresentation: Equatable, Sendable {
  let statusLabel: String, compactSignalLabel: String, detailText: String, primaryUnblockText: String
  let secondaryBlockerRows: [String], modeLabel: String, modeExplainerText: String, diagnosticRows: [String]
  let recoveryLifecycleText: String, recoveryLifecycleAcknowledgementText: String, recoveryLifecycleCorrelationText: String
  let recoveryLifecycleFreshnessBudgetText: String, recoveryLifecycleActionRows: [String], recoveryLifecycleCopyTemplate: String
  let recoveryLifecycleAccessibilityLabel: String, backlinkRouteLabel: String, backlinkRouteAccessibilityLabel: String
  let focusReturnLabel: String, copyFailureFallbackText: String, voiceOverAnnouncementPolicy: String, keyboardTraversalOrder: [String]
  let generationDisplayID: String, generationCopyValue: String?, generationCopyAccessibilityLabel: String
  let diagnosticsAccessibilityLabel: String, compactActivationAccessibilityLabel: String, cardAccessibilityLabel: String
  let modeExplainerAccessibilityLabel: String, visualState: P077CloseoutReadinessVisualState
}

struct P031ActiveAgentTimelinePresentation: Equatable, Sendable {
  let id: String, title: String, detail: String, timestamp: Date, stageID: String?
  private(set) var providerID: String?, modelID: String?, plannedAssignment: CodexPlannedAssignmentPresentation = .unavailable
  private(set) var stageLabel: String?, taskLabel: String?, status: String = "running"
  private(set) var eventCount: Int?, selectionOrder: Int?, selectionUnavailableReason: String?
  let agentID: String, sessionID: String?
  private(set) var agentExecutionID: String?, stageExecutionID: String?, attemptIndex: Int?
  var clientObservedAt: Date = Date()

  func withClientObservedAt(_ date: Date) -> P031ActiveAgentTimelinePresentation { var copy = self; copy.clientObservedAt = date; return copy }
}

struct P031StageTopologyOccurrencePresentation: Equatable, Sendable {
  let agentID: String, agentTitle: String, taskName: String, statusText: String, providerLabel: String
  let plannedAssignment: CodexPlannedAssignmentPresentation, executionCountLabel: String?
}

struct P031StageTopologyTransitionPresentation: Equatable, Sendable {
  let toStageID: String, toLabel: String, detail: String?
}

struct P031StageTopologyPresentation: Equatable, Sendable {
  let stageID: String, ordinal: Int, title: String, ownerAgentID: String, ownerAgentTitle: String, status: String, statusText: String, isCurrent: Bool
  private(set) var iterationText: String?, attemptText: String?, attemptNumber: Int?, startedLabel: String?, completedLabel: String?, durationLabel: String?
  private(set) var approvalRequired: Bool = false, artifactCount: Int = 0, communicationCount: Int = 0
  private(set) var occurrences: [P031StageTopologyOccurrencePresentation] = [], transitions: [P031StageTopologyTransitionPresentation] = []
}

struct P031RunDetailPresentation: Equatable, Sendable {
  let title: String
  private(set) var runID: String?
  let workflowLabel: String?, statusLabel: String, progressLabel: String?, pendingApprovalsLabel: String?
  private(set) var rolloutDecisionSummary: RolloutDecisionSummary?
  let ideaContext: P031IdeaContextPresentation?, stageTransitions: [P031StageTransitionPresentation]
  private(set) var stageTopology: [P031StageTopologyPresentation] = []
  private(set) var approvalRows: [P031ApprovalInboxRowPresentation]
  let artifactRows: [P031ArtifactSummaryPresentation]
  let artifactViewerRows: [P031ArtifactViewerPresentation], reportRows: [P031ReportMetadataRowPresentation]
  private(set) var activeAgentTimelineEntries: [P031ActiveAgentTimelinePresentation] = []
  let catalogContext: P031CatalogContextPresentation?
  private(set) var closeoutReadiness: P077CloseoutReadinessPresentation?, implementationCompletion: P088ImplementationCompletionPresentation?
  private(set) var sideEffectReadback: P078SideEffectReadbackPresentation?, continuationReadback: P086ContinuationReadbackPresentation?
  private(set) var outputContractRepair: OutputContractRepairPresentation?, escalationChains: [EscalationChainStateDTO] = []
  private(set) var escalationTraceJSONRedacted: String?, stageExecutions: [P031StageAgentExecutionReadModel] = []
  private(set) var freshness: P031FreshnessSnapshot, refreshFeedbackText: String
  let emptyStateTitle: String?
  private(set) var errorDescription: String?
  // P036: Expose typed fields for workbench classification
  let rawStatus: String, failedStages: Int

  func withActiveAgentTimelineEntries(_ entries: [P031ActiveAgentTimelinePresentation]) -> P031RunDetailPresentation {
    var copy = self; copy.activeAgentTimelineEntries = entries; return copy
  }

  func withFailedRead(freshness: P031FreshnessSnapshot, refreshFeedbackText: String, errorDescription: String) -> Self {
    var copy = self
    copy.approvalRows = approvalRows.map { $0.withFailedRead(freshnessState: freshness.state, errorDescription: errorDescription) }
    copy.freshness = freshness; copy.refreshFeedbackText = refreshFeedbackText; copy.errorDescription = errorDescription
    return copy
  }
}

struct P086ContinuationReadbackPresentation: Equatable, Sendable {
  let title: String, summary: String, latestStatus: String, latestMode: String, latestTrigger: String
  let latestContinuationID: String?, latestAgentExecutionID: String?, latestStageExecutionID: String?
  let artifactSummary: String, metricSummary: String, accessibilityLabel: String
}

enum P086ContinuationReadbackPresenter {
  nonisolated static func presentationIfPresent(
    records: [P086ContinuationRecordReadModel], metrics: P086ContinuationMetricsSummaryReadModel?
  ) -> P086ContinuationReadbackPresentation? {
    guard !records.isEmpty || metrics.map({ $0.admissionTotal > 0 }) == true else { return nil }
    let latest = records.sorted { $0.updatedAt.localizedStandardCompare($1.updatedAt) == .orderedDescending }.first
    let artifactCount = latest.map { r in
      [r.canonicalRequestArtifactID, r.attachReceiptArtifactID, r.evidenceBundleArtifactID, r.worktreeReadbackArtifactID,
       r.continuationReportArtifactID, r.responseArtifactID, r.resultOrNoProgressArtifactID].compactMap { $0 }.count
    } ?? 0

    let total = metrics?.admissionTotal ?? records.count
    let succeeded = metrics?.successTotal ?? records.filter { $0.statusRaw == "succeeded" }.count
    let noProgress = metrics?.noProgressTotal ?? records.filter { $0.statusRaw == "no_progress" }.count
    let failed = metrics?.failedTotal ?? records.filter { $0.statusRaw == "failed" }.count
    let cancelled = metrics?.cancelledTotal ?? records.filter { $0.statusRaw == "cancelled" }.count
    let freshAvoided = metrics?.freshSessionAvoidedTotal ?? 0, orphanReaped = metrics?.orphanReapVerifiedTotal ?? 0
    let leadAuto = metrics?.leadAutoTotal ?? records.filter { $0.triggerKindRaw == "lead_auto" }.count
    let usefulProgressPercent = metrics.map { Int(($0.usefulProgressRate * 100).rounded()) }
    let followupValidationPercent = metrics.map { Int(($0.followupValidationSuccessRate * 100).rounded()) }
    let averageTimeSavedSeconds = metrics?.averageTimeSavedSeconds ?? 0
    let providerBudgetTokens = (metrics?.providerSessionBudgetInputTokensTotal ?? 0) + (metrics?.providerSessionBudgetOutputTokensTotal ?? 0)
    let resurrectionFailures = metrics?.providerSessionResurrectionAttachFailureTotal ?? 0

    let status = latest?.statusDisplay ?? "No continuation history"
    let summary = [
      "\(total) admission\(total == 1 ? "" : "s")", "\(succeeded) succeeded",
      noProgress > 0 ? "\(noProgress) no progress" : nil, failed > 0 ? "\(failed) failed" : nil, cancelled > 0 ? "\(cancelled) cancelled" : nil,
    ].compactMap { $0 }.joined(separator: " · ")
    let metricSummary = [
      freshAvoided > 0 ? "\(freshAvoided) fresh session avoided" : nil, leadAuto > 0 ? "\(leadAuto) lead-auto" : nil,
      usefulProgressPercent.map { "useful progress \($0)%" }, followupValidationPercent.map { "follow-up validation \($0)%" },
      averageTimeSavedSeconds > 0 ? "avg \(Int(averageTimeSavedSeconds.rounded()))s saved" : nil,
      providerBudgetTokens > 0 ? "\(providerBudgetTokens) provider tokens" : nil,
      resurrectionFailures > 0 ? "\(resurrectionFailures) resurrection failed" : nil,
      orphanReaped > 0 ? "\(orphanReaped) orphan reaped" : nil,
    ].compactMap { $0 }.joined(separator: " · ")
    return P086ContinuationReadbackPresentation(
      title: "Agent Continuation", summary: summary.isEmpty ? status : summary, latestStatus: status,
      latestMode: latest?.modeDisplay ?? "Unavailable", latestTrigger: latest?.triggerKindDisplay ?? "Unavailable",
      latestContinuationID: latest?.id, latestAgentExecutionID: latest?.agentExecutionID, latestStageExecutionID: latest?.stageExecutionID,
      artifactSummary: artifactCount > 0 ? "\(artifactCount) evidence artifact\(artifactCount == 1 ? "" : "s")" : "No terminal evidence artifacts",
      metricSummary: metricSummary.isEmpty ? "No rollout metrics yet" : metricSummary,
      accessibilityLabel: "P086 continuation readback, latest status \(status), \(summary)"
    )
  }
}

enum P077CloseoutReadinessPresenter {
  private enum DisplayState: Equatable { case applicable(P077CloseoutReadinessStatus), awaitingFirstGeneration, notApplicable }

  private nonisolated struct DisplaySpec {
    let status, defaultUnblock, lifecycle, command, backlink: String
    let visual: P077CloseoutReadinessVisualState
  }

  private nonisolated static func spec(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> DisplaySpec {
    let trim = P031ThinPresentationFormatting.trimmed
    let releaseLifecycle = "Recovery lifecycle: enter manual release through governed control surfaces."
    let releaseCommand = "enter manual release through governed control"
    let inspectLifecycle = "Recovery lifecycle: inspect diagnostics, settle the gate, or rerun the readiness check."
    let inspectCommand = "settle proposal gate or rerun readiness check"
    switch state {
    case .notApplicable:
      return .init(status: "Not Applicable", defaultUnblock: "Closeout readiness not applicable for this run.", lifecycle: "Recovery lifecycle: no P077 action is available for this run.", command: "no P077 action", backlink: "Run detail", visual: .neutral)
    case .awaitingFirstGeneration:
      return .init(status: "Awaiting First Generation", defaultUnblock: "Awaiting first readiness check.", lifecycle: inspectLifecycle, command: inspectCommand, backlink: "Closeout diagnostics", visual: .warning)
    case .applicable(.ready):
      return .init(status: "Ready", defaultUnblock: "Ready for manual release.", lifecycle: releaseLifecycle, command: releaseCommand, backlink: "Manual release evidence", visual: .positive)
    case .applicable(.readyWithRisks):
      return .init(status: "Ready with Risks", defaultUnblock: summary.acceptedRiskCount > 0 ? "Accepted risks: \(summary.acceptedRiskCount)" : "Accepted risks require release-owner review.", lifecycle: releaseLifecycle, command: releaseCommand, backlink: "Manual release evidence", visual: .warning)
    case .applicable(.handoffRequired):
      return .init(status: "Handoff Required", defaultUnblock: "Complete non-code handoff before release.", lifecycle: "Recovery lifecycle: complete handoff owner action, then rerun closeout readiness.", command: "complete handoff settlement and rerun closeout readiness", backlink: trim(summary.handoffOwner).map { "Handoff owner: \($0)" } ?? "Handoff owner", visual: .warning)
    case .applicable(.notReady):
      return .init(status: "Not Ready", defaultUnblock: "Resolve code blockers before closeout.", lifecycle: "Recovery lifecycle: return to code refine and rerun closeout readiness.", command: "return to code refine and rerun closeout readiness", backlink: "Closeout diagnostics", visual: .blocking)
    case .applicable(.blocked):
      return .init(status: "Blocked", defaultUnblock: "Resolve blocking closeout evidence.", lifecycle: inspectLifecycle, command: inspectCommand, backlink: "Closeout diagnostics", visual: .blocking)
    case .applicable(.invalid):
      return .init(status: "Invalid", defaultUnblock: "Regenerate valid closeout readiness evidence.", lifecycle: inspectLifecycle, command: inspectCommand, backlink: "Closeout diagnostics", visual: .blocking)
    case .applicable(.unknown):
      return .init(status: "Unknown", defaultUnblock: "Closeout readiness is unknown.", lifecycle: inspectLifecycle, command: inspectCommand, backlink: "Closeout diagnostics", visual: .warning)
    }
  }

  private nonisolated static func recoveryDetails(for state: DisplayState, summary: P077CloseoutReadinessSummaryReadModel) -> (ack: String, budget: String, actions: [String]) {
    let trim = P031ThinPresentationFormatting.trimmed
    switch state {
    case .notApplicable:
      return ("Acknowledgement: not applicable for this run.", "Freshness budget: no P077 freshness budget applies.", ["Return to run detail"])
    case .applicable(.ready), .applicable(.readyWithRisks):
      return ("Acknowledgement: current generation is settled for release review.", "Freshness budget: keep release evidence current before manual release.", ["Re-copy generation id", "Open manual-release evidence route"])
    case .awaitingFirstGeneration:
      return ("Acknowledgement: no governed recovery acknowledgement has been recorded yet.", "Freshness budget: publish the first closeout readiness generation before release review.", ["Re-issue closeout readiness", "Escalate missing generation to release owner"])
    case .applicable(let status):
      let ack = "Acknowledgement: blocker observed at \(trim(summary.synthesizedAt) ?? "unknown time"); wait for governed channel acknowledgement before release."
      let budget = "Freshness budget: if no new generation replaces this blocker after \(trim(summary.synthesizedAt) ?? "unknown generation time"), treat recovery as stalled and re-issue through governed control."
      let actions: [String]
      if case .handoffRequired = status {
        actions = ["Re-copy generation id", "Re-issue closeout readiness after handoff settlement", "Escalate to \(trim(summary.handoffOwner) ?? "handoff owner")"]
      } else {
        actions = ["Re-copy generation id", "Re-issue closeout readiness after recovery action", "Escalate to release owner"]
      }
      return (ack, budget, actions)
    }
  }

  nonisolated static func presentation(for summary: P077CloseoutReadinessSummaryReadModel) -> P077CloseoutReadinessPresentation {
    let trim = P031ThinPresentationFormatting.trimmed
    let state: DisplayState = !summary.isApplicable ? .notApplicable
      : (summary.diagnosticReason == "awaiting_first_generation" ? .awaitingFirstGeneration : .applicable(summary.readinessStatus))
    let s = spec(for: state, summary: summary)
    let recovery = recoveryDetails(for: state, summary: summary)
    let primaryUnblockText: String = {
      if case .notApplicable = state { return s.defaultUnblock }
      return [summary.primaryUnblock, summary.summary, summary.diagnosticReason].compactMap(trim).first ?? s.defaultUnblock
    }()
    let modeTitle = P031ThinPresentationFormatting.titleCase(summary.readinessMode)
    let modeLabel = "Mode: \(modeTitle)"
    let modeExplainerText = "Closeout readiness mode: \(modeTitle). This view is read-only; closeout actions run through governed CLI, MCP, orchestrator, or approval paths."
    let generationCopyValue = summary.hasGenerationID ? summary.readinessGenerationID : nil
    let generationText = generationCopyValue == nil ? "No generation yet" : "Generation \(summary.generationDisplayID)"
    let recoveryCorr = "Correlation: run \(summary.runID), stage \(summary.stageID), readiness generation \(summary.generationDisplayID), gate \(trim(summary.gateGenerationID) ?? "missing gate generation"), fingerprint \(trim(summary.fingerprintHash) ?? "missing fingerprint")."
    let recoveryCopyTemplate = [
      "P077 recovery escalation", "run=\(summary.runID)", "stage=\(summary.stageID)",
      "generation=\(summary.generationDisplayID)", "decision=\(summary.readinessDecision)",
      "status=\(summary.readinessStatus.rawValue)", "command=\(s.command)",
      "owner=\(trim(summary.handoffOwner) ?? "release owner")", "primary_unblock=\(primaryUnblockText)",
      "diagnostic=\(trim(summary.diagnosticReason) ?? "none")", "fingerprint=\(trim(summary.fingerprintHash) ?? "missing")",
    ].joined(separator: "; ")

    return P077CloseoutReadinessPresentation(
      statusLabel: s.status, compactSignalLabel: "Closeout: \(s.status)",
      detailText: detailText(for: state, summary: summary, generationText: generationText),
      primaryUnblockText: primaryUnblockText, secondaryBlockerRows: secondaryBlockers(for: state, summary: summary),
      modeLabel: modeLabel, modeExplainerText: modeExplainerText,
      diagnosticRows: [
        "Decision: \(summary.readinessDecision)", "Gate: \(summary.gateStatus)",
        trim(summary.auditStatus).map { "Audit: \($0)" }, trim(summary.diagnosticReason).map { "Diagnostic: \($0)" },
        trim(summary.fingerprintHash).map { "Fingerprint: \($0)" }, "Mode: \(summary.readinessMode)", generationText,
      ].compactMap { $0 },
      recoveryLifecycleText: s.lifecycle, recoveryLifecycleAcknowledgementText: recovery.ack,
      recoveryLifecycleCorrelationText: recoveryCorr, recoveryLifecycleFreshnessBudgetText: recovery.budget,
      recoveryLifecycleActionRows: recovery.actions,
      recoveryLifecycleCopyTemplate: recoveryCopyTemplate,
      recoveryLifecycleAccessibilityLabel: [
        "Recovery lifecycle, non-dismissible", s.lifecycle, recovery.ack, recoveryCorr, recovery.budget,
        "Actions: \(recovery.actions.joined(separator: ", "))",
      ].joined(separator: ". "),
      backlinkRouteLabel: s.backlink, backlinkRouteAccessibilityLabel: "Closeout readiness readback route: \(s.backlink)",
      focusReturnLabel: "Returns focus to Closeout Readiness after copy or diagnostics dismissal.",
      copyFailureFallbackText: "Copy failed. Generation \(summary.generationDisplayID) remains visible in diagnostics.",
      voiceOverAnnouncementPolicy: "No automatic repeating announcements; VoiceOver reads compact signal, card summary, and diagnostics on demand.",
      keyboardTraversalOrder: [
        "compact signal", "diagnostics", "copy generation id", "primary unblock",
        "recovery lifecycle", "copy recovery template", "readback route", "mode explainer",
      ],
      generationDisplayID: summary.generationDisplayID, generationCopyValue: generationCopyValue,
      generationCopyAccessibilityLabel: generationCopyValue == nil ? "No closeout readiness generation id to copy" : "Copy closeout readiness generation id \(summary.generationDisplayID)",
      diagnosticsAccessibilityLabel: "Show closeout readiness diagnostics for \(s.status)",
      compactActivationAccessibilityLabel: "Closeout readiness compact signal, \(s.status), \(primaryUnblockText)",
      cardAccessibilityLabel: ["Closeout readiness", s.status, primaryUnblockText, modeLabel, generationText, s.lifecycle].joined(separator: ", "),
      modeExplainerAccessibilityLabel: modeExplainerText, visualState: s.visual
    )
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
    let owner = P031ThinPresentationFormatting.trimmed(summary.handoffOwner).map { " for \($0)" } ?? ""
    var rows = [
      summary.codeBlockerCount > 0 ? "\(summary.codeBlockerCount) code blocker\(summary.codeBlockerCount == 1 ? "" : "s") remain" : nil,
      summary.handoffCount > 0 ? "\(summary.handoffCount) handoff item\(summary.handoffCount == 1 ? "" : "s")\(owner)" : nil,
      summary.riskSettlementRequired ? "Risk settlement is required before release" : nil,
      summary.acceptedRiskCount > 0 ? "\(summary.acceptedRiskCount) accepted risk\(summary.acceptedRiskCount == 1 ? "" : "s") recorded" : nil,
    ].compactMap { $0 }
    if case .awaitingFirstGeneration = state { rows.append("No active readiness generation has been published yet") }
    if case .notApplicable = state { rows.append("This run is outside the P077 closeout-readiness scope") }
    return rows
  }
}

struct P031StageDetailPresentation: Equatable, Sendable {
  let stage: P031StageSummaryPresentation?, freshness: P031FreshnessSnapshot, refreshFeedbackText: String, emptyStateTitle: String?, errorDescription: String?
}

struct P031ArtifactListPresentation: Equatable, Sendable {
  let rows: [P031ArtifactSummaryPresentation], freshness: P031FreshnessSnapshot, refreshFeedbackText: String, emptyStateTitle: String?, errorDescription: String?
}

struct P031ReportMetadataListPresentation: Equatable, Sendable {
  let rows: [P031ReportMetadataRowPresentation], freshness: P031FreshnessSnapshot, refreshFeedbackText: String, emptyStateTitle: String?, errorDescription: String?
}

struct P031DaemonLifecyclePresentation: Equatable, Sendable {
  let state: P031DaemonLifecycleState?, buildSHA: String?, pid: Int?, uptimeSeconds: Int?
  let title: String, detailLabel: String?, badgeLabels: [String], copyItems: [P031DiagnosticCopyItem]
  let freshness: P031FreshnessSnapshot, refreshFeedbackText: String, errorDescription: String?
}

enum P031RunsHomePresenter {
  nonisolated static func presentation(
    for runs: [P031RunRowReadModel], currentFreshness: P031FreshnessSnapshot, checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState, showFirstRunOrientation: Bool
  ) -> P031RunsHomePresentation {
    let rows = runs.map(rowPresentation)
    return P031RunsHomePresentation(
      orientation: showFirstRunOrientation ? P031FirstRunOrientationPresenter.presentation(writePathGuideState: writePathGuideState) : nil,
      rows: rows,
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: runs.map(\.freshnessState)),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runsHome),
      emptyStateTitle: rows.isEmpty ? "No runs" : nil, errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(
    error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState, showFirstRunOrientation: Bool
  ) -> P031RunsHomePresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return P031RunsHomePresentation(
      orientation: showFirstRunOrientation ? P031FirstRunOrientationPresenter.presentation(writePathGuideState: writePathGuideState) : nil,
      rows: [], freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runsHome),
      emptyStateTitle: nil, errorDescription: desc
    )
  }

  nonisolated static func rowPresentation(for run: P031RunRowReadModel) -> P031RunsHomeRowPresentation {
    let ideaTitle = P031ThinPresentationFormatting.trimmed(run.ideaTitle)
    let workflowTitle = run.workflowTitle.trimmingCharacters(in: .whitespacesAndNewlines)
    let displayTitle = ideaTitle ?? (workflowTitle.isEmpty ? "Untitled workflow" : workflowTitle)
    let workflowLabel = ideaTitle != nil && !workflowTitle.isEmpty ? "Workflow: \(workflowTitle)" : nil
    let statusLabel = P031ThinPresentationFormatting.titleCase(run.status)
    let progressLabel = run.completedStages.flatMap { c in run.totalStages.map { "\(c)/\($0) stages" } }
    let pendingApprovals = run.pendingApprovals ?? 0
    let pendingApprovalsLabel = pendingApprovals > 0 ? "\(pendingApprovals) approvals pending" : nil
    let closeout = run.closeoutReadinessSummary.map { P077CloseoutReadinessPresenter.presentation(for: $0) }
    let impl = P088ImplementationCompletionPresenter.presentationIfPresent(for: run.implementationCompletion)
    let sideEffects = P078SideEffectReadbackPresenter.presentationIfPresent(for: run.sideEffectReadback)
    let accessibilityParts = [
      displayTitle, workflowLabel, statusLabel, progressLabel, pendingApprovalsLabel,
      closeout?.compactSignalLabel, impl?.compactSignalLabel, sideEffects?.compactSignalLabel,
      P031ThinPresentationFormatting.freshnessAccessibilityLabel(run.freshnessState),
    ].compactMap { $0 }

    return P031RunsHomeRowPresentation(
      runID: run.id, title: displayTitle, workflowLabel: workflowLabel, statusLabel: statusLabel,
      progressLabel: progressLabel, pendingApprovalsLabel: pendingApprovalsLabel,
      closeoutReadinessSignalLabel: closeout?.compactSignalLabel,
      implementationCompletionSignalLabel: impl?.compactSignalLabel,
      sideEffectSignalLabel: sideEffects?.compactSignalLabel,
      freshnessState: run.freshnessState, accessibilityLabel: accessibilityParts.joined(separator: ", "),
      rawStatus: run.status, failedStages: run.failedStages ?? 0, pendingApprovals: pendingApprovals
    )
  }
}

enum P031RunStatusSubscriptionPresenter {
  nonisolated static func presentation(for event: P031RunStatusChangedReadModel, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031RunStatusSubscriptionPresentation {
    let statusLabel = P031ThinPresentationFormatting.titleCase(event.status)
    let badgeLabels = P031ThinPresentationFormatting.uniqueLabels([
      event.projectionLag == true ? "Projection lag" : nil,
      P031ThinPresentationFormatting.freshnessAccessibilityLabel(event.freshnessState),
    ].compactMap { $0 })
    return P031RunStatusSubscriptionPresentation(
      runID: event.id, statusLabel: statusLabel, badgeLabels: badgeLabels,
      freshness: WorkflowFreshnessReducer.reduce(currentFreshness, event: .serverStateReceived(event.freshnessState, checkedAt: checkedAt, reason: nil)),
      accessibilityLabel: ([event.id, statusLabel] + badgeLabels).joined(separator: ", ")
    )
  }
}

enum P031RuntimeTimelineEventPresenter {
  nonisolated static func presentation(for event: P031RuntimeTimelineEventReadModel) -> P031RuntimeTimelineEventPresentation? {
    guard let timestamp = P031ReadBoundaryDateParser.date(from: event.timestamp) else { return nil }
    let trim = P031ThinPresentationFormatting.trimmed
    let detail = trim(event.detail) ?? event.eventKind
    let surfaceLabel = trim(event.surfaceLabel) ?? event.eventKind
    return P031RuntimeTimelineEventPresentation(
      id: trim(event.id) ?? [event.runID, event.stageID, event.agentID, event.sessionGenerationID ?? "session", event.eventKind, event.timestamp].joined(separator: ":"),
      runID: event.runID, stageID: trim(event.stageID), agentID: event.agentID, provider: event.provider,
      eventKind: event.eventKind, title: trim(event.title) ?? title(for: event.eventKind),
      detail: detail, surfaceLabel: surfaceLabel, sessionGenerationID: trim(event.sessionGenerationID),
      timestamp: timestamp, rawDetail: trim(event.rawDetail) ?? detail, rawDetailBytes: event.rawDetailBytes,
      rawDetailTruncated: event.rawDetailTruncated ?? false, rawDetailHandle: trim(event.rawDetailHandle),
      rawDetailDigest: trim(event.rawDetailDigest), fullRawAvailable: event.fullRawAvailable ?? false,
      detailDigest: trim(event.detailDigest), detailCharCount: event.detailCharCount ?? detail.count,
      chunkCount: event.chunkCount,
      isStreaming: event.isStreaming ?? (surfaceLabel == "text_chunk" || surfaceLabel == "agent_message_chunk" || event.eventKind == "meaningful_progress"),
      isTerminal: event.isTerminal ?? (surfaceLabel == "final_response" || surfaceLabel == "agent_summary" || event.eventKind == "session_completed" || event.eventKind == "session_failed"),
      stateLabel: trim(event.stateLabel),
      terminalOutcome: event.terminalOutcome ?? (event.eventKind == "session_failed" ? "failed" : (event.eventKind == "session_cancelled" ? "cancelled" : (event.eventKind == "session_completed" ? "completed" : nil))),
      receivedAt: Date(), gapDetected: event.gapDetected ?? false, requiresFullRefetch: event.requiresFullRefetch ?? false
    )
  }

  nonisolated private static func title(for eventKind: String) -> String {
    switch eventKind {
    case "prompt_sent": "Prompt sent"
    case "meaningful_progress": "Runtime update"
    case "session_completed": "Session completed"
    case "session_failed": "Session failed"
    default: eventKind.replacingOccurrences(of: "_", with: " ").capitalized
    }
  }
}

enum P031ApprovalInboxPresenter {
  nonisolated static func presentation(
    for approvals: [P031ApprovalReadModel], currentFreshness: P031FreshnessSnapshot, checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState
  ) -> P031ApprovalInboxPresentation {
    let rows = approvals.map { rowPresentation(for: $0, writePathGuideState: writePathGuideState) }
    return P031ApprovalInboxPresentation(
      rows: rows,
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: approvals.map(\.freshnessState)),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .approvalsQueue),
      emptyStateTitle: rows.isEmpty ? "No pending approvals" : nil, errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ApprovalInboxPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return P031ApprovalInboxPresentation(
      rows: [], freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .approvalsQueue),
      emptyStateTitle: nil, errorDescription: desc
    )
  }

  nonisolated static func rowPresentation(for approval: P031ApprovalReadModel, writePathGuideState: P031ExternalWritePathGuideState) -> P031ApprovalInboxRowPresentation {
    let diagnostic = ApprovalDiagnosticPresenter.presentation(for: approval, externalWritePathGuideState: writePathGuideState)
    let p085Affordance = P085AffordancePresenter.approvalAffordance(for: approval)
    let canApprove = { if case .actionable = p085Affordance.approveAvailability { return true }; return false }()
    let canReject = { if case .actionable = p085Affordance.rejectAvailability { return true }; return false }()
    let body = approval.presentationContract == "legacy"
      ? [diagnostic.body, "Presented version was not saved."].filter { !$0.isEmpty }.joined(separator: " ") : diagnostic.body
    let acceptsDecision = approval.writePathState == .available && approval.disabledReasonCode == nil && approval.freshnessState == .live
    return P031ApprovalInboxRowPresentation(
      approvalID: approval.id, title: diagnostic.title, body: body,
      canApprove: canApprove, canReject: canReject, actionLabel: diagnostic.actionLabel,
      followUpID: diagnostic.followUpID, copyItems: diagnostic.copyItems,
      freshnessState: approval.freshnessState,
      accessibilityLabel: [diagnostic.title, body, approval.runID, approval.stageID].joined(separator: ", "),
      affordance: p085Affordance,
      presentationContract: approval.presentationContract, presentationContext: approval.presentationContext,
      presentationState: approval.presentationState, presentationActions: acceptsDecision ? approval.availableActions : []
    )
  }
}

enum P031RunDetailPresenter {
  nonisolated static func presentation(
    for detail: P031RunDetailReadModel, currentFreshness: P031FreshnessSnapshot, checkedAt: Date,
    writePathGuideState: P031ExternalWritePathGuideState = .unavailable
  ) -> P031RunDetailPresentation {
    let run = detail.run
    let runRow = run.map(P031RunsHomePresenter.rowPresentation)
    let stageByExecutionID = Dictionary(uniqueKeysWithValues: detail.stages.map { ($0.id, $0) })
    let artifactViewerRows = artifactViewerRows(for: detail.ordinaryArtifacts, stages: detail.stages)
    return P031RunDetailPresentation(
      title: runRow?.title ?? "Run unavailable",
      runID: run?.id,
      workflowLabel: runRow?.workflowLabel,
      statusLabel: run.map { P031ThinPresentationFormatting.titleCase($0.status) } ?? "Unavailable",
      progressLabel: runRow?.progressLabel,
      pendingApprovalsLabel: runRow?.pendingApprovalsLabel,
      rolloutDecisionSummary: run?.rolloutDecisionSummary,
      ideaContext: P031IdeaContextPresenter.presentation(for: detail.idea, fallbackRun: run),
      stageTransitions: detail.stages.map { P031StageTransitionPresenter.presentation(for: $0) },
      stageTopology: detail.runStageTopology.map(P031StageTopologyPresenter.presentation),
      approvalRows: detail.approvalsForRun.map { P031ApprovalInboxPresenter.rowPresentation(for: $0, writePathGuideState: writePathGuideState) },
      artifactRows: detail.ordinaryArtifacts.map(P031ArtifactPresenter.presentation),
      artifactViewerRows: artifactViewerRows,
      reportRows: detail.reportMetadata.map(ReportMetadataRowPresenter.presentation),
      activeAgentTimelineEntries: activeAgentTimelineEntries(from: detail.activeAgentExecutions, stageByExecutionID: stageByExecutionID, topology: detail.runStageTopology),
      catalogContext: run.map(P031CatalogContextPresenter.presentation),
      closeoutReadiness: run?.closeoutReadinessSummary.map { P077CloseoutReadinessPresenter.presentation(for: $0) },
      implementationCompletion: P088ImplementationCompletionPresenter.presentationIfPresent(for: run?.implementationCompletion),
      sideEffectReadback: P078SideEffectReadbackPresenter.presentationIfPresent(for: run?.sideEffectReadback),
      continuationReadback: P086ContinuationReadbackPresenter.presentationIfPresent(records: detail.continuations, metrics: detail.continuationMetricsSummary),
      outputContractRepair: P031OutputContractRepairReadbackPresenter.presentationIfPresent(from: detail.stages),
      escalationChains: detail.runEscalationReadback?.chains ?? [],
      escalationTraceJSONRedacted: detail.runEscalationReadback?.chains.compactMap(\.escalationTraceJSONRedacted).first,
      stageExecutions: detail.stages.flatMap(\.executions),
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: detail.freshnessStates),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runDetail),
      emptyStateTitle: { if case .none = run { return "Run unavailable" }; return nil }(),
      errorDescription: nil, rawStatus: run?.status ?? "unavailable", failedStages: run?.failedStages ?? 0
    )
  }

  nonisolated private enum P031OutputContractRepairReadbackPresenter {
    static func presentationIfPresent(from stages: [P031StageReadModel]) -> OutputContractRepairPresentation? {
      stages.flatMap(\.executions).compactMap(\.outputContractRepair)
        .min { severityRank($0.status) < severityRank($1.status) }
        .map(OutputContractRepairPresenter.presentation)
    }

    private static func severityRank(_ status: OutputContractRepairStatus) -> Int {
      switch status {
      case .blocked: 0
      case .failed: 1
      case .inProgress: 2
      case .recovered: 3
      case .skipped: 4
      case .cancelled: 5
      case .notAttempted: 6
      case .unknownDiagnostic: 7
      }
    }
  }

  nonisolated private static func activeAgentTimelineEntries(
    from executions: [P031ActiveAgentExecutionReadModel],
    stageByExecutionID: [String: P031StageReadModel],
    topology: [P031RunStageTopologyReadModel]
  ) -> [P031ActiveAgentTimelinePresentation] {
    let policy = CodexModelVariantPolicyLoader.loadBundled()
    let trim = P031ThinPresentationFormatting.trimmed
    return executions.compactMap { execution in
      guard execution.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "running",
            execution.completedAt == nil,
            let startedAt = P031ReadBoundaryDateParser.date(from: execution.startedAt)
      else { return nil }

      let stage = stageByExecutionID[execution.stageExecutionID]
      let providerModel = [execution.provider, execution.model].compactMap(trim).joined(separator: " ")
      let stageLabel = trim(execution.stageLabel) ?? trim(stage?.label)
      let detail = [providerModel.isEmpty ? nil : "Running via \(providerModel)", stageLabel.map { "Active in \($0)" }].compactMap { $0 }.joined(separator: " · ")
      let derivedTitle = execution.agentID.replacingOccurrences(of: "_", with: " ").split(separator: " ").map { $0.prefix(1).uppercased() + $0.dropFirst() }.joined(separator: " ")
      let candidates = stage.map { s in
        topology.filter { $0.stageID == s.stageID }.flatMap(\.occurrences)
          .map { P031PlannedAssignmentCandidate(agentID: $0.agentID, provider: $0.provider, model: $0.model, effort: $0.effort) }
      } ?? []
      let plannedAssignment = P031PlannedAssignmentMatcher.presentation(agentID: execution.agentID, provider: execution.provider, model: execution.model, candidates: candidates, policy: policy)

      return P031ActiveAgentTimelinePresentation(
        id: "active-agent-\(execution.id)",
        title: trim(execution.agentTitle) ?? (derivedTitle.isEmpty ? execution.agentID : derivedTitle),
        detail: detail.isEmpty ? "Agent is running" : detail,
        timestamp: P031ReadBoundaryDateParser.date(from: execution.lastEventAt) ?? startedAt,
        stageID: stage?.stageID, providerID: execution.provider, modelID: execution.model,
        plannedAssignment: plannedAssignment, stageLabel: stageLabel, taskLabel: execution.taskLabel,
        status: execution.status, eventCount: execution.eventCount, selectionOrder: execution.selectionOrder,
        selectionUnavailableReason: execution.selectionUnavailableReason, agentID: execution.agentID,
        sessionID: execution.sessionGenerationID ?? execution.sessionLineageID,
        agentExecutionID: execution.id, stageExecutionID: execution.stageExecutionID, attemptIndex: stage?.attemptNumber ?? 1
      )
    }
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031RunDetailPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return P031RunDetailPresentation(
      title: "Run unavailable", runID: nil, workflowLabel: nil, statusLabel: "Unavailable",
      progressLabel: nil, pendingApprovalsLabel: nil, rolloutDecisionSummary: nil, ideaContext: nil,
      stageTransitions: [], approvalRows: [], artifactRows: [], artifactViewerRows: [], reportRows: [],
      catalogContext: nil, closeoutReadiness: nil, implementationCompletion: nil, sideEffectReadback: nil,
      continuationReadback: nil, freshness: freshness,
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .runDetail),
      emptyStateTitle: nil, errorDescription: desc, rawStatus: "unavailable", failedStages: 0
    )
  }

  nonisolated static func artifactViewerRows(
    for artifacts: [P031ArtifactReadModel], stages: [P031StageReadModel]
  ) -> [P031ArtifactViewerPresentation] {
    guard !artifacts.isEmpty else { return [] }
    let stageByExecutionID = Dictionary(uniqueKeysWithValues: stages.map { ($0.id, $0) })
    let stageWindows = stageExecutionWindowsByStageID(stages)
    return artifacts.map { artifact in
      let sourceStage = artifact.sourceStageExecutionID.flatMap { stageByExecutionID[$0] }
      return P031ArtifactViewerPresenter.presentation(
        for: artifact,
        stage: sourceStage ?? stageExecution(for: artifact, windowsByStageID: stageWindows)
      )
    }
  }

  private nonisolated static func stageExecutionWindowsByStageID(_ stages: [P031StageReadModel]) -> [String: [P031StageExecutionWindow]] {
    let withStart = stages.compactMap { s in P031ReadBoundaryDateParser.date(from: s.startedAt).map { (stage: s, startedAt: $0) } }
    return Dictionary(grouping: withStart, by: { $0.stage.stageID }).mapValues { entries in
      let sorted = entries.sorted { $0.startedAt != $1.startedAt ? $0.startedAt < $1.startedAt : $0.stage.isEarlierExecution(than: $1.stage) }
      return sorted.enumerated().map { i, e in
        P031StageExecutionWindow(stage: e.stage, startedAt: e.startedAt, nextStartedAt: sorted.indices.contains(i + 1) ? sorted[i + 1].startedAt : nil)
      }
    }
  }

  private nonisolated static func stageExecution(for artifact: P031ArtifactReadModel, windowsByStageID: [String: [P031StageExecutionWindow]]) -> P031StageReadModel? {
    guard let createdAt = P031ReadBoundaryDateParser.date(from: artifact.createdAt), let windows = windowsByStageID[artifact.stageID] else { return nil }
    return windows.last { $0.contains(createdAt) }?.stage
  }
}

private struct P031StageExecutionWindow: Equatable, Sendable {
  let stage: P031StageReadModel, startedAt: Date, nextStartedAt: Date?
  nonisolated func contains(_ date: Date) -> Bool { date >= startedAt && (nextStartedAt.map { date < $0 } ?? true) }
}

enum P031ReadBoundaryDateParser {
  nonisolated private static let fractionalFormatterKey = "chainworks.p031.readBoundaryDateParser.fractional"
  nonisolated private static let standardFormatterKey = "chainworks.p031.readBoundaryDateParser.standard"

  nonisolated static func date(from value: String?) -> Date? {
    guard let value, !value.isEmpty else { return nil }
    return formatter(for: fractionalFormatterKey, options: [.withInternetDateTime, .withFractionalSeconds]).date(from: value)
      ?? formatter(for: standardFormatterKey, options: [.withInternetDateTime]).date(from: value)
  }

  nonisolated private static func formatter(for key: String, options: ISO8601DateFormatter.Options) -> ISO8601DateFormatter {
    if let cached = Thread.current.threadDictionary[key] as? ISO8601DateFormatter { return cached }
    let f = ISO8601DateFormatter(); f.formatOptions = options
    Thread.current.threadDictionary[key] = f
    return f
  }
}

private extension P031StageReadModel {
  nonisolated func isEarlierExecution(than other: P031StageReadModel) -> Bool {
    let li = iteration ?? Int.min, ri = other.iteration ?? Int.min
    if li != ri { return li < ri }
    let la = attemptNumber ?? Int.min, ra = other.attemptNumber ?? Int.min
    return la != ra ? la < ra : id.localizedStandardCompare(other.id) == .orderedAscending
  }
}

enum P031StageDetailPresenter {
  nonisolated static func presentation(for detail: P031StageDetailReadModel, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031StageDetailPresentation {
    .init(
      stage: detail.stage.map { P031StagePresenter.presentation(for: $0) },
      freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: detail.freshnessStates),
      refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .stageDetail),
      emptyStateTitle: detail.stage.map { _ in nil } ?? "Stage unavailable", errorDescription: nil
    )
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031StageDetailPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return .init(stage: nil, freshness: freshness, refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .stageDetail), emptyStateTitle: nil, errorDescription: desc)
  }
}

enum P031StagePresenter {
  nonisolated static func presentation(for stage: P031StageReadModel, now: Date = Date()) -> P031StageSummaryPresentation {
    let iterationLabel = P031ThinPresentationFormatting.iterationAttemptLabel(iteration: stage.iteration, attemptNumber: stage.attemptNumber)
    let badgeLabels = [
      stage.hasPendingApproval == true ? "Approval pending" : nil, stage.hasValidationFailure == true ? "Validation failure" : nil,
      stage.hasArtifacts == true ? "Artifacts" : nil, stage.projectionLag ? "Projection lag" : nil,
    ].compactMap { $0 }
    let statusLabel = P031ThinPresentationFormatting.titleCase(stage.status)
    let timing = P031ThinPresentationFormatting.stageTimingLabels(startedAt: stage.startedAt, completedAt: stage.completedAt, now: now)
    let accessibilityParts = ([stage.label, statusLabel, iterationLabel, timing.started, timing.completed, timing.duration] as [String?]).compactMap { $0 } + badgeLabels
    return P031StageSummaryPresentation(
      stageExecutionID: stage.id, title: stage.label, statusLabel: statusLabel, iterationLabel: iterationLabel,
      startedLabel: timing.started, completedLabel: timing.completed, durationLabel: timing.duration,
      badgeLabels: badgeLabels, freshnessState: stage.freshnessState, accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }
}

enum P031IdeaContextPresenter {
  nonisolated static func presentation(for idea: P031IdeaReadModel?, fallbackRun run: P031RunRowReadModel?) -> P031IdeaContextPresentation? {
    guard let ideaID = idea?.id ?? run?.ideaID else { return nil }
    let rawTitle = idea?.title ?? run?.ideaTitle ?? "Idea \(ideaID)"
    let title = rawTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "Idea \(ideaID)" : rawTitle
    let statusLabel = idea?.status.map(P031ThinPresentationFormatting.titleCase), projectKey = idea?.projectKey ?? run?.projectKey
    return P031IdeaContextPresentation(
      id: ideaID, title: title, statusLabel: statusLabel, projectKey: projectKey,
      body: idea?.body, createdAt: idea?.createdAt, archivedAt: idea?.archivedAt,
      accessibilityLabel: [title, statusLabel, projectKey.map { "Project \($0)" }].compactMap { $0 }.joined(separator: ", ")
    )
  }
}

enum P031StageTransitionPresenter {
  nonisolated static func presentation(for stage: P031StageReadModel, now: Date = Date()) -> P031StageTransitionPresentation {
    let statusText = P031ThinPresentationFormatting.titleCase(stage.status)
    let attemptText = P031ThinPresentationFormatting.iterationAttemptLabel(iteration: stage.iteration, attemptNumber: stage.attemptNumber)
    let timing = P031ThinPresentationFormatting.stageTimingLabels(startedAt: stage.startedAt, completedAt: stage.completedAt, now: now)
    let evidenceLabels = [
      stage.hasArtifacts == true ? "Artifacts" : nil, stage.hasPendingApproval == true ? "Approval" : nil,
      stage.hasValidationFailure == true ? "Validation" : nil, stage.settlementKind.map(P031ThinPresentationFormatting.titleCase),
    ].compactMap { $0 }
    let accessibilityParts = [stage.label, statusText, attemptText, timing.started, timing.completed, timing.duration].compactMap { $0 } + evidenceLabels
    return P031StageTransitionPresentation(
      stageExecutionID: stage.id, stageTitle: stage.label, statusText: statusText, attemptText: attemptText,
      startedLabel: timing.started, completedLabel: timing.completed, durationLabel: timing.duration,
      connectorState: connectorState(for: stage), evidenceLabels: P031ThinPresentationFormatting.uniqueLabels(evidenceLabels),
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
    let startedAt = P031ReadBoundaryDateParser.date(from: node.startedAt), completedAt = P031ReadBoundaryDateParser.date(from: node.completedAt)
    return P031StageTopologyPresentation(
      stageID: node.stageID, ordinal: node.order, title: node.label, ownerAgentID: node.ownerAgentID, ownerAgentTitle: node.ownerAgentTitle,
      status: node.status, statusText: P031ThinPresentationFormatting.titleCase(node.status), isCurrent: node.isCurrent,
      iterationText: node.iteration.map { "Iteration \($0)" }, attemptText: node.attemptNumber.map { "Attempt \($0)" }, attemptNumber: node.attemptNumber,
      startedLabel: startedAt.map { "Started \(P031ThinPresentationFormatting.compactTimestamp($0))" },
      completedLabel: completedAt.map { "\(terminalTimestampVerb(for: node.status)) \(P031ThinPresentationFormatting.compactTimestamp($0))" },
      durationLabel: P031ThinPresentationFormatting.durationLabel(startedAt: startedAt, completedAt: completedAt, now: Date()),
      approvalRequired: node.approvalRequired, artifactCount: node.artifactCount, communicationCount: node.communicationCount,
      occurrences: node.occurrences.map { occ in
        let planned = CodexPlannedAssignmentFormatter.presentation(provider: occ.provider, model: occ.model, effort: occ.effort, policy: policy)
        return P031StageTopologyOccurrencePresentation(
          agentID: occ.agentID, agentTitle: occ.agentTitle, taskName: occ.taskName, statusText: P031ThinPresentationFormatting.titleCase(occ.status),
          providerLabel: planned.visualSuffix, plannedAssignment: planned,
          executionCountLabel: occ.executionCount > 0 ? "\(occ.executionCount) attempt\(occ.executionCount == 1 ? "" : "s")" : nil
        )
      },
      transitions: node.transitions.map { .init(toStageID: $0.toStageID, toLabel: $0.toLabel ?? $0.toStageID, detail: $0.detail) }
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
  nonisolated static func presentation(for artifact: P031ArtifactReadModel, stage: P031StageReadModel? = nil) -> P031ArtifactViewerPresentation {
    let normalizedFormat = artifact.format.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    let payloadText = P031ThinPresentationFormatting.trimmed(artifact.payloadText)
    let renderMode: P031ArtifactRenderMode, preparedPreview: ArtifactPreparedPreview?
    switch artifact.payloadAvailabilityState {
    case .metadataOnly, .payloadDeferred: renderMode = .metadataOnly; preparedPreview = nil
    case .generating, .unavailable: renderMode = .unavailable; preparedPreview = nil
    case .available:
      if let payloadText {
        let preview = makePreparedPreview(forPayload: payloadText, normalizedFormat: normalizedFormat, artifactName: artifact.name)
        renderMode = Self.renderMode(forIntent: preview.intent); preparedPreview = preview
      } else { renderMode = .unavailable; preparedPreview = nil }
    }
    let subtitle = artifact.detailSubtitle
    let diagnostic = P085AffordancePresenter.diagnosticAffordance(diagnosticID: artifact.diagnosticID, serverDebugDetail: artifact.serverDebugDetail, freshnessState: P085FreshnessState(artifact.freshnessState))
    let guardedDebugDetail = (diagnostic.isAvailable && artifact.payloadUnavailableReasonCode != .notAuthorized) ? diagnostic.serverDebugDetail : nil
    let payloadUnavailableReason = guardedDebugDetail ?? artifact.payloadUnavailableReasonCode?.rawValue ?? (payloadText != nil ? nil : "Payload content is not exposed through GraphQL")
    let accessibilityParts = [artifact.name, subtitle, P031ThinPresentationFormatting.titleCase(artifact.payloadAvailabilityState.rawValue), payloadUnavailableReason].compactMap { $0 }.filter { !$0.isEmpty }
    return P031ArtifactViewerPresentation(
      artifactID: artifact.id, stageID: artifact.stageID, stageExecutionID: stage?.id ?? artifact.sourceStageExecutionID,
      stageLabel: stage?.label, iteration: stage?.iteration, attemptNumber: stage?.attemptNumber,
      agentID: artifact.agentID, sourceAgentExecutionID: artifact.sourceAgentExecutionID,
      contractID: artifact.contractID, format: artifact.format, title: artifact.name, subtitle: subtitle,
      renderMode: renderMode, payloadState: artifact.payloadAvailabilityState, preparedPreview: preparedPreview,
      unavailableReason: { switch renderMode { case .metadataOnly, .unavailable: return payloadUnavailableReason; default: return nil } }(),
      freshnessState: artifact.freshnessState, accessibilityLabel: accessibilityParts.joined(separator: ", ")
    )
  }

  nonisolated private static func makePreparedPreview(forPayload payloadText: String, normalizedFormat: String, artifactName: String) -> ArtifactPreparedPreview {
    let format: ArtifactFormat = switch normalizedFormat {
    case "markdown", "md": .markdown
    case "diff", "patch": .diff
    case "report": .report
    default: .json
    }
    let context = ArtifactRenderContext.explicitNamed(format: format, artifactName: artifactName)
    return ArtifactPreviewPolicy.prepare(content: payloadText, intent: ArtifactPresentationIntent.resolve(content: payloadText, context: context))
  }

  nonisolated private static func renderMode(forIntent intent: ArtifactPresentationIntent) -> P031ArtifactRenderMode {
    switch intent {
    case .markdownDocument: .markdown
    case .jsonTree: .json
    case .diff: .diff
    case .plainText: .plainText
    }
  }
}

enum P031CatalogContextPresenter {
  nonisolated static func presentation(for run: P031RunRowReadModel) -> P031CatalogContextPresentation {
    let workflowTitle = run.workflowTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "Workflow unavailable" : run.workflowTitle
    let statusText = (run.workflowSnapshotHash == nil && run.catalogSnapshotHash == nil) ? "Catalog snapshot content unavailable through GraphQL" : "Snapshot metadata available"
    let accessibilityParts = [run.workflowID, workflowTitle, run.workflowSnapshotHash.map { "Workflow snapshot \($0)" }, run.catalogSnapshotHash.map { "Catalog snapshot \($0)" }, statusText].compactMap { $0 }
    return .init(workflowID: run.workflowID, workflowTitle: workflowTitle, workflowSnapshotHash: run.workflowSnapshotHash, catalogSnapshotHash: run.catalogSnapshotHash, statusText: statusText, accessibilityLabel: accessibilityParts.joined(separator: ", "))
  }
}

enum P031ArtifactPresenter {
  nonisolated static func presentation(for artifact: P031ArtifactReadModel) -> P031ArtifactSummaryPresentation {
    let payload = PayloadUnavailableReasonPresenter.presentation(for: artifact.reportMetadataReadModel)
    let detailLabel = artifact.detailSubtitle
    let p085Affordance = P085AffordancePresenter.artifactListAffordance(for: artifact)
    let accessibilityParts = [artifact.name, detailLabel, p085Affordance.label, P031ThinPresentationFormatting.freshnessAccessibilityLabel(artifact.freshnessState)].compactMap { $0 }.filter { !$0.isEmpty }
    return P031ArtifactSummaryPresentation(
      artifactID: artifact.id, title: artifact.name, detailLabel: detailLabel,
      payloadAvailabilityLabel: p085Affordance.label, payloadAvailabilitySymbolName: payload.symbolName,
      canOpenPayload: payload.canOpenPayload, diagnosticCopyItems: payload.copyItems,
      freshnessState: artifact.freshnessState, accessibilityLabel: accessibilityParts.joined(separator: ", "), affordance: p085Affordance
    )
  }
}

enum P031ArtifactListPresenter {
  nonisolated static func presentation(for artifacts: [P031ArtifactReadModel], currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ArtifactListPresentation {
    let rows = artifacts.map(P031ArtifactPresenter.presentation)
    return .init(rows: rows, freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: artifacts.map(\.freshnessState)), refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .artifacts), emptyStateTitle: rows.isEmpty ? "No artifacts" : nil, errorDescription: nil)
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ArtifactListPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return .init(rows: [], freshness: freshness, refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .artifacts), emptyStateTitle: nil, errorDescription: desc)
  }
}

enum P031ReportMetadataListPresenter {
  nonisolated static func presentation(for reports: [P031ReportMetadataReadModel], currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ReportMetadataListPresentation {
    let rows = reports.map(ReportMetadataRowPresenter.presentation)
    return .init(rows: rows, freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: reports.map(\.freshnessState)), refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .reportMetadata), emptyStateTitle: rows.isEmpty ? "No report metadata" : nil, errorDescription: nil)
  }

  nonisolated static func errorPresentation(error: Error, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031ReportMetadataListPresentation {
    let (freshness, desc) = P031ThinPresentationFormatting.failedFreshness(error: error, current: currentFreshness, checkedAt: checkedAt)
    return .init(rows: [], freshness: freshness, refreshFeedbackText: P031ReadRefreshPresenter.feedbackText(for: .reportMetadata), emptyStateTitle: nil, errorDescription: desc)
  }
}

enum P031DaemonLifecyclePresenter {
  nonisolated static func presentation(for status: P031DaemonStatusReadModel, currentFreshness: P031FreshnessSnapshot, checkedAt: Date) -> P031DaemonLifecyclePresentation {
    let detailParts = [status.pid.map { "PID \($0)" }, status.restartCountSinceBoot.map { "\($0) restarts since boot" }, status.buildSHA.map { "Build \($0)" }].compactMap { $0 }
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
      copyItems: copyItems, freshness: P031ThinPresentationFormatting.freshnessSnapshot(currentFreshness: currentFreshness, checkedAt: checkedAt, states: [.live]),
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
  let store: Store, writePathGuideState: P031ExternalWritePathGuideState
  let writePathGuideSummary: P031OperatorWritePathGuideSummaryPresentation, writePathGuideErrorDescription: String?

  init(store: Store, writePathGuideState: P031ExternalWritePathGuideState = .unavailable) {
    self.store = store; self.writePathGuideState = writePathGuideState
    self.writePathGuideSummary = P031OperatorWritePathGuidePresenter.unavailablePresentation(); self.writePathGuideErrorDescription = nil
  }

  init(store: Store, writePathGuideData: Data?) {
    let r = P031OperatorWritePathGuideResolver.resolve(from: writePathGuideData)
    self.store = store; self.writePathGuideState = r.approvalResolutionState
    self.writePathGuideSummary = r.summaryPresentation; self.writePathGuideErrorDescription = r.errorDescription
  }

  nonisolated func loadOperatorWritePathGuideSummary() -> P031OperatorWritePathGuideSummaryPresentation { writePathGuideSummary }

  private nonisolated func load<Result, Presentation>(_ fetch: () async throws -> Result, present: (Result) -> Presentation, onError: (Error) -> Presentation) async -> Presentation {
    do { return present(try await fetch()) } catch { return onError(error) }
  }

  private nonisolated func load<Result, Presentation>(
    currentFreshness: P031FreshnessSnapshot, checkedAt: Date,
    _ fetch: () async throws -> Result,
    present: (Result, P031FreshnessSnapshot, Date) -> Presentation,
    onError: (Error, P031FreshnessSnapshot, Date) -> Presentation
  ) async -> Presentation {
    await load(fetch, present: { present($0, currentFreshness, checkedAt) }, onError: { onError($0, currentFreshness, checkedAt) })
  }

  nonisolated func loadRunsHome(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date(), showFirstRunOrientation: Bool = false) async -> P031RunsHomePresentation {
    await load(
      { try await store.fetchRuns() },
      present: { P031RunsHomePresenter.presentation(for: $0, currentFreshness: currentFreshness, checkedAt: checkedAt, writePathGuideState: writePathGuideState, showFirstRunOrientation: showFirstRunOrientation) },
      onError: { P031RunsHomePresenter.errorPresentation(error: $0, currentFreshness: currentFreshness, checkedAt: checkedAt, writePathGuideState: writePathGuideState, showFirstRunOrientation: showFirstRunOrientation) }
    )
  }

  nonisolated func loadRunDetail(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031RunDetailPresentation {
    await load(currentFreshness: currentFreshness, checkedAt: checkedAt, {
      let detail = try await store.fetchRunDetail(runID: runID)
      guard detail.idea == nil, let ideaID = detail.run?.ideaID else { return detail }
      let idea = try? await store.fetchIdea(id: ideaID)
      return detail.with(run: detail.run.map { $0.withIdeaTitle(idea?.title) }, idea: idea)
    },
    present: { P031RunDetailPresenter.presentation(for: $0, currentFreshness: $1, checkedAt: $2, writePathGuideState: writePathGuideState) },
    onError: P031RunDetailPresenter.errorPresentation)
  }

  nonisolated func loadStageDetail(stageExecutionID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031StageDetailPresentation {
    await load(currentFreshness: currentFreshness, checkedAt: checkedAt, { try await store.fetchStageDetail(stageExecutionID: stageExecutionID) }, present: P031StageDetailPresenter.presentation, onError: P031StageDetailPresenter.errorPresentation)
  }

  nonisolated func loadApprovalInbox(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031ApprovalInboxPresentation {
    await load(currentFreshness: currentFreshness, checkedAt: checkedAt, { try await store.fetchApprovalInbox() }, present: { P031ApprovalInboxPresenter.presentation(for: $0, currentFreshness: $1, checkedAt: $2, writePathGuideState: writePathGuideState) }, onError: P031ApprovalInboxPresenter.errorPresentation)
  }

  nonisolated func loadArtifacts(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031ArtifactListPresentation {
    await load(currentFreshness: currentFreshness, checkedAt: checkedAt, { try await store.fetchArtifacts(runID: runID) }, present: P031ArtifactListPresenter.presentation, onError: P031ArtifactListPresenter.errorPresentation)
  }

  nonisolated func loadTimelineArtifactRows(runID: String) async -> [P031ArtifactViewerPresentation]? {
    do {
      let artifacts = try await store.fetchArtifacts(runID: runID).filter { !$0.isReportMetadata }
      guard !artifacts.isEmpty else { return [] }
      let stages = try await store.fetchStages(runID: runID)
      return P031RunDetailPresenter.artifactViewerRows(for: artifacts, stages: stages)
    } catch {
      return nil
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
    (try? await store.fetchTimelineRawDetail(handle: handle))
      ?? P031TimelineRawDetailReadModel(status: .unavailable, rawDetail: nil, rawDetailBytes: nil, rawDetailDigest: nil, errorReason: .storageUnavailable)
  }

  nonisolated func loadHumanFile(_ reference: P117HumanFileReference) async -> P117HumanReadResult<P117HumanFile> {
    do {
      if let file = try await store.fetchHumanFile(versionID: reference.versionID) {
        return file.metadata.versionID == reference.versionID ? .value(file) : .failed
      }
      // Older material has the ID of its approval. Newer material has its own, which only the approval names.
      guard case .approval(let approvalID) = reference,
            let versionID = try await store.fetchApprovalMaterialVersion(approvalID: approvalID),
            let file = try await store.fetchHumanFile(versionID: versionID) else { return .unavailable }
      guard file.metadata.versionID == versionID, file.metadata.approvalID == approvalID else { return .failed }
      return .value(file)
    } catch {
      return .failure(for: error)
    }
  }

  nonisolated func loadReportMetadata(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031ReportMetadataListPresentation {
    await load(currentFreshness: currentFreshness, checkedAt: checkedAt, { try await store.fetchReportMetadata(runID: runID) }, present: P031ReportMetadataListPresenter.presentation, onError: P031ReportMetadataListPresenter.errorPresentation)
  }

  nonisolated func loadDaemonLifecycle(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) async -> P031DaemonLifecyclePresentation {
    await load(currentFreshness: currentFreshness, checkedAt: checkedAt, { try await store.fetchDaemonStatus() }, present: P031DaemonLifecyclePresenter.presentation, onError: P031DaemonLifecyclePresenter.errorPresentation)
  }
}

struct P031ThinWorkflowSubscriptionCoordinator<Store: P031WorkflowReadStore>: Sendable {
  let store: Store

  nonisolated func runStatusPresentations(runID: String, currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) throws -> AsyncThrowingStream<P031RunStatusSubscriptionPresentation, Error> {
    try store.subscribeToRunStatusChanges(runID: runID).map { P031RunStatusSubscriptionPresenter.presentation(for: $0, currentFreshness: currentFreshness, checkedAt: checkedAt) }
  }
  nonisolated func allRunStatusPresentations(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) throws -> AsyncThrowingStream<P031RunStatusSubscriptionPresentation, Error> {
    try store.subscribeToRunStatusChanges(runID: nil).map { P031RunStatusSubscriptionPresenter.presentation(for: $0, currentFreshness: currentFreshness, checkedAt: checkedAt) }
  }
  nonisolated func runtimeTimelinePresentations(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineEventPresentation, Error> {
    try store.subscribeToRuntimeTimeline(runID: runID).compactMap(P031RuntimeTimelineEventPresenter.presentation)
  }
  nonisolated func runtimeTimelineStream(runID: String) throws -> AsyncThrowingStream<P031RuntimeTimelineStreamItem, Error> {
    try store.subscribeToRuntimeTimelineStream(runID: runID)
  }
  nonisolated func daemonLifecyclePresentations(currentFreshness: P031FreshnessSnapshot, checkedAt: Date = Date()) throws -> AsyncThrowingStream<P031DaemonLifecyclePresentation, Error> {
    try store.subscribeToDaemonStatus().map { P031DaemonLifecyclePresenter.presentation(for: $0, currentFreshness: currentFreshness, checkedAt: checkedAt) }
  }
}

private enum P031ThinPresentationFormatting {
  nonisolated private static let timestampFormatter = makeUTCFormatter("yyyy-MM-dd HH:mm")
  nonisolated private static let compactTimestampFormatter = makeUTCFormatter("HH:mm")

  nonisolated private static func makeUTCFormatter(_ format: String) -> DateFormatter {
    let f = DateFormatter(); f.calendar = Calendar(identifier: .gregorian)
    f.locale = Locale(identifier: "en_US_POSIX"); f.timeZone = TimeZone(secondsFromGMT: 0); f.dateFormat = format
    return f
  }

  nonisolated static func trimmed(_ value: String?) -> String? {
    guard let t = value?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }; return t
  }

  nonisolated static func isReportMetadata(format: String?, reportKind: String?) -> Bool {
    format?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "report" || trimmed(reportKind) != nil
  }

  nonisolated static func failedFreshness(error: Error, current: P031FreshnessSnapshot, checkedAt: Date) -> (P031FreshnessSnapshot, String) {
    let desc = P031ReadErrorPresenter.description(for: error)
    return (WorkflowFreshnessReducer.reduce(current, event: .refreshFailed(checkedAt: checkedAt, reason: desc)), desc)
  }

  nonisolated static func iterationAttemptLabel(iteration: Int?, attemptNumber: Int?) -> String? {
    if let i = iteration, let a = attemptNumber { return "Iteration \(i), attempt \(a)" }
    return iteration.map { "Iteration \($0)" }
  }

  nonisolated static func stageTimingLabels(startedAt rawStart: String?, completedAt rawEnd: String?, now: Date) -> (started: String?, completed: String?, duration: String?) {
    let s = P031ReadBoundaryDateParser.date(from: rawStart), c = P031ReadBoundaryDateParser.date(from: rawEnd)
    return (s.map { "Started: \(timestamp($0))" }, c.map { "Completed: \(timestamp($0))" }, durationLabel(startedAt: s, completedAt: c, now: now))
  }

  nonisolated static func freshnessSnapshot(currentFreshness: P031FreshnessSnapshot, checkedAt: Date, states: [P031FreshnessState]) -> P031FreshnessSnapshot {
    guard let state = P031FreshnessAggregator.mostConservativeState(from: states) else {
      return WorkflowFreshnessReducer.reduce(currentFreshness, event: .refreshCompletedWithoutNewProjection(checkedAt: checkedAt, reason: "No newer projection returned"))
    }
    return WorkflowFreshnessReducer.reduce(currentFreshness, event: .serverStateReceived(state, checkedAt: checkedAt, reason: nil))
  }

  nonisolated static func titleCase(_ raw: String) -> String {
    raw.replacingOccurrences(of: "_", with: " ").split(separator: " ").map { $0.prefix(1).uppercased() + $0.dropFirst().lowercased() }.joined(separator: " ")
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

  nonisolated static func uniqueLabels(_ labels: [String]) -> [String] { var seen: Set<String> = []; return labels.filter { seen.insert($0).inserted } }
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
