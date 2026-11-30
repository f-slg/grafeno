//! Entity resolution: deciding whether a record and a node (or two nodes)
//! are the same thing, by rules declared per label.
//!
//! A [`MatchRule`] says which properties identify (strong keys: equal
//! means the same, different means not), which properties compare and
//! how ([`Measure`]) and how much each weighs, and two thresholds: from
//! `same` on, a pair is the same thing; from `review` on, someone (a
//! person, an agent) should look. Shared neighbors can count as one more
//! field. Every score comes with its fields, so a decision can be
//! explained and checked.
//!
//! Candidates come from the indexes on the rule's properties: a fuzzy
//! index finds similar text, an exact index equal values, so a record is
//! compared with a few nodes, not with every node of the label.
//!
//! Two models turn the fields into a score. `weighted` averages their
//! similarities by weight. `fellegi_sunter` is the probabilistic record
//! linkage of patient and person indexes: each field agrees, partly agrees
//! or disagrees, each level weighs `log2(m / u)` bits (how much likelier it
//! is between records of one thing than of two), a value as common as
//! "GARCIA" weighs less than a rare one, and the sum of the bits with the
//! prior gives the probability of a match. [`ReadTx::train_match_rule`]
//! estimates `u` from random pairs and `m` by expectation maximization.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use grafeno_core::{Error, Node, NodeId, Props, Result, Value};
use redb::{ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

use crate::db::{ReadTx, WriteTx};
use crate::index::IndexRange;
use crate::store::{decode, encode, storage};
use crate::textsim::Measure;
use crate::traverse::{Direction, EdgeFilter};

/// `(ns, label) -> MatchRule` (JSON).
pub(crate) const MATCH_RULES: TableDefinition<(&str, &str), &[u8]> =
    TableDefinition::new("match_rules");

/// Nodes of a label compared at most when no index finds candidates.
pub const SCAN_LIMIT: usize = 20_000;

/// Nodes a value of an exact index may give as candidates: a value held
/// by more (a sex, a country) says nothing and gives none.
pub const BLOCK_LIMIT: usize = 1_000;

fn block_limit() -> usize {
    BLOCK_LIMIT
}

/// One blocking pass: the nodes whose keys equal the record's are
/// candidates. Keys are properties or functions of them
/// (`phonetic_es(first_word(surname))`, `year(born_on)`; see
/// [`crate::blocking`]). Given as a list of keys, or as `{keys, limit}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BlockingPass {
    pub keys: Vec<String>,
    /// A block of more nodes than this is too common to say anything and
    /// gives no candidates ([`BLOCK_LIMIT`] by default).
    #[serde(default = "block_limit")]
    pub limit: usize,
}

impl<'de> Deserialize<'de> for BlockingPass {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Keys(Vec<String>),
            Full {
                keys: Vec<String>,
                #[serde(default = "block_limit")]
                limit: usize,
            },
        }
        Ok(match Wire::deserialize(deserializer)? {
            Wire::Keys(keys) => Self {
                keys,
                limit: BLOCK_LIMIT,
            },
            Wire::Full { keys, limit } => Self { keys, limit },
        })
    }
}

/// From this similarity on, a field agrees (Fellegi-Sunter).
pub const AGREE: f64 = 0.92;
/// From this similarity on (below [`AGREE`]), a field partly agrees.
pub const PARTIAL: f64 = 0.75;
/// How often a field agrees, partly agrees and disagrees between records
/// of the same thing, until trained.
pub const DEFAULT_M: [f64; 3] = [0.9, 0.07, 0.03];
/// The same between records of different things, until trained.
pub const DEFAULT_U: [f64; 3] = [0.01, 0.04, 0.95];

/// How one property compares. Several fields may compare one property
/// with different measures (a name by Jaro-Winkler and by its sound),
/// each with its weight.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldRule {
    pub key: String,
    #[serde(flatten)]
    pub measure: Measure,
    /// `weighted`: its share of the score, against the other fields
    /// present in both. `fellegi_sunter`: what its bits are multiplied by.
    #[serde(default = "one")]
    pub weight: f64,
    /// `weighted`: added to its similarity (kept within 0 and 1).
    /// `fellegi_sunter`: bits added when the field is compared.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bias: f64,
    /// `fellegi_sunter`: the similarity from which the field agrees
    /// ([`AGREE`] by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agree: Option<f64>,
    /// `fellegi_sunter`: the similarity from which it partly agrees
    /// ([`PARTIAL`] by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<f64>,
    /// `fellegi_sunter`: how often it agrees, partly agrees and disagrees
    /// between records of the same thing ([`DEFAULT_M`] until trained).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m: Option<[f64; 3]>,
    /// `fellegi_sunter`: the same between records of different things
    /// ([`DEFAULT_U`] until trained).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub u: Option<[f64; 3]>,
    /// `fellegi_sunter`: an equal value weighs by how common it is among
    /// the label's nodes (an exact index on the property counts them).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub frequency: bool,
}

impl FieldRule {
    /// A field compared by `measure`, weight 1.
    pub fn new(key: impl Into<String>, measure: Measure) -> Self {
        Self {
            key: key.into(),
            measure,
            weight: 1.0,
            bias: 0.0,
            agree: None,
            partial: None,
            m: None,
            u: None,
            frequency: false,
        }
    }

    /// 0 agrees, 1 partly agrees, 2 disagrees.
    fn level(&self, similarity: f64) -> usize {
        if similarity >= self.agree.unwrap_or(AGREE) {
            0
        } else if similarity >= self.partial.unwrap_or(PARTIAL) {
            1
        } else {
            2
        }
    }

    fn m(&self) -> [f64; 3] {
        self.m.unwrap_or(DEFAULT_M)
    }

    fn u(&self) -> [f64; 3] {
        self.u.unwrap_or(DEFAULT_U)
    }

    /// Its similarity between two values (the best pair of two lists);
    /// `None` when either side has nothing to compare.
    fn similarity(&self, a: &Value, b: &Value) -> Option<f64> {
        let (xs, ys) = (texts(a), texts(b));
        if xs.is_empty() || ys.is_empty() {
            return None;
        }
        Some(
            xs.iter()
                .flat_map(|x| ys.iter().map(move |y| self.measure.compare(x, y)))
                .fold(0.0, f64::max),
        )
    }
}

fn one() -> f64 {
    1.0
}

fn is_zero(x: &f64) -> bool {
    *x == 0.0
}

/// How a rule turns its fields into a score.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Model {
    /// The similarities averaged by weight.
    #[default]
    Weighted,
    /// Bits of evidence per field level, summed with the prior into the
    /// probability of a match.
    FellegiSunter,
}

fn is_weighted(model: &Model) -> bool {
    *model == Model::Weighted
}

fn same_default() -> f64 {
    0.9
}

fn review_default() -> f64 {
    0.75
}

/// How to tell whether two nodes of a label are the same thing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchRule {
    pub label: String,
    /// Properties that identify: equal values decide "same", different
    /// values "different", whatever the other fields say.
    #[serde(default)]
    pub strong_keys: Vec<String>,
    #[serde(default)]
    pub fields: Vec<FieldRule>,
    /// The weight of shared neighbors (Jaccard of the neighbor sets) as one
    /// more field, when both sides have neighbors; 0 leaves the graph out.
    #[serde(default)]
    pub neighbors: f64,
    /// From this score on: the same thing.
    #[serde(default = "same_default")]
    pub same: f64,
    /// From this score on (below `same`): to review.
    #[serde(default = "review_default")]
    pub review: f64,
    /// How the fields make the score.
    #[serde(default, skip_serializing_if = "is_weighted")]
    pub model: Model,
    /// `fellegi_sunter`: the probability that two nodes of the label taken
    /// at random are the same thing; one over the label's nodes by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior: Option<f64>,
    /// Added to the score (`weighted`, kept within 0 and 1) or to the
    /// match weight in bits (`fellegi_sunter`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bias: f64,
    /// Blocking passes: the candidates of a record are the nodes that
    /// share every key of a pass with it, over all passes. Without any,
    /// candidates come from the indexes on the rule's properties.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking: Vec<BlockingPass>,
}

impl MatchRule {
    /// The blocking indexes of the rule's passes.
    pub fn blocking_indexes(&self) -> Result<Vec<crate::IndexDef>> {
        self.blocking
            .iter()
            .map(|pass| crate::IndexDef::blocking(&self.label, &pass.keys))
            .collect()
    }

    /// A rule for `label` with these fields, by weight, thresholds 0.9
    /// and 0.75.
    pub fn new(label: impl Into<String>, fields: Vec<FieldRule>) -> Self {
        Self {
            label: label.into(),
            strong_keys: Vec::new(),
            fields,
            neighbors: 0.0,
            same: same_default(),
            review: review_default(),
            model: Model::Weighted,
            prior: None,
            bias: 0.0,
            blocking: Vec::new(),
        }
    }
}

impl MatchRule {
    fn check(&self) -> Result<()> {
        crate::store::check_label(&self.label)?;
        if self.fields.is_empty() && self.strong_keys.is_empty() {
            return Err(Error::Invalid(
                "a match rule needs fields to compare or strong keys".into(),
            ));
        }
        let weights = self
            .fields
            .iter()
            .map(|field| field.weight)
            .chain([self.neighbors]);
        if weights.clone().any(|w| !w.is_finite() || w < 0.0) {
            return Err(Error::Invalid("weights are numbers from 0 up".into()));
        }
        if !self.bias.is_finite() || self.fields.iter().any(|f| !f.bias.is_finite()) {
            return Err(Error::Invalid("a bias is a finite number".into()));
        }
        for pass in &self.blocking {
            if pass.keys.is_empty() || pass.limit == 0 {
                return Err(Error::Invalid(
                    "a blocking pass has keys and a limit above 0".into(),
                ));
            }
            for key in &pass.keys {
                crate::blocking::parse(key)?;
            }
        }
        if self.prior.is_some_and(|p| !(p > 0.0 && p < 1.0)) {
            return Err(Error::Invalid(
                "the prior is a probability between 0 and 1".into(),
            ));
        }
        for field in &self.fields {
            let agree = field.agree.unwrap_or(AGREE);
            let partial = field.partial.unwrap_or(PARTIAL);
            if !(0.0..=1.0).contains(&agree) || !(0.0..=1.0).contains(&partial) || partial > agree {
                return Err(Error::Invalid(format!(
                    "{}: agree and partial go from 0 to 1, with partial at most agree",
                    field.key
                )));
            }
            if [field.m, field.u]
                .iter()
                .flatten()
                .flatten()
                .any(|p| !(*p > 0.0 && *p < 1.0))
            {
                return Err(Error::Invalid(format!(
                    "{}: m and u are three probabilities between 0 and 1 (agree, partial, disagree)",
                    field.key
                )));
            }
        }
        if !(0.0..=1.0).contains(&self.review)
            || !(0.0..=1.0).contains(&self.same)
            || self.review > self.same
        {
            return Err(Error::Invalid(
                "thresholds go from 0 to 1, with review at most same".into(),
            ));
        }
        Ok(())
    }
}

/// What a comparison decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Same,
    Review,
    Different,
}

/// How far a field agreed (Fellegi-Sunter).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Agree,
    Partial,
    Disagree,
}

/// How one field compared.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldScore {
    pub key: String,
    #[serde(flatten)]
    pub measure: Measure,
    pub record: Value,
    pub node: Value,
    pub similarity: f64,
    pub weight: f64,
    /// `fellegi_sunter`: its level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
    /// `fellegi_sunter`: the bits it added (negative against a match).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bits: Option<f64>,
}

/// A node compared with a record, and why it scored what it did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Match {
    pub node: NodeId,
    pub score: f64,
    pub decision: Decision,
    /// The strong key that decided, if one did.
    pub decided_by: Option<String>,
    pub fields: Vec<FieldScore>,
    /// Shared neighbors (0 to 1), when the rule counts them.
    pub neighbors: Option<f64>,
    /// `fellegi_sunter`: the match weight, in bits (the prior's included);
    /// the score is `1 / (1 + 2^-bits)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bits: Option<f64>,
    /// The blocking passes that found it (their places in the rule).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub passes: Vec<usize>,
}

/// What a score may know of the label beyond the two records.
#[derive(Clone, Debug, Default)]
pub struct ScoreContext {
    /// How many nodes the label has (the default prior is one over it).
    pub nodes: Option<u64>,
    /// For the fields weighed by frequency: the share of the label's nodes
    /// that hold the record's value, by property.
    pub frequencies: HashMap<String, f64>,
}

/// What to look for: a label, properties, and the record's neighbors
/// (nodes it is linked to), if known.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    pub label: String,
    #[serde(default)]
    pub props: Props,
    #[serde(default)]
    pub neighbors: Vec<NodeId>,
}

/// A value as text for a measure: strings as they are, numbers and
/// booleans written out; lists and maps are not compared.
fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn texts(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().filter_map(as_text).collect(),
        other => as_text(other).into_iter().collect(),
    }
}

fn same_key(a: &Value, b: &Value) -> bool {
    let norm = |v: &Value| as_text(v).map(|s| s.trim().to_lowercase());
    a == b || (norm(a).is_some() && norm(a) == norm(b))
}

/// Scores `node` against the record, under `rule`, knowing nothing of
/// the label (see [`score_in`]).
pub fn score(
    rule: &MatchRule,
    record: &Props,
    record_neighbors: Option<&HashSet<NodeId>>,
    node: &Node,
    node_neighbors: Option<&HashSet<NodeId>>,
) -> Match {
    score_in(
        rule,
        record,
        record_neighbors,
        node,
        node_neighbors,
        &ScoreContext::default(),
    )
}

/// Scores `node` against the record, under `rule`, with what is known of
/// the label (its size, how common the record's values are).
pub fn score_in(
    rule: &MatchRule,
    record: &Props,
    record_neighbors: Option<&HashSet<NodeId>>,
    node: &Node,
    node_neighbors: Option<&HashSet<NodeId>>,
    context: &ScoreContext,
) -> Match {
    let decide = |score: f64| {
        if score >= rule.same {
            Decision::Same
        } else if score >= rule.review {
            Decision::Review
        } else {
            Decision::Different
        }
    };
    for key in &rule.strong_keys {
        if let (Some(a), Some(b)) = (record.get(key), node.props.get(key))
            && !a.is_null()
            && !b.is_null()
        {
            let same = same_key(a, b);
            return Match {
                node: node.id,
                score: if same { 1.0 } else { 0.0 },
                decision: if same {
                    Decision::Same
                } else {
                    Decision::Different
                },
                decided_by: Some(key.clone()),
                fields: Vec::new(),
                neighbors: None,
                bits: None,
                passes: Vec::new(),
            };
        }
    }
    let fs = rule.model == Model::FellegiSunter;
    let mut bits = 0.0;
    if fs {
        let prior = rule
            .prior
            .or_else(|| context.nodes.filter(|n| *n > 1).map(|n| 1.0 / n as f64))
            .unwrap_or(1e-6)
            .clamp(1e-15, 1.0 - 1e-15);
        bits = (prior / (1.0 - prior)).log2() + rule.bias;
    }
    let mut fields = Vec::new();
    let (mut total, mut weights) = (0.0, 0.0);
    for field in &rule.fields {
        let (Some(a), Some(b)) = (record.get(&field.key), node.props.get(&field.key)) else {
            continue;
        };
        // The best pair, for list properties such as aliases.
        let Some(similarity) = field.similarity(a, b) else {
            continue;
        };
        let (mut level, mut field_bits) = (None, None);
        if fs {
            let at = field.level(similarity);
            let m = field.m()[at];
            let mut u = field.u()[at];
            // An equal value weighs by how rare it is.
            if at == 0
                && field.frequency
                && same_key(a, b)
                && let Some(share) = context.frequencies.get(&field.key)
            {
                u = *share;
            }
            let added = field.weight * (m.max(1e-12) / u.max(1e-12)).log2() + field.bias;
            bits += added;
            level = Some([Level::Agree, Level::Partial, Level::Disagree][at]);
            field_bits = Some(added);
        } else {
            total += (similarity + field.bias).clamp(0.0, 1.0) * field.weight;
            weights += field.weight;
        }
        fields.push(FieldScore {
            key: field.key.clone(),
            measure: field.measure,
            record: a.clone(),
            node: b.clone(),
            similarity,
            weight: field.weight,
            level,
            bits: field_bits,
        });
    }
    let mut neighbors = None;
    if rule.neighbors > 0.0
        && let (Some(x), Some(y)) = (record_neighbors, node_neighbors)
        // No neighbors on one side says nothing either way.
        && !x.is_empty()
        && !y.is_empty()
    {
        let shared = x.intersection(y).count() as f64 / x.union(y).count() as f64;
        if fs {
            // Shared neighbors add up to `neighbors` bits.
            bits += shared * rule.neighbors;
        } else {
            total += shared * rule.neighbors;
            weights += rule.neighbors;
        }
        neighbors = Some(shared);
    }
    let score = if fs {
        1.0 / (1.0 + (-bits).exp2())
    } else if weights > 0.0 {
        (total / weights + rule.bias).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Match {
        node: node.id,
        score,
        decision: decide(score),
        decided_by: None,
        fields,
        neighbors,
        bits: fs.then_some(bits),
        passes: Vec::new(),
    }
}

fn rules_in(
    table: &impl ReadableTable<(&'static str, &'static str), &'static [u8]>,
    ns: &str,
) -> Result<Vec<MatchRule>> {
    let mut out = Vec::new();
    for item in table.range((ns, "")..).map_err(storage)? {
        let (key, value) = item.map_err(storage)?;
        if key.value().0 != ns {
            break;
        }
        out.push(decode(value.value())?);
    }
    Ok(out)
}

impl ReadTx {
    /// The match rules of a namespace, by label.
    pub fn match_rules(&self, ns: &str) -> Result<Vec<MatchRule>> {
        rules_in(&self.match_rules, ns)
    }

    pub fn match_rule(&self, ns: &str, label: &str) -> Result<Option<MatchRule>> {
        self.match_rules
            .get((ns, label))
            .map_err(storage)?
            .map(|guard| decode(guard.value()))
            .transpose()
    }

    fn neighbor_set(&self, ns: &str, node: NodeId) -> Result<HashSet<NodeId>> {
        Ok(self
            .neighbor_ids(ns, node, Direction::Both, &EdgeFilter::any())?
            .into_iter()
            .map(|(_, other)| other)
            .collect())
    }

    /// Nodes that may be the record of `probe`, best first, each with its
    /// score, decision and fields, under the rule of `probe.label` (or
    /// `rule`, to try one without storing it). Candidates come from the
    /// indexes on the rule's keys: equal strong keys and field values
    /// (exact indexes) and similar texts (fuzzy indexes); without any, the
    /// first [`SCAN_LIMIT`] nodes of the label are compared. `exclude`
    /// leaves a node out (the probe itself, for deduplication).
    pub fn find_matches(
        &self,
        ns: &str,
        probe: &Probe,
        rule: Option<&MatchRule>,
        limit: usize,
        exclude: Option<NodeId>,
    ) -> Result<Vec<Match>> {
        let stored;
        let rule = match rule {
            Some(rule) => rule,
            None => {
                stored = self.match_rule(ns, &probe.label)?.ok_or_else(|| {
                    Error::Invalid(format!(
                        "no match rule for :{}; declare one first",
                        probe.label
                    ))
                })?;
                &stored
            }
        };
        let defs = self.index_defs(ns)?;
        let index = |key: &str, fuzzy: bool| {
            defs.iter().find(|def| {
                def.is_simple() && def.label == rule.label && def.key == key && def.fuzzy == fuzzy
            })
        };
        let mut candidates: BTreeSet<NodeId> = BTreeSet::new();
        let mut found_by: HashMap<NodeId, Vec<usize>> = HashMap::new();
        let mut indexed = false;
        // Blocking passes, when the rule has them: the nodes sharing every
        // key of a pass, a block too common left out.
        for (at, pass) in rule.blocking.iter().enumerate() {
            indexed = true;
            let Some(values) = crate::blocking::keys_of(&pass.keys, &probe.props) else {
                continue;
            };
            let name = crate::index::blocking_index_name(&rule.label, &pass.keys);
            let block = self.blocking_lookup(ns, &name, &values, pass.limit.saturating_add(1))?;
            if block.len() > pass.limit {
                continue;
            }
            for id in block {
                candidates.insert(id);
                found_by.entry(id).or_default().push(at);
            }
        }
        let keys = rule
            .strong_keys
            .iter()
            .chain(rule.fields.iter().map(|field| &field.key))
            .filter(|_| rule.blocking.is_empty());
        for key in keys {
            let Some(value) = probe.props.get(key) else {
                continue;
            };
            if let Some(def) = index(key, false) {
                indexed = true;
                for v in match value {
                    Value::Array(items) => items.clone(),
                    other => vec![other.clone()],
                } {
                    // A value held by too many nodes says nothing.
                    let block =
                        self.index_lookup(ns, &def.name, &IndexRange::Equal(v), BLOCK_LIMIT + 1)?;
                    if block.len() <= BLOCK_LIMIT {
                        candidates.extend(block);
                    }
                }
            }
            if index(key, true).is_some() {
                indexed = true;
                for text in texts(value) {
                    for hit in self.fuzzy_search(
                        ns,
                        &rule.label,
                        key,
                        &text,
                        Measure::Dice { n: 3 },
                        limit.max(10) * 5,
                    )? {
                        candidates.insert(hit.node);
                    }
                }
            }
        }
        let nodes: Vec<Node> = if indexed {
            let mut nodes = Vec::new();
            for id in candidates {
                if let Some(node) = self.node(ns, id)?
                    && node.has_label(&rule.label)
                {
                    nodes.push(node);
                }
            }
            nodes
        } else {
            self.nodes_page(ns, Some(&rule.label), None, SCAN_LIMIT)?
        };
        let context = self.score_context(ns, rule, &probe.props)?;
        let probe_neighbors: HashSet<NodeId> = probe.neighbors.iter().copied().collect();
        let mut out = Vec::new();
        for node in nodes {
            if Some(node.id) == exclude {
                continue;
            }
            let node_neighbors = if rule.neighbors > 0.0 {
                Some(self.neighbor_set(ns, node.id)?)
            } else {
                None
            };
            let mut found = score_in(
                rule,
                &probe.props,
                Some(&probe_neighbors),
                &node,
                node_neighbors.as_ref(),
                &context,
            );
            found.passes = found_by.remove(&node.id).unwrap_or_default();
            out.push(found);
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.node.cmp(&b.node)));
        out.truncate(limit);
        Ok(out)
    }

    /// Pairs of nodes of `label` that the rule calls the same or to review,
    /// best first: each node is matched against the others, through the
    /// indexes. Pairs joined by a `distinct_from` edge are left out.
    pub fn match_pairs(&self, ns: &str, label: &str, limit: usize) -> Result<Vec<(NodeId, Match)>> {
        let rule = self.match_rule(ns, label)?.ok_or_else(|| {
            Error::Invalid(format!("no match rule for :{label}; declare one first"))
        })?;
        let mut pairs: BTreeMap<(NodeId, NodeId), Match> = BTreeMap::new();
        let mut after = None;
        loop {
            let page = self.nodes_page(ns, Some(label), after, 1_000)?;
            let Some(last) = page.last() else {
                break;
            };
            after = Some(last.id);
            for node in page {
                let probe = Probe {
                    label: label.to_owned(),
                    neighbors: if rule.neighbors > 0.0 {
                        self.neighbor_set(ns, node.id)?.into_iter().collect()
                    } else {
                        Vec::new()
                    },
                    props: node.props.clone(),
                };
                for found in self.find_matches(ns, &probe, Some(&rule), 10, Some(node.id))? {
                    if found.decision == Decision::Different {
                        continue;
                    }
                    let key = if node.id < found.node {
                        (node.id, found.node)
                    } else {
                        (found.node, node.id)
                    };
                    pairs.entry(key).or_insert(found);
                }
            }
        }
        let distinct = EdgeFilter::any().label("distinct_from");
        let mut out = Vec::new();
        for ((a, b), found) in pairs {
            let marked = self
                .neighbor_ids(ns, a, Direction::Both, &distinct)?
                .iter()
                .any(|(_, other)| *other == b);
            if !marked {
                let other = if found.node == a { b } else { a };
                out.push((other, found));
            }
        }
        out.sort_by(|x, y| y.1.score.total_cmp(&x.1.score));
        out.truncate(limit);
        Ok(out)
    }
}

/// Values counted for a field's frequency at most: a value held by more
/// nodes is taken as held by this many.
const FREQUENCY_CAP: usize = 200_000;

/// How a rule is trained ([`ReadTx::train_match_rule`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MatchTraining {
    /// Nodes matched against their candidates, for `m`.
    pub sample: usize,
    /// Pairs of nodes taken at random, for `u`.
    pub random_pairs: usize,
    /// Candidates kept for each node of the sample.
    pub candidates: usize,
    /// Nodes of the label read to draw the samples from (0: every node).
    pub scan: usize,
    /// Rounds of expectation maximization at most.
    pub iterations: usize,
    /// The random seed: a seed trains the same rule on the same data.
    pub seed: u64,
}

impl Default for MatchTraining {
    fn default() -> Self {
        Self {
            sample: 200,
            random_pairs: 20_000,
            candidates: 10,
            scan: 200_000,
            iterations: 100,
            seed: 1,
        }
    }
}

/// A trained rule and what it was trained on.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MatchTrainingReport {
    /// The rule with the `fellegi_sunter` model and the `m` and `u` found.
    pub rule: MatchRule,
    /// Nodes read to draw the samples from.
    pub scanned: usize,
    /// Random pairs compared (for `u`).
    pub random_pairs: usize,
    /// Pairs of a node and a candidate compared (for `m`).
    pub candidate_pairs: usize,
    /// Of those, the ones a strong key said were the same or not.
    pub labelled_pairs: usize,
    /// The share of candidate pairs estimated to be the same thing.
    pub matches: f64,
    /// Rounds of expectation maximization run.
    pub iterations: usize,
}

/// Pseudo-pairs that keep an `m` near its starting value when few pairs
/// say otherwise.
const M_PRIOR_PAIRS: f64 = 2.0;

impl ReadTx {
    /// What a score of `rule` knows of the label: its size and, for the
    /// fields weighed by frequency, how common the record's values are.
    fn score_context(&self, ns: &str, rule: &MatchRule, record: &Props) -> Result<ScoreContext> {
        let mut context = ScoreContext::default();
        if rule.model != Model::FellegiSunter {
            return Ok(context);
        }
        let nodes = crate::stats::label_counts(&self.label_counts, ns)?
            .get(&rule.label)
            .copied()
            .unwrap_or(0);
        context.nodes = Some(nodes);
        if nodes == 0 || !rule.fields.iter().any(|f| f.frequency) {
            return Ok(context);
        }
        let defs = self.index_defs(ns)?;
        for field in rule.fields.iter().filter(|f| f.frequency) {
            let Some(value) = record.get(&field.key).filter(|v| as_text(v).is_some()) else {
                continue;
            };
            let Some(def) = defs.iter().find(|def| {
                def.is_simple() && def.label == rule.label && def.key == field.key && !def.fuzzy
            }) else {
                continue;
            };
            // An index still building counts nothing yet.
            let Ok(found) = self.index_lookup(
                ns,
                &def.name,
                &IndexRange::Equal(value.clone()),
                FREQUENCY_CAP,
            ) else {
                continue;
            };
            let held = found.len().max(1) as f64;
            context
                .frequencies
                .insert(field.key.clone(), (held / nodes as f64).min(1.0));
        }
        Ok(context)
    }

    /// Trains the match rule of `label` for the `fellegi_sunter` model:
    /// `u` (how often each field agrees between different things) from
    /// random pairs of nodes, `m` (between records of the same thing) by
    /// expectation maximization over the pairs of a node and its
    /// candidates. Where a strong key is on both sides, it says whether a
    /// pair is the same thing. Returns the rule with what was found, not
    /// stored.
    pub fn train_match_rule(
        &self,
        ns: &str,
        label: &str,
        options: &MatchTraining,
    ) -> Result<MatchTrainingReport> {
        let mut rule = self.match_rule(ns, label)?.ok_or_else(|| {
            Error::Invalid(format!("no match rule for :{label}; declare one first"))
        })?;
        if rule.fields.is_empty() {
            return Err(Error::Invalid(
                "training needs fields to compare; this rule has strong keys only".into(),
            ));
        }
        let mut random = crate::algo::Random::new(options.seed);
        // A uniform sample of the nodes read.
        let keep = options.sample.max(1_000);
        let mut reservoir: Vec<Node> = Vec::new();
        let (mut scanned, mut after) = (0usize, None);
        'scan: loop {
            let page = self.nodes_page(ns, Some(label), after, 1_000)?;
            let Some(last) = page.last() else {
                break;
            };
            after = Some(last.id);
            for node in page {
                scanned += 1;
                if reservoir.len() < keep {
                    reservoir.push(node);
                } else {
                    let at = random.below(scanned);
                    if at < keep {
                        reservoir[at] = node;
                    }
                }
                if options.scan > 0 && scanned >= options.scan {
                    break 'scan;
                }
            }
        }
        if reservoir.len() < 2 {
            return Err(Error::Invalid(format!(
                "training needs at least two :{label} nodes"
            )));
        }
        let levels = |a: &Props, b: &Props| -> Vec<Option<usize>> {
            rule.fields
                .iter()
                .map(|field| {
                    let (x, y) = (a.get(&field.key)?, b.get(&field.key)?);
                    field.similarity(x, y).map(|s| field.level(s))
                })
                .collect()
        };
        // u: how often each level happens between nodes taken at random.
        let mut counts = vec![[0.0f64; 3]; rule.fields.len()];
        let mut random_pairs = 0;
        for _ in 0..options.random_pairs {
            let i = random.below(reservoir.len());
            let mut j = random.below(reservoir.len() - 1);
            if j >= i {
                j += 1;
            }
            random_pairs += 1;
            let found = levels(&reservoir[i].props, &reservoir[j].props);
            for (count, level) in counts.iter_mut().zip(found) {
                if let Some(level) = level {
                    count[level] += 1.0;
                }
            }
        }
        let u: Vec<[f64; 3]> = counts
            .iter()
            .map(|count| {
                let total: f64 = count.iter().sum();
                count.map(|c| ((c + 0.5) / (total + 1.5)).clamp(1e-6, 1.0 - 1e-6))
            })
            .collect();
        // The pairs of a node and its candidates, found as a search would
        // find them, and whether a strong key decides them.
        let mut search = rule.clone();
        search.model = Model::Weighted;
        let strong = |a: &Props, b: &Props| -> Option<bool> {
            rule.strong_keys.iter().find_map(|key| {
                let (x, y) = (a.get(key)?, b.get(key)?);
                (!x.is_null() && !y.is_null()).then(|| same_key(x, y))
            })
        };
        let mut pairs: Vec<(Vec<Option<usize>>, Option<bool>)> = Vec::new();
        for node in reservoir.iter().take(options.sample.max(1)) {
            let probe = Probe {
                label: label.to_owned(),
                props: node.props.clone(),
                neighbors: Vec::new(),
            };
            let found = self.find_matches(
                ns,
                &probe,
                Some(&search),
                options.candidates.max(1),
                Some(node.id),
            )?;
            for candidate in found {
                if let Some(other) = self.node(ns, candidate.node)? {
                    pairs.push((
                        levels(&node.props, &other.props),
                        strong(&node.props, &other.props),
                    ));
                }
            }
        }
        let labelled_pairs = pairs.iter().filter(|(_, known)| known.is_some()).count();
        // m and the share of matches, by expectation maximization with u
        // held: each pair's chance of being a match, then m from them.
        let start: Vec<[f64; 3]> = rule.fields.iter().map(FieldRule::m).collect();
        let mut m = start.clone();
        let mut share: f64 = 0.01;
        let mut iterations = 0;
        for _ in 0..options.iterations.max(1) {
            iterations += 1;
            let mut sums = vec![[0.0f64; 3]; m.len()];
            let mut present = vec![0.0f64; m.len()];
            let mut total = 0.0;
            for (levels, known) in &pairs {
                let chance = match known {
                    Some(true) => 1.0,
                    Some(false) => 0.0,
                    None => {
                        let mut bits = (share / (1.0 - share)).log2();
                        for (field, level) in levels.iter().enumerate() {
                            if let Some(level) = level {
                                bits += (m[field][*level] / u[field][*level]).log2();
                            }
                        }
                        1.0 / (1.0 + (-bits).exp2())
                    }
                };
                total += chance;
                for (field, level) in levels.iter().enumerate() {
                    if let Some(level) = level {
                        sums[field][*level] += chance;
                        present[field] += chance;
                    }
                }
            }
            let mut change: f64 = 0.0;
            for field in 0..m.len() {
                for level in 0..3 {
                    let next = ((sums[field][level] + M_PRIOR_PAIRS * start[field][level])
                        / (present[field] + M_PRIOR_PAIRS))
                        .clamp(1e-6, 1.0 - 1e-6);
                    change = change.max((next - m[field][level]).abs());
                    m[field][level] = next;
                }
            }
            let next_share = ((total + 0.5) / (pairs.len() as f64 + 1.0)).clamp(1e-9, 1.0 - 1e-9);
            change = change.max((next_share - share).abs());
            share = next_share;
            if change < 1e-6 {
                break;
            }
        }
        for (field, (m, u)) in rule.fields.iter_mut().zip(m.into_iter().zip(u)) {
            field.m = Some(m.map(round6));
            field.u = Some(u.map(round6));
        }
        rule.model = Model::FellegiSunter;
        Ok(MatchTrainingReport {
            rule,
            scanned,
            random_pairs,
            candidate_pairs: pairs.len(),
            labelled_pairs,
            matches: share,
            iterations,
        })
    }
}

fn round6(x: f64) -> f64 {
    ((x * 1e6).round() / 1e6).clamp(1e-6, 1.0 - 1e-6)
}

impl WriteTx {
    /// Declares (or replaces) the match rule of a label, with the blocking
    /// indexes of its passes (built now; those of passes it no longer has
    /// are dropped).
    pub fn set_match_rule(&mut self, ns: &str, rule: &MatchRule) -> Result<()> {
        rule.check()?;
        let wanted = rule.blocking_indexes()?;
        self.drop_blocking_indexes(ns, &rule.label, &wanted)?;
        for def in wanted {
            self.create_index(ns, def)?;
        }
        self.note(crate::replication::Touch::MatchRule(
            ns.to_owned(),
            rule.label.clone(),
        ));
        crate::namespace::ensure(&self.tx, ns)?;
        self.tx
            .open_table(MATCH_RULES)
            .map_err(storage)?
            .insert((ns, rule.label.as_str()), encode(rule)?.as_slice())
            .map_err(storage)?;
        Ok(())
    }

    /// Drops the blocking indexes of `label` other than `keep`.
    fn drop_blocking_indexes(
        &mut self,
        ns: &str,
        label: &str,
        keep: &[crate::IndexDef],
    ) -> Result<()> {
        let prefix = format!("{label}_block_");
        let stale: Vec<String> = self
            .index_defs(ns)?
            .into_iter()
            .filter(|def| {
                !def.derive.is_empty()
                    && def.label == label
                    && def.name.starts_with(&prefix)
                    && !keep.iter().any(|kept| kept.name == def.name)
            })
            .map(|def| def.name)
            .collect();
        for name in stale {
            self.drop_index(ns, &name)?;
        }
        Ok(())
    }

    /// Removes the match rule of a label and its blocking indexes; whether
    /// there was one.
    pub fn delete_match_rule(&mut self, ns: &str, label: &str) -> Result<bool> {
        self.drop_blocking_indexes(ns, label, &[])?;
        self.note(crate::replication::Touch::MatchRule(
            ns.to_owned(),
            label.to_owned(),
        ));
        Ok(self
            .tx
            .open_table(MATCH_RULES)
            .map_err(storage)?
            .remove((ns, label))
            .map_err(storage)?
            .is_some())
    }

    pub fn match_rules(&self, ns: &str) -> Result<Vec<MatchRule>> {
        rules_in(&self.tx.open_table(MATCH_RULES).map_err(storage)?, ns)
    }
}
