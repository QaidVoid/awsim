#![deny(warnings)]
//! Amazon Neptune data plane emulator.
//!
//! Runs openCypher queries of the HTTPS endpoint on an in-memory graph for
//! each cluster. The clusters themselves are created through the RDS API.
//! Gremlin, SPARQL, the bulk loader and streams are refused.

pub mod cypher;
pub mod errors;
pub mod graph;
mod operations;
pub mod state;

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use awsim_core::{
    AccountRegionStore, AwsError, ContextValue, IamCheck, Protocol, RequestContext,
    RouteDefinition, ServiceHandler,
};
use awsim_rds::{NeptuneCluster, RdsService};
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tracing::debug;

use errors::QueryError;
use operations::{query, status};
use state::{NeptuneState, SavedGraph};

const EXECUTE_QUERY: &str = "ExecuteOpenCypherQuery";
const GET_STATUS: &str = "GetEngineStatus";
const METHOD_NOT_ALLOWED: &str = "MethodNotAllowed";
const NOT_IMPLEMENTED: &str = "NotImplemented";

/// Every route, on its own path and below the host of an endpoint, which
/// [`ServiceHandler::path_for_host`] puts in front of the path.
macro_rules! routes {
    ($(($method:literal, $path:literal, $operation:expr)),* $(,)?) => {
        &[$(
            ($method, $path, $operation),
            ($method, concat!("/{EndpointHost}", $path), $operation),
        )*]
    };
}

const ROUTES: &[(&str, &str, &str)] = routes![
    ("POST", "/openCypher", EXECUTE_QUERY),
    ("GET", "/openCypher", EXECUTE_QUERY),
    ("PUT", "/openCypher", METHOD_NOT_ALLOWED),
    ("DELETE", "/openCypher", METHOD_NOT_ALLOWED),
    ("POST", "/opencypher", EXECUTE_QUERY),
    ("GET", "/opencypher", EXECUTE_QUERY),
    ("PUT", "/opencypher", METHOD_NOT_ALLOWED),
    ("DELETE", "/opencypher", METHOD_NOT_ALLOWED),
    ("POST", "/opencypher/{Feature+}", NOT_IMPLEMENTED),
    ("GET", "/opencypher/{Feature+}", NOT_IMPLEMENTED),
    ("DELETE", "/opencypher/{Feature+}", NOT_IMPLEMENTED),
    ("POST", "/gremlin", NOT_IMPLEMENTED),
    ("GET", "/gremlin", NOT_IMPLEMENTED),
    ("POST", "/gremlin/{Feature+}", NOT_IMPLEMENTED),
    ("GET", "/gremlin/{Feature+}", NOT_IMPLEMENTED),
    ("DELETE", "/gremlin/{Feature+}", NOT_IMPLEMENTED),
    ("POST", "/sparql", NOT_IMPLEMENTED),
    ("GET", "/sparql", NOT_IMPLEMENTED),
    ("POST", "/sparql/{Feature+}", NOT_IMPLEMENTED),
    ("GET", "/sparql/{Feature+}", NOT_IMPLEMENTED),
    ("DELETE", "/sparql/{Feature+}", NOT_IMPLEMENTED),
    ("POST", "/loader", NOT_IMPLEMENTED),
    ("GET", "/loader", NOT_IMPLEMENTED),
    ("GET", "/loader/{Feature+}", NOT_IMPLEMENTED),
    ("DELETE", "/loader/{Feature+}", NOT_IMPLEMENTED),
    ("POST", "/system", NOT_IMPLEMENTED),
    ("POST", "/propertygraph/{Feature+}", NOT_IMPLEMENTED),
    ("GET", "/propertygraph/{Feature+}", NOT_IMPLEMENTED),
    ("DELETE", "/propertygraph/{Feature+}", NOT_IMPLEMENTED),
    ("GET", "/rdf/{Feature+}", NOT_IMPLEMENTED),
    ("POST", "/ml/{Feature+}", NOT_IMPLEMENTED),
    ("GET", "/ml/{Feature+}", NOT_IMPLEMENTED),
    ("DELETE", "/ml/{Feature+}", NOT_IMPLEMENTED),
    ("POST", "/storage/{Feature+}", NOT_IMPLEMENTED),
    ("GET", "/storage/{Feature+}", NOT_IMPLEMENTED),
    // Below a host this also fits `/gremlin/status`, so it comes last.
    ("GET", "/status", GET_STATUS),
];

/// The Neptune data plane service handler.
pub struct NeptuneService {
    store: AccountRegionStore<NeptuneState>,
    rds: RdsService,
    started_at: DateTime<Utc>,
}

/// The cluster that a request goes to.
struct Endpoint {
    cluster: NeptuneCluster,
    /// The endpoint is one of a read replica.
    read_only: bool,
}

impl NeptuneService {
    /// Create a service that serves the Neptune clusters of `rds`.
    pub fn new(rds: RdsService) -> Self {
        Self {
            store: AccountRegionStore::new(),
            rds,
            started_at: Utc::now(),
        }
    }

    /// The cluster that the host of the request names. Another host reaches
    /// the only cluster of the account and region.
    fn endpoint(&self, input: &Value, ctx: &RequestContext) -> Result<Endpoint, AwsError> {
        let mut clusters = self.rds.neptune_clusters(&ctx.account_id, &ctx.region);
        clusters.sort_by(|a, b| a.identifier.cmp(&b.identifier));
        let host = input.get("EndpointHost").and_then(Value::as_str);
        let named = host.and_then(|host| {
            clusters.iter().find_map(|cluster| {
                let read_only = is_read_only(cluster, host)?;
                Some(Endpoint {
                    cluster: cluster.clone(),
                    read_only,
                })
            })
        });
        if let Some(endpoint) = named {
            return Ok(endpoint);
        }
        match clusters.as_slice() {
            [cluster] => Ok(Endpoint {
                cluster: cluster.clone(),
                read_only: false,
            }),
            [] => Err(AwsError::not_found(
                "ResourceNotFoundException",
                format!(
                    "Account {} has no Neptune cluster in {}. Create one with CreateDBCluster \
                     and the engine `neptune`.",
                    ctx.account_id, ctx.region
                ),
            )),
            several => {
                let endpoints: Vec<&str> = several
                    .iter()
                    .map(|cluster| cluster.endpoint.as_str())
                    .collect();
                Err(AwsError::bad_request(
                    "BadRequestException",
                    format!(
                        "{} has more than one Neptune cluster. Send the request to one of the \
                         endpoints: {}",
                        ctx.region,
                        endpoints.join(", ")
                    ),
                ))
            }
        }
    }
}

/// Whether the host is an endpoint of a read replica of the cluster. `None`
/// when it is no endpoint of the cluster. Outside the domain of Neptune, a
/// host that starts with the identifier is the cluster endpoint.
fn is_read_only(cluster: &NeptuneCluster, host: &str) -> Option<bool> {
    let is_custom = !host.ends_with(".neptune.amazonaws.com");
    let first_label = host.split('.').next().unwrap_or(host);
    if host.eq_ignore_ascii_case(&cluster.endpoint)
        || is_custom && first_label.eq_ignore_ascii_case(&cluster.identifier)
    {
        return Some(false);
    }
    if host.eq_ignore_ascii_case(&cluster.reader_endpoint) {
        // Without a replica the reader endpoint leads to the writer.
        return Some(cluster.instance_endpoints.len() > 1);
    }
    let instance = cluster
        .instance_endpoints
        .iter()
        .position(|endpoint| endpoint.eq_ignore_ascii_case(host))?;
    Some(instance > 0)
}

#[async_trait]
impl ServiceHandler for NeptuneService {
    fn service_name(&self) -> &str {
        "neptune-db"
    }

    fn protocol(&self) -> Protocol {
        Protocol::RestJson1
    }

    fn routes(&self) -> Vec<RouteDefinition> {
        ROUTES
            .iter()
            .map(|&(method, path_pattern, operation)| RouteDefinition {
                method,
                path_pattern,
                operation,
                required_query_param: None,
            })
            .collect()
    }

    fn path_for_host(&self, host: &str, path: &str, _: &str, _: &str) -> Option<String> {
        let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
        host.contains('.').then(|| format!("/{host}{path}"))
    }

    fn json_body(&self, headers: &HeaderMap, body: &Bytes) -> Option<Bytes> {
        query::json_body(headers.get("content-type")?.to_str().ok()?, body)
    }

    fn shape_error(&self, mut error: AwsError, request_id: &str) -> AwsError {
        if error.code == "AccessDenied" {
            error.code = "AccessDeniedException".to_string();
        }
        let details = [
            ("requestId", request_id.to_string()),
            ("code", error.code.clone()),
            ("detailedMessage", error.message.clone()),
        ];
        for (name, value) in details {
            error = error.with_extra(name, json!(value));
        }
        error
    }

    async fn handle(
        &self,
        operation: &str,
        input: Value,
        ctx: &RequestContext,
    ) -> Result<Value, AwsError> {
        debug!(operation, "Neptune request");
        match operation {
            EXECUTE_QUERY => {
                let endpoint = self.endpoint(&input, ctx)?;
                let graph = self
                    .store
                    .get(&ctx.account_id, &ctx.region)
                    .graph(&endpoint.cluster.resource_id);
                query::execute_open_cypher_query(graph, endpoint.read_only, &input).await
            }
            GET_STATUS => {
                let endpoint = self.endpoint(&input, ctx)?;
                Ok(status::get_engine_status(
                    &endpoint.cluster,
                    endpoint.read_only,
                    self.started_at,
                ))
            }
            METHOD_NOT_ALLOWED => {
                let mut error = AwsError::bad_request(
                    "MethodNotAllowedException",
                    format!("The method {} is not supported here.", ctx.method),
                );
                error.status = StatusCode::METHOD_NOT_ALLOWED;
                Err(error)
            }
            _ => Err(QueryError::unsupported(
                "AWSim serves only openCypher queries and /status for Neptune. Gremlin, SPARQL, \
                 the bulk loader, streams, statistics and query status are not implemented.",
            )
            .into()),
        }
    }

    fn snapshot(&self) -> Option<Vec<u8>> {
        let mut saved = Vec::new();
        for ((account_id, region), state) in self.store.iter_all() {
            for (cluster, graph) in state.graphs() {
                saved.push(SavedGraph {
                    account_id: account_id.clone(),
                    region: region.clone(),
                    cluster,
                    contents: graph.contents(),
                });
            }
        }
        serde_json::to_vec(&saved).ok()
    }

    fn restore(&self, data: &[u8]) -> Result<(), String> {
        let saved: Vec<SavedGraph> =
            serde_json::from_slice(data).map_err(|error| error.to_string())?;
        self.store.clear();
        for graph in saved {
            self.store
                .get(&graph.account_id, &graph.region)
                .restore(graph.cluster, graph.contents);
        }
        Ok(())
    }

    fn iam_checks_with_context(
        &self,
        operation: &str,
        input: &Value,
        ctx: &RequestContext,
    ) -> Vec<IamCheck> {
        let Ok(endpoint) = self.endpoint(input, ctx) else {
            return Vec::new();
        };
        let resource = format!(
            "arn:{}:neptune-db:{}:{}:{}/*",
            ctx.partition, ctx.region, ctx.account_id, endpoint.cluster.resource_id
        );
        if operation == GET_STATUS {
            return vec![IamCheck::new(
                "neptune-db:GetEngineStatus".to_string(),
                resource,
            )];
        }
        if operation != EXECUTE_QUERY {
            return Vec::new();
        }
        let effects = query::read_query(input)
            .map(|query| query.effects)
            .unwrap_or_default();
        [
            ("neptune-db:ReadDataViaQuery", true),
            ("neptune-db:WriteDataViaQuery", effects.writes),
            ("neptune-db:DeleteDataViaQuery", effects.deletes),
        ]
        .into_iter()
        .filter(|(_, needed)| *needed)
        .map(|(action, _)| IamCheck {
            context: HashMap::from([(
                "neptune-db:QueryLanguage".to_string(),
                ContextValue::String("OpenCypher".to_string()),
            )]),
            ..IamCheck::new(action.to_string(), resource.clone())
        })
        .collect()
    }

    /// Drops the graphs of deleted clusters.
    async fn tick(&self) {
        for ((account_id, region), state) in self.store.iter_all() {
            if state.graphs().is_empty() {
                continue;
            }
            let clusters: HashSet<String> = self
                .rds
                .neptune_clusters(&account_id, &region)
                .into_iter()
                .map(|cluster| cluster.resource_id)
                .collect();
            state.sweep(&clusters);
        }
    }
}
