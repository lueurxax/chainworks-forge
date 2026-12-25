import AppKit
import SwiftUI

struct P117HumanFilesView: View {
    let runID: String
    let listing: P117HumanReadResult<[P117HumanFileMetadata]>?
    let load: @MainActor @Sendable (String) async -> P117HumanReadResult<[P117HumanFileMetadata]>
    let open: (P117HumanFileReference) -> Void

    @State private var retry = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Files")
                .font(.headline)
            switch listing {
            case nil:
                ProgressView("Loading files…")
            case .value(let rows)? where rows.isEmpty:
                ForgeEmptyState(
                    title: "No published files",
                    systemImage: "doc",
                    description: "Human-facing material published for this run appears here."
                )
            case .value(let rows)?:
                LazyVStack(alignment: .leading, spacing: 8) {
                    ForEach(rows) { row in
                        Button {
                            open(.publication(row.versionID))
                        } label: {
                            HStack(alignment: .center, spacing: 12) {
                                Image(systemName: "doc")
                                    .foregroundStyle(.secondary)
                                    .accessibilityHidden(true)
                                VStack(alignment: .leading, spacing: 4) {
                                    Text(row.title).font(.subheadline.weight(.semibold))
                                    P117PublicationLabels(metadata: row)
                                }
                                Spacer()
                                Image(systemName: "chevron.right")
                                    .foregroundStyle(.secondary)
                                    .accessibilityHidden(true)
                            }
                            .padding(12)
                            .background(ForgeColor.Surface.muted, in: RoundedRectangle(cornerRadius: 8))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("p117-file-\(row.versionID)")
                    }
                }
            case .unavailable?:
                ForgeEmptyState(
                    title: "Files unavailable",
                    systemImage: "doc.badge.ellipsis",
                    description: "Forge could not read publications for this run with your current access.",
                    actionTitle: "Retry",
                    action: { retry += 1 }
                )
            case .failed?:
                ForgeEmptyState(
                    title: "Could not load files",
                    systemImage: "exclamationmark.triangle",
                    actionTitle: "Retry",
                    action: { retry += 1 }
                )
            }
        }
        .accessibilityIdentifier("p117-human-files")
        .task(id: P117ReadTrigger(selection: runID, retry: retry)) {
            _ = await load(runID)
        }
    }
}

nonisolated struct P117ReadTrigger<Selection: Equatable & Sendable>: Equatable, Sendable {
    let selection: Selection
    let retry: Int
}

struct P117HumanFileViewer: View {
    let reference: P117HumanFileReference
    let load: @MainActor @Sendable (P117HumanFileReference) async -> P117HumanReadResult<P117HumanFile>
    let save: @MainActor @Sendable (P117HumanFileReference, P117HumanFileComponent, URL) async throws -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var reader = P117SelectedRead<P117HumanFileReference, P117HumanReadResult<P117HumanFile>>()
    @State private var retry = 0
    @State private var savingComponent: P117HumanFileComponent?
    @State private var saveError: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    switch reader.result(for: reference) {
                    case nil:
                        ProgressView("Loading saved material…")
                    case .value(let file)?:
                        fileContent(file)
                    case .unavailable?:
                        ForgeEmptyState(
                            title: "Saved material unavailable",
                            systemImage: "doc.badge.ellipsis",
                            description: unavailableExplanation,
                            actionTitle: "Retry",
                            action: { retry += 1 }
                        )
                    case .failed?:
                        ForgeEmptyState(
                            title: "Could not load saved material",
                            systemImage: "exclamationmark.triangle",
                            actionTitle: "Retry",
                            action: { retry += 1 }
                        )
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            HStack {
                Spacer()
                Button("Done") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(minWidth: 520, idealWidth: 680, minHeight: 390, idealHeight: 500)
        .accessibilityIdentifier("p117-human-file-viewer")
        .task(id: P117ReadTrigger(selection: reference, retry: retry)) {
            await reader.load(reference, using: load)
        }
        .task(id: savingComponent) {
            guard let component = savingComponent else { return }
            await saveComponent(component)
        }
    }

    private var unavailableExplanation: String {
        switch reference {
        case .approval:
            "Forge could not verify a saved presentation for this approval with your current access."
        case .publication:
            "Forge could not verify this saved material with your current access."
        }
    }

    private func fileContent(_ file: P117HumanFile) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(file.metadata.title)
                .font(.title2.weight(.semibold))
            P117PublicationLabels(metadata: file.metadata)
            DisclosureGroup("Publication details") {
                VStack(alignment: .leading, spacing: 4) {
                    LabeledContent("Version", value: file.metadata.versionID)
                    LabeledContent("SHA-256", value: file.metadata.sha256)
                }
                .font(.caption.monospaced())
                .textSelection(.enabled)
            }
            if let text = file.contentText {
                Divider()
                Text(text)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            ForEach(file.components) { component in
                HStack {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(component.title).font(.subheadline.weight(.semibold))
                        Text("\(component.mimeType) · \(component.byteLength.formatted(.byteCount(style: .file)))")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if savingComponent == component {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel("Saving \(component.title)")
                    }
                    Button("Save…") {
                        saveError = nil
                        savingComponent = component
                    }
                    .accessibilityLabel("Save \(component.title)")
                    .disabled(savingComponent != nil)
                }
            }
            if let saveError {
                Label(saveError, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func saveComponent(_ component: P117HumanFileComponent) async {
        defer { savingComponent = nil }
        let panel = NSSavePanel()
        panel.nameFieldStringValue = component.title.replacingOccurrences(of: "/", with: "-")
        panel.canCreateDirectories = true
        let response = await withCheckedContinuation { continuation in
            panel.begin { continuation.resume(returning: $0) }
        }
        guard !Task.isCancelled, response == .OK, let url = panel.url else { return }
        do {
            try await save(reference, component, url)
        } catch {
            guard !Task.isCancelled else { return }
            saveError = (error as? P117HumanFileDownloadError)?.errorDescription ?? "Could not save this component."
        }
    }
}

private struct P117PublicationLabels: View {
    let metadata: P117HumanFileMetadata

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            if let date = P031ReadBoundaryDateParser.date(from: metadata.publishedAt) {
                Text(date, format: .dateTime.year().month().day().hour().minute())
            } else {
                Text(metadata.publishedAt)
            }
            Text("\(metadata.mimeType) · \(metadata.byteLength.formatted(.byteCount(style: .file)))")
            if let id = metadata.approvalID {
                Text("Approval \(id)")
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }
}
