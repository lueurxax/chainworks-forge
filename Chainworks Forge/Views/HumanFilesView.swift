import SwiftUI

struct P116HumanFilesPane: View {
    let runID: String
    @ObservedObject var model: P116HumanMaterialsModel
    var showParts: ((String) -> Void)?
    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Files").font(.headline)
                    Spacer()
                    Button("Refresh files") { Task { await model.loadList(runID: runID) } }.disabled(model.isListing)
                }
                if model.fileListStatus == .loading { ProgressView("Loading published materials…") }
                if case .failed(let error) = model.fileListStatus {
                    Text("Files could not be loaded. \(error)").foregroundStyle(.red).textSelection(.enabled)
                }
                if model.files.isEmpty && model.fileListStatus == .loaded {
                    Text("No published material for this run.").foregroundStyle(.secondary)
                }
                ForEach(model.files) { file in
                    Button { Task { await model.openFile(file, runID: runID) } } label: {
                        HStack(alignment: .top) {
                            Image(systemName: "doc.text")
                            VStack(alignment: .leading, spacing: 3) {
                                Text(file.title).font(.body.weight(.medium))
                                Text(file.publishedAt).font(.caption).foregroundStyle(.secondary)
                                if let approval = file.approvalId {
                                    Text("Approval \(approval.prefix(12))\(file.requestVersion.map { " · Version \($0)" } ?? " · Legacy")")
                                        .font(.caption).foregroundStyle(.secondary).help("Related approval: \(approval)")
                                }
                                if let decision = model.decisionLabel(for: file) { Text(decision).font(.caption) }
                            }
                            Spacer()
                            Image(systemName: "chevron.right").foregroundStyle(.secondary)
                        }.contentShape(Rectangle())
                    }.buttonStyle(.plain)
                        .disabled(model.isOpening)
                        .accessibilityIdentifier("human-file-row-\(file.versionId)")
                }
                if model.isOpening { ProgressView("Opening saved material…") }
                if model.runID == runID, let text = model.displayedText {
                    Divider()
                    Text(text).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityIdentifier("human-file-saved-text")
                    if let showParts, let version = model.displayedVersionID {
                        Button("Save parts…") { showParts(version) }.accessibilityIdentifier("human-file-show-parts")
                    }
                }
                if let error = model.materialError {
                    Text(error).foregroundStyle(.red).textSelection(.enabled).accessibilityIdentifier("human-file-error")
                }
            }.padding(8)
        }
        .task(id: runID) { await model.loadList(runID: runID) }
    }
}

struct P116ApprovalPane: View {
    let runID: String
    let rows: [P031ApprovalInboxRowPresentation]
    @ObservedObject var model: P116HumanMaterialsModel
    let refresh: () async -> Void
    @State private var draft: DecisionDraft?

    private struct DecisionDraft {
        let context: P116ApprovalContext
        let text: String
    }

    private func rationale(for context: P116ApprovalContext) -> Binding<String> {
        Binding(get: { draft?.context == context ? draft?.text ?? "" : "" },
                set: { draft = DecisionDraft(context: context, text: $0) })
    }

    @ViewBuilder private var openedMaterial: some View {
        if let material = model.viewedApproval, let viewed = material.approvalContext, viewed.runID == runID {
            let superseded = rows.compactMap(\.presentationContext).contains {
                $0.approvalID == viewed.approvalID && $0.requestVersion > viewed.requestVersion
            }
            let actionable = model.canDecide(viewed, action: "approve") || model.canDecide(viewed, action: "reject")
            GroupBox {
                Text(material.text ?? "This format requires a supported viewer.")
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityIdentifier(actionable ? "human-approval-verified-text" : "human-approval-read-only-text")
            } label: {
                Text(actionable ? "Viewing version \(viewed.requestVersion)" :
                     "Viewing version \(viewed.requestVersion) · \(superseded ? "Superseded · " : "")Read-only")
                    .accessibilityIdentifier("human-approval-viewed-version")
            }
        }
    }
    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            ForEach(model.pendingIntents.filter { $0.context.runID == runID }, id: \.callerRequestID) { intent in
                GroupBox("Saved decision awaiting confirmation") {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("\(intent.decision == "approve" ? "Approval" : "Rejection") · Version \(intent.context.requestVersion)")
                        if let reason = intent.rationale { Text(reason).textSelection(.enabled) }
                        Button("Retry saved decision") { Task { _ = await model.retry(intent); await refresh(); await model.loadList(runID: runID) } }
                            .disabled(model.isSending).accessibilityIdentifier("human-approval-retry")
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            openedMaterial
            ForEach(rows, id: \.approvalID) { row in
                GroupBox("Implementation approval") {
                    VStack(alignment: .leading, spacing: 12) {
                        if let context = row.presentationContext {
                            let reason = rationale(for: context)
                            Text("Current version \(context.requestVersion)").foregroundStyle(.secondary)
                            Button("Open version \(context.requestVersion)") { Task { await model.openApproval(context) } }
                                .disabled(model.isOpening || model.readableApproval != context)
                                .accessibilityIdentifier("human-approval-open")
                            if row.presentationActions.isEmpty {
                                Text("This approval is read-only.").foregroundStyle(.secondary)
                            } else if model.verification.current != context || !model.verification.canDecide {
                                Text("Open and review this version before deciding.").foregroundStyle(.secondary)
                            }
                            TextField("Comment or rejection reason", text: reason, axis: .vertical)
                            HStack {
                                Button("Approve") {
                                    let comment = reason.wrappedValue
                                    Task {
                                        _ = await model.decide(context, action: "approve", rationale: comment.isEmpty ? nil : comment)
                                        await refresh()
                                        await model.loadList(runID: runID)
                                    }
                                }.disabled(!model.canDecide(context, action: "approve"))
                                    .accessibilityIdentifier("human-approval-approve")
                                Button("Reject") {
                                    let comment = reason.wrappedValue
                                    Task {
                                        _ = await model.decide(context, action: "reject", rationale: comment)
                                        await refresh()
                                        await model.loadList(runID: runID)
                                    }
                                }.disabled(!model.canDecide(context, action: "reject") || reason.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                                    .accessibilityIdentifier("human-approval-reject")
                            }
                        } else { Text("The saved material is being prepared or is unavailable. Refresh to check again.").foregroundStyle(.secondary) }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            if model.isOpening || model.isSending { ProgressView() }
            if let error = model.materialError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            if let error = model.decisionError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            if let error = model.pendingIntentError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
        }.onChange(of: runID) { _, _ in draft = nil }
            .task(id: runID) { await model.loadList(runID: runID) }
    }
}

struct P116DecisionHistoryPane: View {
    @ObservedObject var model: P116HumanMaterialsModel
    var body: some View {
        if model.historyStatus != .idle || !model.retiredIntents.isEmpty || model.retiredIntentError != nil {
            GroupBox("Decision history") {
                VStack(alignment: .leading, spacing: 14) {
                    if model.historyStatus == .loading { ProgressView("Loading decision history…") }
                    if case .failed(let error) = model.historyStatus {
                        Text("Decision history could not be loaded. \(error)").foregroundStyle(.red).textSelection(.enabled)
                        Button("Retry history") { Task { await model.loadHistory() } }
                    }
                    if let error = model.retiredIntentError {
                        Text("Saved decision attempts could not be read. \(error)").foregroundStyle(.red).textSelection(.enabled)
                    }
                    if model.historyStatus == .loaded && model.decisionHistory.isEmpty &&
                        model.retiredIntents.isEmpty && model.retiredIntentError == nil {
                        Text("No recorded decisions for this run.").foregroundStyle(.secondary)
                    }
                    ForEach(model.decisionHistory) { row in
                        VStack(alignment: .leading, spacing: 6) {
                            Text("\(row.title) · \(row.materialLabel)").font(.headline)
                            if let date = row.decidedAt { Text(date).font(.caption).foregroundStyle(.secondary) }
                            if let comment = row.comment { Text(comment).textSelection(.enabled) }
                            if let context = row.context {
                                Button("Open saved material") { Task { await model.openHistory(row) } }
                                    .disabled(model.isOpening)
                                    .accessibilityIdentifier("human-history-open-\(row.id)")
                                if model.displayedVersionID == context.materialVersionID, let text = model.displayedText {
                                    Text(text).textSelection(.enabled).accessibilityIdentifier("human-history-saved-text")
                                }
                            }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                    ForEach(model.retiredIntents, id: \.intent.callerRequestID) { record in
                        VStack(alignment: .leading, spacing: 6) {
                            Text("\(record.status == "superseded" ? "Superseded decision attempt" : "Decision attempt no longer actionable") · Version \(record.intent.context.requestVersion)")
                            Text("This attempted command was not accepted. The complete original attempt is retained.").font(.caption).foregroundStyle(.secondary)
                            if let reason = record.intent.rationale { Text(reason).textSelection(.enabled) }
                            Text(record.intent.callerRequestID).font(.caption.monospaced()).textSelection(.enabled)
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }.padding(8)
            }
        }
    }
}

struct P116RunDiagnosticPane: View {
    let runID: String
    @ObservedObject var model: P116HumanMaterialsModel

    var body: some View {
        GroupBox("Current diagnostic summary") {
            VStack(alignment: .leading, spacing: 8) {
                if model.runID == runID {
                    switch model.diagnosticStatus {
                    case .loading:
                        ProgressView("Reading current run state…")
                    case .failed(let message):
                        Text(message).foregroundStyle(.secondary)
                        Button("Retry diagnostic summary") { Task { await model.loadDiagnostic(runID: runID) } }
                    case .idle, .loaded:
                        if let summary = model.diagnostic {
                            Text("Formed at \(summary.formedAt)").textSelection(.enabled)
                            Text("Run status: \(summary.status.replacingOccurrences(of: "_", with: " "))")
                            Text("Pending approvals: \(summary.pendingApprovals) · Failed stages: \(summary.failedStages)")
                        }
                        Button(model.diagnostic == nil ? "Load current summary" : "Refresh current summary") {
                            Task { await model.loadDiagnostic(runID: runID) }
                        }
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

#if DEBUG
struct P116HumanMaterialsProofSurface: View {
    @StateObject private var model = P116HumanMaterialsModel.proof()
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Text("P116 fixture: saved human material").font(.title2)
                Text("Rendering and version-binding proof only; no human decision is submitted.").foregroundStyle(.secondary)
                if let runID = model.verification.current?.runID {
                    P116ApprovalPane(runID: runID, rows: model.proofRows, model: model, refresh: {})
                    Button("Publish version 2") { model.supersedeProof() }.accessibilityIdentifier("p116-proof-supersede")
                    P116HumanFilesPane(runID: runID, model: model)
                    P031AccessibilityMarker(identifier: "ui-test-direct-surface-ready-p116_human_materials_proof")
                } else { Text(model.materialError ?? "Fixture unavailable").accessibilityIdentifier("p116-proof-error") }
            }.padding(20)
        }.frame(minWidth: 850, minHeight: 700)
    }
}
#endif
