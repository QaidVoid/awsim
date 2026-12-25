use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::cypher::ast::Query;
use crate::cypher::eval::Run;
use crate::cypher::exec::{Target, execute};
use crate::cypher::value::Value;
use crate::errors::QueryResult;
use crate::graph::{Graph, GraphContents};

/// The graphs of one account and region, by the resource id of the cluster.
#[derive(Debug, Default)]
pub struct NeptuneState {
    graphs: RwLock<HashMap<String, Arc<ClusterGraph>>>,
}

/// A graph as a snapshot saves it.
#[derive(Debug, Serialize, Deserialize)]
pub struct SavedGraph {
    pub account_id: String,
    pub region: String,
    pub cluster: String,
    pub contents: GraphContents,
}

impl NeptuneState {
    /// The graph of a cluster, which is empty at first.
    pub fn graph(&self, cluster: &str) -> Arc<ClusterGraph> {
        let known = self
            .graphs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(cluster)
            .cloned();
        known.unwrap_or_else(|| {
            self.graphs
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(cluster.to_string())
                .or_default()
                .clone()
        })
    }

    /// All graphs with their clusters.
    pub fn graphs(&self) -> Vec<(String, Arc<ClusterGraph>)> {
        self.graphs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(cluster, graph)| (cluster.clone(), graph.clone()))
            .collect()
    }

    /// Puts a saved graph in place.
    pub fn restore(&self, cluster: String, contents: GraphContents) {
        self.graphs
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(cluster, Arc::new(ClusterGraph::from_contents(contents)));
    }

    /// Forgets the graphs whose cluster is missing for the second time in a
    /// row. The load of a snapshot restores the graphs before the clusters.
    pub fn sweep(&self, clusters: &HashSet<String>) {
        self.graphs
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|cluster, graph| {
                let missing = !clusters.contains(cluster);
                !(graph.missing.swap(missing, Ordering::Relaxed) && missing)
            });
    }
}

/// The graph of one cluster.
///
/// Queries that change the graph run alone, so each sees the result of the
/// one before it. Other queries run side by side.
#[derive(Debug, Default)]
pub struct ClusterGraph {
    graph: RwLock<Graph>,
    /// The last sweep found no cluster for this graph.
    missing: AtomicBool,
}

impl ClusterGraph {
    /// Builds a graph from saved contents.
    pub fn from_contents(contents: GraphContents) -> Self {
        Self {
            graph: RwLock::new(Graph::from_contents(contents)),
            missing: AtomicBool::default(),
        }
    }

    /// The contents to save. Waits for a running write, and holds the graph
    /// only while it collects a pointer for each entity.
    pub fn contents(&self) -> GraphContents {
        self.graph
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contents()
    }

    /// Runs a query and returns the body of Neptune's answer. When the query
    /// fails, the graph is as it was before.
    pub fn run(
        &self,
        query: &Query,
        parameters: &Map<String, Json>,
        timeout: Duration,
    ) -> QueryResult<String> {
        let parameters: BTreeMap<Arc<str>, Value> = parameters
            .iter()
            .map(|(name, value)| (Arc::from(name.as_str()), Value::from_json(value)))
            .collect();
        let run = Run::new(
            parameters,
            Utc::now().timestamp_millis(),
            Instant::now() + timeout,
        );
        if !query.effects.any() {
            let graph = self.graph.read().unwrap_or_else(PoisonError::into_inner);
            return execute(query, &mut Target::Read(&graph), &run);
        }
        let mut graph = self.graph.write().unwrap_or_else(PoisonError::into_inner);
        let mut change = Change {
            graph: &mut graph,
            kept: false,
        };
        let result = execute(query, &mut Target::Write(change.graph), &run);
        change.kept = result.is_ok();
        result
    }
}

/// Takes the changes back at its end unless they are kept, also when the
/// query panics.
struct Change<'g> {
    graph: &'g mut Graph,
    kept: bool,
}

impl Drop for Change<'_> {
    fn drop(&mut self) {
        if self.kept {
            self.graph.commit();
        } else {
            self.graph.rollback();
        }
    }
}
