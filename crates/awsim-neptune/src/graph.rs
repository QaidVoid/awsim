use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::cypher::value::Property;
use crate::errors::{QueryError, QueryResult};

/// Properties of a node or a relationship.
pub type Properties = BTreeMap<Arc<str>, Property>;

/// A stored node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: Arc<str>,
    pub labels: Vec<Arc<str>>,
    pub properties: Properties,
}

/// A stored relationship. `start` and `end` are keys of nodes in the graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rel {
    pub id: Arc<str>,
    pub kind: Arc<str>,
    pub start: u64,
    pub end: u64,
    pub properties: Properties,
}

/// The contents of a graph without its indexes. Entities are shared with the
/// graph, so taking one costs a pointer for each entity.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct GraphContents {
    nodes: Vec<(u64, Arc<Node>)>,
    rels: Vec<(u64, Arc<Rel>)>,
}

/// The state of an entity before a change of the running query.
#[derive(Debug)]
enum Undo {
    Node(u64, Option<Arc<Node>>),
    Rel(u64, Option<Arc<Rel>>),
}

/// A property graph in memory with indexes on ids, labels and relationships.
///
/// Changes are recorded until [`Graph::commit`] or [`Graph::rollback`].
#[derive(Debug, Default)]
pub struct Graph {
    nodes: BTreeMap<u64, Arc<Node>>,
    rels: BTreeMap<u64, Arc<Rel>>,
    node_ids: HashMap<Arc<str>, u64>,
    rel_ids: HashMap<Arc<str>, u64>,
    labels: HashMap<Arc<str>, BTreeSet<u64>>,
    outgoing: HashMap<u64, BTreeSet<u64>>,
    incoming: HashMap<u64, BTreeSet<u64>>,
    next_key: u64,
    undo: Vec<Undo>,
    deleted_nodes: HashMap<u64, Arc<Node>>,
    deleted_rels: HashMap<u64, Arc<Rel>>,
}

impl Graph {
    /// Builds a graph and its indexes from saved contents.
    pub fn from_contents(contents: GraphContents) -> Self {
        let mut graph = Self::default();
        for (key, node) in contents.nodes {
            graph.next_key = graph.next_key.max(key + 1);
            graph.replace_node(key, Some(node));
        }
        for (key, rel) in contents.rels {
            graph.next_key = graph.next_key.max(key + 1);
            graph.replace_rel(key, Some(rel));
        }
        graph
    }

    /// The contents to save.
    pub fn contents(&self) -> GraphContents {
        GraphContents {
            nodes: self.nodes.iter().map(|(k, v)| (*k, v.clone())).collect(),
            rels: self.rels.iter().map(|(k, v)| (*k, v.clone())).collect(),
        }
    }

    /// The node with this key. A node that the running query deleted is still
    /// answered, as it was at that time.
    pub fn node(&self, key: u64) -> Option<&Node> {
        self.nodes
            .get(&key)
            .or_else(|| self.deleted_nodes.get(&key))
            .map(Arc::as_ref)
    }

    /// The relationship with this key, as for [`Graph::node`].
    pub fn rel(&self, key: u64) -> Option<&Rel> {
        self.rels
            .get(&key)
            .or_else(|| self.deleted_rels.get(&key))
            .map(Arc::as_ref)
    }

    /// Whether the node exists and is not deleted.
    pub fn has_node(&self, key: u64) -> bool {
        self.nodes.contains_key(&key)
    }

    /// Whether the relationship exists and is not deleted.
    pub fn has_rel(&self, key: u64) -> bool {
        self.rels.contains_key(&key)
    }

    /// Number of nodes.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Keys of all nodes, oldest first.
    pub fn node_keys(&self) -> impl Iterator<Item = u64> {
        self.nodes.keys().copied()
    }

    /// Key of the node with this id.
    pub fn node_by_id(&self, id: &str) -> Option<u64> {
        self.node_ids.get(id).copied()
    }

    /// Key of the relationship with this id.
    pub fn rel_by_id(&self, id: &str) -> Option<u64> {
        self.rel_ids.get(id).copied()
    }

    /// Keys of the nodes with this label.
    pub fn nodes_with_label(&self, label: &str) -> Option<&BTreeSet<u64>> {
        self.labels.get(label)
    }

    /// Keys of the relationships that start at this node.
    pub fn outgoing(&self, node: u64) -> Option<&BTreeSet<u64>> {
        self.outgoing.get(&node)
    }

    /// Keys of the relationships that end at this node.
    pub fn incoming(&self, node: u64) -> Option<&BTreeSet<u64>> {
        self.incoming.get(&node)
    }

    /// Keys of all relationships of this node.
    pub fn relationships(&self, node: u64) -> impl Iterator<Item = u64> {
        let own = [self.outgoing.get(&node), self.incoming.get(&node)];
        own.into_iter().flatten().flatten().copied()
    }

    /// Adds a node and returns its key.
    pub fn add_node(&mut self, node: Node) -> QueryResult<u64> {
        if self.node_ids.contains_key(&node.id) {
            return Err(QueryError::duplicate_id("node", &node.id));
        }
        let key = self.take_key();
        self.set_node(key, Some(Arc::new(node)));
        Ok(key)
    }

    /// Adds a relationship and returns its key.
    pub fn add_rel(&mut self, rel: Rel) -> QueryResult<u64> {
        if self.rel_ids.contains_key(&rel.id) {
            return Err(QueryError::duplicate_id("relationship", &rel.id));
        }
        let key = self.take_key();
        self.set_rel(key, Some(Arc::new(rel)));
        Ok(key)
    }

    /// Changes the labels and the properties of a node.
    pub fn update_node(&mut self, key: u64, change: impl FnOnce(&mut Node)) {
        if let Some(mut node) = self.nodes.get(&key).cloned() {
            change(Arc::make_mut(&mut node));
            self.set_node(key, Some(node));
        }
    }

    /// Changes the properties of a relationship.
    pub fn update_rel(&mut self, key: u64, change: impl FnOnce(&mut Rel)) {
        if let Some(mut rel) = self.rels.get(&key).cloned() {
            change(Arc::make_mut(&mut rel));
            self.set_rel(key, Some(rel));
        }
    }

    /// Removes a node. The caller has removed its relationships.
    pub fn remove_node(&mut self, key: u64) {
        if let Some(node) = self.nodes.get(&key).cloned() {
            self.set_node(key, None);
            self.deleted_nodes.insert(key, node);
        }
    }

    /// Removes a relationship.
    pub fn remove_rel(&mut self, key: u64) {
        if let Some(rel) = self.rels.get(&key).cloned() {
            self.set_rel(key, None);
            self.deleted_rels.insert(key, rel);
        }
    }

    /// Keeps the changes since the last commit.
    pub fn commit(&mut self) {
        self.undo.clear();
        self.forget_deleted();
    }

    /// Takes back the changes since the last commit.
    pub fn rollback(&mut self) {
        for change in std::mem::take(&mut self.undo).into_iter().rev() {
            match change {
                Undo::Node(key, node) => drop(self.replace_node(key, node)),
                Undo::Rel(key, rel) => drop(self.replace_rel(key, rel)),
            }
        }
        self.forget_deleted();
    }

    fn forget_deleted(&mut self) {
        self.deleted_nodes.clear();
        self.deleted_rels.clear();
    }

    fn take_key(&mut self) -> u64 {
        self.next_key += 1;
        self.next_key - 1
    }

    fn set_node(&mut self, key: u64, node: Option<Arc<Node>>) {
        let before = self.replace_node(key, node);
        self.undo.push(Undo::Node(key, before));
    }

    fn set_rel(&mut self, key: u64, rel: Option<Arc<Rel>>) {
        let before = self.replace_rel(key, rel);
        self.undo.push(Undo::Rel(key, before));
    }

    fn replace_node(&mut self, key: u64, node: Option<Arc<Node>>) -> Option<Arc<Node>> {
        let before = match node.clone() {
            Some(node) => self.nodes.insert(key, node),
            None => self.nodes.remove(&key),
        };
        if let Some(before) = &before {
            self.node_ids.remove(&before.id);
            for label in &before.labels {
                remove_indexed(&mut self.labels, label, key);
            }
        }
        if let Some(node) = &node {
            self.node_ids.insert(node.id.clone(), key);
            for label in &node.labels {
                self.labels.entry(label.clone()).or_default().insert(key);
            }
        }
        before
    }

    fn replace_rel(&mut self, key: u64, rel: Option<Arc<Rel>>) -> Option<Arc<Rel>> {
        let before = match rel.clone() {
            Some(rel) => self.rels.insert(key, rel),
            None => self.rels.remove(&key),
        };
        if let Some(before) = &before {
            self.rel_ids.remove(&before.id);
            remove_indexed(&mut self.outgoing, &before.start, key);
            remove_indexed(&mut self.incoming, &before.end, key);
        }
        if let Some(rel) = &rel {
            self.rel_ids.insert(rel.id.clone(), key);
            self.outgoing.entry(rel.start).or_default().insert(key);
            self.incoming.entry(rel.end).or_default().insert(key);
        }
        before
    }
}

fn remove_indexed<K, Q>(index: &mut HashMap<K, BTreeSet<u64>>, entry: &Q, key: u64)
where
    K: std::borrow::Borrow<Q> + std::hash::Hash + Eq,
    Q: std::hash::Hash + Eq + ?Sized,
{
    if let Some(keys) = index.get_mut(entry) {
        keys.remove(&key);
        if keys.is_empty() {
            index.remove(entry);
        }
    }
}
