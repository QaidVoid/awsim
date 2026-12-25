//! IAM on the openCypher endpoint: a query needs an action for each thing it
//! does.

use std::sync::Arc;

use awsim_enforcement_tests::{
    bootstrap_user, iam_client, make_sdk_config, start_server_unenforced,
};

struct Client {
    http: reqwest::Client,
    port: u16,
}

impl Client {
    /// Sends a form that names its caller as a signed request does.
    async fn send(&self, service: &str, path: &str, key: &str, form: &str) -> (u16, String) {
        let response = self
            .http
            .post(format!("http://127.0.0.1:{}{path}", self.port))
            .header("content-type", "application/x-www-form-urlencoded")
            .header(
                "authorization",
                format!(
                    "AWS4-HMAC-SHA256 Credential={key}/20260101/us-east-1/{service}/aws4_request, \
                     SignedHeaders=host, Signature=0"
                ),
            )
            .body(form.to_string())
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    async fn query(&self, key: &str, query: &str) -> (u16, String) {
        self.send("neptune-db", "/openCypher", key, &format!("query={query}"))
            .await
    }
}

fn policy(actions: &str, resource: &str, language: &str) -> String {
    format!(
        r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Action":{actions},
        "Resource":"arn:aws:neptune-db:us-east-1:000000000000:{resource}/*",
        "Condition":{{"StringEquals":{{"neptune-db:QueryLanguage":"{language}"}}}}}}]}}"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_needs_an_action_for_each_effect() {
    let iam = Arc::new(awsim_iam::IamService::new());
    let (server, port) = start_server_unenforced(iam).await;
    let client = Client {
        http: reqwest::Client::new(),
        port,
    };
    let create = "Action=CreateDBCluster&DBClusterIdentifier=graph&Engine=neptune";
    let (status, answer) = client.send("rds", "/", "admin", create).await;
    assert_eq!(status, 200, "{answer}");
    let tag = "DbClusterResourceId>";
    let resource = answer.split(tag).nth(1).unwrap().split('<').next().unwrap();

    let all = r#"["neptune-db:ReadDataViaQuery","neptune-db:WriteDataViaQuery","neptune-db:DeleteDataViaQuery"]"#;
    let read = r#""neptune-db:ReadDataViaQuery""#;
    let add = r#"["neptune-db:ReadDataViaQuery","neptune-db:WriteDataViaQuery"]"#;
    let admin = iam_client(&make_sdk_config(port, "admin", "admin"));
    let mut keys = Vec::new();
    for (user, document) in [
        ("reader", policy(read, resource, "OpenCypher")),
        ("adder", policy(add, resource, "OpenCypher")),
        ("owner", policy(all, resource, "OpenCypher")),
        ("stranger", policy(all, "cluster-OTHER", "OpenCypher")),
        ("gremlin", policy(all, resource, "Gremlin")),
    ] {
        let (key, _) = bootstrap_user(&admin, user, &[(user.to_string(), document)]).await;
        keys.push((user, key));
    }
    server.set_enforcement(true);

    let queries = [
        ("MATCH (n) RETURN n", &["reader", "adder", "owner"][..]),
        ("CREATE (:Record {name: 1})", &["adder", "owner"]),
        ("MATCH (n) SET n.name = 2", &["owner"]),
        ("MATCH (n) DETACH DELETE n", &["owner"]),
    ];
    for (query, allowed) in queries {
        for (user, key) in &keys {
            let (status, answer) = client.query(key, query).await;
            if allowed.contains(user) {
                assert_eq!(status, 200, "{user}: {query}: {answer}");
            } else {
                assert_eq!(status, 403, "{user}: {query}: {answer}");
                assert!(
                    answer.contains(r#""code":"AccessDeniedException""#),
                    "{answer}"
                );
            }
        }
    }
    server.shutdown().await;
}
