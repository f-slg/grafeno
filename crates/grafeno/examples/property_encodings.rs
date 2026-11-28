//! Specialized property encodings (docs/roadmap/
//! STORAGE_AND_INDEXING_OPTIMIZATION.md, phase 8), measured before they are
//! built: node and edge records as stored today (JSON, compressed with a
//! dictionary per namespace, phase 5) against a binary record of the same
//! data (fixed fields as bytes and varints, property names as numbers of a
//! dictionary per namespace, values typed: integers as varints, floats as
//! eight bytes, strings with their length), compressed the same way. Both
//! read back to the same record; the time is a decompression and a decode
//! into the engine's types.
//!
//! `cargo run --release -p grafeno --example property_encodings` (`CSV=path`)

use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use grafeno::{Compression, Grafeno, NewEdge, NewNode, NodeId, OpenOptions, Props};
use grafeno_core::{Edge, EdgeId, Node, Timestamp};
use serde_json::{Map, Number, Value, json};

const WORDS: [&str; 24] = [
    "memoria",
    "grafo",
    "índice",
    "consulta",
    "agente",
    "registro",
    "texto",
    "vector",
    "búsqueda",
    "relación",
    "catálogo",
    "entidad",
    "camino",
    "nodo",
    "arista",
    "valor",
    "propiedad",
    "etiqueta",
    "tiempo",
    "fuente",
    "decisión",
    "proyecto",
    "persona",
    "lugar",
];

fn words(seed: usize, count: usize) -> String {
    (0..count)
        .map(|k| WORDS[(seed * 7 + k * 13 + k * k) % WORDS.len()])
        .collect::<Vec<_>>()
        .join(" ")
}

/// The datasets: catalogue entities, order rows, agent memories, each with
/// edges between them.
fn load(db: &Grafeno) {
    let countries = ["PE", "AR", "CL", "MX", "ES", "US", "BR", "CO"];
    db.write(|tx| {
        let mut previous: Option<NodeId> = None;
        for i in 0..20_000usize {
            let id = tx.create_node(
                "catalog",
                NewNode::new("Entity")
                    .prop(
                        "code",
                        format!(
                            "{}{:02}.{}",
                            (b'A' + (i % 26) as u8) as char,
                            i % 100,
                            i % 10
                        ),
                    )
                    .prop("title", words(i, 4))
                    .prop("definition", words(i * 3, 25))
                    .prop("chapter", (i % 26) as i64)
                    .prop("leaf", i % 3 == 0),
            )?;
            if let Some(parent) = previous.filter(|_| i % 4 != 0) {
                tx.create_edge(
                    "catalog",
                    NewEdge::new(id, "child_of", parent).prop("order", (i % 9) as i64),
                )?;
            }
            previous = Some(id);
        }
        for i in 0..20_000usize {
            tx.create_node(
                "rows",
                NewNode::new("Order")
                    .prop("number", i as i64)
                    .prop("country", countries[i % countries.len()])
                    .prop(
                        "placed",
                        format!(
                            "2026-{:02}-{:02}T{:02}:00:00Z",
                            i % 12 + 1,
                            i % 28 + 1,
                            i % 24
                        ),
                    )
                    .prop("total", ((i * 7919) % 100_000) as f64 / 100.0)
                    .prop("paid", i % 3 != 0)
                    .prop("customer", format!("K{}", i % 2_000)),
            )?;
        }
        let mut last: Option<NodeId> = None;
        for i in 0..10_000usize {
            let id = tx.create_node(
                "memory",
                NewNode::new(if i % 4 == 0 { "Decision" } else { "Memory" })
                    .prop("text", words(i * 5, 18))
                    .prop("importance", (i % 10) as f64 / 10.0)
                    .prop("kind", ["fact", "preference", "event"][i % 3])
                    .prop("tags", json!([WORDS[i % 24], WORDS[(i + 5) % 24]])),
            )?;
            if let Some(before) = last {
                tx.create_edge(
                    "memory",
                    NewEdge::new(before, "related_to", id).prop("weight", ((i % 7) as f64) / 7.0),
                )?;
            }
            last = Some(id);
        }
        Ok(())
    })
    .unwrap();
}

// The binary record.

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn take_varint(bytes: &mut &[u8]) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = bytes[0];
        *bytes = &bytes[1..];
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn take_str(bytes: &mut &[u8]) -> String {
    let len = take_varint(bytes) as usize;
    let s = std::str::from_utf8(&bytes[..len]).unwrap().to_owned();
    *bytes = &bytes[len..];
    s
}

/// Property names (and labels) as numbers, per namespace.
#[derive(Default)]
struct Names {
    ids: HashMap<String, u64>,
    names: Vec<String>,
    /// Write every name as its string instead (no dictionary of names).
    inline: bool,
}

impl Names {
    fn id(&mut self, name: &str) -> u64 {
        if let Some(id) = self.ids.get(name) {
            return *id;
        }
        let id = self.names.len() as u64;
        self.names.push(name.to_owned());
        self.ids.insert(name.to_owned(), id);
        id
    }
}

fn put_value(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0),
        Value::Bool(false) => out.push(1),
        Value::Bool(true) => out.push(2),
        Value::Number(n) if n.is_i64() => {
            out.push(3);
            put_varint(out, zigzag(n.as_i64().unwrap()));
        }
        Value::Number(n) if n.is_u64() => {
            out.push(4);
            put_varint(out, n.as_u64().unwrap());
        }
        Value::Number(n) => {
            out.push(5);
            out.extend_from_slice(&n.as_f64().unwrap().to_le_bytes());
        }
        Value::String(s) => {
            out.push(6);
            put_str(out, s);
        }
        Value::Array(items) => {
            out.push(7);
            put_varint(out, items.len() as u64);
            for item in items {
                put_value(out, item);
            }
        }
        Value::Object(map) => {
            out.push(8);
            put_varint(out, map.len() as u64);
            for (k, v) in map {
                put_str(out, k);
                put_value(out, v);
            }
        }
    }
}

fn take_value(bytes: &mut &[u8]) -> Value {
    let tag = bytes[0];
    *bytes = &bytes[1..];
    match tag {
        0 => Value::Null,
        1 => Value::Bool(false),
        2 => Value::Bool(true),
        3 => Value::Number(unzigzag(take_varint(bytes)).into()),
        4 => Value::Number(take_varint(bytes).into()),
        5 => {
            let f = f64::from_le_bytes(bytes[..8].try_into().unwrap());
            *bytes = &bytes[8..];
            Value::Number(Number::from_f64(f).unwrap())
        }
        6 => Value::String(take_str(bytes)),
        7 => {
            let n = take_varint(bytes) as usize;
            Value::Array((0..n).map(|_| take_value(bytes)).collect())
        }
        _ => {
            let n = take_varint(bytes) as usize;
            let mut map = Map::new();
            for _ in 0..n {
                let k = take_str(bytes);
                map.insert(k, take_value(bytes));
            }
            Value::Object(map)
        }
    }
}

fn put_name(out: &mut Vec<u8>, name: &str, names: &mut Names) {
    if names.inline {
        put_str(out, name);
    } else {
        put_varint(out, names.id(name));
    }
}

fn take_name(bytes: &mut &[u8], names: &Names) -> String {
    if names.inline {
        take_str(bytes)
    } else {
        names.names[take_varint(bytes) as usize].clone()
    }
}

fn put_props(out: &mut Vec<u8>, props: &Props, names: &mut Names) {
    put_varint(out, props.len() as u64);
    for (key, value) in props {
        put_name(out, key, names);
        put_value(out, value);
    }
}

fn take_props(bytes: &mut &[u8], names: &Names) -> Props {
    let n = take_varint(bytes) as usize;
    let mut props = Props::new();
    for _ in 0..n {
        let key = take_name(bytes, names);
        props.insert(key, take_value(bytes));
    }
    props
}

fn put_time(out: &mut Vec<u8>, t: Option<Timestamp>) {
    match t {
        None => out.push(0),
        Some(t) => {
            out.push(1);
            put_varint(out, zigzag(t.as_micros()));
        }
    }
}

fn take_time(bytes: &mut &[u8]) -> Option<Timestamp> {
    let flag = bytes[0];
    *bytes = &bytes[1..];
    (flag == 1).then(|| Timestamp::from_micros(unzigzag(take_varint(bytes))))
}

fn node_bytes(node: &Node, names: &mut Names) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(&node.id.as_u128().to_le_bytes());
    put_varint(&mut out, node.labels.len() as u64);
    for label in &node.labels {
        put_name(&mut out, label, names);
    }
    put_props(&mut out, &node.props, names);
    put_varint(&mut out, node.sources.len() as u64);
    for source in &node.sources {
        out.extend_from_slice(&source.as_u128().to_le_bytes());
    }
    put_varint(&mut out, zigzag(node.created_at.as_micros()));
    put_varint(
        &mut out,
        zigzag(node.updated_at.as_micros() - node.created_at.as_micros()),
    );
    match &node.recorded_by {
        None => out.push(0),
        Some(by) => {
            out.push(1);
            put_str(&mut out, by);
        }
    }
    out
}

fn node_from(mut bytes: &[u8], names: &Names) -> Node {
    let b = &mut bytes;
    let id = NodeId::from_u128(u128::from_le_bytes(b[..16].try_into().unwrap()));
    *b = &b[16..];
    let labels = (0..take_varint(b)).map(|_| take_name(b, names)).collect();
    let props = take_props(b, names);
    let sources = (0..take_varint(b))
        .map(|_| {
            let s = NodeId::from_u128(u128::from_le_bytes(b[..16].try_into().unwrap()));
            *b = &b[16..];
            s
        })
        .collect();
    let created = unzigzag(take_varint(b));
    let updated = created + unzigzag(take_varint(b));
    let flag = b[0];
    *b = &b[1..];
    let recorded_by = (flag == 1).then(|| take_str(b));
    Node {
        id,
        labels,
        props,
        sources,
        created_at: Timestamp::from_micros(created),
        updated_at: Timestamp::from_micros(updated),
        recorded_by,
    }
}

fn edge_bytes(edge: &Edge, names: &mut Names) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    out.extend_from_slice(&edge.id.as_u128().to_le_bytes());
    put_name(&mut out, &edge.label, names);
    out.extend_from_slice(&edge.from.as_u128().to_le_bytes());
    out.extend_from_slice(&edge.to.as_u128().to_le_bytes());
    put_props(&mut out, &edge.props, names);
    put_varint(&mut out, edge.sources.len() as u64);
    for source in &edge.sources {
        out.extend_from_slice(&source.as_u128().to_le_bytes());
    }
    put_time(&mut out, edge.valid_from);
    put_time(&mut out, edge.valid_to);
    put_varint(&mut out, zigzag(edge.recorded_at.as_micros()));
    put_time(&mut out, edge.expired_at);
    match &edge.recorded_by {
        None => out.push(0),
        Some(by) => {
            out.push(1);
            put_str(&mut out, by);
        }
    }
    out
}

fn edge_from(mut bytes: &[u8], names: &Names) -> Edge {
    let b = &mut bytes;
    let mut id128 = || {
        let v = u128::from_le_bytes(b[..16].try_into().unwrap());
        *b = &b[16..];
        v
    };
    let id = EdgeId::from_u128(id128());
    let label = take_name(b, names);
    let from = NodeId::from_u128(u128::from_le_bytes(b[..16].try_into().unwrap()));
    *b = &b[16..];
    let to = NodeId::from_u128(u128::from_le_bytes(b[..16].try_into().unwrap()));
    *b = &b[16..];
    let props = take_props(b, names);
    let sources = (0..take_varint(b))
        .map(|_| {
            let s = NodeId::from_u128(u128::from_le_bytes(b[..16].try_into().unwrap()));
            *b = &b[16..];
            s
        })
        .collect();
    let valid_from = take_time(b);
    let valid_to = take_time(b);
    let recorded_at = Timestamp::from_micros(unzigzag(take_varint(b)));
    let expired_at = take_time(b);
    let flag = b[0];
    *b = &b[1..];
    let recorded_by = (flag == 1).then(|| take_str(b));
    Edge {
        id,
        label,
        from,
        to,
        props,
        sources,
        valid_from,
        valid_to,
        recorded_at,
        expired_at,
        recorded_by,
    }
}

/// Compressed with a dictionary trained on 2% of them (as phase 5 does):
/// average bytes, and the time to decompress and decode each.
fn measure<T: PartialEq + std::fmt::Debug>(
    values: &[Vec<u8>],
    decode: &dyn Fn(&[u8]) -> T,
    originals: &[T],
) -> (f64, f64, f64) {
    let raw = values.iter().map(Vec::len).sum::<usize>() as f64 / values.len() as f64;
    let samples: Vec<&[u8]> = values.iter().step_by(50).map(Vec::as_slice).collect();
    let dictionary = zstd::dict::from_samples(&samples, 64 * 1024).unwrap();
    let mut compressor = zstd::bulk::Compressor::with_dictionary(3, &dictionary).unwrap();
    let frames: Vec<Vec<u8>> = values
        .iter()
        .map(|v| compressor.compress(v).unwrap())
        .collect();
    let packed = frames.iter().map(Vec::len).sum::<usize>() as f64 / frames.len() as f64;
    let mut decompressor = zstd::bulk::Decompressor::with_dictionary(&dictionary).unwrap();
    let started = Instant::now();
    for (frame, value) in frames.iter().zip(values) {
        let bytes = decompressor.decompress(frame, value.len()).unwrap();
        black_box(decode(&bytes));
    }
    let micros = started.elapsed().as_secs_f64() * 1e6 / frames.len() as f64;
    // Lossless.
    for ((frame, value), original) in frames.iter().zip(values).zip(originals).take(500) {
        let bytes = decompressor.decompress(frame, value.len()).unwrap();
        assert_eq!(&decode(&bytes), original);
    }
    (raw, packed, micros)
}

fn main() {
    let db = Grafeno::open_with(
        std::env::temp_dir().join(format!(
            "grafeno-property-encodings-{}.redb",
            std::process::id()
        )),
        &OpenOptions {
            compression: Compression::Off,
            ..OpenOptions::default()
        },
    )
    .unwrap();
    load(&db);
    let read = db.begin_read().unwrap();
    let mut csv = String::from(
        "namespace,records,kind,json_bytes,json_compressed,json_decode_us,binary_bytes,binary_compressed,binary_decode_us,inline_bytes,inline_compressed,inline_decode_us\n",
    );
    println!(
        "{:<8} {:<6} {:>8} {:>10} {:>9} {:>8} {:>10} {:>9} {:>8} {:>10} {:>9}",
        "ns",
        "kind",
        "JSON B",
        "JSON+dict",
        "JSON µs",
        "ids B",
        "ids+dict",
        "ids µs",
        "inl B",
        "inl+dict",
        "inl µs"
    );
    for ns in ["catalog", "rows", "memory"] {
        let nodes: Vec<Node> = read.nodes_page(ns, None, None, usize::MAX).unwrap();
        let mut names = Names::default();
        let json: Vec<Vec<u8>> = nodes
            .iter()
            .map(|n| serde_json::to_vec(n).unwrap())
            .collect();
        let binary: Vec<Vec<u8>> = nodes.iter().map(|n| node_bytes(n, &mut names)).collect();
        let (jb, jc, ju) = measure(
            &json,
            &|b| serde_json::from_slice::<Node>(b).unwrap(),
            &nodes,
        );
        let (bb, bc, bu) = measure(&binary, &|b| node_from(b, &names), &nodes);
        let mut inline = Names {
            inline: true,
            ..Names::default()
        };
        let inl: Vec<Vec<u8>> = nodes.iter().map(|r| node_bytes(r, &mut inline)).collect();
        let (ib, ic, iu) = measure(&inl, &|b| node_from(b, &inline), &nodes);
        println!(
            "{ns:<8} {:<6} {jb:>8.1} {jc:>10.1} {ju:>9.2} {bb:>8.1} {bc:>10.1} {bu:>9.2} {ib:>8.1} {ic:>10.1} {iu:>9.2}",
            "nodes"
        );
        csv.push_str(&format!(
            "{ns},{},nodes,{jb:.1},{jc:.1},{ju:.3},{bb:.1},{bc:.1},{bu:.3},{ib:.1},{ic:.1},{iu:.3}\n",
            nodes.len()
        ));
        let edges: Vec<Edge> = read.edges_page(ns, None, None, usize::MAX).unwrap();
        if edges.is_empty() {
            continue;
        }
        let json: Vec<Vec<u8>> = edges
            .iter()
            .map(|e| serde_json::to_vec(e).unwrap())
            .collect();
        let binary: Vec<Vec<u8>> = edges.iter().map(|e| edge_bytes(e, &mut names)).collect();
        let (jb, jc, ju) = measure(
            &json,
            &|b| serde_json::from_slice::<Edge>(b).unwrap(),
            &edges,
        );
        let (bb, bc, bu) = measure(&binary, &|b| edge_from(b, &names), &edges);
        let mut inline = Names {
            inline: true,
            ..Names::default()
        };
        let inl: Vec<Vec<u8>> = edges.iter().map(|r| edge_bytes(r, &mut inline)).collect();
        let (ib, ic, iu) = measure(&inl, &|b| edge_from(b, &inline), &edges);
        println!(
            "{ns:<8} {:<6} {jb:>8.1} {jc:>10.1} {ju:>9.2} {bb:>8.1} {bc:>10.1} {bu:>9.2} {ib:>8.1} {ic:>10.1} {iu:>9.2}",
            "edges"
        );
        csv.push_str(&format!(
            "{ns},{},edges,{jb:.1},{jc:.1},{ju:.3},{bb:.1},{bc:.1},{bu:.3},{ib:.1},{ic:.1},{iu:.3}\n",
            edges.len()
        ));
    }
    if let Ok(path) = std::env::var("CSV") {
        std::fs::write(path, csv).unwrap();
    }
}
