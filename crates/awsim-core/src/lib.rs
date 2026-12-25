pub mod arn;
pub mod auth;
pub mod authz;
pub mod bearer_token;
pub mod body;
pub mod body_store;
pub mod error;
pub mod events;
pub mod gateway;
pub mod idempotency;
pub mod instances;
pub mod lifecycle;
pub mod pagination;
pub mod persistence;
pub mod protocol;
pub mod request_detail;
pub mod request_event;
pub mod router;
pub mod sigv4_verify;
pub mod state;
pub mod tags;
pub mod tick;
pub mod totp;

pub use authz::{
    AuthzEngine, CloudMapRegistrar, GrantLookup, IamCheck, KmsKeyLookup, LambdaInvoker,
    NoopPrincipalLookup, ParameterLookup, PrincipalLookup, ResolvedPrincipal, ResourcePolicyLookup,
    S3ObjectReader, S3ObjectWriter, ScpLookup, SecretLookup,
};
pub use awsim_iam_policy::ContextValue;
// `HandlerByteStream` and `HandlerResult` are defined further down in
// this file; re-exported here for crate consumers.
pub use arn::Arn;
pub use body::Body;
pub use body_store::{BlobInventory, BodyStore, join_safe};
pub use error::AwsError;
pub use events::{EventBus, InternalEvent};
pub use gateway::{AppState, BodyStoreHandle};
pub use instances::{
    CommandExit, InstanceAgents, InstanceCredentials, InstanceProfileCredentials, ManagedInstance,
};
pub use pagination::{
    Page, cap_max_results, clamp_max_results_strict, decode_token, encode_token, paginate,
};
pub use persistence::PersistenceManager;
pub use protocol::{Protocol, RouteDefinition};
pub use request_detail::{
    CapturedBody, CapturedHeader, DEFAULT_BODY_CAP, DEFAULT_RING_CAPACITY, RequestDetail,
    RequestDetailStore, capture_body, capture_headers,
};
pub use request_event::{RequestEvent, RequestEventBus};
pub use router::{DEFAULT_PARTITION, RequestContext};
pub use state::{AccountRegionStore, Snapshottable, restore_store, snapshot_store};
pub use tick::{TestDriver, WorkerPool};

use axum::http::HeaderMap;
use bytes::Bytes;
use futures::stream::BoxStream;
use serde_json::Value;

/// Boxed byte stream a handler may return when it wants to drive an
/// HTTP response chunk-by-chunk (e.g. Bedrock's event-stream APIs)
/// instead of buffering the whole response into a single `Value`.
pub type HandlerByteStream = BoxStream<'static, Result<Bytes, AwsError>>;

/// What `ServiceHandler::handle_streaming` returns. Most operations
/// produce a single JSON `Value` (the existing path). A small set,
/// notably Bedrock's `ConverseStream` and
/// `InvokeModelWithResponseStream`, produce a continuous stream of
/// already-encoded body bytes plus a content-type the gateway puts
/// straight on the wire.
pub enum HandlerResult {
    /// Conventional single-shot response. The gateway runs it
    /// through the normal protocol serializer.
    Json(Value),
    /// Streamed binary body. The gateway sends it via axum's
    /// chunked-transfer body so the client sees bytes as they're
    /// produced. No buffering on our side.
    Streaming {
        body: HandlerByteStream,
        content_type: &'static str,
    },
}

impl From<Value> for HandlerResult {
    fn from(v: Value) -> Self {
        HandlerResult::Json(v)
    }
}

/// Error returned by the default [`ServiceHandler::restore`], marking a
/// service that has no restore implementation.
///
/// Callers should treat this as "this service was not restored" rather
/// than as a failure to restore, and report it distinctly from both a
/// success and a genuine error.
pub const RESTORE_UNSUPPORTED: &str = "service does not support restore";

/// Trait that every AWS service crate must implement.
///
/// Each service (S3, SQS, DynamoDB, etc.) implements this trait in its own crate.
/// The main `awsim` binary registers all service handlers with the gateway router.
#[async_trait::async_trait]
pub trait ServiceHandler: Send + Sync {
    /// The AWS service name (e.g., "s3", "sqs", "dynamodb").
    fn service_name(&self) -> &str;

    /// The signing name used in SigV4 Authorization headers.
    /// Usually the same as service_name, but not always.
    fn signing_name(&self) -> &str {
        self.service_name()
    }

    /// The primary protocol this service uses.
    fn protocol(&self) -> Protocol;

    /// Route definitions for REST-protocol services.
    /// Not needed for RPC-style protocols (awsJson, awsQuery).
    fn routes(&self) -> Vec<RouteDefinition> {
        Vec::new()
    }

    /// The path to route a request on when its host names a resource
    /// rather than the service, as an S3 Access Point host
    /// (`{name}-{account}.s3-accesspoint.{region}.amazonaws.com`) does.
    ///
    /// Called before the routes are matched, with the `Host` header and the
    /// region and partition the request is served in. `None`, the default,
    /// routes on the request's own path.
    fn path_for_host(
        &self,
        _host: &str,
        _path: &str,
        _region: &str,
        _partition: &str,
    ) -> Option<String> {
        None
    }

    /// The JSON document for a request body that the service also accepts in
    /// another form, as Neptune accepts a query in a form body.
    ///
    /// The document then takes the place of the body, and the request is read
    /// with the service's own protocol. `None`, the default, reads the body
    /// as it is.
    fn json_body(&self, _headers: &HeaderMap, _body: &Bytes) -> Option<Bytes> {
        None
    }

    /// Gives an error the form that the service's clients read.
    ///
    /// Called for every failure of a request to this service, also for those
    /// that the gateway raises itself, such as a denied IAM check. The
    /// default keeps the error.
    fn shape_error(&self, error: AwsError, _request_id: &str) -> AwsError {
        error
    }

    /// Handle an AWS API operation.
    async fn handle(
        &self,
        operation: &str,
        input: Value,
        ctx: &RequestContext,
    ) -> Result<Value, AwsError>;

    /// Streaming-aware variant. The default delegates to `handle` and
    /// wraps the JSON result so existing services don't need to do
    /// anything; services that genuinely stream (Bedrock data plane)
    /// override this and return `HandlerResult::Streaming`.
    async fn handle_streaming(
        &self,
        operation: &str,
        input: Value,
        ctx: &RequestContext,
    ) -> Result<HandlerResult, AwsError> {
        self.handle(operation, input, ctx)
            .await
            .map(HandlerResult::from)
    }

    /// Serialize the service's state to bytes for persistence.
    ///
    /// Return `None` if this service does not support snapshots.
    fn snapshot(&self) -> Option<Vec<u8>> {
        None
    }

    /// Restore the service's state from a previous snapshot.
    ///
    /// The default reports non-support rather than succeeding. A silent
    /// `Ok(())` here is indistinguishable from a real restore, so a
    /// service that implements nothing would be reported as restored and
    /// the caller would believe their state came back when it did not.
    fn restore(&self, _data: &[u8]) -> Result<(), String> {
        Err(RESTORE_UNSUPPORTED.to_string())
    }

    /// Called after every service has been restored from its
    /// snapshot, before the gateway begins serving traffic.
    ///
    /// Use this to re-arm timers, restart event-source-mapping
    /// pollers, and re-register tick-driven workers that don't
    /// persist as data (because they are derivable from the
    /// already-restored state). The default implementation is a
    /// no-op so services that don't have background work pay
    /// nothing.
    ///
    /// Two ordering guarantees the gateway makes:
    /// - Every service's [`Self::restore`] completes before any
    ///   service's `rehydrate` is invoked, so cross-service
    ///   wiring (Lambda event source mappings reading SQS state,
    ///   say) sees the fully restored peer.
    /// - No request is dispatched until every service's
    ///   `rehydrate` returns.
    fn rehydrate(&self) -> Result<(), String> {
        Ok(())
    }

    /// Whether AWS serves `operation` without credentials. Such a request
    /// is not refused for the key it is signed with.
    fn is_public_operation(&self, _operation: &str) -> bool {
        false
    }

    fn iam_action(&self, _operation: &str) -> Option<String> {
        None
    }

    fn iam_resource(
        &self,
        _operation: &str,
        _input: &serde_json::Value,
        _ctx: &router::RequestContext,
    ) -> Option<String> {
        None
    }

    /// Every `(action, resource)` pair IAM must allow for this request.
    ///
    /// The default is the single pair from [`Self::iam_action`] and
    /// [`Self::iam_resource`], or none when either is undeclared (the
    /// request is not enforced). Override when the action depends on the
    /// input, or one request needs several actions (S3 CopyObject reads
    /// its source and writes its target).
    fn iam_checks(
        &self,
        operation: &str,
        input: &serde_json::Value,
        ctx: &router::RequestContext,
    ) -> Vec<(String, String)> {
        match (
            self.iam_action(operation),
            self.iam_resource(operation, input, ctx),
        ) {
            (Some(action), Some(resource)) => vec![(action, resource)],
            _ => Vec::new(),
        }
    }

    /// [`Self::iam_checks`] with the service-specific condition keys each
    /// check carries. The gateway authorizes through this method.
    ///
    /// The default adds no condition keys. Override when a service
    /// derives condition keys from the request body (DynamoDB fills
    /// `dynamodb:LeadingKeys` from the partition keys it touches).
    fn iam_checks_with_context(
        &self,
        operation: &str,
        input: &serde_json::Value,
        ctx: &router::RequestContext,
    ) -> Vec<IamCheck> {
        self.iam_checks(operation, input, ctx)
            .into_iter()
            .map(|(action, resource)| IamCheck::new(action, resource))
            .collect()
    }

    /// Periodic tick. The gateway spawns a single 1-second loop that
    /// calls `tick` on every registered service after the server is up.
    /// Use this hook for time-driven behavior that doesn't fit into the
    /// request path: SQS visibility-timeout reclamation, DynamoDB TTL
    /// expiry, Lambda event-source-mapping polling, S3 lifecycle
    /// transitions, EventBridge schedule firing, SecretsManager
    /// rotation, etc.
    ///
    /// **Contract:**
    /// - `tick` must be idempotent. It may be called repeatedly, and
    ///   missing a tick must not lose state. Use absolute deadlines
    ///   (`Instant`/`SystemTime`) rather than per-call deltas.
    /// - `tick` must return quickly (target <10 ms). Slow work
    ///   (HTTP fan-out, subprocess invocation, large iterations)
    ///   should be enqueued onto an internal worker the service spawns
    ///   from elsewhere. `tick` enqueues, doesn't block.
    /// - The default implementation is a no-op so existing services
    ///   don't need to opt in.
    async fn tick(&self) {}
}
