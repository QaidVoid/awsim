use std::time::Duration;

use serde_json::{Value, json};

use super::ast::Effects;
use super::parse::parse;
use crate::errors::QueryError;
use crate::state::ClusterGraph;

fn run(graph: &ClusterGraph, query: &str, parameters: Value) -> Result<Value, QueryError> {
    let Value::Object(parameters) = parameters else {
        panic!("parameters are a map");
    };
    let answer = graph.run(&parse(query)?, &parameters, Duration::from_secs(20))?;
    Ok(serde_json::from_str::<Value>(&answer).unwrap()["results"].take())
}

#[track_caller]
fn rows(graph: &ClusterGraph, query: &str) -> Value {
    run(graph, query, json!({})).unwrap_or_else(|error| panic!("{query}: {error:?}"))
}

#[track_caller]
fn fails(graph: &ClusterGraph, query: &str) -> QueryError {
    match run(graph, query, json!({})) {
        Ok(rows) => panic!("{query} answers {rows}"),
        Err(error) => error,
    }
}

/// The value of an expression.
#[track_caller]
fn value(expression: &str) -> Value {
    rows(
        &ClusterGraph::default(),
        &format!("RETURN {expression} AS value"),
    )[0]["value"]
        .clone()
}

fn sample() -> ClusterGraph {
    let graph = ClusterGraph::default();
    rows(
        &graph,
        "CREATE (a:Record {`~id`: 'a', name: 'one', rank: 1}), \
                (b:Record:Draft {`~id`: 'b', name: 'two', rank: 2}), \
                (c:Record {`~id`: 'c', name: 'three'}), \
                (s:Scope {`~id`: 's'}), \
                (a)-[:IN {`~id`: 'a-s'}]->(s), \
                (b)-[:IN]->(s), \
                (a)-[:LINKS {weight: 2}]->(b), \
                (b)-[:LINKS {weight: 3}]->(c)",
    );
    graph
}

#[test]
fn custom_ids_find_nodes_and_relationships() {
    let graph = sample();
    for query in [
        "MATCH (n {`~id`: 'b'}) RETURN n.name AS v",
        "MATCH (n) WHERE id(n) = 'b' RETURN n.name AS v",
        "MATCH (n) WHERE 'b' = n.`~id` RETURN n.name AS v",
        "MATCH (n) WHERE id(n) IN ['b', 'nothing', null, 'b'] RETURN n.name AS v",
        "UNWIND [{id: 'b'}] AS row MATCH (n:Record {`~id`: row.id}) RETURN n.name AS v",
        "MATCH ()-[r {`~id`: 'a-s'}]->(s)<--(n:Draft) RETURN n.name AS v",
        "MATCH (n:Draft)-->(s)<-[r]-() WHERE id(r) = 'a-s' RETURN n.name AS v",
    ] {
        assert_eq!(rows(&graph, query), json!([{ "v": "two" }]), "{query}");
    }
    assert_eq!(
        rows(&graph, "MATCH (n:Draft {`~id`: 'a'}) RETURN n"),
        json!([])
    );
}

#[test]
fn a_custom_id_is_used_once() {
    let graph = sample();
    for query in [
        "CREATE (:Record {`~id`: 'a'})",
        "MERGE (:Other {`~id`: 'a'})",
        "MATCH (a {`~id`: 'a'}), (b {`~id`: 'b'}) CREATE (a)-[:IN {`~id`: 'a-s'}]->(b)",
    ] {
        assert_eq!(
            fails(&graph, query).code,
            "DuplicateDataException",
            "{query}"
        );
    }
    rows(&graph, "CREATE (:Record {`~id`: 'a-s'})");
    assert_eq!(
        fails(&graph, "CREATE ({`~id`: 5})").code,
        "BadRequestException"
    );
    let generated = rows(&graph, "CREATE (n) RETURN id(n) AS id");
    assert_eq!(generated[0]["id"].as_str().unwrap().len(), 36);
}

#[test]
fn ids_cannot_be_changed() {
    let graph = sample();
    for query in [
        "MATCH (n:Scope) SET n.`~id` = 'x'",
        "MATCH (n:Scope) SET n = {`~id`: 'x'}",
        "MATCH (n:Scope) REMOVE n.`~id`",
    ] {
        fails(&graph, query);
    }
    rows(
        &graph,
        "UNWIND [{`~id`: 'd', name: 'four'}] AS row \
         MERGE (n:Record {`~id`: row.`~id`}) SET n += removeKeyFromMap(row, '~id')",
    );
    assert_eq!(
        rows(&graph, "MATCH (n {`~id`: 'd'}) RETURN properties(n) AS p"),
        json!([{ "p": { "name": "four" } }])
    );
}

#[test]
fn a_node_has_at_least_one_label() {
    let graph = ClusterGraph::default();
    assert_eq!(
        rows(&graph, "CREATE (n) RETURN labels(n) AS labels"),
        json!([{ "labels": ["vertex"] }])
    );
    let error = fails(&graph, "MATCH (n) REMOVE n:vertex");
    assert!(error.message.contains("last label"), "{error:?}");
    assert_eq!(
        rows(
            &graph,
            "MATCH (n) SET n:Record REMOVE n:vertex RETURN labels(n) AS labels"
        ),
        json!([{ "labels": ["Record"] }])
    );
}

#[test]
fn a_failing_query_leaves_nothing_behind() {
    let graph = sample();
    let all = "MATCH (n) OPTIONAL MATCH (n)-[r]->(m) RETURN n, r, m ORDER BY id(n), id(m)";
    let count = "MATCH (n) RETURN count(n) AS n";
    let before = rows(&graph, all);
    for query in [
        "MATCH (n:Record) SET n.rank = 9, n:Seen REMOVE n.name WITH n MATCH (m:Scope) \
         DETACH DELETE m CREATE (:Record {`~id`: 'a'})",
        "UNWIND [1, 2, 0] AS i CREATE (:Record {part: 4 / i})",
        "MERGE (n:Record {`~id`: 'z'}) ON CREATE SET n.name = 'new' MERGE (:X {`~id`: 'z'})",
        "MATCH (n) DELETE n",
        "MATCH ()-[r]->() DELETE r WITH count(*) AS c MATCH (n) DELETE n CREATE (n)-[:R]->(:X)",
        "MATCH (n:Scope) SET n.list = [1, 2]",
    ] {
        fails(&graph, query);
        assert_eq!(rows(&graph, all), before, "{query}");
        assert_eq!(rows(&graph, count), json!([{ "n": 4 }]), "{query}");
    }
    assert_eq!(
        rows(&graph, "MATCH (n:Seen) RETURN count(n) AS n"),
        json!([{ "n": 0 }])
    );
    assert_eq!(
        rows(&graph, "MATCH (n {`~id`: 'z'}) RETURN count(n) AS n"),
        json!([{ "n": 0 }])
    );
}

#[test]
fn a_query_over_its_time_or_size_ends() {
    let graph = ClusterGraph::default();
    for query in [
        "UNWIND range(1, 5000) AS a UNWIND range(1, 5000) AS b RETURN count(*)",
        "RETURN all(a IN range(1, 5000) WHERE all(b IN range(1, 5000) WHERE b > 0))",
    ] {
        let query = parse(query).unwrap();
        let parameters = serde_json::Map::new();
        let error = graph
            .run(&query, &parameters, Duration::from_millis(1))
            .unwrap_err();
        assert_eq!(error.code, "TimeLimitExceededException");
    }
    let error = fails(
        &graph,
        "UNWIND range(1, 5000) AS a UNWIND range(1, 5000) AS b CREATE (:X)",
    );
    assert_eq!(error.code, "MemoryLimitExceededException");
    let long = "WITH reduce(s = 'aaaaaaaaaa', x IN range(1, 19) | s + s) AS s";
    for query in [
        "RETURN size(range(1, 100000000000))".to_string(),
        "RETURN reduce(a = [0], x IN range(1, 90) | a + [a])".to_string(),
        format!("{long} RETURN replace(s, 'a', s)"),
        format!("{long} RETURN join([x IN range(1, 9000) | s], '')"),
    ] {
        assert_eq!(
            fails(&graph, &query).code,
            "MemoryLimitExceededException",
            "{query}"
        );
    }
}

#[test]
fn merge_reads_what_the_same_clause_wrote() {
    let graph = ClusterGraph::default();
    let created = rows(
        &graph,
        "UNWIND [{id: 'a', n: 1}, {id: 'b', n: 2}, {id: 'a', n: 3}] AS row \
         MERGE (n:Record {`~id`: row.id}) \
         ON CREATE SET n.first = row.n ON MATCH SET n.last = row.n \
         RETURN id(n) AS id, n.first AS first, n.last AS last",
    );
    assert_eq!(
        created,
        json!([
            { "id": "a", "first": 1, "last": 3 },
            { "id": "b", "first": 2, "last": null },
            { "id": "a", "first": 1, "last": 3 },
        ])
    );
    fails(&graph, "MERGE (:Record {name: null})");
    fails(&graph, "RETURN range(1, null) AS numbers");
}

#[test]
fn deletes_check_the_whole_clause() {
    let graph = sample();
    let error = fails(&graph, "MATCH (n:Scope) DELETE n");
    assert!(error.message.starts_with("Cannot delete node"), "{error:?}");
    rows(&graph, "MATCH (n:Scope)<-[r]-() DELETE n, r");
    rows(&graph, "MATCH (n:Draft) DETACH DELETE n");
    assert_eq!(
        rows(&graph, "MATCH (n) RETURN id(n) AS id"),
        json!([{ "id": "a" }, { "id": "c" }])
    );
    assert_eq!(rows(&graph, "MATCH ()-[r]->() RETURN r"), json!([]));
    fails(&graph, "MATCH (n) DELETE n RETURN n.name");

    let graph = sample();
    for query in [
        "MATCH (n:Scope)<-[r]-() DELETE n WITH DISTINCT r DELETE r",
        "MATCH (n:Scope) DELETE n CREATE (:Scope)",
    ] {
        fails(&graph, query);
    }
    let order = "MATCH (n:Scope)<-[r]-(m) DELETE n SET n.x = 1, n:Gone, m.x = 1 DELETE r";
    rows(&graph, order);
    assert_eq!(
        rows(&graph, "MATCH (n) WHERE n.x = 1 RETURN id(n) AS id"),
        json!([{ "id": "a" }, { "id": "b" }])
    );
}

#[test]
fn matching_a_relationship_uses_it_once() {
    let graph = sample();
    assert_eq!(
        rows(
            &graph,
            "MATCH (a)-[:IN]->(s)<-[:IN]-(b) RETURN id(a) AS a, id(b) AS b ORDER BY a"
        ),
        json!([{ "a": "a", "b": "b" }, { "a": "b", "b": "a" }])
    );
    assert_eq!(
        rows(
            &graph,
            "MATCH p = (a {`~id`: 'a'})-[*1..]->(x) RETURN id(x) AS x, length(p) AS n \
             ORDER BY x, n"
        ),
        json!([
            { "x": "b", "n": 1 },
            { "x": "c", "n": 2 },
            { "x": "s", "n": 1 },
            { "x": "s", "n": 2 },
        ])
    );
    assert_eq!(
        rows(
            &graph,
            "MATCH p = (c {`~id`: 'c'})<-[:LINKS*0..5]-(x) \
             RETURN [n IN nodes(p) | id(n)] AS n, [r IN relationships(p) | r.weight] AS w \
             ORDER BY size(n)"
        ),
        json!([
            { "n": ["c"], "w": [] },
            { "n": ["c", "b"], "w": [3] },
            { "n": ["c", "b", "a"], "w": [3, 2] },
        ])
    );
    assert_eq!(
        rows(
            &graph,
            "MATCH (a)-[:LINKS*1..2 {weight: 3}]->(b) RETURN id(a) AS a, id(b) AS b"
        ),
        json!([{ "a": "b", "b": "c" }])
    );
}

#[test]
fn a_long_path_does_not_overflow_the_stack() {
    let graph = ClusterGraph::default();
    rows(
        &graph,
        "UNWIND range(0, 20000) AS i CREATE (:Step {`~id`: toString(i)})",
    );
    rows(
        &graph,
        "UNWIND range(1, 20000) AS i \
         MATCH (a {`~id`: toString(i - 1)}), (b {`~id`: toString(i)}) CREATE (a)-[:NEXT]->(b)",
    );
    assert_eq!(
        rows(
            &graph,
            "MATCH ({`~id`: '0'})-[r:NEXT*20000]->(end) RETURN id(end) AS id, size(r) AS n"
        ),
        json!([{ "id": "20000", "n": 20000 }])
    );
}

#[test]
fn optional_match_keeps_rows() {
    let graph = sample();
    assert_eq!(
        rows(
            &graph,
            "MATCH (n:Record) OPTIONAL MATCH (n)-[r:LINKS]->(m) WHERE m.rank > 1 \
             RETURN id(n) AS n, id(m) AS m, count(r) AS c ORDER BY n"
        ),
        json!([
            { "n": "a", "m": "b", "c": 1 },
            { "n": "b", "m": null, "c": 0 },
            { "n": "c", "m": null, "c": 0 },
        ])
    );
}

#[test]
fn aggregates_group_and_order() {
    let graph = sample();
    assert_eq!(
        rows(
            &graph,
            "MATCH (n) WITH n ORDER BY n.rank DESC, id(n) \
             RETURN labels(n)[0] AS label, count(*) AS n, count(n.rank) AS ranked, \
             head(collect(id(n))) AS first, collect(DISTINCT size(labels(n))) AS sizes, \
             count(DISTINCT CASE WHEN id(n) IN ['a', 'b'] THEN n ELSE null END) AS picked \
             ORDER BY label"
        ),
        json!([
            { "label": "Record", "n": 3, "ranked": 2, "first": "c", "sizes": [1, 2], "picked": 2 },
            { "label": "Scope", "n": 1, "ranked": 0, "first": "s", "sizes": [1], "picked": 0 },
        ])
    );
    assert_eq!(
        rows(
            &graph,
            "MATCH (n:Missing) RETURN count(*) AS a, sum(n.x) AS b, collect(n) AS c, max(n.x) AS d"
        ),
        json!([{ "a": 0, "b": 0, "c": [], "d": null }])
    );
    assert_eq!(rows(&graph, "UNWIND 5 AS x RETURN x"), json!([{ "x": 5 }]));
    assert_eq!(
        rows(
            &graph,
            "UNWIND [1, 1.0, '1', null, null] AS x RETURN DISTINCT x"
        ),
        json!([{ "x": 1 }, { "x": "1" }, { "x": null }])
    );
}

#[test]
fn a_sort_key_must_belong_to_the_group() {
    let graph = sample();
    for query in [
        "MATCH (n) RETURN n.name AS name, count(*) AS c ORDER BY n.rank",
        "MATCH (n) RETURN n.rank + 1 AS r, count(*) AS c ORDER BY n.rank + count(*)",
        "MATCH (n) RETURN n.name AS name, count(*) AS c ORDER BY max(n.rank)",
        "MATCH (n) RETURN n.name + count(*) AS x",
        "MATCH (n) RETURN DISTINCT n.name AS name ORDER BY n.rank",
    ] {
        assert_eq!(
            fails(&graph, query).code,
            "MalformedQueryException",
            "{query}"
        );
    }
    assert_eq!(
        rows(
            &graph,
            "MATCH (n:Record) RETURN n.name AS name, count(*) AS c ORDER BY n.name DESC LIMIT 1"
        ),
        json!([{ "name": "two", "c": 1 }])
    );
}

#[test]
fn null_follows_three_valued_logic() {
    for (expression, wanted) in [
        ("null = null", json!(null)),
        ("null <> 1", json!(null)),
        ("null IS NULL", json!(true)),
        ("NOT null", json!(null)),
        ("null AND false", json!(false)),
        ("null OR true", json!(true)),
        ("null XOR true", json!(null)),
        ("1 IN [2, null]", json!(null)),
        ("1 IN [1, null]", json!(true)),
        ("null IN []", json!(false)),
        ("[1, null] = [1, null]", json!(null)),
        ("[1, null] = [2, null]", json!(false)),
        ("1 < 'a'", json!(null)),
        ("1 = 'a'", json!(false)),
        ("all(x IN [1, null] WHERE x = 1)", json!(null)),
        ("any(x IN [1, null] WHERE x = 1)", json!(true)),
        ("none(x IN [] WHERE x = 1)", json!(true)),
        ("single(x IN [1, 1] WHERE x = 1)", json!(false)),
        ("CASE null WHEN null THEN 1 ELSE 2 END", json!(2)),
        ("coalesce(null, 3)", json!(3)),
        ("[x IN null | x]", json!(null)),
        ("size(null)", json!(null)),
        ("{a: null}.a", json!(null)),
    ] {
        assert_eq!(value(expression), wanted, "{expression}");
    }
}

#[test]
fn null_sorts_last_and_types_have_an_order() {
    let graph = ClusterGraph::default();
    let sorted = |direction: &str| {
        rows(
            &graph,
            &format!(
                "UNWIND [2, null, 'b', true, 1.5, 'a', [1]] AS x \
                 WITH x ORDER BY x {direction} RETURN collect(coalesce(x, 'none')) AS x"
            ),
        )[0]["x"]
            .clone()
    };
    let mut wanted = json!([[1], "a", "b", true, 1.5, 2, "none"]);
    assert_eq!(sorted("ASC"), wanted);
    wanted.as_array_mut().unwrap().reverse();
    assert_eq!(sorted("DESC"), wanted);
}

#[test]
fn numbers_and_texts_follow_neptune() {
    for (expression, wanted) in [
        ("7 / 2", json!(3)),
        ("-7 % 4", json!(-3)),
        ("7 / 2.0", json!(3.5)),
        ("toInteger(1e300)", json!(i64::MAX)),
        ("toInteger('-1e300')", json!(i64::MIN)),
        ("toInteger('12.9')", json!(12)),
        ("toInteger('x')", json!(null)),
        ("toInteger(' 7')", json!(null)),
        ("toInteger(true)", json!(1)),
        ("toBoolean(0)", json!(false)),
        ("toFloat('0.30000000000000004')", json!(0.30000000000000004)),
        ("9007199254740993 = 9007199254740992.0", json!(false)),
        ("9007199254740993 > 9007199254740992.0", json!(true)),
        ("1e308 * 10", json!("INF")),
        ("0.0 / 0.0", json!("NaN")),
        ("toString(1.0)", json!("1.0")),
        ("toString(1e10)", json!("1.0E10")),
        ("toString(0.00015)", json!("1.5E-4")),
        ("round(2.5)", json!(3.0)),
        ("substring('gr\u{fc}n', 2, 1)", json!("\u{fc}")),
        ("split('a,b', ',')", json!(["a", "b"])),
        ("join(['a', 'b'], '-')", json!("a-b")),
        ("left('abc', 2) + right('abc', 1)", json!("abc")),
        ("reverse([1, 2])", json!([2, 1])),
        ("[1, 2, 3][-1]", json!(3)),
        ("[1, 2, 3][1..]", json!([2, 3])),
        ("range(5, 1, -2)", json!([5, 3, 1])),
        ("reduce(s = 0, x IN [1, 2] | s + x)", json!(3)),
        (
            "datetime('2024-01-02T03:04')",
            json!("2024-01-02T03:04:00.000Z"),
        ),
        ("epochMillis(datetime('1970-01-01T00:00:01Z'))", json!(1000)),
        ("keys(removeKeyFromMap({a: 1, b: 2}, 'a'))", json!(["b"])),
    ] {
        assert_eq!(value(expression), wanted, "{expression}");
    }
}

#[test]
fn refusals_name_the_construct() {
    let graph = sample();
    for (query, name) in [
        ("CALL db.labels()", "CALL"),
        (
            "MATCH (n) CALL { WITH n RETURN 1 AS x } RETURN x",
            "CALL subquery",
        ),
        ("MATCH (n) FOREACH (x IN [1] | SET n.x = x)", "FOREACH"),
        ("LOAD CSV FROM 'x' AS row RETURN row", "LOAD CSV"),
        (
            "MATCH p = shortestPath((a)-[*]->(b)) RETURN p",
            "shortestPath",
        ),
        ("RETURN 2 ^ 3", "^"),
        ("RETURN 'a' =~ 'b'", "=~"),
        ("RETURN 'a' || 'b'", "||"),
        ("MATCH (n:A|B) RETURN n", "label expression"),
        ("MATCH (n)-[:!A]->() RETURN n", "type expression"),
        ("MATCH (n WHERE n.x = 1) RETURN n", "WHERE inside"),
        ("RETURN COUNT { (n) } AS x", "COUNT subquery"),
        (
            "MATCH (n) WHERE EXISTS { MATCH (n)-->() } RETURN n",
            "EXISTS subquery",
        ),
        ("MATCH (n) SET n[$key] = 1", "computed property key"),
        ("MATCH (n) RETURN n LIMIT toInteger(rand())", "LIMIT"),
        ("RETURN date('2024-01-01')", "date"),
        ("RETURN toStringOrNull(1)", "toStringOrNull"),
        ("RETURN reduce(s = 0, x IN [1] | s - x)", "reduce()"),
        ("EXPLAIN RETURN 1", "EXPLAIN"),
        ("CREATE (:A) RETURN 1 AS x UNION RETURN 2 AS x", "UNION"),
        ("CREATE INDEX FOR (n:A) ON (n.x)", "schema"),
        ("MATCH (n) RETURN n; MATCH (m) RETURN m", "one statement"),
        ("MATCH ()-[r]->(), ()-[r]->() RETURN r", "`r`"),
        (
            "MATCH (a {`~id`: 'a'}) RETURN a['name']",
            "computed property key",
        ),
    ] {
        let error = match run(&graph, query, json!({ "key": "x" })) {
            Ok(rows) => panic!("{query} answers {rows}"),
            Err(error) => error,
        };
        assert_eq!(error.code, "MalformedQueryException", "{query}: {error:?}");
        assert!(error.message.contains(name), "{query}: {error:?}");
    }
    for query in [
        "RETURN [1] < [2]",
        "MATCH (x)-[:LINKS*1..2 {weight: x.rank}]->(y) RETURN y",
    ] {
        assert_eq!(
            fails(&graph, query).code,
            "UnsupportedOperationException",
            "{query}"
        );
    }
}

#[test]
fn deep_queries_fail_or_run_but_never_crash() {
    let graph = ClusterGraph::default();
    let sum = vec!["1"; 20_000].join("+");
    let nested = format!("{}1{}", "(".repeat(5_000), ")".repeat(5_000));
    let lists = format!("{}{}", "[".repeat(5_000), "]".repeat(5_000));
    let path = format!("MATCH ({} RETURN 1", ")-->(".repeat(5_000) + ")");
    for query in [
        format!("RETURN {sum} AS x"),
        format!("RETURN {nested} AS x"),
        format!("RETURN {lists} AS x"),
        path,
    ] {
        let _ = run(&graph, &query, json!({}));
    }
}

#[test]
fn a_pattern_has_a_limited_length() {
    let graph = ClusterGraph::default();
    let hops = |count: usize| "-->()".repeat(count);
    rows(&graph, "CREATE (:Start)");
    let nodes = vec!["()"; 20_000].join(",");
    let nested = format!("{}1{}", "[()--() | ".repeat(20), "]".repeat(20));
    for query in [
        format!("MATCH {nodes} RETURN 1 AS v"),
        format!("MATCH (){} RETURN 1 AS v", hops(200)),
        format!("MERGE (){}", "-[:R]->()".repeat(20_000)),
        format!("MATCH (n) WHERE (n){} RETURN 1 AS v", hops(20_000)),
        format!("MATCH (n) WHERE exists((n){}) RETURN 1 AS v", hops(20_000)),
        format!("MATCH (n) RETURN [(n){} | 1] AS v", hops(20_000)),
        format!("MATCH (){} RETURN {nested} AS v", hops(180))
            .replace("RETURN", "WHERE 1 =")
            .replace("AS v", "RETURN 1 AS v"),
    ] {
        let error = fails(&graph, &query);
        assert!(
            error.message.contains("nodes and relationships"),
            "{error:?}"
        );
    }
    rows(&graph, &format!("CREATE (){}", "-[:R]->()".repeat(5_000)));
    let graph = ClusterGraph::default();
    let chain = "-[:R]->()".repeat(199);
    rows(&graph, &format!("CREATE (:Start), (){chain}"));
    let nodes = vec!["(:Start)"; 400].join(",");
    let siblings = vec!["size([(n)-->(m) | m])"; 300].join(",");
    for query in [
        format!("MATCH {nodes} RETURN 1 AS v"),
        format!("MATCH (){} RETURN 1 AS v LIMIT 1", hops(199)),
        format!("MATCH (n:Start) RETURN [{siblings}] AS v"),
    ] {
        assert_eq!(rows(&graph, &query).as_array().unwrap().len(), 1);
    }
}

#[test]
fn a_value_cannot_exhaust_the_process() {
    let graph = ClusterGraph::default();
    let wrapped = |clause: &str, times: usize| format!("WITH 1 AS x {} ", clause.repeat(times));
    let unwound: String = (0..5_000)
        .map(|i| format!("UNWIND [[x{i}]] AS x{} ", i + 1))
        .collect();
    let long = "WITH reduce(s = 'aaaaaaaaaa', x IN range(1, 19) | s + s) AS s ";
    let list = "range(1, 9000000)";
    for query in [
        wrapped("WITH [x] AS x ", 5_000) + "RETURN x",
        wrapped("WITH {a: x} AS x ", 5_000) + "RETURN x = x AS v",
        format!("WITH 1 AS x0 {unwound} RETURN DISTINCT x5000"),
        wrapped("WITH [x, x] AS x ", 50) + "RETURN DISTINCT x",
        wrapped("WITH {a: x, b: x} AS x ", 50) + "RETURN x, count(*) AS c",
        wrapped("WITH [x, x] AS y WITH collect(y) AS x ", 50) + "RETURN count(DISTINCT x) AS v",
        wrapped("WITH [y IN [x, x] | [y, y]] AS x ", 50) + "RETURN x = x AS v",
        "RETURN reduce(a = [0], x IN range(1, 4000) | a + [[last(a)]])".to_string(),
        format!("RETURN size([x IN range(1, 1000) | {list}]) AS v"),
        format!("RETURN size([{}]) AS v", vec![list; 200].join(",")),
        format!("UNWIND range(1, 1000) AS i WITH {list} AS r RETURN count(r) AS v"),
        format!("UNWIND range(1, 1000) AS i UNWIND [{list}] AS r RETURN count(r) AS v"),
        format!("UNWIND range(1, 1000) AS i RETURN size(collect({list})) AS v"),
        format!("UNWIND range(1, 1000) AS i WITH i ORDER BY {list} RETURN count(i) AS v"),
        format!("{long}UNWIND range(1, 1000) AS i WITH s + i AS t RETURN count(t) AS v"),
        format!("{long}UNWIND range(1, 1000) AS i CREATE (:X {{t: s + i}})"),
        format!("{long}WITH [x IN range(1, 1000) | s] AS l RETURN count(DISTINCT l) AS v"),
    ] {
        assert_eq!(
            fails(&graph, &query).code,
            "MemoryLimitExceededException",
            "{:.200}",
            query
        );
    }
    let shared = run(
        &graph,
        "UNWIND range(1, 1000) AS i WITH i, coalesce($ids, []) AS ids \
         RETURN count(DISTINCT size(ids)) AS v",
        json!({ "ids": vec![0; 100_000] }),
    );
    assert_eq!(shared.unwrap(), json!([{ "v": 1 }]));
    let released = "UNWIND range(1, 100) AS i WITH size(range(1, 500000)) AS n \
                    RETURN count(n) AS v";
    assert_eq!(rows(&graph, released), json!([{ "v": 100 }]));
}

#[test]
fn effects_tell_what_a_query_does() {
    let none = Effects::default();
    let writes = Effects {
        writes: true,
        deletes: false,
    };
    let deletes = Effects {
        writes: false,
        deletes: true,
    };
    let both = Effects {
        writes: true,
        deletes: true,
    };
    for (query, wanted) in [
        ("MATCH (n) RETURN n", none),
        ("CREATE (n)", writes),
        ("MERGE (n:A)", writes),
        ("MERGE (n:A) ON CREATE SET n.x = 1", both),
        ("MATCH (n) SET n.x = 1", both),
        ("MATCH (n) DELETE n", deletes),
        ("MATCH (n) REMOVE n.x", deletes),
    ] {
        assert_eq!(parse(query).unwrap().effects, wanted, "{query}");
    }
}

#[test]
fn parameters_reach_every_place() {
    let graph = sample();
    let found = run(
        &graph,
        "UNWIND $rows AS row MATCH (n:Record {`~id`: row.id}) \
         WHERE n.rank >= $least OR row.any \
         WITH n, row ORDER BY id(n) SKIP $skip LIMIT $limit \
         RETURN id(n) AS id, row.tags AS tags, [t IN row.tags WHERE t <> 'x' | t][0] AS tag",
        json!({
            "rows": [
                { "id": "a", "tags": ["x", "y"], "any": false },
                { "id": "b", "tags": ["z"], "any": false },
                { "id": "c", "tags": [], "any": true },
            ],
            "least": 1.5,
            "skip": 0,
            "limit": 2,
        }),
    )
    .unwrap();
    assert_eq!(
        found,
        json!([
            { "id": "b", "tags": ["z"], "tag": "z" },
            { "id": "c", "tags": [], "tag": null },
        ])
    );
    let error = fails(&graph, "MATCH (n:Missing {x: $gone}) RETURN n");
    assert_eq!(error.code, "MalformedQueryException");
    assert!(error.message.contains("gone"));
}
