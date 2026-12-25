//! With enforcement on, a request signed with a key that names no principal
//! is refused before any policy is read, on every service, with the error
//! that service answers on AWS.

use std::sync::Arc;

use aws_config::SdkConfig;
use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use awsim_enforcement_tests::{
    bootstrap_user, iam_client, make_sdk_config, s3_client, start_server_enforced,
    start_server_unenforced,
};

const UNKNOWN_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

/// The HTTP status and error code a refused call carries.
fn refusal<T, E>(
    result: Result<T, SdkError<E, aws_smithy_runtime_api::http::Response>>,
) -> (u16, String)
where
    E: ProvideErrorMetadata,
{
    let err = result.err().expect("the call must be refused");
    assert!(
        !err.message().unwrap_or_default().contains(UNKNOWN_KEY),
        "the message must not repeat the key"
    );
    (
        err.raw_response().expect("a response").status().as_u16(),
        err.code().unwrap_or_default().to_string(),
    )
}

async fn caller_identity(cfg: &SdkConfig) -> Result<String, (u16, String)> {
    let result = aws_sdk_sts::Client::new(cfg)
        .get_caller_identity()
        .send()
        .await;
    match result {
        Ok(identity) => Ok(identity.arn.unwrap_or_default()),
        err => Err(refusal(err)),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_key_is_refused_as_each_service_refuses_it() {
    let iam = Arc::new(awsim_iam::IamService::new());
    let (srv, port) = start_server_enforced(iam).await;
    let cfg = make_sdk_config(port, UNKNOWN_KEY, "x");
    let expect = |status: u16, code: &str| (status, code.to_string());

    // GetCallerIdentity needs no permission, so no policy check covers it.
    assert_eq!(
        caller_identity(&cfg).await.unwrap_err(),
        expect(403, "InvalidClientTokenId")
    );
    assert_eq!(
        refusal(iam_client(&cfg).list_users().send().await),
        expect(403, "InvalidClientTokenId")
    );
    assert_eq!(
        refusal(s3_client(&cfg).list_buckets().send().await),
        expect(403, "InvalidAccessKeyId")
    );
    assert_eq!(
        refusal(
            aws_sdk_dynamodb::Client::new(&cfg)
                .list_tables()
                .send()
                .await
        ),
        expect(400, "UnrecognizedClientException")
    );
    assert_eq!(
        refusal(aws_sdk_sqs::Client::new(&cfg).list_queues().send().await),
        expect(403, "UnrecognizedClientException")
    );
    assert_eq!(
        refusal(
            aws_sdk_lambda::Client::new(&cfg)
                .list_functions()
                .send()
                .await
        ),
        expect(403, "UnrecognizedClientException")
    );

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_stops_working_when_deactivated_or_deleted() {
    let iam = Arc::new(awsim_iam::IamService::new());
    let (srv, port) = start_server_enforced(iam).await;
    let admin = iam_client(&make_sdk_config(port, "admin", "admin"));
    let (ak, sk) = bootstrap_user(&admin, "alice", &[]).await;
    let alice = make_sdk_config(port, &ak, &sk);
    let refused = (403, "InvalidClientTokenId".to_string());
    let set_status = |status: StatusType| {
        admin
            .update_access_key()
            .user_name("alice")
            .access_key_id(&ak)
            .status(status)
            .send()
    };

    caller_identity(&alice).await.expect("an active key");
    set_status(StatusType::Inactive).await.unwrap();
    assert_eq!(caller_identity(&alice).await.unwrap_err(), refused);
    set_status(StatusType::Active).await.unwrap();
    caller_identity(&alice).await.expect("a reactivated key");

    admin
        .delete_access_key()
        .user_name("alice")
        .access_key_id(&ak)
        .send()
        .await
        .unwrap();
    assert_eq!(caller_identity(&alice).await.unwrap_err(), refused);

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_key_works_while_enforcement_is_off() {
    let iam = Arc::new(awsim_iam::IamService::new());
    let (srv, port) = start_server_unenforced(iam).await;
    for key in ["test", UNKNOWN_KEY] {
        let cfg = make_sdk_config(port, key, "test");
        caller_identity(&cfg).await.expect("GetCallerIdentity");
        s3_client(&cfg).list_buckets().send().await.unwrap();
        iam_client(&cfg).list_users().send().await.unwrap();
    }
    srv.shutdown().await;
}
