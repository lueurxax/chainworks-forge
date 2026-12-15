import Foundation

enum P085MutationConflictResultCode: Equatable, Sendable {
  case alreadyResolved
  case unknown(rawValue: String)

  nonisolated static func fromRaw(_ rawValue: String) -> P085MutationConflictResultCode {
    rawValue == "already_resolved" ? .alreadyResolved : .unknown(rawValue: rawValue)
  }
}

enum P085FreshnessState: Equatable, Sendable {
  case live, refreshing, projectionLag, stale, unavailable, unauthorized
  case unknown(rawValue: String)

  nonisolated static func == (lhs: P085FreshnessState, rhs: P085FreshnessState) -> Bool {
    switch (lhs, rhs) {
    case (.live, .live), (.refreshing, .refreshing), (.projectionLag, .projectionLag),
         (.stale, .stale), (.unavailable, .unavailable), (.unauthorized, .unauthorized): true
    case (.unknown(let l), .unknown(let r)): l == r
    default: false
    }
  }

  nonisolated init(_ p031State: P031FreshnessState) {
    switch p031State {
    case .live: self = .live
    case .refreshing: self = .refreshing
    case .projectionLag: self = .projectionLag
    case .stale: self = .stale
    case .unavailable: self = .unavailable
    case .unauthorized: self = .unauthorized
    }
  }

  nonisolated static func fromRaw(_ rawValue: String) -> P085FreshnessState {
    switch rawValue {
    case "live": .live
    case "refreshing": .refreshing
    case "projection_lag": .projectionLag
    case "stale": .stale
    case "unavailable": .unavailable
    case "unauthorized": .unauthorized
    default: .unknown(rawValue: rawValue)
    }
  }
}

struct P085DiagnosticAffordanceState: Equatable, Sendable {
  let diagnosticID, serverDebugDetail: String?
  let isAvailable: Bool

  nonisolated var copyLabel: String { isAvailable ? "Copy Diagnostic ID" : "No Diagnostic Available" }
}

enum P085SupportedInteraction: String, Equatable, Sendable, CaseIterable {
  case listRow = "list_row"
  case detailPane = "detail_pane"
  case contextMenu = "context_menu"
  case keyboardDefaultOpen = "keyboard_default_open"
  case quickLookWhenDetailAuthorized = "quick_look_when_detail_authorized"
}

struct P085ArtifactAffordanceState: Equatable, Sendable {
  enum PayloadPresentation: Equatable, Sendable {
    case available(payloadText: String?)
    case metadataOnly, deferred, generating
    case unavailable(reasonCode: P031PayloadUnavailableReasonCode?)
    case unknown(rawState: String)
  }

  let artifactID, name: String
  let payloadPresentation: PayloadPresentation
  let freshnessState: P085FreshnessState
  let supportedInteractions: [P085SupportedInteraction]
  let diagnostic: P085DiagnosticAffordanceState
  let label: String
  let helpText: String?
}

enum P085ApprovalActionAvailability: Equatable, Sendable {
  case actionable
  case disabled(reasonCode: P031DisabledReasonCode?, helpText: String)
  case hidden
}

struct P085ApprovalAffordanceState: Equatable, Sendable {
  let approvalID: String
  let approveAvailability, rejectAvailability: P085ApprovalActionAvailability
  let freshnessState: P085FreshnessState
  let diagnostic: P085DiagnosticAffordanceState
  let projectionLagIsOnlyConstraint: Bool
}

struct P085FreshnessAffordanceState: Equatable, Sendable {
  let state: P085FreshnessState
  let label: String
  let canDrivePayloadAvailability, canDriveApprovalActionability: Bool
}

enum P085AffordancePresenter {
  nonisolated static func artifactListAffordance(for artifact: P031ArtifactReadModel) -> P085ArtifactAffordanceState {
    artifactAffordance(for: artifact, isDetail: false)
  }

  nonisolated static func artifactDetailAffordance(for artifact: P031ArtifactReadModel) -> P085ArtifactAffordanceState {
    artifactAffordance(for: artifact, isDetail: true)
  }

  nonisolated static func mergedAffordance(
    list: P085ArtifactAffordanceState,
    detail: P085ArtifactAffordanceState?,
    selectedArtifactID: String?
  ) -> P085ArtifactAffordanceState {
    guard let detail, let selectedID = selectedArtifactID, selectedID == list.artifactID, selectedID == detail.artifactID else { return list }
    return detail
  }

  nonisolated static func approvalAffordance(for approval: P031ApprovalReadModel) -> P085ApprovalAffordanceState {
    let freshness = P085FreshnessState(approval.freshnessState)
    return P085ApprovalAffordanceState(
      approvalID: approval.id,
      approveAvailability: actionAvailability(action: "approve", approval: approval),
      rejectAvailability: actionAvailability(action: "reject", approval: approval),
      freshnessState: freshness,
      diagnostic: diagnosticAffordance(diagnosticID: approval.diagnosticID, serverDebugDetail: approval.serverDebugDetail, freshnessState: freshness),
      projectionLagIsOnlyConstraint: approval.freshnessState == .projectionLag && approval.writePathState == .available && approval.disabledReasonCode == .projectionLag
    )
  }

  nonisolated static func freshnessAffordance(snapshot: P031FreshnessSnapshot, surface: P031ReadRefreshSurface) -> P085FreshnessAffordanceState {
    let state = P085FreshnessState(snapshot.state)
    return P085FreshnessAffordanceState(state: state, label: freshnessLabel(for: state), canDrivePayloadAvailability: false, canDriveApprovalActionability: false)
  }

  nonisolated static func diagnosticAffordance(
    diagnosticID: String?,
    serverDebugDetail: String?,
    freshnessState: P085FreshnessState
  ) -> P085DiagnosticAffordanceState {
    let isAvailable = diagnosticID != nil && freshnessState != .unauthorized
    return P085DiagnosticAffordanceState(diagnosticID: isAvailable ? diagnosticID : nil, serverDebugDetail: isAvailable ? serverDebugDetail : nil, isAvailable: isAvailable)
  }

  nonisolated static func payloadPresentation(fromRaw rawState: String, payloadText: String? = nil, reasonCode: P031PayloadUnavailableReasonCode? = nil) -> P085ArtifactAffordanceState.PayloadPresentation {
    switch rawState {
    case "available": .available(payloadText: payloadText)
    case "metadata_only": .metadataOnly
    case "payload_deferred": .deferred
    case "generating": .generating
    case "unavailable": .unavailable(reasonCode: reasonCode)
    default: .unknown(rawState: rawState)
    }
  }

  private nonisolated static func artifactAffordance(for artifact: P031ArtifactReadModel, isDetail: Bool) -> P085ArtifactAffordanceState {
    let presentation = payloadPresentation(for: artifact.payloadAvailabilityState, reasonCode: artifact.payloadUnavailableReasonCode, payloadText: artifact.payloadText)
    let freshness = P085FreshnessState(artifact.freshnessState)
    return P085ArtifactAffordanceState(
      artifactID: artifact.id,
      name: artifact.name,
      payloadPresentation: presentation,
      freshnessState: freshness,
      supportedInteractions: isDetail ? detailInteractions(for: presentation) : listInteractions(for: presentation),
      diagnostic: diagnosticAffordance(diagnosticID: artifact.diagnosticID, serverDebugDetail: artifact.serverDebugDetail, freshnessState: freshness),
      label: isDetail ? detailLabel(for: presentation, name: artifact.name) : listLabel(for: presentation, name: artifact.name),
      helpText: isDetail ? detailHelpText(for: presentation) : nil
    )
  }

  private nonisolated static func payloadPresentation(
    for state: P031PayloadAvailabilityState,
    reasonCode: P031PayloadUnavailableReasonCode?,
    payloadText: String?
  ) -> P085ArtifactAffordanceState.PayloadPresentation {
    switch state {
    case .available: .available(payloadText: payloadText)
    case .metadataOnly: .metadataOnly
    case .payloadDeferred: .deferred
    case .generating: .generating
    case .unavailable: .unavailable(reasonCode: reasonCode)
    }
  }

  private nonisolated static func listInteractions(for presentation: P085ArtifactAffordanceState.PayloadPresentation) -> [P085SupportedInteraction] {
    switch presentation {
    case .available: [.listRow, .contextMenu, .keyboardDefaultOpen, .quickLookWhenDetailAuthorized]
    case .deferred: [.listRow, .contextMenu, .keyboardDefaultOpen]
    default: [.listRow, .contextMenu]
    }
  }

  private nonisolated static func detailInteractions(for presentation: P085ArtifactAffordanceState.PayloadPresentation) -> [P085SupportedInteraction] {
    if case .available = presentation { return [.detailPane, .contextMenu, .quickLookWhenDetailAuthorized] }
    return [.detailPane, .contextMenu]
  }

  private nonisolated static func listLabel(for presentation: P085ArtifactAffordanceState.PayloadPresentation, name: String) -> String {
    switch presentation {
    case .available: name
    case .metadataOnly: "\(name) — metadata only"
    case .deferred: "\(name) — Open to preview"
    case .generating: "\(name) — Generating\u{2026}"
    case .unavailable: "\(name) — Unavailable"
    case .unknown: "\(name) — Status Unknown"
    }
  }

  private nonisolated static func detailLabel(for presentation: P085ArtifactAffordanceState.PayloadPresentation, name: String) -> String {
    switch presentation {
    case .available: name
    case .metadataOnly: "\(name) — Metadata Only"
    case .deferred: "\(name) — Preview Deferred"
    case .generating: "\(name) — Generating"
    case .unavailable: "\(name) — Preview Unavailable"
    case .unknown: "\(name) — Status Unknown"
    }
  }

  private nonisolated static func detailHelpText(for presentation: P085ArtifactAffordanceState.PayloadPresentation) -> String? {
    switch presentation {
    case .available: nil
    case .metadataOnly: "Only metadata is available for this artifact."
    case .deferred: "Preview is available but deferred. Open to load."
    case .generating: "This artifact is being generated."
    case .unavailable(let code): code.map { "Preview unavailable: \($0.rawValue)" } ?? "Preview unavailable."
    case .unknown(let raw): "Payload status unknown (\(raw)). Contact support if this persists."
    }
  }

  private nonisolated static func actionAvailability(action: String, approval: P031ApprovalReadModel) -> P085ApprovalActionAvailability {
    if let code = approval.disabledReasonCode { return .disabled(reasonCode: code, helpText: disabledHelpText(for: code)) }
    if let d = approval.decision, d != "pending", d != "requested" {
      return .disabled(reasonCode: .unsupportedAction, helpText: "Approval is already resolved.")
    }
    guard approval.writePathState == .available else {
      return .disabled(reasonCode: .writePathNotAvailable, helpText: disabledHelpText(for: .writePathNotAvailable))
    }
    guard approval.availableActions.contains(action) else {
      return .disabled(reasonCode: .unsupportedAction, helpText: disabledHelpText(for: .unsupportedAction))
    }
    return .actionable
  }

  private nonisolated static func disabledHelpText(for reason: P031DisabledReasonCode) -> String {
    switch reason {
    case .writePathNotAvailable: "Write path is not available."
    case .managedOutsideUI: "This action is managed outside the UI."
    case .ambiguousApprovalIdentity: "Approval identity is ambiguous."
    case .staleRead: "Read model is stale. Refresh and try again."
    case .projectionLag: "Projection lag detected. The action may be available after the projection catches up."
    case .unauthorized: "You are not authorized to perform this action."
    case .unsupportedAction: "This action is not supported."
    case .redacted: "This action has been redacted for security."
    case .conflict: "A conflict was detected. Refresh to see latest state."
    case .duplicate: "This action is a duplicate of an existing request."
    case .alreadyResolved: "This action has already been resolved."
    case .approvalNotActionable: "This approval is no longer actionable."
    case .observerScope: "Read-only access. Approval actions are not available."
    case .nonApprovalMutation: "GraphQL mutations are restricted to approval actions."
    case .capabilityOutOfScope: "Action Not Available."
    }
  }

  private nonisolated static func freshnessLabel(for state: P085FreshnessState) -> String {
    switch state {
    case .live: "Live"
    case .refreshing: "Refreshing\u{2026}"
    case .projectionLag: "Projection Lag"
    case .stale: "Stale"
    case .unavailable: "Unavailable"
    case .unauthorized: "Unauthorized"
    case .unknown: "Unknown"
    }
  }
}
