use std::sync::Arc;
use std::time::Duration;

use awsim_core::AwsError;
use axum::body::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use tracing::error;

use crate::cypher::ast::Query;
use crate::cypher::parse::parse;
use crate::errors::{QueryError, QueryResult};
use crate::state::ClusterGraph;

/// Neptune's default for the `neptune_query_timeout` parameter.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(120);

/// The JSON document for a body in one of the other two forms: form fields, or
/// the bare text of a query.
pub fn json_body(content_type: &str, body: &[u8]) -> Option<Bytes> {
    let fields = if content_type.starts_with("application/x-www-form-urlencoded") {
        serde_urlencoded::from_bytes::<Vec<(String, String)>>(body).ok()?
    } else if content_type.starts_with("application/opencypher") {
        vec![("query".to_string(), String::from_utf8(body.to_vec()).ok()?)]
    } else {
        return None;
    };
    let document: Map<String, Value> = fields
        .into_iter()
        .map(|(name, value)| (name, Value::String(value)))
        .collect();
    serde_json::to_vec(&document).ok().map(Bytes::from)
}

/// Reads and checks the query of a request.
pub fn read_query(input: &Value) -> QueryResult<Query> {
    if input.get("explain").is_some() {
        return Err(QueryError::unsupported(
            "openCypher explain is not implemented by AWSim.",
        ));
    }
    let text = input
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| QueryError::missing_parameter("The parameter `query` is required."))?;
    parse(text)
}

/// `ExecuteOpenCypherQuery`
pub async fn execute_open_cypher_query(
    graph: Arc<ClusterGraph>,
    read_only: bool,
    input: &Value,
) -> Result<Value, AwsError> {
    let query = read_query(input)?;
    if read_only && query.effects.any() {
        return Err(QueryError::read_only().into());
    }
    let parameters = read_parameters(input)?;
    let results =
        tokio::task::spawn_blocking(move || graph.run(&query, &parameters, QUERY_TIMEOUT))
            .await
            .map_err(|failure| {
                error!(%failure, "An openCypher query ended without a result");
                QueryError::internal()
            })??;
    Ok(json!({
        "__raw_body": STANDARD.encode(results),
        "__content_type": "application/json; charset=UTF-8",
    }))
}

/// The query parameters. The SDKs and forms send them as JSON in a string.
fn read_parameters(input: &Value) -> QueryResult<Map<String, Value>> {
    let parsed = match input.get("parameters") {
        None | Some(Value::Null) => return Ok(Map::new()),
        Some(Value::String(text)) if text.trim().is_empty() => return Ok(Map::new()),
        Some(Value::String(text)) => serde_json::from_str(text).ok(),
        Some(other) => Some(other.clone()),
    };
    match parsed {
        Some(Value::Object(parameters)) => Ok(parameters),
        _ => Err(QueryError::invalid_parameter(
            "The parameter `parameters` must be a JSON object.",
        )),
    }
}
