//! Runs the openCypher Technology Compatibility Kit in `tests/tck`.
//!
//! `tests/tck/exceptions.txt` has the scenarios that do not pass, with the
//! reason and the text that the failure must have. A scenario that is not in
//! the list must pass, and one in the list must not. The published package has
//! no kit, so the test does nothing there.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use awsim_neptune::cypher::parse::parse;
use awsim_neptune::state::ClusterGraph;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Default)]
struct Step {
    text: String,
    body: String,
    table: Vec<Vec<String>>,
}

struct Scenario {
    name: String,
    steps: Vec<Step>,
}

#[test]
fn technology_compatibility_kit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/tck");
    if !root.exists() {
        return;
    }
    let exceptions = read_exceptions(&root);
    let mut files = Vec::new();
    collect_features(&root.join("features"), &mut files);
    files.sort();

    let mut used = BTreeSet::new();
    let mut problems = Vec::new();
    let (mut passed, mut excepted) = (0, 0);
    for file in files {
        let feature = file.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&file).unwrap();
        for scenario in read_scenarios(&text) {
            let number = scenario.name.split(']').next().unwrap_or_default();
            let key = format!("{feature} {number}]");
            let expected = exceptions.get(&key);
            match run_scenario(&scenario, &root) {
                Ok(()) => passed += 1,
                Err(problem) if expected.is_some_and(|texts| has_any(&problem, texts)) => {
                    excepted += 1;
                    used.insert(key);
                }
                Err(problem) => {
                    problems.push(format!("{feature} {}\n    {problem}", scenario.name));
                }
            }
        }
    }
    println!("{passed} scenarios pass, {excepted} have an exception");
    for key in exceptions.keys().filter(|key| !used.contains(*key)) {
        problems.push(format!("{key} passes, so its exception must go"));
    }
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

fn has_any(problem: &str, texts: &[String]) -> bool {
    texts.iter().any(|text| problem.contains(text))
}

/// Reads groups of `failure: <text>` and `- <Feature> [<number>]` lines. A
/// scenario outline can be in more than one group.
fn read_exceptions(root: &Path) -> BTreeMap<String, Vec<String>> {
    let mut exceptions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut failure = "";
    let text = std::fs::read_to_string(root.join("exceptions.txt")).unwrap_or_default();
    for line in text.lines() {
        if let Some(text) = line.strip_prefix("failure: ") {
            failure = text;
        } else if let Some(key) = line.strip_prefix("- ") {
            exceptions
                .entry(key.to_string())
                .or_default()
                .push(failure.to_string());
        }
    }
    exceptions
}

fn collect_features(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_features(&path, files);
        } else if path.extension().is_some_and(|kind| kind == "feature") {
            files.push(path);
        }
    }
}

fn read_scenarios(text: &str) -> Vec<Scenario> {
    let mut scenarios: Vec<Scenario> = Vec::new();
    let mut background: Vec<Step> = Vec::new();
    let mut examples: Vec<(usize, Vec<Vec<String>>)> = Vec::new();
    let (mut in_background, mut in_examples, mut in_body) = (false, false, false);
    for line in text.lines() {
        let trimmed = line.trim();
        let steps = if in_background {
            &mut background
        } else if let Some(scenario) = scenarios.last_mut() {
            &mut scenario.steps
        } else {
            &mut background
        };
        if trimmed == "\"\"\"" {
            in_body = !in_body;
        } else if in_body {
            let step = steps.last_mut().unwrap();
            step.body.push_str(trimmed);
            step.body.push('\n');
        } else if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('@') {
        } else if trimmed.starts_with("Background:") {
            in_background = true;
        } else if let Some(name) = trimmed
            .strip_prefix("Scenario Outline:")
            .or_else(|| trimmed.strip_prefix("Scenario:"))
        {
            in_background = false;
            in_examples = false;
            scenarios.push(Scenario {
                name: name.trim().to_string(),
                steps: background.clone(),
            });
        } else if trimmed.starts_with("Examples:") {
            in_examples = true;
            examples.push((scenarios.len() - 1, Vec::new()));
        } else if trimmed.starts_with('|') {
            let row = read_row(trimmed);
            if in_examples {
                examples.last_mut().unwrap().1.push(row);
            } else {
                steps.last_mut().unwrap().table.push(row);
            }
        } else if let Some((word, rest)) = trimmed.split_once(' ')
            && ["Given", "And", "When", "Then", "But"].contains(&word)
        {
            steps.push(Step {
                text: rest.to_string(),
                ..Step::default()
            });
        }
    }
    let outlines: BTreeSet<usize> = examples.iter().map(|(index, _)| *index).collect();
    let mut expanded = Vec::new();
    for (index, scenario) in scenarios.into_iter().enumerate() {
        if !outlines.contains(&index) {
            expanded.push(scenario);
            continue;
        }
        for (_, rows) in examples.iter().filter(|(outline, _)| *outline == index) {
            for values in &rows[1..] {
                let fill = |text: &str| {
                    rows[0]
                        .iter()
                        .zip(values)
                        .fold(text.to_string(), |text, (name, value)| {
                            text.replace(&format!("<{name}>"), value)
                        })
                };
                expanded.push(Scenario {
                    name: format!("{} {values:?}", scenario.name),
                    steps: scenario
                        .steps
                        .iter()
                        .map(|step| Step {
                            text: fill(&step.text),
                            body: fill(&step.body),
                            table: step
                                .table
                                .iter()
                                .map(|row| row.iter().map(|cell| fill(cell)).collect())
                                .collect(),
                        })
                        .collect(),
                });
            }
        }
    }
    expanded
}

fn read_row(line: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut chars = line.trim().trim_start_matches('|').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if matches!(chars.peek(), Some('|' | '\\')) => {
                cells.last_mut().unwrap().extend(chars.next());
            }
            '|' => cells.push(String::new()),
            _ => cells.last_mut().unwrap().push(c),
        }
    }
    cells.pop();
    cells.iter().map(|cell| cell.trim().to_string()).collect()
}

fn query(
    graph: &ClusterGraph,
    text: &str,
    parameters: &Map<String, Value>,
) -> Result<Vec<Value>, String> {
    let answer = parse(text)
        .and_then(|query| graph.run(&query, parameters, Duration::from_secs(60)))
        .map_err(|error| format!("{}: {}", error.code, error.message))?;
    let answer: Value = serde_json::from_str(&answer).map_err(|error| error.to_string())?;
    Ok(answer["results"].as_array().unwrap().clone())
}

fn run_scenario(scenario: &Scenario, root: &Path) -> Result<(), String> {
    let graph = ClusterGraph::default();
    let mut parameters = Map::new();
    let mut result = Ok(Vec::new());
    let mut effects = BTreeMap::new();
    for step in &scenario.steps {
        let text = step.text.trim_end_matches(':');
        if text == "an empty graph" || text == "any graph" {
        } else if let Some(name) = text
            .strip_prefix("the ")
            .and_then(|text| text.strip_suffix(" graph"))
        {
            let file = root.join("graphs").join(format!("{name}.cypher"));
            query(&graph, &std::fs::read_to_string(file).unwrap(), &parameters)?;
        } else if text == "having executed" {
            query(&graph, &step.body, &parameters)
                .map_err(|error| format!("the setup fails: {error}"))?;
        } else if text == "parameters are" {
            for row in &step.table {
                parameters.insert(row[0].clone(), Expected::read(&row[1]).to_parameter());
            }
        } else if text == "executing query" || text == "executing control query" {
            let before = contents(&graph)?;
            result = query(&graph, &step.body, &parameters);
            effects = changes(&before, &contents(&graph)?);
        } else if text == "no side effects" {
            if !effects.is_empty() {
                return Err(format!("side effects: {effects:?}"));
            }
        } else if text == "the side effects should be" {
            let wanted: BTreeMap<String, usize> = step
                .table
                .iter()
                .map(|row| (row[0].clone(), row[1].parse().unwrap()))
                .collect();
            if wanted != effects {
                return Err(format!("side effects: {effects:?} instead of {wanted:?}"));
            }
        } else if text == "the result should be empty" {
            let rows = result.as_ref().map_err(Clone::clone)?;
            if !rows.is_empty() {
                return Err(format!("not empty: {rows:?}"));
            }
        } else if text.starts_with("the result should be") {
            let rows = result.as_ref().map_err(Clone::clone)?;
            compare(rows, &step.table, text)?;
        } else if text.contains("should be raised at") {
            if let Ok(rows) = &result {
                return Err(format!("no error, but {} rows", rows.len()));
            }
        } else {
            return Err(format!("unknown step: {text}"));
        }
    }
    Ok(())
}

fn compare(rows: &[Value], table: &[Vec<String>], text: &str) -> Result<(), String> {
    let any_list_order = text.contains("ignoring element order for lists");
    let names = &table[0];
    let mut found = Vec::new();
    for row in rows {
        let row = row.as_object().unwrap();
        if row.len() != names.len() {
            return Err(format!("columns {:?} instead of {names:?}", row.keys()));
        }
        let mut cells = Vec::new();
        for (column, name) in names.iter().enumerate() {
            let has_path = table[1..].iter().any(|row| row[column].contains("<("));
            let name = name.replace('`', "");
            let value = row
                .iter()
                .find(|(key, _)| key.replace('`', "") == name)
                .map(|(_, value)| value)
                .ok_or_else(|| format!("no column {name} in {:?}", row.keys()))?;
            let shown = show(value, any_list_order);
            cells.push(if has_path {
                shown
            } else {
                shown.replace("]->", "]").replace("]<-", "]")
            });
        }
        found.push(cells.join(" | "));
    }
    let mut wanted: Vec<String> = table[1..]
        .iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .map(|cell| Expected::read(cell).show(any_list_order))
                .collect();
            cells.join(" | ")
        })
        .collect();
    if !text.contains("in order") {
        found.sort();
        wanted.sort();
    }
    if found != wanted {
        return Err(format!("rows {found:?} instead of {wanted:?}"));
    }
    Ok(())
}

type Contents = BTreeMap<&'static str, BTreeSet<String>>;

fn contents(graph: &ClusterGraph) -> Result<Contents, String> {
    let mut contents = Contents::new();
    let nodes = query(graph, "MATCH (n) RETURN n AS entity", &Map::new())?;
    let rels = query(graph, "MATCH ()-[r]->() RETURN r AS entity", &Map::new())?;
    for (kind, rows) in [("nodes", nodes), ("relationships", rels)] {
        for row in rows {
            let entity = &row["entity"];
            let id = entity["~id"].to_string();
            for label in entity["~labels"].as_array().into_iter().flatten() {
                if label != "vertex" {
                    contents
                        .entry("labels")
                        .or_default()
                        .insert(label.to_string());
                }
            }
            for (name, value) in entity["~properties"].as_object().unwrap() {
                contents
                    .entry("properties")
                    .or_default()
                    .insert(format!("{id} {name} {value}"));
            }
            contents.entry(kind).or_default().insert(id);
        }
    }
    Ok(contents)
}

fn changes(before: &Contents, after: &Contents) -> BTreeMap<String, usize> {
    let none = BTreeSet::new();
    let mut changes = BTreeMap::new();
    for kind in ["nodes", "relationships", "labels", "properties"] {
        let before = before.get(kind).unwrap_or(&none);
        let after = after.get(kind).unwrap_or(&none);
        for (sign, count) in [
            ('+', after.difference(before).count()),
            ('-', before.difference(after).count()),
        ] {
            if count > 0 {
                changes.insert(format!("{sign}{kind}"), count);
            }
        }
    }
    changes
}

/// Writes a result in the notation of the kit, with sorted keys and labels.
fn show(value: &Value, any_list_order: bool) -> String {
    match value {
        Value::Number(number) if number.is_f64() => format!("{:?}", number.as_f64().unwrap() + 0.0),
        Value::Array(items) => {
            let mut shown = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let before = index
                    .checked_sub(1)
                    .map(|index| &items[index])
                    .filter(|before| before["~entityType"] == "node")
                    .map(|before| &before["~id"]);
                let mut text = show(item, any_list_order);
                if item["~entityType"] == "relationship" && before.is_some() {
                    text.push_str(if before == Some(&item["~start"]) {
                        "->"
                    } else {
                        "<-"
                    });
                }
                shown.push(text);
            }
            if any_list_order {
                shown.sort();
            }
            format!("[{}]", shown.join(", "))
        }
        Value::Object(entries) => match value["~entityType"].as_str() {
            Some("node") => {
                let mut labels: Vec<&str> = value["~labels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|label| *label != "vertex")
                    .collect();
                labels.sort_unstable();
                show_node(&labels, &show(&value["~properties"], any_list_order))
            }
            Some(_) => format!(
                "[:{} {}]",
                value["~type"].as_str().unwrap(),
                show(&value["~properties"], any_list_order)
            ),
            None => show_map(
                entries
                    .iter()
                    .map(|(key, value)| (key.as_str(), show(value, any_list_order))),
            ),
        },
        other => other.to_string(),
    }
}

fn show_node(labels: &[&str], properties: &str) -> String {
    let mut text = String::from("(");
    for label in labels {
        write!(text, ":{label}").unwrap();
    }
    format!("{text} {properties})")
}

fn show_map<'a>(entries: impl Iterator<Item = (&'a str, String)>) -> String {
    let entries: BTreeMap<&str, String> = entries.collect();
    let entries: Vec<String> = entries
        .into_iter()
        .map(|(key, value)| format!("{key}: {value}"))
        .collect();
    format!("{{{}}}", entries.join(", "))
}

/// A value in the notation of the kit.
enum Expected {
    Json(Value),
    List(Vec<Expected>),
    Map(BTreeMap<String, Expected>),
    Node(Vec<String>, BTreeMap<String, Expected>),
    Rel(String, BTreeMap<String, Expected>, &'static str),
}

impl Expected {
    fn read(text: &str) -> Self {
        let mut reader = Reader { rest: text };
        let value = reader.value();
        assert!(reader.rest.trim().is_empty(), "cannot read `{text}`");
        value
    }

    fn to_parameter(&self) -> Value {
        match self {
            Expected::Json(value) => value.clone(),
            Expected::List(items) => items.iter().map(Expected::to_parameter).collect(),
            Expected::Map(entries) => entries
                .iter()
                .map(|(key, value)| (key.clone(), value.to_parameter()))
                .collect::<Map<_, _>>()
                .into(),
            Expected::Node(..) | Expected::Rel(..) => panic!("not a parameter"),
        }
    }

    fn show(&self, any_list_order: bool) -> String {
        let map = |entries: &BTreeMap<String, Expected>| {
            show_map(
                entries
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.show(any_list_order))),
            )
        };
        match self {
            Expected::Json(value) => show(value, any_list_order),
            Expected::List(items) => {
                let mut shown: Vec<String> =
                    items.iter().map(|item| item.show(any_list_order)).collect();
                if any_list_order {
                    shown.sort();
                }
                format!("[{}]", shown.join(", "))
            }
            Expected::Map(entries) => map(entries),
            Expected::Node(labels, properties) => {
                let mut labels: Vec<&str> = labels.iter().map(String::as_str).collect();
                labels.sort_unstable();
                show_node(&labels, &map(properties))
            }
            Expected::Rel(kind, properties, arrow) => {
                format!("[:{kind} {}]{arrow}", map(properties))
            }
        }
    }
}

struct Reader<'t> {
    rest: &'t str,
}

impl<'t> Reader<'t> {
    fn take(&mut self, token: &str) -> bool {
        self.rest = self.rest.trim_start();
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn word(&mut self) -> &'t str {
        self.rest = self.rest.trim_start();
        let end = self
            .rest
            .find(|c: char| !(c.is_alphanumeric() || "_.+-".contains(c)))
            .unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        word
    }

    fn value(&mut self) -> Expected {
        if self.take("<") {
            return self.path();
        }
        if self.rest.trim_start().starts_with('(') {
            return self.node();
        }
        if self.rest.trim_start().starts_with("[:") {
            return self.rel("");
        }
        if self.take("[") {
            let mut items = Vec::new();
            while !self.take("]") {
                items.push(self.value());
                self.take(",");
            }
            return Expected::List(items);
        }
        if self.rest.trim_start().starts_with('{') {
            return Expected::Map(self.map());
        }
        if self.take("'") {
            return Expected::Json(self.text().into());
        }
        let word = self.word();
        Expected::Json(match word {
            "null" => Value::Null,
            "true" => true.into(),
            "false" => false.into(),
            "NaN" => "NaN".into(),
            "Inf" => "INF".into(),
            "-Inf" => "-INF".into(),
            _ => match word.parse::<i64>() {
                Ok(number) => number.into(),
                Err(_) => word
                    .parse::<f64>()
                    .unwrap_or_else(|_| panic!("cannot read `{word}`{}", self.rest))
                    .into(),
            },
        })
    }

    fn text(&mut self) -> String {
        let mut text = String::new();
        let mut chars = self.rest.char_indices();
        while let Some((index, c)) = chars.next() {
            match c {
                '\'' => {
                    self.rest = &self.rest[index + 1..];
                    return text;
                }
                '\\' => text.extend(chars.next().map(|(_, c)| if c == 'n' { '\n' } else { c })),
                _ => text.push(c),
            }
        }
        panic!("text without an end");
    }

    fn map(&mut self) -> BTreeMap<String, Expected> {
        let mut entries = BTreeMap::new();
        if self.take("{") {
            while !self.take("}") {
                let key = self.word().to_string();
                assert!(self.take(":"));
                entries.insert(key, self.value());
                self.take(",");
            }
        }
        entries
    }

    fn node(&mut self) -> Expected {
        assert!(self.take("("));
        let mut labels = Vec::new();
        while self.take(":") {
            labels.push(self.word().to_string());
        }
        let properties = self.map();
        assert!(self.take(")"));
        Expected::Node(labels, properties)
    }

    fn rel(&mut self, arrow: &'static str) -> Expected {
        assert!(self.take("[:"));
        let kind = self.word().to_string();
        let properties = self.map();
        assert!(self.take("]"));
        Expected::Rel(kind, properties, arrow)
    }

    fn path(&mut self) -> Expected {
        let mut elements = vec![self.node()];
        while !self.take(">") {
            let left = self.take("<-");
            assert!(left || self.take("-"));
            elements.push(self.rel(if left { "<-" } else { "->" }));
            assert!(if left {
                self.take("-")
            } else {
                self.take("->")
            });
            elements.push(self.node());
        }
        Expected::List(elements)
    }
}
