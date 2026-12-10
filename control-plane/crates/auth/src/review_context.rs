//! P113 boundary identity: recipients never come from exact-read parameters.
use crate::{CapabilityToolId, Principal, PrincipalClass};
use domain::ids::RunId;

/// All caller classes honor explicit run restrictions. Restricted agent and
/// read-only callers additionally require a configured run scope.
pub fn require_run(principal: &Principal, run_id: RunId) -> Result<(), &'static str> {
    let scoped = principal.run_scope.as_ref();
    if scoped.is_some_and(|scope| !scope.contains(&run_id.to_string()))
        || (matches!(
            principal.class,
            PrincipalClass::Agent | PrincipalClass::ReadOnlyOperator
        ) && scoped.is_none())
    {
        return Err("not_found");
    }
    Ok(())
}

pub fn require_policy_operator(principal: &Principal, run_id: RunId) -> Result<(), &'static str> {
    require_run(principal, run_id)?;
    if principal.class != PrincipalClass::Operator
        || !principal
            .tool_capabilities
            .contains(&CapabilityToolId::ReviewSourceAccessConfigure)
    {
        return Err("not_found");
    }
    Ok(())
}
