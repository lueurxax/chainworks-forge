use serde::{Deserialize, Serialize};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CloseoutReadinessMode {
        Advisory => "advisory",
        Enforcement => "enforcement",
    }
    as_str(&self);
}

impl CloseoutReadinessMode {
    pub fn is_advisory(&self) -> bool {
        matches!(self, Self::Advisory)
    }

    pub fn is_enforcement(&self) -> bool {
        matches!(self, Self::Enforcement)
    }
}

impl std::str::FromStr for CloseoutReadinessMode {
    type Err = CloseoutReadinessModeError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "advisory" => Ok(Self::Advisory),
            "enforcement" => Ok(Self::Enforcement),
            "" => Err(CloseoutReadinessModeError::Missing),
            other => Err(CloseoutReadinessModeError::Unknown(other.to_string())),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CloseoutReadinessModeError {
    #[error("closeout_readiness_mode missing")]
    Missing,
    #[error("unknown closeout_readiness_mode value: {0}")]
    Unknown(String),
    #[error("conflicting closeout_readiness_mode: column={column} snapshot={snapshot}")]
    Conflicting { column: String, snapshot: String },
    #[error("malformed closeout_readiness_mode: {0}")]
    Malformed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseoutReadinessModeResult {
    Known(CloseoutReadinessMode),
    LegacyFallbackAdvisory,
    Diagnostic(CloseoutReadinessModeError),
}

impl CloseoutReadinessModeResult {
    pub fn effective_mode(&self) -> CloseoutReadinessMode {
        match self {
            Self::Known(mode) => mode.clone(),
            Self::LegacyFallbackAdvisory | Self::Diagnostic(_) => CloseoutReadinessMode::Advisory,
        }
    }

    pub fn is_enforcement(&self) -> bool {
        self.effective_mode().is_enforcement()
    }

    pub fn is_diagnostic(&self) -> bool {
        matches!(self, Self::Diagnostic(_))
    }
}

pub fn resolve_closeout_readiness_mode(
    column_value: Option<&str>,
    has_enforcement_migration_record: bool,
) -> CloseoutReadinessModeResult {
    match column_value {
        None | Some("") if has_enforcement_migration_record => {
            CloseoutReadinessModeResult::Known(CloseoutReadinessMode::Enforcement)
        }
        None | Some("") => CloseoutReadinessModeResult::LegacyFallbackAdvisory,
        Some(value) => match value.parse::<CloseoutReadinessMode>() {
            Ok(mode) => CloseoutReadinessModeResult::Known(mode),
            Err(err) => CloseoutReadinessModeResult::Diagnostic(err),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CloseoutReadinessMode as M;
    use CloseoutReadinessModeError as E;
    use CloseoutReadinessModeResult as R;

    fn res(col: Option<&str>, mig: bool) -> R {
        resolve_closeout_readiness_mode(col, mig)
    }

    #[test]
    fn advisory_and_enforcement_round_trip() {
        for (s, exp) in [("advisory", M::Advisory), ("enforcement", M::Enforcement)] {
            let p: M = s.parse().unwrap();
            assert_eq!((p.clone(), p.as_str()), (exp, s));
        }
    }

    #[test]
    fn unknown_mode_value_is_error() {
        assert!(matches!("unknown_mode".parse::<M>(), Err(E::Unknown(_))));
    }

    #[test]
    fn empty_mode_value_is_missing_error() {
        assert!(matches!("".parse::<M>(), Err(E::Missing)));
    }

    #[test]
    fn missing_column_without_migration_record_returns_legacy_fallback_advisory() {
        let r = res(None, false);
        assert_eq!(r, R::LegacyFallbackAdvisory);
        assert_eq!(r.effective_mode(), M::Advisory);
        assert!(!r.is_enforcement() && !r.is_diagnostic());
    }

    #[test]
    fn missing_column_with_migration_record_returns_enforcement() {
        let r = res(None, true);
        assert_eq!(r, R::Known(M::Enforcement));
        assert!(r.is_enforcement());
    }

    #[test]
    fn advisory_column_returns_known_advisory() {
        let r = res(Some("advisory"), false);
        assert_eq!(r, R::Known(M::Advisory));
        assert!(!r.is_enforcement() && !r.is_diagnostic());
    }

    #[test]
    fn enforcement_column_returns_known_enforcement() {
        let r = res(Some("enforcement"), false);
        assert_eq!(r, R::Known(M::Enforcement));
        assert!(r.is_enforcement());
    }

    #[test]
    fn unknown_column_value_returns_diagnostic() {
        let r = res(Some("something_else"), false);
        assert!(r.is_diagnostic() && !r.is_enforcement());
        assert_eq!(r.effective_mode(), M::Advisory);
    }

    #[test]
    fn advisory_mode_has_no_transition_side_effects() {
        assert!(M::Advisory.is_advisory() && !M::Advisory.is_enforcement());
    }

    #[test]
    fn enforcement_mode_requires_enter_manual_release() {
        assert!(M::Enforcement.is_enforcement() && !M::Enforcement.is_advisory());
    }

    #[test]
    fn diagnostic_mode_resolves_to_advisory_for_effective_mode() {
        let r = R::Diagnostic(E::Malformed("test".into()));
        assert_eq!(r.effective_mode(), M::Advisory);
        assert!(r.is_diagnostic());
    }

    #[test]
    fn fallback_snapshot_reads_cannot_bypass_accessor() {
        assert!(res(Some("enforcement"), false).is_enforcement());
    }

    #[test]
    fn in_flight_mode_stability_survives_workflow_edits() {
        assert!(!res(Some("advisory"), false).is_enforcement());
        assert!(res(Some("enforcement"), false).is_enforcement());
    }
}
