//! Byte-preserving edits of JSON text: value spans, insertion and removal (HIVE-044).

use std::collections::HashSet;
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::error::Category;
use serde_json::value::RawValue;

#[derive(Debug, thiserror::Error)]
pub(super) enum SpliceError {
    #[error("invalid")]
    Invalid,
    #[error("duplicate")]
    Duplicate,
}

/// `[start, end)` byte range of one JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Span {
    pub start: usize,
    pub end: usize,
}

pub(super) struct Member {
    pub key: String,
    pub value: Span,
}

/// With `raw_value` on, `Value` reads an object with such a key as embedded raw JSON.
const RESERVED_KEY: &str = "$serde_json::private::";

/// Span of the top-level object; refuses duplicate and reserved keys at any depth.
pub(super) fn root(text: &str) -> Result<Span, SpliceError> {
    if !text.trim_ascii_start().starts_with('{') {
        return Err(SpliceError::Invalid);
    }
    // `NoDup` accepts every JSON type, so its only data errors are its own two.
    serde_json::from_str::<NoDup>(text).map_err(|e| match e.classify() {
        Category::Data if e.to_string().starts_with("duplicate") => SpliceError::Duplicate,
        _ => SpliceError::Invalid,
    })?;
    let raw: &RawValue = serde_json::from_str(text).map_err(|_| SpliceError::Invalid)?;
    span_of(text, raw)
}

pub(super) fn members(text: &str, object: Span) -> Result<Vec<Member>, SpliceError> {
    let slice = slice(text, object)?;
    let found: Members = serde_json::from_str(slice).map_err(|_| SpliceError::Invalid)?;
    found
        .0
        .into_iter()
        .map(|(key, raw)| {
            Ok(Member {
                key,
                value: span_of(text, raw)?,
            })
        })
        .collect()
}

pub(super) fn elements(text: &str, array: Span) -> Result<Vec<Span>, SpliceError> {
    let slice = slice(text, array)?;
    let found: Vec<&RawValue> = serde_json::from_str(slice).map_err(|_| SpliceError::Invalid)?;
    found.into_iter().map(|raw| span_of(text, raw)).collect()
}

fn slice(text: &str, span: Span) -> Result<&str, SpliceError> {
    text.get(span.start..span.end).ok_or(SpliceError::Invalid)
}

/// `raw` must borrow from `text`.
fn span_of(text: &str, raw: &RawValue) -> Result<Span, SpliceError> {
    let start = raw
        .get()
        .as_ptr()
        .addr()
        .checked_sub(text.as_ptr().addr())
        .ok_or(SpliceError::Invalid)?;
    let end = start
        .checked_add(raw.get().len())
        .filter(|end| *end <= text.len())
        .ok_or(SpliceError::Invalid)?;
    Ok(Span { start, end })
}

/// Deserializes any JSON value, failing on a repeated object key.
struct NoDup;

impl<'de> Deserialize<'de> for NoDup {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(NoDup)
    }
}

impl<'de> Visitor<'de> for NoDup {
    type Value = NoDup;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<NoDup, E> {
        Ok(NoDup)
    }

    fn visit_i64<E>(self, _: i64) -> Result<NoDup, E> {
        Ok(NoDup)
    }

    fn visit_u64<E>(self, _: u64) -> Result<NoDup, E> {
        Ok(NoDup)
    }

    fn visit_f64<E>(self, _: f64) -> Result<NoDup, E> {
        Ok(NoDup)
    }

    fn visit_str<E>(self, _: &str) -> Result<NoDup, E> {
        Ok(NoDup)
    }

    fn visit_unit<E>(self) -> Result<NoDup, E> {
        Ok(NoDup)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<NoDup, A::Error> {
        while seq.next_element::<NoDup>()?.is_some() {}
        Ok(NoDup)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<NoDup, A::Error> {
        let mut seen = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if key.starts_with(RESERVED_KEY) {
                return Err(de::Error::custom("reserved key"));
            }
            if !seen.insert(key) {
                return Err(de::Error::custom("duplicate"));
            }
            map.next_value::<NoDup>()?;
        }
        Ok(NoDup)
    }
}

/// Object members in source order, values left raw.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_map(MembersVisitor)
    }
}

struct MembersVisitor;

impl<'de> Visitor<'de> for MembersVisitor {
    type Value = Members<'de>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Members<'de>, A::Error> {
        let mut found = Vec::new();
        while let Some(entry) = map.next_entry::<String, &'de RawValue>()? {
            found.push(entry);
        }
        Ok(Members(found))
    }
}

pub(super) fn eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Leading whitespace of the line holding `pos` ("" on the first line).
pub(super) fn indent_at(text: &str, pos: usize) -> &str {
    let Some((_, line)) = text.get(..pos).and_then(|head| head.rsplit_once('\n')) else {
        return "";
    };
    let width = line.len() - line.trim_start_matches([' ', '\t']).len();
    line.get(..width).unwrap_or_default()
}

/// Replace `[from, to)`; an out-of-range request leaves the text as it was.
fn replace(text: &str, from: usize, to: usize, with: &str) -> String {
    match (text.get(..from), text.get(to..)) {
        (Some(head), Some(tail)) if from <= to => format!("{head}{with}{tail}"),
        _ => text.to_owned(),
    }
}

/// Insert `item` as the last element/member. Removal by `remove` restores the exact bytes.
pub(super) fn append(text: &str, container: Span, last: Option<Span>, item: &str) -> String {
    let Some(last) = last else {
        let at = container.start.saturating_add(1);
        return replace(text, at, at, item);
    };
    let with = format!(",{}{}{item}", eol(text), indent_at(text, last.start));
    replace(text, last.end, last.end, &with)
}

/// Remove sibling `i` of `spans` (element value spans, or for members: key_start..value_end for the first, value spans otherwise).
pub(super) fn remove(text: &str, spans: &[Span], i: usize) -> String {
    let Some(span) = spans.get(i) else {
        return text.to_owned();
    };
    let previous = i.checked_sub(1).and_then(|p| spans.get(p));
    let (from, to) = match (previous, spans.get(1)) {
        (Some(previous), _) => (previous.end, span.end),
        (None, Some(next)) => (span.start, next.start),
        (None, None) => (span.start, span.end),
    };
    replace(text, from, to, "")
}

/// First non-ASCII-whitespace byte after the object's `{`.
pub(super) fn key_start(text: &str, object: Span) -> usize {
    let from = object.start.saturating_add(1);
    let rest = text.get(from..).unwrap_or_default();
    from + (rest.len() - rest.trim_ascii_start().len())
}
