//! The values TLC prints: strings, whole numbers, TRUE and FALSE, tuples `<<a, b>>` and sets `{a, b}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
    Tuple(Vec<Value>),
    Set(Vec<Value>),
}
use Value::*;

impl Value {
    pub fn str(&self) -> &str {
        if let Str(s) = self { s } else { panic!("not a string: {self:?}") }
    }
    pub fn int(&self) -> i64 {
        if let Int(n) = self { *n } else { panic!("not a number: {self:?}") }
    }
    pub fn bool(&self) -> bool {
        if let Bool(b) = self { *b } else { panic!("not TRUE or FALSE: {self:?}") }
    }
    /// The elements of a tuple or a set.
    pub fn list(&self) -> &[Value] {
        if let Tuple(v) | Set(v) = self { v } else { panic!("not a tuple or a set: {self:?}") }
    }
    pub fn at(&self, i: usize) -> &Value {
        &self.list()[i]
    }
}
pub fn s(text: &str) -> Value {
    Str(text.into())
}
pub fn t(items: impl IntoIterator<Item = Value>) -> Value {
    Tuple(items.into_iter().collect())
}

/// A line of TLC's output that holds one printed value (`PrintT(ToString(v))`), if it does.
pub fn line(line: &str) -> Option<Value> {
    let inner = line.strip_prefix("\"<<")?.strip_suffix('"')?;
    let text = format!("<<{inner}").replace("\\\"", "\"").replace("\\\\", "\\");
    let mut at = text.as_bytes();
    let v = value(&mut at);
    assert!(at.is_empty(), "left over: {}", String::from_utf8_lossy(at));
    Some(v)
}
fn value(at: &mut &[u8]) -> Value {
    let v = match at {
        [b'"', rest @ ..] => {
            let end = rest.iter().position(|c| *c == b'"').expect("a closing quote");
            let v = Str(String::from_utf8(rest[..end].to_vec()).unwrap());
            *at = &rest[end + 1..];
            v
        }
        [b'<', b'<', rest @ ..] => {
            *at = rest;
            Tuple(items(at, b">>"))
        }
        [b'{', rest @ ..] => {
            *at = rest;
            Set(items(at, b"}"))
        }
        [b'T', b'R', b'U', b'E', rest @ ..] => {
            *at = rest;
            Bool(true)
        }
        [b'F', b'A', b'L', b'S', b'E', rest @ ..] => {
            *at = rest;
            Bool(false)
        }
        _ => {
            let end = at.iter().position(|c| !matches!(c, b'-' | b'0'..=b'9')).unwrap_or(at.len());
            let v = Int(std::str::from_utf8(&at[..end]).unwrap().parse().unwrap_or_else(|_| panic!("what is {:?}?", String::from_utf8_lossy(&at[..at.len().min(60)]))));
            *at = &at[end..];
            v
        }
    };
    space(at);
    v
}
fn space(at: &mut &[u8]) {
    while let [b' ', rest @ ..] = at {
        *at = rest;
    }
}
fn items(at: &mut &[u8], end: &[u8]) -> Vec<Value> {
    let mut out = vec![];
    space(at);
    while !at.starts_with(end) {
        out.push(value(at));
        if let [b',', rest @ ..] = at {
            *at = rest;
            space(at);
        }
    }
    *at = &at[end.len()..];
    space(at);
    out
}
