//! Blocking keys for entity resolution: a property turned by functions,
//! such as `phonetic_es(first_word(surname))` or `year(born_on)`, so that
//! records that may be the same thing share a key while most others do
//! not. A match rule's blocking passes are indexed by these keys
//! ([`crate::IndexDef::derive`]); a record is compared with the nodes
//! that share the keys of a pass, not with the whole label.
//!
//! Functions: `normalize` (lowercase, no accents or punctuation),
//! `phonetic_es`, `soundex`, `first_word`, `last_word`, `initials`,
//! `prefix(…, n)`, `year`, `year_month`. A bare property is its value as
//! it is.

use grafeno_core::{Error, Props, Result};
use serde_json::Value as Json;

/// A function of a blocking key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Normalize,
    PhoneticEs,
    Soundex,
    FirstWord,
    LastWord,
    Initials,
    Prefix(usize),
    Year,
    YearMonth,
}

/// A parsed key: the property and the functions, innermost first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) property: String,
    steps: Vec<Step>,
}

/// Reads `name(inner)`, `prefix(inner, n)` or a property.
pub(crate) fn parse(spec: &str) -> Result<Key> {
    let bad = || {
        Error::Invalid(format!(
            "{spec:?} is not a blocking key: a property, or functions of one such as phonetic_es(first_word(surname)) or year(born_on)"
        ))
    };
    let spec = spec.trim();
    let Some(open) = spec.find('(') else {
        if spec.is_empty() || spec.contains([')', ',', ' ']) {
            return Err(bad());
        }
        return Ok(Key {
            property: spec.to_owned(),
            steps: Vec::new(),
        });
    };
    if !spec.ends_with(')') {
        return Err(bad());
    }
    let name = spec[..open].trim();
    let inner = &spec[open + 1..spec.len() - 1];
    let (inner, step) = match name {
        "prefix" => {
            let comma = inner.rfind(',').ok_or_else(bad)?;
            let n: usize = inner[comma + 1..].trim().parse().map_err(|_| bad())?;
            if n == 0 {
                return Err(bad());
            }
            (&inner[..comma], Step::Prefix(n))
        }
        "normalize" => (inner, Step::Normalize),
        "phonetic_es" => (inner, Step::PhoneticEs),
        "soundex" => (inner, Step::Soundex),
        "first_word" => (inner, Step::FirstWord),
        "last_word" => (inner, Step::LastWord),
        "initials" => (inner, Step::Initials),
        "year" => (inner, Step::Year),
        "year_month" => (inner, Step::YearMonth),
        _ => {
            return Err(Error::Invalid(format!(
                "{name}() is not a blocking function: normalize, phonetic_es, soundex, first_word, last_word, initials, prefix, year, year_month"
            )));
        }
    };
    let mut key = parse(inner)?;
    key.steps.push(step);
    Ok(key)
}

impl Key {
    /// The key of a record's properties: `None` when the property is
    /// missing, not a string or a number, or turns into nothing.
    pub(crate) fn of(&self, props: &Props) -> Option<Json> {
        let mut text = match props.get(&self.property)? {
            Json::String(s) => s.clone(),
            Json::Number(n) => n.to_string(),
            _ => return None,
        };
        if self.steps.is_empty() {
            return Some(props.get(&self.property)?.clone());
        }
        for step in &self.steps {
            text = match step {
                Step::Normalize => crate::normalize_name(&text),
                Step::PhoneticEs => crate::textsim::phonetic_es(&text),
                Step::Soundex => crate::textsim::soundex(&text),
                Step::FirstWord => words(&text).next()?.to_owned(),
                Step::LastWord => words(&text).last()?.to_owned(),
                Step::Initials => words(&text)
                    .filter_map(|word| word.chars().next())
                    .flat_map(char::to_lowercase)
                    .collect(),
                Step::Prefix(n) => crate::normalize_name(&text).chars().take(*n).collect(),
                Step::Year => date_part(&text, 4)?,
                Step::YearMonth => date_part(&text, 7)?,
            };
        }
        (!text.is_empty()).then_some(Json::String(text))
    }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || c == '-' || c == ',')
        .filter(|word| !word.is_empty())
}

/// The start of an ISO date (`1985` or `1985-03` of `1985-03-12`).
fn date_part(text: &str, len: usize) -> Option<String> {
    let part = text.trim().get(..len)?;
    let ok = part
        .chars()
        .enumerate()
        .all(|(i, c)| if i == 4 { c == '-' } else { c.is_ascii_digit() });
    ok.then(|| part.to_owned())
}

/// The keys of a pass for a record: `None` if one of them has no value.
pub(crate) fn keys_of(specs: &[String], props: &Props) -> Option<Vec<Json>> {
    specs
        .iter()
        .map(|spec| parse(spec).ok()?.of(props))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: &[(&str, Json)]) -> Props {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    #[test]
    fn keys_turn_properties() {
        let p = props(&[
            ("surname", Json::from("Vásquez López")),
            ("name", Json::from("María José")),
            ("born", Json::from("1985-03-12")),
            ("n", Json::from(42)),
        ]);
        let of = |spec: &str| parse(spec).unwrap().of(&p);
        assert_eq!(of("surname"), Some(Json::from("Vásquez López")));
        assert_eq!(of("first_word(surname)"), Some(Json::from("Vásquez")));
        assert_eq!(
            of("normalize(last_word(surname))"),
            Some(Json::from("lopez"))
        );
        assert_eq!(
            of("phonetic_es(first_word(surname))"),
            parse("phonetic_es(first_word(surname))")
                .unwrap()
                .of(&props(&[("surname", Json::from("Basques Lopes"))]))
        );
        assert_eq!(of("initials(name)"), Some(Json::from("mj")));
        assert_eq!(of("prefix(surname, 3)"), Some(Json::from("vas")));
        assert_eq!(of("year(born)"), Some(Json::from("1985")));
        assert_eq!(of("year_month(born)"), Some(Json::from("1985-03")));
        assert_eq!(of("year(name)"), None, "not a date");
        assert_eq!(of("missing"), None);
        assert_eq!(of("n"), Some(Json::from(42)));
        for bad in ["", "f(x)", "prefix(x)", "prefix(x, 0)", "year(x", "a b"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(parse("year(born)").unwrap().property, "born");
    }
}
