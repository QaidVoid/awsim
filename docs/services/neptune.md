# Neptune

Amazon Neptune: graph clusters, and openCypher queries on them over HTTP. Each cluster has its own graph in memory. The query engine is part of AWSim, so no container and no other database is needed.

## Configuration

| Property | Data plane | Clusters |
|----------|------------|----------|
| Protocol | `RestJson1`, plus form bodies | `AwsQuery` (the RDS API) |
| Signing Name | `neptune-db` | `rds` |
| Persistence | Yes (the whole graph) | Yes |

## Quick Start

```bash
aws --endpoint-url http://localhost:4566 neptune create-db-cluster \
  --db-cluster-identifier graph --engine neptune

curl http://localhost:4566/openCypher \
  --data-urlencode 'query=CREATE (:Record {`~id`: $id})-[:IN]->(s:Scope) RETURN s' \
  --data-urlencode 'parameters={"id": "r1"}'

aws --endpoint-url http://localhost:4566 neptunedata execute-open-cypher-query \
  --open-cypher-query 'MATCH (r:Record)-[:IN]->(s) RETURN id(r) AS record, labels(s) AS scope'
```

## Clusters and Endpoints

`CreateDBCluster`, `DescribeDBClusters`, `DeleteDBCluster`, `CreateDBInstance` and the other cluster calls are those of [RDS](/services/rds) with the engine `neptune`. A cluster of Neptune has no master user, so no user name or password is needed.

The endpoints have the form of Neptune and stay the same after a restart:

| Endpoint | Name |
|----------|------|
| Cluster | `<cluster>.cluster-<id>.<region>.neptune.amazonaws.com:8182` |
| Reader | `<cluster>.cluster-ro-<id>.<region>.neptune.amazonaws.com:8182` |
| Instance | `<instance>.<id>.<region>.neptune.amazonaws.com:8182` |

AWSim finds the cluster by the `Host` header:

- The host is an endpoint of a cluster, or a custom host that starts with the cluster identifier, such as `<cluster>.aws.qaidvoid.dev` or `<cluster>.localhost`: that cluster.
- Another host: the only Neptune cluster of the account and Region. With more than one, the error lists their endpoints.
- No cluster exists: the error says so. AWSim never makes one by itself.

`RestoreDBClusterFromSnapshot` makes a cluster with an empty graph, because cluster snapshots hold no data. To keep a graph, use `--data-dir` or a [named snapshot](/guide/persistence) of AWSim.

The first instance of a cluster is its writer. The endpoints of the other instances, and the reader endpoint when there is such an instance, refuse a query that writes with `ReadOnlyViolationException`.

### Connect

`DescribeDBClusters` answers the real form of the endpoint, which does not resolve to AWSim. Give your client a custom endpoint instead:

- `https://<cluster>.aws.qaidvoid.dev:4567` with [`--https-port 4567`](/guide/tls). The name resolves to loopback and its certificate is publicly trusted, so certificate checks stay on and nothing needs to be installed.
- `http://localhost:4566`, the normal port, without TLS.

Sign requests as for every other service. An unsigned request to a host that starts with the name of an AWS service, such as `events.aws.qaidvoid.dev`, goes to that service.

## Operations

| Request | Operation |
|---------|-----------|
| `POST` or `GET` `/openCypher`, `/opencypher` | `ExecuteOpenCypherQuery` |
| `GET /status` | `GetEngineStatus` |

- A query comes as a form (`query`, `parameters`), as JSON (`query`, `parameters`), or as the whole body with the type `application/opencypher`. `parameters` is a JSON object or a string that contains one.
- The answer is `{"results": [...]}`, with one object for each row and the columns in the order of `RETURN`. Nodes and relationships have `~id`, `~entityType`, `~labels` or `~type`, `~start`, `~end` and `~properties`.
- An unsigned `GET /status` needs an endpoint of the cluster as its host. A signed one works on every host.
- Errors have `code`, `message`, `detailedMessage` and `requestId`, as Neptune sends them.
- A query ends after 120 seconds with `TimeLimitExceededException`. It ends with `MemoryLimitExceededException` at two million rows, at about 1 GB of lists, maps and texts, at a list or a text of ten million parts, at 500 levels of lists and maps, and at an answer of 256 MiB.
- One pattern, together with the patterns around it, has at most 400 nodes and relationships. This does not limit `CREATE` or the length of the paths that `*` finds.

Gremlin, SPARQL, the bulk loader, streams, statistics, explain, query status and the ML calls answer `UnsupportedOperationException`.

## openCypher

| Group | Supported |
|-------|-----------|
| Clauses | `MATCH`, `OPTIONAL MATCH`, `WHERE`, `UNWIND`, `WITH`, `RETURN`, `ORDER BY`, `SKIP`, `LIMIT`, `UNION`, `CREATE`, `MERGE` with `ON CREATE` and `ON MATCH`, `SET`, `REMOVE`, `DELETE`, `DETACH DELETE` |
| Patterns | Labels, one of many types, property maps, variable length, named paths, pattern predicates and comprehensions |
| Expressions | Arithmetic, comparison, `AND` `OR` `XOR` `NOT`, `IN`, `STARTS WITH`, `ENDS WITH`, `CONTAINS`, `IS NULL`, `CASE`, list slices and comprehensions, `all` `any` `none` `single`, `reduce`, parameters |
| Aggregates | `count`, `sum`, `avg`, `min`, `max`, `collect`, `stDev`, `stDevP`, `percentileCont`, `percentileDisc`, with `DISTINCT` |
| Functions | Those that Neptune documents for nodes, lists, numbers and texts, `datetime()`, `epochMillis()`, `removeKeyFromMap()` |

What Neptune adds to openCypher works here too:

- A node or a relationship can have its own id: ``CREATE (:Record {`~id`: 'r1'})``. Without one it gets a UUID. A second node with the same id gives `DuplicateDataException`.
- ``MATCH (n {`~id`: 'r1'})`` and `WHERE id(n) = 'r1'` find it by an index. Labels have an index too.
- A node without a label gets the label `vertex`. The last label of a node cannot be removed.
- A property holds a text, a number, a Boolean or a datetime. Lists and maps are refused.

A query is one transaction. It changes everything or, after any error, nothing. A clause ends for all rows before the next clause starts, so a `DETACH DELETE` does not change what the `MATCH` before it found. Queries that write to a cluster run one after the other, so two `MERGE` clauses for one id never make two nodes. `ConcurrentModificationException` does not occur.

A construct that is not supported gives `MalformedQueryException` with its name. AWSim does not guess an answer. These are the constructs that Neptune has and AWSim refuses:

- `CALL` subqueries
- `size()` of a pattern
- the `coll` functions and `textIndexOf()`
- `USING` query hints
- a parameter as the whole property map of a pattern

### Differences from Neo4j

- AWSim applies the items of one `SET` clause from left to right, so after `SET n.a = 1, n.b = n.a` the value of `n.b` is 1. The openCypher 9 reference does not say which order is correct. Neo4j 5 answers differently: it reads all values first, so `n.b` gets the value that `n.a` had before the clause.
- `stDev()` and `stDevP()` of no values are 0, as in the openCypher 9 reference. In Neo4j 5 they are null.

## IAM

With [enforcement](/guide/iam-enforcement) on, a query needs an action for each thing it does. The resource is `arn:aws:neptune-db:<region>:<account>:<DbClusterResourceId>/*`, and `neptune-db:QueryLanguage` is `OpenCypher`.

| Action | Needed for |
|--------|------------|
| `neptune-db:ReadDataViaQuery` | Every query |
| `neptune-db:WriteDataViaQuery` | `CREATE`, `MERGE`, `SET` |
| `neptune-db:DeleteDataViaQuery` | `DELETE`, `REMOVE`, `SET` |
| `neptune-db:GetEngineStatus` | `GET /status` |
