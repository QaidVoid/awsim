use awsim_rds::NeptuneCluster;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::query::QUERY_TIMEOUT;

/// `GetEngineStatus`
pub fn get_engine_status(
    cluster: &NeptuneCluster,
    read_only: bool,
    started_at: DateTime<Utc>,
) -> Value {
    json!({
        "status": "healthy",
        "startTime": started_at.format("%a %b %d %H:%M:%S UTC %Y").to_string(),
        "dbEngineVersion": cluster.engine_version,
        "role": if read_only { "reader" } else { "writer" },
        "dfeQueryEngine": "viaQueryHint",
        "gremlin": { "version": "tinkerpop-3.7.1" },
        "sparql": { "version": "sparql-1.1" },
        "opencypher": { "version": "Neptune-9.0.20190305-1.0" },
        "labMode": {
            "ObjectIndex": "disabled",
            "ReadWriteConflictDetection": "enabled",
        },
        "features": {
            "SlowQueryLogs": "disabled",
            "ResultCache": { "status": "disabled" },
            "IAMAuthentication": "disabled",
            "Streams": "disabled",
            "AuditLog": "disabled",
        },
        "settings": {
            "clusterQueryTimeoutInMs": QUERY_TIMEOUT.as_millis().to_string(),
            "SlowQueryLogsThreshold": "5000",
        },
    })
}
