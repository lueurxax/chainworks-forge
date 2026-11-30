pub(super) const STEWARD_WORKFLOW: &str = r#"
workflow:
  id: steward-trigger
  family: steward_family
  risk_class: standard
  stack: rust
initial_state: done
states:
  done:
    label: Done
    type: end
    owner: lead
"#;

pub(super) const STEWARD_CATALOG: &str = r#"
backend_profiles:
  lead_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: lead
    system_role: lead
    backend_profile: lead_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#;

pub(super) const COMPUTE_RETRY_WORKFLOW: &str = r#"
workflow:
  id: compute-retry
initial_state: build
states:
  build:
    label: Build
    owner: worker
    run:
      sequence:
        - agent: worker
          task: implement
          outputs:
            - implementation_progress
"#;

pub(super) const COMPUTE_RETRY_CATALOG: &str = r#"
backend_profiles:
  worker_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: worker
    system_role: lead
    backend_profile: worker_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#;

pub(super) const TERMINAL_WORKER_CATALOG: &str = r#"
backend_profiles:
  worker_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#;

pub(super) const IMPLEMENTATION_CATALOG: &str = r#"
artifacts:
  lead_resolution: ${CHAINWORKS_META_ROOT:-.chainworks}/mediation/lead-resolution.json
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/implementation/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
agents:
  - id: code_writer
    system_role: lead
    backend_profile: code_writer_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
    output_contract: implementation_self_assessment_v2
"#;
