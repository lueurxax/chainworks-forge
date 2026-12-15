import Foundation

enum RuntimeCapabilityClass: String, Codable, Sendable {
    case lifecycleCapable = "lifecycle_capable"
    case controlCapable = "control_capable"
    case operatorGrade = "operator_grade"
    case legacyOperatorGrade = "legacy_operator_grade"
}

struct RuntimeProfile: Codable, Sendable {
    let capabilityClass: RuntimeCapabilityClass
    let adapterFamily: String
    let requires: [String]
    let transportKind: String
    let mcpRealizationPath: String?

    enum CodingKeys: String, CodingKey {
        case requires
        case capabilityClass = "capability_class", adapterFamily = "adapter_family"
        case transportKind = "transport_kind", mcpRealizationPath = "mcp_realization_path"
    }
}

nonisolated struct AgentCatalog: Codable, Sendable {
    let schemaVersion: Int
    let app: AppConfig
    let paths: [String: String]
    let artifacts: [String: String]
    let skills: [String: SkillRef]
    let mcpPolicy: MCPPolicyConfig
    let mcpServerRegistry: [String: MCPServerRegistryEntry]
    let mcpProfiles: [String: MCPProfile]
    let contracts: [String: ArtifactContract]
    let backendProfiles: [String: BackendProfile]
    let permissionProfiles: [String: PermissionProfile]
    let runtimeProfiles: [String: RuntimeProfile]
    let agents: [AgentDefinition]
    var agentOrder: [String]?

    enum CodingKeys: String, CodingKey {
        case app, paths, artifacts, skills, contracts, agents
        case schemaVersion = "schema_version", mcpPolicy = "mcp_policy"
        case mcpServerRegistry = "mcp_server_registry", mcpProfiles = "mcp_profiles"
        case backendProfiles = "backend_profiles", permissionProfiles = "permission_profiles"
        case runtimeProfiles = "runtime_profiles"
    }

    init(
        schemaVersion: Int, app: AppConfig, paths: [String: String], artifacts: [String: String],
        skills: [String: SkillRef], mcpPolicy: MCPPolicyConfig = .defaultDeny,
        mcpServerRegistry: [String: MCPServerRegistryEntry] = [:], mcpProfiles: [String: MCPProfile] = [:],
        contracts: [String: ArtifactContract], backendProfiles: [String: BackendProfile],
        permissionProfiles: [String: PermissionProfile], runtimeProfiles: [String: RuntimeProfile] = [:],
        agents: [AgentDefinition]
    ) {
        self.schemaVersion = schemaVersion; self.app = app; self.paths = paths; self.artifacts = artifacts
        self.skills = skills; self.mcpPolicy = mcpPolicy; self.mcpServerRegistry = mcpServerRegistry
        self.mcpProfiles = mcpProfiles; self.contracts = contracts; self.backendProfiles = backendProfiles
        self.permissionProfiles = permissionProfiles; self.runtimeProfiles = runtimeProfiles; self.agents = agents
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        schemaVersion = try c.decode(Int.self, forKey: .schemaVersion)
        app = try c.decode(AppConfig.self, forKey: .app)
        paths = try c.decode([String: String].self, forKey: .paths)
        artifacts = try c.decode([String: String].self, forKey: .artifacts)
        skills = try c.decode([String: SkillRef].self, forKey: .skills)
        mcpPolicy = try c.decodeIfPresent(MCPPolicyConfig.self, forKey: .mcpPolicy) ?? .defaultDeny
        mcpServerRegistry = try c.decodeIfPresent([String: MCPServerRegistryEntry].self, forKey: .mcpServerRegistry) ?? [:]
        mcpProfiles = try c.decodeIfPresent([String: MCPProfile].self, forKey: .mcpProfiles) ?? [:]
        contracts = try c.decode([String: ArtifactContract].self, forKey: .contracts)
        backendProfiles = try c.decode([String: BackendProfile].self, forKey: .backendProfiles)
        permissionProfiles = try c.decode([String: PermissionProfile].self, forKey: .permissionProfiles)
        runtimeProfiles = try c.decodeIfPresent([String: RuntimeProfile].self, forKey: .runtimeProfiles) ?? [:]
        agents = try c.decode([AgentDefinition].self, forKey: .agents)
    }
}

struct AppConfig: Codable, Sendable {
    let name, runtime, transport, description, ideaInputMode, runResumePolicy: String
    let singleActiveRunPerIdea: Bool
    let requiredProviders: [String]

    enum CodingKeys: String, CodingKey {
        case name, runtime, transport, description
        case ideaInputMode = "idea_input_mode", singleActiveRunPerIdea = "single_active_run_per_idea"
        case runResumePolicy = "run_resume_policy", requiredProviders = "required_providers"
    }
}

enum ToolchainCacheScope: String, Codable, Sendable { case run, session }

struct ToolchainCachePolicy: Codable, Sendable {
    let version: Int
    let enabled: Bool
    let xcodeScope: ToolchainCacheScope?
    let goScope: ToolchainCacheScope?

    enum CodingKeys: String, CodingKey {
        case version, enabled
        case xcodeScope = "xcode_scope", goScope = "go_scope"
    }

    var effectiveXcodeScope: ToolchainCacheScope? { enabled ? (xcodeScope ?? .run) : nil }
    var effectiveGoScope: ToolchainCacheScope? { enabled ? (goScope ?? .session) : nil }
}

struct AgentDefinition: Codable, Sendable, Identifiable {
    let id, title, mode: String
    let group: String?
    let backendProfile, permissionProfile: String
    let mcpProfile: String?
    let skillRef: String
    let skillRole: String?
    let worktreePolicy: WorktreePolicy?
    let requiredTools: [String]?
    let inputs, outputs: [String]
    let outputContract: String?
    let requiresHumanApproval: Bool
    let xcodeBrokerRequired, xcodeShimInjectionSignal, requiresXcodeHostExecution: Bool?
    let prompt: String
    let notes, sessionReuseScope, sessionFamilyID: String?
    let toolchainCachePolicy: ToolchainCachePolicy?

    enum CodingKeys: String, CodingKey {
        case id, title, mode, group, prompt, notes, inputs, outputs
        case backendProfile = "backend_profile", permissionProfile = "permission_profile"
        case mcpProfile = "mcp_profile", skillRef = "skill_ref", skillRole = "skill_role"
        case worktreePolicy = "worktree_policy", requiredTools = "required_tools"
        case outputContract = "output_contract", requiresHumanApproval = "requires_human_approval"
        case xcodeBrokerRequired = "xcode_broker_required"
        case xcodeShimInjectionSignal = "xcode_shim_injection_signal"
        case requiresXcodeHostExecution = "requires_xcode_host_execution"
        case sessionReuseScope = "session_reuse_scope", sessionFamilyID = "session_family_id"
        case toolchainCachePolicy = "toolchain_cache_policy"
    }

    init(
        id: String, title: String, mode: String, group: String? = nil, backendProfile: String,
        permissionProfile: String, mcpProfile: String? = nil, skillRef: String, skillRole: String? = nil,
        worktreePolicy: WorktreePolicy? = nil, requiredTools: [String]? = nil, inputs: [String], outputs: [String],
        outputContract: String? = nil, requiresHumanApproval: Bool, xcodeBrokerRequired: Bool? = nil,
        xcodeShimInjectionSignal: Bool? = nil, requiresXcodeHostExecution: Bool? = nil, prompt: String,
        notes: String? = nil, sessionReuseScope: String? = nil, sessionFamilyID: String? = nil,
        toolchainCachePolicy: ToolchainCachePolicy? = nil
    ) {
        self.id = id; self.title = title; self.mode = mode; self.group = group
        self.backendProfile = backendProfile; self.permissionProfile = permissionProfile
        self.mcpProfile = mcpProfile; self.skillRef = skillRef; self.skillRole = skillRole
        self.worktreePolicy = worktreePolicy; self.requiredTools = requiredTools
        self.inputs = inputs; self.outputs = outputs; self.outputContract = outputContract
        self.requiresHumanApproval = requiresHumanApproval; self.xcodeBrokerRequired = xcodeBrokerRequired
        self.xcodeShimInjectionSignal = xcodeShimInjectionSignal; self.requiresXcodeHostExecution = requiresXcodeHostExecution
        self.prompt = prompt; self.notes = notes; self.sessionReuseScope = sessionReuseScope
        self.sessionFamilyID = sessionFamilyID; self.toolchainCachePolicy = toolchainCachePolicy
    }
}

struct BackendProfile: Codable, Sendable {
    let provider, model: String
    let effort: String?
    let temperature: Double?
    let maxTurns: Int
    let structuredOutput: String
    let mcp: [String]
    let runtimeProfile: String?

    enum CodingKeys: String, CodingKey {
        case provider, model, effort, temperature, mcp
        case maxTurns = "max_turns", structuredOutput = "structured_output", runtimeProfile = "runtime_profile"
    }

    init(
        provider: String, model: String, effort: String?, temperature: Double?, maxTurns: Int,
        structuredOutput: String, mcp: [String] = [], runtimeProfile: String? = nil
    ) {
        self.provider = provider; self.model = model; self.effort = effort; self.temperature = temperature
        self.maxTurns = maxTurns; self.structuredOutput = structuredOutput
        self.mcp = Array(Set(mcp)).sorted(); self.runtimeProfile = runtimeProfile
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        provider = try c.decode(String.self, forKey: .provider)
        model = try c.decode(String.self, forKey: .model)
        effort = try c.decodeIfPresent(String.self, forKey: .effort)
        temperature = try c.decodeIfPresent(Double.self, forKey: .temperature)
        maxTurns = try c.decode(Int.self, forKey: .maxTurns)
        structuredOutput = try c.decode(String.self, forKey: .structuredOutput)
        mcp = Array(Set(try c.decodeIfPresent([String].self, forKey: .mcp) ?? [])).sorted()
        runtimeProfile = try c.decodeIfPresent(String.self, forKey: .runtimeProfile)
    }
}

struct PermissionProfile: Codable, Sendable {
    let filesystem: FilesystemPermissions
    let git: GitPermissions
    let shell: ShellPermissions
    let network: NetworkPermissions
    let mcp: MCPPermissions
}

struct ArtifactContract: Codable, Sendable {
    let format: String
    let requiredFields: [String]
    let machineFormat, humanFormat, validationMode, rawArtifactName, normalizedArtifactName: String?

    init(
        format: String, requiredFields: [String], machineFormat: String? = nil, humanFormat: String? = nil,
        validationMode: String? = nil, rawArtifactName: String? = nil, normalizedArtifactName: String? = nil
    ) {
        self.format = format; self.requiredFields = requiredFields; self.machineFormat = machineFormat
        self.humanFormat = humanFormat; self.validationMode = validationMode
        self.rawArtifactName = rawArtifactName; self.normalizedArtifactName = normalizedArtifactName
    }

    enum CodingKeys: String, CodingKey {
        case format
        case requiredFields = "required_fields", machineFormat = "machine_format", humanFormat = "human_format"
        case validationMode = "validation_mode", rawArtifactName = "raw_artifact_name"
        case normalizedArtifactName = "normalized_artifact_name"
    }
}

struct SkillRef: Codable, Sendable {
    let type: String
    let path, name, description: String?
}

struct WorktreePolicy: Codable, Sendable {
    let strategy, path: String
    let baseBranch: String?
    let writeEnabled: Bool

    enum CodingKeys: String, CodingKey {
        case strategy, path
        case baseBranch = "base_branch", writeEnabled = "write_enabled"
    }
}

struct FilesystemPermissions: Codable, Sendable { let read, write, deny: [String]? }
struct GitPermissions: Codable, Sendable { let status, diff, checkout, commit, push: Bool? }
struct ShellPermissions: Codable, Sendable { let allow, deny: [String]? }
struct NetworkPermissions: Codable, Sendable { let allow: [String]? }

struct MCPPermissions: Codable, Sendable {
    let legacyAllow: [String]?
    let runtimeAuthority: Bool

    enum CodingKeys: String, CodingKey {
        case allow
        case legacyAllow = "legacy_allow", runtimeAuthority = "runtime_authority"
    }

    init(allow: [String]? = nil, legacyAllow: [String]? = nil, runtimeAuthority: Bool = false) {
        self.legacyAllow = legacyAllow ?? allow
        self.runtimeAuthority = runtimeAuthority
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        legacyAllow = try c.decodeIfPresent([String].self, forKey: .legacyAllow)
            ?? c.decodeIfPresent([String].self, forKey: .allow)
        runtimeAuthority = try c.decodeIfPresent(Bool.self, forKey: .runtimeAuthority) ?? false
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encodeIfPresent(legacyAllow, forKey: .legacyAllow)
        try c.encode(runtimeAuthority, forKey: .runtimeAuthority)
    }
}

nonisolated struct MCPPolicyConfig: Codable, Sendable, Equatable {
    let defaultProfile, runtimeAuthority, permissionProfileMCPMode: String
    let zeroMCPIsPreferredBaseline: Bool
    let unsupportedRequiredExtensionBehavior, unsupportedOptionalExtensionBehavior: String

    enum CodingKeys: String, CodingKey {
        case defaultProfile = "default_profile", runtimeAuthority = "runtime_authority"
        case permissionProfileMCPMode = "permission_profile_mcp_mode"
        case zeroMCPIsPreferredBaseline = "zero_mcp_is_preferred_baseline"
        case unsupportedRequiredExtensionBehavior = "unsupported_required_extension_behavior"
        case unsupportedOptionalExtensionBehavior = "unsupported_optional_extension_behavior"
    }

    static let defaultDeny = MCPPolicyConfig(
        defaultProfile: "none", runtimeAuthority: "agent.mcp_profile",
        permissionProfileMCPMode: "legacy_ceiling_only", zeroMCPIsPreferredBaseline: true,
        unsupportedRequiredExtensionBehavior: "fail_preflight", unsupportedOptionalExtensionBehavior: "drop_and_record"
    )
}

struct MCPServerRegistryEntry: Codable, Sendable, Equatable {
    let runtimeIDs: [String: String]
    let sessionScoped: Bool
    let assignmentPolicy, riskClass: String
    let notes: String?

    enum CodingKeys: String, CodingKey {
        case notes
        case runtimeIDs = "runtime_ids", sessionScoped = "session_scoped"
        case assignmentPolicy = "assignment_policy", riskClass = "risk_class"
    }
}

struct MCPProfile: Codable, Sendable, Equatable {
    let requiredExtensions, optionalExtensions: [String]
    let fallbackPolicy: String

    enum CodingKeys: String, CodingKey {
        case requiredExtensions = "required_extensions", optionalExtensions = "optional_extensions"
        case fallbackPolicy = "fallback_policy"
    }

    var allRequestedExtensions: [String] { Array(Set(requiredExtensions + optionalExtensions)).sorted() }
}

struct ResolvedMCPProfile: Codable, Sendable, Equatable {
    let profileID: String
    let requiredExtensions, optionalExtensions, requestedExtensions: [String]
    let fallbackPolicy: String

    static let none = ResolvedMCPProfile(
        profileID: "none", requiredExtensions: [], optionalExtensions: [], requestedExtensions: [],
        fallbackPolicy: "allow_without_extensions"
    )
}

extension AgentCatalog {
    func groupedAgents() -> [(label: String, agents: [AgentDefinition])] {
        func nonEmpty(_ s: String?) -> String? {
            s.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.flatMap { $0.isEmpty ? nil : $0 }
        }
        func normalizeLabel(_ label: String) -> String {
            guard let trimmed = nonEmpty(label) else { return "Other" }
            return trimmed.split(separator: " ").map { $0.prefix(1).uppercased() + $0.dropFirst().lowercased() }.joined(separator: " ")
        }

        var groups: [String: [AgentDefinition]] = [:]
        var order: [String] = []
        for agent in agents {
            let raw = nonEmpty(agent.group) ?? nonEmpty(agent.mode)?.capitalized
                ?? nonEmpty(agent.backendProfile) ?? nonEmpty(agent.skillRole) ?? "Other"
            let normalized = normalizeLabel(raw)
            if groups[normalized] == nil { order.append(normalized); groups[normalized] = [] }
            groups[normalized]?.append(agent)
        }
        return order.map { ($0, groups[$0]!) }
    }
}
