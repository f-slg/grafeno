# GQ, the Grafeno query language

GQ is Grafeno's declarative graph query language: patterns of nodes and
edges, filters, projections, aggregates, subqueries and writes, plus
features of its own: facts with valid time and record time, retraction, and
pseudo-properties for what is not a property (ids, indexed text,
embeddings). It runs in `grafeno shell`, over HTTP (`POST /v1/{ns}/query`),
over MCP (the read-only `query` tool), and from Rust
(`grafeno_query::execute`).

```text
MATCH (a:Person {name: 'Ana'})-[w:works_at]->(c:Company)
VALID AT '2022-06-01'
WHERE c.name STARTS WITH 'Ac'
RETURN a.name, c.name, date(w.@valid_from) AS since
ORDER BY since DESC
LIMIT 10;
```

Every statement runs on one namespace. Keywords are case-insensitive;
labels, property names and variables are not. `//` starts a comment.

## Reading

### Patterns

| Pattern                          | Matches                                             |
| -------------------------------- | --------------------------------------------------- |
| `(n)`                            | any node                                            |
| `(n:Person:Admin)`               | nodes with all of these labels                      |
| `(n {name: 'Ana', age: $age})`   | nodes whose properties equal these values           |
| `(n {@id: '0190…'})`             | the node with this id (fast lookup)                 |
| `(a)-[r:knows]->(b)`             | an outgoing edge labeled `knows`                    |
| `(a)<-[:knows]-(b)`, `(a)-[]-(b)`| an incoming edge; an edge in either direction       |
| `(a)-->(b)`, `(a)<--(b)`, `(a)--(b)` | the same, without brackets                      |
| `(a)-[:knows\|likes]->(b)`        | an edge with any of these labels                    |
| `(a)-[:knows*1..3]->(b)`         | 1 to 3 hops (`*` alone: 1 to 32; `*2`: exactly 2)   |
| `(a)-[r {role: 'lead'}]->(b)`    | edges whose properties equal these values           |
| `p = (a)-[:knows*]->(b)`         | `p` holds the path: `nodes(p)`, `relationships(p)`, `length(p)` |
| `p = shortestPath((a)-[:knows*]-(b))` | the shortest path (`allShortestPaths` gives one per end too) |

- Patterns chain: `(a)-[:knows]->(b)-[:works_at]->(c)`. A `MATCH` can list
  several patterns separated by commas; they share variables, and
  unrelated ones combine every match of each.
- One edge is used at most once per pattern.
- A variable-length edge's variable holds the list of edges of the path.
  Variable-length matches are shortest paths: each end node is reached once,
  at its shortest distance (not once per path).
- Several `MATCH` clauses can follow each other; each extends the rows of
  the previous one.
- `OPTIONAL MATCH` keeps each row even when its patterns do not match: the
  new variables are then `null`. Its `WHERE` filters the optional part
  only.

```text
MATCH (p:Person)
OPTIONAL MATCH (p)-[:works_at]->(c)
RETURN p.name, c.name;     // people without a company get null
```

### Time: `VALID AT` and `KNOWN AT`

By default a `MATCH` sees current knowledge: edges that were not
retracted, whatever their valid time. After the patterns:

- `VALID AT t` keeps only facts true at `t` (`@valid_from <= t <
  @valid_to`).
- `KNOWN AT t` shows what Grafeno knew at `t`, including facts retracted
  later.

`t` is an ISO 8601 string (`'2024-05-01'`, `'2024-05-01T10:30:00Z'`), a
time value such as `datetime()`, or microseconds since the Unix epoch.

```text
MATCH (:Person {name: 'Ana'})-[:works_at]->(c) VALID AT '2021-01-01' RETURN c.name;
MATCH (p)-[r]->(q) KNOWN AT '2026-11-01T12:00:00Z' RETURN p, r, q;
```

### `WHERE`

Comparisons `= <> != < <= > >=`, `AND`, `OR`, `XOR`, `NOT`,
`IS [NOT] NULL`, `IN [list]`, `STARTS WITH`, `ENDS WITH`, `CONTAINS`, and
label tests (`n:Admin`). Logic is three-valued, as in SQL: a
comparison with `null` is unknown, and `WHERE` keeps only rows where the
condition is true.

**Pattern predicates** test whether a pattern matches from the row, with
the `MATCH`'s `VALID AT` and `KNOWN AT`:

```text
MATCH (p:Person) WHERE (p)-[:knows]->()            RETURN p;  // knows someone
MATCH (p:Person) WHERE NOT (p)<-[:knows]-()        RETURN p;  // nobody knows p
MATCH (p:Person) WHERE exists((p)-[:works_at]->()) RETURN p;
MATCH (p:Person)
WHERE EXISTS { MATCH (p)-[:knows]->(f) WHERE f.age > 40 }
RETURN p;
```

`exists(n.key)` is true when the property is set.

### `RETURN`

```text
RETURN [DISTINCT] expression [AS name], …  |  RETURN *
       [ORDER BY expression [ASC|DESC], …] [SKIP n] [LIMIT n]
```

- Column names are the `AS` names, or the expressions as written.
- Aggregates: `count(*)`, `count(x)`, `sum`, `avg`, `min`, `max`,
  `collect`, each also with `DISTINCT` (`count(DISTINCT x)`). Items that
  are not aggregates are the grouping keys. Aggregates over no rows give
  one row (`count(*)` = 0) unless there are grouping keys.
- `ORDER BY` can use return names, variables, or expressions; an aggregate
  in `ORDER BY` must also be returned.
- `null` sorts last; values of different types sort by type.

### `WITH`: steps between clauses

`WITH` is a `RETURN` in the middle of a query: it projects, groups and
sorts the rows, and only its names stay in scope. A `WHERE` after it
filters the projected rows, so it can filter aggregates (SQL's `HAVING`).
Expressions other than variables need a name (`AS`). `WITH *` keeps every
variable.

```text
// Companies with more than one person
MATCH (p:Person)-[:works_at]->(c)
WITH c, count(p) AS people
WHERE people > 1
RETURN c.name, people ORDER BY people DESC;

// The two oldest people, then their companies
MATCH (p:Person) WITH p ORDER BY p.age DESC LIMIT 2
MATCH (p)-[:works_at]->(c) RETURN p.name, c.name;

// An aggregate of aggregates
MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(f)
WITH p, count(f) AS friends
RETURN avg(friends), max(friends);
```

### `UNWIND`

One row per item of a list (`null` gives no rows):

```text
UNWIND [1, 2, 3] AS x RETURN x * 10;
MATCH (p:Person) UNWIND p.langs AS lang RETURN lang, count(*) AS people;
```

### `UNION`

Joins the rows of several queries with the same column names. `UNION`
drops duplicate rows; `UNION ALL` keeps them (one statement uses one or
the other).

```text
MATCH (p:Person) RETURN p.name AS name
UNION
MATCH (c:Company) RETURN c.name AS name;
```

### `CALL { … }`: subqueries

The clauses inside run once per row and see its variables; the rows their
`RETURN` gives are added to it, and a row with none is dropped. Without
`RETURN` (writes only) rows stay as they were.

```text
MATCH (p:Person)
CALL { WITH p MATCH (p)-[:knows]->(f) RETURN count(f) AS friends }
RETURN p.name, friends;
```

A name returned may not already exist outside. `UNION` inside is not
supported.

### `CALL { … } IN TRANSACTIONS`: a large write in batches

A statement is one transaction, and a writing one holds the writer until
it ends: a write over a million rows makes every other write wait, and
holds every row at once. `IN TRANSACTIONS` runs the subquery on the rows a
batch at a time, each batch in a transaction of its own:

```text
UNWIND range(1, 2000000) AS i
CALL { WITH i CREATE (:Reading {i: i}) } IN TRANSACTIONS OF 10000 ROWS;

MATCH (n:Reading) WHERE n.i % 2 = 0
CALL { WITH n SET n.even = true } IN TRANSACTIONS;   // 1,000 rows a batch
```

- It is the last clause of the statement, and the clauses before it only
  read; its subquery writes and has no `RETURN`.
- The clauses before it read one snapshot first. The rows wait as the ids
  of their nodes and edges (and the other values as they are), not as
  whole records: a `MATCH` right before it hands its rows over a batch at
  a time, so `max_rows` counts a batch, and a million rows of three
  variables take about 150 MB. The snapshot is let go before the first
  batch commits (commits while one stays open cannot reuse the pages it
  sees: on a million rows that stalled every reader and writer for
  seconds). Each batch then reads its nodes and edges as they are in its
  own transaction, so it sees what the batches before it wrote; a row
  whose node or edge was deleted meanwhile is left out.
- Over HTTP the batches go through the writer's bulk lane, one at a time:
  interactive writes (an agent's `remember`, a `POST /nodes`) run between
  them, so they wait at most for one batch. Bulk commits reach the disk
  together at the end, as an import's do.
- The limits of a query (`timeout_secs`, `max_reads`, …) bound each
  batch; the reading before them runs as long as the batches take, until
  they end or the client goes away.
- A batch that fails stops the statement with its error; the batches
  before it stay committed. The result has no rows; its stats add up every
  batch's, and `transactions` counts them.
- It cannot run inside `BEGIN … COMMIT`, with an idempotency key, or under
  `PROFILE` or `TRACE`; `EXPLAIN` describes it.

**Rewiring edges.** An edge's ends do not change: moving edges from one
node to another is a new edge to the new end and the end of the old one,
which keeps the history (`VALID AT` before the move still finds it) and
records both in the change log. For a million `Person` nodes whose
`visits` edges point at a `Paciente`, to the `Prueba` with the same code:

```text
MATCH (p:Person)-[r:visits]->(x:Paciente)
CALL { WITH p, r, x
       MATCH (t:Prueba {code: x.code})
       CREATE (p)-[:visits {since: r.since}]->(t)
       SET r.@valid_to = datetime() }
IN TRANSACTIONS OF 5000 ROWS;
```

`DELETE r` instead of `SET r.@valid_to` moves them without history, and
`RETRACT r` marks the old ones as mistakes. A `MATCH` after the move sees
the ended edges too (current knowledge, any valid time); `VALID AT
datetime()` keeps the edges that hold now.

### `CALL`: procedures

```text
CALL db.labels();                                     // label, count
CALL db.edgeLabels() YIELD label, count AS edges WHERE edges > 10 RETURN label;
CALL db.search('borrow checker', 5) YIELD node, score RETURN node.title, score;
```

| Procedure | Yields | |
| --- | --- | --- |
| `db.labels()` | `label`, `count` | node labels and their counts |
| `db.edgeLabels()` (`db.relationshipTypes()`) | `label`, `count` | edge labels and their counts |
| `db.propertyKeys()` | `key` | property names of nodes and edges (reads every record) |
| `db.stats()` | `nodes`, `edges`, `texts`, `vectors`, `dimension` | counts of the namespace |
| `db.indexes()` | `name`, `label`, `property`, `unique`, `entries`, `fuzzy` | property and fuzzy indexes (also `SHOW INDEXES`); several labels are joined by `\|` and several properties by `, `; a fuzzy index counts trigram entries |
| `db.analyze()` | `kind`, `name`, `count`, `distinct`, `out_degree`, `in_degree`, `common` | rebuilds the planner's statistics now and lists them: per index its entries, distinct values and ten most common values (`[value, nodes]`); per edge label its edges and average degree each way |
| `db.searchFuzzy(label, property, text, limit = 10, measure = 'dice')` | `node`, `score` | nodes whose property looks like the text, through its fuzzy index (see *Similar text and entity resolution*) |
| `db.match(label, properties, limit = 10)` | `node`, `score`, `decision`, `fields` | nodes that may be the record described, by the label's match rule |
| `db.search(text, limit = 10)` | `node`, `score` | the node text (BM25), best first |
| `db.search(text, {limit, mode, embedding, index, fusion, k, text_weight, candidates})` | `node`, `score` | text, vector or hybrid search (see *Full-text search*) |
| `db.searchIndex(index, query, limit = 10 \| {limit, fragments, labels, where})` | `node`, `score`, `fragments` | a full-text index, with its query language and the fragments that matched; `labels` and `where` keep only those nodes, before `limit` |
| `db.searchVector(embedding, limit = 10 \| {limit, index, ef, labels, where})` | `node`, `score` | nearest nodes by embedding, or in a vector index (see *Vector indexes*) |
| `db.searchVectors(embeddings, limit \| {…})` | `query`, `node`, `score` | the same for several embeddings at once (`query` is the position in the list) |
| `db.similar(node, limit \| {…})` | `node`, `score` | the nodes nearest to a node's own vector, itself left out |
| `temporal.series(start, end, step)` | `at` | times from start to end every step (see *Time and durations*) |
| `dbms.procedures()` | `name`, `arguments`, `columns`, `description` | this list |

`YIELD` picks and renames columns (`YIELD label AS l`); without it, every
column. Arguments can use the row's variables, so a `CALL` in the middle of
a query runs once per row. A query may end with `CALL`: it returns what the
procedure yields.

### Graph algorithms

`CALL algo.<name>(…, {settings})` runs a graph algorithm on the namespace
and streams one row per result. `CALL algo.<name>` with no settings uses
the whole namespace.

```text
// The five most central people, and the communities they form.
CALL algo.pageRank({labels: 'Person', edgeLabels: 'knows'}) YIELD node, score
RETURN node.name, score LIMIT 5;
CALL algo.louvain() YIELD node, community
RETURN community, count(*) AS size, collect(node.name)[..5] ORDER BY size DESC;

// The cheapest route, weighted by the km property.
MATCH (a:City {name: 'Lima'}), (b:City {name: 'Cusco'})
CALL algo.shortestPath(a, b, {weight: 'km'}) YIELD nodes, cost
RETURN [c IN nodes | c.name], cost;

// Write mode: store what the procedure yields.
CALL algo.pageRank() YIELD node, score SET node.rank = score;
CALL algo.fastRP({dimension: 64}) YIELD node, embedding SET node.@embedding = embedding;
```

**The projection.** Algorithms run on an in-memory copy of the graph's
structure (the nodes and, for each, its edges as an array), built from the
adjacency index without reading node records. Read queries share it
through a cache until the next commit changes the data, so running
several algorithms on the same part of the graph projects it once. These
settings choose what it holds, for every procedure:

| Setting | |
| --- | --- |
| `labels` | nodes with these labels (a string or a list); all nodes by default |
| `edgeLabels` | edges with these labels; all edges by default |
| `weight` | the edge property with each edge's weight; edges without it weigh 1 |
| `direction` | `'out'`, `'in'` or `'both'` (default per procedure, below) |
| `validAt`, `knownAt` | facts true at a time, or what was known then (as in `MATCH`) |

A setting the procedure does not know is an error, so typos do not pass
unnoticed. Node arguments are nodes or their ids as strings.

| Procedure | Yields | Settings (defaults) |
| --- | --- | --- |
| `algo.shortestPath(source, target)` | `nodes`, `edges`, `cost` | Dijkstra; without `weight` it is the fewest hops. `direction: 'out'` |
| `algo.astar(source, target)` | `nodes`, `edges`, `cost` | A* guided by coordinates: `latitude` and `longitude` (straight-line km), or `x` and `y`. The straight line must never be longer than the weights say |
| `algo.kShortestPaths(source, target, k)` | `rank`, `nodes`, `edges`, `cost` | the k cheapest loopless paths (Yen), cheapest first |
| `algo.allShortestPaths(source, target)` | `nodes`, `edges`, `cost` | every cheapest path, `limit: 100` |
| `algo.distances(source)` | `node`, `cost` | the cost to every node reached, nearest first |
| `algo.degree()` | `node`, `score` | edges per node, or the sum of their weights. `direction: 'both'` |
| `algo.pageRank()` | `node`, `score` | `damping: 0.85`, `iterations: 20`, `tolerance: 1e-7`, `sources` (personalized PageRank: jumps land only on these nodes). Scores add up to 1 |
| `algo.betweenness()` | `node`, `score` | shortest paths through each node (Brandes, on every core); `sample: n` estimates it from n sources, `seed` |
| `algo.closeness()` | `node`, `score` | Wasserman-Faust closeness, or `harmonic: true` |

The four scoring procedures above also take `top: n`, which keeps only the
n best rows. Use it on large graphs: without it, every node's record is read
and held (`CALL algo.pageRank({top: 10}) YIELD node, score` on a million
nodes reads ten).
| `algo.wcc()`, `algo.scc()` | `node`, `component` | weakly and strongly connected components |
| `algo.labelPropagation()` | `node`, `community` | `iterations: 10`, `seed` |
| `algo.louvain()` | `node`, `community`, `modularity` | `resolution: 1` (higher, smaller communities), `levels: 10`, `iterations: 10` |
| `algo.triangles()` | `node`, `triangles`, `coefficient` | triangles per node and the local clustering coefficient |
| `algo.nodeSimilarity()` | `node`, `other`, `score` | by shared neighbors: `metric: 'jaccard'` (or `'overlap'`, `'cosine'`), `topK: 10` per node, `cutoff: 0`, `node` (only that one). `direction: 'out'`: people who like the same things |
| `algo.knn()` | `node`, `other`, `score` | nearest nodes by embedding (cosine, from the vector index): `topK: 10`, `cutoff`, `node` |
| `algo.linkPrediction(node)` | `other`, `score` | likely new edges: nodes two hops away, by `metric: 'adamicAdar'` (or `'commonNeighbors'`, `'resourceAllocation'`, `'preferentialAttachment'`, `'totalNeighbors'`, `'jaccard'`), `limit: 10` |
| `algo.fastRP()` | `node`, `embedding` | structural embeddings: `dimension: 128`, `iterationWeights: [0, 1, 1]`, `selfInfluence: 0`, `normalizationStrength: 0`, `seed: 42` |

More analysis (16.8):

| Procedure | Yields | Settings (defaults) |
| --- | --- | --- |
| `algo.kCore()` | `node`, `core` | each node's core number: the largest k for which it is in a subgraph where every node has at least k neighbors |
| `algo.leiden()` | `node`, `community`, `modularity` | Louvain's communities, each split into its connected parts, so none is disconnected; Louvain's settings |
| `algo.hits()` | `node`, `hub`, `authority` | hubs point to good authorities, authorities are pointed to by good hubs: `iterations: 20`, `tolerance: 1e-8`, `top`; ordered by authority |
| `algo.eigenvector()` | `node`, `score` | scored by the scores of those whose edges reach the node: `direction: 'in'` (or `'both'`), `iterations: 100`, `tolerance: 1e-6`, `top` |
| `algo.harmonic()` | `node`, `score` | the sum of 1 / distance to every other node (closeness with `harmonic: true`), `top` |
| `algo.articulationPoints()` | `node` | nodes whose removal splits their component |
| `algo.bridges()` | `edge` | edges whose removal splits their component |
| `algo.spanningTree()` | `edge`, `weight` | a minimum spanning forest by `weight` (one tree per component), or `maximum: true` |
| `algo.maxFlow(source, sink)` | `edge`, `flow`, `value`, `cut` | the most that can go from source to sink along the edges' directions, each edge carrying at most its `weight`: a row per edge that carries flow, `cut` true on the edges of a minimum cut |
| `algo.bipartiteMatching()` | `left`, `right`, `edge` | the most pairs between the nodes with the label `left` and the others, over edges with one end on each side |
| `algo.topologicalOrder()` | `node`, `position` | an order where every edge goes forward; a query error naming a cycle when there is one |
| `algo.cycle()` | `nodes` | one cycle, in order (no row when there is none) |
| `algo.randomWalks(starts)` | `start`, `walk` | walks from a node, a list of nodes, or every node (`null`), each step chosen by edge weight: `length: 10`, `walks: 1`, `seed: 42`; the same seed, the same walks |
| `algo.clustering()` | `node`, `coefficient` | the share of a node's neighbor pairs that are linked |
| `algo.conductance()` | `community`, `conductance` | for each group of nodes by the integer in `property` (`'community'`): the weight of its edges going out over its volume, 0 for a closed group |

Simulation (16.8): places, agents and resources. Edge weights are
costs for fields and influence, shares for diffusion, capacities and costs
for flows; nodes' amounts and states are properties.

| Procedure | Yields | Settings (defaults) |
| --- | --- | --- |
| `algo.distanceField(sources)` | `node`, `cost`, `nearest` | from every node, the cost to the nearest source and which one, in one search: an agent steps to the neighbor with the lowest cost to reach its nearest goal. `maxCost`, `direction: 'both'` |
| `algo.influence(sources)` | `node`, `influence` | each source's value (its property `value`, or 1) times `decay^cost` (`decay: 0.5`) along the cheapest way, down to `threshold: 0.01` and up to `maxCost`, combined by `combine: 'sum'` (or `'max'`) |
| `algo.floodFill(seeds)` | `node`, `steps` | the region reachable from the seeds through nodes with the property values in `where` (and the labels in `inside`), with how many steps away |
| `algo.diffusion()` | `node`, `amount` | the property `amount` spreading over `steps: 10`: at each step `rate: 0.5` of a node's amount leaves it, split among its neighbors by edge weight; a node holds at most its `capacity` property, and what does not fit stays; the total stays the same |
| `algo.automaton()` | `node`, `state`, `changedAt` | a rule on the boolean property `state`, for every node at once, until nothing changes or `steps: 10`: `rule: 'life'` (turn on with a count in `birth: [3]`, stay on with one in `survive: [2, 3]`), `'threshold'` (turn on when `share: 0.5` of the neighbors are on; with `recover: true`, turn off below it) or `'majority'` |
| `algo.assignment()` | `agent`, `task`, `cost` | agents (label `agents`) to tasks (label `tasks`) at least total cost: an edge between them is an allowed pair, its `weight` the cost |
| `algo.minCostFlow()` | `edge`, `flow`, `value`, `cost`, `unmet` | sends what nodes supply (property `supply` > 0) to those that need it (< 0) at least total cost, each edge carrying at most its `capacity` property at `cost` per unit; `unmet` is the supply no way could carry |

Unless noted, directions default to `'out'`; FastRP defaults to
`'both'`, and weak components, label propagation, Louvain, triangles and
link prediction always follow edges both ways. Centralities come highest first; groups are numbered
from 0 in node order.

Functions score one pair of nodes from their neighbors (both
directions), with no projection: `algo.commonNeighbors(a, b)`,
`algo.adamicAdar(a, b)`, `algo.resourceAllocation(a, b)`,
`algo.preferentialAttachment(a, b)`, `algo.totalNeighbors(a, b)`,
`algo.jaccard(a, b)`, `algo.overlap(a, b)`; and `algo.cosine(list, list)`
compares two vectors (`algo.cosine(a.@embedding, b.@embedding)`).

**Modes.** Results stream as rows: aggregate them (`CALL algo.louvain()
YIELD community RETURN count(DISTINCT community)`), or `SET` them, which
turns the query into one write transaction. Two settings do this for
every algorithm, when the settings are written in the query (a literal
map, so that whether it writes is known before it runs):

- `mode: 'stats'` yields `column`, `count`, `min`, `max`, `mean`, `sum`:
  a row `rows` with how many rows there were, and one per numeric column.
- `write: 'property'` stores the first column after the node in that
  property of each node, and `write: {hub: 'hub', authority: 'auth'}`
  several columns; it yields `property`, `column`, `nodes` (how many were
  written). The query is then a write, with the rights a write needs.

```text
CALL algo.kCore({mode: 'stats'}) YIELD column, max;
CALL algo.kCore({write: 'core'}) YIELD nodes;
CALL algo.pageRank({mode: 'stats', labels: $labels});   // other settings may be parameters
```

`mode` and `write` themselves must be in the map written in the query: in
a parameter (`CALL algo.kCore($settings)` with `$settings = {write:
'core'}`), they are refused with an error rather than ignored. Over HTTP,
`POST /v1/{ns}/algo/{name}` takes them beside the settings: `stats:
true`, or `write` (and `column`).

Algorithms run on what the caller may see (14.4), within the query's
limits, and stop at its time limit or when it is cancelled. `EXPLAIN`
estimates their cost like the other procedures'.

### `EXPLAIN` and `PROFILE`

`EXPLAIN` before a statement returns its plan as a table (step, operation,
details: where each pattern starts and how it expands) without running it.
Its last two columns are estimates from the namespace's counts and the
planner's statistics (see *Indexes and performance*): `rows`, the rows
after the step, and `cost`, the work so far (rows touched, records read,
items computed in loops such as `reduce` or a comprehension). They are
rough, assuming for instance that a condition keeps half the rows, but
they tell a query that touches thousands of rows from one that touches
billions; the cost of the last step is the statement's total, which
`max_cost` compares. Literal values and the statement's parameters are
looked up in the statistics; values from earlier rows are not known yet,
so they count as an average value.
`PROFILE` runs the statement and adds, per step, the rows it produced and
the milliseconds it took (`profile` in the JSON result, a second table in
the shell, the *Profile* view in the Studio).

```text
EXPLAIN MATCH (a:Person {name: 'Ana'})-[:knows]->(f) RETURN f.name;
PROFILE MATCH (p:Person) WHERE p.age > 30 RETURN count(p);
```

### `TRACE`: how a statement walks the graph

`TRACE` before a statement runs it and records its walk, event by event
(`trace` in the JSON result; `trace: true` beside the query over HTTP;
`\trace on` in the shell, which prints a table of the first 200 events):

```text
TRACE MATCH (p:Person {name: 'Ana'})-[:knows]->(f:Person) WHERE f.age > 30 RETURN f.name;
```

```json
{"format": 1,
 "steps": [{"step": 1, "clause": "MATCH"}, {"step": 2, "clause": "RETURN"}],
 "events": [
   {"seq": 0, "step": 1, "kind": "anchor", "node": "…ana", "via": "index Person_name"},
   {"seq": 1, "step": 1, "kind": "expand", "from": "…ana", "to": "…bo", "edge": "…"},
   {"seq": 2, "step": 1, "kind": "keep", "node": "…bo", "edge": "…"},
   {"seq": 3, "step": 1, "kind": "expand", "from": "…ana", "to": "…cy", "edge": "…"},
   {"seq": 4, "step": 1, "kind": "keep", "node": "…cy", "edge": "…"},
   {"seq": 5, "step": 1, "kind": "drop", "nodes": ["…ana", "…bo"], "reason": "condition", "condition": "f.age > 30"},
   {"seq": 6, "step": 2, "kind": "row", "index": 0, "nodes": [], "edges": []}],
 "cut": false}
```

Every event has `seq` (its order, from 0), `step` (the clause it belongs
to, from 1, named in `steps`) and `kind`:

| `kind` | Fields | What happened |
| --- | --- | --- |
| `anchor` | `node`, `via` | a pattern starts at the node, found by `bound`, `id`, `index <name>`, `edge index <name>`, `label <label>` or `scan` |
| `expand` | `from`, `to`, `edge` (or `edges`, a variable-length step's, in order) | an edge followed |
| `keep` | `node`, `edge` | the node at the end of the edge fits the pattern |
| `drop` | `node` or `edge`, `reason`; or `nodes` (the row's), `reason: 'condition'`, `condition` | dropped by the `pattern` (labels, properties, a bound variable), the `edge pattern`, an `edge used` twice in one match, or a `condition` (as written, roughly) |
| `row` | `index`, `nodes`, `edges` | a result row, with the node and edge ids it holds |

The events come in the order the walk makes them: a pattern grows from up
to 64 anchors at a time, one step at a time, so the events of one step for
many anchors come together. A traced statement runs on one thread. The
record keeps at most 10 000 events and 4 MiB; past either it stops
recording and says `cut: true`, and the statement runs to its end as
usual. Writes are traced and still happen. Statements that are not traced
record nothing and pay nothing measurable (see the phase's
measurements). The format is part of the API (`format` 1): a client can
replay it step by step over a drawing of the graph.

### Statistics

Besides `count`, `sum`, `avg`, `min`, `max` and `collect`:

| Aggregate | |
| --- | --- |
| `stdev(x)`, `stdevp(x)` | standard deviation of a sample, of a population |
| `variance(x)`, `variancep(x)` | variance of a sample, of a population |
| `median(x)` | the middle value (the mean of the two middle ones) |
| `percentileCont(x, p)` | the `p` percentile (0 to 1), interpolated between values |
| `percentileDisc(x, p)` | the `p` percentile, one of the values |
| `mode(x)` | the most frequent value (ties: the one that sorts first) |

They skip `null`s, take `DISTINCT` (`stdev(DISTINCT x)`), and give `null`
over no values (the spread of one value is 0). `sum` and `avg` also add up
durations. Their result does not depend on the order of the rows:
integers add in 128 bits (only a total outside 64 bits is an overflow)
and floats exactly, rounded once (`sum` of 0.1, 0.2 and 0.3 is 0.6), so a
query split across cluster members returns what one server does.

```text
MATCH (p:Person)
RETURN count(p), avg(p.age), stdev(p.age), median(p.age),
       percentileCont(p.age, 0.9) AS p90;

// Per group, keeping the groups with a high median
MATCH (s:Sale)
WITH s.region AS region, median(s.amount) AS typical, stdevp(s.amount) AS spread
WHERE typical > 100
RETURN region, typical, round(spread, 2) ORDER BY typical DESC;
```

### Time and durations

Times are UTC instants (`datetime('2024-05-01')`, `datetime()` for now,
pseudo-properties such as `r.@valid_from`). Their parts are properties:
`t.year`, `t.quarter`, `t.month`, `t.week` and `t.weekYear` (ISO weeks),
`t.day`, `t.dayOfWeek` (Monday is 1), `t.dayOfYear`, `t.hour`, `t.minute`,
`t.second`, `t.millisecond`, `t.microsecond`, `t.epochSeconds`,
`t.epochMillis`.

A **duration** has months, days and microseconds, which do not convert into
each other exactly (a month has 28 to 31 days). It is written in ISO 8601
(`duration('P1Y2M10DT2H30M')`, `duration('PT90M')`, `duration('-P1D')`)
or as a map (`duration({days: 3, hours: 12})`), and prints in ISO 8601.

| Expression | Gives |
| --- | --- |
| `t + d`, `t - d` | a time: months added on the calendar (Jan 31 + P1M = Feb 29), then days, then the rest |
| `d + d`, `d - d`, `d * n`, `d / n`, `-d` | a duration |
| `b - a` (two times) | the exact duration between them, in hours, minutes and seconds |
| `duration.between(a, b)` | the calendar duration: months, then days, then the rest (`P1Y2M5DT6H`) |
| `duration.inMonths(a, b)`, `inDays`, `inSeconds` | the same span in one unit |
| `d.years`, `d.months`, `d.days`, `d.hours`, `d.minutes`, `d.seconds` | a component (`d.monthsOfYear`, `d.minutesOfHour`… for the remainder) |
| `date.truncate(unit, t)` | the start of the unit: `year`, `quarter`, `month`, `week` (Monday), `day`, `hour`, `minute`, `second`, `decade`, `century`, `millennium` |

Durations compare by approximate length (a month counts as 30.44 days).

```text
// How long each fact held (still-true facts until now)
MATCH (p)-[r:works_at]->(c)
RETURN p.name, c.name,
       duration.between(r.@valid_from, coalesce(r.@valid_to, datetime())) AS held;

// Notes per month
MATCH (n:Note)
WITH date.truncate('month', n.@created_at) AS month, count(*) AS notes
RETURN date(month) AS month, notes ORDER BY month;
```

**What was true over time.** `VALID AT` and `KNOWN AT` may use a variable,
and `temporal.series(start, end, step)` yields one time per step, so one
query counts what was valid at each point of a period:

```text
CALL temporal.series('2024-01-01', '2024-12-01', 'P1M') YIELD at
OPTIONAL MATCH (p:Person)-[:works_at]->(:Company {name: 'Acme'}) VALID AT at
RETURN date(at) AS month, count(p) AS people ORDER BY month;
```

A series has at most 10,000 points; month steps stay on the calendar
(Jan 31, Feb 29, Mar 31…).

## Writing

A statement with any write runs in one transaction: all of its changes or
none. Clauses after a write see what it wrote (a `MATCH` after a `CREATE`
finds the new nodes). Without `RETURN`, a writing statement reports only
what changed.

| Clause                                   | Effect                                                    |
| ---------------------------------------- | --------------------------------------------------------- |
| `CREATE (n:Note {title: 'x', @text: '…'})` | creates nodes (one label at least) and edges (one label, a direction) |
| `CREATE (a)-[:knows {@valid_from: '2024-01-01'}]->(b)` | creates an edge between bound or new nodes |
| `SET n.key = value`                      | sets a property (`null` is stored: the key stays)         |
| `SET n += {a: 1, b: null}`               | merges properties (`b` becomes `null`)                    |
| `SET n = {a: 1}`                         | replaces all properties (keys the map lacks are removed)  |
| `SET n:Label:Other`                      | adds labels                                               |
| `SET n.@text = '…'`, `SET n.@embedding = […]` | indexes text or a vector (`null` removes it)         |
| `SET n.@importance = 0.9`                | sets the importance, from 0 to 1                         |
| `SET r.@valid_to = '2025-01-01'`         | the fact stopped being true then (history is kept)        |
| `REMOVE n.key, n:Label, n.@text`         | removes properties (the key goes), labels, the text or the embedding |
| `DELETE n` (`DETACH DELETE n`)           | deletes nodes with their edges, or edges                  |
| `RETRACT r`                              | the fact was a mistake: hidden from current knowledge, visible to `KNOWN AT` earlier |
| `MERGE (n:Tag {name: 'rust'})`           | matches the pattern, or creates it when nothing matches  |
| `FOREACH (x IN list \| CREATE …)`         | runs writes once per item                                 |

`CREATE` accepts `@text`, `@embedding` and `@sources` (a list of ids) for
nodes, and `@valid_from`, `@valid_to` and `@sources` for edges. After a
write, `RETURN` sees the written values.

### Null values

A property can hold `null`, and that is not the same as not having the
property: `CREATE (:P {a: null})` and `SET p.a = null` keep the key `a`,
which `keys(p)`, `properties(p)` and exports show. `REMOVE p.a` (and
`remove_props` over HTTP and MCP) deletes the key. Reading `p.a` gives
`null` either way, comparisons with it are unknown, and `p.a IS NULL` is
true for both; `hasKey(p, 'a')` tells them apart. Nulls are kept inside
lists and maps too. Indexes hold no nulls: an index lookup for `= null`
finds nothing (as the comparison does), and several nodes with `null`
under a unique index are no conflict. CSV and GraphML have no way to write
a null that differs from an empty value, so there a null property becomes
an absent one; the JSON Lines export keeps it.

### `MERGE`

`MERGE pattern` matches the whole pattern from the row; when nothing
matches, it creates the parts that are not bound. `ON CREATE SET` and
`ON MATCH SET` run in each case. Rows of the same statement see what
earlier rows merged, so `UNWIND ['a', 'a'] AS x MERGE (:Tag {name: x})`
creates one node. Only facts true now count as existing: if a `knows` edge
was ended, `MERGE (a)-[:knows]->(b)` records the fact again. An undirected
edge in `MERGE` is created from left to right.

```text
MERGE (t:Tag {name: $name})
ON CREATE SET t.created = datetime()
ON MATCH SET t.uses = coalesce(t.uses, 0) + 1
RETURN t;

MATCH (a:Person {name: 'Ana'}), (b:Person {name: 'Bob'})
MERGE (a)-[:knows]->(b);
```

### `FOREACH`

Runs write clauses (`CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE`,
`RETRACT`, `FOREACH`) once per item; what it binds stays inside.

```text
MATCH (a:Person {name: 'Ana'})
FOREACH (topic IN ['graphs', 'rust'] |
  MERGE (t:Topic {name: topic})
  CREATE (a)-[:likes]->(t));
```

## Hyperedges

A hyperedge is one fact that relates two or more nodes at once, each in a
role: a decision with who proposed it, who implemented it and the task it
is about ([hyperedges.md](hyperedges.md)). GQ reads and writes them with
clauses of their own, which share variables with the other clauses.

### `MATCH HYPEREDGE`

```text
[OPTIONAL] MATCH HYPEREDGE h:label|other {key: value}
                           [(a:Label {…}) AS role, (b), …] [EXACT]
                           [VALID AT t] [KNOWN AT t] [WHERE …]
```

- `h` binds the hyperedge. Its labels (any of them) and properties filter
  as an edge's do; `{@id: $id}` finds one by id.
- Each node pattern in brackets is a member: a participant of its own,
  whose node fits the pattern and plays the role after `AS` (any role
  when there is none). A role is a name or a string. The same variable
  may be given twice with two roles, for one node playing both.
- `EXACT`: the members' nodes are all the hyperedge's nodes.
- A hyperedge gives one row per distinct binding of the members'
  variables: a node in two roles of it is one row for a member without a
  role.
- `VALID AT`, `KNOWN AT` and current knowledge work as for edges.
- `OPTIONAL MATCH HYPEREDGE` keeps the row with `null`s when nothing
  matches.

```text
MATCH HYPEREDGE h:decision [(a:Agent) AS proposer, (t:Task)]
WHERE h.status = 'open'
RETURN a.name, t.name, h.summary;

// The hyperedges a bound node takes part in, through its incidence list
MATCH (c:Agent {name: 'checker'})
MATCH HYPEREDGE h [(c) AS reviewer]
RETURN type(h), h.@recorded_at;

// Exactly these participants
MATCH (a:Agent {name: 'planner'}), (b:Agent {name: 'builder'})
MATCH HYPEREDGE h [(a), (b)] EXACT
RETURN h;

// Everyone in a decision, with their roles
MATCH HYPEREDGE h:decision
UNWIND participants(h) AS p
RETURN p.node.name, p.role;
```

Where it starts, as `EXPLAIN` shows: the hyperedge variable if it is
bound, `@id`, the incidence lists of the members already bound
(intersected), the label index, or every hyperedge of the namespace.
Starting from a bound node is the cheap way; a label or a scan reads
every hyperedge of the label or the namespace.

### Writing hyperedges

```text
MATCH (p:Agent {name: 'planner'}), (b:Agent {name: 'builder'}), (t:Task {name: 'T1'})
CREATE HYPEREDGE h:decision {summary: 'single writer'}
       [(p) AS proposer, (b) AS implementer, (t) AS subject]
RETURN h;

MATCH HYPEREDGE h:decision SET h.status = 'done', h += {votes: 3} REMOVE h.draft;
MATCH HYPEREDGE h:decision SET h.@valid_to = '2026-12-01';  // the fact ended
MATCH HYPEREDGE h:decision RETRACT h;                       // it was a mistake
MATCH HYPEREDGE h:decision DELETE h;
```

- `CREATE HYPEREDGE` takes one label and nodes already bound, by their
  variables alone; at least two distinct nodes, each (node, role) once.
- `SET` and `REMOVE` change properties as on edges; `SET h.@valid_to`
  invalidates it. Participants do not change in place: delete it and
  create it again.
- `DELETE n` refuses a node that takes part in a hyperedge. `DETACH DELETE
  n` takes it out of each one; a hyperedge left with fewer than two nodes
  is deleted (counted in `hyperedges_deleted`).
- Write statistics count `hyperedges_created`, `hyperedges_deleted` and
  `hyperedges_retracted`.

### `MERGE HYPEREDGE`

```text
MATCH (a:Agent {name: 'planner'}), (b:Agent {name: 'builder'}), (t:Task {key: 'T-1'})
MERGE HYPEREDGE h:decision {event_key: 'D-1'}
      [(a) AS proposer, (b) AS implementer, (t) AS subject]
ON CREATE SET h.status = 'proposed'
ON MATCH SET h.last_seen = datetime()
RETURN h;
```

It finds the hyperedges that are the one it names, or creates it:

- **Identity**: the label (one), the properties written in the pattern
  (equal, as in `MATCH`; others may differ), and exactly the (node, role)
  pairs of its participants, in any order. A node named twice with two
  roles is two pairs. A hyperedge with one participant more or less, or a
  role changed, is another one: being among the same people is not being
  the same event, so give events an identity property (`event_key`
  above) when two of them can share participants.
- **Time**: only hyperedges that hold now count, as for `MERGE` of an
  edge: an invalidated or retracted one is history, and MERGE creates a
  new one beside it.
- **Several matches**: each is a row, in id order, and `ON MATCH SET`
  changes each, as `MERGE` does with nodes. Nothing stops a `CREATE
  HYPEREDGE` from making a second one with the same identity; MERGE itself
  never does.
- **Transactions**: the lookup reads through the statement's write
  transaction, and writes are serialized, so no other write comes between
  the lookup and the creation: concurrent MERGEs of the same hyperedge
  make one. Within a statement, a later row finds what an earlier one made.
- **Rules**: the participants are nodes already bound, by their variables
  alone; properties of the pattern may not be `null`; `EXACT` is not
  written (it always is exact); the hyperedge's variable must not be bound
  yet.
- **Views**: it sees what the caller sees. A hyperedge hidden from the
  caller does not match, so MERGE tries to create one, which the caller's
  rights then allow or refuse.

### Functions and pseudo-properties

| | |
| --- | --- |
| `participants(h)` | a list of `{node, role}` maps, `role` `null` when none |
| `id(h)`, `elementId(h)` | its id |
| `type(h)`, `label(h)`, `h.@label` | its label |
| `keys(h)`, `properties(h)`, `hasKey(h, k)` | its properties |
| `h.@valid_from`, `h.@valid_to`, `h.@recorded_at`, `h.@expired_at`, `h.@recorded_by`, `h.@sources` | as for edges |

A hyperedge returned whole is its record: id, label, participants,
properties and times.

### Not yet

Indexes and unique or key constraints on hyperedges are under
[Indexes and performance](#indexes-and-performance) and [Constraints on properties](#constraints-on-properties).

Hyperedges are not part of ordinary patterns (`(a)-[…]-(b)`),
`EXISTS { … }`, `COUNT { … }` or graph algorithms. A read query that
starts with `MATCH HYPEREDGE` is split across cluster members as one
starting with `MATCH` is. In a cluster,
writing them needs every member to run a version that knows them.

## Pseudo-properties

Read with `n.@name`. They are what a node or edge has besides properties.

| Nodes          | Edges          |
| -------------- | -------------- |
| `@id`          | `@id`          |
| `@labels`      | `@label`       |
| `@text`        | `@from`, `@to` (node ids) |
| `@embedding`   | `@valid_from`, `@valid_to` |
| `@sources`     | `@recorded_at`, `@expired_at` |
| `@created_at`, `@updated_at` | `@sources` |
| `@recorded_by` (the API key that created it) | `@recorded_by` |
| `@importance` (0 to 1), `@accesses`, `@last_access` | |

Times are time values; they compare with ISO strings and print as ISO 8601.
`SET n.@importance = 0.9` changes a node's importance, which weighs in
recall ranking and decay (see the memory section of
[DESIGN.md](../DESIGN.md)).

## Expressions and functions

Literals: `1`, `2.5`, `1e3`, `'text'` or `"text"` (with `\n`, `\t`,
`\uXXXX`), `true`, `false`, `null`, lists `[1, 2]`, maps `{a: 1}`.
Parameters: `$name`. Operators: `+ - * / %` (integer division for
integers; `+` also joins strings and lists), `^` (power, a float),
`list[i]` (negative from the end), `list[from..to]` (either end may be
left out), `map.key`.

```text
RETURN CASE WHEN p.age < 30 THEN 'young' ELSE 'experienced' END;  // searched
RETURN CASE p.status WHEN 'a' THEN 1 WHEN 'b' THEN 2 ELSE 0 END;  // simple
RETURN [x IN range(1, 10) WHERE x % 2 = 0 | x * x];               // comprehension
RETURN all(x IN p.scores WHERE x > 50), any(…), none(…), single(…);
RETURN reduce(total = 0, x IN [1, 2, 3] | total + x);             // 6
RETURN [(a)-[:knows]->(f) WHERE f.age > 30 | f.name];             // pattern comprehension
RETURN COUNT { (a)-[:knows]->() }, EXISTS { MATCH (a)-->(b) WHERE b.x = 1 };
RETURN p {.name, .age, friends: 3, other}, p {.*};                // map projection
RETURN 'abc' =~ 'a.c', 'ABC' =~ '(?i)abc';                        // true, true
```

`=~` matches the whole string. The syntax is that of Rust's `regex` crate:
no look-around or backreferences, and matching always takes linear time.

`CASE` without a matching `WHEN` and no `ELSE` gives `null`. Quantifiers
are three-valued: unknown items make the answer unknown unless the known
ones decide it.

| Function | |
| --- | --- |
| `id(x)`, `labels(n)`, `type(r)` / `label(r)` | a record's id, labels and edge label |
| `properties(x)`, `keys(x)`, `text(n)`, `startNode(r)`, `endNode(r)` | |
| `size(x)` / `length(x)`, `head(list)`, `last(list)`, `range(a, b[, step])` | |
| `lower`, `upper`, `trim`, `substring(s, start[, length])`, `replace(s, a, b)`, `split(s, sep)` | |
| `coalesce(…)`, `toString`, `toInteger`, `toFloat` | |
| `abs`, `round(x[, digits])`, `floor`, `ceil`, `sqrt`, `sign` | |
| `log` (natural), `log10`, `exp`, `sin`, `cos`, `tan`, `pi()`, `e()` | |
| `datetime([x])` / `time([x])`, `date([t])` (`YYYY-MM-DD`), `now()`, `timestamp()` (milliseconds) | |
| `duration(x)`, `duration.between`, `duration.inMonths` / `inDays` / `inSeconds`, `date.truncate(unit, t)` | see *Time and durations* |
| `exists(pattern)`, `exists(n.key)` | pattern predicate; whether a property is set and not null |
| `hasKey(x, 'key')` | whether a node, an edge or a map has the key, even with a `null` value |
| `nodes(p)`, `relationships(p)` / `rels(p)`, `length(p)` | the parts of a path |
| `reverse(x)`, `tail(list)`, `isEmpty(x)`, `left(s, n)`, `right(s, n)`, `ltrim`, `rtrim`, `char_length` | |
| `toBoolean`, `toIntegerOrNull`, `toFloatOrNull`, `toStringOrNull`, `toBooleanOrNull`, `toIntegerList`, `toFloatList`, `toStringList`, `toBooleanList`, `nullIf(a, b)` | conversions; `…OrNull` gives null instead of an error |
| `asin`, `acos`, `atan`, `atan2(y, x)`, `cot`, `degrees`, `radians`, `haversin`, `isNaN`, `rand()`, `randomUUID()`, `elementId(x)` | |
| `text.levenshtein`, `text.damerau`, `text.jaroWinkler`, `text.similarity(a, b[, measure])`, … | text similarity (see *Similar text and entity resolution*) |

## Full-text search

Each node may have one text (`text` when it is written), searched word by
word with BM25 (`db.search(text)`). A full-text index searches chosen
string properties of a label instead, each with a weight, with an
analyzer and a query language:

```text
CREATE FULLTEXT INDEX notes FOR (n:Note|Page) ON EACH [n.title, n.body]
  OPTIONS {analyzer: 'english', weights: {title: 3}};
CALL db.searchIndex('notes', '"graph memory" +agent -draft', 10) YIELD node, score, fragments;
```

- **Analyzers**: every one lowercases and removes accents; `standard`
  (the default) also leaves out common English and Spanish words;
  `english` and `spanish` leave out that language's common words and
  reduce words to their stem (`graphs`, `graphing` → `graph`; `grafos`,
  `grafo` → `graf`); `simple` keeps every word.
- **Fields**: a property holds a string or a list of strings; a list's
  items are far apart, so a phrase does not run from one into the next.
  `weights` multiply a field's score (1 by default).
- **Queries**: words (any may match, the more the better), `"a phrase"`
  (in order, next to each other), `"words near"~3` (all within three
  words, in any order), `+required`, `-excluded` (or `NOT`), `a AND b`,
  `a OR b`, parentheses, `prefix*`, `fuzzy~1` (one edit away; two at
  most), and `title:word` or `title:"a phrase"` for one field. A query of
  only excluded terms is refused.
- **Ranking**: BM25 per field (k1 1.2, b 0.75), weighted and summed; a
  prefix or a fuzzy term counts its best expansion (a fuzzy one a fifth
  less per edit). A prefix expands to its first 64 terms in order, a
  fuzzy term to the 64 nearest that start with the same letter. Phrases
  and nearness look at the first 64 positions of a term in a field.
- **Filters**: `{labels: ['Disease'], where: {status: 'active'}}` keeps
  the nodes with any of those labels and each of those property values,
  as a vector search's do, and counts `limit` among them: `{limit: 20,
  where: {...}}` gives up to 20 that pass, not 20 of which some are left
  out afterwards.
- **Fragments** (`fragments: false` leaves them out, and costs less):
  `{field, text, matches}` per field that matched (at most
  three, heaviest first): the whole value when short, otherwise the words
  around the first match; `matches` are `[start, end)` offsets in
  characters of `text`.
- The index is kept in the same transaction as every write, rebuilt by
  `rebuild`, checked by `check`, exported, replicated and dropped as any
  index (`SHOW INDEXES` shows `kind` `fulltext`).

**Text, vector or both.** `db.search(text, {…})` and `POST
/v1/{ns}/search` take a `mode`:

```text
CALL db.search('graph memory', {index: 'notes'});                                   // text
CALL db.search('', {mode: 'vector', embedding: $e});                               // vector
CALL db.search('graph memory', {mode: 'hybrid', index: 'notes', embedding: $e});   // both, rank fusion
CALL db.search('graph memory', {mode: 'hybrid', embedding: $e, fusion: 'weighted', text_weight: 0.7});
```

Hybrid search takes `candidates` (50) from each list and fuses them: by
rank (`fusion: 'rank'`, the default: each list adds `1 / (k + rank)`,
`k` 60), or by score (`fusion: 'weighted'`: each list's scores scaled to
0..1, then `text × text_weight + vector × (1 − text_weight)`). A node
only one list finds counts in the other as if it ranked there four times
lower (by rank), or with half its scaled score (weighted): a node with no
word in common with the question (another language, a synonym) that the
vector list ranks high stays near the top. Without `index` the text side
is the node text, stemmed in the namespace's `language` (`en` or `es`) if
it has one. Recall (`POST /v1/{ns}/recall`,
MCP `recall`) takes the same `index`, `mode`, `fusion`, `k` and
`text_weight`.

## Vector indexes

Each node may have one embedding (`embedding` when it is written), all of
one dimension per namespace, compared by cosine (`db.searchVector`). A
vector index holds instead a property of the nodes with its labels (a list
of numbers), with its own dimension, similarity and parameters; a
namespace may have several:

```text
CREATE VECTOR INDEX docs FOR (d:Doc|Page) ON (d.embedding)
  OPTIONS {dimension: 768, similarity: 'cosine', m: 16, ef_construction: 100, ef_search: 64};
CALL db.searchVector($e, {index: 'docs', limit: 10, labels: ['Doc'], where: {lang: 'es'}});
CALL db.searchVectors([$e1, $e2], {index: 'docs', limit: 5}) YIELD query, node, score;
MATCH (d:Doc {title: 'Graphs'}) CALL db.similar(d, {index: 'docs', limit: 5}) YIELD node, score;
```

- **Similarity**: `cosine` (vectors are normalized; the score is the
  cosine), `dot` (the dot product, unnormalized), or `euclidean` (the
  score is `1 / (1 + distance)`). `m` (links per node, 2 to 128),
  `ef_construction` (candidates while inserting) and `ef_search`
  (candidates while searching, unless a search gives `ef`) tune the HNSW
  graph: higher is slower and finds more of the true nearest.
- **Writes**: a node with the labels and a list of numbers of the index's
  dimension in the property is in it; another dimension is refused; a
  value that is not a list of numbers is left out. The index is kept in
  the same transaction as the write, exported, replicated and dropped as
  any index.
- **Filters** (`labels`: any of them; `where`: property values) are
  applied while the graph is walked: nodes that fail them are stepped
  through, not kept, so a filter that keeps a tenth of the nodes still
  returns `limit` of them. When at most 4 096 nodes have the filter's
  labels, those nodes are scored exactly instead. Filtering the results
  afterwards would keep about the share the filter keeps (see the phase's
  measurements).
- **Background builds**: `OPTIONS {…, background: true}` creates the
  index empty, then a server fills it a chunk at a time (2 000 nodes per
  write, replicated as it goes), while writes go on and keep the nodes
  they touch indexed; `SHOW INDEXES` shows `state` `building`, then
  `online`. The local shell finishes such builds before its next prompt.
- Hybrid search may use one: `db.search(text, {mode: 'hybrid',
  embedding: $e, vector_index: 'docs'})`; recall takes `vector_index` too.
- **On the embeddings**: `CREATE VECTOR INDEX docs FOR (d:Doc) ON
  (d.@embedding) OPTIONS {dimension: 768}` searches the node embeddings
  (`SET d.@embedding = $e`, or `embedding` in an export line), kept to
  the nodes with its labels. The vector is stored once, in the
  namespace's own graph, instead of as a property in the node and again
  in the index's graph: on a catalog of 110 000 nodes with 384-value
  vectors, the file took 1.6 GB on disk against 2.3 GB.
  It has nothing to fill or build and takes only `dimension` (that of
  the embeddings) and `ef_search`: the graph is cosine with the default
  `m` and `ef_construction`. A node is in it while it has one of the
  labels and an embedding; compacting it compacts the namespace's graph.
  Searches through it walk the shared graph with the labels as a filter,
  so a label that holds a small share of the embeddings costs more steps
  than an index of its own: on that catalog, a label with a third of the
  embeddings found 99.7% of the true 10 nearest (96.4% with its own
  index) in 9 ms rather than 7.

## Constraints on facts

A person works at one company at a time. An edge constraint says so, and
a new fact that contradicts a current one ends it in valid time instead
of keeping both (or of failing):

```text
CREATE CONSTRAINT FOR ()-[r:works_at]->() REQUIRE ONE PER SOURCE;      // works_at_one_per_source
CREATE CONSTRAINT seat FOR ()-[r:sits_in]->() REQUIRE ONE PER TARGET ON CONFLICT REJECT;
CREATE CONSTRAINT FOR ()-[r:rates]->() REQUIRE ONE PER PAIR ON CONFLICT FLAG;
CREATE CONSTRAINT FOR (p:Person) REQUIRE p.city IS FUNCTIONAL;         // keeps earlier values
SHOW CONSTRAINTS;                                                       // name, kind, label, property, rule, on
DROP CONSTRAINT works_at_one_per_source;
```

| `ON CONFLICT` | A new fact that overlaps a current one in valid time |
| --- | --- |
| `INVALIDATE` (default) | the old fact ends where the new one starts (a new fact without `@valid_from` starts now); a new fact older than the current one ends where that one starts |
| `FLAG` | both are kept, and the contradiction is recorded |
| `REJECT` | the write fails |

`ONE PER SOURCE` is one current fact per node it starts from (to another
target), `ONE PER TARGET` per node it ends at, `ONE PER PAIR` per pair
(any two facts between them). The same fact again is no contradiction.
The old fact is not edited: its record is expired and a new version ends
where the new fact starts, so `KNOWN AT` an earlier time still shows what
was believed then:

```text
MATCH (p:Person {name: 'Ana'})-[:works_at]->(c) RETURN c.name;                         // now
MATCH (p:Person {name: 'Ana'})-[:works_at]->(c) VALID AT '2021-01-01' RETURN c.name;   // then
```

A write reports `facts_invalidated` and `conflicts_flagged` in its stats;
`GET /v1/{ns}/contradictions` lists what constraints did. A functional
property keeps its earlier values: `history(p, 'city')` is a list of
`{value, from, to, by}`, oldest first.

## Constraints on properties

A property every node (or edge) of a label must have, the type its
values must have, and keys:

```text
CREATE CONSTRAINT FOR (u:User) REQUIRE u.email IS NOT NULL;           // User_email_not_null
CREATE CONSTRAINT FOR (u:User) REQUIRE u.age IS :: INTEGER;           // User_age_integer
CREATE CONSTRAINT FOR (u:User) REQUIRE u.seen IS TYPED DATETIME;
CREATE CONSTRAINT FOR (b:Book) REQUIRE (b.isbn, b.edition) IS UNIQUE; // Book_isbn_edition_unique
CREATE CONSTRAINT book_key FOR (b:Book) REQUIRE (b.isbn, b.edition) IS KEY;
CREATE CONSTRAINT FOR ()-[r:rated]-() REQUIRE r.stars IS NOT NULL;    // the same on edges
CREATE CONSTRAINT FOR (n:Person|Company) REQUIRE n.name IS UNIQUE;    // across both labels
```

- `IS NOT NULL`: every node with the label has the property, and not as
  a stored `null`.
- `IS :: TYPE` (or `IS TYPED TYPE`): when the property is set, its value
  is a `BOOLEAN`, an `INTEGER` (a whole number), a `FLOAT` (a number with
  a fraction or an exponent), a `STRING`, a `LIST`, a `MAP` or a
  `DATETIME` (a string holding a date and time, as `datetime()` stores
  it). A `null` has every type: whether it may be `null` is the rule
  above.
- `IS UNIQUE` on one property or several: no two nodes share the values
  of all of them. A node that lacks one of them, or holds `null`, a list
  or a map there, is not checked.
- `IS KEY`: unique, and every node with the label has every property,
  each a boolean, a number or a string.
- On edges (`FOR ()-[r:label]-()`) the same rules hold for each current
  fact with the label; a retracted fact holds none.
- On hyperedges (`FOR HYPEREDGE h:label REQUIRE h.key IS UNIQUE`, or
  `(h.a, h.b) IS KEY`) the unique and key rules hold the same way: a
  retracted hyperedge holds no value, an invalidated one still does (it
  was true; `MERGE HYPEREDGE` on the key then finds it is history and
  the write that would repeat the value fails). `IS NOT NULL`, `IS ::
  type` and `IS FUNCTIONAL` hold on hyperedges as on nodes: a statement is
  checked at its end (`MERGE HYPEREDGE … ON CREATE SET h.status = …`
  passes a not null rule), and `history(h, 'status')` lists a functional
  property's earlier values (`GET /v1/{ns}/hyperedges/{id}/history/{key}`
  over HTTP).
- Declaring a rule checks the data already there: the first records that
  break it are named, and nothing is declared.
- Writes are checked as they go, except in a query, where a statement's
  end state is checked: `MERGE (b:Book {isbn: '7'}) ON CREATE SET
  b.edition = 1` creates the book and then gives it its key. Uniqueness
  is checked at each write. Replicated entries are not checked again
  (the member that made them did).
- `SHOW CONSTRAINTS` lists every kind (`kind`: `unique`, `key`,
  `not_null`, `type`, `edge`, `functional`; `on`: `nodes`, `edges` or
  `hyperedges`);
  unique and key constraints are indexes too, and `SHOW INDEXES` lists
  them.

## Similar text and entity resolution

Functions that say how alike two strings are. Distances count characters;
similarities go from 0 to 1. `text.similarity` and the indexes compare
normalized text (lowercase, without accents or punctuation); the other
functions compare what they get. A `null` argument gives `null`.

| Function | |
| --- | --- |
| `text.levenshtein(a, b)` | edits (insert, delete, replace) between them, an integer |
| `text.damerau(a, b)` | the same, with two swapped neighbors as one edit (`'jonh'`, `'john'`: 1) |
| `text.jaro(a, b)`, `text.jaroWinkler(a, b)` | for short strings such as names; Winkler favors a common start |
| `text.dice(a, b[, n])`, `text.jaccard(a, b[, n])` | shared n-grams (3 by default), robust to word order and long names |
| `text.lcs(a, b)` | length of the longest common subsequence |
| `text.soundex(s)`, `text.phonetic(s[, 'es' \| 'en'])` | how it sounds: Soundex (English), or a Spanish key (`b`/`v`, `c`/`s`/`z`, silent `h`, `ll`/`y`) |
| `text.normalize(s)`, `text.ngrams(s[, n])` | the normalized text, its n-grams |
| `text.similarity(a, b[, measure])` | any measure by name: `exact`, `edit`, `jaro`, `jaro_winkler` (default), `dice`, `bigram`, `jaccard`, `tokens` (shared words), `lcs`, `soundex`, `phonetic_es`, `date` (1 the same day, 0.8 with day and month swapped, falling to 0 a year apart), `number` |

```text
RETURN text.jaroWinkler('martha', 'marhta');                   // 0.961
MATCH (p:Person) WHERE text.similarity(p.name, $name) > 0.9 RETURN p;
```

**Fuzzy indexes.** A `WHERE text.similarity(…)` compares with every node.
A fuzzy index keeps the trigrams of a text property (of each string of a
list, such as `aliases`) and finds the nodes that look like a text
without comparing with every node: typos, accents, case and word order
included.

```text
CREATE FUZZY INDEX FOR (p:Person) ON (p.name);                 // Person_name_fuzzy
CALL db.searchFuzzy('Person', 'name', 'jonh smit', 5) YIELD node, score RETURN node.name, score;
CALL db.searchFuzzy('Person', 'name', 'maria garsia', 5, 'jaro_winkler') YIELD node RETURN node.name;
```

Candidates are the nodes that share the most trigrams with the text;
each is then scored with the measure against its value. A fuzzy index is
never unique and is not used for `=` or ranges (an exact index can sit
beside it on the same property).

**Match rules.** Deciding that a record and a node are the same thing
takes more than one field. A match rule, declared per label in GQ or
through the API (`PUT /v1/{ns}/match-rules/{label}`, see the server's
README), says which properties identify (strong keys: equal means the
same, different means not), which properties compare and with what
measure and weight, whether shared neighbors count, and two thresholds:
`same` and `review`.

```text
CREATE MATCH RULE FOR :Person {
  strong_keys: ['national_id'], model: 'fellegi_sunter', same: 0.95, review: 0.5,
  fields: [{key: 'surname', measure: 'jaro_winkler', frequency: true},
           {key: 'name', measure: 'jaro_winkler', weight: 1.5},
           {key: 'name', measure: 'phonetic_es', weight: 0.5, bias: -0.5},
           {key: 'born_on', measure: 'date', days: 365},
           {key: 'sex', measure: 'exact'}]};
TRAIN MATCH RULE FOR :Person {sample: 300, random_pairs: 50000};
SHOW MATCH RULES;
CREATE OR REPLACE MATCH RULE FOR :Person {…};
DROP MATCH RULE FOR :Person IF EXISTS;
```

**Blocking.** A record is compared with candidates, not with the whole
label. Without `blocking`, they come from the indexes on the rule's
properties: equal values (a value held by more than 1 000 nodes, such as
a sex, gives none) and similar texts through fuzzy indexes; with neither,
the first 20 000 nodes of the label. `blocking` declares passes instead:
the candidates are the nodes that share every key of a pass, over all
passes. A key is a property or functions of one: `normalize`,
`phonetic_es`, `soundex`, `first_word`, `last_word`, `initials`,
`prefix(…, n)`, `year`, `year_month`.

```text
CREATE OR REPLACE MATCH RULE FOR :Person {
  blocking: [['phonetic_es(first_word(surname))', 'year(born_on)'],
             ['born_on'],
             ['first_word(surname)', 'first_word(name)'],
             {keys: ['initials(name)', 'initials(surname)', 'year(born_on)'], limit: 500}],
  fields: […]};
```

Storing the rule builds a blocking index per pass (`SHOW INDEXES` lists
them as `blocking`; writes keep them up to date; plans never use them),
and drops those of passes it no longer has. A block of more nodes than
its pass's `limit` (1 000) is too common and gives none. Each candidate
says which passes found it (`passes`).

A property may be compared by several measures, each a field of its
own. Two models make the score:

- `weighted` (the default): the similarities averaged by weight. A
  field's `bias` is added to its similarity (kept within 0 and 1), the
  rule's `bias` to the score.
- `fellegi_sunter`: probabilistic record linkage. A field agrees (its
  similarity from `agree`, 0.92 by default), partly agrees (from
  `partial`, 0.75) or disagrees, and each level adds `weight × log2(m /
  u) + bias` bits: `m` is how often the level happens between records of
  the same thing, `u` between records of different things. With
  `frequency: true`, an equal value weighs by how common it is among the
  label's nodes (an exact index on the property counts them): sharing
  "Garcia" says less than sharing a rare surname. The bits, with the
  prior (`prior`, one over the label's nodes by default) and the rule's
  `bias`, make the probability of a match, the score: `1 / (1 +
  2^-bits)`.

`TRAIN MATCH RULE` estimates `u` from random pairs of nodes and `m` by
expectation maximization over the pairs of a node and the candidates a
search finds (a strong key on both sides says whether a pair is the same
thing), then stores the rule with the `fellegi_sunter` model; options
`sample` (200), `random_pairs` (20 000), `candidates` (10), `scan` (nodes
read to draw the samples from, 200 000; 0 for all), `iterations`, `seed`,
and `save: false` to see the rule without storing it. It reads a sample of
the label and holds the writer while it runs; `POST
/v1/{ns}/match-rules/{label}/train` trains on a snapshot instead. Match
rule statements need the `schema` privilege; `SHOW MATCH RULES` reads.
`db.match` scores the candidates its indexes find (fuzzy indexes for
similar text, exact ones for equal values; without either, the first
20 000 nodes of the label) and explains every score:

```text
CALL db.match('Person', {name: 'Jon Smyth', born_on: '1980-03-12'}, 3)
YIELD node, score, decision, fields, bits
RETURN node.name, score, decision, bits,
       [f IN fields | f.key + ': ' + toString(f.similarity) + ' ' + f.level];
```

Under `fellegi_sunter`, each field also gives its `level` (`agree`,
`partial`, `disagree`) and `bits`, and `bits` is the match weight.

## Indexes and performance

**Counting neighbors.** `MATCH (n:Country)<-[:citizen_of]-(p:Person)
RETURN n.name, count(p)` (or `count(*)`, `count(r)`, with ORDER BY, SKIP
and LIMIT, a WHERE on the anchor) matches the anchor as usual and counts
each anchor's neighbors from the adjacency entries, the counted end's label
from the label index: no row is made and no neighbor is read, so a node
with a million facts is counted in a second or two. `MATCH ()-[r:T]->()
RETURN count(r)` counts the namespace's facts of a type the same way (the
ones the time reads, so retracted facts are left out). A `LIMIT` stops the
last step of a pattern as soon as it has its rows, however many neighbors
the node has. `PROFILE` says when the count came from the adjacency.

Without an index, a `MATCH` by property reads every node of its label:
`MATCH (p:Person) WHERE p.age > 32` reads all `Person` nodes. An index on
the label and property reads only the matching ones.

```text
CREATE INDEX FOR (p:Person) ON (p.age);                   // named Person_age
CREATE INDEX people_by_name IF NOT EXISTS FOR (p:Person) ON (p.name);
CREATE CONSTRAINT FOR (p:Person) REQUIRE p.email IS UNIQUE; // Person_email_unique
CREATE INDEX FOR (p:Person) ON (p.last, p.first);        // Person_last_first: several properties
CREATE INDEX FOR ()-[r:rated]-() ON (r.stars);           // rated_stars: on edges
CREATE INDEX named FOR (n:Person|Company) ON (n.name);   // over several labels
CREATE FUZZY INDEX FOR (p:Person) ON (p.name);           // trigrams, for db.searchFuzzy
SHOW INDEXES;                                             // name, label, property, unique, entries, fuzzy, on, key, kind, state, origin, uses
SHOW NAMESPACES;                                          // name, nodes, edges, created_at, description (those the caller may read)
SHOW CONSTRAINTS;
DROP INDEX people_by_name;
DROP CONSTRAINT Person_email_unique IF EXISTS;
```

- An index holds the nodes with the label whose property is a number, a
  string or a boolean (lists, maps and `null` are not indexed). It is
  filled when created and kept in the same transaction as every write.
- A unique constraint is an index that refuses a second node with the
  same value; creating one fails if duplicates already exist.
- An index on several properties holds the nodes that have all of them
  (each a number, a string or a boolean). The planner uses it for equal
  values on its first properties, in order, and then any of the lookups
  below on the last one: one on `(last, first)` serves `last = 'Ruiz' AND
  first STARTS WITH 'A'` and both equal. It does not serve `last = 'Ruiz'`
  alone, since a person without a first name is not in it (unless a key
  constraint requires both), nor `first` alone; it still serves a sort by
  `first` among one `last` (below).
- An index over several labels (`(n:A|B)`) holds the nodes with any of
  them, and serves a pattern with either label; the pattern's labels
  still decide what matches.
- An index on edges serves a pattern whose edge has the property,
  `(p)-[r:rated {stars: 5}]->(f)` or `WHERE r.at >= 10`: the match starts
  at the ends of the edges it finds, on the side of the pattern's start.
- An index on hyperedges (`CREATE INDEX FOR HYPEREDGE h:execution ON
  (h.execution_id)`, several properties as for nodes) serves `MATCH
  HYPEREDGE` with that label, by `{key: v}` in the pattern or the same
  conditions in its `WHERE`, when no participant is bound (a bound
  participant's incidence list comes first). It holds retracted
  hyperedges too, and the pattern's time and `WHERE` still decide what
  matches. `EXPLAIN` says `by index …`.
- The planner uses an index for `n.key = v`, `{key: v}` in the pattern,
  `n.key IN [...]`, `n.key STARTS WITH 'x'` and ranges (`>`, `>=`, `<`,
  `<=`, and both ends together), when the value can be computed before the
  match (literals, parameters, variables of earlier clauses). It compares
  numbers as numbers (`= 7` finds `7.0`). A comparison with a time value,
  or a property stored as another type, falls back to scanning the label.
- A pattern starts from a node bound by an earlier clause or given by
  `@id`. Otherwise each node's best way in (an index, its smallest label,
  or every node) is estimated, together with the edges followed from it,
  and the cheapest start wins: `status = 'blocked'` (1% of the nodes)
  over `city = 'big'` (half of them) whichever is written first, and a
  label of 1 000 companies over a range that holds every person.
- The estimates come from the **planner's statistics**: for each index,
  its entries, distinct values, the 64 most common values with their
  counts and 64 buckets of equal size (for ranges); for each edge label,
  its edges and the distinct nodes they leave and reach (so 200 people per
  company inward, one company per person outward). They are built from a
  snapshot the first time a namespace is planned, kept in memory, and
  rebuilt when its nodes or edges change by more than a tenth or an index
  is created or dropped (`CALL db.analyze()` rebuilds them at once and
  lists them). They are not stored.
- The patterns of one `MATCH` run in the order that costs least, not as
  written: `MATCH (p:Person)-->(c), (o:Owner {name: 'x'})-->(c)` finds the
  one owner first, then reaches `c` from it and `p` from `c`. A pattern
  that shares a variable with the ones before it goes next, so patterns
  are joined through the variables they share.
- Repeated statements (the same text, any parameters) are parsed once and
  kept in a cache of 1 024; the plan is still made at each run, from the
  current statistics, so a cached statement never uses a dropped index.
- A read-only `MATCH` that starts from 4 096 nodes or more (a label, or an
  index range) and needs every row (no `LIMIT` right after it) splits the
  candidates across threads: the rows, and their order, are the same as on
  one thread, and the query's limits count every thread's reads. The
  process shares at most one thread per CPU among all queries
  (`scan_threads` in `[query]`; 1 turns it off); a query that finds none
  free runs on its own.
- `MATCH … RETURN … LIMIT n` without `ORDER BY`, `DISTINCT` or aggregates
  stops after the rows it needs.
- `MATCH … RETURN … ORDER BY … LIMIT n` (no `DISTINCT` or aggregates)
  keeps only the best `SKIP + LIMIT` rows while it matches, not every
  match: sorting a million nodes for the first 20 holds 20 rows, within
  `max_rows` and `max_memory`.
- A `MATCH` of one node followed by `RETURN … ORDER BY n.key LIMIT k`
  reads an index in its order and stops after the rows it needs: an index
  on `(n.key)`, or on several properties ending with `key` whose others
  have equal values in the pattern or its `WHERE` (`(country, name)` for
  `MATCH (p:Person {country: 'PE'}) RETURN p ORDER BY p.name LIMIT 20`).
  Descending reads it backwards; `SKIP` reads past the rows it skips. It
  does so only while the index holds every node of its labels (each has a
  number, a string or a boolean there): a node without one sorts last
  (first when descending), or first if it holds a list, and the index
  would miss it, so the label is scanned instead. Whether it holds them is
  counted once per commit. `PROFILE` says `index … in order`.
- A match grows from up to 64 starts at a time, one step at a time, and
  reads each node, edge list and edge record once for all the branches
  that reach it (so `PROFILE` counts fewer reads than rows); a step with
  more than 4 096 partial matches goes on in slices, spread over the
  shared threads in a read-only query. Rows come out in the same order as
  one start at a time. With a `LIMIT` right after, starts go one at a time.
- A `MATCH` followed by a `RETURN` or `WITH` with aggregates folds its
  rows into the groups as it finds them, a batch of up to 1 024 at a time,
  instead of holding them all: `count`, `sum`, `avg`, `min` and `max` keep
  one value per group, and only `collect`, `median`, percentiles, `stdev`,
  `variance` and `mode` keep the values they need. Counting millions of
  matches stays within `max_rows`; returning them whole does not. A
  parallel scan computes each batch's group keys and aggregate arguments
  on its own thread; the results, group order and floating-point sums
  included, are the same as on one thread.
- `EXPLAIN` shows where each pattern starts and how many nodes that is
  estimated to find (`index Person_age: … < age, ~420 nodes`, `index
  Person_last_first: last = …, first = …`, `edge index rated_at, where the
  edges leave: at >= …`, `scan of :Person, 2000 nodes`); `PROFILE` adds
  the records each step read.
- Indexes travel with exports and survive `rebuild`; `check` verifies them.

**Limits.** Over HTTP and MCP, each query runs within limits, so one query
cannot take the service down. By default (`[query]` in `grafeno.toml`):

| Limit | Default | What it bounds |
| --- | --- | --- |
| `timeout_secs` | 30 | wall time, checked while reading and inside loops that only compute (`reduce`, comprehensions, `UNWIND`) |
| `max_reads` | 50 000 000 | nodes, edges and index entries read |
| `max_rows` | 1 000 000 | rows held at once, between clauses and inside a match, an `UNWIND` or a sort (rows an aggregate folds are not held) |
| `max_memory_mb` | 512 | one value the query builds (a string, list or map) and, estimated from a sample, the rows held at once |
| `max_cost` | off | the `EXPLAIN` estimate: a statement above it is refused before it runs |

A query over a limit fails with the code `query_limit` and changes nothing;
a query whose client disconnects is cancelled. Two more bounds hold
everywhere: an expression may nest at most 200 levels deep (parentheses,
lists, calls, and chains of operators: `a OR b OR …` with hundreds of terms
is better written `x IN [...]`), and a value at most 128 lists or maps
deep. Past either, the query fails with an error instead of exhausting the
stack. The library and the local shell run without the other limits
(`grafeno_query::execute_with` takes them).

## Transactions

Every statement runs in one transaction: all of its changes or none,
checked against constraints and indexes, invisible to others until it
commits, and durable once it has. To make several statements one
transaction, put them between `BEGIN` and `COMMIT` (or `ROLLBACK`) in the
shell or a script, or use `POST /v1/{ns}/transactions` over HTTP:

```text
BEGIN;
MATCH (a:Account {id: 'a'}) SET a.balance = a.balance - 100;
MATCH (b:Account {id: 'b'}) SET b.balance = b.balance + 100;
COMMIT;
```

`BEGIN READ ONLY` reads one snapshot throughout. A writing transaction
holds the writer while it is open: writes are one at a time, so
transactions are serializable, and other writes wait for it (a server
rolls back one that stays idle too long). If a statement in it fails, the
transaction can only be rolled back: the failed statement may have
written part of its work. `BEGIN`, `COMMIT` and `ROLLBACK` sent to `/query`
are refused, since that endpoint runs one statement as one transaction.

## Namespaces

A namespace is created by its first write, or explicitly, with a comment
that says what it is for:

```text
CREATE NAMESPACE crm COMMENT 'customers and their orders';
CREATE NAMESPACE 'team-a' IF NOT EXISTS;     // quote names with a dash
ALTER NAMESPACE crm SET COMMENT 'customers';
ALTER NAMESPACE crm REMOVE COMMENT;
DROP NAMESPACE 'team-a' IF EXISTS;           // with everything in it
SHOW NAMESPACES;
```

Each returns the namespace's row (`name`, `nodes`, `edges`, `created_at`,
`description`); a `DROP` returns how many nodes and edges went, and the
write stats count `namespaces_created` and `namespaces_dropped`. Run over
HTTP, a statement may be sent through any namespace's `/query`; what it
needs is on the namespace it names: creating needs the right to create
that namespace, `ALTER` the namespace's `schema` privilege, `DROP` its
`drop` privilege (as `POST /v1/namespaces`, `PATCH` and `DELETE
/v1/namespaces/{ns}` need). In a cluster with several groups, it must be
sent through a namespace of the group the named one belongs to (group 0
for a new one).

### Indexing policies

A namespace's policy says which of its node properties get indexes
without a `CREATE INDEX` (phase 6 of the storage roadmap):

```text
CREATE NAMESPACE shop OPTIONS {indexing: {mode: 'automatic'}};
ALTER NAMESPACE docs SET INDEXING {mode: 'hybrid', exclude: ['raw'],
  labels: {Doc: {properties: {title: ['fulltext'], year: ['range']}}}};
ALTER NAMESPACE crm SET INDEXING {mode: 'manual'};
```

- **automatic**: when a write gives a label a property it has not had,
  its first value decides: a string of up to 256 characters, a number or
  a boolean get a property index (equality, ranges, prefixes); a longer
  string a full-text index (`auto_Label_property_text`); lists, maps and
  nulls none. At most 32 automatic indexes a label (`max_per_label`).
- **manual**: none; indexes come from `CREATE INDEX` or the `indexes` of a
  node write.
- **hybrid**: automatic, with rules first: a rule for the label and
  property, then an exclusion (`exclude`, for every label or one), then a
  rule for the property in any label (`properties`), then the automatic
  decision. A rule is a list of `exact`, `range`, `fulltext`, or `none`.
- **default**: the database's setting: automatic for a server (`[indexing]
  mode`), manual for the library. A namespace made by an earlier release
  has no policy and stays manual until `grafeno storage apply --indexing`
  gives it one.

Automatic indexes are ordinary indexes named `auto_Label_property`:
`SHOW INDEXES` shows `origin` `auto` and `uses` (the reads that used each
since the server started); they are replicated, exported, dropped (a
dropped one is not made again) and replaced by a `CREATE INDEX` of the
same shape. Changing a policy never drops or builds indexes for what is
already stored: `grafeno storage apply --indexing automatic` does.

### Aliases

An alias is a name that stands for one namespace wherever a namespace name
goes: the HTTP routes under it, GQ statements sent there, MCP tools and the
shell's `\use`. Moving it to another namespace is one commit, so a new
version can be built and switched to with no pause:

```text
CREATE ALIAS people FOR NAMESPACE people_v1;    // IF NOT EXISTS leaves one as it is
// … build people_v2 …
ALTER ALIAS people SET NAMESPACE people_v2;     // the next request reads people_v2
SHOW ALIASES;                                   // name, namespace, previous, updated_at
DROP ALIAS people IF EXISTS;                    // the alias, not its namespace
```

Each returns the alias's row (`previous` is the namespace `ALTER` moved it
from); the write stats count `aliases_set` and `aliases_dropped`. Rights are
the namespace's, not the alias's: creating or moving one needs the `schema`
privilege on the namespace it points at and on the one it leaves, `DROP
ALIAS` on the one it points at, and `SHOW ALIASES` lists those whose
namespace the caller may read. An alias cannot take a namespace's name or
point at another alias, a namespace cannot be created with an alias's name,
and `DROP NAMESPACE` refuses a namespace that aliases point at. In a cluster
with several groups, aliases live in group 0: send these statements through
a namespace of group 0 (or use `/v1/aliases`).

A namespace, its indexes and constraints and some first data can be set
up from one script, kept with an application's code:

```text
// setup.gq
CREATE NAMESPACE crm IF NOT EXISTS COMMENT 'customers and their orders';
\use crm
CREATE INDEX IF NOT EXISTS FOR (c:Customer) ON (c.name);
CREATE CONSTRAINT IF NOT EXISTS FOR (c:Customer) REQUIRE c.email IS UNIQUE;
MERGE (:Customer {email: 'ana@example.org', name: 'Ana'});
```

```bash
grafeno shell --config /etc/grafeno/grafeno.toml --stop-on-error -f setup.gq
```

`--stop-on-error` stops at the first statement that fails; without it the
rest of the script still runs and the exit code says something failed.

## Event subscriptions

The change log (`GET /v1/{ns}/changes`) says which records changed. An
event subscription also records their values, for the changes it follows.
Subscriptions are off unless the server's settings say `[events] enabled
= true`; until then `CREATE EVENT SUBSCRIPTION` is refused.

```text
CREATE EVENT SUBSCRIPTION moves ON PROPERTIES FOR :Person KEYS city;
CREATE EVENT SUBSCRIPTION lima ON NODES WHERE p.city = 'Lima'
  DELIVER TO WEBHOOK 'https://example.org/hook' SECRET $secret;
CREATE EVENT SUBSCRIPTION embeddings IF NOT EXISTS ON TEXT, VECTORS FOR :Doc WITH VECTORS;
SHOW EVENT SUBSCRIPTIONS;
DROP EVENT SUBSCRIPTION lima IF EXISTS;
```

| Part | What it does |
| --- | --- |
| `ON NODES` / `EDGES` | nodes or edges created, changed or deleted: their properties before and after |
| `ON HYPEREDGES` | hyperedges created, changed (properties or participants) or deleted: their properties before and after |
| `ON PROPERTIES` | records whose properties changed; with `KEYS a, b`, only changes of those keys |
| `ON TEXT` | nodes whose text changed: the new text |
| `ON VECTORS` | nodes whose vector changed; `WITH VECTORS` adds the new vector itself |
| `FOR :A\|B` | only records with one of these labels (before or after the change) |
| `WHERE key = value AND …` | only records with these values, before or after (`x.key` also works); values are literals or parameters |
| `DELIVER TO STREAM` | read by clients (the default) |
| `DELIVER TO WEBHOOK 'url' [SECRET 's']` | posted in order, signed like webhooks (`X-Grafeno-Signature`) |

An event is a change log entry with `values`: `before` and `after` (the
record's properties; `before` is absent for a creation, `after` for a
deletion), `changed` (the keys whose values differ), `text`, `vector`,
`vector_changed`, and `subscriptions` (the ones it is for). Several
changes to one record in one transaction are one event. Clients read them
at `GET /v1/{ns}/events/{name}?since=` (continue after the page's
`through`), or as server-sent events named `event`; a webhook receives
`{namespace, subscription, events, last, gap}`. Events keep the change
log's order and window: a reader that falls behind the window gets a
`gap`. `SHOW EVENT SUBSCRIPTIONS` returns `name`, `on`, `labels`, `keys`,
`where`, `vectors`, `delivery` (`stream` or the URL; never the secret),
`created_at` and `created_by`.

These statements and reading the events need the namespace's `events`
privilege (administrators have it), and reading also needs `read`. A
reader whose roles limit which records it sees is refused the events,
since they show whole records.

## Server settings

A server's owners read and change its settings file (`grafeno.toml`) in
GQ, as `grafeno config get/set/unset` does from a shell:

```text
SHOW SETTINGS;
ALTER SERVER SET maintenance.window = '01:00-03:00';
ALTER SERVER SET maintenance = {compact: 'window', window: '02:00-04:00', maximum: true};
ALTER SERVER SET changes.max_age_days = 30;
ALTER SERVER RESET maintenance;
```

A key is a name (`addr`) or a section and a name (`maintenance.window`); a
value is a literal, and a map sets a section whole. `SHOW SETTINGS`
returns `key` and `value` for every setting the file gives (the token and
the cluster's secret show as `(hidden)`). `ALTER SERVER SET` returns `key`,
`value` and `applied`; `RESET` returns `key`, `reset` (whether the file had
it) and `applied`. `applied` is `now` for the maintenance, which a running
server takes at once, and `when the server restarts` for the rest. A value
the server would not take is refused and the file is left as it was;
comments in the file are kept. Secrets are not set here: the token is
changed with `grafeno config token --rotate`. Only owners may run these
statements, and only on a server started from a settings file.

## Users, roles and privileges

Accounts and roles (see the server's README) are managed in GQ by those who
may: `manage_accounts` for users and for giving roles to them,
`manage_roles` for roles and grants; only superusers make or change
superusers. These statements need no privilege on the namespace they are
sent to. Names with `-`, and namespace patterns, are quoted.

```text
CREATE USER ana SET PASSWORD $password;          // a user signs in
CREATE SERVICE ACCOUNT indexer;                 // a service account uses API keys
ALTER USER ana SET STATUS SUSPENDED;            // or ACTIVE; ends its sessions
ALTER USER ana SET EXPIRES '2027-01-01';        // null: never
ALTER USER ana SET PASSWORD $new SET DESCRIPTION 'research';
DROP USER indexer IF EXISTS;                    // with its keys and sessions

CREATE ROLE analyst SET DESCRIPTION 'reads the teams';
GRANT read, algorithms ON NAMESPACE 'team-*' TO analyst;
DENY read ON NAMESPACE 'team-secret' TO analyst;   // a denial wins
GRANT editor ON NAMESPACE notes TO analyst;        // a level: reader, editor, admin
GRANT read ON NODES Person IN crm TO analyst;      // EDGES works_at IN crm for edges
DENY read ON PROPERTY Person.email IN crm TO analyst;
GRANT metrics, backup ON SERVER TO analyst;
REVOKE DENY read ON NAMESPACE 'team-secret' FROM analyst;   // REVOKE GRANT …, or both
GRANT ROLE analyst TO ana;                      // to an account or another role
REVOKE ROLE analyst FROM ana;
DROP ROLE analyst;                              // every holder loses it

SHOW USERS;                  // name, kind, roles, grants, superuser, status, expires_at, created_at
SHOW ROLES;                  // name, built_in, roles, privileges, description
SHOW PRIVILEGES;             // the catalog: privilege, on
SHOW PRIVILEGES FOR ana;     // source, access, privilege, on (a role's, or an account's through its roles)
SHOW CURRENT USER;           // name, kind, superuser, roles, effective_roles
```

Record policies (14.4) limit a role to the records that match a condition,
for reads, writes or both; they narrow, like denials, so a record must
match every policy that covers it:

```text
RESTRICT analyst ON NAMESPACE crm NODES Customer WHERE tenant = $account.tenant;
RESTRICT writer ON NAMESPACE 'team-*' FOR WRITES WHERE @recorded_by = current_user();
RESTRICT auditor ON NAMESPACE crm FOR READS WHERE region = 'eu';
UNRESTRICT analyst ON NAMESPACE crm NODES Customer WHERE tenant = $account.tenant;
ALTER USER ana SET ATTRIBUTE tenant = 'acme';    // what $account.tenant is for ana
```

What a caller may not read is absent from every result, as if it did not
exist: nodes it may not read (a denied label, or a policy), edges whose
label it may not read or that lead to such nodes, and hidden properties,
from records, maps, `keys()`, `properties()`, filters (`WHERE n.email = …`
finds nothing) and indexes. `count`, paths, `EXISTS`, procedures,
algorithms and `history()` see only the rest; `EXPLAIN` shows no counts or
estimates there. A writing statement that would change something its
caller may not (a label, a property, a policy) fails whole and names the
privilege; records it may not see are not matched.

The audit log (14.5) is read with `db.audit(since, limit)`, by an account
with the `audit` privilege:

```text
CALL db.audit(0, 1000) YIELD seq, at, kind, account, via, address, target, outcome, detail
WHERE kind IN ['signin_failed', 'lockout', 'refused']
RETURN seq, at, kind, target, address ORDER BY seq DESC LIMIT 20;
```

Writing statements answer one row, `result`, saying what changed
(`granted 2 privileges on namespace team-* to analyst`). `EXPLAIN` of a
statement the caller may not run says which privilege it lacks, in a
`DENIED` step, and runs nothing; this holds for any statement
(`EXPLAIN MATCH (n) DETACH DELETE n` names `create`, `update` or `delete`
when one is missing).

## Choices to know

These are pinned in `crates/grafeno-query/tests/conformance/scenarios.txt`,
the language's conformance scenarios.

- Every node needs a label: `CREATE ({n: 1})` is refused.
- A variable-length edge reaches each end node once, at its shortest
  distance, not once per path: where several paths lead to a node there is
  one row, and `(a)-[:T*2]->(x)` does not find a node that also has a
  shorter way from `a`.
- `allShortestPaths` therefore gives one path per end.
- `id(x)` is a string (a UUID), not an integer.

## Not supported (yet)

- `UNION` inside `CALL { … }`, and path variables in `CREATE` and
  `MERGE`.
- A binary wire protocol: clients use the HTTP API or MCP.
- Graph algorithms over several namespaces at once. Recall with graph
  expansion and memory ranking is in the shell's `\recall` and
  `\context`, and in the HTTP API; hybrid search itself is
  `db.search(text, {mode: 'hybrid', …})`.
