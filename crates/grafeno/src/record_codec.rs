//! Binary node and edge records (phase 8 of the storage roadmap).
//!
//! In an envelope (layout 20), a node or edge is stored as a typed binary
//! record instead of JSON: the fixed fields as bytes and varints (ids as
//! 16 bytes, times as varints), labels and property names as strings with
//! their length, and every value with a tag: null, false, true, an integer
//! (zigzag varint), an unsigned integer past `i64` (varint), a float (eight
//! bytes), a string, a list, a map. It reads back to exactly the record
//! JSON would (integers stay integers, floats floats), about twice as
//! fast, and takes less space once compressed: names repeat in every
//! record, and the namespace's dictionary carries them.
//!
//! A record starts with its format, a byte JSON (`{`), an envelope
//! (`0x1E`) and a hyperedge record (1) never start with: 2 for a node, 3
//! for an edge.

use grafeno_core::{Edge, EdgeId, Error, Node, NodeId, Props, Result, Timestamp};
use serde_json::{Map, Number, Value};

/// The first byte of a binary node record.
pub(crate) const NODE_FORMAT: u8 = 2;
/// The first byte of a binary edge record.
pub(crate) const EDGE_FORMAT: u8 = 3;

const NULL: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;
const INT: u8 = 3;
const UINT: u8 = 4;
const FLOAT: u8 = 5;
const STRING: u8 = 6;
const LIST: u8 = 7;
const MAP: u8 = 8;

/// Values nest at most this deep (deeper JSON is refused by the engine's
/// parser anyway; this bounds a damaged record).
const MAX_DEPTH: usize = 128;

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    put_varint(out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

fn put_value(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(NULL),
        Value::Bool(false) => out.push(FALSE),
        Value::Bool(true) => out.push(TRUE),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push(INT);
                put_varint(out, zigzag(i));
            } else if let Some(u) = n.as_u64() {
                out.push(UINT);
                put_varint(out, u);
            } else {
                out.push(FLOAT);
                out.extend_from_slice(&n.as_f64().unwrap_or(0.0).to_le_bytes());
            }
        }
        Value::String(text) => {
            out.push(STRING);
            put_str(out, text);
        }
        Value::Array(items) => {
            out.push(LIST);
            put_varint(out, items.len() as u64);
            for item in items {
                put_value(out, item);
            }
        }
        Value::Object(map) => {
            out.push(MAP);
            put_varint(out, map.len() as u64);
            for (key, item) in map {
                put_str(out, key);
                put_value(out, item);
            }
        }
    }
}

fn put_props(out: &mut Vec<u8>, props: &Props) {
    put_varint(out, props.len() as u64);
    for (key, value) in props {
        put_str(out, key);
        put_value(out, value);
    }
}

fn put_id(out: &mut Vec<u8>, id: u128) {
    out.extend_from_slice(&id.to_le_bytes());
}

fn put_time(out: &mut Vec<u8>, time: Timestamp) {
    put_varint(out, zigzag(time.as_micros()));
}

fn put_optional_time(out: &mut Vec<u8>, time: Option<Timestamp>) {
    match time {
        None => out.push(0),
        Some(time) => {
            out.push(1);
            put_time(out, time);
        }
    }
}

fn put_optional_str(out: &mut Vec<u8>, text: Option<&str>) {
    match text {
        None => out.push(0),
        Some(text) => {
            out.push(1);
            put_str(out, text);
        }
    }
}

/// `node` as a binary record.
pub(crate) fn encode_node(node: &Node) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + node.props.len() * 24);
    out.push(NODE_FORMAT);
    put_id(&mut out, node.id.as_u128());
    put_varint(&mut out, node.labels.len() as u64);
    for label in &node.labels {
        put_str(&mut out, label);
    }
    put_props(&mut out, &node.props);
    put_varint(&mut out, node.sources.len() as u64);
    for source in &node.sources {
        put_id(&mut out, source.as_u128());
    }
    put_time(&mut out, node.created_at);
    put_varint(
        &mut out,
        zigzag(
            node.updated_at
                .as_micros()
                .wrapping_sub(node.created_at.as_micros()),
        ),
    );
    put_optional_str(&mut out, node.recorded_by.as_deref());
    out
}

/// `edge` as a binary record.
pub(crate) fn encode_edge(edge: &Edge) -> Vec<u8> {
    let mut out = Vec::with_capacity(80 + edge.props.len() * 24);
    out.push(EDGE_FORMAT);
    put_id(&mut out, edge.id.as_u128());
    put_str(&mut out, &edge.label);
    put_id(&mut out, edge.from.as_u128());
    put_id(&mut out, edge.to.as_u128());
    put_props(&mut out, &edge.props);
    put_varint(&mut out, edge.sources.len() as u64);
    for source in &edge.sources {
        put_id(&mut out, source.as_u128());
    }
    put_optional_time(&mut out, edge.valid_from);
    put_optional_time(&mut out, edge.valid_to);
    put_time(&mut out, edge.recorded_at);
    put_optional_time(&mut out, edge.expired_at);
    put_optional_str(&mut out, edge.recorded_by.as_deref());
    out
}

/// A record being read: every read checks what is left.
struct Reader<'a> {
    rest: &'a [u8],
}

fn broken() -> Error {
    Error::Serialization("a stored binary record is broken".into())
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8> {
        let (&byte, rest) = self.rest.split_first().ok_or_else(broken)?;
        self.rest = rest;
        Ok(byte)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(n).ok_or_else(broken)?;
        self.rest = rest;
        Ok(taken)
    }

    fn varint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7F)
                .checked_shl(shift)
                .ok_or_else(broken)?;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(broken())
    }

    /// A count of items, each taking a byte at least: no more than what
    /// is left (a damaged count would otherwise allocate wildly).
    fn count(&mut self) -> Result<usize> {
        let n = self.varint()?;
        if n > self.rest.len() as u64 {
            return Err(broken());
        }
        Ok(n as usize)
    }

    fn string(&mut self) -> Result<String> {
        let n = self.count()?;
        let bytes = self.take(n)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| broken())
    }

    fn id(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(
            self.take(16)?.try_into().map_err(|_| broken())?,
        ))
    }

    fn time(&mut self) -> Result<Timestamp> {
        Ok(Timestamp::from_micros(unzigzag(self.varint()?)))
    }

    fn optional_time(&mut self) -> Result<Option<Timestamp>> {
        match self.byte()? {
            0 => Ok(None),
            1 => self.time().map(Some),
            _ => Err(broken()),
        }
    }

    fn optional_string(&mut self) -> Result<Option<String>> {
        match self.byte()? {
            0 => Ok(None),
            1 => self.string().map(Some),
            _ => Err(broken()),
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        if depth > MAX_DEPTH {
            return Err(broken());
        }
        Ok(match self.byte()? {
            NULL => Value::Null,
            FALSE => Value::Bool(false),
            TRUE => Value::Bool(true),
            INT => Value::Number(unzigzag(self.varint()?).into()),
            UINT => Value::Number(self.varint()?.into()),
            FLOAT => {
                let bits = f64::from_le_bytes(self.take(8)?.try_into().map_err(|_| broken())?);
                Value::Number(Number::from_f64(bits).ok_or_else(broken)?)
            }
            STRING => Value::String(self.string()?),
            LIST => {
                let n = self.count()?;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.value(depth + 1)?);
                }
                Value::Array(items)
            }
            MAP => {
                let n = self.count()?;
                let mut map = Map::new();
                for _ in 0..n {
                    let key = self.string()?;
                    map.insert(key, self.value(depth + 1)?);
                }
                Value::Object(map)
            }
            _ => return Err(broken()),
        })
    }

    fn props(&mut self) -> Result<Props> {
        let n = self.count()?;
        let mut props = Props::new();
        for _ in 0..n {
            let key = self.string()?;
            props.insert(key, self.value(0)?);
        }
        Ok(props)
    }

    fn ids(&mut self) -> Result<Vec<NodeId>> {
        let n = self.count()?;
        (0..n).map(|_| self.id().map(NodeId::from_u128)).collect()
    }

    fn end(&self) -> Result<()> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(broken())
        }
    }
}

/// A node from its binary record.
pub(crate) fn decode_node(bytes: &[u8]) -> Result<Node> {
    let mut r = Reader { rest: bytes };
    if r.byte()? != NODE_FORMAT {
        return Err(broken());
    }
    let id = NodeId::from_u128(r.id()?);
    let n = r.count()?;
    let mut labels = Vec::with_capacity(n);
    for _ in 0..n {
        labels.push(r.string()?);
    }
    let props = r.props()?;
    let sources = r.ids()?;
    let created_at = r.time()?;
    let updated_at =
        Timestamp::from_micros(created_at.as_micros().wrapping_add(unzigzag(r.varint()?)));
    let recorded_by = r.optional_string()?;
    r.end()?;
    Ok(Node {
        id,
        labels,
        props,
        sources,
        created_at,
        updated_at,
        recorded_by,
    })
}

/// An edge from its binary record.
pub(crate) fn decode_edge(bytes: &[u8]) -> Result<Edge> {
    let mut r = Reader { rest: bytes };
    if r.byte()? != EDGE_FORMAT {
        return Err(broken());
    }
    let id = EdgeId::from_u128(r.id()?);
    let label = r.string()?;
    let from = NodeId::from_u128(r.id()?);
    let to = NodeId::from_u128(r.id()?);
    let props = r.props()?;
    let sources = r.ids()?;
    let valid_from = r.optional_time()?;
    let valid_to = r.optional_time()?;
    let recorded_at = r.time()?;
    let expired_at = r.optional_time()?;
    let recorded_by = r.optional_string()?;
    r.end()?;
    Ok(Edge {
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
    })
}

/// Whether a payload (out of its envelope) is a binary node or edge record.
pub(crate) fn is_binary(payload: &[u8]) -> bool {
    matches!(payload.first(), Some(&NODE_FORMAT) | Some(&EDGE_FORMAT))
}

/// A payload as JSON: a binary record converted, JSON as it is.
pub(crate) fn as_json(payload: &[u8]) -> Result<Vec<u8>> {
    let to_json = |result: serde_json::Result<Vec<u8>>| {
        result.map_err(|e| Error::Serialization(e.to_string()))
    };
    match payload.first() {
        Some(&NODE_FORMAT) => to_json(serde_json::to_vec(&decode_node(payload)?)),
        Some(&EDGE_FORMAT) => to_json(serde_json::to_vec(&decode_edge(payload)?)),
        _ => Ok(payload.to_vec()),
    }
}

/// A node's (`node`) or an edge's payload as the engine writes it in JSON
/// today, from either form: what digests and checks compare, so that a
/// record written by an earlier release reads the same once converted.
pub(crate) fn canonical(payload: &[u8], node: bool) -> Result<Vec<u8>> {
    let to_json = |result: serde_json::Result<Vec<u8>>| {
        result.map_err(|e| Error::Serialization(e.to_string()))
    };
    let parse = |e: serde_json::Error| Error::Serialization(e.to_string());
    match (payload.first(), node) {
        (Some(&NODE_FORMAT) | Some(&EDGE_FORMAT), _) => as_json(payload),
        (_, true) => to_json(serde_json::to_vec(
            &serde_json::from_slice::<Node>(payload).map_err(parse)?,
        )),
        (_, false) => to_json(serde_json::to_vec(
            &serde_json::from_slice::<Edge>(payload).map_err(parse)?,
        )),
    }
}

impl crate::ReadTx {
    /// How node `id` of `ns` is stored: `"binary"` or `"json"` (`None`: no
    /// such node). For tests of the storage.
    #[doc(hidden)]
    pub fn node_record_form(&self, ns: &str, id: NodeId) -> Result<Option<&'static str>> {
        use redb::ReadableTable;
        let Some(guard) = self
            .nodes
            .get((ns, id.as_u128()))
            .map_err(crate::store::storage)?
        else {
            return Ok(None);
        };
        let payload = crate::store::unwrap_envelope(guard.value())?;
        Ok(Some(if is_binary(&payload) {
            "binary"
        } else {
            "json"
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(|i| json!(i)),
            any::<u64>().prop_map(|u| json!(u)),
            any::<f64>()
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(|f| Value::Number(Number::from_f64(f).unwrap())),
            Just(json!(1.0)),
            Just(json!(-0.0)),
            ".*".prop_map(Value::String),
        ];
        leaf.prop_recursive(4, 32, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
                prop::collection::btree_map(".*", inner, 0..6)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #[test]
        fn nodes_read_back_as_json_would(
            props in prop::collection::btree_map("[a-zA-Z_áé]{1,12}", value(), 0..8),
            labels in prop::collection::btree_set("[A-Za-z]{1,10}", 1..4),
            sources in 0usize..3,
            created in any::<i64>(),
            later in 0i64..1_000_000,
            by in proptest::option::of("[a-z]{0,8}"),
        ) {
            let node = Node {
                id: NodeId::new(),
                labels: labels.into_iter().collect(),
                props: props.into_iter().collect(),
                sources: (0..sources).map(|_| NodeId::new()).collect(),
                created_at: Timestamp::from_micros(created),
                updated_at: Timestamp::from_micros(created.wrapping_add(later)),
                recorded_by: by,
            };
            let bytes = encode_node(&node);
            let back = decode_node(&bytes).unwrap();
            prop_assert_eq!(&back, &node);
            // Byte for byte the JSON the record would have been.
            prop_assert_eq!(serde_json::to_vec(&back).unwrap(), serde_json::to_vec(&node).unwrap());
            prop_assert_eq!(as_json(&bytes).unwrap(), serde_json::to_vec(&node).unwrap());
        }

        #[test]
        fn edges_read_back_as_json_would(
            props in prop::collection::btree_map("[a-z]{1,8}", value(), 0..5),
            label in "[a-z_]{1,10}",
            valid in proptest::option::of(any::<i64>()),
            expired in proptest::option::of(any::<i64>()),
        ) {
            let edge = Edge {
                id: EdgeId::new(),
                label,
                from: NodeId::new(),
                to: NodeId::new(),
                props: props.into_iter().collect(),
                sources: vec![NodeId::new()],
                valid_from: valid.map(Timestamp::from_micros),
                valid_to: None,
                recorded_at: Timestamp::now(),
                expired_at: expired.map(Timestamp::from_micros),
                recorded_by: None,
            };
            let back = decode_edge(&encode_edge(&edge)).unwrap();
            prop_assert_eq!(serde_json::to_vec(&back).unwrap(), serde_json::to_vec(&edge).unwrap());
        }

        #[test]
        fn damaged_records_are_errors_not_panics(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
            let mut node = vec![NODE_FORMAT];
            node.extend_from_slice(&bytes);
            let _ = decode_node(&node);
            let mut edge = vec![EDGE_FORMAT];
            edge.extend_from_slice(&bytes);
            let _ = decode_edge(&edge);
        }
    }

    #[test]
    fn a_cut_record_is_an_error() {
        let node = Node {
            id: NodeId::new(),
            labels: vec!["A".into()],
            props: [("x".to_owned(), json!([1, 2.5, "s"]))]
                .into_iter()
                .collect(),
            sources: vec![],
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
            recorded_by: None,
        };
        let bytes = encode_node(&node);
        for cut in 0..bytes.len() {
            assert!(decode_node(&bytes[..cut]).is_err(), "cut at {cut}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(decode_node(&longer).is_err());
    }
}
