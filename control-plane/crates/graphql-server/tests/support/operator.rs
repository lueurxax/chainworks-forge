// boundary-no-op: requests keep the original operator principal, query, and schema entry point.
use async_graphql::{Request, Response};
use graphql_server::schema::AppSchema;

pub(crate) async fn operator_request(schema: &AppSchema, query: impl Into<String>) -> Response {
    let principal = auth::Principal::new("operator", auth::PrincipalClass::Operator);
    schema.execute(Request::new(query).data(principal)).await
}
