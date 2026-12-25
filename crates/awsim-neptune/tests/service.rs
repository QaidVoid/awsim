//! The service behind the gateway: request forms, endpoints and errors.

use std::sync::Arc;

use awsim_core::gateway::dispatch_request;
use awsim_core::{AppState, RequestContext, ServiceHandler};
use awsim_neptune::NeptuneService;
use awsim_rds::RdsService;
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};

const REGION: &str = "us-east-1";
const ACCOUNT: &str = "000000000000";

struct Server {
    state: AppState,
    neptune: Arc<NeptuneService>,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Server {
    fn new() -> Self {
        let rds = RdsService::new();
        let neptune = Arc::new(NeptuneService::new(rds.clone()));
        let mut state = AppState::new(REGION.to_string(), ACCOUNT.to_string());
        state.register(Arc::new(rds), Vec::new());
        state.register(neptune.clone(), neptune.routes());
        Self { state, neptune }
    }

    async fn rds(&self, region: &str, operation: &str, input: Value) -> Value {
        let context = RequestContext::new("rds", region);
        self.state
            .services
            .get("rds")
            .unwrap()
            .handle(operation, input, &context)
            .await
            .unwrap()
    }

    /// Creates a cluster and returns its description.
    async fn cluster(&self, region: &str, identifier: &str) -> Value {
        let input = json!({ "DBClusterIdentifier": identifier, "Engine": "neptune" });
        self.rds(region, "CreateDBCluster", input).await["DBCluster"].clone()
    }

    async fn instance(&self, cluster: &str, identifier: &str) -> Value {
        let input = json!({
            "DBInstanceIdentifier": identifier,
            "DBClusterIdentifier": cluster,
            "DBInstanceClass": "db.r5.large",
            "Engine": "neptune",
        });
        self.rds(REGION, "CreateDBInstance", input).await["DBInstance"].clone()
    }

    async fn send(
        &self,
        method: Method,
        host: &str,
        path: &str,
        content_type: &str,
        body: &str,
    ) -> Answer {
        let mut headers = HeaderMap::new();
        headers.insert("host", host.parse().unwrap());
        if !content_type.is_empty() {
            headers.insert("content-type", content_type.parse().unwrap());
        }
        let (response, _) = dispatch_request(
            &self.state,
            method,
            path.parse().unwrap(),
            headers,
            body.to_string().into(),
        )
        .await;
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        Answer {
            status,
            headers,
            body: serde_json::from_slice(&body).unwrap(),
        }
    }

    async fn query(&self, host: &str, query: &str) -> Answer {
        self.send(
            Method::POST,
            host,
            "/openCypher",
            "application/json",
            &json!({ "query": query }).to_string(),
        )
        .await
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn host(cluster: &Value) -> String {
    format!("{}:8182", text(&cluster["Endpoint"]))
}

#[tokio::test]
async fn clusters_have_the_endpoints_of_neptune() {
    let server = Server::new();
    let cluster = server.cluster(REGION, "graph").await;
    let endpoint = text(&cluster["Endpoint"]);
    let label = endpoint
        .strip_prefix("graph.cluster-")
        .and_then(|rest| rest.strip_suffix(".us-east-1.neptune.amazonaws.com"))
        .unwrap_or_else(|| panic!("{endpoint}"));
    assert_eq!(
        text(&cluster["ReaderEndpoint"]),
        format!("graph.cluster-ro-{label}.us-east-1.neptune.amazonaws.com")
    );
    assert_eq!(cluster["Port"], 8182);
    assert!(text(&cluster["DbClusterResourceId"]).starts_with("cluster-"));

    let instance = server.instance("graph", "graph-1").await;
    assert_eq!(
        text(&instance["Endpoint"]["Address"]),
        format!("graph-1.{label}.us-east-1.neptune.amazonaws.com")
    );

    let other = Server::new().cluster(REGION, "graph").await;
    assert_eq!(other["Endpoint"], cluster["Endpoint"]);
}

#[tokio::test]
async fn every_request_form_reaches_the_engine() {
    let server = Server::new();
    let host = host(&server.cluster(REGION, "graph").await);
    let wanted = json!({ "results": [{ "text": "caf\u{e9}", "n": 2 }] });
    let form = "query=RETURN+%24name+AS+text%2C+1%2B1+AS+n\
                &parameters=%7B%22name%22%3A%22caf%C3%A9%22%7D";
    let text = "RETURN $name AS text, 1+1 AS n";
    let parameters = "{\"name\":\"caf\u{e9}\"}";
    let json = json!({ "query": text, "parameters": parameters }).to_string();
    let form_type = "application/x-www-form-urlencoded";
    let get = format!("/openCypher?{form}");
    let bare = "/openCypher?parameters=%7B%22name%22%3A%22caf%C3%A9%22%7D";

    for (method, path, content_type, body) in [
        (Method::POST, "/openCypher", form_type, form),
        (Method::POST, "/opencypher", form_type, form),
        (Method::POST, "/opencypher", "application/json", &json),
        (Method::POST, bare, "application/opencypher", text),
        (Method::GET, &get, "", ""),
    ] {
        let answer = server
            .send(method.clone(), &host, path, content_type, body)
            .await;
        assert_eq!(answer.status, 200, "{method} {path}: {}", answer.body);
        assert_eq!(answer.body, wanted, "{method} {path}");
        assert!(
            answer.headers["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
    }
}

#[tokio::test]
async fn a_query_may_look_like_another_protocol() {
    let server = Server::new();
    let host = host(&server.cluster(REGION, "graph").await);
    let form = "query=RETURN+%27%26Action%3DGetUser%27+AS+text&Action=GetUser";
    let answer = server
        .send(
            Method::POST,
            &host,
            "/openCypher",
            "application/x-www-form-urlencoded",
            form,
        )
        .await;
    assert_eq!(
        answer.body,
        json!({ "results": [{ "text": "&Action=GetUser" }] })
    );
}

#[tokio::test]
async fn results_keep_their_column_order_and_entity_form() {
    let server = Server::new();
    let host = host(&server.cluster(REGION, "graph").await);
    let created = server
        .query(
            &host,
            "CREATE (a:Record:Draft {`~id`: 'a', size: 1, ok: true})\
             -[:LINKS {`~id`: 'l', weight: 0.5}]->(b {`~id`: 'b'})",
        )
        .await;
    assert_eq!(created.body, json!({ "results": [] }));

    let answer = server
        .query(
            &host,
            "MATCH p = (z:Record)-[a]->(b) RETURN z, a, p, id(b) AS b, b.none AS none",
        )
        .await;
    let node = json!({
        "~id": "a",
        "~entityType": "node",
        "~labels": ["Record", "Draft"],
        "~properties": { "ok": true, "size": 1 },
    });
    let link = json!({
        "~id": "l",
        "~entityType": "relationship",
        "~start": "a",
        "~end": "b",
        "~type": "LINKS",
        "~properties": { "weight": 0.5 },
    });
    let end = json!({
        "~id": "b",
        "~entityType": "node",
        "~labels": ["vertex"],
        "~properties": {},
    });
    let row = &answer.body["results"][0];
    assert_eq!(
        *row,
        json!({ "z": node, "a": link, "p": [node, link, end], "b": "b", "none": null })
    );
    let columns: Vec<&String> = row.as_object().unwrap().keys().collect();
    assert_eq!(columns, ["z", "a", "p", "b", "none"]);
}

#[tokio::test]
async fn errors_have_the_body_of_neptune() {
    let server = Server::new();
    let host = host(&server.cluster(REGION, "graph").await);
    for (method, path, body, status, code) in [
        (
            Method::POST,
            "/openCypher",
            r#"{"query":"MATCH (n RETURN n"}"#,
            400,
            "MalformedQueryException",
        ),
        (
            Method::POST,
            "/openCypher",
            r#"{"query":"RETURN $a"}"#,
            400,
            "MalformedQueryException",
        ),
        (
            Method::POST,
            "/openCypher",
            "{}",
            400,
            "MissingParameterException",
        ),
        (
            Method::POST,
            "/openCypher",
            r#"{"query":"RETURN 1","parameters":"[1]"}"#,
            400,
            "InvalidParameterException",
        ),
        (
            Method::POST,
            "/openCypher",
            r#"{"query":"RETURN 9223372036854775807 + 1"}"#,
            400,
            "InvalidNumericDataException",
        ),
        (
            Method::PUT,
            "/openCypher",
            "{}",
            405,
            "MethodNotAllowedException",
        ),
        (
            Method::POST,
            "/gremlin",
            r#"{"gremlin":"g.V()"}"#,
            400,
            "UnsupportedOperationException",
        ),
        (
            Method::POST,
            "/sparql",
            "{}",
            400,
            "UnsupportedOperationException",
        ),
        (
            Method::POST,
            "/loader",
            "{}",
            400,
            "UnsupportedOperationException",
        ),
        (
            Method::GET,
            "/gremlin/status",
            "",
            400,
            "UnsupportedOperationException",
        ),
        (
            Method::GET,
            "/opencypher/status",
            "",
            400,
            "UnsupportedOperationException",
        ),
        (
            Method::GET,
            "/propertygraph/stream",
            "",
            400,
            "UnsupportedOperationException",
        ),
    ] {
        let answer = server
            .send(method.clone(), &host, path, "application/json", body)
            .await;
        assert_eq!(answer.status, status, "{method} {path} {body}");
        assert_eq!(answer.body["code"], code, "{method} {path} {body}");
        assert_eq!(answer.headers["x-amzn-errortype"], code);
        assert_eq!(answer.body["message"], answer.body["detailedMessage"]);
        assert_eq!(
            answer.headers["x-amzn-requestid"],
            text(&answer.body["requestId"])
        );
    }
}

#[tokio::test]
async fn the_host_chooses_the_cluster() {
    let server = Server::new();
    let missing = server.query("localhost:4566", "RETURN 1").await;
    assert_eq!(missing.status, 404);
    assert!(text(&missing.body["message"]).contains("CreateDBCluster"));

    let one = host(&server.cluster(REGION, "one").await);
    server.query(&one, "CREATE (:Record {name: 'one'})").await;
    let count = "MATCH (n) RETURN count(n) AS n";
    for only in [
        "localhost:4566",
        "127.0.0.1:4566",
        "[::1]:4566",
        "neptune.aws.qaidvoid.dev:4567",
        "gone.cluster-x.us-east-1.neptune.amazonaws.com",
    ] {
        let answer = server.query(only, count).await;
        assert_eq!(answer.body["results"][0]["n"], 1, "{only}");
    }

    let two = host(&server.cluster(REGION, "two").await);
    let far = host(&server.cluster("eu-west-1", "one").await);
    for (host, wanted) in [
        (one.as_str(), 1),
        (&two, 0),
        (&far, 0),
        ("one.localhost:4566", 1),
        ("one.aws.qaidvoid.dev:4567", 1),
        ("two.aws.qaidvoid.dev:4567", 0),
    ] {
        let answer = server.query(host, count).await;
        assert_eq!(answer.body["results"][0]["n"], wanted, "{host}");
    }
    for host in ["localhost:4566", "neptune.aws.qaidvoid.dev:4567"] {
        assert_eq!(server.query(host, count).await.status, 400, "{host}");
    }
    let unclear = server.query("localhost:4566", count).await;
    assert!(text(&unclear.body["message"]).contains(two.trim_end_matches(":8182")));
}

#[tokio::test]
async fn read_replicas_refuse_writes() {
    let server = Server::new();
    let cluster = server.cluster(REGION, "Graph").await;
    let reader = text(&cluster["ReaderEndpoint"]);
    server.instance("Graph", "graph-1").await;
    let write = "CREATE (:Record)";
    assert_eq!(server.query(reader, write).await.status, 200);

    let replica = server.instance("Graph", "graph-2").await;
    for host in [reader, text(&replica["Endpoint"]["Address"])] {
        let refused = server.query(host, write).await;
        assert_eq!(refused.status, 400);
        assert_eq!(refused.body["code"], "ReadOnlyViolationException");
        let read = server.query(host, "MATCH (n) RETURN count(n) AS n").await;
        assert_eq!(read.body["results"][0]["n"], 1);
        let status = server.send(Method::GET, host, "/status", "", "").await;
        assert_eq!(status.body["role"], "reader");
    }
    assert_eq!(server.query(&host(&cluster), write).await.status, 200);
}

#[tokio::test]
async fn status_describes_the_engine() {
    let server = Server::new();
    let host = host(&server.cluster(REGION, "graph").await);
    let answer = server.send(Method::GET, &host, "/status", "", "").await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body["status"], "healthy");
    assert_eq!(answer.body["role"], "writer");
    assert_eq!(
        answer.body["opencypher"]["version"],
        "Neptune-9.0.20190305-1.0"
    );
}

#[tokio::test]
async fn graphs_survive_a_restart_and_go_with_their_cluster() {
    let before = Server::new();
    let cluster = before.cluster("eu-west-1", "graph").await;
    before.cluster(REGION, "other").await;
    let host = host(&cluster);
    before
        .query(
            &host,
            "CREATE (:Record {`~id`: 'a', at: datetime('2024-01-02T03:04:05Z'), n: 1, f: 2.0, \
             big: 1e308 * 10, t: 'x', b: false})-[:LINKS]->(:Record {`~id`: 'b'})",
        )
        .await;
    let all = "MATCH (a)-[r]->(b) RETURN a, r, b";
    let wanted = before.query(&host, all).await;
    assert_eq!(wanted.body["results"].as_array().unwrap().len(), 1);

    let after = Server::new();
    for service in ["neptune-db", "rds"] {
        let saved = before
            .state
            .services
            .get(service)
            .unwrap()
            .snapshot()
            .unwrap();
        after
            .state
            .services
            .get(service)
            .unwrap()
            .restore(&saved)
            .unwrap();
        after.neptune.tick().await;
    }
    assert_eq!(after.query(&host, all).await.body, wanted.body);
    let next = after
        .query(
            &host,
            "MATCH (a {`~id`: 'a'}) MERGE (a)-[:LINKS]->(:Record {`~id`: 'c'})",
        )
        .await;
    assert_eq!(next.status, 200, "{}", next.body);
    after.neptune.tick().await;
    assert_eq!(
        after.query(&host, all).await.body["results"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let input = json!({ "DBClusterIdentifier": "graph" });
    after.rds("eu-west-1", "DeleteDBCluster", input).await;
    after.neptune.tick().await;
    after.neptune.tick().await;
    assert_eq!(after.neptune.snapshot().unwrap(), b"[]");
    after.cluster("eu-west-1", "graph").await;
    let empty = after.query(&host, all).await;
    assert_eq!(empty.body, json!({ "results": [] }));
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_merges_of_one_id_make_one_node() {
    let server = Arc::new(Server::new());
    let host = host(&server.cluster(REGION, "graph").await);
    let tasks: Vec<_> = (0..32)
        .map(|_| {
            let (server, host) = (server.clone(), host.clone());
            tokio::spawn(async move {
                let answer = server
                    .query(
                        &host,
                        "MERGE (n:Counter {`~id`: 'c'}) ON CREATE SET n.hits = 0 \
                         SET n.hits = n.hits + 1 MERGE (n)-[:SELF]->(n)",
                    )
                    .await;
                assert_eq!(answer.status, 200, "{}", answer.body);
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    let answer = server
        .query(
            &host,
            "MATCH (n:Counter)-[r]->() RETURN n.hits AS hits, count(r) AS links",
        )
        .await;
    assert_eq!(answer.body["results"], json!([{ "hits": 32, "links": 1 }]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_never_holds_half_of_a_write() {
    let server = Arc::new(Server::new());
    let host = host(&server.cluster(REGION, "graph").await);
    let writer = {
        let (server, host) = (server.clone(), host.clone());
        tokio::spawn(async move {
            for batch in 0..60 {
                let query = format!(
                    "UNWIND range(1, 50) AS i CREATE (:Left {{batch: {batch}}})-[:PAIR]->(:Right)"
                );
                assert_eq!(server.query(&host, &query).await.status, 200);
            }
        })
    };
    let rds = server.state.services["rds"].snapshot().unwrap();
    while !writer.is_finished() {
        let saved = server.neptune.snapshot().unwrap();
        let copy = Server::new();
        copy.state.services["rds"].restore(&rds).unwrap();
        copy.neptune.restore(&saved).unwrap();
        let answer = copy
            .query(
                &host,
                "MATCH (n) OPTIONAL MATCH (n)-[r:PAIR]->(m:Right) \
                 RETURN count(n) AS nodes, count(m) AS pairs",
            )
            .await;
        let row = &answer.body["results"][0];
        let nodes = row["nodes"].as_i64().unwrap();
        assert_eq!(nodes % 100, 0, "{row}");
        assert_eq!(row["pairs"].as_i64().unwrap() * 2, nodes, "{row}");
    }
    writer.await.unwrap();
}
