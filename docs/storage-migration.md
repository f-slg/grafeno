# Bringing a database up to the current storage formats

This release stores data in smaller and faster formats (phases 1–13 of
[the storage roadmap](roadmap/STORAGE_AND_INDEXING_OPTIMIZATION.md)). A
database written by an earlier release opens as it is and keeps working:
nothing is rewritten when it opens, and what it already holds stays in
the format it was written in. New writes and new indexes take the new
formats. This guide is for bringing what is already stored up to date,
with `grafeno storage`, and for going back.

En español: [migracion-almacenamiento.md](migracion-almacenamiento.md).

## What changed

| Format | What it does | Written by default | Layout of a file that holds it |
| --- | --- | --- | --- |
| Compressed binary records | Nodes, edges, texts and logs compressed with a dictionary per namespace; nodes and edges as typed binary records | Yes, once a namespace has 1,000 records (dictionaries are trained then) | 20 |
| Full-text postings | Full-text indexes keep one entry per term and node | Yes, for indexes built or rebuilt | 21 |
| Vector links by number | Vector graphs keep neighbors as small numbers | Yes, for vector spaces made or compacted | 22 |
| Indexing policies | A server's new namespaces index their properties automatically | Yes, for a server's new namespaces | (no layout) |

A release reads every layout up to its own and refuses a newer one. A
file stays at the layout of the oldest release that can read it until it
holds one of these formats; then earlier releases refuse it (they do not
misread it). Every format can be left again (see [Going back](#going-back)).

On the storage suite the four together store 21–47% less, load up to 35%
faster and read many records 10–24% faster, with every result the same
([benchmarks](benchmarks.md#whole-validation-phase-13)).

## Before you start

- **Stop the server** that uses the file: `grafeno storage` opens it
  directly. A running server can also migrate itself
  (`POST /v1/storage/migrations`, see below), between other writes.
- **Disk space**: `apply` copies the file first (`<file>.before-<id>.redb`,
  checked before anything changes), and rewriting needs room for the new
  pages while the old ones are still in use: count on twice the file.
- **Time**: on 100,000 catalogue entities (1 GiB) a full migration with
  compaction took about a minute.
- **Clusters**: every member must run this release before any member
  writes a new format (see [Clusters](#clusters)).

## 1. Look

```bash
grafeno storage status --config /etc/grafeno/grafeno.toml
```

It lists the file, the space a compaction would give back, the namespaces
without dictionaries or without an indexing policy, and the migrations
recorded. `grafeno storage stats` shows each table.

## 2. Plan

```bash
grafeno storage plan --config /etc/grafeno/grafeno.toml \
  --encoding compressed --reindex-existing --fulltext postings \
  --vector-links numbers --indexing automatic --verify
```

`plan` changes nothing: it lists the steps per namespace and estimates the
records each one rewrites. The options:

| Option | What it does |
| --- | --- |
| `--encoding compressed` | Trains dictionaries and rewrites records, texts and logs compressed (`json` goes back; `envelope` writes uncompressed envelopes) |
| `--reindex-existing` | Rebuilds every index, in key order; full-text indexes in the format of `--fulltext` |
| `--fulltext postings\|entries` | The format of full-text indexes built from now on (with `--reindex-existing`, the existing ones too) |
| `--vector-links numbers\|ids` | Compacts every vector space into this format |
| `--indexing automatic\|hybrid\|manual` (or `--indexing-policy <json>`) | Gives the namespaces this policy and builds the indexes it wants for their data |
| `-n <namespace>` | Only these namespaces (all by default) |
| `--verify` | Checks every namespace at the end and compares a digest of its records with the one taken before |
| `--compact` | Packs the file afterwards (`vacuum --maximum`) |
| `--batch-size <n>` | Records per transaction (10,000) |
| `--json` | Reports as JSON |

## 3. Apply

```bash
grafeno storage apply --config /etc/grafeno/grafeno.toml \
  --encoding compressed --reindex-existing --fulltext postings \
  --vector-links numbers --verify --compact
```

It backs the file up, migrates it in batches and reports what each table
takes before and after. Each batch commits with its checkpoint: if the
process stops, the file is valid and partly migrated, and

```bash
grafeno storage resume --config /etc/grafeno/grafeno.toml
```

runs it to its end. Running `apply` again with the same options changes
nothing. `grafeno storage verify` checks the namespaces again at any time.

The scripts in `packaging/scripts` do steps 1–3 for a service, stopping
and starting it around them:

| Where | Script |
| --- | --- |
| Linux (systemd) | `sudo packaging/scripts/storage-upgrade.sh [instance] [options…]` |
| Windows (the `Grafeno` service) | `packaging\scripts\storage-upgrade.ps1 [-Options …]`, as administrator |
| A container or a Compose service | `packaging/scripts/storage-upgrade-container.sh <container> [options…]` or `--compose <service>` |

Without options they run the migration of the example above; with
options, those. They ask before stopping the service (`--yes` or `-Yes`
does not ask).

### On a running server

Owners can do the same through the server, without stopping it: `POST
/v1/storage/migrations` with `{"options": {...}, "dry_run": true}` plans,
without `dry_run` runs it through the writer, batch by batch, between other
writes; `GET /v1/storage/migrations` lists them (refused on a cluster
member, whose file is migrated with its server stopped). `POST
/v1/storage/compact` gives back free space without stopping: requests wait
for each pass, a fraction of a second.

## Going back

| To leave | Run | The file goes back to |
| --- | --- | --- |
| Compressed records | `[storage] compression = "off"`, then `grafeno storage apply --encoding json --verify` | the layout without envelopes |
| Full-text postings | `[storage] fulltext = "entries"`, then `grafeno storage apply --fulltext entries --reindex-existing --verify` | the layout without postings |
| Vector links by number | `[storage] vector_links = "ids"`, then `grafeno storage apply --vector-links ids --verify` | the layout without numbers |
| An automatic namespace | `ALTER NAMESPACE x SET INDEXING {mode: 'manual'}` (its indexes stay; drop those you do not want) | (no layout) |

The setting keeps the server from writing the format again; the migration
rewrites what is there. With all three left over every namespace, the
file is back at layout 18 (19 with hyperedges), which earlier releases
open. Restoring the backup that `apply` made also goes back, losing what
was written after it.

## Containers and Compose

The image runs any `grafeno` command, so a stopped container's volume
migrates with the same image:

```bash
docker stop grafeno
docker run --rm --volumes-from grafeno ghcr.io/grafenodb/grafeno:<version> \
  storage apply --config /data/grafeno.toml --encoding compressed \
  --reindex-existing --fulltext postings --vector-links numbers --verify --compact
docker start grafeno
```

With Compose: `docker compose stop grafeno`, then `docker compose run --rm
grafeno storage apply --config /data/grafeno.toml …`, then `docker compose
start grafeno`.

## Clusters

Members carry records to each other logically, so they may store them
differently, but a member that is behind receives a snapshot of a peer's
file, which an earlier release refuses once it holds a new format. So:

1. Upgrade every member to this release, one at a time, with the new
   formats off in each member's settings:

   ```toml
   [storage]
   compression = "off"
   fulltext = "entries"
   vector_links = "ids"
   ```

2. Once every member runs it, remove those three lines (or set them to
   `auto`, `postings` and `numbers`) and restart members one at a time.
3. Migrate each member's file with its server stopped, one member at a
   time, waiting for it to catch up before the next
   ([cluster runbooks](cluster-runbooks.md#storage-migrations)).

## What is not migrated

Hyperedges keep their own binary record. Edge and hyperedge properties are
never indexed automatically. Exports and the replication log are logical
and the same in every format.
