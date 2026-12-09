# Security Hub

AWS Security Hub: the hub subscription, findings in the AWS Security Finding Format (ASFF), and a sample catalog of security standards and controls. State is kept separately for each account and Region.

## Configuration

| Property | Value |
|----------|-------|
| Protocol | `RestJson1` |
| Signing Name | `securityhub` |
| Persistence | Yes (hub, tags, enabled standards and findings for every account and Region) |

## Quick Start

```bash
aws --endpoint-url http://localhost:4566 securityhub enable-security-hub
aws --endpoint-url http://localhost:4566 securityhub batch-import-findings --findings '[{
  "SchemaVersion": "2018-10-08",
  "Id": "app-finding-1",
  "ProductArn": "arn:aws:securityhub:us-east-1:000000000000:product/000000000000/default",
  "GeneratorId": "app-scanner",
  "AwsAccountId": "000000000000",
  "Types": ["Software and Configuration Checks/Vulnerabilities/CVE"],
  "CreatedAt": "2026-01-01T00:00:00Z",
  "UpdatedAt": "2026-01-01T00:00:00Z",
  "Severity": {"Label": "HIGH"},
  "Title": "Example finding",
  "Description": "Imported by hand.",
  "Resources": [{"Type": "AwsS3Bucket", "Id": "arn:aws:s3:::app-bucket"}]
}]'
aws --endpoint-url http://localhost:4566 securityhub get-findings \
  --filters '{"SeverityLabel":[{"Value":"HIGH","Comparison":"EQUALS"}]}'
```

## Operations

| Group | Operations |
|-------|-----------|
| Hub | `EnableSecurityHub`, `DescribeHub`, `DisableSecurityHub` |
| Findings | `BatchImportFindings`, `GetFindings`, `BatchUpdateFindings` |
| Standards and controls | `DescribeStandards`, `GetEnabledStandards`, `BatchEnableStandards`, `BatchDisableStandards`, `DescribeStandardsControls`, `ListSecurityControlDefinitions` |
| Tags | `TagResource`, `UntagResource`, `ListTagsForResource` (the hub ARN only) |

Every operation other than `EnableSecurityHub` answers `InvalidAccessException` (HTTP 401) until Security Hub is enabled in the caller's account and Region. A second `EnableSecurityHub` answers `ResourceConflictException`.

### Hub

- `EnableSecurityHub` accepts `Tags`, `ControlFindingGenerator` (default `SECURITY_CONTROL`) and `EnableDefaultStandards` (default `true`). The default standards are AWS Foundational Security Best Practices v1.0.0 and CIS AWS Foundations Benchmark v1.4.0.
- `DescribeHub` returns `HubArn` (`arn:aws:securityhub:<region>:<account>:hub/default`), `SubscribedAt`, `AutoEnableControls` and `ControlFindingGenerator`.

### BatchImportFindings

- Takes 1 to 100 findings and reports `SuccessCount`, `FailedCount` and `FailedFindings`. A bad finding fails on its own; the rest of the batch is imported.
- Required fields: `AwsAccountId`, `CreatedAt`, `Description`, `GeneratorId`, `Id`, `ProductArn`, `Resources` (1 to 32 entries, each with `Type` and `Id`), `SchemaVersion` (`2018-10-08`), `Severity` (top level or under `FindingProviderFields`), `Title`, `Types` (top level or under `FindingProviderFields`) and `UpdatedAt`. Field formats, lengths, enum values, timestamps and type namespaces are checked as well. Validation failures carry `ErrorCode` `InvalidInput`.
- `AwsAccountId` must be the caller's account, and `ProductArn` must be the caller's default product (`arn:aws:securityhub:<region>:<account>:product/<account>/default`). Other values fail with `AccessDeniedException`.
- A finding is identified by `ProductArn` and `Id`. Importing it again replaces the provider's data but keeps the original `CreatedAt` and `FirstObservedAt`, and never changes `Note`, `UserDefinedFields`, `VerificationState` or `Workflow`. An import whose `UpdatedAt` is older than the stored finding is counted as a success and ignored.
- Security Hub fills in `ProductName`, `CompanyName`, `Region`, `ProcessedAt`, `RecordState` (`ACTIVE`), `Workflow.Status` (`NEW`), `WorkflowState`, the missing half of `Severity.Label` and `Severity.Normalized`, and the `aws/securityhub/FindingId`, `aws/securityhub/ProductName` and `aws/securityhub/CompanyName` product fields.
- `FindingProviderFields` and the top-level `Confidence`, `Criticality`, `RelatedFindings`, `Severity` and `Types` are kept in step as AWS documents: a provider value updates the top-level field until a `BatchUpdateFindings` call has changed that field.
- A `NOTIFIED` or `RESOLVED` workflow goes back to `NEW` when the record state changes from `ARCHIVED` to `ACTIVE`, or when the compliance status changes from `PASSED` to `WARNING`, `FAILED` or `NOT_AVAILABLE`.

### GetFindings

- `Filters` accepts the `AwsSecurityFindingFilters` fields below. Fields are ANDed. On one field, `EQUALS`, `PREFIX` and `CONTAINS` are ORed and `NOT_EQUALS`, `PREFIX_NOT_EQUALS` and `NOT_CONTAINS` are ANDed; `PREFIX` combines with the negative operators. The combinations AWS refuses (`CONTAINS` with anything else, `NOT_CONTAINS` with anything else, `EQUALS` with a negative operator) answer `InvalidInputException`, as do more than 10 fields or more than 20 values per field.
- A field with several values (resources, types, related findings) matches a positive comparison if any value does, and a negative comparison only if no value does.
- Unknown filter fields answer `InvalidInputException` rather than matching everything.
- `SortCriteria` takes any string, number or date field. Without criteria, findings come newest `UpdatedAt` first; a criterion without `SortOrder` sorts descending. Ties break on `ProductArn` and `Id`, and findings missing the sort field come last.
- `MaxResults` is 1 to 100 (default 100). `NextToken` records the last finding returned, so paging in order neither skips nor repeats a finding even when findings change between pages.

| Kind | Fields |
|------|--------|
| String | `ProductArn`, `AwsAccountId`, `AwsAccountName`, `Id`, `GeneratorId`, `Region`, `Type`, `SeverityLabel`, `Title`, `Description`, `RecommendationText`, `SourceUrl`, `ProductName`, `CompanyName`, `Malware*`, `NetworkDirection`, `NetworkProtocol`, `NetworkSourceDomain`, `NetworkSourceMac`, `NetworkDestinationDomain`, `ProcessName`, `ProcessPath`, `ThreatIntelIndicator*`, `ResourceType`, `ResourceId`, `ResourcePartition`, `ResourceRegion`, `ResourceApplicationName`, `ResourceApplicationArn`, `ResourceAwsEc2Instance*`, `ResourceAwsS3Bucket*`, `ResourceAwsIamAccessKey*`, `ResourceAwsIamUserUserName`, `ResourceContainer*`, `ComplianceStatus`, `ComplianceSecurityControlId`, `ComplianceAssociatedStandardsId`, `ComplianceSecurityControlParametersName`, `ComplianceSecurityControlParametersValue`, `VerificationState`, `WorkflowState`, `WorkflowStatus`, `RecordState`, `RelatedFindingsProductArn`, `RelatedFindingsId`, `NoteText`, `NoteUpdatedBy`, `FindingProviderFields*`, `VulnerabilitiesExploitAvailable`, `VulnerabilitiesFixAvailable` |
| Date (`Start`, `End`, or `DateRange` in days with `WITHIN` or `OLDER_THAN`) | `FirstObservedAt`, `LastObservedAt`, `CreatedAt`, `UpdatedAt`, `NoteUpdatedAt`, `ProcessLaunchedAt`, `ProcessTerminatedAt`, `ThreatIntelIndicatorLastObservedAt`, `ResourceAwsEc2InstanceLaunchedAt`, `ResourceAwsIamAccessKeyCreatedAt`, `ResourceContainerLaunchedAt` |
| Number (`Gte`, `Lte`, `Gt`, `Lt`, `Eq`) | `SeverityProduct`, `SeverityNormalized`, `Confidence`, `Criticality`, `NetworkSourcePort`, `NetworkDestinationPort`, `ProcessPid`, `ProcessParentPid`, `FindingProviderFieldsConfidence`, `FindingProviderFieldsCriticality` |
| Map (`EQUALS`, `NOT_EQUALS`, `CONTAINS`, `NOT_CONTAINS`) | `ProductFields`, `UserDefinedFields`, `ResourceTags`, `ResourceDetailsOther` |
| Boolean | `Sample` |

The IP address filters (`NetworkSourceIpV4`, `NetworkSourceIpV6`, `NetworkDestinationIpV4`, `NetworkDestinationIpV6`, `ResourceAwsEc2InstanceIpV4Addresses`, `ResourceAwsEc2InstanceIpV6Addresses`) and the deprecated `Keyword` filter are not evaluated and answer `InvalidInputException`.

### BatchUpdateFindings

- Takes 1 to 100 `FindingIdentifiers` and at least one of `Workflow.Status`, `Note` (`Text` and `UpdatedBy` together), `Severity` (`Label`, `Normalized`, `Product`), `VerificationState`, `Confidence`, `Criticality`, `Types`, `UserDefinedFields` (merged into the existing map) and `RelatedFindings`.
- Unknown identifiers come back in `UnprocessedFindings` with `ErrorCode` `FindingNotFound`; an identifier repeated in one request comes back as `DuplicatedFindingIdentifier`.
- As AWS documents, the update does not change `UpdatedAt`. It sets `Note.UpdatedAt` and `ProcessedAt`.

### Standards and controls

| Standard | Standards ARN path | Enabled by default |
|----------|--------------------|--------------------|
| AWS Foundational Security Best Practices v1.0.0 | `standards/aws-foundational-security-best-practices/v/1.0.0` | Yes |
| CIS AWS Foundations Benchmark v1.4.0 | `standards/cis-aws-foundations-benchmark/v/1.4.0` | Yes |
| NIST SP 800-53 Rev. 5 | `standards/nist-800-53/v/5.0.0` | No |

- Standards ARNs are `arn:aws:securityhub:<region>::standards/<path>` and subscription ARNs `arn:aws:securityhub:<region>:<account>:subscription/<path>`.
- Enabled standards report `StandardsStatus` `READY` at once. `BatchDisableStandards` returns them as `DELETING` and removes them.
- `DescribeStandardsControls` lists the controls of an enabled standard with `ControlStatus` `ENABLED`, the security control id as `ControlId`, and the standard's `RelatedRequirements` (for example `NIST.800-53.r5 AC-2(1)` or `CIS AWS Foundations Benchmark v1.4.0/1.4`).
- `ListSecurityControlDefinitions` lists the controls of the whole catalog, or of one standard with `StandardsArn`, 25 per page by default. Every control reports `CurrentRegionAvailability` `AVAILABLE`.
- Every list call pages with `MaxResults` (1 to 100) and `NextToken`.

## IAM enforcement

With `AWSIM_IAM_ENFORCE=true`, each operation is checked as `securityhub:<Operation>`. The resource is the hub ARN, except `BatchImportFindings` (each product ARN in the batch), `ListSecurityControlDefinitions` (`*`) and the tag operations (the given resource ARN).

## Differences from AWS

- **AWS-owned product import.** Findings may also be imported under `arn:aws:securityhub:<region>::product/aws/securityhub`, which AWS reserves for Security Hub's own control findings. This lets tests stand in for control findings; they get `ProductName` `Security Hub` and `CompanyName` `AWS`. Findings for the default product get `Personal` and `Default`. Other third-party and AWS products are refused.
- **No automated checks.** Enabling a standard does not evaluate any resources, and no control findings are generated. Import the findings you need.
- **Sample catalog.** The catalog holds about 40 real controls (IAM, S3, EC2, CloudTrail, Config, KMS, RDS, Lambda, GuardDuty and CloudWatch), 20 to 30 per standard, with titles, descriptions, severities and requirement mappings taken from the AWS documentation. It is not the full set AWS ships.
- **Immediate state changes.** Standards are `READY` and updates visible as soon as the call returns; AWS can take minutes.
- **Disabling drops data.** `DisableSecurityHub` deletes the account and Region's findings and enabled standards at once. AWS deletes them after 90 days.
- **Not modelled.** Administrator and member accounts, cross-Region aggregation, insights, automation rules, custom actions, product integrations, control updates and `GetFindingsV2`.
