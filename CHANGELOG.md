# Changes to the Grafeno engine

The engine (`grafeno`: the server, the shell, the administration commands
and its installers) has its own versions and releases, tagged
`v<version>`; Grafeno Studio and Grafeno Desktop have theirs, in their own
repository. A version's section here is its release's notes;
the release workflow refuses a tag whose version has no section.

What the engine speaks to clients is versioned apart from it: the HTTP
API version (`GET /v1/about`, now 1) changes only when a change would
break a client of the previous one, and the database files' layout
version (18, 19 for a file that holds hyperedges, and 20 to 22 once it
holds the storage formats of 0.6.0) is upgraded in place, with a copy
kept first.

## 0.7.0 (2026-11-29)

Loads that finish by themselves, settings by command and by GQ, and
entity resolution as patient and person indexes do it: probabilistic
record linkage (Fellegi-Sunter) trained on the data, blocking passes, and
weights and biases per field. Counting neighbors, `DISTINCT` and `LIMIT`
no longer walk what they do not need. Nothing changes in the file layout
or the HTTP API (still 1): new routes and fields are added beside the old
ones.

- **Changed**: counting neighbors no longer walks them. `MATCH (a…)-[:T]-(b)
  RETURN a.x, count(b)` (or `count(*)`, `count(r)`, with ORDER BY, SKIP,
  LIMIT and a WHERE on the anchor) counts each anchor's neighbors from the
  adjacency entries, the counted end's label from the label index, and
  `MATCH ()-[r:T]->() RETURN count(r)` counts a type's facts the same way.
  On a million records linked to 91 nodes, the count per node went from
  over 30 s (the query limit) to 2 s, and the count of the facts to 0.3 s.
- **Changed**: a `LIMIT` stops the last step of a pattern once it has its
  rows: ten neighbors of a node with a million facts in 0.35 s, where the
  whole neighborhood was walked first.
- **Added**: blocking passes for entity resolution. A match rule's
  `blocking` lists passes of keys, a property or functions of one
  (`phonetic_es(first_word(surname))`, `year(born_on)`, `initials`,
  `prefix`, …); a record's candidates are the nodes that share every key
  of a pass. Storing the rule builds a blocking index per pass, kept up
  to date by writes and never used by plans (`SHOW INDEXES` kind
  `blocking`); a block larger than its pass's `limit` gives no
  candidates; each candidate says which passes found it.
- **Changed**: without blocking passes, a value of an exact index held by
  more than 1 000 nodes (a sex, a country) gives no candidates, instead
  of the first thousand.
- **Added**: probabilistic record linkage. A match rule takes `model:
  "fellegi_sunter"`: each field agrees, partly agrees or disagrees (its
  `agree` and `partial` similarities), each level adds `weight × log2(m /
  u) + bias` bits, an equal value can weigh by how common it is among
  the label's nodes (`frequency`), and the bits with the prior make the
  probability of a match; `db.match` and `POST /v1/{ns}/match` give each
  field's `level` and `bits` and the match weight. `TRAIN MATCH RULE FOR
  :Label` and `POST /v1/{ns}/match-rules/{label}/train` estimate `u`
  from random pairs and `m` by expectation maximization. On a million
  person records with typing errors, the trained rule found the right
  record first in every case and brought the records of other people
  left to review from 18-51% (by weight) to 2.5-6%.
- **Added**: a field's `bias` (added to its similarity, or to its bits)
  and a rule's `bias`, beside the weights; a property compared by
  several measures weighs each by its own weight.
- **Added**: match rules in GQ: `SHOW MATCH RULES`, `CREATE [OR REPLACE]
  MATCH RULE FOR :Label {…}`, `DROP MATCH RULE FOR :Label [IF EXISTS]`
  and `TRAIN MATCH RULE FOR :Label [{…}]`.
- **Fixed**: `RETURN DISTINCT` and `WITH DISTINCT` right after a `MATCH`
  fold its rows as they are made, as aggregates do, holding one row for
  each distinct value: on a million nodes, `RETURN DISTINCT p.kind` held
  every node first and stopped at the query's memory limit.
- **Added**: settings by command and by GQ, without editing the file:
  `grafeno config get | set | unset` and, for owners, `SHOW SETTINGS`,
  `ALTER SERVER SET key = value` and `ALTER SERVER RESET key`. The file
  keeps its comments, a value the server would not take is refused, and
  secrets are never shown. A running server takes its maintenance at
  once; other settings when it restarts. A `[maintenance]` window given
  without `compact` turns compaction on, and a window is checked even
  when compaction is off.
- **Changed**: a server without a `[maintenance]` section compacts its
  file every night between 03:00 and 05:00 UTC, packing partly filled
  pages too, when at least 256 MiB and a quarter of the file would come
  back (free pages and, when packing, the space inside partly filled
  ones): what a bulk load leaves is given back at a quiet time. A section
  given is taken as it is; `compact = "off"` turns it off.
- **Changed**: the finish of a load on a server does not compact: on a
  large file a pass holds every request for as long as it takes (34 s to
  give back 2 GiB of a 4.3 GiB file). Free pages are used again by later
  writes, and the nightly compaction gives back the rest. `grafeno
  import`, which has the file alone, still compacts.
- **Added**: a load finishes by itself. Once its records and indexes are
  in, `grafeno import` (JSON Lines, CSV, GraphML) and the server's
  imports train dictionaries on what was loaded, rewrite its values
  compressed and compact the file, partly filled pages packed too, so
  that the load itself does none of it as it writes. Only namespaces with
  enough values for a dictionary are compressed, so a small load keeps
  the file's layout; compression off skips it. `grafeno import
  --no-finish` and `?finish=false` leave the namespaces as loaded.
  `Grafeno::finish_load`, `Grafeno::import_finished` and their `Writer`
  counterparts in Rust.
- **Added**: a server's import answers once its records are in, and they
  can be read and written at once: the indexes it held back are declared
  empty and built in the background, a chunk at a time between other
  writes (`SHOW INDEXES` shows them `building`; writes keep them up to
  date, reads use them once they are done, so a query never sees half an
  index), and then the load is finished as above. It answers with
  `finishing`. Value indexes of nodes (also fuzzy) build so; unique,
  full-text and vector ones as before. `Writer::import_in_background`
  in Rust; a lookup by name in an index still being built is refused.
  The export is read as it arrives, so the first chunks can be read
  while the rest is still coming, and the finish compacts in short
  passes (packing partly filled pages held every request for one long
  pass).
- **Changed**: planner statistics are built in the background over
  100,000 nodes and edges (it was a million): a first query on a
  namespace of a million records waited about a second for them.
- **Changed**: an index built over more than a million records keeps its
  sorted runs of entries apart and merges them at the end, so the index
  is written in key order once: runs inserted one after another landed
  all over the index, and on a large one each read and rewrote pages
  scattered across the file. Memory stays at one run.
- **Changed**: a count an index answers reads no record: `MATCH
  (n:Label) WHERE … RETURN count(n)` (or `{key: value}` in the pattern,
  or `count(*)`) is counted from the entries of the index its start reads
  when that index is on exactly that label and every condition is one
  the index reads (`=`, `IN`, `STARTS WITH`, a range; on a composite
  index, its first properties too). A bound left out of a range takes
  away the nodes with exactly that value. On 2 million nodes, counts
  that walked the records took 4 to 10 times longer (`age = 42`: 54 →
  5 ms; a range of 222,000 nodes: 367 → 100 ms). Any other condition,
  label or view reads the records as before.

## 0.6.2 (2026-11-29)

Large bulk loads and large namespaces: imports that survive being
stopped, index builds in bounded memory, and counts, first queries and
storage reports that no longer read the whole file. Nothing changes in
the file layout or the HTTP API (still 1).

- **Fixed**: a bulk import (`grafeno import --bulk`, `POST
  /v1/import?bulk=true`) made its chunks durable only at the end, so a
  process stopped midway left the file as it was before the import.
  Chunks are now made durable every million records or minute, and the
  records are durable before the indexes held back are built, in a
  transaction of their own. Importing again replaces the records it has,
  by id.
- **Fixed**: building an index read every record it covers, with every
  property, into memory first, then every entry: on a large bulk load
  the indexes held back could take more memory than the machine had.
  Over a million records, a value index (also unique, composite, fuzzy,
  on edges) is now filled as the records are read, in sorted runs of 4
  million entries; a unique one checks each run against the runs
  before. Full-text and vector index builds still read their records
  first.
- **Changed**: `MATCH (n:Label) RETURN count(n)` (or `count(*)`, or
  without a label) is answered from the label's counter instead of
  reading every node. Only a bare count, read by a reader who sees every
  record; anything more (a condition, `DISTINCT`, a view) reads the
  nodes as before, and so do the limits on reads.
- **Changed**: the planner's statistics of a namespace over a million
  nodes and edges are built on a thread of their own, and the query that
  asked plans without them, as before they existed, instead of waiting
  while every index is read. They are built in one pass over each index
  (it was two), the bucket bounds from a uniform sample of 65,536 values
  (exact for smaller indexes). Closing the database stops that thread
  and waits for it, so the file is always closed cleanly.
- **Changed**: `grafeno storage stats` (and `GET /v1/storage`, `grafeno
  storage status`) read each table's pages once instead of twice: the
  pages in use are the tables' own, without redb's second walk of the
  whole file. `grafeno storage stats --quick` lists each table's entries
  and the file's size without reading any page, at once on any file.

## 0.6.1 (2026-11-28)

A fix for rebuilding indexes. Nothing changes in the file layout or the
HTTP API (still 1).

- **Fixed**: rebuilding indexes (`grafeno rebuild`, `POST
  /v1/{ns}/rebuild`, a migration's `--reindex-existing`) rewrote every
  node, edge and text in the encoding in use, so a migration to JSON with a
  reindex, on a file with dictionaries, compressed every record and then
  rewrote it back, and reported more records rewritten than its plan said
  (Studio showed "3,000 / 0"). A rebuild now leaves records and texts as
  they are stored and rebuilds only what derives from them.

## 0.6.0 (2026-11-28)

Smaller files and cheaper loads: compression on by default, typed binary
records, packed full-text postings, vector links by number, automatic
indexing per namespace, online compaction, and `grafeno storage` to
migrate an existing database (`docs/storage-migration.md`). On the
storage suite, against 0.5.3, every dataset stores 21–47% less (the
catalogue 341.8 → 229.3 MiB, the graph 339.1 → 179.3), loads are up to
35% faster and reads through many records 10–24% faster; a lookup by
code takes 5 µs more and node text search 13% more, the price of
decompressing. The HTTP API stays 1. Files are upgraded in place and stay
readable by 0.5.x until they hold a new format (layouts 20–22, which
0.5.x refuses with a message); `grafeno storage apply` brings them back.
In a cluster, keep `[storage] compression = "off"`, `fulltext =
"entries"` and `vector_links = "ids"` until every member runs 0.6.0
(`docs/cluster-runbooks.md`, "Storage migrations").

- **Added**: the storage migration guide (`docs/storage-migration.md`,
  `docs/migracion-almacenamiento.md`): what changed, how to look, plan,
  apply, resume and verify, going back, containers and clusters. Scripts
  in `packaging/scripts` wrap `grafeno storage apply` for a systemd
  service (`storage-upgrade.sh`), the Windows service
  (`storage-upgrade.ps1`) and a container or Compose service
  (`storage-upgrade-container.sh`): they show the plan, stop the service,
  migrate (with a copy kept first) and start it again.
- **Added**: online compaction. A running server gives the space that
  deletes freed back to the system without stopping: `POST
  /v1/storage/compact` (owners) compacts now, and `[maintenance] compact =
  "window"` with a `window` (UTC) compacts within it when enough would come
  back (`min_free_mib`, `min_free_percent`), stopping at `max_secs`. A pass
  holds the database for a moment: requests that come meanwhile wait for
  it instead of failing. On a file of 272 MiB with three quarters deleted
  it took 0.4 s, left 57.3 MiB (what a `vacuum` of the closed file leaves),
  and held requests at most 0.44 s. `Grafeno::compact_online` in Rust.
- **Changed**: with compression on, nodes and edges are stored as typed
  binary records instead of JSON, and read about twice as fast: queries
  that go through many records are 12–30% faster (two hops in a graph of
  550,000 records 13.2 → 9.3 ms; an unindexed count over 300,000 rows 115
  → 100 ms), and edges take 11% less space. They read, export and replicate
  exactly as before. A file keeps JSON until its first compressed value,
  so it stays readable by earlier releases until then; compression off
  keeps JSON, and `grafeno storage apply --encoding json` brings every
  record back.
- **Changed**: vector indexes store their graph's neighbor lists in a
  quarter of the space. Each vector gets a number in its space, and a
  list keeps numbers of one to three bytes instead of 16-byte ids: the
  same neighbors, in the same order, so searches return the same nodes
  and scores. On 100,000 vectors of 64 values the links went from 45.6 to
  10.0 MiB (plus 5.3 MiB of numbers) and the file stored 12% less;
  searches cost the same, a load and a single write about 8% more. New
  and compacted spaces take it; existing ones keep theirs until compacted
  (`grafeno storage apply --vector-links numbers`). The first space in it
  makes the file layout 22, which earlier releases refuse; `[storage]
  vector_links = "ids"` (`OpenOptions::vector_links`) keeps the earlier
  format, and `grafeno storage apply --vector-links ids` brings a file
  back.
- **Changed**: full-text indexes take a fifth less space. Their postings
  move to a table of their own, one entry per term and node with the
  fields, frequencies, lengths and positions packed as varints, instead
  of one key per term, field and node. Searches return the same nodes, in
  the same order, with the same scores. On the storage suite the
  catalogue's full-text index went from 105 to 84 MiB and the documents'
  from 237 to 197 MiB; building one is 20% faster. New and rebuilt indexes
  take the new format; existing ones keep theirs until rebuilt (`grafeno
  storage apply --reindex-existing`). The first index in it makes the file
  layout 21, which earlier releases refuse; `[storage] fulltext =
  "entries"` (`OpenOptions::fulltext`) keeps building the earlier format,
  and `grafeno storage apply --fulltext entries --reindex-existing` brings
  a file back to its earlier layout.
- **Changed**: bulk loads into an automatic namespace build their
  automatic indexes after the load instead of record by record: imports
  (`grafeno import`, `POST /v1/import`), document ingestion and a `CALL
  { … } IN TRANSACTIONS` whose subquery only creates. The new indexes of
  a label are filled from one read of its records; an import's own
  indexes (but unique ones) are created after its records too. Loading
  300,000 rows with six automatic indexes took 8.6 s against 12.3, and
  less than loading them into a manual namespace and creating the same
  indexes afterwards (10.2 s). An `IN TRANSACTIONS` that matches or merges
  still decides as it goes, since it looks records up.
- **Added**: indexing policies per namespace. In `automatic` mode, the
  first value of a label's property decides its index as it is written:
  a string of up to 256 characters, a number or a boolean get a property
  index (equality, ranges, prefixes), a longer string a full-text index;
  lists, maps and nulls none, nor do properties starting with `@` or `_`.
  `hybrid` adds rules and exclusions (a rule for the label's property,
  then an exclusion, then a rule for the property in any label, then the
  automatic decision); `manual` indexes only what `CREATE INDEX` makes.
  Automatic indexes are ordinary ones named `auto_Label_property`, at most
  32 a label; one dropped is not made again. A server's namespaces are
  automatic unless they say otherwise (`[indexing] mode`); the library's
  are manual (`OpenOptions::indexing`); namespaces made by an earlier
  release stay manual until `grafeno storage apply --indexing automatic`
  gives them the policy and builds the indexes it wants for their data
  (`grafeno storage status` lists them). Changing a namespace's mode
  builds nothing: only properties it has not seen get indexes. Set with
  `CREATE NAMESPACE … OPTIONS {indexing: {...}}`, `ALTER NAMESPACE … SET
  INDEXING {...}` or `indexing` in `POST`/`PATCH /v1/namespaces`; a node
  written over HTTP may name the indexes it wants (`indexes`). `SHOW
  INDEXES` has two more columns: `origin` (`manual`, `auto`) and `uses`,
  the reads that used each index since the server started.
- **Added**: storage migrations. `grafeno storage status`, `plan`,
  `apply`, `resume` and `verify` (the server stopped) rebuild indexes
  (`--reindex-existing`), rewrite records, texts and logs into another
  encoding (`--encoding compressed|json|envelope`), check every
  namespace and that every record reads as before (`--verify`) and
  compact (`--compact`), in batches whose
  checkpoint is saved with them: a migration killed at any point resumes
  and ends with the same data, and running it again changes nothing.
  `apply` copies the file first and checks the copy. Migrations are
  recorded in the file, with their steps, counts and results; a running
  server lists them and runs one through its writer at
  `/v1/storage/migrations` (owners), and logs at start, and reports in
  `GET /v1/storage` (`pending`), the work waiting: free pages, space lost
  inside pages, a migration, namespaces without compression
  dictionaries.
- **Added**: lossless compression of stored values, on by default
  (`[storage] compression = "auto"`; `"off"` writes values as they are).
  Node, edge and hyperedge records, texts, the change log, the audit log
  and the replication log are compressed with Zstandard and a dictionary
  trained per namespace and kind of value; a value is kept compressed
  only when it saves 12%, values under 1 KiB wait for their dictionary,
  and every compressed value is decompressed and compared before it is
  written. The server trains the dictionaries that namespaces with 1,000
  values or more lack, in the background
  (`[background] train_dictionaries_every_secs`, 600; each member its
  own), and `grafeno storage apply --encoding compressed` trains them and
  rewrites what is already stored. On 100,000 catalogue entities: nodes
  49.2 → 10.3 MiB, edges 28.4 → 11.0, the change log 52.4 → 26.2; with
  `--reindex-existing --verify --compact`, the file went from 1,028 MiB
  to 311 MiB in 67 s, every record read back as before (`vacuum
  --maximum` alone: 403 MiB). Across the six datasets of the storage
  suite, stored bytes are 13–45% lower and every result is unchanged;
  writes and lookups take as long as before, reads that go through many
  records (scans, traversals) 8–12% longer. `GET /v1/storage` and `grafeno storage status`
  list the dictionaries.
- **Changed**: layout 20. A file becomes layout 20 with its first
  compressed value (or dictionary): earlier releases refuse it, with a
  message, instead of misreading it. A file never compressed stays 18 or
  19 and earlier releases keep opening it. To go back to an earlier
  release, `grafeno storage apply --encoding json` over the whole file
  (with compression off) rewrites every value as JSON and gives the file
  its earlier layout back. On a cluster, keep compression off until
  every member runs this release: a snapshot of a compressed member is
  layout 20, which a member of an earlier release refuses. Values are
  stored in a versioned envelope (a
  tag byte, its version, the codec, the length, the dictionary): an
  envelope from a newer release, an unknown codec or dictionary, or a
  wrong length is an error, never misread, and `grafeno check` reports
  values that do not decode.
- **Fixed**: rebuilding indexes (`grafeno rebuild`, `POST
  /v1/{ns}/rebuild`, a migration) wrote every node and edge to the change
  log as updated, a change event each; it writes nothing there now.
- **Changed**: writes keep indexes for less. An index whose properties a
  change does not touch keeps its entries without computing them (a
  full-text index tokenized its fields four times for any change: setting
  an unrelated property cost 123 µs, now 14), a full-text index analyzes
  its fields once for entries and BM25 counts (creating a node with one,
  142 µs → 89), and a write transaction reads the namespace's index
  definitions once instead of at every write. Building an index inserts
  its entries in key order: a full-text index of 20,000 nodes leaves 0.4
  MiB fragmented instead of 11.9 and builds in 0.89 s instead of 1.10.
- **Changed**: redb 5.0 (from 4.4). Files stay interchangeable both ways:
  this build opens files of earlier releases as they are, and earlier
  releases (redb 4.4) open the files it writes, so going back after an
  upgrade still works. On Linux, a build with redb 4.2 or older must not
  open a file while this one has it open (their file locks differ).
  Building Grafeno now needs Rust 1.90.
- **Added**: `grafeno vacuum --maximum` also packs partly filled pages:
  the space lost inside pages comes back too. On 100,000 catalogue
  entities, 403 MiB against 555 with `vacuum` (1,028 before).
- **Added**: what a database takes on disk. `GET /v1/storage` (owners)
  and `grafeno storage stats` give each table's entries, stored bytes,
  B-tree metadata and space lost inside pages, the file's size, the pages
  in use and the free pages a compaction can give back
  (`Grafeno::storage_usage`); with `?namespaces=true` (`--namespaces`),
  each namespace's records and their bytes. The storage baseline of six
  datasets is in `docs/benchmarks.md`.
- **Added**: entities looked up as rows of a table. `POST
  /v1/{ns}/nodes/find` (`ReadTx::find_nodes` in Rust) takes a label,
  conditions on properties (`eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `in`,
  `prefix`, `exists`), one property to sort by and a page size, and pages
  with a cursor that starts right after the last node, so pages neither
  skip nor repeat nodes while others write; an index on the properties
  with equal values and then the sorted one reads each page in order and
  stops. On 1,000,000 people, every `PE` person by name took 0.56 ms a
  page of 100.
- **Fixed**: CSV and GraphML imports (`/v1/{ns}/import/nodes.csv`, …)
  wrote around the writer, in transactions of their own that took its
  lock in turn with it: while 500,000 nodes were imported from CSV, an
  agent's writes waited up to 2.1 s (p99 1.7 s). They now go through the
  writer's bulk lane, 2,000 records a transaction, as JSON imports do:
  p99 97 ms, at most 109 ms. A cluster member refuses them, as it does
  JSON imports, instead of writing them on its own copy only.
- **Fixed**: under many clients, the writes waiting for the writer each
  held one of the `max_requests` turns and a thread, and the reads queued
  behind them or got 503. A write now gives its turn back while it waits,
  and waits without a thread. With 2,000 connections at once (a fifth
  writing), the server answered 3,342 requests a second with no 503,
  where it answered 1,791 and refused 40,891; reads took 55 to 74 ms at
  the median instead of 673 to 704.
- **Fixed**: on Linux, past about a thousand connections the server ran
  out of file descriptors (the soft limit a shell or systemd leaves is
  1,024; 756 of 1,500 connections failed). It raises the soft limit to
  the hard one, up to 65,536, when it starts, and the systemd units set
  `LimitNOFILE=65536`.
- **Added**: `CALL { … } IN TRANSACTIONS [OF n ROWS]` in GQ: a large
  write in batches, each a transaction of its own, through the writer's
  bulk lane over HTTP, so interactive writes run between them; a `MATCH`
  right before it hands its rows over as it finds them instead of holding
  them all. It rewires edges in bulk keeping their history (a new edge to
  the new end, the old one ended): 1,000,000 edges in 186 s through
  batches of 5,000, while an agent's writes waited at most 1.7 s (a
  batch), where one transaction of 200,000 held them for 20 s. The rows
  are read first and wait as ids, and the snapshot goes before the first
  commit: kept open across the commits, it stalled every reader and
  writer for up to 23 s. A query's limits bound each batch.
- **Added**: namespace aliases. An alias stands for one namespace in
  every route under `/v1/{alias}/…`, in GQ, MCP and the shell, and moves
  to another namespace in one commit (`PUT /v1/aliases/{name}`, `ALTER
  ALIAS people SET NAMESPACE people_v2`): build a new version, then switch
  with no pause. Rights are the namespace's; moving one needs `schema` on
  both namespaces. A namespace can no longer be called `aliases`.
- **Changed**: `MATCH … RETURN … ORDER BY … LIMIT n` keeps only the best
  rows while it matches: sorting a million nodes for the first 20 went
  over `max_memory`, and now holds 20 rows (1.4 s without an index). A
  `MATCH` of one node sorted by an indexed property (after equal values
  for the index's first properties, such as `(country, name)` for every
  `PE` person by name) reads the index in order and stops: 0.12 ms
  against 182 on 1,000,000 people. It does so while the index holds every
  node of its labels and when it reads fewer entries than sorting the
  candidates of another index.
- **Fixed**: an index on several properties served a lookup on its first
  ones alone, and missed the nodes without the later ones: with an index
  on `(last, first)`, `MATCH (p:Person) WHERE p.last = 'Ruiz'` did not
  find a Ruiz without a first name. It now serves only conditions on
  every one of its properties, or on a prefix when a key constraint
  requires them all. Hyperedge and edge indexes the same.

## 0.5.3 (2026-11-24)

Less disk and less CPU for catalogue workloads: vector indexes on the
node embeddings, cheaper full-text search, a short queue before 503, and
`grafeno vacuum`. Nothing changes in the file layout or the HTTP API
(still 1). In a cluster, upgrade every member before creating an index on
`@embedding`: an older member would keep it as an empty index on a
property and find nothing through it.

- **Fixed**: in a cluster, an access token refreshed on one member and
  used at once on another got 401 ("the access token was replaced") until
  the refresh replicated there; the member now waits for it briefly, as
  it already did for a session just signed in.
- **Added**: a vector index on the node embeddings, `CREATE VECTOR INDEX
  docs FOR (d:Doc) ON (d.@embedding) OPTIONS {dimension: 768}`. It
  searches the namespace's embeddings kept to the nodes with its labels,
  so each vector is stored once instead of as a property in the node and
  again in the index's own graph; it has nothing to fill or build and
  takes only `dimension` and `ef_search`. On the ICD-11 catalogue (110,441
  nodes with 384-value vectors, three labels) a fresh import took 1,616 MB
  on disk against 2,273 (the node records 328 MiB against 950: a record
  no longer spills past a page), and imported in 149 s against 170. Recall
  of the 10 nearest held (99.7% against 96.4% for the label with a third
  of the vectors, 95.1% against 96.1% for the one with two thirds); the
  smaller label's searches took 9 ms at the median against 7. Only a
  vector index may be on `@embedding`.
- **Changed**: full-text search costs about half the CPU per query. A fuzzy
  (`word~2`) or prefix (`word*`) term no longer seeks every term of the
  index that starts with the same letter: each index's terms are read
  once per commit and kept in memory, and the edit distance stops as soon
  as it is out of reach. A term's entries are scored without copying them
  or their positions, once per query (a word, its fuzzy variants and a
  phrase share them), and only the best matches are sorted. On the ICD-11
  catalogue (37,000 entities, Spanish, words plus fuzzy variants) a query
  took about 9 ms of CPU against 20; a fuzzy expansion, in a query of the
  same words, half the time. A fuzzy term now expands to its 64 nearest
  terms rather than the first 64 in order.
- **Changed**: past `max_requests` served at once, a request waits for a
  turn instead of getting 503 at once: up to `queue_requests` (1024) wait,
  each for up to `queue_wait_ms` (5000), and only past that comes 503 with
  `Retry-After`. A burst (a client that fans one page out into several
  queries, under a spike of users) is absorbed rather than refused: in an
  outside benchmark with 1,000 users, the 80 503s of the engine became
  none. `grafeno_http_queued_total` counts the requests that waited;
  `queue_requests = 0` restores the old behaviour.
- **Added**: `grafeno vacuum` compacts a database file in place, with the
  server stopped, and gives back the space deletes and rewrites freed
  (`Grafeno::vacuum` in Rust). On a 6.1 GB file of two catalogue loads it
  left 4.2 GB in 81 seconds; on sparse file systems the real disk use
  changes little, the apparent size (what copies see) does.
  `examples/table_sizes.rs` shows what each table takes.
- **Added**: `db.searchIndex(index, query, {labels, where})` keeps only the
  nodes with those labels and property values, before `limit` is counted,
  as a vector search does (`ReadTx::fulltext_search_filtered` in Rust).

## 0.5.2 (2026-11-23)

Faster on Linux under concurrent requests, and a container image. Nothing
changes in the files, the HTTP API (still 1) or the replication formats:
0.5.1 and 0.5.2 run side by side in a cluster.

- **Fixed**: on Linux (the static binaries, the `.deb`, the `.rpm` and the
  container image), each request cost more CPU as concurrent users grew:
  musl's allocator serializes allocations across threads. With 16 users,
  `GET /v1/namespaces` took 2.45 ms of CPU against 0.57 ms with one, and
  the server used 4 to 5.5 cores where 1.2 to 1.9 do now. The Linux builds
  use mimalloc (the `mimalloc` feature of grafeno-server); Windows was not
  affected. tools/bench-http measures it in containers, and the Installers
  workflow fails if the CPU per request doubles from 1 to 16 users.
- **Added**: the container image `ghcr.io/grafenodb/grafeno` (packaging/docker),
  for linux/amd64 and linux/arm64, with provenance and an SBOM, published
  by the release workflow as `<version>`, `<major>.<minor>` and `latest`
  (docs/install.md, "Container image"). It holds the release's static
  binary, runs as an unprivileged user with its data in the volume
  `/data`, and never serves without a token: the first start writes
  `/data/grafeno.toml` with a fresh one, never printed. 0.5.1's image was
  published afterwards with the new Image workflow.

## 0.5.1 (2026-11-23)

A first 0.5.1, tagged on 2026-11-22 from an earlier commit, was withdrawn
the same day before anyone was meant to use it; this one replaces it and
adds the Microsoft Store package. Nothing changes in the files, the HTTP
API (still 1) or the replication formats: 0.5.0 and 0.5.1 run side by
side in a cluster. The Windows setup and `grafeno.exe` on GitHub are not
code-signed: on a computer with Smart App Control, Windows may block a
new version until it knows it.

- **Added**: an MSIX package for the Microsoft Store
  (packaging/windows/msix; docs/install.md, "Microsoft Store"), pending
  Microsoft's certification. From the package Grafeno runs as the user's
  own process, not a service, with no administrator rights: the Start
  menu entry (or `grafeno` alone) serves the user's database on
  127.0.0.1:7810, and the `grafeno` command works in PowerShell and CMD.
  Settings and data are in `%USERPROFILE%\GrafenoDB`, kept through
  updates and when the package is uninstalled. The setup, winget, the zip
  and the Linux packages do not change.
- **Added**: `grafeno migrate` copies the database of the setup's
  installation (its service) into those settings: a plan by default,
  `--apply` to do it, through a consistent backup checked as it is
  restored; the service and its files are left as they were, nothing is
  replaced and no token is printed.
- **Changed**: `grafeno serve` checks its port first and, when it is
  taken, says by what (the setup's service, another Grafeno, another
  program) and that the data is not affected; a database file already
  open in another process is refused in the same terms.

- **Fixed**: upgrading on Windows stopped at "DeleteFile failed; code 5"
  when another program ran `grafeno.exe` (an MCP connection, a shell).
  The setup now moves the running binary aside and installs the new one;
  those programs keep the old version until they restart, which the
  last page says, and the next upgrade or the uninstaller deletes it.
  The Installers workflow upgrades with a `grafeno.exe` running.
- **Fixed**: the shell answered "No changes." after creating, deleting
  or retracting hyperedges; its summary now counts them.
- **Fixed**: the refusal to delete a node that takes part in hyperedges
  named only the Rust call; it now names GQ `DETACH DELETE` and the HTTP
  parameter (`?hyperedges=detach` or `cascade`) too.
- **Added**: the hyperedge recall experiment at scale (many events per
  topic) and with word vectors (docs/benchmarks.md), and a proposed
  design for paths through hyperedges (docs/hyperedge-paths.md), not
  implemented.

## 0.5.0 (2026-11-22)

Hyperedges: facts that relate two or more nodes at once, each in a role,
stored as records of their own with an incidence index
(docs/hyperedges.md). GQ reads and writes them (`MATCH`, `CREATE` and
`MERGE HYPEREDGE`), with property indexes, constraints and property
history; HTTP routes, batches, MCP tools, the change log, event
subscriptions, merges, JSON lines, CSV and GraphML carry them; the
replication log takes them to clusters and replicas, and queries over
them split across members. Recall and context do not return them: an
experiment found event nodes answer as well (docs/benchmarks.md). A
memory another supersedes now reads as replaced wherever it is read.

Compatibility: a file stays layout 18, which 0.4 opens, until it holds
its first hyperedge (or an index or rule on them), and is layout 19
from then on, which 0.4 refuses. The HTTP API version stays 1: answers
gain optional fields, left out when they do not apply. In a cluster,
hyperedge writes wait until every member runs 0.5, and everything else
goes on meanwhile (docs/cluster-runbooks.md). The Rust API adds types,
methods and an `Error` variant, and the `Constraint` variants a
`hyperedges` field.

- **Fixed**: a memory a newer one `supersedes` read as current. A
  context (`context`, `palace_enter`, walks with a budget) now says
  `superseded by …` in its heading and lists `superseded_by` (a new
  field of `ContextItem`, left out of JSON when empty); `palace_enter`
  puts such memories after the current ones; `palace_reflect` lists them
  under `stale` as "replaced by …", with the reason, instead of finding
  only memories overtaken by their words. A `supersedes` fact that no
  longer holds marks nothing. `knowledge::replaced_by` gives what
  replaces a memory at a time.
- **Added**: the cluster runbook's rolling upgrade from 0.4 says what
  waits (hyperedge writes and declarations) and what goes on meanwhile,
  and a test runs it with a member that reads only format 7.
- **Added**: a read query that starts with `MATCH HYPEREDGE` is split
  across cluster members, each part taking its share of the candidate
  hyperedges in id order.
- **Changed**: hyperedge records are binary but for their properties: a
  third of the bytes (131 instead of 409 with three participants), reads
  2 to 3 times faster; records written as JSON by development builds are
  still read. `MATCH HYPEREDGE` applies its `WHERE` as each row is made
  (a label scan 3.9 → 2.0 µs a hyperedge).
- **Changed**: reading hyperedges is faster: a snapshot opens their
  tables once (a read by id 3.3 → 1.7 µs), and matching a pattern reads
  only the participants' nodes it needs (a label scan 9.5 → 3.7 µs a
  hyperedge). With a bound participant, `MATCH HYPEREDGE` reads a property
  index instead of the incidence list when the index finds fewer.
- **Added**: not null, type and functional rules on hyperedges (`CREATE
  CONSTRAINT FOR HYPEREDGE h:label REQUIRE h.key IS NOT NULL | IS :: type
  | IS FUNCTIONAL`, `hyperedges` on `Constraint::Exists`, `Typed` and
  `Functional`), checked like those on nodes (at the end of a GQ
  statement); `hyperedge_property_history`, GQ `history(h, key)` and
  `GET /v1/{ns}/hyperedges/{id}/history/{key}`. `Constraint::kind` gives
  the record kind; a replication entry declaring a rule on hyperedges has
  format 8. Code that builds these variants adds the field.
- **Added**: CSV and GraphML carry hyperedges: a third CSV file
  (`export_hyperedges_csv`, `import_hyperedges_csv`,
  `/v1/{ns}/export/hyperedges.csv` and `/import/hyperedges.csv`,
  `grafeno import --hyperedges`, written by `grafeno export --format csv`
  when there are hyperedges), and GraphML's own `<hyperedge>` elements,
  roles in a `roles` key; `export_graphml_all` counts them, and
  `InterchangeStats.hyperedges` (left out when 0).
- **Added**: `POST /v1/{ns}/batch` takes `create_hyperedge` (with a `ref`
  of its own, and participants that may be `$name`s), `update_hyperedge`
  (properties and participants), `delete_hyperedge`,
  `invalidate_hyperedge` and `retract_hyperedge`, and `delete_node` takes
  `hyperedges` (`restrict`, `cascade` or `detach`). Hyperedge names come
  back in `hyperedge_refs`, left out when there are none; a name stands for
  one record, and a node's name where a hyperedge goes fails.
- **Added**: `HyperEdge`, `Participant`, `NewHyperEdge` and `HyperEdgeId`;
  on `WriteTx`, `create_hyperedge`, `set_hyperedge_props`,
  `remove_hyperedge_props`, `set_hyperedge_participants`,
  `invalidate_hyperedge`, `retract_hyperedge`, `delete_hyperedge` and
  `delete_node_with` (`OnHyperEdges::Restrict`, `Cascade` or `Detach`); on
  `ReadTx`, `hyperedge`, `node_hyperedges`, `hyperedges_with_label` (in
  pages), `hyperedges_by_participants` (`ParticipantMatch::Contains` or
  `Exact`) and `hyperedges_page`, through the snapshot's view;
  `Grafeno::set_max_participants` (256 by default). `check` and
  `rebuild_indexes` cover the hyperedge indexes, and backups copy them.
- **Changed**: the database layout is 19 once a file holds hyperedges
  (three new tables, created empty in every file). Until its first
  hyperedge, or an index or rule on them, a file stays layout 18
  (`BASE_LAYOUT`), which Grafeno 0.4 opens; files of earlier layouts are
  upgraded to 18 when opened, with a copy kept first. Grafeno 0.4 refuses
  a file of layout 19. `delete_node`
  refuses a node that takes part in a hyperedge (`Error::Conflict`), and so
  do the routes and GQ `DELETE`. `Error` has a new
  variant, `HyperEdgeNotFound`; `CheckReport` and `RebuildReport` have
  hyperedge counts.
- **Added**: GQ on hyperedges: `[OPTIONAL] MATCH HYPEREDGE h:label {…}
  [(a) AS role, (b)] [EXACT]` with `VALID AT`, `KNOWN AT` and `WHERE`,
  starting from a bound participant's incidence list when there is one;
  `CREATE HYPEREDGE`; `SET`, `REMOVE`, `DELETE` and `RETRACT` of a
  hyperedge; `participants(h)`; `id`, `type`, `keys`, `properties` and the
  pseudo-properties of a hyperedge. Write statistics count hyperedges.
  The engine also reads hyperedge ids by node, label and page
  (`hyperedge_ids_of`, `hyperedge_ids_with_label`, `hyperedge_ids`).
- **Added**: GQ `MERGE HYPEREDGE h:label {…} [(a) AS role, (b)] [ON CREATE
  SET …] [ON MATCH SET …]`: the hyperedges holding now with that label,
  those properties and exactly those (node, role) pairs in any order, or a
  new one, looked up and written in the statement's write transaction, so
  concurrent merges make one.
- **Added**: property indexes and unique or key constraints on
  hyperedges: `CREATE INDEX FOR HYPEREDGE h:label ON (h.key, …)`, `CREATE
  CONSTRAINT FOR HYPEREDGE h:label REQUIRE h.key IS UNIQUE | IS KEY`,
  `IndexDef::on_hyperedges` (`hyperedges: true`), `IndexDef::kind` and
  `RecordKind`, and `index_seek_hyperedges` on `ReadTx` and `WriteTx`.
  Every hyperedge write keeps them; `check`, `rebuild_indexes`, exports
  and replication cover them; `MATCH HYPEREDGE` starts from one when its
  pattern or `WHERE` fix the first properties. A replication entry that
  declares one has format 8 and an export that holds one version 3.
- **Added**: two reproducible measurements, `hyperedge_index_bench`
  (lookups by property on 100 000 hyperedges, with and without an index)
  and `hyperedge_recall_eval` (recall strategies with and without
  hyperedges, against event nodes, on 92 questions in English and
  Spanish), with their numbers in docs/benchmarks.md and docs/data.
- **Changed**: GQ `DETACH DELETE` takes a node out of its hyperedges
  (deleting those left with one node); `DELETE` of a node in a hyperedge
  fails. Query values have a new variant, `Value::HyperEdge`.
- **Added**: the replication log carries hyperedges (`Op::HyperEdge`):
  members apply them and derive their indexes, and a namespace moving
  between cluster groups takes them along. Log entries that carry one have
  format 8; members of 0.4 refuse them, and a cluster with such a member
  refuses hyperedge writes until every member is upgraded.
- **Added**: HTTP routes `/v1/{ns}/hyperedges` (create, list, find by
  participants, read, patch, invalidate, retract, delete) and
  `/v1/{ns}/nodes/{id}/hyperedges`; the `hyperedges` capability; MCP tools
  `relate_group`, `find_group` and `forget_group`.
- **Changed**: `DELETE /v1/{ns}/nodes/{id}` refuses a node in a hyperedge
  with 409 unless `?hyperedges=cascade` or `detach` says what to do.
- **Added**: the change log records hyperedges (`hyperedge`, its label and
  its `nodes` in each entry), through the reader's view; event
  subscriptions follow them with `ON HYPEREDGES` (`hyperedges`), with
  their properties before and after.
- **Added**: JSON lines exports carry hyperedges (`"type":"hyperedge"`,
  after each namespace's edges) and imports restore them
  (`WriteTx::restore_hyperedge`); `DumpStats` counts them. An export with
  a hyperedge has version 3; one without keeps version 2, which 0.4
  reads.
- **Added**: merging nodes moves the merged node's hyperedges to the kept
  one (deleting one only the two were in), and `undo_merge` restores them;
  `MergeReport` counts `hyperedges_moved` and `hyperedges_dropped`, and the
  merge record keeps the hyperedges as they were.

## 0.4.0 (2026-11-20)

Memory that holds up over time and across languages, and an
administrator's token that changes itself. A namespace can say its
language (Spanish or English) so recall finds other forms of the words;
replaced memories rank below what replaced them; hybrid search, graph
expansion and recall by label no longer lose the answer they found; and
the context a model reads cannot be forged by what a memory says. Each
was found by new measurements on agent questions and thousands of
conversations, kept as tests. The database layout (18), the HTTP API
version (1) and the log entry format are those of 0.3: files open as
they are and clients of 0.3 keep working. In a cluster, set a
namespace's `language` once every member runs 0.4: a member of 0.3
copies the setting without indexing its texts again.

- **Added**: a namespace's `language` (`en` or `es`, on POST and PATCH
  `/v1/namespaces`): node texts and questions are reduced to their stem
  in it, verbs too, so "decidimos" finds "decidir"; setting it indexes
  the namespace's texts again, and replicas do the same.
- **Fixed**: graph expansion in recall took the first place from the
  best match (61 % to 36 % on the new agent questions): a node the graph
  reaches now rises up to just below the memory that led to it.
- **Fixed**: recall with `labels` filtered the best 50 of everything, so
  a decision a crowd of conversations outscored was not found; it now
  searches within the labels too (an old decision in the context 95 % of
  the time among 3 000 or 15 000 conversations, against 72 % and 55 %).
- **Fixed**: a stored memory written to look like the context's own
  structure (an item, a section, a fact) could forge it in what a model
  reads; such lines are now escaped and control characters dropped. The
  shell shows control characters in cells instead of letting them drive
  the terminal.
- **Added**: retrieval fixtures (agent questions in Spanish and English,
  thousands of conversations) with their embeddings, measurements of
  retrieval quality, long-term memory and many writers, recovery drills
  on real processes, and a check of every namespace route against
  another namespace's key; see [benchmarks](docs/benchmarks.md).
- **Added**: the static token changes itself. `POST /v1/auth/token`,
  called with the token and given the current one again, replaces it at
  once and writes the new one to the settings file it was read from;
  `grafeno config token --rotate` asks the running server. The token
  stays the administrator's credential, with no account; a token given by
  `--token` or `GRAFENO_TOKEN` is changed there.
- **Changed**: `recall` and `context` rank a memory that a `supersedes`
  fact true now replaced below what replaced it: its score is multiplied
  by `superseded_weight` (0.2 by default, 1 to leave it as it was),
  whoever recorded either, and a `superseded` signal says so.
- **Fixed**: hybrid search lost strong matches only one list found (a
  memory in another language than the question, say), which fell below
  every weak match of the text list. A node one list lacks now counts
  there as if it ranked four times lower (rank fusion), or with half its
  scaled score (weighted).
- **Fixed**: `maintain` did not find two memories with the same text when
  there were no embeddings; the same text (case, accents and punctuation
  aside, three words at least) is now a duplicate.
- **Changed**: compacting a namespace's vector graph
  (`POST /v1/{ns}/compact`) needs `update` on the namespace instead of
  the schema right, so whoever writes the namespace keeps it in shape.

## 0.3.1 (2026-11-20)

Security fixes from a review of 0.3.0, on access, the network and
packaging; see [docs/security.md](docs/security.md#review-of-version-030).
The database layout (18), the HTTP API version (1) and the log entry
format are those of 0.3.0. A compose cluster now needs
`GRAFENO_CLUSTER_SECRET`, and a member refuses the example settings'
secret.

- **Fixed**: on a cluster member with several groups and no static token,
  a request to a group whose file had no account made the server open
  again, and every caller its owner. Each group keeps its own keys;
  whether the server is open is decided by the first group.
- **Fixed**: a group import by an account with the `cluster` privilege
  could write accounts, keys, sessions and roles; only a superuser's
  carries them now.
- **Fixed**: `POST /v1/{ns}/batch` retracted and invalidated facts without
  the `retract` right, and recorded no author; it needs the right and
  writes as its caller.
- **Fixed**: a GQ idempotency key returned the result of another caller's
  statement; a key now stands for its caller and statement.
- **Fixed**: a webhook subscription delivered events its creator could not
  read; it needs read access to the whole namespace.
- **Fixed**: GraphML and CSV imports ignored the caller's write
  restrictions and wrote as nobody; they write as their caller.
- **Fixed**: a refresh with a wrong secret ended the session it named;
  only a reused refresh token ends it now.
- **Fixed**: `recall` and `context` with `touch` recorded accesses for a
  caller that may only read; `touch` needs the `update` right.
- **Fixed**: an account named `owner` could use the static token's
  explicit transactions.
- **Fixed**: a failed request task sent its message to the client; it
  gets a reference, and the message goes to the log.
- **Fixed**: secrets are compared in a time that tells nothing of their
  length.
- **Fixed**: a webhook delivery checked that its name had only public
  addresses, then let the HTTP client, or a proxy of the environment, look
  it up again, and could reach an address nobody checked. It connects to
  the addresses checked, through no proxy; with `[background]
  webhooks_to_private = true` deliveries go as before.
- **Fixed**: IPv6 addresses that carry an IPv4 one (NAT64, 6to4, the
  compatible and translated forms) passed the webhook check whatever that
  address was; they are as public as it is. Teredo and local-use NAT64
  are refused.
- **Fixed**: with the cluster secret, `POST /raft` read a body of any size
  and kept each snapshot Raft refused until the process ended. A message
  is refused past 1 GiB before it is read, only a snapshot carries data
  after its message, and a snapshot Raft does not install is dropped.
- **Changed**: a cluster member refuses to start with the members' secret
  of the example settings (`change-this-shared-secret`), which it only
  warned about. `GRAFENO_CLUSTER_SECRET` gives `[cluster] secret` from the
  environment; the compose cluster requires it, beside `GRAFENO_TOKEN`.
- **Fixed**: `install.sh --service` without root wrote a user unit with no
  confinement; it now writes only its data folder, with the system and
  the home read-only.
- **Changed**: releases are built with pinned actions (by commit), Rust
  1.99.1, images by digest, packaging tools by version and the zig wheel
  by hash; only the jobs that publish can write to the repository, and
  the Windows signing certificate reaches a tag's build only.
- **Fixed**: while an explicit write transaction was open, a refused
  request (a wrong credential, a missing right, a failed sign-in) was not
  answered until the transaction ended, since its audit event waited for
  the writer. The answer waits for the event 200 ms at most; the event is
  written once the writer is free, with 64 waiting at most and the rest
  counted as left out.

## 0.3.0 (2026-11-13)

Agent memory as a place, and knowledge that says how it is known: mental
palaces, provenance and kinds of knowledge, explainable retrieval,
knowledge over time and a reflection on what is and is not known, all
reachable from MCP and, through the new `tools` capability, over HTTP.
The database layout (18), the HTTP API version (1) and the log entry
format are those of 0.2: files open as they are, clients of 0.2 keep
working, and 0.2 and 0.3 members can share a cluster while it is upgraded.
Security fixes from two outside reviews are included.

- **Added**: the `tools` capability in `GET /v1/about`, so clients know
  the memory tools run over HTTP (`GET /v1/{ns}/tools`,
  `POST /v1/{ns}/tools/{name}`); they did since the cognitive memory's
  phase 5, unannounced.
- **Checked**: the graph engine on its own (phase 13). `grafeno-core`,
  `grafeno` and `grafeno-query` depend on nothing of the cognitive layer,
  and their tests pass alone: 290 passed, none failed.
- **Added**: the quality of knowledge (phase 12). `palace_reflect` names
  the sources behind each item it lists, counts records by the evidence
  behind them (conflicting, obsolete, verified, supported, and with no
  source by origin: counts, never probabilities), lists what was stated
  with no source apart from what is uncertain, and finds what a kind's
  expected shape asks for and a memory lacks: shapes declared once as a
  memory labeled `Shape`, or given in the call (`expected`).
- **Added**: the palace as a view (phase 11). `palace_route` follows given
  relations in order from a node (forwards or backwards, once or repeated,
  towards a goal, at a past time): a decision's versions, a chain of
  dependencies, who maintains what an incident hit. `get_node` with
  `reconstruct` rebuilds a node's context in one call: its places in every
  palace, current facts, timeline, versions, justification and
  reflection. `palace_review` also proposes retracting facts recorded
  twice, and points at memories related to nothing else of their room and
  rooms whose memories are not related at all; nothing is applied.
- **Added**: knowledge over time (phase 10). `timeline` answers the
  `history` of a memory replaced through `supersedes` (a decision changed
  several times): every version, the current one last, with the reason
  (`relate`'s new `reason`) and evidence of each change. With `compare`,
  it lists the facts that ended, began or changed between two times.
  `palace_reflect` tells a change of state (a newer fact took an older
  one's place under a constraint) from a contradiction (both stand,
  flagged or recorded with `contradicts`, which it now lists too).
- **Fixed**: `palace_reflect` looked for overtaken memories over the
  whole namespace; it looks among the scope's own.
- **Added**: explainable retrieval (phase 9). `palace_walk` follows only
  some relations (`relations`) or the facts true at a time (`valid_at`),
  and each memory says how it was found (`found_by`) and, apart, what
  supports it or puts it in doubt (`justification`: sources, how it is
  known, supported by, contradicted by, superseded by); `recall` answers
  the justification too. `recall`, `context` and `palace_walk` take `skip`
  for the next part; contexts pack related memories together and say their
  token count is an estimate (`tokens_estimated`). A measure of questions
  that join four memories is in `docs/benchmarks.md`.
- **Changed**: the MCP tools `recall` and `context` scale each search's
  scores to 0..1 before fusing them (`fusion: "rank"` keeps the old way):
  under rank fusion what the best match is related to never outranked
  weak matches. A walk by relevance gives what relations reach half its
  origin's relevance per hop.
- **Added**: a model of knowledge (phase 8). Kinds of memory with a
  meaning: Episode, Concept, Hypothesis, Evidence, Constraint and Goal
  beside Fact, Decision, Experience, Task and Question. Relations with a
  meaning: related_to, depends_on, part_of, derived_from, supported_by,
  contradicts, supersedes and caused_by, which `relate` refuses without
  `sources`. `remember` and `relate` take `method`; `get_node` answers a
  provenance block. `relate` and an agent's reading record the same
  current fact once; `maintain` lists facts stored twice. A merge keeps
  what the merged node was and how it was known in `merged_from`.
- **Added**: metacognition (phase 6 of the Mental Palace plan).
  `palace_reflect` says what is known about a topic, a room or a node and
  what is not, each item with its record: what is known (by kind and by
  origin, the verified named), what is uncertain (inferred with no source,
  low certainty), conflicts recorded under constraints, what may be out of
  date, gaps (open questions, things mentioned and never described, empty
  places, steps left in a checkpoint), what to check next, and the limits
  of the look. A topic with nothing stored says so. It writes nothing.
  `Question` is a kind of memory, open until a memory `answers` it. In
  `grafeno-memory`: `reflect`, `QUESTION`, `ANSWERS`.
- **Added**: several agents share one memory (phase 5 of the Mental
  Palace plan). `grafeno mcp --url URL --token KEY` runs the agent's
  tools on a Grafeno server instead of opening a file: the server owns the
  file, checks each agent's rights by its key and records its writes, so
  any number of agents work on it at once. `GET /v1/{ns}/tools` and
  `POST /v1/{ns}/tools/{name}` run the memory tools over HTTP as the
  caller: reading tools need the right to read the namespace, writing
  ones a right to write. Rights by namespace only; not on a cluster yet.
  The message of a file held by another process names `--url`.
- **Added**: phase 4 of the Mental Palace plan. `palace_review` proposes
  how to arrange a palace (split a crowded room, merge rooms that hold the
  same, move a memory to the room its community lives in, remove empty
  places, a room for a community with none) and applies nothing.
  `maintain` lists older memories a newer one about the same entity may
  overtake. `consolidate` with `undo` deletes a summary and brings back
  the memories it archived. In `grafeno-memory`: `review`, `remove`,
  `superseded`, `undo_summary`.
- **Changed**: `forget` on a palace, a room or a locus deletes it with
  what is under it (rooms, loci, anchors), never a memory; before, it left
  the loci of a room behind. `forget` takes `dry_run`.
- **Added**: retrieval over palaces (phase 3 of the Mental Palace plan).
  `palace_walk` takes `order` (`distance`, the default, or `relevance`:
  the full-text match of the topic, then distance) and `budget` (the
  memories reached and the facts joining them as text, for a prompt). A
  `leads_to` fact from a room to another is a door: `palace_map` lists a
  room's doors, and walks go through them. `context`, `palace_enter` and
  a walk's context leave out a memory nearly the same as one already
  packed, and say how many. In `grafeno-memory`:
  `ContextOptions::redundancy`, `WalkOrder`, `WalkQuery::budget`, `DOOR`.
  Measured in `examples/palace_bench.rs` (docs/benchmarks.md).
- **Added**: `grafeno mcp --listen ADDR` also serves the HTTP API on the
  agent's database, with `--token` and `--cors-origins`: Grafeno Studio and
  `grafeno shell --url` connect to it and see what the agent writes as it
  writes it, though only one process can open the file. A second process
  on a file that is open is refused with a message that says how.
- **Security**: fixes from two outside reviews, each with a test; see
  [docs/security.md](docs/security.md). A key made with a scoped key
  takes its scope. On Windows, settings and data are no longer readable
  by every user (`config init`, the instance commands, the installer;
  `doctor` reports it). Cluster members prove themselves with the secret
  on every hop, an empty secret is refused, `/status` on the members' port
  needs it, and a malformed `Append` no longer stops a member's Raft
  thread. Sign-in attempts are counted when they begin, with bounded
  memory and a few password checks at a time. A writing transaction needs
  a right to write; exporting everything needs the export right.
  Webhooks reach only public addresses (`[background] webhooks_to_private`).
  Refusals are sampled in the audit log
  (`grafeno_audit_refusals_left_out_total`). A panic answers with a
  reference. Limits: an ingested line (4 MiB), an MCP message (16 MiB),
  edit distances, dates up to year 200 000. `COUNT { … }` and other
  patterns in expressions follow their MATCH's `VALID AT`.
  `docker compose` needs `GRAFENO_TOKEN`.
- **Added**: how a memory or a fact is known. `remember` and `relate`
  take `origin` (`stated`, `observed`, `inferred`, `verified`) and
  `certainty` (0 to 1), stored as properties; `get_node`, `recall` and
  `context` show them, and a record with neither reads as not stated.
  `add_mentions` takes `relations` between the entities it mentions,
  stored as facts with the memory as source and `inferred` by default, and
  answers with the entity each mention became. `feedback` takes the
  verdict `verified`, with the `source` that supports it, keeping what the
  record was before. `Fact`, `Decision`, `Experience` and `Task` are the
  kinds of memory with a meaning. In `grafeno-memory`: the `knowledge`
  module, `ingest_reading` and `verify`. No layout change. See
  [docs/mental-palace/cognitive-memory.md](docs/mental-palace/cognitive-memory.md).
- **Added**: mental palaces. Memories that already exist are arranged
  into places and found again by where they are: a palace has rooms, a
  room has loci, and a memory is anchored at any number of loci without
  being copied or changed. Six MCP tools: `palace_create`,
  `palace_create_room`, `palace_anchor`, `palace_map`, `palace_walk` (from
  a topic or a node to the memories around it, over the graph's
  relations) and `palace_enter` (a room's memories and facts within a
  token budget, and the latest checkpoint about the room). In
  `grafeno-memory`: the `palace` module, and `context_of`, which packs any
  list of nodes as `context_for` packs a recall's. A palace is ordinary
  nodes (`Palace`, `Room`, `Locus`) and edges (`has_room`, `has_locus`,
  `anchored_at`): the file layout stays 18 and the HTTP API is unchanged.
  See [docs/mental-palace.md](docs/mental-palace.md).
- **Changed**: recall, context, community summaries, duplicates, weak
  memories, consolidation and extraction leave out the nodes a palace is
  made of, and MCP's `remember` does not reuse one for a memory of the
  same name. A recall that asks for `Palace`, `Room` or `Locus` by label
  returns them. Databases without those labels behave as before.
- **Changed**: recall's graph expansion damps well-connected nodes. The
  share a seed's score passes along an edge is divided by
  `sqrt((1 + ln d₁)(1 + ln d₂))`, d₁ and d₂ being the edges of its ends,
  so a node linked to everything (the user, the current project, a common
  tag) no longer collects score from every match and ranks as relevant to
  everything. Each node passes to 100 neighbors at most, those the search
  found first. `expand` takes `hubs` (1; 0 for the earlier behavior) and
  `fanout` (100; 0 for all); capability `recall.hubs`. Results with a
  graph signal score lower than before, and hubs and their neighbors rank
  lower (#11).
- **Added**: an example and a test of an answer only the graph finds
  (`cargo run -p grafeno-memory --example multi_hop`), in the README (#14).
- **Changed**: without a tokenizer, `context_for` (and `/context`, MCP's
  `context`) counts tokens by kind of character instead of four
  characters a token, which ran short on code, structured data and text
  outside English; contexts hold a little less and stay within budgets
  (#16).

- **Added**: vector graph health. Each vector graph (a namespace's own,
  and each vector index) counts the vectors removed or replaced since it
  was built and the link lists those removals repaired:
  `GET /v1/{ns}/vectors/health`, `ReadTx::vector_health`, and in
  `grafeno check`; capability `vectors.health`. The counts live in the graph's metadata, so the file
  layout stays 18 (graphs start counting at 0 after the upgrade) (#12).
- **Added**: the server compacts a vector graph on its own once its
  removals reach half its vectors (`compact_vectors_at` in
  `[background]`, 0 to turn it off), for graphs of 1 000 to 50 000
  vectors (`compact_vectors_min`, `compact_vectors_max`), and optionally
  when the sampled recall@10 falls below `compact_vectors_below_recall`.
  A compaction holds the writer about as long as inserting every vector
  (6 s for 20 000 of 128 dimensions); searches use the old graph until it
  commits. On a cluster the leader compacts and members replay it (#12).
- **Added**: `POST /v1/{ns}/compact?index=` and
  `WriteTx::compact_vector_index` compact a vector index;
  `grafeno compact` compacts a namespace's indexes too. Compacting keeps
  the index's similarity and `m`. In a cluster, upgrade every member
  before vector indexes are compacted: older members rebuild them with
  the default similarity when they replay it.

- **Changed**: new vectors join their graph when the transaction
  commits. When a commit brings several to a space (a group commit, a
  batch, a background index build), their neighbors are searched on a
  read snapshot on several threads, and the writer only writes the link
  lists, working out again those that changed meanwhile. With 100 000
  vectors of 128 dimensions the writer's ceiling for node + text + vector
  writes went from about 210 to 375 a second and the median latency at
  100 a second from 189 to 44 ms; recall is unchanged. Members of a
  cluster that apply the same entry build the same graph. A write alone
  in its transaction costs what it did (#18).

- **Added**: six MCP tools. `checkpoint` and `resume` save where a task
  stands and take it up again in a later session (with what was written
  since). `ingest` stores a document, a conversation or code as a whole
  and its chunks, cut at headings, turns or definitions, and extracts what
  they mention; the same source again replaces it. `contradictions` lists
  facts that contradicted earlier ones; `timeline` tells how a node
  changed; `feedback` marks a memory or fact useful, obsolete or wrong.
  `maintain` also reports the namespace's size, its vector graphs' wear
  and contradictions, and an integrity check with `check: true`. In the
  library: `grafeno_memory::{save_checkpoint, resume, ingest_document,
  cut, timeline}`.

## 0.2.1 (2026-11-11)

The same database layout (18), HTTP API (version 1) and log entry format
as 0.2.0, so 0.2.0 and 0.2.1 members can share a cluster.

- **Fixed**: in a cluster, a follower that fell behind while clients wrote
  a lot could stay seconds behind, and further behind the more it lagged:
  every message of the leader to it waited in one queue, each repeating
  the entries it lacked. Of the messages waiting for a member, only the
  newest append is now sent (it holds the leader's whole view of that
  member), so a follower catches up at once. Seen as a namespace moved
  under load whose last writes were missing on one member.
- **Fixed**: in the library, a caller whose view reads nothing of a
  namespace (rights to write there, none to read) got the stored counts
  from `db.labels()`, `db.edgeLabels()`, `db.propertyKeys()` and
  `db.stats()`; they now count what it sees: nothing. The server refused
  such a caller's queries already.
- **Changed**: the TypeScript client left this repository. It is now the
  TypeScript SDK in [grafenodb/grafeno-sdk](https://github.com/grafenodb/grafeno-sdk),
  published to npm as `@grafenodb/client`, with its own versions; the
  engine's CI still runs its tests against every engine change.

## 0.2.0 (2026-11-11)

Phase 16: the data model, search, analysis and events (the story, step
by step, is in [docs/development-history.md](https://github.com/grafenodb/grafeno/blob/main/docs/development-history.md)).

**Upgrading.** The database files move to layout 18, upgraded in place
when 0.2.0 first opens them, with a copy of the old file kept first. In a
cluster, upgrade every member before writing with the new features: their
log entries (format 7) are refused by members still on 0.1.0. Behavior
that changes for existing data: `SET n.key = null` now keeps the key with
a `null` value (`REMOVE` deletes it), and the text-similarity functions
answer only to their `text.*` names (see below).

- **Fixed**: an algorithm's `write: '@embedding'` in GQ stored a property
  named `@embedding` instead of each node's vector; it now sets the vector,
  as `SET node.@embedding` does (another `@` name is refused). HITS gave
  `-0.0` for a node no hub reaches. The shell's `TRACE` table cut the
  index an anchor came from and the condition that dropped a row to their
  last eight characters, as it does ids. A type constraint's error says
  "not of type INTEGER" (it said "not a INTEGER").
- **Added**: change events with values, off by default. With
  `[events] enabled = true` in `grafeno.toml`, `CREATE EVENT SUBSCRIPTION
  name ON NODES | EDGES | PROPERTIES | TEXT | VECTORS [FOR :Label] [KEYS
  …] [WHERE key = value …] [WITH VECTORS] [DELIVER TO STREAM | WEBHOOK
  'url' [SECRET 's']]` (with `DROP EVENT SUBSCRIPTION` and `SHOW EVENT
  SUBSCRIPTIONS`) records, on the change log's entries, the values before
  and after, the keys that changed, texts and vectors; read at
  `GET /v1/{ns}/events/{name}` (a page or server-sent events) or posted to
  a signed webhook in order (capability `events.values`). A new namespace
  privilege, `events`, which administrators have. `GET /v1/{ns}/changes`
  is unchanged. The TypeScript client's `events()`.

- **License**: Grafeno is free software under the MIT license or the
  Apache License 2.0, at the user's choice (`LICENSE-MIT`,
  `LICENSE-APACHE`). The packages, the Windows setup (a license page),
  the archives and the winget manifest carry it.
- **Added**: `TRACE <statement>` (and `trace: true` on
  `POST /v1/{ns}/query`, `\trace` in the shell, `trace` in the
  TypeScript client's `query()`): the walk of a statement as events
  (anchors, edges followed, what patterns and conditions kept and
  dropped, rows), bounded to 10 000 events and 4 MiB (capability
  `query.trace`).
- **Added**: graph algorithms for analysis (`algo.kCore`, `leiden`,
  `hits`, `eigenvector`, `harmonic`, `articulationPoints`, `bridges`,
  `spanningTree`, `maxFlow`, `bipartiteMatching`, `topologicalOrder`,
  `cycle`, `randomWalks`, `clustering`, `conductance`) and for simulation
  (`algo.distanceField`, `influence`, `floodFill`, `diffusion`,
  `automaton`, `assignment`, `minCostFlow`); every algorithm takes
  `mode: 'stats'` and `write: 'property'` in its settings map, and over
  HTTP `stats: true` beside the settings; a mode passed in a parameter is
  refused, not ignored (capabilities `algorithms.analysis`,
  `algorithms.simulation`). The TypeScript client's `algorithm()` takes
  `stats`.
- **Added**: named vector indexes, several per namespace, on a property
  of one or more labels: `CREATE VECTOR INDEX … ON (d.embedding) OPTIONS
  {dimension, similarity: 'cosine' | 'dot' | 'euclidean', m,
  ef_construction, ef_search, background}`; searches filtered by labels
  and properties during the walk; several vectors at once; a node's own
  vector (`db.similar`, `POST /v1/{ns}/similar`); background builds with
  their state in `SHOW INDEXES` (capability `search.vector.indexes`). The
  TypeScript client has `searchVector(embedding, {index, filter})`,
  `searchVectors` and `similar`.
- **Changed**: replication entries move to format 7 when they hold an
  index or constraint of 16.5 to 16.7 or a background build, so a member
  of the version before refuses them instead of misreading them.
- **Added**: full-text indexes over chosen properties of one or more
  labels, with a weight per property and an analyzer (`simple`,
  `standard`, `english`, `spanish`: accents, stop words, stemming):
  `CREATE FULLTEXT INDEX … ON EACH [n.title, n.body] OPTIONS {…}`, and
  `db.searchIndex(index, query)` with phrases, `+required`, `-excluded`,
  `AND`, `OR`, `prefix*`, `fuzzy~1`, `"near words"~3`, `field:word`,
  scores and fragments.
- **Added**: search by text, vector or both as the caller says:
  `db.search(text, {mode, embedding, index, fusion, k, text_weight})`,
  `POST /v1/{ns}/search`, `index` and `fragments` on
  `POST /v1/{ns}/search/text`, and `index`, `mode` and `fusion` on recall
  and MCP `recall` (capabilities `search.fulltext`, `search.hybrid`). The
  TypeScript client has `search()` and `searchText(query, {index,
  fragments})`.
- **Changed**: database files move to layout 18 (indexes of 16.5 and
  full-text indexes, which an older Grafeno would misread, and
  `fulltext_stats`); `SHOW INDEXES` has a `kind` column.
- **Added**: indexes on several properties (`ON (p.last, p.first)`,
  used by a prefix of them), on edge properties (`FOR ()-[r:rated]-()`)
  and over several labels (`(n:A|B)`); constraints `IS NOT NULL`,
  `IS :: TYPE`, `IS UNIQUE` on several properties and `IS KEY`, on nodes
  and edges, checked against the data when declared and at the end of
  each query statement (capability `indexes.advanced`).
- **Changed**: `SHOW INDEXES` has two more columns (`on`, `key`) and
  `SHOW CONSTRAINTS` one (`on`).
- **Added**: explicit transactions. `BEGIN [READ ONLY]`, `COMMIT` and
  `ROLLBACK` in the shell and scripts (on a file or a server), and
  `POST /v1/{ns}/transactions` with `…/{id}/query`, `…/commit` and
  `…/rollback` over HTTP (capability `transactions`), with idle and
  lifetime limits (`[transactions]`); on a cluster a transaction commits
  as one replicated entry. The TypeScript client has `begin()` and
  `transaction(work)`.
- **Added**: `CREATE NAMESPACE name [IF NOT EXISTS] [COMMENT '…']`,
  `ALTER NAMESPACE name SET COMMENT '…' | REMOVE COMMENT` and `DROP
  NAMESPACE name [IF EXISTS]` in GQ, checked on the namespace they name;
  `grafeno namespaces create | describe | drop` on a database file; and
  `grafeno shell --stop-on-error` for scripts that must stop at the first
  failure.
- **Changed**: a `null` property is a value. `SET n.x = null`, a `null` in
  `SET n += {…}`, in a new node's properties (GQ `CREATE`, HTTP, MCP) and
  in an HTTP `PATCH` or the MCP `update` tool store `null` and keep the
  key, where before they removed it. To remove a property: `REMOVE n.x`
  in GQ, `remove_props: ["x"]` in a `PATCH` or in `update`, or
  `remove_node_props` / `remove_edge_props` in the library. `SET n = {…}`
  still removes the keys the map lacks. New: `hasKey(x, 'key')`; the
  capability `null_values` says an engine works this way. Indexes hold no
  nulls, and nulls never clash under a unique index.
- **Changed**: the text-similarity functions answer only to their `text.*`
  names; the five compatibility aliases outside that prefix are gone, and a
  query that uses one fails with "unknown function". Their replacements:
  the Levenshtein distance is `text.levenshtein`, the Jaro-Winkler
  similarity `text.jaroWinkler`, the Sørensen-Dice similarity
  `text.dice(a, b, 2)`, the phonetic key `text.soundex`, and the
  normalized Levenshtein similarity is closest to
  `text.similarity(a, b, 'levenshtein')`.

## 0.1.0 (2026-11-07)

The first release: everything built in phases 1 to 15 (the story, step by
step, is in [docs/development-history.md](https://github.com/grafenodb/grafeno/blob/main/docs/development-history.md)).

- **The graph**: namespaces of nodes and edges with properties, facts with
  valid and record time, full-text (BM25) and vector (HNSW, int8 copies)
  search, hybrid recall and context for prompts, memory upkeep (importance,
  decay, consolidation, summaries).
- **Queries**: GQ, a declarative graph query language with `EXPLAIN`, batches,
  traversals, graph algorithms, a cost-based planner, batched and parallel
  execution.
- **Knowledge upkeep**: entity resolution and record linkage, extraction of
  mentions, cardinality constraints, community summaries, a change log with
  streams, webhooks and NDJSON ingestion.
- **Access**: accounts with passwords and sessions, API keys, roles with
  grants and denials down to labels, properties and records, an audit log.
- **Clusters**: Raft replication, failover, linearizable reads, queries
  split across members, namespaces on several Raft groups.
- **Interfaces**: an HTTP API (version 1, `GET /v1/about` with 42
  capabilities), an MCP server, an interactive shell, a TypeScript client.
- **Installation**: a guided Windows setup (a virtual service account, the
  first administrator, the Event Log, winget manifests), `.deb` and `.rpm`
  packages for x86_64 and aarch64 with AppArmor and SELinux policies,
  signed APT and DNF repositories, a `curl` one-liner, `grafeno setup` for
  instances, `grafeno doctor`, a copy of the database before a layout
  upgrade and `grafeno instances rollback`.
- **For Grafeno Desktop**: `grafeno serve --stop-with-stdin` and `grafeno
  restore`, so the desktop app opens local files with the installed engine.

Database files: layout 17 (files of every earlier layout open and are
upgraded). HTTP API: version 1.
