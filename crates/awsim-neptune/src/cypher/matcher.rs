use std::ops::ControlFlow;

use super::ast::{Comparison, Direction, Expr, HIDDEN, Name, PathPattern};
use super::eval::{Context, ID_PROPERTY, Scope};
use super::value::{Path, Value};
use crate::errors::{QueryError, QueryResult};
use crate::graph::Graph;

/// Called for each match. `Break` ends the search.
pub type Emit<'e> = &'e mut dyn FnMut(&Scope<'_>) -> QueryResult<ControlFlow<()>>;

/// Finds the places of a graph where a set of path patterns fits.
///
/// Every variable and every pattern element without a variable has a slot.
/// The search fills one slot after the other: it always takes the element
/// with the fewest candidates next, and tests a condition as soon as the
/// slots that the condition reads are filled.
pub struct Matcher<'q> {
    slots: Vec<Name>,
    nodes: Vec<NodeStep<'q>>,
    rels: Vec<RelStep<'q>>,
    paths: Vec<PathStep>,
    conditions: Vec<Condition<'q>>,
    anchors: Vec<Anchor<'q>>,
}

struct NodeStep<'q> {
    slot: usize,
    labels: Vec<&'q Name>,
}

struct RelStep<'q> {
    slot: usize,
    from: usize,
    to: usize,
    direction: Direction,
    types: &'q [Name],
    range: Option<(usize, usize)>,
    /// Filters of a variable length relationship, for each hop.
    hop_properties: &'q [(Name, Expr)],
}

struct PathStep {
    slot: usize,
    start: usize,
    rels: Vec<usize>,
}

enum Test<'q> {
    Holds(&'q Expr),
    PropertyEquals(usize, &'q Name, &'q Expr),
}

struct Condition<'q> {
    test: Test<'q>,
    needs: Vec<usize>,
}

/// A condition that names the ids that a slot can have.
struct Anchor<'q> {
    slot: usize,
    ids: &'q Expr,
    needs: Vec<usize>,
}

enum Step {
    Node(usize),
    Rel(usize),
}

impl<'q> Matcher<'q> {
    /// Prepares the search. `filter` has the conditions of `WHERE`.
    pub fn new(paths: &'q [PathPattern], filter: &'q [Expr]) -> Self {
        let mut matcher = Self {
            slots: Vec::new(),
            nodes: Vec::new(),
            rels: Vec::new(),
            paths: Vec::new(),
            conditions: Vec::new(),
            anchors: Vec::new(),
        };
        for path in paths {
            matcher.add_path(path);
        }
        for path in paths {
            for node in &path.nodes {
                matcher.add_properties(&node.variable, &node.properties);
            }
            for rel in path.rels.iter().filter(|rel| rel.range.is_none()) {
                matcher.add_properties(&rel.variable, &rel.properties);
            }
        }
        for expr in filter {
            let needs = matcher.needs(expr);
            matcher.conditions.push(Condition {
                test: Test::Holds(expr),
                needs,
            });
            if let Some((variable, ids)) = id_condition(expr)
                && let Some(slot) = matcher.find(variable)
            {
                matcher.add_anchor(slot, ids);
            }
        }
        matcher
    }

    /// The variables that the patterns name.
    pub fn variables(&self) -> impl Iterator<Item = &Name> {
        self.slots.iter().filter(|name| !name.starts_with(HIDDEN))
    }

    /// Calls `emit` for each match. A variable that `scope` has already must
    /// keep its value.
    pub fn run(&self, context: Context<'_>, scope: &Scope<'_>, emit: Emit<'_>) -> QueryResult<()> {
        let mut search = Search {
            matcher: self,
            context,
            scope,
            emit,
            values: vec![Value::Null; self.slots.len()],
            bound: vec![false; self.slots.len()],
            solved: vec![false; self.rels.len()],
            used: Vec::new(),
        };
        if search.bind_known()? {
            let _ = search.solve()?;
        }
        Ok(())
    }

    fn add_path(&mut self, path: &'q PathPattern) {
        let nodes: Vec<usize> = path
            .nodes
            .iter()
            .map(|node| {
                let slot = self.slot(&node.variable);
                let index = self
                    .nodes
                    .iter()
                    .position(|known| known.slot == slot)
                    .unwrap_or_else(|| {
                        self.nodes.push(NodeStep {
                            slot,
                            labels: Vec::new(),
                        });
                        self.nodes.len() - 1
                    });
                self.nodes[index].labels.extend(&node.labels);
                index
            })
            .collect();
        let first = self.rels.len();
        for (index, rel) in path.rels.iter().enumerate() {
            let slot = self.slot(&rel.variable);
            self.rels.push(RelStep {
                slot,
                from: nodes[index],
                to: nodes[index + 1],
                direction: rel.direction,
                types: &rel.types,
                range: rel.range,
                hop_properties: &rel.properties,
            });
        }
        if let Some(variable) = &path.variable {
            let slot = self.slot(variable);
            self.paths.push(PathStep {
                slot,
                start: nodes[0],
                rels: (first..self.rels.len()).collect(),
            });
        }
    }

    fn add_properties(&mut self, variable: &'q Name, properties: &'q [(Name, Expr)]) {
        let slot = self.slot(variable);
        for (name, value) in properties {
            let mut needs = self.needs(value);
            needs.push(slot);
            self.conditions.push(Condition {
                test: Test::PropertyEquals(slot, name, value),
                needs,
            });
            if **name == *ID_PROPERTY {
                self.add_anchor(slot, value);
            }
        }
    }

    fn add_anchor(&mut self, slot: usize, ids: &'q Expr) {
        let needs = self.needs(ids);
        if !needs.contains(&slot) {
            self.anchors.push(Anchor { slot, ids, needs });
        }
    }

    fn slot(&mut self, name: &Name) -> usize {
        self.find(name).unwrap_or_else(|| {
            self.slots.push(name.clone());
            self.slots.len() - 1
        })
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.slots.iter().position(|slot| **slot == *name)
    }

    fn needs(&self, expr: &Expr) -> Vec<usize> {
        let mut needs = Vec::new();
        expr.free_variables(&mut |name| needs.extend(self.find(name)));
        needs
    }
}

/// Reads `id(x) = value`, `value = id(x)` and `id(x) IN values`.
fn id_condition(expr: &Expr) -> Option<(&Name, &Expr)> {
    match expr {
        Expr::Compare(left, rest) => match rest.as_slice() {
            [(Comparison::Equal, right)] => id_of(left)
                .map(|variable| (variable, right))
                .or_else(|| id_of(right).map(|variable| (variable, &**left))),
            _ => None,
        },
        Expr::In(item, list) => id_of(item).map(|variable| (variable, &**list)),
        _ => None,
    }
}

fn id_of(expr: &Expr) -> Option<&Name> {
    let base = match expr {
        Expr::Property(base, name) if **name == *ID_PROPERTY => &**base,
        Expr::Call(function, arguments) if function.name == "id" => arguments.first()?,
        _ => return None,
    };
    match base {
        Expr::Variable(name) => Some(name),
        _ => None,
    }
}

struct Search<'m, 'q, 'g, 's, 'e> {
    matcher: &'m Matcher<'q>,
    context: Context<'g>,
    scope: &'s Scope<'s>,
    emit: Emit<'e>,
    values: Vec<Value>,
    bound: Vec<bool>,
    solved: Vec<bool>,
    /// Relationships of the match so far. None may be used twice.
    used: Vec<u64>,
}

impl<'q, 'g> Search<'_, 'q, 'g, '_, '_> {
    /// Fills the slots of the variables that exist already, and tests the
    /// conditions that need no other slot.
    fn bind_known(&mut self) -> QueryResult<bool> {
        for slot in 0..self.matcher.slots.len() {
            let Some(value) = self.scope.get(&self.matcher.slots[slot]) else {
                continue;
            };
            let value = value.clone();
            if value == Value::Null {
                return Ok(false);
            }
            self.values[slot] = value;
            self.bound[slot] = true;
        }
        for node in &self.matcher.nodes {
            if !self.bound[node.slot] {
                continue;
            }
            let Value::Node(key) = self.values[node.slot] else {
                return Err(self.not_a("Node", node.slot));
            };
            if !self.context.graph.has_node(key) || !self.has_labels(node, key) {
                return Ok(false);
            }
        }
        for rel in &self.matcher.rels {
            if self.bound[rel.slot] && !matches!(self.values[rel.slot], Value::Rel(_)) {
                return Err(self.not_a("Relationship", rel.slot));
            }
        }
        self.conditions_hold(None)
    }

    fn not_a(&self, kind: &str, slot: usize) -> QueryError {
        QueryError::bad_request(format!(
            "Type mismatch: `{}` expected a {kind} but was {}",
            self.matcher.slots[slot],
            self.values[slot].type_name()
        ))
    }

    fn solve(&mut self) -> QueryResult<ControlFlow<()>> {
        self.context.run.tick()?;
        match self.next_step()? {
            Some(Step::Node(index)) => self.scan(index),
            Some(Step::Rel(index)) => self.expand(index),
            None => self.finish(),
        }
    }

    /// The open element with the fewest candidates.
    fn next_step(&self) -> QueryResult<Option<Step>> {
        let graph = self.context.graph;
        let mut best: Option<(usize, Step)> = None;
        let mut consider = |cost: usize, step: Step| {
            if best.as_ref().is_none_or(|(lowest, _)| cost < *lowest) {
                best = Some((cost, step));
            }
        };
        for (index, rel) in self.matcher.rels.iter().enumerate() {
            if self.solved[index] {
                continue;
            }
            if self.bound[rel.slot] {
                consider(0, Step::Rel(index));
            } else if let Some(ids) = self.anchor_ids(rel.slot)? {
                consider(ids.len(), Step::Rel(index));
            } else {
                let degree = [rel.from, rel.to]
                    .into_iter()
                    .filter_map(|end| self.node_key(end))
                    .map(|key| degree(graph, key))
                    .min();
                if let Some(degree) = degree {
                    consider(degree + usize::from(rel.range.is_some()), Step::Rel(index));
                }
            }
        }
        for (index, node) in self.matcher.nodes.iter().enumerate() {
            if self.bound[node.slot] {
                continue;
            }
            let candidates = match self.anchor_ids(node.slot)? {
                Some(ids) => ids.len(),
                None => node
                    .labels
                    .iter()
                    .map(|label| graph.nodes_with_label(label).map_or(0, |keys| keys.len()))
                    .min()
                    .unwrap_or_else(|| graph.node_count()),
            };
            consider(candidates, Step::Node(index));
        }
        Ok(best.map(|(_, step)| step))
    }

    /// The ids that a condition allows for the slot, when one does.
    fn anchor_ids(&self, slot: usize) -> QueryResult<Option<Vec<Value>>> {
        let anchor = self.matcher.anchors.iter().find(|anchor| {
            anchor.slot == slot && anchor.needs.iter().all(|needed| self.bound[*needed])
        });
        let Some(anchor) = anchor else {
            return Ok(None);
        };
        let ids = self.context.eval(anchor.ids, &self.local_scope())?;
        Ok(Some(match ids {
            Value::List(ids) => {
                let mut unique: Vec<Value> = Vec::with_capacity(ids.len());
                let mut seen = std::collections::HashSet::new();
                for id in ids.iter() {
                    if let Value::Str(text) = id
                        && seen.insert(text.clone())
                    {
                        unique.push(id.clone());
                    }
                }
                unique
            }
            id => vec![id],
        }))
    }

    fn scan(&mut self, index: usize) -> QueryResult<ControlFlow<()>> {
        let graph = self.context.graph;
        let node = &self.matcher.nodes[index];
        if let Some(ids) = self.anchor_ids(node.slot)? {
            for id in &ids {
                if let Value::Str(id) = id
                    && let Some(key) = graph.node_by_id(id)
                    && self.try_node(index, key)?.is_break()
                {
                    return Ok(ControlFlow::Break(()));
                }
            }
            return Ok(ControlFlow::Continue(()));
        }
        let smallest = node
            .labels
            .iter()
            .map(|label| graph.nodes_with_label(label))
            .min_by_key(|keys| keys.map_or(0, |keys| keys.len()));
        match smallest {
            Some(None) => {}
            Some(Some(keys)) => {
                for key in keys {
                    if self.try_node(index, *key)?.is_break() {
                        return Ok(ControlFlow::Break(()));
                    }
                }
            }
            None => {
                for key in graph.node_keys() {
                    if self.try_node(index, key)?.is_break() {
                        return Ok(ControlFlow::Break(()));
                    }
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn try_node(&mut self, index: usize, key: u64) -> QueryResult<ControlFlow<()>> {
        self.context.run.tick()?;
        let Some(added) = self.bind_node(index, key)? else {
            return Ok(ControlFlow::Continue(()));
        };
        let flow = self.solve()?;
        self.release(added);
        Ok(flow)
    }

    fn expand(&mut self, index: usize) -> QueryResult<ControlFlow<()>> {
        let graph = self.context.graph;
        let rel = &self.matcher.rels[index];
        self.solved[index] = true;
        let flow = if rel.range.is_some() {
            self.expand_variable_length(index)
        } else if let Value::Rel(key) = self.values[rel.slot] {
            self.try_directions(index, key)
        } else if let Some(ids) = self.anchor_ids(rel.slot)? {
            let mut flow = ControlFlow::Continue(());
            for id in &ids {
                if let Value::Str(id) = id
                    && let Some(key) = graph.rel_by_id(id)
                {
                    flow = self.try_directions(index, key)?;
                    if flow.is_break() {
                        break;
                    }
                }
            }
            Ok(flow)
        } else {
            self.expand_from_end(index)
        };
        self.solved[index] = false;
        flow
    }

    /// Walks the relationships of the end that has fewer of them.
    fn expand_from_end(&mut self, index: usize) -> QueryResult<ControlFlow<()>> {
        let graph = self.context.graph;
        let rel = &self.matcher.rels[index];
        let forward = match (self.node_key(rel.from), self.node_key(rel.to)) {
            (Some(from), Some(to)) => degree(graph, from) <= degree(graph, to),
            (from, _) => from.is_some(),
        };
        let start = if forward { rel.from } else { rel.to };
        let Some(start) = self.node_key(start) else {
            return Ok(ControlFlow::Continue(()));
        };
        for (key, other) in hops(graph, start, rel.direction, forward) {
            let (from, to) = if forward {
                (start, other)
            } else {
                (other, start)
            };
            if self.try_rel(index, key, from, to)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Tries a known relationship in each direction that the pattern allows.
    fn try_directions(&mut self, index: usize, key: u64) -> QueryResult<ControlFlow<()>> {
        let Some(rel) = self.context.graph.rel(key) else {
            return Ok(ControlFlow::Continue(()));
        };
        if !self.context.graph.has_rel(key) {
            return Ok(ControlFlow::Continue(()));
        }
        let direction = self.matcher.rels[index].direction;
        if direction != Direction::Incoming
            && self.try_rel(index, key, rel.start, rel.end)?.is_break()
        {
            return Ok(ControlFlow::Break(()));
        }
        if direction == Direction::Incoming
            || (direction == Direction::Either && rel.start != rel.end)
        {
            return self.try_rel(index, key, rel.end, rel.start);
        }
        Ok(ControlFlow::Continue(()))
    }

    fn try_rel(
        &mut self,
        index: usize,
        key: u64,
        from: u64,
        to: u64,
    ) -> QueryResult<ControlFlow<()>> {
        self.context.run.tick()?;
        let step = &self.matcher.rels[index];
        if self.used.contains(&key) || !self.has_type(step, key) {
            return Ok(ControlFlow::Continue(()));
        }
        self.used.push(key);
        let flow = self.try_ends(index, from, to, Value::Rel(key));
        self.used.pop();
        flow
    }

    fn try_ends(
        &mut self,
        index: usize,
        from: u64,
        to: u64,
        value: Value,
    ) -> QueryResult<ControlFlow<()>> {
        let step = &self.matcher.rels[index];
        let mut flow = ControlFlow::Continue(());
        if let Some(added_from) = self.bind_node(step.from, from)? {
            if let Some(added_to) = self.bind_node(step.to, to)? {
                if self.bound[step.slot] {
                    flow = self.solve()?;
                } else if self.bind(step.slot, value)? {
                    flow = self.solve()?;
                    self.release(Some(step.slot));
                }
                self.release(added_to);
            }
            self.release(added_from);
        }
        Ok(flow)
    }

    fn expand_variable_length(&mut self, index: usize) -> QueryResult<ControlFlow<()>> {
        let graph = self.context.graph;
        let step = &self.matcher.rels[index];
        let (shortest, longest) = step.range.unwrap_or((1, 1));
        let forward = self.node_key(step.from).is_some();
        let start = if forward { step.from } else { step.to };
        let Some(start) = self.node_key(start) else {
            return Ok(ControlFlow::Continue(()));
        };
        let mut wanted = Vec::with_capacity(step.hop_properties.len());
        for (name, value) in step.hop_properties {
            wanted.push((name, self.context.eval(value, self.scope)?));
        }
        let base = self.used.len();
        let mut open = vec![(start, None)];
        while let Some((node, pending)) = open.last_mut() {
            let hops = match pending {
                Some(hops) => hops,
                None => {
                    let node = *node;
                    let length = self.used.len() - base;
                    if length >= shortest {
                        let mut trail: Vec<Value> = self.used[base..]
                            .iter()
                            .map(|key| Value::Rel(*key))
                            .collect();
                        let (from, to) = if forward {
                            (start, node)
                        } else {
                            trail.reverse();
                            (node, start)
                        };
                        if self
                            .try_ends(index, from, to, Value::list(trail))?
                            .is_break()
                        {
                            self.used.truncate(base);
                            return Ok(ControlFlow::Break(()));
                        }
                    }
                    let next = if length < longest {
                        hops(graph, node, step.direction, forward)
                    } else {
                        Vec::new()
                    };
                    let last = open.len() - 1;
                    open[last].1.insert(next.into_iter())
                }
            };
            let Some((key, other)) = hops.next() else {
                open.pop();
                if !open.is_empty() {
                    self.used.pop();
                }
                continue;
            };
            self.context.run.tick()?;
            if self.used.contains(&key) || !self.has_type(step, key) {
                continue;
            }
            let mut fits = true;
            for (name, value) in &wanted {
                let found = self.context.property(&Value::Rel(key), name)?;
                fits &= found.equals(value) == Some(true);
            }
            if fits {
                self.used.push(key);
                open.push((other, None));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn finish(&mut self) -> QueryResult<ControlFlow<()>> {
        let mut added = Vec::new();
        let mut fits = true;
        for path in &self.matcher.paths {
            if fits && !self.bound[path.slot] {
                let value = self.build_path(path);
                fits = self.bind(path.slot, value)?;
                added.extend(fits.then_some(path.slot));
            }
        }
        let flow = if fits {
            let scope = Scope::row(&self.matcher.slots, &self.values).within(self.scope);
            (self.emit)(&scope)?
        } else {
            ControlFlow::Continue(())
        };
        for slot in added {
            self.release(Some(slot));
        }
        Ok(flow)
    }

    fn build_path(&self, step: &PathStep) -> Value {
        let mut nodes: Vec<u64> = self.node_key(step.start).into_iter().collect();
        let mut rels = Vec::new();
        for index in &step.rels {
            let hops = match &self.values[self.matcher.rels[*index].slot] {
                Value::List(hops) => hops.to_vec(),
                single => vec![single.clone()],
            };
            for hop in hops {
                if let Value::Rel(key) = hop
                    && let Some(rel) = self.context.graph.rel(key)
                {
                    let from_start = nodes.last() == Some(&rel.start);
                    nodes.push(if from_start { rel.end } else { rel.start });
                    rels.push(key);
                }
            }
        }
        Value::Path(std::sync::Arc::new(Path { nodes, rels }))
    }

    /// Fills the slot of a node. `None` means that the node does not fit;
    /// otherwise the slot to release, unless it was filled before.
    fn bind_node(&mut self, index: usize, key: u64) -> QueryResult<Option<Option<usize>>> {
        let node = &self.matcher.nodes[index];
        if let Some(known) = self.node_key(index) {
            return Ok((known == key).then_some(None));
        }
        if !self.has_labels(node, key) || !self.bind(node.slot, Value::Node(key))? {
            return Ok(None);
        }
        Ok(Some(Some(node.slot)))
    }

    /// Fills a slot when all conditions that can be tested then hold.
    fn bind(&mut self, slot: usize, value: Value) -> QueryResult<bool> {
        self.values[slot] = value;
        self.bound[slot] = true;
        let holds = self.conditions_hold(Some(slot))?;
        if !holds {
            self.release(Some(slot));
        }
        Ok(holds)
    }

    fn release(&mut self, slot: Option<usize>) {
        if let Some(slot) = slot {
            self.values[slot] = Value::Null;
            self.bound[slot] = false;
        }
    }

    /// Tests the conditions that have become testable with the slot, or with
    /// the variables that exist already.
    fn conditions_hold(&self, slot: Option<usize>) -> QueryResult<bool> {
        for condition in &self.matcher.conditions {
            let ready = condition.needs.iter().all(|needed| self.bound[*needed]);
            if !ready || slot.is_some_and(|slot| !condition.needs.contains(&slot)) {
                continue;
            }
            let scope = self.local_scope();
            let holds = match &condition.test {
                Test::Holds(expr) => self.context.truth(expr, &scope)?,
                Test::PropertyEquals(slot, name, expected) => {
                    let found = self.context.property(&self.values[*slot], name)?;
                    found.equals(&self.context.eval(expected, &scope)?)
                }
            };
            if holds != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn local_scope(&self) -> Scope<'_> {
        Scope::row(&self.matcher.slots, &self.values).within(self.scope)
    }

    fn node_key(&self, index: usize) -> Option<u64> {
        match self.values[self.matcher.nodes[index].slot] {
            Value::Node(key) => Some(key),
            _ => None,
        }
    }

    fn has_labels(&self, node: &NodeStep<'q>, key: u64) -> bool {
        self.context.graph.node(key).is_some_and(|stored| {
            node.labels
                .iter()
                .all(|label| stored.labels.contains(label))
        })
    }

    fn has_type(&self, step: &RelStep<'q>, key: u64) -> bool {
        step.types.is_empty()
            || self
                .context
                .graph
                .rel(key)
                .is_some_and(|rel| step.types.contains(&rel.kind))
    }
}

fn degree(graph: &Graph, node: u64) -> usize {
    graph.outgoing(node).map_or(0, |keys| keys.len())
        + graph.incoming(node).map_or(0, |keys| keys.len())
}

/// The relationships of a node and the nodes at their other ends. `forward`
/// tells whether the node is the left end of the pattern.
fn hops(graph: &Graph, node: u64, direction: Direction, forward: bool) -> Vec<(u64, u64)> {
    let mut found = Vec::new();
    let (out, into) = match (direction, forward) {
        (Direction::Either, _) => (true, true),
        (Direction::Outgoing, true) | (Direction::Incoming, false) => (true, false),
        (Direction::Outgoing, false) | (Direction::Incoming, true) => (false, true),
    };
    if out {
        for key in graph.outgoing(node).into_iter().flatten() {
            found.extend(graph.rel(*key).map(|rel| (*key, rel.end)));
        }
    }
    if into {
        for key in graph.incoming(node).into_iter().flatten() {
            let other = graph.rel(*key).map(|rel| (*key, rel.start));
            found.extend(other.filter(|(_, start)| !out || *start != node));
        }
    }
    found
}
