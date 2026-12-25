# AWSim

A fully offline, free AWS development environment. Single binary, sub-second startup, 60+ services, real IAM policy enforcement, and an estimated-bill dashboard so you can watch how much your workload would cost on real AWS.

## Quick Start

### Docker

```bash
docker run --rm -p 4566:4566 -v awsim-data:/data ghcr.io/qaidvoid/awsim:latest
```

Multi-arch images (`linux/amd64`, `linux/arm64`), plus `:nightly` for the latest `main`. Admin UI at <http://localhost:4566/_awsim/ui/>. See [docs/guide/docker.md](docs/guide/docker.md) for compose, env vars, and persistence.

For a publicly-trusted HTTPS endpoint with zero client-side trust setup, publish port `4567` and turn the listener on:

```bash
docker run --rm -p 4566:4566 -p 4567:4567 -v awsim-data:/data \
  -e AWSIM_HTTPS_PORT=4567 \
  ghcr.io/qaidvoid/awsim:latest
```

`https://aws.qaidvoid.dev:4567` resolves to your loopback (DNS A record pinned to `127.0.0.1`) and serves a real Let's Encrypt cert browsers / SDKs already trust. See [docs/guide/tls.md](docs/guide/tls.md) for the LocalStack-style story.

### From source

```bash
cargo run -- --port 4566
```

### Usage

Configure any AWS SDK to point to AWSim:

```bash
export AWS_ENDPOINT_URL=http://localhost:4566
export AWS_ACCESS_KEY_ID=test
export AWS_SECRET_ACCESS_KEY=test
export AWS_DEFAULT_REGION=us-east-1

aws s3 mb s3://my-bucket
aws sqs create-queue --queue-name my-queue
aws dynamodb create-table --table-name my-table \
    --key-schema AttributeName=id,KeyType=HASH \
    --attribute-definitions AttributeName=id,AttributeType=S \
    --billing-mode PAY_PER_REQUEST
```

## Supported services

All services share the same `http://localhost:4566` endpoint; routing comes from the `X-Amz-Target` header (JSON protocols), the URL path (REST), or the `Action=` form field (Query). See [docs/services/](docs/services/index.md) for the full per-service operation lists.

| Category | Services |
|---|---|
| Storage | S3, EFS-style via S3 |
| Compute | Lambda, ECS, EKS, Batch, EC2 (partial, optional libvirt VMs) |
| Networking | API Gateway (REST + HTTP), Route 53, ELB, CloudFront |
| Database | DynamoDB (SQLite-backed), RDS metadata, Neptune (openCypher) |
| Messaging | SQS, SNS, EventBridge, EventBridge Scheduler, Kinesis, Firehose |
| Identity | IAM, STS, Cognito (User + Identity Pools), SSO Admin, Organizations |
| Security | KMS, Secrets Manager, ACM, WAF, CloudTrail, Security Hub |
| Observability | CloudWatch Logs, CloudWatch Metrics |
| Containers | ECR, ECS, EKS |
| Data + AI | Athena, Glue, Bedrock + Bedrock Runtime, Comprehend, Kendra, Polly |
| Email | SES v2 |
| Orchestration | Step Functions, CloudFormation, AppSync, DataSync |
| Search | OpenSearch (Elasticsearch-compatible REST) |

## Highlights

- **DynamoDB on SQLite.** Items live in a single WAL-mode SQLite database (`{data_dir}/dynamodb.db`) — bounded memory regardless of row count, real ACID `TransactWriteItems`, and an awsim-only `TruncateTable` op for fast resets. See [docs/services/dynamodb.md](docs/services/dynamodb.md).
- **Real IAM policy enforcement.** Opt-in via `AWSIM_IAM_ENFORCE=true`. Implements identity policies, resource policies, permissions boundaries, SCPs, and session policies with all 26 condition operators. Currently enforced on S3, DynamoDB, KMS, SQS, SNS, Secrets Manager, Security Hub, Neptune queries, Lambda, and IAM. See [docs/guide/iam-enforcement.md](docs/guide/iam-enforcement.md).
- **Lambda execution.** AWSim runs your function code for real, executing `nodejs*` and `python*` handlers as local subprocesses via the host's `node` / `python3`. Other runtimes return `UnsupportedRuntime`. Supports event source mappings from SQS, Kinesis, and DynamoDB Streams. See [docs/guide/lambda-execution.md](docs/guide/lambda-execution.md).
- **Persistence.** `--data-dir` enables snapshot-based recovery for tables, queues, secrets, IAM, and most other services. Object/message/code/layer bodies are written to per-service body stores; orphan GC sweeps them on startup. Coverage is not yet universal: some services have no snapshot support, and a snapshot load reports exactly what it did and did not restore rather than claiming success. See [docs/guide/persistence.md](docs/guide/persistence.md).
- **Admin console.** SvelteKit UI at `http://localhost:5173` (after `cd ui && bun run dev`) — browse buckets, scan DynamoDB, invoke Lambda, list IAM principals, etc. See [docs/guide/admin-console.md](docs/guide/admin-console.md).
- **Estimated billing dashboard.** Real-time rolling AWS bill at `/billing` — every metered request × vendored AWS pricing, with per-service breakdown, 30-min cost trajectory chart, and a "time to bankruptcy" widget. Pricing data is pulled directly from the AWS Pricing Bulk JSON via `cargo run -p awsim-billing --bin refresh-pricing --features refresh`. Covers per-request, byte-ingest, data-transfer, GB-month storage, GB-second compute, instance-hours, state-transition and per-character billing axes across 25+ services. See [docs/guide/billing.md](docs/guide/billing.md).
- **Chaos engine.** Inject synthetic AWS errors and latency on a per-service / per-operation basis to test retry, backoff, circuit-breaker and graceful-degradation logic. Drive it from the `/chaos` dashboard, the `awsim chaos` CLI, or the `/_awsim/chaos/*` HTTP API. Six built-in presets (`flaky-s3`, `ddb-throttle`, `slow-lambda`, `kms-outage`, `regional-failover`, `network-jitter`) cover the common scenarios. See [docs/guide/chaos.md](docs/guide/chaos.md).

## Configuration

| Flag | Env var | Default | Description |
|------|---------|---------|-------------|
| `--port` | `AWSIM_PORT` | `4566` | Listen port |
| `--region` | `AWSIM_REGION` | `us-east-1` | Default region |
| `--account-id` | `AWSIM_ACCOUNT_ID` | `000000000000` | Default account |
| `--bind` | `AWSIM_BIND` | `::` | Address to listen on. Defaults to all interfaces, which container port publishing requires. Set `127.0.0.1` to restrict AWSim to this machine |
| `--partition` | `AWSIM_PARTITION` | `aws` | AWS partition reflected in every emitted ARN. Use `aws-cn`, `aws-us-gov`, `aws-iso`, or `aws-iso-b` for non-commercial regions |
| `--endpoint-authority` | `AWSIM_ENDPOINT_AUTHORITY` | (derived) | Authority (`host` or `host:port`) placed in returned resource URLs such as SQS `QueueUrl`, API Gateway endpoints, AppSync GraphQL URLs, and Lambda function URLs. Unset, AWSim derives it from each request's `Host` header, which is already correct for Docker Compose and Testcontainers. Set it only when the address a caller should use differs from the one the request arrived on, for example behind a proxy |
| `--data-dir` | `AWSIM_DATA_DIR` | (none) | Persistence directory; omit for in-memory only |
| `--log-level` | `AWSIM_LOG_LEVEL` | `info` | Log verbosity |
| `--no-gc` | `AWSIM_NO_GC` | `false` | Disable startup orphan-blob GC for body stores |
| `--gc-interval-secs` | `AWSIM_GC_INTERVAL_SECS` | (startup-only) | Re-run orphan GC every N seconds |
| `--max-blob-bytes` | `AWSIM_MAX_BLOB_BYTES` | (unbounded) | Per-service body store cap (FIFO eviction); applies to S3, Lambda, SQS, ECR |
| `--max-concurrent-requests` | `AWSIM_MAX_CONCURRENT_REQUESTS` | `5000` | In-flight request cap; excess returns 503 |
| (env-only) | `AWSIM_IAM_ENFORCE` | `false` | Turn on IAM policy enforcement on the gateway |
| (env-only) | `AWSIM_REQUIRE_OPERATOR_AUTH` | `false` | Gate the admin UI + admin endpoints behind login. First boot prints a bootstrap token; `POST /_awsim/auth/setup` mints the root operator. See [docs/guide/operator-auth.md](docs/guide/operator-auth.md) |
| (env-only) | `AWSIM_REQUIRE_SIGNED_REQUESTS` | `false` | Require every SDK call to carry a SigV4 access key resolvable to a known IAM user. Unsigned calls return `MissingAuthenticationTokenException`; unknown keys return `InvalidClientTokenId` |
| (env-only) | `AWSIM_VERIFY_SIGV4` | `false` | Cryptographically verify every SigV4 signature against the bound secret. Rejects forged signatures with `SignatureDoesNotMatch`; 5-minute clock skew matches AWS. The admin bypass key short-circuits verification because it has no real secret |
| (env-only) | `AWSIM_ADMIN_ACCESS_KEY` | (none) | Access key ID that bypasses IAM enforcement, the signed-request gate, and SigV4 verification. Used for break-glass and bootstrap |
| (env-only) | `AWSIM_TICK_INTERVAL_MS` | `1000` | How often the per-service tick loop fires (10 to 60000) |
| (env-only) | `AWSIM_LIFECYCLE_FAST` | `false` | Collapse every observable resource-lifecycle delay to zero. Useful for CI |
| (env-only) | `AWSIM_EC2_BACKEND` | `state` | `libvirt` runs every EC2 instance as a KVM guest and Run Command `AWS-RunShellScript` inside it. See [docs/guide/ec2-vms.md](docs/guide/ec2-vms.md) for `AWSIM_EC2_VM_DIR`, `AWSIM_EC2_IMAGES`, the resource caps and `AWSIM_EC2_GUEST_ENDPOINT` |
| (env-only) | `AWSIM_S3_LAX_MULTIPART_SIZE` | `false` | Skip the 5 MiB minimum-part-size check on `CompleteMultipartUpload` for tests that exercise the multipart flow with tiny parts |

## Admin console

```bash
cd ui && bun run dev
```

Open `http://localhost:5173`.

## Documentation

- [What is AWSim](docs/guide/what-is-awsim.md)
- [Getting started](docs/guide/getting-started.md)
- [Configuration](docs/guide/configuration.md)
- [Persistence](docs/guide/persistence.md)
- [Security model](docs/guide/security.md)
- [IAM enforcement](docs/guide/iam-enforcement.md)
- [Operator authentication](docs/guide/operator-auth.md)
- [Lambda execution](docs/guide/lambda-execution.md)
- [EC2 virtual machines](docs/guide/ec2-vms.md)
- [API Gateway](docs/guide/api-gateway.md)
- [Cognito OAuth](docs/guide/cognito-oauth.md)
- [Estimated billing](docs/guide/billing.md)
- [Service-by-service operation lists](docs/services/index.md)

## License

MIT OR Apache-2.0
