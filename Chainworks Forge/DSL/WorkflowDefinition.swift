import Foundation

nonisolated struct WorkflowDefinition: Codable, Sendable {
    let schemaVersion: Int
    let workflow: WorkflowMeta
    let discovery: DiscoveryConfig?
    let variables: [String: AnyCodableValue]?
    let failurePolicy: FailurePolicy?
    let scoring: ScoringConfig?
    let initialState: String
    let states: [String: WorkflowState]
    var stateOrder: [String]? = nil

    enum CodingKeys: String, CodingKey {
        case workflow, discovery, variables, scoring, states
        case schemaVersion = "schema_version", failurePolicy = "failure_policy", initialState = "initial_state"
    }

    init(
        schemaVersion: Int, workflow: WorkflowMeta, discovery: DiscoveryConfig? = nil,
        variables: [String: AnyCodableValue]?, failurePolicy: FailurePolicy?, scoring: ScoringConfig?,
        initialState: String, states: [String: WorkflowState]
    ) {
        self.schemaVersion = schemaVersion; self.workflow = workflow; self.discovery = discovery
        self.variables = variables; self.failurePolicy = failurePolicy; self.scoring = scoring
        self.initialState = initialState; self.states = states
    }
}

struct DiscoveryConfig: Codable, Sendable {
    let legacyBroadDiscoveryPolicy: LegacyBroadDiscoveryPolicy?
    enum CodingKeys: String, CodingKey { case legacyBroadDiscoveryPolicy = "legacy_broad_discovery_policy" }
}

enum LegacyBroadDiscoveryPolicy: String, Codable, Sendable {
    case disabled
    case workflowOptIn = "workflow_opt_in"
}

struct WorkflowMeta: Codable, Sendable {
    let id, name: String
    let usesAgentCatalog: String?
    let description: String
    let ideaInput: IdeaInputConfig?
    let execution: ExecutionConfig
    let requiredProviders: [String]

    enum CodingKeys: String, CodingKey {
        case id, name, description, execution
        case usesAgentCatalog = "uses_agent_catalog", ideaInput = "idea_input", requiredProviders = "required_providers"
    }
}

struct WorkflowState: Codable, Sendable {
    let label: String
    let type: String?
    let owner: String
    let approval, approvalPolicy: String?
    let run, runAfterApproval: RunBlock?
    let loop: LoopConfig?
    let transitions: [Transition]?

    enum CodingKeys: String, CodingKey {
        case label, type, owner, approval, run, loop, transitions
        case approvalPolicy = "approval_policy", runAfterApproval = "run_after_approval"
    }

    init(
        label: String, type: String?, owner: String, approval: String?, approvalPolicy: String? = nil,
        run: RunBlock?, runAfterApproval: RunBlock?, loop: LoopConfig?, transitions: [Transition]?
    ) {
        self.label = label; self.type = type; self.owner = owner; self.approval = approval
        self.approvalPolicy = approvalPolicy; self.run = run; self.runAfterApproval = runAfterApproval
        self.loop = loop; self.transitions = transitions
    }
}

struct RunBlock: Codable, Sendable { let sequence, parallel, then: [AgentTask]? }

struct AgentTask: Codable, Sendable {
    let agent, task: String
    let inputs, outputs: [String]?
    let outputPolicies: [String: OutputPolicyDefinition]?

    enum CodingKeys: String, CodingKey {
        case agent, task, inputs, outputs
        case outputPolicies = "output_policies"
    }

    init(agent: String, task: String, inputs: [String]?, outputs: [String]?, outputPolicies: [String: OutputPolicyDefinition]? = nil) {
        self.agent = agent; self.task = task; self.inputs = inputs; self.outputs = outputs; self.outputPolicies = outputPolicies
    }
}

struct OutputPolicyDefinition: Codable, Sendable {
    let reusePolicy: OutputReusePolicyDefinition?
    enum CodingKeys: String, CodingKey { case reusePolicy = "reuse_policy" }
}

enum OutputReusePolicyDefinition: String, Codable, Sendable {
    case mustProduce = "must_produce"
    case allowUnchangedExisting = "allow_unchanged_existing"
}

struct Transition: Codable, Sendable { let to, when: String }
struct LoopConfig: Codable, Sendable { let counter, max: String }

struct FailurePolicy: Codable, Sendable {
    let onError, onLoopBudgetExhausted: String
    let preserveArtifacts: Bool

    enum CodingKeys: String, CodingKey {
        case onError = "on_error", onLoopBudgetExhausted = "on_loop_budget_exhausted", preserveArtifacts = "preserve_artifacts"
    }
}

struct ExecutionConfig: Codable, Sendable {
    let singleActiveRunPerIdea: Bool
    let resumePolicy: String
    let requiresProjectAccess: Bool

    enum CodingKeys: String, CodingKey {
        case singleActiveRunPerIdea = "single_active_run_per_idea", resumePolicy = "resume_policy", requiresProjectAccess = "requires_project_access"
    }

    init(singleActiveRunPerIdea: Bool, resumePolicy: String, requiresProjectAccess: Bool = false) {
        self.singleActiveRunPerIdea = singleActiveRunPerIdea; self.resumePolicy = resumePolicy; self.requiresProjectAccess = requiresProjectAccess
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        singleActiveRunPerIdea = try c.decode(Bool.self, forKey: .singleActiveRunPerIdea)
        resumePolicy = try c.decode(String.self, forKey: .resumePolicy)
        requiresProjectAccess = try c.decodeIfPresent(Bool.self, forKey: .requiresProjectAccess) ?? false
    }
}

struct IdeaInputConfig: Codable, Sendable { let mode: String }
struct ScoringConfig: Codable, Sendable { let proposal: ProposalScoring?; let implementation: ImplementationScoring? }

struct ProposalScoring: Codable, Sendable {
    let aggregateFormula: String?
    let passWhen: [String]?
    enum CodingKeys: String, CodingKey { case aggregateFormula = "aggregate_formula", passWhen = "pass_when" }
}

struct ImplementationScoring: Codable, Sendable {
    let implementedWhen: [String]?
    enum CodingKeys: String, CodingKey { case implementedWhen = "implemented_when" }
}

enum AnyCodableValue: Codable, Sendable {
    case string(String), int(Int), double(Double), bool(Bool)
    case array([AnyCodableValue]), dictionary([String: AnyCodableValue]), null

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let v = try? c.decode(Bool.self) { self = .bool(v) }
        else if let v = try? c.decode(Int.self) { self = .int(v) }
        else if let v = try? c.decode(Double.self) { self = .double(v) }
        else if let v = try? c.decode(String.self) { self = .string(v) }
        else if let v = try? c.decode([AnyCodableValue].self) { self = .array(v) }
        else if let v = try? c.decode([String: AnyCodableValue].self) { self = .dictionary(v) }
        else { throw DecodingError.typeMismatch(AnyCodableValue.self, .init(codingPath: decoder.codingPath, debugDescription: "Unsupported type")) }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .string(let v): try c.encode(v)
        case .int(let v): try c.encode(v)
        case .double(let v): try c.encode(v)
        case .bool(let v): try c.encode(v)
        case .array(let v): try c.encode(v)
        case .dictionary(let v): try c.encode(v)
        case .null: try c.encodeNil()
        }
    }
}
