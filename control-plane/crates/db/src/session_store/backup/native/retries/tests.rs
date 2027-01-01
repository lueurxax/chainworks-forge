//! Each test changes one fact of a valid retry and expects a refusal.
use super::*;

const RUN: &str = "0197a000-0000-7000-8000-000000000001";
const REQUEST: &str = "7d0c1c52-31c5-4a0e-9c0e-0a4f7a1b2c3d";
const QUOTA_JOURNAL: &str = "quota-auto-retry:ledger-1";

struct Image {
    items: Vec<Value>,
    guards: Vec<Value>,
}

impl Image {
    fn operator() -> Self {
        let command = json!({"run_id":RUN,"stage_id":"build","consume_quota_budget_now":false,"request_id":REQUEST});
        let intent =
            retry::stage_intent(&serde_json::from_value(command.clone()).unwrap()).unwrap();
        let mut image = Self::stages("operator-journal", OPERATOR_RETRY);
        image.guard("control_command_journal", "operator-journal", json!({
            "id":"operator-journal","command_type":"RetryStage","result_status":"completed","run_id":RUN,
            "caller_principal_id":"operator","caller_principal_class":"operator",
            "payload_json":json!({"RetryStage":command}).to_string()}));
        image.guard("control_command_idempotency", &json!(["operator", REQUEST, 1]).to_string(), json!({
            "command":"stages.retry","lease_state":"committed","principal_id":"operator","request_id":REQUEST,
            "lease_generation":1,"intent_hash":intent,
            "outcome_json":json!({"command":"stages.retry","run_id":RUN,"stage_id":"build","request_id":REQUEST,
                "journal_id":"operator-journal","advance_work_item_id":"second"}).to_string()}));
        image
    }

    fn quota() -> Self {
        let mut image = Self::stages(QUOTA_JOURNAL, QUOTA_RETRY);
        image.guard("control_command_journal", QUOTA_JOURNAL, json!({
            "id":QUOTA_JOURNAL,"command_type":"RetryStage","result_status":"completed","run_id":RUN,
            "caller_class":"system","caller_principal_id":QUOTA_CALLER,"caller_principal_class":"System",
            "payload_json":json!({"run_id":RUN,"stage_id":"build","source_quota_ledger_id":"ledger-1",
                "retry_reason":QUOTA_RETRY}).to_string()}));
        image
    }

    fn stages(journal: &str, reason: &str) -> Self {
        let authority = "p091-retry-authority:second";
        let wake = json!({"id":"second","kind":"advance_run","queue_rowid":i64::MAX,"run_id":RUN,"stage_id":"build",
            "status":"pending","payload_json":json!({"schema_version":"advance_run_payload.v1","run_id":RUN,
                "stage_id":"build","target_stage_execution_id":"second","retry_authority_id":authority,
                "source_stage_execution_id":"first","source_work_item_id":"second","enqueue_reason":"retry_stage",
                "reason":reason}).to_string()});
        let mut image = Self {
            items: vec![wake],
            guards: vec![],
        };
        for (id, attempt, status, settled) in [
            ("first", 1, "skipped", json!("skipped")),
            ("second", 2, "pending", Value::Null),
        ] {
            let row = json!({"id":id,"run_id":RUN,"stage_id":"build","status":status,"settlement_kind":settled,
                "attempt_number":attempt,"iteration":1,"stage_type":"implementation","completed_at":null});
            image.guard("control_stage_executions", id, row.clone());
            image.guard("stage_executions", id, row);
        }
        let row = json!({"id":authority,"entry_kind":"full_stage_retry","run_id":RUN,"stage_id":"build",
            "target_stage_execution_id":"second","source_command_journal_id":journal,
            "source_retry_work_item_id":"second","authority_state":"active"});
        image.guard(
            "control_retry_stage_execution_authorities",
            authority,
            row.clone(),
        );
        image.guard("retry_stage_execution_authorities", authority, row);
        image
    }

    fn guard(&mut self, relation: &str, identity: &str, facts: Value) {
        self.guards
            .push(json!({"relation":relation,"identity":identity,"facts":facts}));
    }

    /// Change one field in every copy of a row.
    fn set(mut self, identity: &str, field: &str, value: Value) -> Self {
        let mut changed = 0;
        for row in &mut self.guards {
            if row["identity"] == identity {
                row["facts"][field] = value.clone();
                changed += 1;
            }
        }
        assert!(changed > 0);
        self
    }

    fn without(mut self, relation: &str) -> Self {
        let before = self.guards.len();
        self.guards.retain(|row| row["relation"] != relation);
        assert!(self.guards.len() < before);
        self
    }

    fn refusal(&self) -> String {
        verify(&self.items, &self.guards).unwrap_err().to_string()
    }
}

#[test]
fn both_kinds_of_stage_retry_are_accepted() {
    for image in [Image::operator(), Image::quota()] {
        verify(&image.items, &image.guards).unwrap();
        let later = image.set("first", "attempt_number", json!(4)).set(
            "second",
            "attempt_number",
            json!(5),
        );
        verify(&later.items, &later.guards).unwrap();
    }
}

#[test]
fn attempts_must_belong_together() {
    for image in [Image::operator, Image::quota] {
        for (stage, field, value) in [
            ("first", "status", json!("failed")),
            ("first", "settlement_kind", json!("completed")),
            ("first", "attempt_number", json!(0)),
            ("first", "attempt_number", json!(2)),
            ("first", "stage_id", json!("review")),
            ("second", "attempt_number", json!(1)),
            ("second", "iteration", json!(2)),
            ("second", "stage_type", json!("manual_gate")),
            ("second", "run_id", json!("another")),
        ] {
            assert_eq!(
                image().set(stage, field, value).refusal(),
                "retry_attempt_changed",
                "{stage}.{field}"
            );
        }
    }
}

#[test]
fn an_operator_retry_needs_its_own_receipt() {
    let lease = json!(["operator", REQUEST, 1]).to_string();
    assert_eq!(
        Image::operator()
            .without("control_command_idempotency")
            .refusal(),
        "missing_retry_lease"
    );
    for (field, value) in [
        ("intent_hash", json!("other")),
        ("lease_generation", json!(0)),
        ("principal_id", json!("other")),
    ] {
        assert_eq!(
            Image::operator().set(&lease, field, value).refusal(),
            "retry_receipt_mismatch",
            "{field}"
        );
    }
    for (field, value) in [
        ("result_status", json!("failed")),
        ("caller_principal_class", json!("agent")),
    ] {
        assert_eq!(
            Image::operator()
                .set("operator-journal", field, value)
                .refusal(),
            "retry_receipt_mismatch",
            "{field}"
        );
    }
}

#[test]
fn a_hidden_instruction_needs_its_binding() {
    let payload =
        json!({"RetryStage":{"run_id":RUN,"stage_id":"build","consume_quota_budget_now":false,
        "request_id":REQUEST,"operator_instruction":"[REDACTED]"}})
        .to_string();
    let image = Image::operator().set("operator-journal", "payload_json", json!(payload));
    assert_eq!(image.refusal(), "retry_receipt_mismatch");
}

#[test]
fn an_automatic_retry_must_come_from_the_quota_recovery() {
    assert_eq!(
        Image::quota().without("control_command_journal").refusal(),
        "missing_retry_journal"
    );
    for (field, value) in [
        ("caller_principal_id", json!("operator")),
        ("caller_class", json!("operator")),
        ("run_id", json!("other")),
    ] {
        assert_eq!(
            Image::quota().set(QUOTA_JOURNAL, field, value).refusal(),
            "retry_receipt_mismatch",
            "{field}"
        );
    }
}

#[test]
fn a_retry_wake_needs_its_authority() {
    for image in [Image::operator(), Image::quota()] {
        let image = image.without("control_retry_stage_execution_authorities");
        assert_eq!(image.refusal(), "retry_authority_missing");
    }
}
