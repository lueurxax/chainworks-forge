use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RiskClassification {
        Low => "low",
        Medium => "medium",
        High => "high",
        Critical => "critical",
    }
    as_str(&self);
    parse_error("unknown RiskClassification: ");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskAcceptanceSource {
    TypedControlledRiskRow,
    ReleaseOwnerDecision,
    GovernedWaiverOrSettlement,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskAcceptanceLineage {
    pub risk_id: String,
    pub title: String,
    pub classification: RiskClassification,
    pub authority: String,
    pub journal_or_decision_id: String,
    pub source_generation_ids: Vec<String>,
    pub settled_at: DateTime<Utc>,
    pub acceptance_source: RiskAcceptanceSource,
    pub rationale: Option<String>,
}

impl RiskAcceptanceLineage {
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors: Vec<String> = [
            ("risk_id", &self.risk_id),
            ("title", &self.title),
            ("authority", &self.authority),
            ("journal_or_decision_id", &self.journal_or_decision_id),
        ]
        .into_iter()
        .filter(|(_, val)| val.trim().is_empty())
        .map(|(name, _)| format!("{name} is required and must not be empty"))
        .collect();
        if self.source_generation_ids.is_empty() {
            errors.push("source_generation_ids must contain at least one entry".into());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

pub fn risks_satisfy_enter_manual_release(lineage: &[RiskAcceptanceLineage]) -> bool {
    lineage.iter().all(|l| l.validate().is_ok())
}

pub fn reject_freeform_risk_text(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    Err(format!(
        "free-form risk text '{text}' does not satisfy enter_manual_release; \
         use a typed RiskAcceptanceLineage with governed authority"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> RiskAcceptanceLineage {
        RiskAcceptanceLineage {
            risk_id: "RISK-001".into(),
            title: "Parallel release policy".into(),
            classification: RiskClassification::Medium,
            authority: "release-owner-alice".into(),
            journal_or_decision_id: "journal-abc-123".into(),
            source_generation_ids: vec!["gen-1".into()],
            settled_at: Utc::now(),
            acceptance_source: RiskAcceptanceSource::TypedControlledRiskRow,
            rationale: Some("Accepted with mitigation plan".into()),
        }
    }

    #[test]
    fn valid_lineage_validates_ok() {
        assert!(valid().validate().is_ok());
    }

    #[test]
    fn missing_risk_id_fails_validation() {
        assert!(RiskAcceptanceLineage {
            risk_id: "".into(),
            ..valid()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn missing_authority_fails_validation() {
        assert!(RiskAcceptanceLineage {
            authority: "".into(),
            ..valid()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn empty_source_generation_ids_fails_validation() {
        assert!(RiskAcceptanceLineage {
            source_generation_ids: vec![],
            ..valid()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn risks_satisfy_enter_manual_release_requires_all_valid() {
        let v = valid();
        let bad = RiskAcceptanceLineage {
            risk_id: "".into(),
            ..valid()
        };
        assert!(risks_satisfy_enter_manual_release(&[v.clone()]));
        assert!(!risks_satisfy_enter_manual_release(&[v, bad]));
    }

    #[test]
    fn freeform_risk_text_is_rejected() {
        assert!(reject_freeform_risk_text("known risk: advisory mode confusion").is_err());
    }

    #[test]
    fn empty_freeform_text_is_ok_since_theres_nothing_to_reject() {
        assert!(reject_freeform_risk_text("").is_ok() && reject_freeform_risk_text("   ").is_ok());
    }

    #[test]
    fn risk_classification_round_trips() {
        use RiskClassification as C;
        for (s, exp) in [
            ("low", C::Low),
            ("medium", C::Medium),
            ("high", C::High),
            ("critical", C::Critical),
        ] {
            let p: C = s.parse().unwrap();
            assert_eq!((p.clone(), p.as_str()), (exp, s));
        }
    }
}
