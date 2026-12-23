pub mod approval;
pub mod artifact;
pub mod continuation;
pub mod escalation;
pub mod idea;
pub mod p031;
pub mod p080;
pub mod p083;
pub mod run;
pub mod scheduler;
pub mod session;
pub mod stage;
pub mod steward;
pub mod storage;
pub mod temp_artifact_inventory;

pub(crate) fn parse_id<T: std::str::FromStr<Err = uuid::Error>>(
    id: &async_graphql::ID,
) -> async_graphql::Result<T> {
    id.as_str()
        .parse()
        .map_err(|e: uuid::Error| async_graphql::Error::new(e.to_string()))
}

pub(crate) fn is_operator_principal(ctx: &async_graphql::Context<'_>) -> bool {
    ctx.data_opt::<auth::Principal>()
        .is_some_and(|principal| principal.class == auth::PrincipalClass::Operator)
}
