import Foundation

struct ValidationIssue: Identifiable, Sendable {
    let id: UUID
    let severity: Severity
    let message: String
    let location: String?

    enum Severity: String, Codable, Sendable { case error, warning }

    nonisolated init(severity: Severity, message: String, location: String? = nil) {
        self.id = UUID()
        self.severity = severity
        self.message = message
        self.location = location
    }
}

struct YAMLValidator: Sendable {
    static func validateAll(workflow: WorkflowDefinition, catalog: AgentCatalog) -> [ValidationIssue] {
        validateStateGraph(workflow)
            + validateAgentReferences(workflow: workflow, catalog: catalog)
            + validateBackendProfileRefs(catalog)
            + validatePermissionProfileRefs(catalog)
            + validateMCPRefs(catalog)
            + validateSkillRefs(catalog)
            + validateOutputContractRefs(catalog)
            + validateArtifactRefs(catalog)
            + validateProviderCoverage(workflow: workflow, catalog: catalog)
            + validateEnvPlaceholders(catalog)
            + validateRunBlockSemantics(workflow)
    }

    static func validateStateGraph(_ workflow: WorkflowDefinition) -> [ValidationIssue] {
        var issues: [ValidationIssue] = []
        if workflow.states[workflow.initialState] == nil {
            issues.append(.init(severity: .error, message: "initial_state '\(workflow.initialState)' not found in states", location: "initial_state"))
        }
        for (stateID, state) in workflow.states {
            for (i, t) in (state.transitions ?? []).enumerated() where workflow.states[t.to] == nil {
                issues.append(.init(severity: .error, message: "Transition to '\(t.to)' references non-existent state", location: "states.\(stateID).transitions[\(i)]"))
            }
        }
        if !workflow.states.values.contains(where: { $0.type == "end" }) {
            issues.append(.init(severity: .warning, message: "No state with type 'end' found", location: "states"))
        }
        var visited = Set<String>()
        var queue = [workflow.initialState]
        while !queue.isEmpty {
            let current = queue.removeFirst()
            guard visited.insert(current).inserted else { continue }
            queue.append(contentsOf: (workflow.states[current]?.transitions ?? []).map(\.to))
        }
        for orphan in Set(workflow.states.keys).subtracting(visited) {
            issues.append(.init(severity: .warning, message: "State '\(orphan)' is unreachable from initial_state", location: "states.\(orphan)"))
        }
        if let order = workflow.stateOrder {
            let knownIDs = Set(workflow.states.keys)
            let phantomIDs = order.filter { !knownIDs.contains($0) }
            if !phantomIDs.isEmpty {
                issues.append(.init(severity: .warning, message: "state_order contains unknown state IDs: \(phantomIDs.sorted().joined(separator: ", "))", location: "states"))
            }
            if !order.contains(workflow.initialState) {
                issues.append(.init(severity: .warning, message: "state_order does not include initial_state '\(workflow.initialState)'; source ordering is misleading", location: "states"))
            }
        }
        return issues
    }

    static func validateAgentReferences(workflow: WorkflowDefinition, catalog: AgentCatalog) -> [ValidationIssue] {
        let catalogIDs = Set(catalog.agents.map(\.id))
        var issues: [ValidationIssue] = []
        for (stateID, state) in workflow.states {
            if !catalogIDs.contains(state.owner) {
                issues.append(.init(severity: .error, message: "State owner '\(state.owner)' not found in agent catalog", location: "states.\(stateID).owner"))
            }
            for task in allTasks(in: state.run) + allTasks(in: state.runAfterApproval) where !catalogIDs.contains(task.agent) {
                issues.append(.init(severity: .error, message: "Agent '\(task.agent)' not found in catalog", location: "states.\(stateID).run"))
            }
        }
        return issues
    }

    private static func allTasks(in block: RunBlock?) -> [AgentTask] {
        guard let block else { return [] }
        return (block.sequence ?? []) + (block.parallel ?? []) + (block.then ?? [])
    }

    private static func validateAgentRefs<V>(_ catalog: AgentCatalog, map: [String: V], keyPath: KeyPath<AgentDefinition, String>, label: String, field: String) -> [ValidationIssue] {
        catalog.agents.compactMap { agent in
            let ref = agent[keyPath: keyPath]
            return map[ref] == nil ? .init(severity: .error, message: "Agent '\(agent.id)' references non-existent \(label) '\(ref)'", location: "agents.\(agent.id).\(field)") : nil
        }
    }

    static func validateBackendProfileRefs(_ catalog: AgentCatalog) -> [ValidationIssue] {
        validateAgentRefs(catalog, map: catalog.backendProfiles, keyPath: \.backendProfile, label: "backend profile", field: "backend_profile")
    }

    static func validatePermissionProfileRefs(_ catalog: AgentCatalog) -> [ValidationIssue] {
        validateAgentRefs(catalog, map: catalog.permissionProfiles, keyPath: \.permissionProfile, label: "permission profile", field: "permission_profile")
    }

    static func validateSkillRefs(_ catalog: AgentCatalog) -> [ValidationIssue] {
        validateAgentRefs(catalog, map: catalog.skills, keyPath: \.skillRef, label: "skill", field: "skill_ref")
    }

    static func validateMCPRefs(_ catalog: AgentCatalog) -> [ValidationIssue] {
        var issues: [ValidationIssue] = []
        for (id, profile) in catalog.backendProfiles {
            let duplicates = Dictionary(grouping: profile.mcp, by: \.self).filter { $0.value.count > 1 }.keys.sorted()
            if !duplicates.isEmpty {
                issues.append(.init(severity: .error, message: "Backend profile '\(id)' declares duplicate MCP servers: \(duplicates.joined(separator: ", "))", location: "backend_profiles.\(id).mcp"))
            }
        }
        for agent in catalog.agents {
            guard let legacy = agent.mcpProfile?.trimmingCharacters(in: .whitespacesAndNewlines), !legacy.isEmpty else { continue }
            issues.append(.init(severity: .warning, message: "Agent '\(agent.id)' still declares legacy mcp_profile '\(legacy)'. Canonical MCP ownership is backend_profile.mcp.", location: "agents.\(agent.id).mcp_profile"))
        }
        let declared = Set(catalog.backendProfiles.values.flatMap(\.mcp))
        for (profileID, perm) in catalog.permissionProfiles {
            for legacyName in perm.mcp.legacyAllow ?? [] where !declared.contains(legacyName) {
                issues.append(.init(severity: .warning, message: "Permission profile '\(profileID)' contains legacy MCP allowance '\(legacyName)' that is not requested by any backend_profile.mcp entry. Treat it as non-runtime metadata or remove it.", location: "permission_profiles.\(profileID).mcp"))
            }
        }
        return issues
    }

    static func validateOutputContractRefs(_ catalog: AgentCatalog) -> [ValidationIssue] {
        var issues: [ValidationIssue] = []
        for agent in catalog.agents {
            guard let explicit = agent.outputContract else { continue }
            if catalog.contracts[explicit] == nil {
                issues.append(.init(severity: .error, message: "Agent '\(agent.id)' references non-existent contract '\(explicit)'", location: "agents.\(agent.id).output_contract"))
            } else if agent.outputs.count > 1 {
                for output in agent.outputs where output != explicit && !hasDedicatedContractBinding(for: output, in: catalog) {
                    issues.append(.init(severity: .error, message: "Agent '\(agent.id)' output '\(output)' falls back to shared output_contract '\(explicit)'. Declare an exact or versioned contract for this output instead of relying on the agent-level fallback.", location: "agents.\(agent.id).outputs"))
                }
            }
        }
        return issues
    }

    private static func hasDedicatedContractBinding(for outputName: String, in catalog: AgentCatalog) -> Bool {
        catalog.contracts[outputName] != nil || catalog.contracts["\(outputName)_v1"] != nil || catalog.contracts.keys.contains { contractID in
            guard let stemRange = contractID.range(of: #"_v\d+$"#, options: .regularExpression) else { return false }
            return outputName.hasPrefix(contractID[..<stemRange.lowerBound]) && outputName != contractID
        }
    }

    static func validateArtifactRefs(_ catalog: AgentCatalog) -> [ValidationIssue] {
        let artifactIDs = Set(catalog.artifacts.keys)
        var issues: [ValidationIssue] = []
        for agent in catalog.agents {
            for input in agent.inputs where !artifactIDs.contains(input) {
                issues.append(.init(severity: .warning, message: "Agent '\(agent.id)' input '\(input)' not found in artifacts", location: "agents.\(agent.id).inputs"))
            }
            for output in agent.outputs where !artifactIDs.contains(output) {
                issues.append(.init(severity: .warning, message: "Agent '\(agent.id)' output '\(output)' not found in artifacts", location: "agents.\(agent.id).outputs"))
            }
        }
        return issues
    }

    static func validateProviderCoverage(workflow: WorkflowDefinition, catalog: AgentCatalog) -> [ValidationIssue] {
        let available = Set(catalog.backendProfiles.values.map(\.provider))
        return workflow.workflow.requiredProviders.compactMap {
            available.contains($0) ? nil : .init(severity: .error, message: "Required provider '\($0)' not covered by any backend profile", location: "workflow.required_providers")
        }
    }

    static func validateEnvPlaceholders(_ catalog: AgentCatalog) -> [ValidationIssue] {
        let wellFormed = /\$\{([^}]*)\}/
        let surfaces: [(String, String)] = catalog.paths.map { ("paths.\($0.key)", $0.value) }
            + catalog.artifacts.map { ("artifacts.\($0.key)", $0.value) }
            + catalog.agents.compactMap { a in a.worktreePolicy.map { ("agents.\(a.id).worktree_policy.path", $0.path) } }
        var issues: [ValidationIssue] = []
        for (location, value) in surfaces {
            let matches = value.matches(of: wellFormed)
            for match in matches {
                let content = String(match.1)
                if !content.contains(":-") && !content.contains(":+") {
                    issues.append(.init(severity: .warning, message: "Env placeholder '\(content)' has no default value", location: location))
                }
            }
            if value.contains("${"), value.components(separatedBy: "${").count - 1 > matches.count {
                issues.append(.init(severity: .error, message: "Malformed env placeholder (unclosed '${') detected", location: location))
            }
        }
        return issues
    }

    static func validateRunBlockSemantics(_ workflow: WorkflowDefinition) -> [ValidationIssue] {
        workflow.states.flatMap { stateID, state in
            (state.run.map { validateSingleRunBlock($0, stateID: stateID, blockName: "run") } ?? [])
                + (state.runAfterApproval.map { validateSingleRunBlock($0, stateID: stateID, blockName: "run_after_approval") } ?? [])
        }
    }

    private static func validateSingleRunBlock(_ block: RunBlock, stateID: String, blockName: String) -> [ValidationIssue] {
        var issues: [ValidationIssue] = []
        if let seq = block.sequence {
            issues += seq.isEmpty
                ? [.init(severity: .warning, message: "Empty sequence block", location: "states.\(stateID).\(blockName).sequence")]
                : validateOutputPolicies(seq, stateID: stateID, blockName: blockName, phaseName: "sequence")
        }
        if let par = block.parallel {
            issues += par.isEmpty
                ? [.init(severity: .error, message: "Empty parallel block in fanout", location: "states.\(stateID).\(blockName).parallel")]
                : validateOutputPolicies(par, stateID: stateID, blockName: blockName, phaseName: "parallel")
        }
        if let then = block.then {
            issues += validateOutputPolicies(then, stateID: stateID, blockName: blockName, phaseName: "then")
            if let par = block.parallel {
                let parallelAgents = Set(par.map(\.agent))
                for task in then where parallelAgents.contains(task.agent) {
                    issues.append(.init(severity: .warning, message: "Agent '\(task.agent)' appears in both parallel and then blocks", location: "states.\(stateID).\(blockName).then"))
                }
            }
        }
        return issues
    }

    private static func validateOutputPolicies(_ tasks: [AgentTask], stateID: String, blockName: String, phaseName: String) -> [ValidationIssue] {
        tasks.flatMap { task -> [ValidationIssue] in
            guard let policies = task.outputPolicies, !policies.isEmpty else { return [] }
            let outputs = Set(task.outputs ?? [])
            return policies.keys.filter { !outputs.contains($0) }.map {
                .init(severity: .error, message: "output_policies key '\($0)' does not match any declared task output", location: "states.\(stateID).\(blockName).\(phaseName).\(task.task).output_policies")
            }
        }
    }
}
