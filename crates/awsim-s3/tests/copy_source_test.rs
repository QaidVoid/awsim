//! `x-amz-copy-source` arrives URL-encoded, as `bucket/key` with an
//! optional leading slash and an optional `?versionId=`.

use awsim_core::{RequestContext, ServiceHandler};
use awsim_s3::S3Service;
use serde_json::{Value, json};

/// `(stored key, copy source)` pairs that name the same object.
const ENCODED_SOURCES: &[(&str, &str)] = &[
    ("plain/key.txt", "src/plain/key.txt"),
    ("plain/key.txt", "/src/plain/key.txt"),
    ("plain/key.txt", "src%2Fplain%2Fkey.txt"),
    ("plain/key.txt", "%2Fsrc%2Fplain%2Fkey.txt"),
    ("a b.txt", "src/a%20b.txt"),
    ("a b.txt", "src/a+b.txt"),
    ("c++.txt", "src/c%2B%2B.txt"),
    ("caf\u{e9}.txt", "/src/caf%C3%A9.txt"),
    ("x%41y", "src/x%2541y"),
    ("what?versionId=no", "src/what%3FversionId%3Dno"),
    ("/slash", "src//slash"),
];

fn ctx() -> RequestContext {
    RequestContext::new("s3", "us-east-1")
}

async fn call(svc: &S3Service, operation: &str, input: Value) -> Value {
    svc.handle(operation, input, &ctx())
        .await
        .unwrap_or_else(|e| panic!("{operation}: {} {}", e.code, e.message))
}

async fn service_with_buckets() -> S3Service {
    let svc = S3Service::new();
    for bucket in ["src", "dst"] {
        call(&svc, "CreateBucket", json!({ "Bucket": bucket })).await;
    }
    svc
}

async fn put(svc: &S3Service, key: &str, body: &str) -> Value {
    let input = json!({ "Bucket": "src", "Key": key, "Body": body });
    call(svc, "PutObject", input).await
}

async fn etag(svc: &S3Service, bucket: &str, key: &str) -> Value {
    call(svc, "HeadObject", json!({ "Bucket": bucket, "Key": key })).await["ETag"].clone()
}

async fn copy_part(svc: &S3Service, source: &str) -> Result<Value, awsim_core::AwsError> {
    let upload = call(
        svc,
        "CreateMultipartUpload",
        json!({ "Bucket": "dst", "Key": "merged" }),
    )
    .await;
    let input = json!({
        "Bucket": "dst",
        "Key": "merged",
        "uploadId": upload["UploadId"],
        "partNumber": "1",
        "CopySource": source,
    });
    svc.handle("UploadPartCopy", input, &ctx()).await
}

#[tokio::test]
async fn copy_object_decodes_the_source() {
    for (key, source) in ENCODED_SOURCES {
        let svc = service_with_buckets().await;
        put(&svc, key, key).await;
        let copy = json!({ "Bucket": "dst", "Key": "copy", "CopySource": source });
        svc.handle("CopyObject", copy, &ctx())
            .await
            .unwrap_or_else(|e| panic!("{source}: {} {}", e.code, e.message));
        assert_eq!(
            etag(&svc, "dst", "copy").await,
            etag(&svc, "src", key).await,
            "{source}"
        );
    }
}

#[tokio::test]
async fn upload_part_copy_decodes_the_source() {
    for (key, source) in ENCODED_SOURCES {
        let svc = service_with_buckets().await;
        put(&svc, key, key).await;
        let part = copy_part(&svc, source)
            .await
            .unwrap_or_else(|e| panic!("{source}: {} {}", e.code, e.message));
        assert_eq!(part["ETag"], etag(&svc, "src", key).await, "{source}");
    }
}

#[tokio::test]
async fn an_unencoded_percent_escape_names_the_decoded_key() {
    let svc = service_with_buckets().await;
    put(&svc, "x%41y", "escaped").await;
    let copy = json!({ "Bucket": "dst", "Key": "copy", "CopySource": "src/x%41y" });
    let err = svc
        .handle("CopyObject", copy, &ctx())
        .await
        .expect_err("the source names xAy");
    assert_eq!(err.code, "NoSuchKey");
}

#[tokio::test]
async fn both_copies_read_the_version_the_source_names() {
    let svc = service_with_buckets().await;
    let versioning = json!({
        "Bucket": "src",
        "VersioningConfiguration": { "Status": "Enabled" },
    });
    call(&svc, "PutBucketVersioning", versioning).await;
    let old = put(&svc, "a b", "old").await;
    put(&svc, "a b", "new").await;
    let source = format!(
        "/src/a%20b?versionId={}",
        old["VersionId"].as_str().expect("a version id")
    );

    let copy = json!({ "Bucket": "dst", "Key": "copy", "CopySource": source });
    let copied = call(&svc, "CopyObject", copy).await;
    assert_eq!(copied["CopyObjectResult"]["ETag"], old["ETag"]);
    assert_eq!(copied["CopySourceVersionId"], old["VersionId"]);

    let part = copy_part(&svc, &source).await.expect("UploadPartCopy");
    assert_eq!(part["ETag"], old["ETag"]);

    let missing = copy_part(&svc, "src/a%20b?versionId=missing")
        .await
        .expect_err("a version that does not exist");
    assert_eq!(missing.code, "NoSuchKey");
}
