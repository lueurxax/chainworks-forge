import SwiftUI

enum LoadState<T: Sendable>: Sendable {
    case loading, loaded(T, [ValidationIssue]), fileNotFound(String), decodeError(String, Error)
}

func loadYAMLState<T: Sendable>(url: URL?, missingMessage: String, load: (URL) throws -> (T, [ValidationIssue])) -> LoadState<T> {
    guard let url else { return .fileNotFound(missingMessage) }
    do {
        let (value, issues) = try load(url)
        return .loaded(value, issues)
    } catch let error as YAMLParserError {
        switch error {
        case .fileNotFound(let path): return .fileNotFound(path)
        case .fileReadFailed(let path, let inner), .decodingFailed(let path, let inner): return .decodeError(path, inner)
        }
    } catch {
        return .decodeError(url.path, error)
    }
}

struct ValidationIssueRow: View {
    let issue: ValidationIssue
    var body: some View {
        HStack(alignment: .top) {
            Image(systemName: issue.severity == .error ? "xmark.circle.fill" : "exclamationmark.triangle.fill")
                .foregroundStyle(issue.severity == .error ? .red : .yellow)
            VStack(alignment: .leading) {
                Text(issue.message).font(.caption)
                if let loc = issue.location { Text(loc).font(.caption2).foregroundStyle(.tertiary) }
            }
        }
    }
}

func validationIssueSummary(_ issues: [ValidationIssue]) -> (errors: Int, warnings: Int, color: Color) {
    let errors = issues.filter { $0.severity == .error }.count
    let warnings = issues.filter { $0.severity == .warning }.count
    return (errors, warnings, errors > 0 ? .red : (warnings > 0 ? .yellow : .green))
}

struct YAMLValidationSummaryStrip: View {
    let summaryText: String, summaryID: String, issues: [ValidationIssue]
    var body: some View {
        let summary = validationIssueSummary(issues)
        HStack {
            Image(systemName: summary.errors > 0 ? "xmark.circle.fill" : "checkmark.circle.fill").foregroundStyle(summary.color)
            Text(summaryText).accessibilityIdentifier(summaryID)
            Spacer()
            if summary.errors > 0 || summary.warnings > 0 { Text("\(summary.errors) errors, \(summary.warnings) warnings").foregroundStyle(summary.color) }
        }
        .accessibilityElement(children: .contain)
        .font(.caption).padding(.horizontal).padding(.vertical, 6).background(summary.color.opacity(0.1))
    }
}

@MainActor
func presentYAMLFilePicker(kind: SecurityScopedBookmarkKind, onSelect: (URL) -> Void) {
    #if os(macOS)
    let panel = NSOpenPanel()
    panel.canChooseDirectories = false; panel.allowsMultipleSelection = false
    if panel.runModal() == .OK, let url = panel.url { SecurityScopedAccess.remember(url: url, kind: kind); onSelect(url) }
    #endif
}

struct AgentCatalogView: View {
    @State private var state: LoadState<AgentCatalog> = .loading
    @State private var overrideURL: URL?
    @State private var selectedAgentID: String?
    let catalogURL: URL?
    let initialSelectedAgentID: String?
    let selectionState: Binding<String?>?

    private var effectiveURL: URL? { overrideURL ?? catalogURL }

    init(catalogURL: URL?, initialSelectedAgentID: String? = nil, selectionState: Binding<String?>? = nil) {
        self.catalogURL = catalogURL
        self.initialSelectedAgentID = initialSelectedAgentID
        self.selectionState = selectionState
    }

    var body: some View {
        NavigationSplitView {
            switch state {
            case .loading:
                VStack(alignment: .leading, spacing: 14) {
                    ForEach(0..<8) { _ in
                        VStack(alignment: .leading, spacing: 6) {
                            ForgeSkeleton.headline(width: 150)
                            ForgeSkeleton.text(width: 100)
                        }
                        .padding(.vertical, 4)
                    }
                }
                .padding().frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)

            case .loaded(let catalog, let issues):
                VStack(spacing: 0) {
                    if let selectedAgent = resolvedSelectedAgent(in: catalog) {
                        Color.clear.frame(width: 1, height: 1)
                            .accessibilityIdentifier("agent-catalog-selected-\(selectedAgent.id)")
                    }
                    YAMLValidationSummaryStrip(
                        summaryText: "\(catalog.agents.count) agents \u{00B7} \(catalog.backendProfiles.count) backends \u{00B7} \(catalog.permissionProfiles.count) permissions",
                        summaryID: "agent-catalog-count", issues: issues
                    )
                    List(selection: $selectedAgentID) {
                        ForEach(groupedAgents, id: \.0) { group, agents in
                            Section(group) {
                                ForEach(agents) { agent in
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(agent.title).font(.headline)
                                        Text(agent.id).font(.caption).foregroundStyle(.secondary)
                                        HStack(spacing: 8) {
                                            Label(agent.backendProfile, systemImage: "server.rack")
                                            Label(agent.permissionProfile, systemImage: "lock.shield")
                                        }.font(.caption2).foregroundStyle(.tertiary)
                                    }
                                    .accessibilityIdentifier("agent-catalog-agent-\(agent.id)").tag(Optional(agent.id))
                                }
                            }
                        }
                        if !issues.isEmpty {
                            Section("Validation Issues (\(issues.count))") { ForEach(issues) { ValidationIssueRow(issue: $0) } }
                        }
                    }
                }

            case .fileNotFound(let path):
                ForgeEmptyState(title: "File Not Found", systemImage: "doc.questionmark", description: path, actionTitle: "Open File\u{2026}") {
                    presentYAMLFilePicker(kind: .catalogSource) { overrideURL = $0; loadCatalog() }
                }
            case .decodeError(let path, let error):
                ForgeEmptyState(title: "Decode Error", systemImage: "exclamationmark.triangle", description: "\(path)\n\n\(error.localizedDescription)", actionTitle: "Retry", action: loadCatalog)
            }
        } detail: {
            if case .loaded(let catalog, _) = state, let selectedAgent = resolvedSelectedAgent(in: catalog) {
                VStack(alignment: .leading, spacing: 0) {
                    Color.clear.frame(width: 1, height: 1)
                        .accessibilityIdentifier("agent-catalog-selected-\(selectedAgent.id)")
                    agentDetail(selectedAgent, catalog: catalog)
                }
            } else {
                Text("Select an agent").foregroundStyle(.secondary)
                    .accessibilityIdentifier("agent-catalog-detail-placeholder")
            }
        }
        .navigationSplitViewColumnWidth(min: 200, ideal: 250)
        .accessibilityIdentifier("agent-catalog-view")
        .onChange(of: selectedAgentID) { selectionState?.wrappedValue = selectedAgentID }
        .task { loadCatalog() }
    }

    private var groupedAgents: [(String, [AgentDefinition])] {
        guard case .loaded(let catalog, _) = state else { return [] }
        return catalog.groupedAgents().map { ($0.label, $0.agents) }
    }

    private func agentDetail(_ agent: AgentDefinition, catalog: AgentCatalog) -> some View {
        Form {
            Section("Identity") {
                LabeledContent("ID", value: agent.id)
                LabeledContent("Title", value: agent.title)
                LabeledContent("Mode", value: agent.mode)
            }
            Section("Backend") {
                LabeledContent("Profile", value: agent.backendProfile)
                if let profile = catalog.backendProfiles[agent.backendProfile] {
                    LabeledContent("Provider", value: profile.provider)
                    LabeledContent("Model", value: profile.model)
                    if let effort = profile.effort { LabeledContent("Effort", value: effort) }
                    LabeledContent("Max Turns", value: "\(profile.maxTurns)")
                }
            }
            Section("Permissions") { LabeledContent("Profile", value: agent.permissionProfile) }
            if agent.xcodeBrokerRequired == true || agent.xcodeShimInjectionSignal == true || agent.requiresXcodeHostExecution == true {
                Section("Infrastructure") {
                    if let required = agent.xcodeBrokerRequired {
                        LabeledContent("Xcode Broker Required", value: required ? "Yes" : "No")
                            .accessibilityIdentifier("infrastructure-xcode-broker-required")
                    }
                    if let signal = agent.xcodeShimInjectionSignal {
                        LabeledContent("Xcode Shim Injection", value: signal ? "Yes" : "No")
                            .accessibilityIdentifier("infrastructure-xcode-shim-injection-signal")
                    }
                    if let hostExecution = agent.requiresXcodeHostExecution {
                        LabeledContent("Host Xcode Execution", value: hostExecution ? "Yes" : "No")
                            .accessibilityIdentifier("infrastructure-requires-xcode-host-execution")
                    }
                    if agent.xcodeBrokerRequired == true {
                        Text("First use may require one Xcode consent interaction.").font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            Section("Skill") {
                LabeledContent("Ref", value: agent.skillRef)
                if let role = agent.skillRole { LabeledContent("Role", value: role) }
                switch resolveSkillResult(for: agent, catalog: catalog) {
                case .success(let resolvedSkill):
                    Color.clear.frame(width: 1, height: 1)
                        .accessibilityIdentifier("agent-catalog-skill-section-\(agent.id)")
                    LabeledContent("Type", value: resolvedSkill.type.catalogType)
                    if let sourcePath = resolvedSkill.sourcePath {
                        LabeledContent("Source Path", value: sourcePath)
                    } else if let sourceDescription = resolvedSkill.sourceDescription {
                        LabeledContent("Source", value: sourceDescription)
                    }
                    LabeledContent("Content Hash", value: resolvedSkill.contentHash)
                    LabeledContent("Injected Hash", value: resolvedSkill.injectedContentHash)
                    if let summary = resolvedSkill.specializationSummary { LabeledContent("Specialization", value: summary) }
                    if let manifest = resolvedSkill.bundleManifest, manifest.hasCompanions {
                        LabeledContent("Bundle Companions", value: "\(manifest.references.count) refs, \(manifest.assets.count) assets, \(manifest.evals.count) evals, \(manifest.agents.count) agents")
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Content Preview").font(.caption).foregroundStyle(.secondary)
                        Text(resolvedSkill.contentSummary).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                            .accessibilityIdentifier("agent-catalog-skill-preview-\(agent.id)")
                    }
                case .failure(let error):
                    Text(error.localizedDescription).font(.caption).foregroundStyle(.red)
                case nil:
                    EmptyView()
                }
            }
            monospacedListSection("Inputs", items: agent.inputs)
            monospacedListSection("Outputs", items: agent.outputs)
            if let contract = agent.outputContract { Section("Output Contract") { LabeledContent("Contract", value: contract) } }
            Section("Prompt") { Text(agent.prompt).font(.system(.body, design: .monospaced)).textSelection(.enabled) }
        }
        .formStyle(.grouped).navigationTitle(agent.title)
    }

    private func monospacedListSection(_ title: String, items: [String]) -> some View {
        Section(title) {
            if items.isEmpty {
                Text("None").foregroundStyle(.secondary)
            } else {
                ForEach(items, id: \.self) { Text($0).font(.system(.body, design: .monospaced)) }
            }
        }
    }

    private func loadCatalog() {
        state = loadYAMLState(url: effectiveURL, missingMessage: "No catalog URL configured") { url in
            let catalog = try YAMLParser.loadAgentCatalog(from: url)
            let issues = YAMLValidator.validateBackendProfileRefs(catalog)
                + YAMLValidator.validatePermissionProfileRefs(catalog)
                + YAMLValidator.validateSkillRefs(catalog)
                + YAMLValidator.validateOutputContractRefs(catalog)
                + YAMLValidator.validateArtifactRefs(catalog)
                + YAMLValidator.validateEnvPlaceholders(catalog)
            return (catalog, issues)
        }
        if case .loaded(let catalog, _) = state {
            selectedAgentID = resolvedInitialSelection(in: catalog)
            selectionState?.wrappedValue = selectedAgentID
        }
    }

    private func resolvedInitialSelection(in catalog: AgentCatalog) -> String? {
        for candidate in [selectedAgentID, initialSelectedAgentID].compactMap({ $0 }) {
            if catalog.agents.contains(where: { $0.id == candidate }) { return candidate }
        }
        return catalog.agents.first?.id
    }

    private func resolvedSelectedAgent(in catalog: AgentCatalog) -> AgentDefinition? {
        selectedAgentID.flatMap { id in catalog.agents.first { $0.id == id } }
    }

    private func resolveSkillResult(for agent: AgentDefinition, catalog: AgentCatalog) -> Result<ResolvedSkill, Error>? {
        guard let skillRef = catalog.skills[agent.skillRef] else { return nil }
        return Result {
            try SkillResolver.resolve(skillID: agent.skillRef, skillRef: skillRef, skillRole: agent.skillRole, context: SkillResolverContext(catalogBaseURL: effectiveURL))
        }
    }
}
