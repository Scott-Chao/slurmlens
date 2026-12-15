//! Recognize only flat metric records. Unknown syntax stays visible verbatim.
use crate::theme::BLUE;
use ratatui::{style::Stylize, text::Line};
use regex::Regex;
use serde_json::{Map, Number, Value};
use std::sync::LazyLock;

struct Field {
    key: String,
    value: String,
    numeric: bool,
}

type Record = Vec<Field>;

/// Format only floats through f64. Integer counters retain all 64 bits.
fn number(value: &Number) -> String {
    if !value.is_f64() {
        return value.to_string();
    }
    let n = value.as_f64().unwrap();
    // Round before choosing a scale so a carry across a power of ten counts.
    let sci = format!("{n:.4e}");
    let exponent: i32 = sci.split_once('e').unwrap().1.parse().unwrap();
    if (-4..5).contains(&exponent) {
        format!("{n:.*}", (4 - exponent) as usize)
    } else {
        sci
    }
}

/// Accept only flat Python literals, never expressions. Require at least one
/// Python-specific token so malformed JSON doesn't get a second interpretation.
fn python(mut body: &str) -> Option<Map<String, Value>> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"^\s*(?:"([^"\\]+)"|'([^'\\]+)')\s*:\s*"#,
            r#"("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|True|False|None|[-0-9.eE+]+)"#,
            r"\s*(,|$)"
        ))
        .unwrap()
    });
    let mut fields = Map::new();
    let mut python_only = false;
    loop {
        let c = FIELD.captures(body)?;
        let key = c.get(1).or_else(|| c.get(2))?.as_str();
        let token = &c[3];
        python_only |= c.get(2).is_some()
            || token.starts_with('\'')
            || matches!(token, "True" | "False" | "None");
        let value = match token {
            "True" | "False" | "None" => Value::String(token.into()),
            s if s.starts_with('\'') => Value::String(s[1..s.len() - 1].into()),
            s => serde_json::from_str(s).ok()?,
        };
        fields.insert(key.into(), value);
        if c[4].is_empty() {
            break;
        }
        body = &body[c.get(0)?.end()..];
    }
    python_only.then_some(fields)
}

fn parse(line: &Line<'_>) -> Option<Record> {
    let text = line.to_string();
    let text = text.trim();
    let body = text.strip_prefix('{')?.strip_suffix('}')?;
    // preserve_order keeps the author's column order. Repeated keys use
    // the last value, just like an ordinary dictionary.
    let fields = serde_json::from_str::<Map<String, Value>>(text)
        .ok()
        .or_else(|| python(body))?;
    if fields.len() > 32 {
        return None;
    }
    let mut row = Record::new();
    for (key, value) in fields {
        if key.is_empty() || key.len() > 64 || key.chars().any(char::is_control) {
            return None;
        }
        let numeric = value.is_number();
        let value = match value {
            Value::Array(_) | Value::Object(_) => return None,
            Value::Number(n) => number(&n),
            // Decoding can introduce terminal controls after ANSI cleanup.
            Value::String(s) if s.chars().any(char::is_control) => return None,
            Value::String(s) if !s.is_empty() => s,
            other => other.to_string(),
        };
        if value.len() > 50 {
            return None;
        }
        row.push(Field {
            key,
            value,
            numeric,
        });
    }
    row.iter().any(|f| f.numeric).then_some(row)
}

struct Column {
    key: String,
    width: usize,
    numeric: bool,
}

fn columns(rows: &[Record]) -> Vec<Column> {
    let mut cols: Vec<Column> = vec![];
    for row in rows {
        for f in row {
            let width = Line::from(f.value.as_str()).width();
            if let Some(c) = cols.iter_mut().find(|c| c.key == f.key) {
                c.width = c.width.max(width);
                c.numeric &= f.numeric || matches!(f.value.as_str(), "null" | "None");
            } else {
                cols.push(Column {
                    key: f.key.clone(),
                    width: width.max(Line::from(f.key.as_str()).width()),
                    numeric: f.numeric,
                });
            }
        }
    }
    cols
}

/// Require most keys to agree in both directions. Compare with the first
/// record to prevent a series of small changes merging unrelated events.
fn compatible(first: &Record, next: &Record) -> bool {
    let shared = first
        .iter()
        .filter(|a| next.iter().any(|b| a.key == b.key))
        .count();
    shared * 3 >= first.len().max(next.len()) * 2
}

fn format_row(cols: &[Column], row: Option<&Record>) -> Line<'static> {
    let mut text = String::new();
    for c in cols {
        let value = match row {
            None => c.key.as_str(),
            Some(r) => r
                .iter()
                .find(|f| f.key == c.key)
                .map_or("", |f| f.value.as_str()),
        };
        let pad = " ".repeat(c.width - Line::from(value).width());
        if c.numeric {
            text.push_str(&pad);
        }
        text.push_str(value);
        if !c.numeric {
            text.push_str(&pad);
        }
        text.push_str("  ");
    }
    text.truncate(text.len() - 2);
    Line::from(text)
}

pub(super) struct Table {
    pub header: Line<'static>,
    pub rows: Vec<Line<'static>>,
    pub ends: Vec<usize>,
}

pub(super) fn table(lines: &[Line<'_>]) -> Option<Table> {
    let first = parse(lines.first()?)?;
    let mut keys: std::collections::BTreeSet<_> = first.iter().map(|f| f.key.clone()).collect();
    let mut rows = vec![first];
    for line in &lines[1..] {
        let Some(record) = parse(line) else { break };
        if !compatible(&rows[0], &record) {
            break;
        }
        // Bound the union too: one new optional key per row would otherwise
        // grow the padded output quadratically.
        keys.extend(record.iter().map(|f| f.key.clone()));
        if keys.len() > 32 {
            break;
        }
        rows.push(record);
    }
    if rows.len() < 2 {
        return None;
    }
    let cols = columns(&rows);
    let mut end = 0;
    let ends = cols
        .iter()
        .map(|c| {
            end += c.width + 2;
            end - 2
        })
        .collect();
    Some(Table {
        header: format_row(&cols, None).fg(BLUE),
        rows: rows.iter().map(|r| format_row(&cols, Some(r))).collect(),
        ends,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn precision_and_integer_identity() {
        for (s, want) in [
            ("0.521410048", "0.52141"),
            ("2.500005e-05", "2.5000e-5"),
            ("48947.2903", "48947"),
            ("99999.99", "1.0000e5"),
            ("9007199254740993", "9007199254740993"),
        ] {
            assert_eq!(number(&s.parse().unwrap()), want);
        }
    }

    #[test]
    fn mixed_records_preserve_order_and_missing_cells() {
        let rows = super::super::render(
            r#"{"step":1,"loss":0.123459,"rank":0}
{'loss': 1.25, 'step': 2}
WARNING
{"step":3,"loss":0.5}"#,
            false,
        );
        let t = table(&rows).unwrap();
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.ends, [4, 13, 19]);
        assert_eq!(t.header.to_string(), "step     loss  rank");
        assert_eq!(t.rows[0].to_string(), "   1  0.12346     0");
        assert_eq!(t.rows[1].to_string(), "   2   1.2500      ");
        assert!(table(&rows[3..]).is_none());
    }

    #[test]
    fn json_preserves_order_and_uses_the_last_value() {
        let row = parse(&Line::from(
            r#"{"z":1,"a":"\u4e2d\u6587","\u007a":18446744073709551615}"#,
        ))
        .unwrap();
        assert_eq!(row.len(), 2);
        assert_eq!(row[0].key, "z");
        assert_eq!(row[0].value, u64::MAX.to_string());
        assert_eq!(row[1].value, "中文");
        for text in [
            r#"{"x":1,"a":"x\u001by"}"#,
            r#"{"x":1,"y":"\q"}"#,
            r#"{"\u001b":1}"#,
            r#"{"x":1} {"y":2}"#,
            r#"{"x":1,"y":[2]}"#,
        ] {
            assert!(parse(&Line::from(text)).is_none(), "{text}");
        }
    }

    #[test]
    fn group_by_keys_even_when_event_changes() {
        let rows = super::super::render(
            r#"{"event":"train","step":1,"loss":2}
{"event":"eval","step":2,"score":3}
{"event":"save","path":"model","bytes":15}"#,
            false,
        );
        assert_eq!(table(&rows).unwrap().rows.len(), 2);
    }

    #[test]
    fn python_accepts_only_simple_literals() {
        let row = parse(&Line::from(
            r#"{'step': 1, 'done': False, 'note': None, 'lr': 1e-5}"#,
        ))
        .unwrap();
        assert_eq!(row[1].value, "False");
        assert_eq!(row[2].value, "None");
        assert_eq!(row[3].value, "1.0000e-5");
        assert!(parse(&Line::from("{'step': 1, 'lr': 1e+}")).is_none());
    }

    #[test]
    fn leave_complex_or_ambiguous_input_alone() {
        for s in [
            "{'x':1,'y':[]}",
            "{'x':1,}",
            "{'x':run()}",
            "{'x':1e999}",
            "{'x':2,'y':{'z':3}}",
            "{'a':'b'}",
        ] {
            assert!(parse(&Line::from(s)).is_none(), "{s}");
        }
    }
}
