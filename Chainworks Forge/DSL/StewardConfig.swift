import Foundation

nonisolated struct StewardConfig: Codable, Hashable, Sendable {
    let schemaVersion: Int
    let windows: WindowConfig
    let thresholds: [String: ThresholdEntry]
    let triggers: TriggerConfig
    let contextStrategyProfiles: [String: StewardContextStrategyProfile]

    enum CodingKeys: String, CodingKey {
        case windows, thresholds, triggers
        case schemaVersion = "schema_version", contextStrategyProfiles = "context_strategy_profiles"
    }
}

nonisolated struct WindowConfig: Codable, Hashable, Sendable {
    let observationWindowSize, baselineWindowSize, minimumWindowSize, maximumWindowAgeDays: Int

    enum CodingKeys: String, CodingKey {
        case observationWindowSize = "observation_window_size", baselineWindowSize = "baseline_window_size"
        case minimumWindowSize = "minimum_window_size", maximumWindowAgeDays = "maximum_window_age_days"
    }
}

nonisolated struct ThresholdEntry: Codable, Hashable, Sendable {
    let method: String
    let trigger: Double
}

nonisolated struct TriggerConfig: Codable, Hashable, Sendable {
    let postRunHook: PostRunHookConfig
    let onConfigChange: OnConfigChangeConfig
    let schedule: ScheduleConfig

    enum CodingKeys: String, CodingKey {
        case schedule
        case postRunHook = "post_run_hook", onConfigChange = "on_config_change"
    }
}

nonisolated struct PostRunHookConfig: Codable, Hashable, Sendable {
    let enabled: Bool
    let runInterval: Int
    enum CodingKeys: String, CodingKey { case enabled, runInterval = "run_interval" }
}

nonisolated struct OnConfigChangeConfig: Codable, Hashable, Sendable { let enabled: Bool }
nonisolated struct ScheduleConfig: Codable, Hashable, Sendable { let enabled: Bool; let cron: String }

nonisolated enum StewardHandoffMode: String, Codable, Sendable {
    case selective, full
    case fullForward = "full_forward"
}

nonisolated enum StewardContextContinuityMode: String, Codable, Sendable {
    case familyWithinRun = "family_within_run"
    case none
}

nonisolated struct StewardContextStrategyProfile: Codable, Hashable, Sendable {
    let defaultHandoffMode: StewardHandoffMode
    let defaultModelTier, escalationModelTier: String?
    let agents: [String: StewardContextStrategyAgentProfile]

    enum CodingKeys: String, CodingKey {
        case agents
        case defaultHandoffMode = "default_handoff_mode", defaultModelTier = "default_model_tier", escalationModelTier = "escalation_model_tier"
    }
}

nonisolated struct StewardContextStrategyAgentProfile: Codable, Hashable, Sendable {
    let continuityMode: StewardContextContinuityMode?
    let handoffPolicy: StewardContextHandoffPolicy?

    enum CodingKeys: String, CodingKey {
        case continuityMode = "continuity_mode", handoffPolicy = "handoff_policy"
    }
}

nonisolated struct StewardContextHandoffPolicy: Codable, Hashable, Sendable {
    let mandatory, summarized, lazy: [String]
    enum CodingKeys: String, CodingKey { case mandatory, summarized, lazy }

    init(mandatory: [String] = [], summarized: [String] = [], lazy: [String] = []) {
        self.mandatory = mandatory; self.summarized = summarized; self.lazy = lazy
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        mandatory = try c.decodeIfPresent([String].self, forKey: .mandatory) ?? []
        summarized = try c.decodeIfPresent([String].self, forKey: .summarized) ?? []
        lazy = try c.decodeIfPresent([String].self, forKey: .lazy) ?? []
    }
}

extension StewardConfig {
    private static let defaultWildcardHandoff = StewardContextHandoffPolicy(mandatory: ["current_task_description"], summarized: [], lazy: ["*"])

    static let defaultConfig = StewardConfig(
        schemaVersion: 1,
        windows: .init(observationWindowSize: 20, baselineWindowSize: 20, minimumWindowSize: 5, maximumWindowAgeDays: 90),
        thresholds: [
            "timing": .init(method: "median_percentage", trigger: 0.30),
            "rework": .init(method: "mean_percentage", trigger: 0.50),
            "quality": .init(method: "ratio", trigger: 2.0),
            "cost": .init(method: "median_percentage", trigger: 0.25),
            "stability": .init(method: "ratio", trigger: 2.0),
        ],
        triggers: .init(
            postRunHook: .init(enabled: true, runInterval: 1),
            onConfigChange: .init(enabled: true),
            schedule: .init(enabled: false, cron: "0 8 * * 1")
        ),
        contextStrategyProfiles: [
            "current_mixed_baseline": .init(defaultHandoffMode: .fullForward, defaultModelTier: nil, escalationModelTier: nil, agents: [
                "*": .init(continuityMode: nil, handoffPolicy: defaultWildcardHandoff),
            ]),
            "manual_like_long_continuity": .init(defaultHandoffMode: .fullForward, defaultModelTier: nil, escalationModelTier: nil, agents: [
                "lead_orchestrator": .init(continuityMode: .familyWithinRun, handoffPolicy: nil),
                "proposal_writer": .init(continuityMode: .familyWithinRun, handoffPolicy: nil),
                "*": .init(continuityMode: StewardContextContinuityMode.none, handoffPolicy: defaultWildcardHandoff),
            ]),
            "selective_compression_and_escalation": .init(defaultHandoffMode: .selective, defaultModelTier: "fast", escalationModelTier: "frontier", agents: [
                "proposal_writer": .init(continuityMode: nil, handoffPolicy: .init(
                    mandatory: ["idea_brief", "proposal_current", "review_corpus_bundle", "proposal_review_po", "proposal_review_ux", "proposal_review_ui", "proposal_review_architect", "proposal_review_summary", "score_lift_backlog", "proposal_fact_digest"],
                    summarized: [],
                    lazy: ["security_audit_raw"]
                )),
                "*": .init(continuityMode: nil, handoffPolicy: defaultWildcardHandoff),
            ]),
            "fresh_control": .init(defaultHandoffMode: .fullForward, defaultModelTier: "frontier", escalationModelTier: nil, agents: [
                "*": .init(continuityMode: StewardContextContinuityMode.none, handoffPolicy: defaultWildcardHandoff),
            ]),
        ]
    )
}
