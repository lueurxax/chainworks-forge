import Foundation
import Combine

enum P116ReadStatus: Equatable {
    case idle
    case loading
    case loaded
    case failed(String)
}

@MainActor
final class P116HumanMaterialsModel: ObservableObject {
    @Published private(set) var files: [P116HumanFileRow] = []
    @Published private(set) var verification = P116VerificationState()
    @Published private(set) var viewedApproval: P116VerifiedMaterial?
    @Published private var displayedMaterial: OpenedMaterial?
    @Published private(set) var pendingIntents: [P116DecisionIntent] = []
    @Published private(set) var decisionHistory: [P116DecisionHistoryRow] = []
    @Published private(set) var retiredIntents: [P116RetiredIntent] = []
    @Published private(set) var fileListStatus: P116ReadStatus = .idle
    @Published private(set) var diagnosticStatus: P116ReadStatus = .idle
    @Published private(set) var diagnostic: P116RunDiagnostic?
    @Published private(set) var historyStatus: P116ReadStatus = .idle
    @Published private(set) var isOpening = false
    @Published private(set) var isSending = false
    @Published private(set) var materialError: String?
    @Published private(set) var decisionError: String?
    @Published private(set) var pendingIntentError: String?
    @Published private(set) var retiredIntentError: String?

    var displayedText: String? { displayedMaterial?.text }
    var displayedVersionID: String? { displayedMaterial?.versionID }
    var isListing: Bool { fileListStatus == .loading || historyStatus == .loading }

    private struct OpenedMaterial {
        let versionID: String
        let text: String
        let verified: P116VerifiedMaterial?

        init(versionID: String, text: String?, verified: P116VerifiedMaterial? = nil) {
            self.versionID = versionID
            self.text = text ?? "This format requires a supported viewer."
            self.verified = verified
        }
    }

    private struct Connection {
        let endpoint: DaemonClientEndpoint?
        let transport: any P031GraphQLReadTransport
        let packaged: P116DecisionDestination?
        /// What a saved decision is tied to: a store for the packaged daemon, a URL for a manual server.
        let binding: String?

        var client: P116HumanReadClient { P116HumanReadClient(transport: transport) }
    }

    private let packaged: P116OperatorConnection?
    private let manualEndpoint: DaemonClientEndpoint?
    private let manualTransport: (any P031GraphQLReadTransport)?
    private var hasReadSource: Bool { packaged != nil || manualTransport != nil }
    private let decisions: P116DecisionStore
    private let materialLoader: ((String) async throws -> P116VerifiedMaterial)?
    private(set) var runID: String?
    private var approvalIDs: Set<String> = []
    private(set) var readableApproval: P116ApprovalContext?
    private var actions: Set<String> = []
    private var historyEpoch = 0
    private var diagnosticEpoch = 0
    private var listEpoch = 0
    private var openEpoch = 0
#if DEBUG
    @Published private(set) var proofRows: [P031ApprovalInboxRowPresentation] = []
    private var proofVersions: [P116VerifiedMaterial] = []
#endif

    init(endpoint: DaemonClientEndpoint?, decisions: P116DecisionStore = .shared,
         materialLoader: ((String) async throws -> P116VerifiedMaterial)? = nil,
         graphQLTransport: (any P031GraphQLReadTransport)? = nil, packaged: P116OperatorConnection? = nil) {
        self.packaged = packaged
        self.decisions = decisions
        self.materialLoader = materialLoader
        manualEndpoint = endpoint
        manualTransport = graphQLTransport ?? endpoint.map { P031URLSessionGraphQLReadTransport(endpoint: $0) }
    }
    static func forOperator(_ connection: P116OperatorConnection) -> P116HumanMaterialsModel {
        P116HumanMaterialsModel(endpoint: nil, packaged: connection)
    }
    /// Previews and tests must not see the operator's saved decisions.
    static func noOp() -> P116HumanMaterialsModel {
        P116HumanMaterialsModel(endpoint: nil, decisions: P116DecisionStore(directory: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)))
    }

    private func connection(for savedBinding: String? = nil) async throws -> Connection {
        guard let packaged else {
            let binding = manualEndpoint?.baseURL.absoluteString
            guard savedBinding == nil || savedBinding == binding, let manualTransport else { throw P116PresentationError.unavailable }
            return Connection(endpoint: manualEndpoint, transport: manualTransport, packaged: nil, binding: binding)
        }
        let current = packaged.discover()
        // A command saved for an exact URL keeps that URL, with the same principal check.
        if let savedBinding, savedBinding == current.endpoint.baseURL.absoluteString {
            return Connection(endpoint: current.endpoint, transport: packaged.transport(current.endpoint), packaged: current, binding: savedBinding)
        }
        let (destination, identity) = try await packaged.resolve()
        guard savedBinding == nil || savedBinding == identity.storeBinding else { throw P116PresentationError.unresolvedIntent }
        return Connection(endpoint: destination.endpoint, transport: packaged.transport(destination.endpoint),
                          packaged: destination, binding: identity.storeBinding)
    }

    /// Asks the server that is about to receive the command. For the packaged daemon this is
    /// the second reading: store, principal and discovery must all still match the first.
    private func confirmedPrincipal(_ connection: Connection) async throws -> String {
        guard let packaged, let destination = connection.packaged else { return try await connection.client.identity().operatorPrincipalId }
        return try await packaged.identify(destination).operatorPrincipalId
    }

    func observe(runID: String?, rows: [P031ApprovalInboxRowPresentation], fresh: Bool) {
        if self.runID != runID {
            self.runID = runID
            listEpoch += 1
            historyEpoch += 1
            diagnosticEpoch += 1
            diagnostic = nil
            diagnosticStatus = .idle
            openEpoch += 1
            files = []
            displayedMaterial = nil
            viewedApproval = nil
            materialError = nil
            decisionError = nil
            pendingIntentError = nil
            retiredIntentError = nil
            pendingIntents = []
            decisionHistory = []
            retiredIntents = []
            fileListStatus = .idle
            historyStatus = .idle
            isOpening = false
            verification.observe(nil)
        }
        approvalIDs = Set(rows.map(\.approvalID))
        let row = rows.first { $0.presentationContract == "immutable_v1" && $0.presentationContext?.runID == runID }
        actions = fresh ? Set(row?.presentationActions ?? []) : []
        let readable = fresh ? row?.presentationContext : nil
        let next = actions.isEmpty ? nil : readable
        if readableApproval != readable || verification.current != next {
            openEpoch += 1
            isOpening = false
        }
        readableApproval = readable
        verification.observe(next)
        reloadPending()
    }

    private func reloadPending() {
        guard let runID else { return }
        do {
            pendingIntents = try decisions.pending(runID: runID).sorted { $0.callerRequestID < $1.callerRequestID }
            pendingIntentError = nil
        } catch { pendingIntentError = error.localizedDescription }

        do {
            let ids = approvalIDs.union(files.compactMap(\.approvalId)).union(decisionHistory.map(\.id))
                .union(pendingIntents.map(\.context.approvalID))
            retiredIntents = try ids.flatMap { try decisions.history(approvalID: $0) }
                .filter { $0.intent.context.runID == runID }.sorted { $0.resolvedAt > $1.resolvedAt }
            retiredIntentError = nil
        } catch { retiredIntentError = error.localizedDescription }
    }

    func loadList(runID requestedRun: String? = nil) async {
        guard let runID, requestedRun == nil || requestedRun == runID else { return }
        async let files: Void = loadFiles(runID: runID)
        async let history: Void = loadHistory(runID: runID)
        _ = await (files, history)
    }

    private func loadFiles(runID requestedRun: String) async {
        guard hasReadSource, let runID, runID == requestedRun else { return }
        listEpoch += 1
        let epoch = listEpoch
        fileListStatus = .loading
        do {
            let result = try await connection().client.list(runID: runID)
            guard epoch == listEpoch else { return }
            files = result
            fileListStatus = .loaded
        } catch {
            guard epoch == listEpoch else { return }
            fileListStatus = .failed(P031ReadErrorPresenter.description(for: error))
        }
        reloadPending()
    }

    func loadHistory(runID requestedRun: String? = nil) async {
        guard hasReadSource, let runID, requestedRun == nil || requestedRun == runID else { return }
        historyEpoch += 1
        let epoch = historyEpoch
        historyStatus = .loading
        do {
            let result = try await connection().client.history(runID: runID)
            guard epoch == historyEpoch else { return }
            decisionHistory = result
            historyStatus = .loaded
        } catch {
            guard epoch == historyEpoch else { return }
            historyStatus = .failed(P031ReadErrorPresenter.description(for: error))
        }
        reloadPending()
    }

    func loadDiagnostic(runID requestedRun: String) async {
        guard runID == requestedRun else { return }
        diagnosticEpoch += 1
        let epoch = diagnosticEpoch
        diagnostic = nil
        diagnosticStatus = .loading
        do {
            let result = try await connection().client.diagnostic(runID: requestedRun)
            guard epoch == diagnosticEpoch else { return }
            diagnostic = result
            diagnosticStatus = .loaded
        } catch {
            guard epoch == diagnosticEpoch else { return }
            diagnosticStatus = .failed("The current diagnostic summary could not be loaded.")
        }
    }

    func openApproval(_ context: P116ApprovalContext) async {
        guard readableApproval == context else { return }
        await open(versionID: context.materialVersionID, expected: context)
    }

    func openFile(_ file: P116HumanFileRow, runID requestedRun: String? = nil) async {
        guard let runID, requestedRun == nil || requestedRun == runID else { return }
        var expected: P116ApprovalContext?
        if let approval = file.approvalId, let version = file.requestVersion, let hash = file.bundleSha256 {
            expected = P116ApprovalContext(approvalID: approval, runID: runID, requestVersion: version,
                                           bundleSHA256: hash, materialVersionID: file.versionId)
        }
        await open(versionID: file.versionId, expected: expected)
    }

    func openHistory(_ row: P116DecisionHistoryRow) async {
        guard let context = row.context, context.runID == runID else { return }
        await open(versionID: context.materialVersionID, expected: context)
    }

    func decisionLabel(for file: P116HumanFileRow) -> String? {
        guard let approval = file.approvalId, let version = file.requestVersion else { return nil }
        if let decided = decisionHistory.first(where: { $0.id == approval }) {
            return decided.context?.requestVersion == version && decided.context?.bundleSHA256 == file.bundleSha256 ? decided.title : "Superseded; no decision for this version"
        }
        if let current = readableApproval, current.approvalID == approval, current.requestVersion > version { return "Superseded" }
        return historyStatus == .loaded ? "Presented; no recorded decision" : "Presented"
    }

    private func open(versionID: String, expected: P116ApprovalContext?) async {
        guard let runID, !isOpening else { return }
        let current = verification.current.flatMap { $0.materialVersionID == versionID ? $0 : nil }
        openEpoch += 1
        let epoch = openEpoch
        isOpening = true
        materialError = nil
        defer { if epoch == openEpoch { isOpening = false } }

        do {
            let opened = try await loadMaterial(versionID: versionID, runID: runID)
            guard epoch == openEpoch else { return }
            let actual = opened.verified?.approvalContext
            guard (expected == nil || actual == expected), (current == nil || actual == current) else {
                throw P116PresentationError.unavailable
            }
            displayedMaterial = opened
            if let material = opened.verified, let actual, readableApproval == actual {
                viewedApproval = material
                if verification.current == actual { verification.finishLoading(material) }
            }
        } catch {
            guard epoch == openEpoch else { return }
            if displayedMaterial?.versionID != versionID { displayedMaterial = nil }
            if let current { verification.failLoading(current) }
            materialError = P031ReadErrorPresenter.description(for: error)
        }
    }

    private func loadMaterial(versionID: String, runID: String) async throws -> OpenedMaterial {
#if DEBUG
        if let source = proofVersions.first(where: { $0.manifest.versionID == versionID }) {
            let material = try P116VerifiedMaterial.verify(manifestBytes: source.manifestBytes, bundleSHA256: source.bundleSHA256, components: source.components)
            await Task.yield()
            return OpenedMaterial(versionID: versionID, text: material.text, verified: material)
        }
        if !proofVersions.isEmpty, versionID == "p116-final-result" {
            return OpenedMaterial(versionID: versionID, text: "Final result published for the operator.")
        }
#endif
        if let materialLoader {
            let material = try await materialLoader(versionID)
            guard material.manifest.runID == runID, material.manifest.versionID == versionID else { throw P116PresentationError.unavailable }
            return OpenedMaterial(versionID: versionID, text: material.text, verified: material)
        }
        let connection = try await connection()
        guard let endpoint = connection.endpoint else { throw P116PresentationError.unavailable }
        let detail = try await connection.client.open(versionID: versionID)
        if let raw = detail.manifestUtf8, let hash = detail.bundleSha256 {
            let bytes = Data(raw.utf8)
            guard bytes.count <= 256 * 1024, P116VerifiedMaterial.digest(bytes) == hash else { throw P116PresentationError.unavailable }
            let manifest = try JSONDecoder().decode(P116Manifest.self, from: bytes)
            guard manifest.versionID == versionID, manifest.runID == runID, manifest.parts.count <= 128,
                  manifest.parts.allSatisfy({ $0.length <= 64 * 1024 * 1024 }),
                  manifest.parts.reduce(0, { $0 + $1.length }) <= 64 * 1024 * 1024 else { throw P116PresentationError.unavailable }
            var bodies: [String: Data] = [:]
            for part in manifest.parts where part.required {
                let matches = detail.components.filter { $0.partId == part.id }
                guard matches.count == 1, let descriptor = matches.first, descriptor.required == true,
                      descriptor.sha256 == part.sha256, descriptor.byteLength == part.length,
                      descriptor.mimeType == part.mimeType else { throw P116PresentationError.unavailable }
                bodies[part.id] = try await P116ComponentDownload.read(descriptor, endpoint: endpoint)
            }
            let verified = try P116VerifiedMaterial.verify(manifestBytes: bytes, bundleSHA256: hash, components: bodies)
            return OpenedMaterial(versionID: versionID, text: verified.text, verified: verified)
        }
        guard detail.manifestUtf8 == nil, detail.bundleSha256 == nil else { throw P116PresentationError.unavailable }
        var text = detail.contentText
        if text == nil, detail.components.count == 1, let part = detail.components.first,
           part.mimeType.hasPrefix("text/") || part.mimeType == "application/json" {
            text = String(data: try await P116ComponentDownload.read(part, endpoint: endpoint), encoding: .utf8)
        }
        return OpenedMaterial(versionID: versionID, text: text)
    }

    func canDecide(_ context: P116ApprovalContext, action: String) -> Bool {
        verification.current == context && verification.canDecide && actions.contains(action) && !isSending && !isOpening
            && pendingIntentError == nil && !pendingIntents.contains { $0.context.approvalID == context.approvalID }
    }
    func decide(_ context: P116ApprovalContext, action: String, rationale: String?) async -> Bool {
        guard canDecide(context, action: action) else { return false }
        isSending = true; decisionError = nil
        defer { isSending = false; reloadPending() }
        do {
            let connection = try await connection()
            guard let binding = connection.binding else { throw P116PresentationError.unavailable }
            let principal = try await confirmedPrincipal(connection)
            // The row or its material may have changed while the server answered.
            guard verification.current == context, verification.canDecide, actions.contains(action), !isOpening else {
                throw P116PresentationError.unavailable
            }
            let intent = try decisions.prepare(context: context, decision: action, rationale: rationale, endpoint: binding, principalID: principal)
            return await send(intent, using: connection.transport)
        } catch {
            if runID == context.runID { decisionError = P031ReadErrorPresenter.description(for: error) }
            return false
        }
    }
    func retry(_ intent: P116DecisionIntent) async -> Bool {
        guard intent.context.runID == runID, !isSending else { return false }
        isSending = true; decisionError = nil
        defer { isSending = false; reloadPending() }
        do {
            let connection = try await connection(for: intent.endpoint)
            guard try await confirmedPrincipal(connection) == intent.principalID,
                  intent.context.runID == runID,
                  try decisions.pending(approvalID: intent.context.approvalID) == intent else {
                throw P116PresentationError.unresolvedIntent
            }
            return await send(intent, using: connection.transport)
        } catch {
            if runID == intent.context.runID { decisionError = P031ReadErrorPresenter.description(for: error) }
            return false
        }
    }
    private func invalidateDecision(_ context: P116ApprovalContext) {
        guard verification.current == context else { return }
        openEpoch += 1
        isOpening = false
        readableApproval = nil
        verification.observe(nil)
    }

    private func send(_ intent: P116DecisionIntent, using transport: any P031GraphQLReadTransport) async -> Bool {
        let client = P072ApprovalMutationClient(transport: transport)
        do {
            let result: P072ApprovalMutationResult
            switch intent.decision {
            case "approve": result = try await client.approve(approvalID: intent.context.approvalID, idempotencyKey: intent.callerRequestID, requestVersion: intent.context.requestVersion, bundleSHA256: intent.context.bundleSHA256, comment: intent.rationale)
            case "reject":
                guard let reason = intent.rationale else { throw P116PresentationError.unavailable }
                result = try await client.reject(approvalID: intent.context.approvalID, reason: reason, idempotencyKey: intent.callerRequestID, requestVersion: intent.context.requestVersion, bundleSHA256: intent.context.bundleSHA256)
            default: throw P116PresentationError.unsupported
            }
            guard result.conflictResultCode == nil else { throw P031GraphQLReadBoundaryError.graphqlErrors(["APPROVAL_NOT_ACTIONABLE"]) }
            try decisions.acknowledge(intent)
            invalidateDecision(intent.context)
            return true
        } catch {
            if case .graphqlErrors(let messages) = error as? P031GraphQLReadBoundaryError,
               messages.contains(where: { $0.hasPrefix("APPROVAL_VERSION_CONFLICT") || $0.hasPrefix("APPROVAL_NOT_ACTIONABLE") }) {
                invalidateDecision(intent.context)
                let status = messages.contains { $0.hasPrefix("APPROVAL_VERSION_CONFLICT") } ? "superseded" : "not_actionable"
                do {
                    try decisions.supersede(intent, status: status)
                    if runID == intent.context.runID {
                        decisionError = "This decision is no longer actionable. Refresh and open the current material."
                    }
                } catch {
                    if runID == intent.context.runID { decisionError = error.localizedDescription }
                }
            } else if runID == intent.context.runID {
                decisionError = P031ReadErrorPresenter.description(for: error)
            }
            return false
        }
    }

#if DEBUG
    /// Fixture rendering only. It never submits or invents a human decision.
    static func proof() -> P116HumanMaterialsModel {
        let model = noOp()
        do {
            let root = ProcessInfo.processInfo.environment["CHAINWORKS_TEST_SOURCE_ROOT"].map { URL(fileURLWithPath: $0) }
                ?? URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            let bytes = try Data(contentsOf: root.appendingPathComponent("examples/fixtures/p116/manifest-vectors.json"))
            let object = try JSONSerialization.jsonObject(with: bytes) as! [String: Any]
            let vectors = object["vectors"] as! [[String: Any]]
            for (index, vector) in vectors.enumerated() {
                var manifestBytes = Data((vector["manifest_utf8"] as! String).utf8)
                var hash = vector["bundle_sha256"] as! String
                if index == 1 {
                    var manifest = try JSONSerialization.jsonObject(with: manifestBytes) as! [String: Any]
                    manifest["request_version"] = 2
                    manifestBytes = try JSONSerialization.data(withJSONObject: manifest, options: [.sortedKeys])
                    hash = P116VerifiedMaterial.digest(manifestBytes)
                }
                let parts = Dictionary(uniqueKeysWithValues: (vector["components"] as! [[String: Any]]).map { ($0["id"] as! String, Data(($0["utf8"] as! String).utf8)) })
                model.proofVersions.append(try P116VerifiedMaterial.verify(manifestBytes: manifestBytes, bundleSHA256: hash, components: parts))
            }
            model.showProofVersion(0)
            model.fileListStatus = .loaded
            model.files = [model.proofFile(model.proofVersions[0]), P116HumanFileRow(versionId: "p116-final-result", title: "Final result", publishedAt: "2026-12-10T12:00:00Z", approvalId: nil, mimeType: "text/plain", sha256: "", byteLength: 0, requestVersion: nil, bundleSha256: nil)]
        } catch { model.materialError = "P116 UI fixture failed: \(error.localizedDescription)" }
        return model
    }
    private func proofFile(_ material: P116VerifiedMaterial) -> P116HumanFileRow {
        P116HumanFileRow(versionId: material.manifest.versionID, title: "Implementation approval", publishedAt: "2026-12-10T11:00:00Z", approvalId: material.manifest.approvalID, mimeType: "application/json", sha256: material.bundleSHA256, byteLength: material.manifestBytes.count, requestVersion: material.manifest.requestVersion, bundleSha256: material.bundleSHA256)
    }
    private func showProofVersion(_ index: Int) {
        guard proofVersions.indices.contains(index), let context = proofVersions[index].approvalContext else { return }
        let read = P031ApprovalReadModel(id: context.approvalID, runID: context.runID, stageID: "state_6_implementation_approval", decision: "requested", freshnessState: .live, disabledReasonCode: nil, writePathState: .available, diagnosticID: nil, serverDebugDetail: nil, availableActions: ["approve", "reject"], presentationContract: "immutable_v1", requestVersion: context.requestVersion, bundleSHA256: context.bundleSHA256, humanFileVersionID: context.materialVersionID, presentationState: "ready")
        proofRows = [P031ApprovalInboxPresenter.rowPresentation(for: read, writePathGuideState: .unavailable)]
        observe(runID: context.runID, rows: proofRows, fresh: true)
    }
    func supersedeProof() {
        guard proofVersions.count > 1 else { return }
        showProofVersion(1)
        if !files.contains(where: { $0.versionId == proofVersions[1].manifest.versionID }) { files.insert(proofFile(proofVersions[1]), at: 0) }
    }
#endif
}
