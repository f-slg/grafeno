//! Query execution: a pipeline of clauses over rows of variables.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use grafeno::{
    Direction, EdgeFilter, EdgeId, Grafeno, IndexDef, NewEdge, NewNode, Node, NodeId, Props,
    ReadTx, Timestamp, WriteTx,
};
use serde::Serialize;

use crate::QueryError;
use crate::aggregate::{Groups, Spec};
use crate::ast::{
    Clause, EventsOp, Expr, HyperPattern, Key, Mode, NamespaceOp, NodePattern, Pattern,
    ProcedureCall, Projection, Query, RelPattern, RemoveItem, Schema, SetItem, Statement,
};
use crate::eval::{Context, Params, Row, Scope, eval, property, to_time, truth};
use crate::limits::{Budget, Limits};
use crate::plan::{
    PlanInfo, Source, ValueOf, conjuncts, constant, free_vars, order_patterns, plan_anchor,
    seek_ranges,
};
use crate::procedures;
use crate::traverse::{ANCHORS, Caches, Start};
use crate::value::{Value, equals, sort_order};

#[path = "split.rs"]
pub(crate) mod split;

/// Variable-length paths (`*`) stop at this many hops.
pub const MAX_PATH_LENGTH: u32 = 32;

/// What a writing query changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WriteStats {
    pub nodes_created: u64,
    pub nodes_deleted: u64,
    pub edges_created: u64,
    pub edges_deleted: u64,
    pub edges_retracted: u64,
    /// Hyperedge counts are left out of JSON when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub hyperedges_created: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub hyperedges_deleted: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub hyperedges_retracted: u64,
    /// Facts ended (or retracted) because a new one contradicted them under
    /// an edge constraint, and contradictions only flagged.
    pub facts_invalidated: u64,
    pub conflicts_flagged: u64,
    pub properties_set: u64,
    pub labels_added: u64,
    pub labels_removed: u64,
    /// `CREATE NAMESPACE` and `DROP NAMESPACE` (16.3).
    pub namespaces_created: u64,
    pub namespaces_dropped: u64,
    /// `CREATE ALIAS` / `ALTER ALIAS`, and `DROP ALIAS`.
    #[serde(skip_serializing_if = "is_zero")]
    pub aliases_set: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub aliases_dropped: u64,
    /// Transactions a `CALL { … } IN TRANSACTIONS` committed.
    #[serde(skip_serializing_if = "is_zero")]
    pub transactions: u64,
}

impl WriteStats {
    /// Adds what `other` changed.
    pub fn add(&mut self, other: &WriteStats) {
        self.nodes_created += other.nodes_created;
        self.nodes_deleted += other.nodes_deleted;
        self.edges_created += other.edges_created;
        self.edges_deleted += other.edges_deleted;
        self.edges_retracted += other.edges_retracted;
        self.hyperedges_created += other.hyperedges_created;
        self.hyperedges_deleted += other.hyperedges_deleted;
        self.hyperedges_retracted += other.hyperedges_retracted;
        self.facts_invalidated += other.facts_invalidated;
        self.conflicts_flagged += other.conflicts_flagged;
        self.properties_set += other.properties_set;
        self.labels_added += other.labels_added;
        self.labels_removed += other.labels_removed;
        self.namespaces_created += other.namespaces_created;
        self.namespaces_dropped += other.namespaces_dropped;
        self.aliases_set += other.aliases_set;
        self.aliases_dropped += other.aliases_dropped;
        self.transactions += other.transactions;
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl WriteStats {
    pub fn is_empty(&self) -> bool {
        *self == WriteStats::default()
    }
}

/// One step of a query's plan, with what it did when the query ran under
/// `PROFILE`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PlanStep {
    pub step: usize,
    pub operation: String,
    pub details: String,
    /// Rows after the step (`PROFILE` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// Milliseconds the step took (`PROFILE` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<f64>,
    /// Records the step read: nodes, edges, adjacency and index entries
    /// (`PROFILE` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reads: Option<u64>,
}

/// The result of a query: named columns, rows of values, and what changed.
#[derive(Clone, Debug)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub stats: WriteStats,
    /// The steps and what each did, under `PROFILE`.
    pub profile: Option<Vec<PlanStep>>,
    /// The walk, under `TRACE` (16.9): `{format, steps, events, cut}`.
    pub trace: Option<serde_json::Value>,
}

impl QueryResult {
    /// `{"columns": […], "rows": [[…]], "stats": {…}}`, plus `"profile"`
    /// under `PROFILE`.
    pub fn to_json(&self) -> serde_json::Value {
        let mut json = serde_json::json!({
            "columns": self.columns,
            "rows": self
                .rows
                .iter()
                .map(|row| row.iter().map(Value::to_json).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            "stats": self.stats,
        });
        if let Some(trace) = &self.trace {
            json["trace"] = trace.clone();
        }
        if let Some(profile) = &self.profile {
            json["profile"] = serde_json::to_value(profile).unwrap_or_default();
        }
        json
    }
}

/// Runs one statement on namespace `ns`, without limits. A statement with
/// writes runs in one write transaction: all of its changes or none.
pub fn execute(
    db: &Grafeno,
    ns: &str,
    query: &str,
    params: &Params,
) -> Result<QueryResult, QueryError> {
    execute_with(db, ns, query, params, &Limits::none())
}

/// [`execute`] within `limits`: a query over them stops with an error, and
/// a writing one leaves nothing behind.
pub fn execute_with(
    db: &Grafeno,
    ns: &str,
    query: &str,
    params: &Params,
    limits: &Limits,
) -> Result<QueryResult, QueryError> {
    let statement = crate::cache::parsed(query)?;
    validate(&statement)?;
    if statement.mode == Mode::Explain {
        return explain(
            &statement,
            &plan_info(&db.begin_read()?, ns)?,
            params,
            hides(limits, ns),
        );
    }
    if in_transactions(query)? {
        let read = db.begin_read()?;
        let mut commit = |batch: Batch| -> Result<WriteStats, QueryError> {
            let mut tx = db.begin_write()?;
            let read = db.begin_read()?;
            match batch.run(&mut tx, &read) {
                Ok(stats) => {
                    tx.commit()?;
                    Ok(stats)
                }
                Err(error) => {
                    tx.abort()?;
                    Err(error)
                }
            }
        };
        return execute_in_transactions(read, ns, query, params, limits, &mut commit);
    }
    if statement.writes() {
        // Holding the write lock first makes the snapshot the latest state.
        let mut tx = db.begin_write()?;
        let read = db.begin_read()?;
        let outcome = match &statement.schema {
            Some(schema) => run_schema(&read, Some(&mut tx), ns, schema, params, limits),
            None => Runner::new(&read, Some(&mut tx), ns, params, statement.mode, limits)?
                .run(&statement),
        };
        match outcome {
            Ok(result) => {
                tx.commit()?;
                Ok(result)
            }
            Err(error) => {
                tx.abort()?;
                Err(error)
            }
        }
    } else {
        let read = db.begin_read()?;
        execute_read_with(&read, ns, query, params, limits)
    }
}

/// Runs a statement inside a write transaction someone else commits (a
/// group commit): its writes join that transaction. `read` is a recent
/// snapshot, used for planning and procedures; the statement's own matching
/// reads `tx`. On an error the caller must discard the transaction.
pub fn execute_in(
    tx: &mut WriteTx,
    read: &ReadTx,
    ns: &str,
    query: &str,
    params: &Params,
    limits: &Limits,
) -> Result<QueryResult, QueryError> {
    let statement = crate::cache::parsed(query)?;
    validate(&statement)?;
    if statement.mode == Mode::Explain {
        return explain(&statement, &plan_info(read, ns)?, params, hides(limits, ns));
    }
    match &statement.schema {
        Some(schema) => run_schema(read, Some(tx), ns, schema, params, limits),
        None => Runner::new(read, Some(tx), ns, params, statement.mode, limits)?.run(&statement),
    }
}

/// Runs a read-only statement on an existing snapshot, without limits.
pub fn execute_read(
    read: &ReadTx,
    ns: &str,
    query: &str,
    params: &Params,
) -> Result<QueryResult, QueryError> {
    execute_read_with(read, ns, query, params, &Limits::none())
}

/// [`execute_read`] within `limits`.
pub fn execute_read_with(
    read: &ReadTx,
    ns: &str,
    query: &str,
    params: &Params,
    limits: &Limits,
) -> Result<QueryResult, QueryError> {
    let statement = crate::cache::parsed(query)?;
    validate(&statement)?;
    if statement.mode == Mode::Explain {
        return explain(&statement, &plan_info(read, ns)?, params, hides(limits, ns));
    }
    if statement.writes() {
        return Err(QueryError::runtime(
            "this query writes; it needs a writable database",
        ));
    }
    if let Some(schema) = &statement.schema {
        return run_schema(read, None, ns, schema, params, limits);
    }
    Runner::new(read, None, ns, params, statement.mode, limits)?.run(&statement)
}

/// What the planner knows about `ns`. Statements that write (`building`
/// false) use the statistics in memory, however old, so that they do not
/// build them while holding the write lock.
fn plan_info(read: &ReadTx, ns: &str) -> Result<PlanInfo, QueryError> {
    plan_info_with(read, ns, true)
}

fn plan_info_with(read: &ReadTx, ns: &str, building: bool) -> Result<PlanInfo, QueryError> {
    let stats = read.stats(ns)?;
    Ok(PlanInfo {
        indexes: read.index_defs(ns)?,
        label_counts: stats.node_labels.into_iter().collect(),
        edge_labels: stats.edge_labels.into_iter().collect(),
        nodes: stats.nodes,
        edges: stats.edges,
        stats: if building {
            read.planner_stats(ns)?
        } else {
            read.cached_planner_stats(ns)
        },
    })
}

const ALIAS_COLUMNS: [&str; 4] = ["name", "namespace", "previous", "updated_at"];

fn alias_row(alias: grafeno::Alias, previous: Option<String>) -> Vec<Value> {
    vec![
        Value::Str(alias.name),
        Value::Str(alias.namespace),
        previous.map_or(Value::Null, Value::Str),
        Value::Time(alias.updated_at),
    ]
}

/// `CREATE ALIAS`, `ALTER ALIAS` and `DROP ALIAS`: one row, the alias as
/// it is now (and the namespace it pointed at before), or none when an
/// `IF` clause left things as they were.
fn run_alias(tx: &mut WriteTx, op: &NamespaceOp) -> Result<QueryResult, QueryError> {
    let columns = ALIAS_COLUMNS.iter().map(|c| (*c).to_owned()).collect();
    let mut stats = WriteStats::default();
    let rows = match op {
        NamespaceOp::CreateAlias {
            name,
            target,
            if_not_exists,
        } => match tx.alias(name)? {
            Some(_) if *if_not_exists => Vec::new(),
            Some(alias) => {
                return Err(QueryError::runtime(format!(
                    "alias {name:?} already points at {:?} (ALTER ALIAS moves it)",
                    alias.namespace
                )));
            }
            None => {
                tx.set_alias(name, target)?;
                stats.aliases_set += 1;
                tx.alias(name)?
                    .map(|alias| alias_row(alias, None))
                    .into_iter()
                    .collect()
            }
        },
        NamespaceOp::AlterAlias { name, target } => {
            if tx.alias(name)?.is_none() {
                return Err(QueryError::runtime(format!(
                    "there is no alias {name:?} (CREATE ALIAS makes one)"
                )));
            }
            let previous = tx.set_alias(name, target)?;
            stats.aliases_set += 1;
            tx.alias(name)?
                .map(|alias| alias_row(alias, previous))
                .into_iter()
                .collect()
        }
        NamespaceOp::DropAlias { name, if_exists } => match tx.alias(name)? {
            None if *if_exists => Vec::new(),
            None => {
                return Err(QueryError::runtime(format!("there is no alias {name:?}")));
            }
            Some(alias) => {
                tx.drop_alias(name)?;
                stats.aliases_dropped += 1;
                vec![alias_row(alias, None)]
            }
        },
        _ => unreachable!("an alias statement"),
    };
    Ok(QueryResult {
        columns,
        rows,
        stats,
        profile: None,
        trace: None,
    })
}

const CONSTRAINT_COLUMNS: [&str; 6] = ["name", "kind", "label", "property", "rule", "on"];

/// `nodes`, `edges` or `hyperedges`: what an index holds.
fn on_kind(def: &IndexDef) -> Value {
    Value::Str(format!("{}s", def.kind().name()))
}

fn constraint_row(constraint: &grafeno::Constraint) -> Vec<Value> {
    let mut row = constraint_cells(constraint);
    row.push(Value::Str(format!("{}s", constraint.kind().name())));
    row
}

/// A unique or key index, as a constraint row.
fn key_row(def: &IndexDef) -> Vec<Value> {
    vec![
        Value::Str(def.name.clone()),
        Value::Str(if def.required { "key" } else { "unique" }.into()),
        Value::Str(def.labels().join("|")),
        Value::Str(def.keys().join(", ")),
        if def.required {
            Value::Str("present and unique together".into())
        } else {
            Value::Null
        },
        on_kind(def),
    ]
}

fn constraint_cells(constraint: &grafeno::Constraint) -> Vec<Value> {
    match constraint {
        grafeno::Constraint::Edge {
            name,
            label,
            scope,
            on_conflict,
        } => vec![
            Value::Str(name.clone()),
            Value::Str("edge".into()),
            Value::Str(label.clone()),
            Value::Null,
            Value::Str(format!(
                "one per {}, on conflict {}",
                format!("{scope:?}").to_lowercase(),
                format!("{on_conflict:?}").to_lowercase()
            )),
        ],
        grafeno::Constraint::Functional {
            name, label, key, ..
        } => vec![
            Value::Str(name.clone()),
            Value::Str("functional".into()),
            Value::Str(label.clone()),
            Value::Str(key.clone()),
            Value::Str("one value at a time, earlier ones kept".into()),
        ],
        grafeno::Constraint::Exists {
            name, label, key, ..
        } => vec![
            Value::Str(name.clone()),
            Value::Str("not_null".into()),
            Value::Str(label.clone()),
            Value::Str(key.clone()),
            Value::Str("present, not null".into()),
        ],
        grafeno::Constraint::Typed {
            name,
            label,
            key,
            of,
            ..
        } => vec![
            Value::Str(name.clone()),
            Value::Str("type".into()),
            Value::Str(label.clone()),
            Value::Str(key.clone()),
            Value::Str(format!(":: {}", of.keyword())),
        ],
    }
}

/// The first six as before 16.5 (several labels joined by `|`, several
/// properties by `, `), then what an index is on, whether it is a key, its
/// kind (`value`, `fuzzy`, `fulltext` or `vector`) and its state
/// (`online`, or `building` in the background).
const INDEX_COLUMNS: [&str; 12] = [
    "name", "label", "property", "unique", "entries", "fuzzy", "on", "key", "kind", "state",
    "origin", "uses",
];

/// A namespace's indexing policy from its GQ map.
fn indexing_policy(json: &serde_json::Value) -> Result<grafeno::IndexingPolicy, QueryError> {
    serde_json::from_value(json.clone())
        .map_err(|e| QueryError::runtime(format!("the indexing policy: {e}")))
}

fn index_row(def: &IndexDef, entries: u64, uses: u64) -> Vec<Value> {
    vec![
        Value::Str(def.name.clone()),
        Value::Str(def.labels().join("|")),
        Value::Str(def.keys().join(", ")),
        Value::Bool(def.unique),
        Value::Int(entries as i64),
        Value::Bool(def.fuzzy),
        on_kind(def),
        Value::Bool(def.required),
        Value::Str(
            if def.fuzzy {
                "fuzzy"
            } else if def.fulltext.is_some() {
                "fulltext"
            } else if def.vector.is_some() {
                "vector"
            } else if !def.derive.is_empty() {
                "blocking"
            } else {
                "value"
            }
            .into(),
        ),
        Value::Str(
            if def.building.is_some()
                || def
                    .vector
                    .as_ref()
                    .is_some_and(|spec| spec.building.is_some())
            {
                "building"
            } else {
                "online"
            }
            .into(),
        ),
        Value::Str(
            match def.origin {
                grafeno::IndexOrigin::Manual => "manual",
                grafeno::IndexOrigin::Auto => "auto",
            }
            .into(),
        ),
        Value::Int(uses as i64),
    ]
}

fn constraint_table(rows: Vec<Vec<Value>>) -> QueryResult {
    QueryResult {
        columns: CONSTRAINT_COLUMNS.map(String::from).to_vec(),
        rows,
        stats: WriteStats::default(),
        profile: None,
        trace: None,
    }
}

/// The columns of `SHOW EVENT SUBSCRIPTIONS` (16.10).
const EVENT_COLUMNS: [&str; 9] = [
    "name",
    "on",
    "labels",
    "keys",
    "where",
    "vectors",
    "delivery",
    "created_at",
    "created_by",
];

fn subscription_row(subscription: grafeno::Subscription) -> Vec<Value> {
    let names = |items: Vec<String>| Value::List(items.into_iter().map(Value::Str).collect());
    vec![
        Value::Str(subscription.name),
        names(
            subscription
                .on
                .iter()
                .map(|target| {
                    serde_json::to_value(target)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default()
                })
                .collect(),
        ),
        names(subscription.labels),
        names(subscription.keys),
        Value::from_json(&serde_json::Value::Object(subscription.equal)),
        Value::Bool(subscription.vector_values),
        // The secret stays unsaid.
        Value::Str(match subscription.delivery {
            grafeno::Delivery::Stream => "stream".into(),
            grafeno::Delivery::Webhook { url, .. } => url,
        }),
        Value::Time(subscription.created_at),
        subscription.created_by.map_or(Value::Null, Value::Str),
    ]
}

/// Event subscription statements (16.10).
fn no_writer() -> QueryError {
    QueryError::runtime("match rule statements need a write transaction")
}

/// `SHOW MATCH RULES`, `CREATE [OR REPLACE] MATCH RULE`, `DROP MATCH
/// RULE` and `TRAIN MATCH RULE`.
fn run_match_rules(
    read: &ReadTx,
    tx: Option<&mut WriteTx>,
    ns: &str,
    op: &crate::ast::MatchRuleOp,
    params: &Params,
    limits: &Limits,
) -> Result<QueryResult, QueryError> {
    use crate::ast::MatchRuleOp;
    let result = |columns: &[&str], rows: Vec<Vec<Value>>| QueryResult {
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        rows,
        stats: WriteStats::default(),
        profile: None,
        trace: None,
    };
    let json = |rule: &grafeno::MatchRule| -> Result<Value, QueryError> {
        serde_json::to_value(rule)
            .map(|json| Value::from_json(&json))
            .map_err(|e| QueryError::runtime(e.to_string()))
    };
    let map_of = |expr: &Expr,
                  what: &str|
     -> Result<serde_json::Map<String, serde_json::Value>, QueryError> {
        match crate::plan::constant(expr, Some(params)).map(|value| value.to_json()) {
            Some(serde_json::Value::Object(map)) => Ok(map),
            _ => Err(QueryError::runtime(format!(
                "{what} is a map literal or a parameter holding one"
            ))),
        }
    };
    match op {
        MatchRuleOp::Show => {
            let mut rows = Vec::new();
            for rule in read.match_rules(ns)? {
                rows.push(vec![Value::Str(rule.label.clone()), json(&rule)?]);
            }
            Ok(result(&["label", "rule"], rows))
        }
        MatchRuleOp::Create {
            label,
            replace,
            rule,
        } => {
            let tx = tx.ok_or_else(no_writer)?;
            let mut map = map_of(rule, "the rule")?;
            map.insert("label".into(), serde_json::Value::String(label.clone()));
            let rule: grafeno::MatchRule =
                serde_json::from_value(serde_json::Value::Object(map))
                    .map_err(|e| QueryError::runtime(format!("the match rule: {e}")))?;
            if !replace && tx.match_rules(ns)?.iter().any(|r| &r.label == label) {
                return Err(QueryError::runtime(format!(
                    ":{label} has a match rule already (CREATE OR REPLACE replaces it)"
                )));
            }
            tx.set_match_rule(ns, &rule)?;
            Ok(result(
                &["label", "rule"],
                vec![vec![Value::Str(label.clone()), json(&rule)?]],
            ))
        }
        MatchRuleOp::Drop { label, if_exists } => {
            let tx = tx.ok_or_else(no_writer)?;
            let dropped = tx.delete_match_rule(ns, label)?;
            if !dropped && !*if_exists {
                return Err(QueryError::runtime(format!(
                    ":{label} has no match rule (IF EXISTS ignores that)"
                )));
            }
            Ok(result(
                &["label", "dropped"],
                vec![vec![Value::Str(label.clone()), Value::Bool(dropped)]],
            ))
        }
        MatchRuleOp::Train { label, options } => {
            if limits
                .view
                .as_ref()
                .is_some_and(|view| view.per_record(ns) || !view.reads(ns))
            {
                return Err(QueryError {
                    forbidden: true,
                    ..QueryError::runtime(
                        "training a match rule reads every record and property of the namespace",
                    )
                });
            }
            let mut map = match options {
                Some(expr) => map_of(expr, "the training options")?,
                None => serde_json::Map::new(),
            };
            let save = match map.remove("save") {
                None => true,
                Some(serde_json::Value::Bool(save)) => save,
                Some(_) => return Err(QueryError::runtime("save is true or false")),
            };
            let training: grafeno::MatchTraining =
                serde_json::from_value(serde_json::Value::Object(map))
                    .map_err(|e| QueryError::runtime(format!("the training options: {e}")))?;
            let report = read.train_match_rule(ns, label, &training)?;
            if save {
                tx.ok_or_else(no_writer)?.set_match_rule(ns, &report.rule)?;
            }
            Ok(result(
                &[
                    "label",
                    "rule",
                    "scanned",
                    "random_pairs",
                    "candidate_pairs",
                    "labelled_pairs",
                    "matches",
                    "iterations",
                    "saved",
                ],
                vec![vec![
                    Value::Str(label.clone()),
                    json(&report.rule)?,
                    Value::Int(report.scanned as i64),
                    Value::Int(report.random_pairs as i64),
                    Value::Int(report.candidate_pairs as i64),
                    Value::Int(report.labelled_pairs as i64),
                    Value::Float(report.matches),
                    Value::Int(report.iterations as i64),
                    Value::Bool(save),
                ]],
            ))
        }
    }
}

fn run_events(
    read: &ReadTx,
    tx: Option<&mut WriteTx>,
    ns: &str,
    op: &EventsOp,
    params: &Params,
) -> Result<QueryResult, QueryError> {
    let table = |rows: Vec<Vec<Value>>| QueryResult {
        columns: EVENT_COLUMNS.map(String::from).to_vec(),
        rows,
        stats: WriteStats::default(),
        profile: None,
        trace: None,
    };
    let text = |expr: &Expr, what: &str| match crate::plan::constant(expr, Some(params)) {
        Some(Value::Str(text)) => Ok(text),
        _ => Err(QueryError::runtime(format!(
            "the {what} must be a string or a parameter holding one"
        ))),
    };
    match op {
        EventsOp::Show => Ok(table(
            read.subscriptions(ns)?
                .into_iter()
                .map(subscription_row)
                .collect(),
        )),
        EventsOp::Drop { name, if_exists } => {
            let tx = tx.ok_or_else(|| {
                QueryError::runtime("event subscriptions need a write transaction")
            })?;
            if !tx.drop_subscription(ns, name)? && !*if_exists {
                return Err(QueryError::runtime(format!(
                    "no event subscription {name:?} (IF EXISTS ignores that)"
                )));
            }
            Ok(table(Vec::new()))
        }
        EventsOp::Create {
            name,
            if_not_exists,
            on,
            labels,
            keys,
            equal,
            vector_values,
            webhook,
        } => {
            let tx = tx.ok_or_else(|| {
                QueryError::runtime("event subscriptions need a write transaction")
            })?;
            if let Some(existing) = tx
                .subscriptions(ns)?
                .into_iter()
                .find(|subscription| &subscription.name == name)
            {
                if *if_not_exists {
                    return Ok(table(vec![subscription_row(existing)]));
                }
                return Err(QueryError::runtime(format!(
                    "event subscription {name:?} already exists (drop it first, or IF NOT EXISTS leaves it as it is)"
                )));
            }
            let mut values = grafeno::Props::new();
            for (key, expr) in equal {
                let value = crate::plan::constant(expr, Some(params)).ok_or_else(|| {
                    QueryError::runtime(format!(
                        "WHERE {key} = …: the value must be a literal or a parameter"
                    ))
                })?;
                values.insert(key.clone(), value.to_json());
            }
            let delivery = match webhook {
                None => grafeno::Delivery::Stream,
                Some(webhook) => {
                    let (url, secret) = webhook.as_ref();
                    let url = text(url, "webhook's URL")?;
                    if !(url.starts_with("http://") || url.starts_with("https://")) {
                        return Err(QueryError::runtime(
                            "the webhook's URL must start with http:// or https://",
                        ));
                    }
                    grafeno::Delivery::Webhook {
                        url,
                        secret: secret
                            .as_ref()
                            .map(|secret| text(secret, "secret"))
                            .transpose()?,
                    }
                }
            };
            let subscription = grafeno::Subscription {
                labels: labels.clone(),
                keys: keys.clone(),
                equal: values,
                vector_values: *vector_values,
                delivery,
                ..grafeno::Subscription::new(name, on.clone())
            };
            tx.create_subscription(ns, subscription)?;
            let created = tx
                .subscriptions(ns)?
                .into_iter()
                .filter(|subscription| &subscription.name == name)
                .map(subscription_row)
                .collect();
            Ok(table(created))
        }
    }
}

/// `CREATE INDEX`, `DROP INDEX`, `SHOW INDEXES` and the constraint forms.
/// `SHOW SETTINGS` and `ALTER SERVER`: on a server, by an owner.
fn run_settings(schema: &Schema, limits: &Limits) -> Result<QueryResult, QueryError> {
    let owner = limits.access.as_ref().is_none_or(|access| access.superuser);
    let Some(settings) = limits.settings.as_ref().filter(|_| owner) else {
        return Err(QueryError::runtime(
            "the server's settings are read and changed by its owners, on a server started from a settings file",
        ));
    };
    let result = |columns: &[&str], rows: Vec<Vec<Value>>| QueryResult {
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        rows,
        stats: WriteStats::default(),
        profile: None,
        trace: None,
    };
    let applied = |live: bool| {
        Value::Str(
            if live {
                "now"
            } else {
                "when the server restarts"
            }
            .into(),
        )
    };
    match schema {
        Schema::ShowSettings => {
            let rows = settings
                .0
                .list()
                .map_err(QueryError::runtime)?
                .into_iter()
                .map(|(key, value)| vec![Value::Str(key), Value::from_json(&value)])
                .collect();
            Ok(result(&["key", "value"], rows))
        }
        Schema::Server(crate::ast::ServerOp::Set { key, value }) => {
            let live = settings.0.set(key, value).map_err(QueryError::runtime)?;
            Ok(result(
                &["key", "value", "applied"],
                vec![vec![
                    Value::Str(key.clone()),
                    Value::from_json(value),
                    applied(live),
                ]],
            ))
        }
        Schema::Server(crate::ast::ServerOp::Reset { key }) => {
            let (was, live) = settings.0.reset(key).map_err(QueryError::runtime)?;
            Ok(result(
                &["key", "reset", "applied"],
                vec![vec![
                    Value::Str(key.clone()),
                    Value::Bool(was),
                    applied(live),
                ]],
            ))
        }
        _ => unreachable!("a settings statement"),
    }
}

fn run_schema(
    read: &ReadTx,
    tx: Option<&mut WriteTx>,
    ns: &str,
    schema: &Schema,
    params: &Params,
    limits: &Limits,
) -> Result<QueryResult, QueryError> {
    let table = |rows: Vec<Vec<Value>>| QueryResult {
        columns: INDEX_COLUMNS.iter().map(|c| (*c).to_owned()).collect(),
        rows,
        stats: WriteStats::default(),
        profile: None,
        trace: None,
    };
    match schema {
        Schema::Access(access) => {
            crate::access::run(read, tx, access, params, limits.access.as_ref())
        }
        Schema::ShowSettings | Schema::Server(_) => run_settings(schema, limits),
        Schema::MatchRule(op) => run_match_rules(read, tx, ns, op, params, limits),
        Schema::Namespace(op) => {
            let tx = tx.ok_or_else(|| {
                QueryError::runtime("namespace statements need a write transaction")
            })?;
            let mut stats = WriteStats::default();
            let row = |info: grafeno::NamespaceInfo| {
                vec![
                    Value::Str(info.name),
                    Value::Int(info.nodes as i64),
                    Value::Int(info.edges as i64),
                    Value::Time(info.created_at),
                    info.description.map_or(Value::Null, Value::Str),
                ]
            };
            let columns: Vec<String> = ["name", "nodes", "edges", "created_at", "description"]
                .iter()
                .map(|c| (*c).to_owned())
                .collect();
            let rows = match op {
                NamespaceOp::Create {
                    name,
                    if_not_exists,
                    comment,
                    indexing,
                } => {
                    if tx.namespace(name)?.is_some() {
                        if !*if_not_exists {
                            return Err(QueryError::runtime(format!(
                                "namespace {name:?} already exists (IF NOT EXISTS leaves it as it is)"
                            )));
                        }
                    } else {
                        tx.create_namespace(name, comment.as_deref())?;
                        if let Some(indexing) = indexing {
                            tx.set_namespace_indexing(name, indexing_policy(indexing)?)?;
                        }
                        stats.namespaces_created += 1;
                    }
                    tx.namespace(name)?.map(row).into_iter().collect()
                }
                NamespaceOp::Alter {
                    name,
                    comment,
                    indexing,
                } => {
                    if tx.namespace(name)?.is_none() {
                        return Err(grafeno::Error::NamespaceNotFound(name.clone()).into());
                    }
                    match indexing {
                        Some(indexing) => {
                            tx.set_namespace_indexing(name, indexing_policy(indexing)?)?
                        }
                        None => tx.describe_namespace(name, comment.as_deref())?,
                    }
                    tx.namespace(name)?.map(row).into_iter().collect()
                }
                NamespaceOp::CreateAlias { .. }
                | NamespaceOp::AlterAlias { .. }
                | NamespaceOp::DropAlias { .. } => {
                    return run_alias(tx, op);
                }
                NamespaceOp::Drop { name, if_exists } => {
                    if tx.namespace(name)?.is_none() {
                        if *if_exists {
                            Vec::new()
                        } else {
                            return Err(grafeno::Error::NamespaceNotFound(name.clone()).into());
                        }
                    } else {
                        let aliases = tx.aliases_of(name)?;
                        if !aliases.is_empty() {
                            return Err(QueryError::runtime(format!(
                                "aliases point at {name:?} ({}): move or drop them first",
                                aliases.join(", ")
                            )));
                        }
                        let dropped = tx.drop_namespace(name)?;
                        stats.namespaces_dropped += 1;
                        stats.nodes_deleted += dropped.nodes;
                        stats.edges_deleted += dropped.edges;
                        vec![vec![
                            Value::Str(name.clone()),
                            Value::Int(dropped.nodes as i64),
                            Value::Int(dropped.edges as i64),
                            Value::Null,
                            Value::Null,
                        ]]
                    }
                }
            };
            Ok(QueryResult {
                columns,
                rows,
                stats,
                profile: None,
                trace: None,
            })
        }
        Schema::Events(op) => run_events(read, tx, ns, op, params),
        Schema::ShowAliases => Ok(QueryResult {
            columns: ALIAS_COLUMNS.iter().map(|c| (*c).to_owned()).collect(),
            rows: read
                .aliases()?
                .into_iter()
                .filter(|alias| {
                    limits
                        .visible
                        .as_ref()
                        .is_none_or(|filter| filter.allows(&alias.namespace))
                })
                .map(|alias| alias_row(alias, None))
                .collect(),
            stats: WriteStats::default(),
            profile: None,
            trace: None,
        }),
        Schema::ShowNamespaces => Ok(QueryResult {
            columns: ["name", "nodes", "edges", "created_at", "description"]
                .iter()
                .map(|c| (*c).to_owned())
                .collect(),
            rows: read
                .namespaces()?
                .into_iter()
                .filter(|info| {
                    limits
                        .visible
                        .as_ref()
                        .is_none_or(|filter| filter.allows(&info.name))
                })
                .map(|info| {
                    // Counts of a namespace seen record by record would tell
                    // how much is hidden (14.4).
                    let hidden = limits
                        .view
                        .as_ref()
                        .is_some_and(|v| v.per_record(&info.name));
                    let count = |n: u64| {
                        if hidden {
                            Value::Null
                        } else {
                            Value::Int(n as i64)
                        }
                    };
                    vec![
                        Value::Str(info.name),
                        count(info.nodes),
                        count(info.edges),
                        Value::Time(info.created_at),
                        info.description.map_or(Value::Null, Value::Str),
                    ]
                })
                .collect(),
            stats: WriteStats::default(),
            profile: None,
            trace: None,
        }),
        Schema::Show { constraints: true } => {
            let mut rows: Vec<Vec<Value>> = read
                .index_defs(ns)?
                .iter()
                .filter(|def| def.unique)
                .map(key_row)
                .collect();
            for constraint in read.constraints(ns)? {
                rows.push(constraint_row(&constraint));
            }
            Ok(QueryResult {
                columns: CONSTRAINT_COLUMNS.map(String::from).to_vec(),
                rows,
                stats: WriteStats::default(),
                profile: None,
                trace: None,
            })
        }
        Schema::Show { constraints: false } => Ok(table(
            read.indexes(ns)?
                .into_iter()
                .map(|info| index_row(&info.def, info.entries, info.uses))
                .collect(),
        )),
        Schema::Constrain {
            constraint,
            if_not_exists,
        } => {
            let tx = tx.expect("schema writes run with a write transaction");
            let mut constraint = constraint.clone();
            if constraint.name().is_empty() {
                constraint.set_name(constraint.default_name());
            }
            if *if_not_exists
                && let Some(existing) = tx
                    .constraints(ns)?
                    .into_iter()
                    .find(|other| other.name() == constraint.name())
            {
                return Ok(QueryResult {
                    columns: CONSTRAINT_COLUMNS.map(String::from).to_vec(),
                    rows: vec![constraint_row(&existing)],
                    stats: WriteStats::default(),
                    profile: None,
                    trace: None,
                });
            }
            let flagged = tx.create_constraint(ns, constraint.clone())?;
            let mut row = constraint_row(&constraint);
            row.push(Value::Int(flagged as i64));
            let mut columns = CONSTRAINT_COLUMNS.map(String::from).to_vec();
            columns.push("contradictions".into());
            Ok(QueryResult {
                columns,
                rows: vec![row],
                stats: WriteStats::default(),
                profile: None,
                trace: None,
            })
        }
        Schema::Create { def, if_not_exists } => {
            let tx = tx.expect("schema writes run with a write transaction");
            let mut def = def.clone();
            if def.name.is_empty() {
                def.name = def.generated_name();
            }
            if *if_not_exists
                && let Some(existing) = tx.index_defs(ns)?.into_iter().find(|other| {
                    other.name == def.name
                        || (other.same_shape(&def) && other.required == def.required)
                })
            {
                return Ok(if def.unique {
                    constraint_table(vec![key_row(&existing)])
                } else {
                    table(vec![index_row(&existing, 0, 0)])
                });
            }
            let entries = tx.create_index(ns, def.clone())?;
            Ok(if def.unique {
                let mut row = key_row(&def);
                row.push(Value::Int(entries as i64));
                let mut result = constraint_table(vec![row]);
                result.columns.push("entries".into());
                result
            } else {
                table(vec![index_row(&def, entries, 0)])
            })
        }
        Schema::Drop {
            name,
            constraint,
            if_exists,
        } => {
            let tx = tx.expect("schema writes run with a write transaction");
            if *constraint
                && let Some(found) = tx.constraints(ns)?.into_iter().find(|c| c.name() == name)
            {
                tx.drop_constraint(ns, name)?;
                return Ok(QueryResult {
                    columns: CONSTRAINT_COLUMNS.map(String::from).to_vec(),
                    rows: vec![constraint_row(&found)],
                    stats: WriteStats::default(),
                    profile: None,
                    trace: None,
                });
            }
            let existing = tx.index_defs(ns)?.into_iter().find(|def| def.name == *name);
            match existing {
                None if *if_exists => Ok(table(Vec::new())),
                None => Err(QueryError::runtime(format!(
                    "there is no {} named {name:?} (SHOW INDEXES lists them)",
                    if *constraint { "constraint" } else { "index" }
                ))),
                Some(def) if *constraint && !def.unique => Err(QueryError::runtime(format!(
                    "{name:?} is an index, not a constraint: use DROP INDEX"
                ))),
                Some(def) => {
                    tx.drop_index(ns, name)?;
                    Ok(if *constraint {
                        constraint_table(vec![key_row(&def)])
                    } else {
                        table(vec![index_row(&def, 0, 0)])
                    })
                }
            }
        }
    }
}

/// Whether the statement writes when run (`EXPLAIN` never does).
pub fn is_write(query: &str) -> Result<bool, QueryError> {
    let statement = crate::cache::parsed(query)?;
    Ok(statement.mode != Mode::Explain && statement.writes())
}

/// What a statement does, for deciding who may run it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatementKind {
    /// Reads only (also `EXPLAIN` of anything, `SHOW …`).
    Read,
    /// Writes nodes and facts.
    Write,
    /// Creates or drops indexes and constraints.
    Schema,
    /// Manages or lists users, roles and grants: the statement checks what
    /// the caller may manage itself ([`Limits::access`]).
    Access,
    /// Creates, changes or drops a namespace: needs
    /// [`Requirements::namespace`] on the namespace it names, not on the
    /// one it runs in (16.3).
    Namespace,
    /// Creates, drops or lists event subscriptions: needs the `events`
    /// privilege on the namespace (16.10).
    Events,
}

pub fn statement_kind(query: &str) -> Result<StatementKind, QueryError> {
    let statement = crate::cache::parsed(query)?;
    if statement.mode != Mode::Explain && matches!(statement.schema, Some(Schema::Access(_))) {
        return Ok(StatementKind::Access);
    }
    if statement.mode != Mode::Explain && matches!(statement.schema, Some(Schema::Namespace(_))) {
        return Ok(StatementKind::Namespace);
    }
    if statement.mode != Mode::Explain && matches!(statement.schema, Some(Schema::Events(_))) {
        return Ok(StatementKind::Events);
    }
    Ok(if statement.mode == Mode::Explain || !statement.writes() {
        StatementKind::Read
    } else if statement.schema.is_some() {
        StatementKind::Schema
    } else {
        StatementKind::Write
    })
}

/// What a statement would need if it ran, `EXPLAIN` aside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requirements {
    /// It is an `EXPLAIN`: it describes, and runs nothing.
    pub explain: bool,
    /// The kind of the statement under the `EXPLAIN`, if any.
    pub kind: StatementKind,
    /// For an access statement, the server privilege `context` lacks.
    pub lacking: Option<&'static str>,
    /// For a namespace statement: the namespace it names and the action it
    /// takes on it (`CreateNamespace`, `Schema` or `Drop`).
    pub namespace: Option<(String, grafeno::Act)>,
    /// For an alias statement: the alias it changes (the caller needs
    /// `schema` on the namespace it points at now, too).
    pub alias: Option<String>,
}

/// [`Requirements`] of a statement, for a caller described by `context`.
pub fn requirements(
    query: &str,
    context: Option<&crate::access::AccessContext>,
) -> Result<Requirements, QueryError> {
    let statement = crate::cache::parsed(query)?;
    let (namespace, alias) = match &statement.schema {
        Some(Schema::Namespace(op)) => (op.target(), op.alias().map(str::to_owned)),
        _ => (None, None),
    };
    let (kind, lacking) = match &statement.schema {
        Some(Schema::Access(access)) => (StatementKind::Access, access.lacking(context)),
        Some(Schema::Namespace(_)) => (StatementKind::Namespace, None),
        Some(Schema::Events(_)) => (StatementKind::Events, None),
        Some(_) if statement.writes() => (StatementKind::Schema, None),
        _ if statement.writes() => (StatementKind::Write, None),
        _ => (StatementKind::Read, None),
    };
    Ok(Requirements {
        explain: statement.mode == Mode::Explain,
        kind,
        lacking,
        namespace,
        alias,
    })
}

fn validate(statement: &Statement) -> Result<(), QueryError> {
    if statement.schema.is_some() {
        if matches!(statement.mode, Mode::Profile | Mode::Trace) {
            return Err(QueryError::runtime(
                "PROFILE and TRACE run queries, not index commands",
            ));
        }
        return Ok(());
    }
    if statement
        .union_all
        .windows(2)
        .any(|pair| pair[0] != pair[1])
    {
        return Err(QueryError::runtime(
            "a statement cannot mix UNION and UNION ALL",
        ));
    }
    let union = statement.parts.len() > 1;
    for part in &statement.parts {
        let last = part.clauses.len() - 1;
        for (index, clause) in part.clauses.iter().enumerate() {
            match clause {
                Clause::Return(_) if index != last => {
                    return Err(QueryError::runtime("RETURN must be the last clause"));
                }
                Clause::With(_) if index == last => {
                    return Err(QueryError::runtime(
                        "a query cannot end with WITH: add RETURN, or a write",
                    ));
                }
                Clause::Subquery(query) => validate_subquery(query)?,
                Clause::InTransactions { query, .. } => {
                    if index != last || statement.parts.len() > 1 {
                        return Err(QueryError::runtime(
                            "CALL { … } IN TRANSACTIONS must be the last clause of a statement, without UNION",
                        ));
                    }
                    if part.clauses[..index].iter().any(Clause::writes) {
                        return Err(QueryError::runtime(
                            "the clauses before CALL { … } IN TRANSACTIONS only read: put the writes inside it",
                        ));
                    }
                    if !matches!(statement.mode, Mode::Run | Mode::Explain) {
                        return Err(QueryError::runtime(
                            "CALL { … } IN TRANSACTIONS cannot be profiled or traced",
                        ));
                    }
                    validate_subquery(query)?;
                    if matches!(query.clauses.last(), Some(Clause::Return(_))) {
                        return Err(QueryError::runtime(
                            "a CALL { … } IN TRANSACTIONS subquery writes and returns nothing: leave out its RETURN",
                        ));
                    }
                }
                Clause::With(projection) => {
                    for item in &projection.items {
                        if !item.aliased && !matches!(item.expr, Expr::Var(_)) {
                            return Err(QueryError::runtime(format!(
                                "WITH needs a name for `{}`: add AS name",
                                item.alias
                            )));
                        }
                    }
                }
                _ => {}
            }
        }
        let ends = &part.clauses[last];
        if union && !matches!(ends, Clause::Return(_)) {
            return Err(QueryError::runtime(
                "each part of a UNION must end with RETURN",
            ));
        }
        if !matches!(ends, Clause::Return(_) | Clause::Call(_)) && !ends.writes() {
            return Err(QueryError::runtime(format!(
                "a query cannot end with {}: add RETURN, or end with a write (CREATE, MERGE, SET, REMOVE, DELETE, RETRACT, FOREACH)",
                ends.name()
            )));
        }
    }
    Ok(())
}

/// A `CALL { … }` body: RETURN only last; it ends with RETURN or a write.
fn validate_subquery(query: &Query) -> Result<(), QueryError> {
    let last = query.clauses.len().saturating_sub(1);
    for (index, clause) in query.clauses.iter().enumerate() {
        match clause {
            Clause::Return(_) if index != last => {
                return Err(QueryError::runtime(
                    "RETURN must be the last clause of a CALL { } subquery",
                ));
            }
            Clause::Subquery(inner) => validate_subquery(inner)?,
            Clause::InTransactions { .. } => {
                return Err(QueryError::runtime(
                    "CALL { … } IN TRANSACTIONS cannot be inside another subquery",
                ));
            }
            _ => {}
        }
    }
    match query.clauses.last() {
        Some(Clause::Return(_)) => Ok(()),
        Some(clause) if clause.writes() => Ok(()),
        _ => Err(QueryError::runtime(
            "a CALL { } subquery ends with RETURN, or with a write",
        )),
    }
}

// ---------------------------------------------------------------- runner

struct Runner<'a> {
    read: &'a ReadTx,
    tx: Option<&'a mut WriteTx>,
    ns: &'a str,
    params: &'a Params,
    stats: WriteStats,
    deleted_nodes: HashSet<NodeId>,
    deleted_edges: HashSet<EdgeId>,
    deleted_hyperedges: HashSet<grafeno::HyperEdgeId>,
    profile: Option<Vec<PlanStep>>,
    /// The walk being recorded, under `TRACE`.
    trace: Option<crate::trace::Trace>,
    /// Clauses entered so far (the trace's step numbers).
    steps_entered: usize,
    info: PlanInfo,
    budget: Budget,
    /// Groups a MATCH folded for the RETURN or WITH right after it.
    folded: Option<Vec<(Vec<Value>, Row)>>,
    /// Records read when the last PROFILE step ended.
    reads_seen: u64,
    /// On a part of a split query, its share of the first match.
    slice: Option<crate::eval::Slice>,
    /// What the caller may see and change (14.4).
    view: Option<std::sync::Arc<grafeno::View>>,
    /// Whether the caller may read the audit log (14.5).
    may_audit: bool,
    /// Where the batches of a `CALL { … } IN TRANSACTIONS` go to be
    /// committed, each in a transaction of its own.
    commit: Option<&'a mut Committer<'a>>,
    /// The limits each of those batches runs under.
    batch_limits: Option<Limits>,
    /// The time of the latest MATCH (its `VALID AT` and `KNOWN AT`), which
    /// the patterns inside expressions after it (`COUNT { … }`, `EXISTS
    /// { … }`, a pattern in `WHERE` or `RETURN`) follow as well. Any time
    /// when the latest MATCH named none, or a time per row.
    time: EdgeFilter,
}

/// The rows flowing between clauses and the variables they bind, in order.
struct Flow {
    rows: Vec<Row>,
    vars: Vec<String>,
}

impl Flow {
    fn bind(&mut self, names: impl IntoIterator<Item = impl AsRef<str>>) {
        for name in names {
            let name = name.as_ref();
            if !self.vars.iter().any(|var| var == name) {
                self.vars.push(name.to_owned());
            }
        }
    }
}

impl<'a> Runner<'a> {
    fn new(
        read: &'a ReadTx,
        tx: Option<&'a mut WriteTx>,
        ns: &'a str,
        params: &'a Params,
        mode: Mode,
        limits: &Limits,
    ) -> Result<Self, QueryError> {
        let info = plan_info_with(read, ns, tx.is_none())?;
        Ok(Self {
            read,
            tx,
            ns,
            params,
            stats: WriteStats::default(),
            deleted_nodes: HashSet::new(),
            deleted_edges: HashSet::new(),
            deleted_hyperedges: HashSet::new(),
            profile: (mode == Mode::Profile).then(Vec::new),
            trace: (mode == Mode::Trace).then(|| {
                crate::trace::Trace::new(crate::trace::TRACE_EVENTS, crate::trace::TRACE_BYTES)
            }),
            steps_entered: 0,
            info,
            budget: Budget::new(limits),
            folded: None,
            reads_seen: 0,
            slice: None,
            commit: None,
            batch_limits: None,
            time: EdgeFilter::any(),
            view: limits.view.clone(),
            may_audit: limits
                .access
                .as_ref()
                .is_none_or(|access| access.read_audit),
        })
    }

    /// A runner for a read-only part of a split query, planning with the
    /// coordinator's `info` so that every part makes the same plan.
    fn with_info(
        read: &'a ReadTx,
        ns: &'a str,
        params: &'a Params,
        limits: &Limits,
        info: PlanInfo,
    ) -> Self {
        Self {
            read,
            tx: None,
            ns,
            params,
            stats: WriteStats::default(),
            deleted_nodes: HashSet::new(),
            deleted_edges: HashSet::new(),
            deleted_hyperedges: HashSet::new(),
            profile: None,
            trace: None,
            steps_entered: 0,
            info,
            budget: Budget::new(limits),
            folded: None,
            reads_seen: 0,
            slice: None,
            commit: None,
            batch_limits: None,
            time: EdgeFilter::any(),
            view: limits.view.clone(),
            may_audit: limits
                .access
                .as_ref()
                .is_none_or(|access| access.read_audit),
        }
    }

    fn ctx<'b>(&'b self, edges: &'b EdgeFilter) -> Context<'b> {
        Context {
            read: self.read,
            write: self.tx.as_deref(),
            ns: self.ns,
            params: self.params,
            edges,
            info: &self.info,
            budget: &self.budget,
            view: self.view.as_ref(),
            may_audit: self.may_audit,
            trace: self.trace.as_ref(),
        }
    }

    /// The nodes a bare count finds, from the entries of the index its
    /// start reads, without reading a record: only when that index is on
    /// exactly the pattern's label and every condition and property of the
    /// pattern is one the index answers (anything else needs the records).
    /// Returns the index's name and the count.
    fn count_from_index(&self, bare: &BareCount<'_>) -> Result<Option<(String, u64)>, QueryError> {
        let node = &bare.pattern.start;
        let [label] = node.labels.as_slice() else {
            return Ok(None);
        };
        let conditions: Vec<&Expr> = bare.filter.map(conjuncts).unwrap_or_default();
        let params = self.params;
        let value_of = |expr: &Expr| constant(expr, Some(params));
        let (_, source, _) =
            plan_anchor(bare.pattern, &|_| false, &conditions, &self.info, &value_of);
        let Source::Index {
            name,
            prefix,
            seek,
            edges: None,
            ..
        } = &source
        else {
            return Ok(None);
        };
        let Some(def) = self.info.indexes.iter().find(|def| &def.name == name) else {
            return Ok(None);
        };
        if def.labels() != [label.as_str()] {
            return Ok(None);
        }
        // The value of every condition the index reads, by identity.
        let mut used: Vec<&Expr> = prefix.iter().map(|(_, expr)| *expr).collect();
        match seek {
            crate::plan::Seek::Equal(expr)
            | crate::plan::Seek::In(expr)
            | crate::plan::Seek::Prefix(expr) => used.push(expr),
            crate::plan::Seek::Range { lower, upper } => {
                used.extend(lower.iter().chain(upper.iter()).map(|(expr, _)| *expr));
            }
        }
        let read = |expr: &Expr| used.iter().any(|value| std::ptr::eq(*value, expr));
        let keys = def.keys();
        let props_read = node.props.iter().all(|(key, expr)| {
            matches!(key, Key::Prop(name) if keys.contains(&name.as_str())) && read(expr)
        });
        let conditions_read = conditions.iter().all(|condition| {
            matches!(condition, Expr::Binary(_, left, right) if read(left) || read(right))
        });
        if !props_read || !conditions_read || used.len() != node.props.len() + conditions.len() {
            return Ok(None);
        }
        let edges = self.time.clone();
        let ctx = self.ctx(&edges);
        let row = Row::new();
        let Some(mut ids) = index_candidates(&ctx, &source, &row)? else {
            return Ok(None);
        };
        // An index read takes a range with both ends included (a walk
        // checks the condition on each record); an end left out is taken
        // away here: the nodes that hold exactly that value.
        if let crate::plan::Seek::Range { lower, upper } = seek {
            let mut excluded = HashSet::new();
            for (expr, _) in [lower, upper]
                .into_iter()
                .flatten()
                .filter(|(_, inclusive)| !inclusive)
            {
                let mut equal = source.clone();
                if let Source::Index { seek, .. } = &mut equal {
                    *seek = crate::plan::Seek::Equal(expr);
                }
                match index_candidates(&ctx, &equal, &row)? {
                    Some(found) => excluded.extend(found),
                    None => return Ok(None),
                }
            }
            ids.retain(|id| !excluded.contains(id));
        }
        Ok(Some((name.clone(), ids.len() as u64)))
    }

    /// `MATCH (a…)-[:T]-(b[:L]) [WHERE …] RETURN <values of a>, count(b)`
    /// (or `count(*)`, `count(r)`, with ORDER BY, SKIP and LIMIT): the
    /// anchor matched as usual, and each anchor's neighbors counted from
    /// the adjacency entries (their labels from the label index), with no
    /// row made and no edge or node read for each. `MATCH ()-[r:T]->()
    /// RETURN count(r)` counts the namespace's edges the same way. `None`
    /// when the query is not of that shape.
    fn count_neighbors(
        &mut self,
        query: &Query,
    ) -> Result<Option<(Vec<String>, Vec<Vec<Value>>)>, QueryError> {
        let [
            Clause::Match {
                optional: false,
                patterns,
                valid_at,
                known_at,
                filter,
            },
            Clause::Return(projection),
        ] = query.clauses.as_slice()
        else {
            return Ok(None);
        };
        let [pattern] = patterns.as_slice() else {
            return Ok(None);
        };
        let [(rel, end)] = pattern.steps.as_slice() else {
            return Ok(None);
        };
        let start = &pattern.start;
        if pattern.path.is_some()
            || pattern.shortest.is_some()
            || rel.length.is_some()
            || !rel.props.is_empty()
            || projection.distinct
            || projection.star
            || projection.filter.is_some()
            || [valid_at, known_at]
                .into_iter()
                .flatten()
                .any(mentions_variables)
        {
            return Ok(None);
        }
        // What the plain items, the order and the WHERE read; what is
        // counted (every count gives the same number: no end is null).
        let mut read: HashSet<String> = HashSet::new();
        let mut counts = 0;
        for item in &projection.items {
            match &item.expr {
                Expr::CountStar => counts += 1,
                Expr::Call {
                    name,
                    distinct: false,
                    args,
                } if name == "count" => match args.as_slice() {
                    [Expr::Var(var)]
                        if [&rel.var, &start.var, &end.var]
                            .into_iter()
                            .any(|v| v.as_deref() == Some(var.as_str())) =>
                    {
                        counts += 1;
                    }
                    _ => return Ok(None),
                },
                expr if expr.has_aggregate() => return Ok(None),
                expr => match free_vars(expr) {
                    Some(vars) => read.extend(vars),
                    None => return Ok(None),
                },
            }
        }
        if counts == 0 {
            return Ok(None);
        }
        let aliases: HashSet<&str> = projection.items.iter().map(|i| i.alias.as_str()).collect();
        for (expr, _) in &projection.order {
            // `ORDER BY count(p)`: the item it repeats.
            if projection.items.iter().any(|item| item.expr == *expr) {
                continue;
            }
            if expr.has_aggregate() {
                return Ok(None);
            }
            match free_vars(expr) {
                Some(vars) => {
                    read.extend(vars.into_iter().filter(|v| !aliases.contains(v.as_str())))
                }
                None => return Ok(None),
            }
        }
        if let Some(filter) = filter {
            match free_vars(filter) {
                Some(vars) => read.extend(vars),
                None => return Ok(None),
            }
        }
        if rel.var.as_ref().is_some_and(|var| read.contains(var)) {
            return Ok(None);
        }
        let uses = |node: &NodePattern| node.var.as_ref().is_some_and(|var| read.contains(var));
        let free =
            |node: &NodePattern| !uses(node) && node.labels.is_empty() && node.props.is_empty();
        let started = Instant::now();
        let mut edges = self.time_filter(valid_at.as_ref(), known_at.as_ref(), &Row::new())?;
        for label in &rel.labels {
            edges = edges.label(label.clone());
        }
        // Neither end matters: the namespace's edges (each once, so only
        // for a directed step).
        if free(start) && free(end) && filter.is_none() {
            if rel.direction == Direction::Both || !read.is_empty() {
                return Ok(None);
            }
            let count = self.read.count_edges(self.ns, &edges)?;
            self.budget.read(1)?;
            self.time = edges.clone();
            let (items, columns) = projection_items(projection, &[])?;
            let values = items.iter().map(|_| Value::Int(count as i64)).collect();
            let ctx = self.ctx(&edges);
            let (_, rows) = project_folded(
                &ctx,
                Vec::new(),
                projection,
                &[],
                Some(vec![(values, Row::new())]),
            )?;
            self.record(
                "COUNT",
                "edges counted from the adjacency entries",
                1,
                started,
            );
            return Ok(Some((columns, rows)));
        }
        // The anchor: the end the rest reads, or the one with labels or
        // properties; the other end is counted.
        let anchor_is_start = match (uses(start), uses(end)) {
            (true, true) => return Ok(None),
            (true, false) => true,
            (false, true) => false,
            (false, false) => !(start.labels.is_empty() && start.props.is_empty()),
        };
        let (anchor, counted) = if anchor_is_start {
            (start, end)
        } else {
            (end, start)
        };
        if !counted.props.is_empty() {
            return Ok(None);
        }
        let direction = match (rel.direction, anchor_is_start) {
            (Direction::Out, false) => Direction::In,
            (Direction::In, false) => Direction::Out,
            (direction, _) => direction,
        };
        let mut anchor_node = anchor.clone();
        let anchor_var = anchor_node
            .var
            .get_or_insert_with(|| " anchor".to_owned())
            .clone();
        let clause = Clause::Match {
            optional: false,
            patterns: vec![Pattern {
                start: anchor_node,
                steps: Vec::new(),
                path: None,
                shortest: None,
            }],
            valid_at: valid_at.clone(),
            known_at: known_at.clone(),
            filter: filter.clone(),
        };
        let flow = self.apply(
            &clause,
            Flow {
                rows: vec![Row::new()],
                vars: Vec::new(),
            },
            None,
        )?;
        self.time = edges.clone();
        let ctx = self.ctx(&edges);
        let (items, columns) = projection_items(projection, &flow.vars)?;
        let plain = items.iter().any(|(expr, _)| !expr.has_aggregate());
        // Groups by the plain values, in the order they first appear.
        let mut groups: Vec<(Vec<Value>, Row, u64)> = Vec::new();
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut neighbors = 0u64;
        for row in &flow.rows {
            let Some(Value::Node(node)) = row.get(&anchor_var) else {
                continue;
            };
            let found = ctx.neighbor_ids(node.id, direction, &edges)?;
            let count = if counted.labels.is_empty() {
                found.len() as u64
            } else {
                let mut kept = 0u64;
                for (_, other) in &found {
                    if self
                        .read
                        .node_has_labels(self.ns, *other, &counted.labels)?
                    {
                        kept += 1;
                    }
                }
                kept
            };
            neighbors += found.len() as u64;
            if count == 0 && plain {
                continue;
            }
            let mut values = Vec::with_capacity(items.len());
            let mut key = String::new();
            for (expr, _) in &items {
                if expr.has_aggregate() {
                    values.push(Value::Null);
                } else {
                    let value = eval(&ctx, expr, Scope::Row(row))?;
                    key.push_str(&value.key());
                    key.push('\u{1}');
                    values.push(value);
                }
            }
            match index.get(&key) {
                Some(&at) => groups[at].2 += count,
                None => {
                    index.insert(key, groups.len());
                    groups.push((values, row.clone(), count));
                }
            }
        }
        if !plain && groups.is_empty() {
            groups.push((vec![Value::Null; items.len()], Row::new(), 0));
        }
        let output = groups
            .into_iter()
            .map(|(mut values, row, count)| {
                for (value, (expr, _)) in values.iter_mut().zip(&items) {
                    if expr.has_aggregate() {
                        *value = Value::Int(count as i64);
                    }
                }
                (values, row)
            })
            .collect();
        let (_, rows) = project_folded(&ctx, Vec::new(), projection, &flow.vars, Some(output))?;
        self.record(
            "MATCH",
            format!(
                "{} anchors, their {neighbors} neighbors counted from the adjacency entries",
                flow.rows.len()
            ),
            rows.len(),
            started,
        );
        Ok(Some((columns, rows)))
    }

    fn run(mut self, statement: &Statement) -> Result<QueryResult, QueryError> {
        if let Some(max) = self.budget.max_cost() {
            let params = self.params;
            let value_of = |expr: &Expr| constant(expr, Some(params));
            let (_, cost) = crate::cost::estimate(statement, &self.info, &value_of);
            if cost > max {
                return Err(QueryError::limit(format!(
                    "the query's estimated cost {} is above {} (limit max_cost); EXPLAIN shows where it comes from",
                    show_cost(cost),
                    show_cost(max)
                )));
            }
        }
        // Property rules (not null, types, keys) hold at the statement's
        // end, not between its clauses: `MERGE … ON CREATE SET` may create
        // a node and then give it its required property.
        if let Some(tx) = self.tx.as_deref_mut() {
            tx.defer_checks();
        }
        let mut columns: Option<Vec<String>> = None;
        let mut rows: Vec<Vec<Value>> = Vec::new();
        for (index, part) in statement.parts.iter().enumerate() {
            let (part_columns, part_rows) = self.run_query(part)?;
            match &columns {
                Some(existing) if *existing != part_columns => {
                    return Err(QueryError::runtime(format!(
                        "every part of a UNION must return the same columns: {} and {}",
                        existing.join(", "),
                        part_columns.join(", ")
                    )));
                }
                _ => columns = Some(part_columns),
            }
            rows.extend(part_rows);
            if index > 0 && !statement.union_all[index - 1] {
                let started = Instant::now();
                let mut seen = HashSet::new();
                rows.retain(|row| seen.insert(row.iter().map(Value::key).collect::<Vec<_>>()));
                self.record("UNION", "distinct rows of both parts", rows.len(), started);
            }
        }
        if let Some(tx) = self.tx.as_deref_mut() {
            tx.check_deferred()?;
        }
        if let Some(trace) = &self.trace {
            for (index, row) in rows.iter().enumerate() {
                trace.row(index, &row.iter().collect::<Vec<_>>());
            }
        }
        Ok(QueryResult {
            columns: columns.unwrap_or_default(),
            rows,
            stats: self.stats,
            profile: self.profile,
            trace: self.trace.map(crate::trace::Trace::finish),
        })
    }

    fn record(
        &mut self,
        operation: &str,
        details: impl Into<String>,
        rows: usize,
        started: Instant,
    ) {
        let reads = self.budget.reads();
        if let Some(profile) = &mut self.profile {
            profile.push(PlanStep {
                step: profile.len() + 1,
                operation: operation.to_owned(),
                details: details.into(),
                rows: Some(rows as u64),
                time_ms: Some(started.elapsed().as_secs_f64() * 1000.0),
                reads: Some(reads - self.reads_seen),
            });
        }
        self.reads_seen = reads;
    }

    fn run_query(&mut self, query: &Query) -> Result<(Vec<String>, Vec<Vec<Value>>), QueryError> {
        // `MATCH (n:Label) RETURN count(n)` from the label's counter, not a
        // walk over every node: only when reading, the
        // whole namespace (not a share of a split query), not traced, and
        // by a reader who sees every record (a view's hidden records are in
        // the counters).
        if self.tx.is_none()
            && self.slice.is_none()
            && self.trace.is_none()
            && self.view.is_none()
            && self.read.view().is_none()
            && let Some(bare) = bare_count(query)
        {
            let started = Instant::now();
            let node = &bare.pattern.start;
            let counted = if node.props.is_empty() && bare.filter.is_none() {
                let label = node.labels.first();
                let count = match label {
                    Some(label) => self.info.label_counts.get(label).copied().unwrap_or(0),
                    None => self.info.nodes,
                };
                let what = label.map_or("every node".to_owned(), |l| format!(":{l}"));
                Some((format!("from the counter of {what}"), count))
            } else {
                self.count_from_index(&bare)?
                    .map(|(name, count)| (format!("from the entries of index {name}"), count))
            };
            if let Some((details, count)) = counted {
                self.record("COUNT", details, 1, started);
                return Ok((vec![bare.alias], vec![vec![Value::Int(count as i64)]]));
            }
        }
        // `MATCH (a…)-[:T]-(b) RETURN a.x, count(b)`: each anchor's
        // neighbors counted from the adjacency entries, not read one by one.
        if self.tx.is_none()
            && self.slice.is_none()
            && self.trace.is_none()
            && self.view.is_none()
            && self.read.view().is_none()
            && let Some(counted) = self.count_neighbors(query)?
        {
            return Ok(counted);
        }
        let mut flow = Flow {
            rows: vec![Row::new()],
            vars: Vec::new(),
        };
        let mut bound: HashSet<String> = HashSet::new();
        for (index, clause) in query.clauses.iter().enumerate() {
            let started = Instant::now();
            if let Some(trace) = &self.trace {
                self.steps_entered += 1;
                trace.enter(self.steps_entered, clause.name());
            }
            let details = self.profile.is_some().then(|| {
                let params = self.params;
                describe(clause, &bound, &self.info, &|expr: &Expr| {
                    constant(expr, Some(params))
                })
            });
            if let Clause::Return(projection) = clause {
                let folded = self.folded.take();
                let edges = self.time.clone();
                let ctx = self.ctx(&edges);
                let (columns, rows) =
                    project_folded(&ctx, flow.rows, projection, &flow.vars, folded)?;
                self.record("RETURN", details.unwrap_or_default(), rows.len(), started);
                return Ok((columns, rows));
            }
            if let Clause::InTransactions { query: inner, rows } = clause {
                let size = self.batch_size(rows.as_ref())?;
                let stats = self.commit_batches(inner, size, flow.rows, &flow.vars)?;
                self.stats.add(&stats);
                self.record(clause.name(), details.unwrap_or_default(), 0, started);
                return Ok((Vec::new(), Vec::new()));
            }
            // A MATCH right before CALL { … } IN TRANSACTIONS hands its rows
            // over in batches as it finds them, instead of holding them all.
            if let (
                Clause::Match {
                    optional: false,
                    patterns,
                    ..
                },
                Some(Clause::InTransactions { query: inner, rows }),
            ) = (clause, query.clauses.get(index + 1))
                && self.commit.is_some()
            {
                let size = self.batch_size(rows.as_ref())?;
                let mut vars = flow.vars.clone();
                for var in patterns.iter().flat_map(Pattern::variables) {
                    if !vars.iter().any(|known| known == var) {
                        vars.push(var.to_owned());
                    }
                }
                let mut commit = self.commit.take();
                let mut pending: Vec<Row> = Vec::new();
                let mut stats = WriteStats::default();
                let mut matched = 0usize;
                let outcome = {
                    let ns = self.ns;
                    let params = self.params;
                    let limits = self.batch_limits();
                    let committer = commit.as_deref_mut().expect("checked above");
                    let mut sink = |rows: Vec<Row>| -> Result<(), QueryError> {
                        matched += rows.len();
                        pending.extend(rows);
                        while pending.len() >= size {
                            let rows: Vec<Row> = pending.drain(..size).collect();
                            let batch = Batch::new(inner, rows, &vars, ns, params, &limits);
                            stats.add(&committer(batch)?);
                        }
                        Ok(())
                    };
                    self.apply_streaming(clause, flow, &mut sink)
                };
                self.commit = commit;
                let flow_after = outcome?;
                if !pending.is_empty() {
                    let limits = self.batch_limits();
                    let batch = Batch::new(inner, pending, &vars, self.ns, self.params, &limits);
                    let committer = self.commit.as_deref_mut().expect("put back");
                    stats.add(&committer(batch)?);
                }
                self.stats.add(&stats);
                self.record(clause.name(), details.unwrap_or_default(), matched, started);
                let _ = flow_after;
                return Ok((Vec::new(), Vec::new()));
            }
            // A MATCH right before a RETURN … ORDER BY n.key LIMIT k may
            // read an index in that order and stop.
            if let Some((rows, how)) =
                self.ordered_match(clause, query.clauses.get(index + 1), &flow)?
            {
                let vars = clause_variables(clause);
                flow = Flow {
                    rows,
                    vars: flow.vars,
                };
                flow.bind(vars);
                bound.extend(flow.vars.iter().cloned());
                let details = details
                    .map(|details| format!("{details}; {how}"))
                    .unwrap_or_default();
                self.record(clause.name(), details, flow.rows.len(), started);
                continue;
            }
            // A MATCH right before an aggregating (or DISTINCT) RETURN or
            // WITH folds its rows as it makes them.
            if let Some(spec) = self.folding_spec(clause, query.clauses.get(index + 1), &flow)? {
                let mut groups = Groups::default();
                flow = self.apply_folding(clause, flow, None, Some((&spec, &mut groups)), None)?;
                let rows = groups.rows as usize;
                let edges = self.time.clone();
                let ctx = self.ctx(&edges);
                self.folded = Some(groups.finish(&spec, &ctx)?);
                bound.extend(flow.vars.iter().cloned());
                self.record(clause.name(), details.unwrap_or_default(), rows, started);
                continue;
            }
            // A MATCH right before a RETURN … ORDER BY … LIMIT n keeps only
            // the best rows as it makes them.
            if let Some(spec) = self.top_spec(clause, query.clauses.get(index + 1), &flow)? {
                let mut kept = TopRows::default();
                flow = self.apply_folding(clause, flow, None, None, Some((&spec, &mut kept)))?;
                let rows = kept.seen;
                self.folded = Some(kept.finish(&spec));
                bound.extend(flow.vars.iter().cloned());
                self.record(clause.name(), details.unwrap_or_default(), rows, started);
                continue;
            }
            // A MATCH right before a plain RETURN … LIMIT n stops after
            // the rows it needs.
            let cap = match (clause, query.clauses.get(index + 1)) {
                (Clause::Match { .. }, Some(Clause::Return(projection))) => {
                    self.row_cap(projection)?
                }
                _ => None,
            };
            flow = self.apply(clause, flow, cap)?;
            self.budget.held(&flow.rows, |row| Box::new(row.values()))?;
            bound.extend(flow.vars.iter().cloned());
            self.record(
                clause.name(),
                details.unwrap_or_default(),
                flow.rows.len(),
                started,
            );
        }
        // A query that ends with CALL returns what the procedure yields.
        if let Some(Clause::Call(call)) = query.clauses.last() {
            let columns = yielded(call)?
                .into_iter()
                .map(|(_, alias)| alias)
                .collect::<Vec<_>>();
            let rows = flow
                .rows
                .into_iter()
                .map(|row| {
                    columns
                        .iter()
                        .map(|column| row.get(column).cloned().unwrap_or(Value::Null))
                        .collect()
                })
                .collect();
            return Ok((columns, rows));
        }
        Ok((Vec::new(), Vec::new()))
    }

    /// A `MATCH` of one node, right before a `RETURN … ORDER BY n.key
    /// LIMIT k`, read from an index in its order: one whose last property is
    /// the sorted one and whose others have equal values in the pattern or
    /// its `WHERE`, and that holds every node of its labels (otherwise the
    /// nodes without a value, which sort first or last, would be missed).
    /// It stops after `SKIP + LIMIT` rows and those that tie with the last;
    /// the `RETURN` still sorts them. `None` when it does not apply.
    fn ordered_match(
        &mut self,
        clause: &Clause,
        next: Option<&Clause>,
        flow: &Flow,
    ) -> Result<Option<(Vec<Row>, String)>, QueryError> {
        let (
            Clause::Match {
                optional: false,
                patterns,
                filter,
                ..
            },
            Some(Clause::Return(projection)),
        ) = (clause, next)
        else {
            return Ok(None);
        };
        if self.tx.is_some()
            || self.trace.is_some()
            || self.slice.is_some()
            || !flow.vars.is_empty()
            || flow.rows.len() != 1
            || self
                .view
                .as_ref()
                .is_some_and(|view| view.per_record(self.ns) || !view.reads(self.ns))
        {
            return Ok(None);
        }
        let [pattern] = patterns.as_slice() else {
            return Ok(None);
        };
        if !pattern.steps.is_empty() || pattern.path.is_some() || pattern.shortest.is_some() {
            return Ok(None);
        }
        let node = &pattern.start;
        let Some(var) = node.var.as_deref() else {
            return Ok(None);
        };
        if projection.distinct
            || projection.star
            || projection.order.len() != 1
            || projection.limit.is_none()
            || projection
                .items
                .iter()
                .any(|item| item.expr.has_aggregate() || item.alias == var)
        {
            return Ok(None);
        }
        let (order, descending) = &projection.order[0];
        let Expr::Property(target, Key::Prop(key)) = order else {
            return Ok(None);
        };
        if !matches!(target.as_ref(), Expr::Var(v) if v == var) {
            return Ok(None);
        }
        let count = |runner: &Self, expr: &Option<Expr>| -> Result<Option<usize>, QueryError> {
            let Some(expr) = expr else { return Ok(Some(0)) };
            Ok(match runner.eval(&Row::new(), expr)? {
                Value::Int(n) if n >= 0 => Some(n as usize),
                _ => None,
            })
        };
        let (Some(skip), Some(limit)) = (
            count(self, &projection.skip)?,
            count(self, &projection.limit)?,
        ) else {
            return Ok(None);
        };
        let wanted = skip.saturating_add(limit);
        let conditions: Vec<&Expr> = filter.as_ref().map(conjuncts).unwrap_or_default();
        let params = self.params;
        let never = |_: &str| false;
        // The index with the most equal values before the sorted property.
        let mut best: Option<(&grafeno::IndexDef, Vec<serde_json::Value>)> = None;
        for def in &self.info.indexes {
            if !def.by_value() || def.edges || def.hyperedges || !def.covers(&node.labels) {
                continue;
            }
            let keys = def.keys();
            let (last, first) = keys.split_last().expect("an index has a property");
            if last != key {
                continue;
            }
            let mut prefix = Vec::new();
            for key in first {
                let value =
                    match crate::plan::seek_for(&node.props, Some(var), key, &never, &conditions) {
                        Some(crate::plan::Seek::Equal(expr)) => constant(expr, Some(params))
                            .as_ref()
                            .and_then(crate::plan::indexable),
                        _ => None,
                    };
                match value {
                    Some(value) => prefix.push(value),
                    None => break,
                }
            }
            if prefix.len() == first.len()
                && best
                    .as_ref()
                    .is_none_or(|(_, have)| prefix.len() > have.len())
            {
                best = Some((def, prefix));
            }
        }
        let Some((def, prefix)) = best else {
            return Ok(None);
        };
        let def = def.clone();
        // Reading in order pays when the rows it filters out are few. With
        // every condition among the equal values before the sorted
        // property, each entry read is a row; otherwise about `wanted / f`
        // entries are read, `f` being the share of the nodes the best
        // other start finds, against the rows that start reads to sort.
        let covered = node
            .props
            .iter()
            .all(|(key, _)| matches!(key, Key::Prop(k) if def.keys()[..prefix.len()].contains(&k.as_str())))
            && conditions.iter().all(|condition| {
                def.keys()[..prefix.len()].iter().any(|key| {
                    matches!(
                        crate::plan::seek_for(&[], Some(var), key, &never, &[condition]),
                        Some(crate::plan::Seek::Equal(_))
                    )
                })
            });
        if !covered {
            let value_of = |expr: &Expr| constant(expr, Some(params));
            let (_, source, _) = plan_anchor(pattern, &never, &conditions, &self.info, &value_of);
            let found = source.rows().max(1.0);
            let entries = self.info.covered(&def).max(1.0);
            let reads = wanted as f64 * entries / found.min(entries);
            if reads > found {
                return Ok(None);
            }
        }
        if !self.read.index_holds_every_node(self.ns, &def.name)? {
            return Ok(None);
        }
        // `ORDER BY`'s order of kinds: strings, booleans, numbers.
        let mut kinds = [
            grafeno::ValueKind::String,
            grafeno::ValueKind::Bool,
            grafeno::ValueKind::Number,
        ];
        if *descending {
            kinds.reverse();
        }
        let edges = self.time.clone();
        let ctx = self.ctx(&edges);
        let empty = Row::new();
        let mut rows: Vec<Row> = Vec::new();
        let mut last: Option<grafeno::IndexPosition> = None;
        // Pages grow from what the rows need, so a small LIMIT reads little.
        let mut page_size = wanted.saturating_add(8).min(INDEX_ORDER_PAGE);
        'kinds: for kind in kinds {
            let mut after: Option<grafeno::IndexPosition> = None;
            loop {
                let page = self
                    .read
                    .index_scan_nodes(
                        self.ns,
                        &def.name,
                        &prefix,
                        Some(kind),
                        *descending,
                        after.as_ref(),
                        page_size,
                    )
                    .map_err(QueryError::from)?;
                ctx.budget.read(page.len().max(1))?;
                let done = page.len() < page_size;
                page_size = (page_size * 2).min(INDEX_ORDER_PAGE);
                for position in page {
                    // Past the rows needed, only those that tie with the
                    // last one may still come before it once sorted.
                    if rows.len() >= wanted
                        && last
                            .as_ref()
                            .is_none_or(|last| !last.same_values(&position))
                    {
                        break 'kinds;
                    }
                    if let Some(found) = ctx.node(position.id)? {
                        let found = Arc::new(found);
                        if node_fits(&ctx, &found, node, &empty)? {
                            let mut row = Row::new();
                            row.insert(var.to_owned(), Value::Node(found));
                            if all_true(&ctx, &conditions, &row)? {
                                rows.push(row);
                                last = Some(position.clone());
                                ctx.budget.rows(rows.len())?;
                            }
                        }
                    }
                    after = Some(position);
                }
                if done {
                    break;
                }
            }
        }
        // Equal values in id order, as a scan of the label finds them (the
        // RETURN's sort keeps that order among them).
        if *descending {
            rows.sort_by_key(|row| match row.get(var) {
                Some(Value::Node(node)) => node.id,
                _ => NodeId::from_u128(0),
            });
        }
        Ok(Some((
            rows,
            format!(
                "index {} in order ({}), {wanted} rows wanted",
                def.name,
                if *descending {
                    "descending"
                } else {
                    "ascending"
                }
            ),
        )))
    }

    /// `OF n ROWS`: a positive integer (1,000 without it).
    fn batch_size(&self, rows: Option<&Expr>) -> Result<usize, QueryError> {
        let Some(rows) = rows else {
            return Ok(DEFAULT_BATCH_ROWS);
        };
        match self.eval(&Row::new(), rows)? {
            Value::Int(n) if n > 0 => Ok(n as usize),
            other => Err(QueryError::runtime(format!(
                "IN TRANSACTIONS OF n ROWS needs a positive integer, got {}",
                other.to_json()
            ))),
        }
    }

    /// The limits each batch runs under: the statement's own (its timeout
    /// counts for each batch).
    fn batch_limits(&self) -> Limits {
        self.batch_limits
            .clone()
            .unwrap_or_else(|| self.budget.limits().clone())
    }

    /// Commits the subquery over `rows`, `size` at a time.
    fn commit_batches(
        &mut self,
        inner: &Query,
        size: usize,
        rows: Vec<Row>,
        vars: &[String],
    ) -> Result<WriteStats, QueryError> {
        let limits = self.batch_limits();
        let Some(committer) = self.commit.as_deref_mut() else {
            return Err(QueryError::runtime(
                "CALL { … } IN TRANSACTIONS commits batches of its own: it cannot run inside a transaction (send it on its own)",
            ));
        };
        let mut stats = WriteStats::default();
        let mut rows = rows.into_iter().peekable();
        while rows.peek().is_some() {
            let chunk: Vec<Row> = rows.by_ref().take(size).collect();
            let batch = Batch::new(inner, chunk, vars, self.ns, self.params, &limits);
            stats.add(&committer(batch)?);
        }
        Ok(stats)
    }

    /// Runs a `MATCH`, handing each batch of rows it finds to `sink`.
    fn apply_streaming(
        &mut self,
        clause: &Clause,
        flow: Flow,
        sink: &mut (dyn FnMut(Vec<Row>) -> Result<(), QueryError> + Send),
    ) -> Result<Flow, QueryError> {
        self.apply_folding_into(clause, flow, None, None, None, Some(sink))
    }

    /// What a `MATCH` right before a `RETURN … ORDER BY … LIMIT n` keeps:
    /// the best `SKIP + LIMIT` rows by the sort, when the `RETURN` neither
    /// groups nor drops duplicates.
    fn top_spec(
        &self,
        clause: &Clause,
        next: Option<&Clause>,
        flow: &Flow,
    ) -> Result<Option<TopSpec>, QueryError> {
        let (
            Clause::Match {
                optional: false,
                patterns,
                ..
            },
            Some(Clause::Return(projection)),
        ) = (clause, next)
        else {
            return Ok(None);
        };
        if self.trace.is_some()
            || projection.order.is_empty()
            || projection.distinct
            || projection.limit.is_none()
            || projection
                .items
                .iter()
                .any(|item| item.expr.has_aggregate())
        {
            return Ok(None);
        }
        let count = |expr: &Expr| -> Result<Option<usize>, QueryError> {
            Ok(match self.eval(&Row::new(), expr)? {
                Value::Int(n) if n >= 0 => Some(n as usize),
                _ => None,
            })
        };
        let skip = match &projection.skip {
            Some(skip) => count(skip)?,
            None => Some(0),
        };
        let limit = projection.limit.as_ref().map(count).transpose()?.flatten();
        let (Some(skip), Some(limit)) = (skip, limit) else {
            return Ok(None);
        };
        let mut vars = flow.vars.clone();
        for var in patterns.iter().flat_map(Pattern::variables) {
            if !vars.iter().any(|known| known == var) {
                vars.push(var.to_owned());
            }
        }
        let (items, columns) = projection_items(projection, &vars)?;
        Ok(Some(TopSpec {
            items,
            columns,
            projection: projection.clone(),
            keep: skip.saturating_add(limit),
        }))
    }

    /// What to fold while matching, when `clause` is a (non-optional)
    /// `MATCH` and `next` a RETURN or WITH with aggregates or DISTINCT.
    fn folding_spec(
        &self,
        clause: &Clause,
        next: Option<&Clause>,
        flow: &Flow,
    ) -> Result<Option<Spec>, QueryError> {
        let (
            Clause::Match {
                optional: false,
                patterns,
                ..
            },
            Some(Clause::Return(projection) | Clause::With(projection)),
        ) = (clause, next)
        else {
            return Ok(None);
        };
        if !projection.star
            && !projection.distinct
            && !projection
                .items
                .iter()
                .any(|item| item.expr.has_aggregate())
        {
            return Ok(None);
        }
        // The variables after the match, in the order it binds them.
        let mut vars = flow.vars.clone();
        for var in patterns.iter().flat_map(Pattern::variables) {
            if !vars.iter().any(|known| known == var) {
                vars.push(var.to_owned());
            }
        }
        let (items, _) = projection_items(projection, &vars)?;
        Ok(Spec::for_projection(&items, projection.distinct))
    }

    /// How many rows a RETURN needs from the clause before it: `SKIP + LIMIT`
    /// when it neither sorts, groups nor drops duplicates.
    fn row_cap(&self, projection: &Projection) -> Result<Option<usize>, QueryError> {
        let Some(limit) = &projection.limit else {
            return Ok(None);
        };
        if projection.distinct
            || !projection.order.is_empty()
            || projection
                .items
                .iter()
                .any(|item| item.expr.has_aggregate())
        {
            return Ok(None);
        }
        let count = |expr: &Expr| -> Result<Option<usize>, QueryError> {
            Ok(match self.eval(&Row::new(), expr)? {
                Value::Int(n) if n >= 0 => Some(n as usize),
                _ => None,
            })
        };
        let skip = match &projection.skip {
            Some(skip) => count(skip)?,
            None => Some(0),
        };
        Ok(skip
            .zip(count(limit)?)
            .map(|(skip, limit)| skip.saturating_add(limit)))
    }

    /// Runs one clause (not RETURN) on the rows; `cap` is how many rows the
    /// rest of the query needs, when that is known.
    fn apply(
        &mut self,
        clause: &Clause,
        flow: Flow,
        cap: Option<usize>,
    ) -> Result<Flow, QueryError> {
        self.apply_folding(clause, flow, cap, None, None)
    }

    /// [`Runner::apply`]; a `MATCH` given `fold` folds its rows into those
    /// groups as it makes them instead of keeping them (batched
    /// aggregation for the `RETURN` or `WITH` after it).
    fn apply_folding(
        &mut self,
        clause: &Clause,
        flow: Flow,
        cap: Option<usize>,
        fold: Option<(&Spec, &mut Groups)>,
        top: Option<(&TopSpec, &mut TopRows)>,
    ) -> Result<Flow, QueryError> {
        self.apply_folding_into(clause, flow, cap, fold, top, None)
    }

    /// [`Runner::apply_folding`]; a `MATCH` given `sink` hands it its rows
    /// in batches instead of keeping them.
    fn apply_folding_into(
        &mut self,
        clause: &Clause,
        mut flow: Flow,
        cap: Option<usize>,
        mut fold: Option<(&Spec, &mut Groups)>,
        mut top: Option<(&TopSpec, &mut TopRows)>,
        mut sink: Option<&mut (dyn FnMut(Vec<Row>) -> Result<(), QueryError> + Send)>,
    ) -> Result<Flow, QueryError> {
        match clause {
            Clause::Match {
                optional,
                patterns,
                valid_at,
                known_at,
                filter,
            } => {
                let new_vars: Vec<String> = patterns
                    .iter()
                    .flat_map(Pattern::variables)
                    .map(str::to_owned)
                    .collect();
                // `VALID AT at` may name a variable (one time per row, as
                // with `temporal.series`); otherwise it is computed once.
                let per_row = [valid_at, known_at]
                    .into_iter()
                    .flatten()
                    .any(mentions_variables);
                let shared = if per_row {
                    EdgeFilter::any()
                } else {
                    self.time_filter(valid_at.as_ref(), known_at.as_ref(), &Row::new())?
                };
                // What comes after this MATCH reads the graph at its time.
                self.time = shared.clone();
                let conditions: Vec<&Expr> = filter.as_ref().map(conjuncts).unwrap_or_default();
                // Cheapest start first; the variables are the same in every row.
                let params = self.params;
                let order = order_patterns(
                    patterns,
                    &|var| flow.vars.iter().any(|bound| bound == var),
                    &conditions,
                    &self.info,
                    &|expr: &Expr| constant(expr, Some(params)),
                );
                let mut out = Vec::new();
                for row in flow.rows {
                    if cap.is_some_and(|cap| out.len() >= cap) {
                        break;
                    }
                    let edges = if per_row {
                        self.time_filter(valid_at.as_ref(), known_at.as_ref(), &row)?
                    } else {
                        shared.clone()
                    };
                    let ctx = self.ctx(&edges);
                    let mut rows = vec![row.clone()];
                    for (position, &index) in order.iter().enumerate() {
                        let pattern = &patterns[index];
                        let last = position + 1 == order.len();
                        // A part of a split query cuts the candidates of
                        // the first pattern of its first match.
                        let slice = if position == 0 {
                            self.slice.as_ref().and_then(crate::eval::Slice::take)
                        } else {
                            None
                        };
                        let matcher = Matcher {
                            slice,
                            conditions: &conditions,
                            filter: if last { filter.as_ref() } else { None },
                            cap: if last {
                                cap.map(|cap| cap - out.len())
                            } else {
                                None
                            },
                        };
                        if last
                            && !*optional
                            && let Some((spec, groups)) = &mut fold
                        {
                            let spec: &Spec = spec;
                            match_pattern_into(
                                &ctx,
                                rows,
                                pattern,
                                &matcher,
                                &Emit {
                                    prepare: &|ctx, rows| spec.columns(ctx, rows),
                                },
                                &mut |columns| groups.fold(spec, columns),
                            )?;
                            rows = Vec::new();
                        } else if last
                            && !*optional
                            && let Some(sink) = sink.as_deref_mut()
                        {
                            match_pattern_into(
                                &ctx,
                                rows,
                                pattern,
                                &matcher,
                                &Emit {
                                    prepare: &|_, rows| Ok(rows),
                                },
                                &mut |rows| sink(rows),
                            )?;
                            rows = Vec::new();
                        } else if last
                            && !*optional
                            && let Some((spec, kept)) = &mut top
                        {
                            let spec: &TopSpec = spec;
                            match_pattern_into(
                                &ctx,
                                rows,
                                pattern,
                                &matcher,
                                &Emit {
                                    prepare: &|ctx, rows| spec.keyed(ctx, rows),
                                },
                                &mut |keyed| {
                                    kept.add(spec, keyed)?;
                                    // What stays once cut back.
                                    ctx.budget.rows(kept.rows.len().min(spec.keep))
                                },
                            )?;
                            rows = Vec::new();
                        } else {
                            rows = match_pattern(&ctx, rows, pattern, &matcher)?;
                        }
                    }
                    if rows.is_empty() && *optional {
                        let mut row = row;
                        for var in &new_vars {
                            row.entry(var.clone()).or_insert(Value::Null);
                        }
                        out.push(row);
                    } else {
                        out.extend(rows);
                    }
                    self.budget.rows(out.len())?;
                }
                flow.rows = out;
                flow.bind(&new_vars);
            }
            Clause::MatchHyper {
                optional,
                pattern,
                valid_at,
                known_at,
                filter,
            } => {
                let new_vars: Vec<String> =
                    pattern.variables().into_iter().map(str::to_owned).collect();
                let per_row = [valid_at, known_at]
                    .into_iter()
                    .flatten()
                    .any(mentions_variables);
                let shared = if per_row {
                    (EdgeFilter::any(), grafeno::HyperEdgeFilter::any())
                } else {
                    self.times(valid_at.as_ref(), known_at.as_ref(), &Row::new())?
                };
                self.time = shared.0.clone();
                // A part of a split query cuts the candidates of its first
                // match: this one, when it starts the query (one row).
                let slice = if flow.vars.is_empty() {
                    self.slice.as_ref().and_then(crate::eval::Slice::take)
                } else {
                    None
                };
                let mut out = Vec::new();
                for row in flow.rows {
                    if cap.is_some_and(|cap| out.len() >= cap) {
                        break;
                    }
                    let (edges, hyper) = if per_row {
                        self.times(valid_at.as_ref(), known_at.as_ref(), &row)?
                    } else {
                        shared.clone()
                    };
                    let ctx = self.ctx(&edges);
                    let rows = crate::hyper::match_rows(
                        &ctx,
                        pattern,
                        &hyper,
                        filter.as_ref(),
                        &row,
                        slice,
                    )?;
                    if rows.is_empty() && *optional {
                        let mut row = row;
                        for var in &new_vars {
                            row.entry(var.clone()).or_insert(Value::Null);
                        }
                        out.push(row);
                    } else {
                        out.extend(rows);
                    }
                    if let Some(cap) = cap {
                        out.truncate(cap);
                    }
                    self.budget.rows(out.len())?;
                }
                flow.rows = out;
                flow.bind(&new_vars);
            }
            Clause::CreateHyper(pattern) => {
                for row in &mut flow.rows {
                    self.create_hyperedge(row, pattern)?;
                }
                flow.bind(pattern.variables());
            }
            Clause::MergeHyper {
                pattern,
                on_create,
                on_match,
            } => {
                let mut out = Vec::new();
                for row in flow.rows {
                    let new = self.new_hyperedge(&row, pattern, "MERGE")?;
                    // Read through this write transaction: what an earlier
                    // row created counts, and no other writer comes between
                    // the lookup and the write.
                    let found = {
                        let edges = EdgeFilter::any().valid_at(Timestamp::now());
                        let ctx = self.ctx(&edges);
                        crate::hyper::merge_matches(&ctx, &new, pattern, &row)?
                    };
                    if found.is_empty() {
                        let mut row = row;
                        self.insert_hyperedge(&mut row, pattern, new)?;
                        for item in on_create {
                            self.set(&mut row, item)?;
                        }
                        out.push(row);
                    } else {
                        for edge in found {
                            let mut row = row.clone();
                            if let Some(var) = &pattern.var {
                                row.insert(var.clone(), Value::HyperEdge(Arc::new(edge)));
                            }
                            for item in on_match {
                                self.set(&mut row, item)?;
                            }
                            out.push(row);
                        }
                    }
                    self.budget.rows(out.len())?;
                }
                flow.rows = out;
                flow.bind(pattern.variables());
            }
            Clause::Unwind { list, var } => {
                let edges = self.time.clone();
                let ctx = self.ctx(&edges);
                let mut out = Vec::new();
                for row in flow.rows {
                    let items = match eval(&ctx, list, Scope::Row(&row))? {
                        Value::List(items) => items,
                        Value::Null => Vec::new(),
                        other => vec![other],
                    };
                    let next_len = row.len();
                    for item in items {
                        let mut next = row.clone();
                        next.insert(var.clone(), item);
                        out.push(next);
                        self.budget.work(1 + next_len as u64)?;
                        if out.len() % 1024 == 0 {
                            self.budget.held(&out, |row| Box::new(row.values()))?;
                        }
                    }
                }
                flow.rows = out;
                flow.bind([var]);
            }
            Clause::With(projection) => {
                let folded = self.folded.take();
                let edges = self.time.clone();
                let ctx = self.ctx(&edges);
                let (columns, values) =
                    project_folded(&ctx, flow.rows, projection, &flow.vars, folded)?;
                let mut rows: Vec<Row> = values
                    .into_iter()
                    .map(|values| columns.iter().cloned().zip(values).collect())
                    .collect();
                if let Some(filter) = &projection.filter {
                    rows = keep(&ctx, rows, filter)?;
                }
                flow = Flow {
                    rows,
                    vars: columns,
                };
            }
            Clause::Call(call) => {
                let yields = yielded(call)?;
                let mode = call.mode();
                let columns = call_columns(call)?;
                let edges = EdgeFilter::any();
                let procedure = procedures::find(&call.name)?;
                let mut out = Vec::new();
                // What a write mode puts on nodes: (node, property, value).
                let mut writes: Vec<(NodeId, String, Value)> = Vec::new();
                {
                    let ctx = self.ctx(&edges);
                    for row in flow.rows {
                        let args = call
                            .args
                            .iter()
                            .map(|arg| eval(&ctx, arg, Scope::Row(&row)))
                            .collect::<Result<Vec<_>, _>>()?;
                        // A mode passed in a parameter would be ignored:
                        // whether the call writes is decided before it runs.
                        if call.name.starts_with("algo.")
                            && let Some(Value::Map(settings)) = args.last()
                        {
                            let stats = settings
                                .get("mode")
                                .is_some_and(|mode| *mode == Value::Str("stats".into()));
                            let write = settings.get("write").is_some_and(|w| !w.is_null());
                            if (write && !matches!(mode, crate::ast::CallMode::Write(_)))
                                || (stats && mode == crate::ast::CallMode::Stream)
                            {
                                return Err(QueryError::runtime(format!(
                                    "{}(): write and mode: 'stats' go in the settings map written in the query ({}({{write: 'rank'}}), {}({{mode: 'stats', weight: $w}})), not in a parameter: whether a query writes is known before it runs",
                                    procedure.name, procedure.name, procedure.name
                                )));
                            }
                        }
                        let results = procedures::call(&ctx, &call.name, &args)?;
                        let results = match &mode {
                            crate::ast::CallMode::Stream => results,
                            crate::ast::CallMode::Stats => stats_rows(procedure.columns, &results),
                            crate::ast::CallMode::Write(targets) => {
                                let node_at = results.first().and_then(|first| {
                                    first
                                        .iter()
                                        .position(|value| matches!(value, Value::Node(_)))
                                });
                                let mut written = Vec::new();
                                for (column, property) in targets {
                                    let at = match column {
                                        Some(column) => procedure
                                            .columns
                                            .iter()
                                            .position(|name| name.eq_ignore_ascii_case(column))
                                            .ok_or_else(|| {
                                                QueryError::runtime(format!(
                                                    "{}() yields {}: it has no column {column} to write",
                                                    procedure.name,
                                                    procedure.columns.join(", ")
                                                ))
                                            })?,
                                        None => procedure
                                            .columns
                                            .iter()
                                            .enumerate()
                                            .position(|(at, _)| Some(at) != node_at)
                                            .unwrap_or(0),
                                    };
                                    let Some(node_at) = node_at else {
                                        if !results.is_empty() {
                                            return Err(QueryError::runtime(format!(
                                                "{}() gives no node to write to",
                                                procedure.name
                                            )));
                                        }
                                        written.push(vec![
                                            Value::Str(property.clone()),
                                            Value::Str(procedure.columns[at].to_owned()),
                                            Value::Int(0),
                                        ]);
                                        continue;
                                    };
                                    let mut count = 0;
                                    for result in &results {
                                        if let Value::Node(node) = &result[node_at] {
                                            writes.push((
                                                node.id,
                                                property.clone(),
                                                result[at].clone(),
                                            ));
                                            count += 1;
                                        }
                                    }
                                    written.push(vec![
                                        Value::Str(property.clone()),
                                        Value::Str(procedure.columns[at].to_owned()),
                                        Value::Int(count),
                                    ]);
                                }
                                written
                            }
                        };
                        for result in results {
                            let mut next = row.clone();
                            for (column, alias) in &yields {
                                let at = columns
                                    .iter()
                                    .position(|name| name.eq_ignore_ascii_case(column))
                                    .expect("checked by yielded()");
                                next.insert(alias.clone(), result[at].clone());
                            }
                            out.push(next);
                        }
                    }
                }
                if !writes.is_empty() {
                    let ns = self.ns;
                    let Some(tx) = self.tx.as_deref_mut() else {
                        return Err(QueryError::runtime("write: needs a writable database"));
                    };
                    for (node, property, value) in writes {
                        // `write: '@embedding'` stores the node's vector, as
                        // `SET node.@embedding = …` does.
                        if property == "@embedding" {
                            tx.set_embedding(ns, node, &embedding_from(&value)?)?;
                            self.stats.properties_set += 1;
                            continue;
                        }
                        if property.starts_with('@') {
                            return Err(QueryError::runtime(format!(
                                "write: stores a property or @embedding, not {property}"
                            )));
                        }
                        let value = value.to_property().map_err(QueryError::runtime)?;
                        let mut props = grafeno::Props::new();
                        props.insert(property, value);
                        tx.set_node_props(ns, node, props)?;
                        self.stats.properties_set += 1;
                    }
                }
                let edges = self.time.clone();
                let ctx = self.ctx(&edges);
                if let Some(filter) = &call.filter {
                    out = keep(&ctx, out, filter)?;
                }
                flow.rows = out;
                flow.bind(yields.iter().map(|(_, alias)| alias));
            }
            Clause::Foreach { var, list, body } => {
                for row in &flow.rows {
                    let items = {
                        let edges = self.time.clone();
                        let ctx = self.ctx(&edges);
                        match eval(&ctx, list, Scope::Row(row))? {
                            Value::List(items) => items,
                            Value::Null => Vec::new(),
                            other => {
                                return Err(QueryError::runtime(format!(
                                    "FOREACH needs a list, got a {}",
                                    other.type_name()
                                )));
                            }
                        }
                    };
                    for item in items {
                        let mut inner = row.clone();
                        inner.insert(var.clone(), item);
                        let mut inner = Flow {
                            rows: vec![inner],
                            vars: flow.vars.iter().cloned().chain([var.clone()]).collect(),
                        };
                        for clause in body {
                            inner = self.apply(clause, inner, None)?;
                        }
                    }
                }
            }
            Clause::Merge {
                pattern,
                on_create,
                on_match,
            } => {
                let mut out = Vec::new();
                for row in flow.rows {
                    // Only facts true now count as existing.
                    let edges = EdgeFilter::any().valid_at(Timestamp::now());
                    let found = {
                        let ctx = self.ctx(&edges);
                        match_pattern(&ctx, vec![row.clone()], pattern, &Matcher::default())?
                    };
                    if found.is_empty() {
                        let mut row = row;
                        self.create(&mut row, pattern, true)?;
                        for item in on_create {
                            self.set(&mut row, item)?;
                        }
                        out.push(row);
                    } else {
                        for mut row in found {
                            for item in on_match {
                                self.set(&mut row, item)?;
                            }
                            out.push(row);
                        }
                    }
                }
                flow.rows = out;
                flow.bind(pattern.variables());
            }
            Clause::Create(patterns) => {
                for row in &mut flow.rows {
                    for pattern in patterns {
                        self.create(row, pattern, false)?;
                    }
                }
                flow.bind(patterns.iter().flat_map(Pattern::variables));
            }
            Clause::Set(items) => {
                for row in &mut flow.rows {
                    for item in items {
                        self.set(row, item)?;
                    }
                }
            }
            Clause::Remove(items) => {
                for row in &mut flow.rows {
                    for item in items {
                        self.remove(row, item)?;
                    }
                }
            }
            Clause::Delete { exprs, detach } => {
                for row in &flow.rows {
                    for expr in exprs {
                        self.delete(row, expr, *detach)?;
                    }
                }
            }
            Clause::Retract(exprs) => {
                for row in &flow.rows {
                    for expr in exprs {
                        self.retract(row, expr)?;
                    }
                }
            }
            Clause::InTransactions { .. } => {
                return Err(QueryError::runtime(
                    "CALL { … } IN TRANSACTIONS must be the last clause",
                ));
            }
            Clause::Subquery(query) => {
                let mut out = Vec::new();
                let mut added: Vec<String> = Vec::new();
                for row in flow.rows {
                    let mut inner = Flow {
                        rows: vec![row.clone()],
                        vars: flow.vars.clone(),
                    };
                    let mut returned = None;
                    for clause in &query.clauses {
                        if let Clause::Return(projection) = clause {
                            let edges = self.time.clone();
                            let ctx = self.ctx(&edges);
                            returned = Some(project(
                                &ctx,
                                std::mem::take(&mut inner.rows),
                                projection,
                                &inner.vars,
                            )?);
                            break;
                        }
                        inner = self.apply(clause, inner, None)?;
                    }
                    match returned {
                        Some((columns, values)) => {
                            if let Some(clash) = columns.iter().find(|c| flow.vars.contains(c)) {
                                return Err(QueryError::runtime(format!(
                                    "the CALL {{ }} subquery returns `{clash}`, which is already a variable outside it"
                                )));
                            }
                            for values in values {
                                let mut next = row.clone();
                                next.extend(columns.iter().cloned().zip(values));
                                out.push(next);
                            }
                            added = columns;
                        }
                        // A subquery without RETURN (writes) keeps the row.
                        None => out.push(row),
                    }
                    self.budget.rows(out.len())?;
                }
                flow.rows = out;
                flow.bind(added);
            }
            Clause::Return(_) => unreachable!("RETURN ends the query"),
        }
        Ok(flow)
    }

    /// [`Runner::time_filter`] for edges, and the same time for hyperedges.
    fn times(
        &self,
        valid_at: Option<&Expr>,
        known_at: Option<&Expr>,
        row: &Row,
    ) -> Result<(EdgeFilter, grafeno::HyperEdgeFilter), QueryError> {
        let any = EdgeFilter::any();
        let ctx = self.ctx(&any);
        let (mut edges, mut hyper) = (EdgeFilter::any(), grafeno::HyperEdgeFilter::any());
        if let Some(at) = valid_at {
            let at = to_time(&eval(&ctx, at, Scope::Row(row))?)?;
            edges = edges.valid_at(at);
            hyper = hyper.valid_at(at);
        }
        if let Some(at) = known_at {
            let at = to_time(&eval(&ctx, at, Scope::Row(row))?)?;
            edges = edges.known_at(at);
            hyper = hyper.known_at(at);
        }
        Ok((edges, hyper))
    }

    fn time_filter(
        &self,
        valid_at: Option<&Expr>,
        known_at: Option<&Expr>,
        row: &Row,
    ) -> Result<EdgeFilter, QueryError> {
        let any = EdgeFilter::any();
        let ctx = self.ctx(&any);
        let mut filter = EdgeFilter::any();
        if let Some(at) = valid_at {
            filter = filter.valid_at(to_time(&eval(&ctx, at, Scope::Row(row))?)?);
        }
        if let Some(at) = known_at {
            filter = filter.known_at(to_time(&eval(&ctx, at, Scope::Row(row))?)?);
        }
        Ok(filter)
    }

    /// The time the latest MATCH of `clauses` reads the graph at, as
    /// [`Runner::time`] would hold it after running them: what the merge of
    /// a split query evaluates its expressions at.
    fn time_of(&self, clauses: &[Clause]) -> Result<EdgeFilter, QueryError> {
        let latest = clauses.iter().rev().find_map(|clause| match clause {
            Clause::Match {
                valid_at, known_at, ..
            }
            | Clause::MatchHyper {
                valid_at, known_at, ..
            } => Some((valid_at, known_at)),
            _ => None,
        });
        match latest {
            Some((valid_at, known_at))
                if ![valid_at, known_at]
                    .into_iter()
                    .flatten()
                    .any(mentions_variables) =>
            {
                self.time_filter(valid_at.as_ref(), known_at.as_ref(), &Row::new())
            }
            _ => Ok(EdgeFilter::any()),
        }
    }

    fn tx(&mut self) -> &mut WriteTx {
        self.tx
            .as_deref_mut()
            .expect("writing queries run with a write transaction")
    }

    fn eval(&self, row: &Row, expr: &Expr) -> Result<Value, QueryError> {
        let edges = self.time.clone();
        eval(&self.ctx(&edges), expr, Scope::Row(row))
    }
}

/// Whether an expression reads a variable of the row.
fn mentions_variables(expr: &Expr) -> bool {
    let mut found = false;
    expr.visit(&mut |inner| found |= matches!(inner, Expr::Var(_)));
    found
}

fn keep(ctx: &Context, rows: Vec<Row>, filter: &Expr) -> Result<Vec<Row>, QueryError> {
    let mut kept = Vec::with_capacity(rows.len());
    for row in rows {
        if truth(&eval(ctx, filter, Scope::Row(&row))?)? == Some(true) {
            kept.push(row);
        } else if let Some(trace) = ctx.trace {
            trace.drop_row(&row_values(&row), filter);
        }
    }
    Ok(kept)
}

/// A row's values in the order of its variables' names.
pub(crate) fn row_values(row: &Row) -> Vec<&Value> {
    let mut names: Vec<&String> = row.keys().collect();
    names.sort();
    names.into_iter().map(|name| &row[name]).collect()
}

/// The `(column, alias)` pairs a CALL binds.
/// The columns a call gives back: its procedure's, or those of its mode.
fn call_columns(call: &ProcedureCall) -> Result<Vec<&'static str>, QueryError> {
    let procedure = procedures::find(&call.name)?;
    Ok(match call.mode() {
        crate::ast::CallMode::Stream => procedure.columns.to_vec(),
        crate::ast::CallMode::Stats => crate::ast::STATS_COLUMNS.to_vec(),
        crate::ast::CallMode::Write(_) => crate::ast::WRITE_COLUMNS.to_vec(),
    })
}

fn yielded(call: &ProcedureCall) -> Result<Vec<(String, String)>, QueryError> {
    let procedure = procedures::find(&call.name)?;
    let columns = call_columns(call)?;
    match &call.yields {
        None => Ok(columns
            .iter()
            .map(|column| ((*column).to_owned(), (*column).to_owned()))
            .collect()),
        Some(items) => {
            for (column, _) in items {
                if !columns.iter().any(|name| name.eq_ignore_ascii_case(column)) {
                    return Err(QueryError::runtime(format!(
                        "{}() yields {}, not {column}",
                        procedure.name,
                        columns.join(", ")
                    )));
                }
            }
            Ok(items.clone())
        }
    }
}

/// An algorithm's rows summed up: per numeric column, how many values,
/// the least, the most, the mean and the sum; first, the rows themselves.
fn stats_rows(columns: &[&str], rows: &[Vec<Value>]) -> Vec<Vec<Value>> {
    let mut out = vec![vec![
        Value::Str("rows".into()),
        Value::Int(rows.len() as i64),
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
    ]];
    for (at, column) in columns.iter().enumerate() {
        let numbers: Vec<f64> = rows
            .iter()
            .filter_map(|row| match row.get(at) {
                Some(Value::Int(n)) => Some(*n as f64),
                Some(Value::Float(f)) => Some(*f),
                _ => None,
            })
            .collect();
        if numbers.is_empty() {
            continue;
        }
        let sum: f64 = numbers.iter().sum();
        out.push(vec![
            Value::Str((*column).to_owned()),
            Value::Int(numbers.len() as i64),
            Value::Float(numbers.iter().copied().fold(f64::INFINITY, f64::min)),
            Value::Float(numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
            Value::Float(sum / numbers.len() as f64),
            Value::Float(sum),
        ]);
    }
    out
}

/// Whether a pattern predicate matches from `row` at least once.
/// Every match of the patterns from `row` that passes `filter` (for
/// `COUNT { }` and pattern comprehensions).
pub(crate) fn pattern_rows(
    ctx: &Context,
    row: &Row,
    patterns: &[Pattern],
    filter: Option<&Expr>,
) -> Result<Vec<Row>, QueryError> {
    let mut rows = vec![row.clone()];
    for pattern in patterns {
        rows = match_pattern(ctx, rows, pattern, &Matcher::default())?;
        if rows.is_empty() {
            return Ok(rows);
        }
    }
    if let Some(filter) = filter {
        let mut kept = Vec::with_capacity(rows.len());
        for row in rows {
            if truth(&eval(ctx, filter, Scope::Row(&row))?)? == Some(true) {
                kept.push(row);
            }
        }
        rows = kept;
    }
    Ok(rows)
}

pub(crate) fn exists(
    ctx: &Context,
    row: &Row,
    patterns: &[Pattern],
    filter: Option<&Expr>,
) -> Result<bool, QueryError> {
    let mut rows = vec![row.clone()];
    for pattern in patterns {
        rows = match_pattern(ctx, rows, pattern, &Matcher::default())?;
        if rows.is_empty() {
            return Ok(false);
        }
    }
    match filter {
        None => Ok(true),
        Some(filter) => {
            for row in &rows {
                if truth(&eval(ctx, filter, Scope::Row(row))?)? == Some(true) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

// ---------------------------------------------------------------- matching

/// What a match may use besides the pattern: the `WHERE` conditions (to
/// pick an index and to drop anchors early), the filter for complete rows,
/// and how many rows are needed.
#[derive(Default)]
struct Matcher<'q> {
    conditions: &'q [&'q Expr],
    filter: Option<&'q Expr>,
    cap: Option<usize>,
    /// On a part of a split query, its share `(part, parts)` of this
    /// match's candidates (the query's first pattern only).
    slice: Option<(usize, usize)>,
}

/// Candidates are read in pages, so a scan with a LIMIT stops early.
const PAGE: usize = 512;

fn match_pattern(
    ctx: &Context,
    rows: Vec<Row>,
    pattern: &Pattern,
    matcher: &Matcher,
) -> Result<Vec<Row>, QueryError> {
    let mut out = Vec::new();
    let budget = ctx.budget;
    match_pattern_into(
        ctx,
        rows,
        pattern,
        matcher,
        &Emit {
            prepare: &|_, rows| Ok(rows),
        },
        &mut |rows: Vec<Row>| {
            out.extend(rows);
            // Every row so far is held.
            budget.rows(out.len())
        },
    )?;
    Ok(out)
}

/// Turns a batch of rows into what a consumer takes.
type Prepare<'a, T> = dyn Fn(&Context, Vec<Row>) -> Result<T, QueryError> + Sync + 'a;

/// Where the rows of a match go: `prepare` turns each batch into what
/// `take` consumes, on the thread that matched it (a worker of a parallel
/// scan included); `take` receives the batches in row order.
struct Emit<'e, T> {
    prepare: &'e Prepare<'e, T>,
}

/// Every match of `pattern` from each of `rows`, handed over in batches of
/// up to [`crate::aggregate::BATCH`] rows (or all at once with a row cap).
fn match_pattern_into<T: Send>(
    ctx: &Context,
    rows: Vec<Row>,
    pattern: &Pattern,
    matcher: &Matcher,
    emit: &Emit<T>,
    take: &mut (dyn FnMut(T) -> Result<(), QueryError> + Send),
) -> Result<(), QueryError> {
    let nodes = pattern.nodes();
    // Rows of the serial path not yet handed over.
    let mut out = Vec::new();
    for row in rows {
        let value_of = |expr: &Expr| eval(ctx, expr, Scope::Row(&row)).ok();
        let (anchor, source, _) = plan_anchor(
            pattern,
            &|var| row.contains_key(var),
            matcher.conditions,
            ctx.info,
            &value_of,
        );
        let anchor_var = nodes[anchor].var.as_deref();
        // Conditions on the anchor alone run before expanding from it.
        let early: Vec<&Expr> = matcher
            .conditions
            .iter()
            .copied()
            .filter(|condition| {
                free_vars(condition).is_some_and(|vars| {
                    vars.iter()
                        .all(|var| row.contains_key(var) || Some(var.as_str()) == anchor_var)
                })
            })
            .collect();
        let start = Start {
            pattern,
            nodes: &nodes,
            anchor,
            early: &early,
            filter: matcher.filter,
        };
        let ops = start.ops(ctx);
        let caches = Caches::new(ops.len());
        // A part of a split query takes its share of the candidates, in
        // their order, so the parts' rows put end to end are one server's.
        if let Some((part, parts)) = matcher.slice {
            if !out.is_empty() {
                take((emit.prepare)(ctx, std::mem::take(&mut out))?)?;
            }
            let ids = all_candidates(ctx, nodes[anchor], &source, &row)?;
            let (from, to) = (ids.len() * part / parts, ids.len() * (part + 1) / parts);
            let ids = &ids[from..to];
            let anchors_of =
                |ctx: &Context, ids: &[NodeId]| -> Result<Vec<Arc<Node>>, QueryError> {
                    let mut anchors = Vec::with_capacity(ids.len());
                    for id in ids {
                        let Some(node) = ctx.node(*id)? else {
                            continue;
                        };
                        let node = Arc::new(node);
                        if node_fits(ctx, &node, nodes[anchor], &row)? {
                            anchors.push(node);
                        }
                    }
                    Ok(anchors)
                };
            if matcher.cap.is_none()
                && ctx.write.is_none()
                && ctx.trace.is_none()
                && ids.len() >= crate::parallel::MIN_CANDIDATES
                && crate::parallel::available()
            {
                crate::parallel::map_chunks(
                    ctx,
                    ids,
                    |ctx, chunk: &[NodeId]| -> Result<T, QueryError> {
                        let mut rows = Vec::new();
                        for ids in chunk.chunks(ANCHORS) {
                            let anchors = anchors_of(ctx, ids)?;
                            start
                                .extend_batch(ctx, &row, &ops, anchors, &mut rows, None, &caches)?;
                        }
                        ctx.budget.rows(rows.len())?;
                        (emit.prepare)(ctx, rows)
                    },
                    take,
                )?;
            } else {
                let batch = if matcher.cap.is_some() { 1 } else { ANCHORS };
                for ids in ids.chunks(batch) {
                    let anchors = anchors_of(ctx, ids)?;
                    if start.extend_batch(
                        ctx,
                        &row,
                        &ops,
                        anchors,
                        &mut out,
                        matcher.cap,
                        &caches,
                    )? {
                        return take((emit.prepare)(ctx, out)?);
                    }
                    if matcher.cap.is_none() && out.len() >= crate::aggregate::BATCH {
                        take((emit.prepare)(ctx, std::mem::take(&mut out))?)?;
                    }
                    ctx.budget.rows(out.len())?;
                }
            }
            continue;
        }
        if let Some(ids) = parallel_candidates(ctx, &source, &row, matcher)? {
            if !out.is_empty() {
                take((emit.prepare)(ctx, std::mem::take(&mut out))?)?;
            }
            crate::parallel::map_chunks(
                ctx,
                &ids,
                |ctx, chunk: &[NodeId]| -> Result<T, QueryError> {
                    let mut rows = Vec::new();
                    for ids in chunk.chunks(ANCHORS) {
                        let mut anchors = Vec::with_capacity(ids.len());
                        for id in ids {
                            let Some(node) = ctx.node(*id)? else {
                                continue;
                            };
                            let node = Arc::new(node);
                            if node_fits(ctx, &node, nodes[anchor], &row)? {
                                anchors.push(node);
                            }
                        }
                        start.extend_batch(ctx, &row, &ops, anchors, &mut rows, None, &caches)?;
                    }
                    ctx.budget.rows(rows.len())?;
                    (emit.prepare)(ctx, rows)
                },
                take,
            )?;
            continue;
        }
        let mut cursor = None;
        // With a row cap, one anchor at a time, so that no more is read
        // than the rows need.
        let batch = if matcher.cap.is_some() { 1 } else { ANCHORS };
        loop {
            let (page, next) = candidates(ctx, nodes[anchor], &source, &row, cursor)?;
            let mut page = page.into_iter().peekable();
            while page.peek().is_some() {
                let anchors: Vec<Arc<Node>> = page.by_ref().take(batch).collect();
                if start.extend_batch(ctx, &row, &ops, anchors, &mut out, matcher.cap, &caches)? {
                    return take((emit.prepare)(ctx, out)?);
                }
                if matcher.cap.is_none() && out.len() >= crate::aggregate::BATCH {
                    take((emit.prepare)(ctx, std::mem::take(&mut out))?)?;
                }
                ctx.budget.rows(out.len())?;
            }
            match next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
    }
    if !out.is_empty() {
        take((emit.prepare)(ctx, out)?)?;
    }
    Ok(())
}

/// The candidates of a start worth splitting across threads: a read-only
/// query, no row cap (a `LIMIT` wants the first rows, in order), and a
/// label or an index lookup estimated to find at least
/// [`crate::parallel::MIN_CANDIDATES`] nodes. `None` otherwise, or when
/// the query runs on one thread.
fn parallel_candidates(
    ctx: &Context,
    source: &Source,
    row: &Row,
    matcher: &Matcher,
) -> Result<Option<Vec<NodeId>>, QueryError> {
    // A traced walk keeps one order: no threads.
    if ctx.write.is_some()
        || ctx.trace.is_some()
        || matcher.cap.is_some()
        || source.rows() < crate::parallel::MIN_CANDIDATES as f64
        || !crate::parallel::available()
    {
        return Ok(None);
    }
    let ids = match source {
        Source::Label { label, .. } => {
            let ids = ctx.read.nodes_with_label(ctx.ns, label)?;
            ctx.budget.read(ids.len().max(1))?;
            ids
        }
        Source::Index { .. } => match index_candidates(ctx, source, row)? {
            Some(ids) => ids,
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    Ok(Some(ids))
}

/// The nodes an index start finds for this row, each once, in index
/// order; `None` when its values cannot be looked up (a time, a list…).
fn index_candidates(
    ctx: &Context,
    source: &Source,
    row: &Row,
) -> Result<Option<Vec<NodeId>>, QueryError> {
    let Source::Index {
        name,
        prefix,
        seek,
        edges,
        ..
    } = source
    else {
        return Ok(None);
    };
    let Some(ranges) = seek_ranges(ctx, *seek, row)? else {
        return Ok(None);
    };
    let mut values = Vec::with_capacity(prefix.len());
    for (_, expr) in prefix {
        match eval(ctx, expr, Scope::Row(row))? {
            // `= null` is never true.
            Value::Null => return Ok(Some(Vec::new())),
            value => match crate::plan::indexable(&value) {
                Some(json) => values.push(json),
                None => return Ok(None),
            },
        }
    }
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for range in &ranges {
        for id in ctx.index_seek(name, &values, range, *edges)? {
            if seen.insert(id) {
                ids.push(id);
            }
        }
    }
    Ok(Some(ids))
}

/// Every candidate of a start, in the order a serial match visits them
/// (the parts of a split query cut this list).
fn all_candidates(
    ctx: &Context,
    pattern: &NodePattern,
    source: &Source,
    row: &Row,
) -> Result<Vec<NodeId>, QueryError> {
    let mut ids = Vec::new();
    let mut cursor = None;
    match source {
        Source::Label { label, .. } => {
            ids = ctx.read.nodes_with_label(ctx.ns, label)?;
            ctx.budget.read(ids.len().max(1))?;
        }
        Source::Index { .. } if index_candidates(ctx, source, row)?.is_some() => {
            ids = index_candidates(ctx, source, row)?.unwrap_or_default();
        }
        _ => loop {
            // Scans, an `@id`: page through as the serial match does.
            let (page, next) = candidates(ctx, pattern, source, row, cursor)?;
            ids.extend(page.iter().map(|node| node.id));
            match next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        },
    }
    Ok(ids)
}

pub(crate) fn all_true(ctx: &Context, conditions: &[&Expr], row: &Row) -> Result<bool, QueryError> {
    for condition in conditions {
        if truth(&eval(ctx, condition, Scope::Row(row))?)? != Some(true) {
            if let Some(trace) = ctx.trace {
                trace.drop_row(&row_values(row), condition);
            }
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn reverse(direction: Direction) -> Direction {
    match direction {
        Direction::Out => Direction::In,
        Direction::In => Direction::Out,
        Direction::Both => Direction::Both,
    }
}

/// Where the next page of candidates starts.
enum Cursor {
    /// A scan: the last node of the previous page.
    After(NodeId),
    /// An index lookup: the ids it found, and how many were loaded.
    Ids(Vec<NodeId>, usize),
}

/// Entries read at a time from an index in order (ORDER BY … LIMIT).
const INDEX_ORDER_PAGE: usize = 1024;

/// Nodes found through an index are loaded this many at a time.
const INDEX_PAGE: usize = 64;

/// One page of the nodes a pattern can start from, and where the next page
/// starts.
fn candidates(
    ctx: &Context,
    pattern: &NodePattern,
    source: &Source,
    row: &Row,
    cursor: Option<Cursor>,
) -> Result<(Vec<Arc<Node>>, Option<Cursor>), QueryError> {
    let via = ctx.trace.map(|_| match source {
        Source::Bound => "bound".to_owned(),
        Source::Id(_) => "id".to_owned(),
        Source::Index { name, edges, .. } => match edges {
            Some(_) => format!("edge index {name}"),
            None => format!("index {name}"),
        },
        Source::Label { label, .. } => format!("label {label}"),
        Source::Scan { .. } => "scan".to_owned(),
    });
    let fitting = |found: Vec<Node>| -> Result<Vec<Arc<Node>>, QueryError> {
        let mut out = Vec::new();
        for node in found {
            let node = Arc::new(node);
            let fits = node_fits(ctx, &node, pattern, row)?;
            if let (Some(trace), Some(via)) = (ctx.trace, &via) {
                if fits {
                    trace.anchor(node.id, via);
                } else {
                    trace.drop_node(node.id, "pattern");
                }
            }
            if fits {
                out.push(node);
            }
        }
        Ok(out)
    };
    let load =
        |ids: Vec<NodeId>, from: usize| -> Result<(Vec<Arc<Node>>, Option<Cursor>), QueryError> {
            let to = (from + INDEX_PAGE).min(ids.len());
            let mut found = Vec::with_capacity(to - from);
            for id in &ids[from..to] {
                if let Some(node) = ctx.node(*id)? {
                    found.push(node);
                }
            }
            let more = to < ids.len();
            let next = more.then_some(Cursor::Ids(ids, to));
            Ok((fitting(found)?, next))
        };
    let after = match cursor {
        Some(Cursor::Ids(ids, from)) => return load(ids, from),
        Some(Cursor::After(id)) => Some(id),
        None => None,
    };
    let scan = |label: Option<&str>| -> Result<(Vec<Arc<Node>>, Option<Cursor>), QueryError> {
        let page = ctx.nodes_page(label, after, PAGE)?;
        let next = (page.len() == PAGE).then(|| Cursor::After(page[PAGE - 1].id));
        Ok((fitting(page)?, next))
    };
    match source {
        Source::Bound => {
            let var = pattern
                .var
                .as_deref()
                .expect("a bound pattern has a variable");
            match row.get(var) {
                Some(Value::Node(node)) if node_fits(ctx, node, pattern, row)? => {
                    Ok((vec![node.clone()], None))
                }
                Some(Value::Node(_) | Value::Null) | None => Ok((Vec::new(), None)),
                Some(other) => Err(QueryError::runtime(format!(
                    "`{var}` is a {}, not a node",
                    other.type_name()
                ))),
            }
        }
        Source::Id(expr) => {
            let found = match eval(ctx, expr, Scope::Row(row))? {
                Value::Str(text) => match uuid_from_text(&text) {
                    Some(id) => ctx.node(id)?.into_iter().collect(),
                    None => Vec::new(),
                },
                _ => Vec::new(),
            };
            Ok((fitting(found)?, None))
        }
        Source::Index { .. } => match index_candidates(ctx, source, row)? {
            Some(ids) => load(ids, 0),
            // Values the index cannot look up: scan the pattern's label.
            None => scan(pattern.labels.first().map(String::as_str)),
        },
        Source::Label { label, .. } => scan(Some(label)),
        Source::Scan { .. } => scan(None),
    }
}

/// A query that only counts the nodes of one pattern: `MATCH (n[:Label]
/// {…}) [WHERE …] RETURN count(n)` or `count(*)`, one node with at most one
/// label, no time and no modifier.
struct BareCount<'q> {
    pattern: &'q Pattern,
    filter: Option<&'q Expr>,
    alias: String,
}

fn bare_count(query: &Query) -> Option<BareCount<'_>> {
    let [
        Clause::Match {
            optional: false,
            patterns,
            valid_at: None,
            known_at: None,
            filter,
        },
        Clause::Return(projection),
    ] = query.clauses.as_slice()
    else {
        return None;
    };
    let [pattern] = patterns.as_slice() else {
        return None;
    };
    let node = &pattern.start;
    if !pattern.steps.is_empty()
        || pattern.path.is_some()
        || pattern.shortest.is_some()
        || node.labels.len() > 1
        || projection.distinct
        || projection.star
        || !projection.order.is_empty()
        || projection.skip.is_some()
        || projection.limit.is_some()
        || projection.filter.is_some()
    {
        return None;
    }
    let [item] = projection.items.as_slice() else {
        return None;
    };
    let counts_node = match &item.expr {
        Expr::CountStar => true,
        Expr::Call {
            name,
            distinct: false,
            args,
        } if name == "count" => {
            matches!(args.as_slice(), [Expr::Var(var)] if node.var.as_deref() == Some(var.as_str()))
        }
        _ => false,
    };
    counts_node.then(|| BareCount {
        pattern,
        filter: filter.as_ref(),
        alias: item.alias.clone(),
    })
}

pub(crate) fn uuid_from_text(text: &str) -> Option<NodeId> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(&hex, 16).ok().map(NodeId::from_u128)
}

pub(crate) fn props_fit(
    ctx: &Context,
    target: &Value,
    props: &[(Key, Expr)],
    row: &Row,
) -> Result<bool, QueryError> {
    for (key, expr) in props {
        let expected = eval(ctx, expr, Scope::Row(row))?;
        let actual = property(ctx, target, key)?;
        if equals(&actual, &expected) != Some(true) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn node_fits(
    ctx: &Context,
    node: &Arc<Node>,
    pattern: &NodePattern,
    row: &Row,
) -> Result<bool, QueryError> {
    if !pattern.labels.iter().all(|label| node.has_label(label)) {
        return Ok(false);
    }
    props_fit(ctx, &Value::Node(node.clone()), &pattern.props, row)
}

// ---------------------------------------------------------------- writes

fn to_props(entries: impl IntoIterator<Item = (String, Value)>) -> Result<Props, QueryError> {
    let mut props = Props::new();
    for (key, value) in entries {
        props.insert(key, value.to_property().map_err(QueryError::runtime)?);
    }
    Ok(props)
}

fn ids_from(value: &Value, what: &str) -> Result<Vec<NodeId>, QueryError> {
    let Value::List(items) = value else {
        return Err(QueryError::runtime(format!("{what} needs a list of ids")));
    };
    items
        .iter()
        .map(|item| match item {
            Value::Str(text) => uuid_from_text(text)
                .ok_or_else(|| QueryError::runtime(format!("invalid id {text:?}"))),
            Value::Node(node) => Ok(node.id),
            other => Err(QueryError::runtime(format!(
                "{what} needs ids, got a {}",
                other.type_name()
            ))),
        })
        .collect()
}

fn embedding_from(value: &Value) -> Result<Vec<f32>, QueryError> {
    let Value::List(items) = value else {
        return Err(QueryError::runtime("@embedding needs a list of numbers"));
    };
    items
        .iter()
        .map(|item| match item {
            Value::Int(i) => Ok(*i as f32),
            Value::Float(f) => Ok(*f as f32),
            other => Err(QueryError::runtime(format!(
                "@embedding needs numbers, got a {}",
                other.type_name()
            ))),
        })
        .collect()
}

enum Target {
    Node(NodeId),
    Edge(EdgeId),
    HyperEdge(grafeno::HyperEdgeId),
}

fn target_of(row: &Row, var: &str) -> Result<Option<Target>, QueryError> {
    match row.get(var) {
        Some(Value::Node(node)) => Ok(Some(Target::Node(node.id))),
        Some(Value::Edge(edge)) => Ok(Some(Target::Edge(edge.id))),
        Some(Value::HyperEdge(edge)) => Ok(Some(Target::HyperEdge(edge.id))),
        Some(Value::Null) => Ok(None),
        Some(other) => Err(QueryError::runtime(format!(
            "`{var}` is a {}, not a node, edge or hyperedge",
            other.type_name()
        ))),
        None => Err(QueryError::runtime(format!("unknown variable `{var}`"))),
    }
}

impl Runner<'_> {
    /// The hyperedge `CREATE HYPEREDGE` or `MERGE HYPEREDGE` (`verb`) names:
    /// its members are nodes the row binds. A MERGE matches on its
    /// properties, so none of them may be null.
    fn new_hyperedge(
        &mut self,
        row: &Row,
        pattern: &HyperPattern,
        verb: &str,
    ) -> Result<grafeno::NewHyperEdge, QueryError> {
        if let Some(var) = &pattern.var
            && row.contains_key(var)
        {
            return Err(QueryError::runtime(format!(
                "`{var}` is already bound: {verb} HYPEREDGE binds a hyperedge of its own"
            )));
        }
        let mut new = grafeno::NewHyperEdge::new(pattern.labels[0].clone());
        for member in &pattern.members {
            let var = member.node.var.as_deref().unwrap_or_default();
            let node = match row.get(var) {
                Some(Value::Node(node)) => node.id,
                Some(other) => {
                    return Err(QueryError::runtime(format!(
                        "`{var}` is a {}, not a node: hyperedge participants are nodes",
                        other.type_name()
                    )));
                }
                None => {
                    return Err(QueryError::runtime(format!(
                        "`{var}` is not bound: {verb} HYPEREDGE takes nodes matched or created before it"
                    )));
                }
            };
            new.participants.push(grafeno::Participant {
                node,
                role: member.role.clone(),
            });
        }
        let mut props = Vec::new();
        for (key, expr) in &pattern.props {
            if let Key::Prop(name) = key {
                let value = self.eval(row, expr)?;
                if verb == "MERGE" && value == Value::Null {
                    return Err(QueryError::runtime(format!(
                        "MERGE HYPEREDGE cannot match on a null `{name}`"
                    )));
                }
                props.push((name.clone(), value));
            }
        }
        new.props = to_props(props)?;
        Ok(new)
    }

    /// `CREATE HYPEREDGE`: its members are nodes the row binds.
    fn create_hyperedge(
        &mut self,
        row: &mut Row,
        pattern: &HyperPattern,
    ) -> Result<(), QueryError> {
        let new = self.new_hyperedge(row, pattern, "CREATE")?;
        self.insert_hyperedge(row, pattern, new)
    }

    /// Writes `new` and binds it to the pattern's variable.
    fn insert_hyperedge(
        &mut self,
        row: &mut Row,
        pattern: &HyperPattern,
        new: grafeno::NewHyperEdge,
    ) -> Result<(), QueryError> {
        let ns = self.ns;
        self.stats.properties_set += new.props.len() as u64;
        let id = self.tx().create_hyperedge(ns, new)?;
        self.stats.hyperedges_created += 1;
        if let Some(var) = &pattern.var {
            let created = self
                .tx()
                .hyperedge(ns, id)?
                .ok_or(grafeno::Error::HyperEdgeNotFound(id))?;
            row.insert(var.clone(), Value::HyperEdge(Arc::new(created)));
        }
        Ok(())
    }

    /// Creates the parts of `pattern` that are not bound in `row`. MERGE
    /// (`undirected`) may create an undirected edge, from left to right.
    fn create(
        &mut self,
        row: &mut Row,
        pattern: &Pattern,
        undirected: bool,
    ) -> Result<(), QueryError> {
        let ns = self.ns;
        let mut ids = Vec::new();
        for node in pattern.nodes() {
            if let Some(var) = &node.var
                && let Some(bound) = row.get(var)
            {
                match bound {
                    Value::Node(existing) => {
                        ids.push(existing.id);
                        continue;
                    }
                    other => {
                        return Err(QueryError::runtime(format!(
                            "`{var}` is a {}, not a node",
                            other.type_name()
                        )));
                    }
                }
            }
            if node.labels.is_empty() {
                return Err(QueryError::runtime(
                    "CREATE and MERGE need at least one label for each new node",
                ));
            }
            let mut new = NewNode {
                labels: node.labels.clone(),
                ..NewNode::default()
            };
            let mut props = Vec::new();
            for (key, expr) in &node.props {
                let value = self.eval(row, expr)?;
                match key {
                    Key::Prop(name) => props.push((name.clone(), value)),
                    Key::Meta(name) => match name.as_str() {
                        "text" => match value {
                            Value::Str(text) => new.text = Some(text),
                            Value::Null => {}
                            other => {
                                return Err(QueryError::runtime(format!(
                                    "@text needs a string, got a {}",
                                    other.type_name()
                                )));
                            }
                        },
                        "embedding" if !value.is_null() => {
                            new.embedding = Some(embedding_from(&value)?)
                        }
                        "sources" if !value.is_null() => {
                            new.sources = ids_from(&value, "@sources")?
                        }
                        "embedding" | "sources" => {}
                        other => {
                            return Err(QueryError::runtime(format!(
                                "a new node can get @text, @embedding and @sources, not @{other}"
                            )));
                        }
                    },
                }
            }
            new.props = to_props(props)?;
            let tx = self.tx();
            let id = tx.create_node(ns, new)?;
            self.stats.nodes_created += 1;
            if let Some(var) = &node.var {
                let created = self.tx().node(ns, id)?.expect("just created");
                row.insert(var.clone(), Value::Node(Arc::new(created)));
            }
            ids.push(id);
        }

        for (index, (rel, _)) in pattern.steps.iter().enumerate() {
            let [label] = rel.labels.as_slice() else {
                return Err(QueryError::runtime("a new edge needs exactly one label"));
            };
            if rel.length.is_some() {
                return Err(QueryError::runtime(
                    "CREATE and MERGE cannot use variable-length edges",
                ));
            }
            // An undirected edge is created from left to right.
            let (from, to) = match rel.direction {
                Direction::Out | Direction::Both => (ids[index], ids[index + 1]),
                Direction::In => (ids[index + 1], ids[index]),
            };
            if rel.direction == Direction::Both && !undirected {
                return Err(QueryError::runtime(
                    "CREATE needs a direction for each edge (`->` or `<-`)",
                ));
            }
            if let Some(var) = &rel.var
                && row.contains_key(var)
            {
                return Err(QueryError::runtime(format!("`{var}` is already bound")));
            }
            let mut edge = NewEdge::new(from, label.clone(), to);
            let mut props = Vec::new();
            for (key, expr) in &rel.props {
                let value = self.eval(row, expr)?;
                match key {
                    Key::Prop(name) => props.push((name.clone(), value)),
                    Key::Meta(_) if value.is_null() => {}
                    Key::Meta(name) => match name.as_str() {
                        "valid_from" => edge.valid_from = Some(to_time(&value)?),
                        "valid_to" => edge.valid_to = Some(to_time(&value)?),
                        "sources" => edge.sources = ids_from(&value, "@sources")?,
                        other => {
                            return Err(QueryError::runtime(format!(
                                "a new edge can get @valid_from, @valid_to and @sources, not @{other}"
                            )));
                        }
                    },
                }
            }
            edge.props = to_props(props)?;
            let id = self.tx().create_edge(ns, edge)?;
            self.stats.edges_created += 1;
            for event in self.tx().take_constraint_events() {
                match event.action {
                    grafeno::Action::Flagged => self.stats.conflicts_flagged += 1,
                    _ => self.stats.facts_invalidated += 1,
                }
            }
            if let Some(var) = &rel.var {
                let created = self.tx().edge(ns, id)?.expect("just created");
                row.insert(var.clone(), Value::Edge(Arc::new(created)));
            }
        }
        Ok(())
    }

    /// Puts the current record of `var` back into the row after a write.
    fn refresh(&mut self, row: &mut Row, var: &str) -> Result<(), QueryError> {
        let ns = self.ns;
        let value = match target_of(row, var)? {
            Some(Target::Node(id)) => self
                .tx()
                .node(ns, id)?
                .map_or(Value::Null, |node| Value::Node(Arc::new(node))),
            Some(Target::Edge(id)) => self
                .tx()
                .edge(ns, id)?
                .map_or(Value::Null, |edge| Value::Edge(Arc::new(edge))),
            Some(Target::HyperEdge(id)) => self
                .tx()
                .hyperedge(ns, id)?
                .map_or(Value::Null, |edge| Value::HyperEdge(Arc::new(edge))),
            None => return Ok(()),
        };
        row.insert(var.to_owned(), value);
        Ok(())
    }

    fn set_props(&mut self, target: &Target, props: Props) -> Result<(), QueryError> {
        let ns = self.ns;
        match target {
            Target::Node(id) => self.tx().set_node_props(ns, *id, props)?,
            Target::Edge(id) => self.tx().set_edge_props(ns, *id, props)?,
            Target::HyperEdge(id) => self.tx().set_hyperedge_props(ns, *id, props)?,
        }
        Ok(())
    }

    fn remove_props(&mut self, target: &Target, keys: &[&str]) -> Result<(), QueryError> {
        let ns = self.ns;
        match target {
            Target::Node(id) => self.tx().remove_node_props(ns, *id, keys)?,
            Target::Edge(id) => self.tx().remove_edge_props(ns, *id, keys)?,
            Target::HyperEdge(id) => self.tx().remove_hyperedge_props(ns, *id, keys)?,
        }
        Ok(())
    }

    fn set(&mut self, row: &mut Row, item: &SetItem) -> Result<(), QueryError> {
        let ns = self.ns;
        let var = match item {
            SetItem::Property { var, .. }
            | SetItem::Merge { var, .. }
            | SetItem::Replace { var, .. }
            | SetItem::Labels { var, .. } => var,
        };
        let Some(target) = target_of(row, var)? else {
            return Ok(());
        };
        match item {
            SetItem::Property {
                key: Key::Prop(name),
                value,
                ..
            } => {
                let value = self.eval(row, value)?;
                self.set_props(&target, to_props([(name.clone(), value)])?)?;
                self.stats.properties_set += 1;
            }
            SetItem::Property {
                key: Key::Meta(name),
                value,
                ..
            } => {
                let value = self.eval(row, value)?;
                let tx = self.tx();
                match (&target, name.as_str(), &value) {
                    (Target::Node(id), "text", Value::Str(text)) => tx.set_text(ns, *id, text)?,
                    (Target::Node(id), "text", Value::Null) => {
                        tx.remove_text(ns, *id)?;
                    }
                    (Target::Node(id), "embedding", Value::Null) => {
                        tx.remove_embedding(ns, *id)?;
                    }
                    (Target::Node(id), "embedding", value) => {
                        tx.set_embedding(ns, *id, &embedding_from(value)?)?
                    }
                    (Target::Node(id), "importance", Value::Int(_) | Value::Float(_)) => {
                        let importance = match value {
                            Value::Int(i) => i as f32,
                            Value::Float(f) => f as f32,
                            _ => unreachable!(),
                        };
                        tx.set_importance(ns, *id, importance)?
                    }
                    (Target::Edge(id), "valid_to", value) => {
                        tx.invalidate_edge(ns, *id, to_time(value)?)?
                    }
                    (Target::HyperEdge(id), "valid_to", value) => {
                        tx.invalidate_hyperedge(ns, *id, to_time(value)?)?
                    }
                    (Target::HyperEdge(_), other, _) => {
                        return Err(QueryError::runtime(format!(
                            "SET can change @valid_to of a hyperedge (it invalidates the fact), not @{other}"
                        )));
                    }
                    (Target::Node(_), other, _) => {
                        return Err(QueryError::runtime(format!(
                            "SET can change @text, @embedding and @importance of a node, not @{other} (labels: SET n:Label)"
                        )));
                    }
                    (Target::Edge(_), other, _) => {
                        return Err(QueryError::runtime(format!(
                            "SET can change @valid_to of an edge (it invalidates the fact), not @{other}"
                        )));
                    }
                }
                self.stats.properties_set += 1;
            }
            SetItem::Merge { map, .. } | SetItem::Replace { map, .. } => {
                let Value::Map(entries) = self.eval(row, map)? else {
                    return Err(QueryError::runtime("SET with `+=` or `=` needs a map"));
                };
                if matches!(item, SetItem::Replace { .. }) {
                    // `=` replaces: the keys the map does not have go.
                    let current = match &target {
                        Target::Node(id) => self.tx().node(ns, *id)?.map(|n| n.props),
                        Target::Edge(id) => self.tx().edge(ns, *id)?.map(|e| e.props),
                        Target::HyperEdge(id) => self.tx().hyperedge(ns, *id)?.map(|e| e.props),
                    };
                    let gone: Vec<String> = current
                        .unwrap_or_default()
                        .keys()
                        .filter(|key| !entries.contains_key(*key))
                        .cloned()
                        .collect();
                    if !gone.is_empty() {
                        let gone: Vec<&str> = gone.iter().map(String::as_str).collect();
                        self.remove_props(&target, &gone)?;
                    }
                }
                self.stats.properties_set += entries.len() as u64;
                self.set_props(&target, to_props(entries)?)?;
            }
            SetItem::Labels { labels, .. } => {
                let Target::Node(id) = target else {
                    return Err(QueryError::runtime("only nodes have labels"));
                };
                for label in labels {
                    if !self
                        .tx()
                        .node(ns, id)?
                        .is_some_and(|node| node.has_label(label))
                    {
                        self.tx().add_label(ns, id, label)?;
                        self.stats.labels_added += 1;
                    }
                }
            }
        }
        self.refresh(row, var)
    }

    fn remove(&mut self, row: &mut Row, item: &RemoveItem) -> Result<(), QueryError> {
        let ns = self.ns;
        let var = match item {
            RemoveItem::Property { var, .. } | RemoveItem::Labels { var, .. } => var,
        };
        let Some(target) = target_of(row, var)? else {
            return Ok(());
        };
        match item {
            RemoveItem::Property {
                key: Key::Prop(name),
                ..
            } => {
                self.remove_props(&target, &[name.as_str()])?;
                self.stats.properties_set += 1;
            }
            RemoveItem::Property {
                key: Key::Meta(name),
                ..
            } => match (&target, name.as_str()) {
                (Target::Node(id), "text") => {
                    self.tx().remove_text(ns, *id)?;
                }
                (Target::Node(id), "embedding") => {
                    self.tx().remove_embedding(ns, *id)?;
                }
                (_, other) => {
                    return Err(QueryError::runtime(format!(
                        "REMOVE can drop @text and @embedding of a node, not @{other}"
                    )));
                }
            },
            RemoveItem::Labels { labels, .. } => {
                let Target::Node(id) = target else {
                    return Err(QueryError::runtime("only nodes have labels"));
                };
                for label in labels {
                    if self
                        .tx()
                        .node(ns, id)?
                        .is_some_and(|node| node.has_label(label))
                    {
                        self.tx().remove_label(ns, id, label)?;
                        self.stats.labels_removed += 1;
                    }
                }
            }
        }
        self.refresh(row, var)
    }

    fn delete(&mut self, row: &Row, expr: &Expr, detach: bool) -> Result<(), QueryError> {
        let ns = self.ns;
        let values = match self.eval(row, expr)? {
            Value::List(items) => items,
            other => vec![other],
        };
        for value in values {
            match value {
                Value::Null => {}
                Value::Node(node) => {
                    if self.deleted_nodes.insert(node.id) && self.tx().node(ns, node.id)?.is_some()
                    {
                        // DETACH takes the node out of its hyperedges;
                        // without it, a node in one is refused.
                        let policy = if detach {
                            grafeno::OnHyperEdges::Detach
                        } else {
                            grafeno::OnHyperEdges::Restrict
                        };
                        let before: Vec<grafeno::HyperEdgeId> = if detach {
                            self.tx().hyperedge_ids_of(ns, node.id, None)?
                        } else {
                            Vec::new()
                        };
                        self.tx().delete_node_with(ns, node.id, policy)?;
                        for id in before {
                            if self.tx().hyperedge(ns, id)?.is_none() {
                                self.deleted_hyperedges.insert(id);
                                self.stats.hyperedges_deleted += 1;
                            }
                        }
                        self.stats.nodes_deleted += 1;
                    }
                }
                Value::Edge(edge) => {
                    if self.deleted_edges.insert(edge.id) && self.tx().edge(ns, edge.id)?.is_some()
                    {
                        self.tx().delete_edge(ns, edge.id)?;
                        self.stats.edges_deleted += 1;
                    }
                }
                Value::HyperEdge(edge) => {
                    if self.deleted_hyperedges.insert(edge.id)
                        && self.tx().hyperedge(ns, edge.id)?.is_some()
                    {
                        self.tx().delete_hyperedge(ns, edge.id)?;
                        self.stats.hyperedges_deleted += 1;
                    }
                }
                other => {
                    return Err(QueryError::runtime(format!(
                        "DELETE needs nodes, edges or hyperedges, got a {}",
                        other.type_name()
                    )));
                }
            }
        }
        Ok(())
    }

    fn retract(&mut self, row: &Row, expr: &Expr) -> Result<(), QueryError> {
        let ns = self.ns;
        let values = match self.eval(row, expr)? {
            Value::List(items) => items,
            other => vec![other],
        };
        for value in values {
            match value {
                Value::Null => {}
                Value::Edge(edge) => {
                    if self
                        .tx()
                        .edge(ns, edge.id)?
                        .is_some_and(|e| !e.is_retracted())
                    {
                        self.tx().retract_edge(ns, edge.id)?;
                        self.stats.edges_retracted += 1;
                    }
                }
                Value::HyperEdge(edge) => {
                    if self
                        .tx()
                        .hyperedge(ns, edge.id)?
                        .is_some_and(|e| !e.is_retracted())
                    {
                        self.tx().retract_hyperedge(ns, edge.id)?;
                        self.stats.hyperedges_retracted += 1;
                    }
                }
                other => {
                    return Err(QueryError::runtime(format!(
                        "RETRACT needs edges or hyperedges, got a {}",
                        other.type_name()
                    )));
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- projection

/// A projected expression and its column name.
type Item = (Expr, String);

/// The items of a RETURN or WITH (`*` expanded to the variables) and their
/// column names.
fn projection_items(
    projection: &Projection,
    variables: &[String],
) -> Result<(Vec<Item>, Vec<String>), QueryError> {
    let mut items: Vec<Item> = Vec::new();
    if projection.star {
        if variables.is_empty() && projection.items.is_empty() {
            return Err(QueryError::runtime("`*` needs variables in scope"));
        }
        items.extend(
            variables
                .iter()
                .map(|name| (Expr::Var(name.clone()), name.clone())),
        );
    }
    for item in &projection.items {
        items.push((item.expr.clone(), item.alias.clone()));
    }
    let columns: Vec<String> = items.iter().map(|(_, alias)| alias.clone()).collect();
    let mut seen_columns = HashSet::new();
    for column in &columns {
        if !seen_columns.insert(column) {
            return Err(QueryError::runtime(format!(
                "the column `{column}` appears twice: rename one with AS"
            )));
        }
    }
    Ok((items, columns))
}

/// Evaluates a RETURN or WITH: grouping when there are aggregates, then
/// DISTINCT, ORDER BY, SKIP and LIMIT.
fn project(
    ctx: &Context,
    rows: Vec<Row>,
    projection: &Projection,
    variables: &[String],
) -> Result<(Vec<String>, Vec<Vec<Value>>), QueryError> {
    project_folded(ctx, rows, projection, variables, None)
}

/// [`project`], with the groups already folded while the rows were matched
/// (`folded`), or folded here from `rows`.
fn project_folded(
    ctx: &Context,
    rows: Vec<Row>,
    projection: &Projection,
    variables: &[String],
    folded: Option<Vec<(Vec<Value>, Row)>>,
) -> Result<(Vec<String>, Vec<Vec<Value>>), QueryError> {
    let (items, columns) = projection_items(projection, variables)?;
    // Each output row keeps a row of variables (plus the aliases) for ORDER BY.
    let mut output: Vec<(Vec<Value>, Row)> = Vec::new();
    if let Some(folded) = folded {
        output = folded;
    } else if let Some(spec) = Spec::for_projection(&items, projection.distinct) {
        let mut groups = Groups::default();
        let mut rows = rows.into_iter().peekable();
        while rows.peek().is_some() {
            let batch: Vec<Row> = rows.by_ref().take(crate::aggregate::BATCH).collect();
            groups.fold(&spec, spec.columns(ctx, batch)?)?;
        }
        output = groups.finish(&spec, ctx)?;
    } else {
        for row in rows {
            let values = items
                .iter()
                .map(|(expr, _)| eval(ctx, expr, Scope::Row(&row)))
                .collect::<Result<Vec<_>, _>>()?;
            output.push((values, row));
        }
    }

    if projection.distinct {
        let mut seen = HashSet::new();
        output.retain(|(values, _)| seen.insert(values.iter().map(Value::key).collect::<Vec<_>>()));
    }

    if !projection.order.is_empty() {
        let mut keyed = order_keys(ctx, output, projection, &items, &columns)?;
        keyed.sort_by(|(a, _), (b, _)| compare_keys(a, b, &projection.order));
        output = keyed
            .into_iter()
            .map(|(_, values)| (values, Row::new()))
            .collect();
    }

    let (skip, limit) = skip_limit(ctx, projection)?;
    let rows = output
        .into_iter()
        .skip(skip)
        .take(limit)
        .map(|(values, _)| values)
        .collect();
    Ok((columns, rows))
}

/// Rows per transaction of `CALL { … } IN TRANSACTIONS` without `OF n ROWS`.
pub const DEFAULT_BATCH_ROWS: usize = 1_000;

/// Where batches of `CALL { … } IN TRANSACTIONS` are committed: runs each
/// in a write transaction of its own ([`Batch::run`]) and says what it
/// changed. A writer that retries may run a batch more than once.
pub type Committer<'a> = dyn FnMut(Batch) -> Result<WriteStats, QueryError> + Send + 'a;

/// One batch of `CALL { … } IN TRANSACTIONS`: the subquery and the rows it
/// runs on, owned, so that a writer thread may run it (again, if its
/// transaction has to be redone).
#[derive(Clone)]
pub struct Batch {
    inner: Arc<BatchInner>,
    /// Automatic index decisions held back across the statement's batches
    /// (phase 7), when its subquery only creates.
    deferred: Option<Arc<std::sync::Mutex<grafeno::DeferredIndexes>>>,
    /// Decides them and builds their indexes instead of running rows.
    finish: bool,
}

struct BatchInner {
    query: Query,
    rows: Vec<Vec<(String, Slot)>>,
    vars: Vec<String>,
    ns: String,
    params: Params,
    limits: Limits,
}

/// A variable of a batch's row as it waits: a node or an edge by its id
/// (read again in the batch's own transaction, as it is then), anything
/// else as it is.
enum Slot {
    Node(NodeId),
    Edge(EdgeId),
    Value(Value),
}

impl Slot {
    fn of(value: Value) -> Self {
        match value {
            Value::Node(node) => Slot::Node(node.id),
            Value::Edge(edge) => Slot::Edge(edge.id),
            other => Slot::Value(other),
        }
    }
}

impl Batch {
    fn new(
        query: &Query,
        rows: Vec<Row>,
        vars: &[String],
        ns: &str,
        params: &Params,
        limits: &Limits,
    ) -> Self {
        let rows = rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|(name, value)| (name, Slot::of(value)))
                    .collect()
            })
            .collect();
        Self {
            inner: Arc::new(BatchInner {
                query: query.clone(),
                rows,
                vars: vars.to_vec(),
                ns: ns.to_owned(),
                params: params.clone(),
                limits: limits.clone(),
            }),
            deferred: None,
            finish: false,
        }
    }

    /// The rows it runs the subquery on.
    pub fn len(&self) -> usize {
        self.inner.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.rows.is_empty()
    }

    /// Runs the subquery once per row in `tx` (the caller commits it);
    /// `read` is a recent snapshot for planning. On an error the caller
    /// must discard the transaction.
    pub fn run(&self, tx: &mut WriteTx, read: &ReadTx) -> Result<WriteStats, QueryError> {
        let held = |shared: &Arc<std::sync::Mutex<grafeno::DeferredIndexes>>| {
            shared.lock().unwrap_or_else(|e| e.into_inner()).clone()
        };
        if self.finish {
            if let Some(shared) = &self.deferred {
                tx.apply_deferred_indexes(held(shared))?;
            }
            return Ok(WriteStats {
                transactions: 1,
                ..WriteStats::default()
            });
        }
        if let Some(shared) = &self.deferred {
            tx.defer_index_decisions(held(shared));
        }
        let inner = &self.inner;
        // Each node and edge as this transaction sees it; a row whose node
        // or edge went meanwhile is left out.
        let mut rows = Vec::with_capacity(inner.rows.len());
        'rows: for slots in &inner.rows {
            let mut row = Row::new();
            for (name, slot) in slots {
                let value = match slot {
                    Slot::Value(value) => value.clone(),
                    Slot::Node(id) => match tx.node(&inner.ns, *id)? {
                        Some(node) => Value::Node(Arc::new(node)),
                        None => continue 'rows,
                    },
                    Slot::Edge(id) => match tx.edge(&inner.ns, *id)? {
                        Some(edge) => Value::Edge(Arc::new(edge)),
                        None => continue 'rows,
                    },
                };
                row.insert(name.clone(), value);
            }
            rows.push(row);
        }
        tx.defer_checks();
        let mut runner = Runner::new(
            read,
            Some(tx),
            &inner.ns,
            &inner.params,
            Mode::Run,
            &inner.limits,
        )?;
        runner.apply(
            &Clause::Subquery(inner.query.clone()),
            Flow {
                rows,
                vars: inner.vars.clone(),
            },
            None,
        )?;
        let mut stats = runner.stats;
        drop(runner);
        tx.check_deferred()?;
        if let Some(shared) = &self.deferred {
            *shared.lock().unwrap_or_else(|e| e.into_inner()) = tx.take_deferred_indexes();
        }
        stats.transactions += 1;
        Ok(stats)
    }
}

/// Whether the subquery of a `CALL { … } IN TRANSACTIONS` only creates and
/// sets: its batches may hold their automatic index decisions back. One
/// that matches or merges looks records up, and needs the indexes as it
/// goes.
fn only_creates(clauses: &[Clause]) -> bool {
    clauses.iter().all(|clause| match clause {
        Clause::Unwind { .. }
        | Clause::With(_)
        | Clause::Create(_)
        | Clause::CreateHyper(_)
        | Clause::Set(_) => true,
        Clause::Foreach { body, .. } => only_creates(body),
        _ => false,
    })
}

/// Whether a statement is a `CALL { … } IN TRANSACTIONS`, which commits
/// batches of its own (run it with [`execute_in_transactions`]).
pub fn in_transactions(query: &str) -> Result<bool, QueryError> {
    let statement = crate::cache::parsed(query)?;
    Ok(statement.mode != Mode::Explain
        && statement
            .parts
            .iter()
            .any(|part| matches!(part.clauses.last(), Some(Clause::InTransactions { .. }))))
}

/// Runs a `CALL { … } IN TRANSACTIONS` statement: the clauses before it
/// read `read` (a `MATCH` right before it hands its rows over as it finds
/// them), and each batch of rows goes to `commit`, which runs it in a
/// transaction of its own and commits it before the next. A failure stops
/// the statement; the batches before it stay committed. The result has no
/// rows; its stats add up every batch's (`transactions` counts them).
pub fn execute_in_transactions(
    read: ReadTx,
    ns: &str,
    query: &str,
    params: &Params,
    limits: &Limits,
    commit: &mut Committer<'_>,
) -> Result<QueryResult, QueryError> {
    let statement = crate::cache::parsed(query)?;
    validate(&statement)?;
    if statement.mode == Mode::Explain {
        return explain(
            &statement,
            &plan_info(&read, ns)?,
            params,
            hides(limits, ns),
        );
    }
    // The rows are read first, from `read`, and kept as batches of ids;
    // the snapshot goes before the first commit. Commits while a snapshot
    // stays open cannot reuse the pages it still sees: on a million rows
    // that stalled every reader and writer for seconds.
    let mut batches: Vec<Batch> = Vec::new();
    let mut keep = |batch: Batch| -> Result<WriteStats, QueryError> {
        batches.push(batch);
        Ok(WriteStats::default())
    };
    let result = {
        let mut runner = Runner::new(&read, None, ns, params, statement.mode, limits)?;
        runner.commit = Some(&mut keep);
        runner.batch_limits = Some(limits.clone());
        runner.run(&statement)?
    };
    drop(read);
    let mut stats = result.stats;
    // A subquery that only creates: its new properties are decided after
    // the last batch, each index filled in one pass.
    let deferring = statement.parts.iter().any(|part| {
        matches!(part.clauses.last(), Some(Clause::InTransactions { query, .. }) if only_creates(&query.clauses))
    });
    let shared =
        deferring.then(|| Arc::new(std::sync::Mutex::new(grafeno::DeferredIndexes::default())));
    let finish = batches.first().map(|first| Batch {
        inner: first.inner.clone(),
        deferred: shared.clone(),
        finish: true,
    });
    for batch in &mut batches {
        batch.deferred = shared.clone();
    }
    for batch in batches {
        if limits
            .cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(QueryError::limit("the query was cancelled"));
        }
        stats.add(&commit(batch)?);
    }
    if let (Some(shared), Some(finish)) = (&shared, finish)
        && !shared.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    {
        commit(finish)?;
    }
    Ok(QueryResult { stats, ..result })
}

/// What a match right before `RETURN … ORDER BY … LIMIT n` keeps of its
/// rows: their values and sort keys, computed on the thread that matched
/// them.
pub(crate) struct TopSpec {
    items: Vec<Item>,
    columns: Vec<String>,
    projection: Projection,
    /// `SKIP + LIMIT`.
    keep: usize,
}

/// One kept row: its sort keys, its place among the matches, its values
/// and its variables (the RETURN sorts again by them).
struct TopRow {
    keys: Vec<Value>,
    seq: u64,
    values: Vec<Value>,
    row: Row,
}

impl TopSpec {
    /// Each row's values and ORDER BY keys.
    fn keyed(
        &self,
        ctx: &Context,
        rows: Vec<Row>,
    ) -> Result<Vec<(Vec<Value>, Vec<Value>, Row)>, QueryError> {
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let values = self
                .items
                .iter()
                .map(|(expr, _)| eval(ctx, expr, Scope::Row(&row)))
                .collect::<Result<Vec<_>, _>>()?;
            let mut source = row.clone();
            for (column, value) in self.columns.iter().zip(&values) {
                source.insert(column.clone(), value.clone());
            }
            let mut keys = Vec::with_capacity(self.projection.order.len());
            for (expr, _) in &self.projection.order {
                let key = match self.items.iter().position(|(item, _)| item == expr) {
                    Some(at) => values[at].clone(),
                    None => eval(ctx, expr, Scope::Row(&source))?,
                };
                keys.push(key);
            }
            out.push((keys, values, row));
        }
        Ok(out)
    }

    fn compare(&self, a: &TopRow, b: &TopRow) -> std::cmp::Ordering {
        compare_keys(&a.keys, &b.keys, &self.projection.order).then(a.seq.cmp(&b.seq))
    }
}

/// The best rows so far of a match being sorted: at most twice what the
/// RETURN keeps, cut back to it when full.
#[derive(Default)]
pub(crate) struct TopRows {
    rows: Vec<TopRow>,
    /// Rows matched, kept or not.
    seen: usize,
}

impl TopRows {
    fn add(
        &mut self,
        spec: &TopSpec,
        keyed: Vec<(Vec<Value>, Vec<Value>, Row)>,
    ) -> Result<(), QueryError> {
        for (keys, values, row) in keyed {
            let seq = self.seen as u64;
            self.seen += 1;
            self.rows.push(TopRow {
                keys,
                seq,
                values,
                row,
            });
            if self.rows.len() >= spec.keep.saturating_add(spec.keep.max(1024)) {
                self.cut(spec);
            }
        }
        Ok(())
    }

    fn cut(&mut self, spec: &TopSpec) {
        if self.rows.len() <= spec.keep {
            return;
        }
        self.rows
            .select_nth_unstable_by(spec.keep, |a, b| spec.compare(a, b));
        self.rows.truncate(spec.keep);
    }

    /// The kept rows in the order they were matched (the RETURN's stable
    /// sort then puts them as a sort of every row would).
    fn finish(mut self, spec: &TopSpec) -> Vec<(Vec<Value>, Row)> {
        self.cut(spec);
        self.rows.sort_by_key(|row| row.seq);
        self.rows
            .into_iter()
            .map(|row| (row.values, row.row))
            .collect()
    }
}

/// An output row's ORDER BY keys, then its values.
pub(crate) type Keyed = (Vec<Value>, Vec<Value>);

/// Each output row's ORDER BY keys, with its values.
fn order_keys(
    ctx: &Context,
    output: Vec<(Vec<Value>, Row)>,
    projection: &Projection,
    items: &[Item],
    columns: &[String],
) -> Result<Vec<Keyed>, QueryError> {
    let mut keyed = Vec::with_capacity(output.len());
    for (values, mut source) in output {
        for (column, value) in columns.iter().zip(&values) {
            source.insert(column.clone(), value.clone());
        }
        let mut keys = Vec::with_capacity(projection.order.len());
        for (expr, _) in &projection.order {
            // An ORDER BY item that repeats a projected item (aggregates
            // included) uses its value.
            let key = match items.iter().position(|(item, _)| item == expr) {
                Some(at) => values[at].clone(),
                None => eval(ctx, expr, Scope::Row(&source))?,
            };
            keys.push(key);
        }
        keyed.push((keys, values));
    }
    Ok(keyed)
}

/// How two rows' ORDER BY keys compare.
fn compare_keys(a: &[Value], b: &[Value], order: &[(Expr, bool)]) -> std::cmp::Ordering {
    for ((left, right), (_, descending)) in a.iter().zip(b).zip(order) {
        let ordering = sort_order(left, right);
        let ordering = if *descending {
            ordering.reverse()
        } else {
            ordering
        };
        if !ordering.is_eq() {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}

/// A projection's SKIP (0 without one) and LIMIT (`usize::MAX`).
fn skip_limit(ctx: &Context, projection: &Projection) -> Result<(usize, usize), QueryError> {
    let empty = Row::new();
    let count = |expr: &Option<Expr>, what: &str| -> Result<Option<usize>, QueryError> {
        let Some(expr) = expr else { return Ok(None) };
        match eval(ctx, expr, Scope::Row(&empty))? {
            Value::Int(n) if n >= 0 => Ok(Some(n as usize)),
            other => Err(QueryError::runtime(format!(
                "{what} needs a non-negative integer, got {}",
                other.to_json()
            ))),
        }
    };
    Ok((
        count(&projection.skip, "SKIP")?.unwrap_or(0),
        count(&projection.limit, "LIMIT")?.unwrap_or(usize::MAX),
    ))
}

// ---------------------------------------------------------------- EXPLAIN

/// The plan as a table: one row per step.
/// Whether a plan must not show counts: they come from every record of the
/// namespace, and some are hidden from the caller (14.4).
fn hides(limits: &Limits, ns: &str) -> bool {
    limits.view.as_ref().is_some_and(|view| view.per_record(ns))
}

/// `details` without the counts of nodes the planner read in statistics
/// (`…, 1200 nodes)` and `…, ~40 nodes)` become `…)`).
fn without_counts(details: &str) -> String {
    let mut out = String::with_capacity(details.len());
    let mut rest = details;
    while let Some(at) = rest.find(", ") {
        let (before, after) = rest.split_at(at);
        out.push_str(before);
        let tail = &after[2..];
        let digits = tail.trim_start_matches('~');
        let number = digits.len()
            - digits
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .len();
        if number > 0 && digits[number..].starts_with(" nodes)") {
            rest = &digits[number + " nodes".len()..];
        } else {
            out.push_str(", ");
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn explain(
    statement: &Statement,
    info: &PlanInfo,
    params: &Params,
    hide: bool,
) -> Result<QueryResult, QueryError> {
    let value_of = |expr: &Expr| constant(expr, Some(params));
    if let Some(schema) = &statement.schema {
        let details = match schema {
            Schema::Create { def, .. } => format!(
                "{} on {}, filled from the {}s with the label{}{}",
                if def.required {
                    "key constraint"
                } else if def.unique {
                    "unique constraint"
                } else if def.fuzzy {
                    "fuzzy index"
                } else if def.fulltext.is_some() {
                    "full-text index"
                } else if def.vector.is_some() {
                    "vector index"
                } else {
                    "index"
                },
                def.describe(),
                def.kind().name(),
                if def.labels().len() > 1 { "s" } else { "" },
                if def.unique {
                    ", refused if they break it"
                } else {
                    ""
                }
            ),
            Schema::Constrain { constraint, .. } => format!(
                "constraint on {}{}, checked against the current {}",
                match constraint.kind() {
                    grafeno::RecordKind::Edge => "[:",
                    grafeno::RecordKind::HyperEdge => "hyperedges :",
                    grafeno::RecordKind::Node => ":",
                },
                constraint.label(),
                match constraint.kind() {
                    grafeno::RecordKind::Edge => "facts",
                    grafeno::RecordKind::HyperEdge => "hyperedges",
                    grafeno::RecordKind::Node => "nodes",
                }
            ),
            Schema::Drop { name, .. } => format!("drop {name}"),
            Schema::Show { .. } => "list the indexes".into(),
            Schema::ShowNamespaces => "list the namespaces".into(),
            Schema::ShowAliases => "list the aliases".into(),
            Schema::ShowSettings => "list the server's settings".into(),
            Schema::MatchRule(op) => match op {
                crate::ast::MatchRuleOp::Show => "list the match rules".into(),
                crate::ast::MatchRuleOp::Create { label, .. } => {
                    format!("declare the match rule of :{label}")
                }
                crate::ast::MatchRuleOp::Drop { label, .. } => {
                    format!("drop the match rule of :{label}")
                }
                crate::ast::MatchRuleOp::Train { label, .. } => format!(
                    "train the match rule of :{label} on its nodes (it reads a sample of them) and store it"
                ),
            },
            Schema::Server(crate::ast::ServerOp::Set { key, .. }) => {
                format!("set the setting {key}")
            }
            Schema::Server(crate::ast::ServerOp::Reset { key }) => {
                format!("reset the setting {key}")
            }
            Schema::Events(EventsOp::Show) => "list the event subscriptions".into(),
            Schema::Events(EventsOp::Create { name, .. }) => {
                format!("create the event subscription {name:?}")
            }
            Schema::Events(EventsOp::Drop { name, .. }) => {
                format!("drop the event subscription {name:?}")
            }
            Schema::Namespace(op) => match op {
                NamespaceOp::Create { name, .. } => format!("create the namespace {name:?}"),
                NamespaceOp::Alter { name, .. } => format!("change the comment of {name:?}"),
                NamespaceOp::Drop { name, .. } => {
                    format!("drop the namespace {name:?} and everything in it")
                }
                NamespaceOp::CreateAlias { name, target, .. } => {
                    format!("create the alias {name:?} for {target:?}")
                }
                NamespaceOp::AlterAlias { name, target } => {
                    format!("point the alias {name:?} at {target:?}")
                }
                NamespaceOp::DropAlias { name, .. } => format!("drop the alias {name:?}"),
            },
            Schema::Access(access) => access.describe(),
        };
        return Ok(QueryResult {
            columns: vec!["step".into(), "operation".into(), "details".into()],
            rows: vec![vec![
                Value::Int(1),
                Value::Str("SCHEMA".into()),
                Value::Str(details),
            ]],
            stats: WriteStats::default(),
            profile: None,
            trace: None,
        });
    }
    let (estimates, _) = crate::cost::estimate(statement, info, &value_of);
    let mut steps: Vec<(String, String)> = Vec::new();
    for (index, part) in statement.parts.iter().enumerate() {
        if index > 0 {
            let all = statement.union_all[index - 1];
            steps.push((
                if all { "UNION ALL" } else { "UNION" }.into(),
                if all {
                    "rows of both parts".into()
                } else {
                    "distinct rows of both parts".into()
                },
            ));
        }
        let mut bound = HashSet::new();
        for clause in &part.clauses {
            steps.push((
                clause.name().into(),
                describe(clause, &bound, info, &value_of),
            ));
            bound.extend(clause_variables(clause));
        }
    }
    Ok(QueryResult {
        columns: ["step", "operation", "details", "rows", "cost"]
            .map(String::from)
            .to_vec(),
        rows: steps
            .into_iter()
            .zip(estimates)
            .enumerate()
            .map(|(index, ((operation, details), estimate))| {
                let details = if hide {
                    without_counts(&details)
                } else {
                    details
                };
                vec![
                    Value::Int(index as i64 + 1),
                    Value::Str(operation),
                    Value::Str(details),
                    if hide {
                        Value::Null
                    } else {
                        Value::Float(estimate.rows.round())
                    },
                    if hide {
                        Value::Null
                    } else {
                        Value::Float(estimate.cost.round())
                    },
                ]
            })
            .collect(),
        stats: WriteStats::default(),
        profile: None,
        trace: None,
    })
}

/// A cost as people read it: `12 400`, `3.1e9`.
fn show_cost(cost: f64) -> String {
    if cost < 1e7 {
        format!("{cost:.0}")
    } else {
        format!("{cost:.1e}")
    }
}

/// Variables a clause binds, for planning the clauses after it.
fn clause_variables(clause: &Clause) -> Vec<String> {
    match clause {
        Clause::Match { patterns, .. } | Clause::Create(patterns) => patterns
            .iter()
            .flat_map(Pattern::variables)
            .map(str::to_owned)
            .collect(),
        Clause::Merge { pattern, .. } => {
            pattern.variables().into_iter().map(str::to_owned).collect()
        }
        Clause::MatchHyper { pattern, .. }
        | Clause::CreateHyper(pattern)
        | Clause::MergeHyper { pattern, .. } => {
            pattern.variables().into_iter().map(str::to_owned).collect()
        }
        Clause::Unwind { var, .. } => vec![var.clone()],
        Clause::With(projection) => projection
            .items
            .iter()
            .map(|item| item.alias.clone())
            .collect(),
        Clause::Call(call) => yielded(call)
            .map(|items| items.into_iter().map(|(_, alias)| alias).collect())
            .unwrap_or_default(),
        Clause::Subquery(query) => match query.clauses.last() {
            Some(Clause::Return(projection)) => projection
                .items
                .iter()
                .map(|item| item.alias.clone())
                .collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn node_text(node: &NodePattern) -> String {
    let mut text = String::from("(");
    text.push_str(node.var.as_deref().unwrap_or(""));
    for label in &node.labels {
        text.push(':');
        text.push_str(label);
    }
    if !node.props.is_empty() {
        let keys: Vec<String> = node
            .props
            .iter()
            .map(|(key, _)| match key {
                Key::Prop(name) => name.clone(),
                Key::Meta(name) => format!("@{name}"),
            })
            .collect();
        text.push_str(&format!(" {{{}}}", keys.join(", ")));
    }
    text.push(')');
    text
}

fn rel_text(rel: &RelPattern, direction: Direction) -> String {
    let mut inner = rel.var.clone().unwrap_or_default();
    if !rel.labels.is_empty() {
        inner.push(':');
        inner.push_str(&rel.labels.join("|"));
    }
    if let Some((min, max)) = rel.length {
        inner.push_str(&match max {
            Some(max) => format!("*{min}..{max}"),
            None => format!("*{min}.."),
        });
    }
    let body = if inner.is_empty() {
        String::new()
    } else {
        format!("[{inner}]")
    };
    match direction {
        Direction::Out => format!("-{body}->"),
        Direction::In => format!("<-{body}-"),
        Direction::Both => format!("-{body}-"),
    }
}

/// How a pattern is matched: where it starts, then each expansion.
fn describe_pattern(
    pattern: &Pattern,
    bound: &HashSet<String>,
    conditions: &[&Expr],
    info: &PlanInfo,
    value_of: ValueOf,
) -> String {
    let nodes = pattern.nodes();
    let is_bound = |var: &str| bound.contains(var);
    let (anchor, source, _) = plan_anchor(pattern, &is_bound, conditions, info, value_of);
    let mut parts = vec![source.describe(&node_text(nodes[anchor]))];
    for step in anchor..pattern.steps.len() {
        let (rel, target) = &pattern.steps[step];
        parts.push(format!(
            "expand {}{}",
            rel_text(rel, rel.direction),
            node_text(target)
        ));
    }
    for step in (0..anchor).rev() {
        let (rel, _) = &pattern.steps[step];
        parts.push(format!(
            "expand {}{}",
            rel_text(rel, reverse(rel.direction)),
            node_text(nodes[step])
        ));
    }
    parts.join(", ")
}

fn describe(
    clause: &Clause,
    bound: &HashSet<String>,
    info: &PlanInfo,
    value_of: ValueOf,
) -> String {
    let projection_text = |projection: &Projection| {
        let mut parts = Vec::new();
        if projection.star {
            parts.push("*".to_owned());
        }
        parts.extend(projection.items.iter().map(|item| item.alias.clone()));
        let mut text = parts.join(", ");
        if projection
            .items
            .iter()
            .any(|item| item.expr.has_aggregate())
        {
            text.push_str("; aggregates");
        }
        if projection.distinct {
            text.push_str("; distinct");
        }
        if !projection.order.is_empty() {
            text.push_str("; sort");
        }
        if projection.skip.is_some() || projection.limit.is_some() {
            text.push_str("; skip/limit");
        }
        if projection.filter.is_some() {
            text.push_str("; filter");
        }
        text
    };
    match clause {
        Clause::Match {
            patterns,
            valid_at,
            known_at,
            filter,
            ..
        } => {
            let mut bound = bound.clone();
            let mut parts = Vec::new();
            let conditions: Vec<&Expr> = filter.as_ref().map(conjuncts).unwrap_or_default();
            let order = order_patterns(
                patterns,
                &|var| bound.contains(var),
                &conditions,
                info,
                value_of,
            );
            for index in order {
                let pattern = &patterns[index];
                parts.push(describe_pattern(
                    pattern,
                    &bound,
                    &conditions,
                    info,
                    value_of,
                ));
                bound.extend(pattern.variables().into_iter().map(str::to_owned));
            }
            let mut text = parts.join("; ");
            if valid_at.is_some() {
                text.push_str("; edges valid at a time");
            }
            if known_at.is_some() {
                text.push_str("; edges known at a time");
            }
            if filter.is_some() {
                text.push_str("; filter (WHERE)");
            }
            text
        }
        Clause::MatchHyper {
            pattern,
            valid_at,
            known_at,
            filter,
            ..
        } => {
            let conditions = filter
                .as_ref()
                .map(crate::plan::conjuncts)
                .unwrap_or_default();
            let anchor = crate::hyper::Anchor::of(
                pattern,
                &|var| bound.contains(var),
                &conditions,
                &info.indexes,
            );
            let mut text = anchor.describe(pattern);
            if valid_at.is_some() {
                text.push_str("; valid at a time");
            }
            if known_at.is_some() {
                text.push_str("; known at a time");
            }
            if filter.is_some() {
                text.push_str("; filter (WHERE)");
            }
            text
        }
        Clause::CreateHyper(pattern) => format!(
            "a hyperedge :{} of {} bound node(s)",
            pattern.labels.join(""),
            pattern.members.len()
        ),
        Clause::MergeHyper {
            pattern,
            on_create,
            on_match,
        } => format!(
            "match or create a hyperedge :{} of exactly {} bound node(s) (incidence index); {} ON CREATE, {} ON MATCH item(s)",
            pattern.labels.join(""),
            pattern.members.len(),
            on_create.len(),
            on_match.len()
        ),
        Clause::Unwind { var, .. } => format!("one row per item, as {var}"),
        Clause::With(projection) | Clause::Return(projection) => projection_text(projection),
        Clause::Call(call) => {
            let columns = yielded(call)
                .map(|items| {
                    items
                        .into_iter()
                        .map(|(_, alias)| alias)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let mut text = format!("{}() yields {columns}", call.name);
            if call.filter.is_some() {
                text.push_str("; filter (WHERE)");
            }
            text
        }
        Clause::Create(patterns) => format!("{} pattern(s)", patterns.len()),
        Clause::Merge {
            pattern,
            on_create,
            on_match,
        } => format!(
            "match or create: {}; {} ON CREATE, {} ON MATCH item(s)",
            describe_pattern(pattern, bound, &[], info, value_of),
            on_create.len(),
            on_match.len()
        ),
        Clause::Set(items) => format!("{} item(s)", items.len()),
        Clause::Remove(items) => format!("{} item(s)", items.len()),
        Clause::Delete { exprs: items, .. } | Clause::Retract(items) => {
            format!("{} value(s)", items.len())
        }
        Clause::Foreach { var, body, .. } => format!(
            "for each {var}: {}",
            body.iter().map(Clause::name).collect::<Vec<_>>().join(", ")
        ),
        Clause::InTransactions { query, .. } => format!(
            "in batches of rows, each in its own transaction: {}",
            query
                .clauses
                .iter()
                .map(Clause::name)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Clause::Subquery(query) => format!(
            "once per row: {}",
            query
                .clauses
                .iter()
                .map(Clause::name)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod hiding {
    #[test]
    fn plans_lose_their_counts() {
        assert_eq!(
            super::without_counts("start at n (scan of :Person, 1200 nodes)"),
            "start at n (scan of :Person)"
        );
        assert_eq!(
            super::without_counts("start at n (index i: n.k = …, ~40 nodes), then a, b"),
            "start at n (index i: n.k = …), then a, b"
        );
    }
}
