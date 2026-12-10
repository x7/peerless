use std::collections::BTreeMap;

use anyhow::{Result, anyhow, bail};

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Dict(BTreeMap<Vec<u8>, Value>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(map) => map.get(key.as_bytes()),
            _ => None,
        }
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(v) => Some(v),
            _ => None,
        }
    }

    pub fn str(&self) -> Option<String> {
        self.bytes().map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn list(&self) -> Option<&[Value]> {
        match self {
            Value::List(v) => Some(v),
            _ => None,
        }
    }

    pub fn dict(&self) -> Option<&BTreeMap<Vec<u8>, Value>> {
        match self {
            Value::Dict(v) => Some(v),
            _ => None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write(self, &mut out);

        out
    }
}

pub fn dict(pairs: Vec<(&str, Value)>) -> Value {
    Value::Dict(pairs.into_iter().map(|(k, v)| (k.as_bytes().to_vec(), v)).collect())
}

pub fn text(s: &str) -> Value {
    Value::Bytes(s.as_bytes().to_vec())
}

fn write(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Int(i) => out.extend_from_slice(format!("i{i}e").as_bytes()),
        Value::Bytes(b) => {
            out.extend_from_slice(format!("{}:", b.len()).as_bytes());
            out.extend_from_slice(b);
        }
        Value::List(items) => {
            out.push(b'l');
            items.iter().for_each(|item| write(item, out));
            out.push(b'e');
        }
        Value::Dict(map) => write_dict(map, out),
    }
}

fn write_dict(map: &BTreeMap<Vec<u8>, Value>, out: &mut Vec<u8>) {
    out.push(b'd');
    for (k, item) in map {
        write(&Value::Bytes(k.clone()), out);
        write(item, out);
    }

    out.push(b'e');
}

struct Parser<'a> {
    buf: &'a [u8],
    pos: usize,
    depth: usize,
}

const MAX_DEPTH: usize = 64;

impl<'a> Parser<'a> {
    fn peek(&self) -> Result<u8> {
        self.buf.get(self.pos).copied().ok_or_else(|| anyhow!("unexpected end of data"))
    }

    fn until(&mut self, end: u8) -> Result<&'a [u8]> {
        let start = self.pos;
        let rel = self.buf[start..].iter().position(|&c| c == end).ok_or_else(|| anyhow!("missing terminator"))?;
        self.pos = start + rel + 1;

        Ok(&self.buf[start..start + rel])
    }

    fn number(&mut self, end: u8) -> Result<i64> {
        let raw = self.until(end)?;
        let s = std::str::from_utf8(raw)?;
        if s.is_empty() || s.starts_with("-0") || (s.len() > 1 && s.starts_with('0')) {
            bail!("bad number {s:?}");
        }

        Ok(s.parse()?)
    }

    fn bytes(&mut self) -> Result<Vec<u8>> {
        let len = self.number(b':')?;
        let len = usize::try_from(len)?;
        let end = self.pos.checked_add(len).filter(|&e| e <= self.buf.len()).ok_or_else(|| anyhow!("string runs past end"))?;
        let out = self.buf[self.pos..end].to_vec();
        self.pos = end;

        Ok(out)
    }

    fn value(&mut self) -> Result<Value> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            bail!("nested too deep");
        }

        let v = match self.peek()? {
            b'i' => {
                self.pos += 1;
                Value::Int(self.number(b'e')?)
            }
            b'l' => self.list()?,
            b'd' => self.dict()?,
            b'0'..=b'9' => Value::Bytes(self.bytes()?),
            c => bail!("unexpected byte {c:#x} at {}", self.pos),
        };
        self.depth -= 1;

        Ok(v)
    }

    fn list(&mut self) -> Result<Value> {
        self.pos += 1;
        let mut items = Vec::new();
        while self.peek()? != b'e' {
            items.push(self.value()?);
        }

        self.pos += 1;

        Ok(Value::List(items))
    }

    fn dict(&mut self) -> Result<Value> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        while self.peek()? != b'e' {
            let key = self.bytes()?;
            let item = self.value()?;
            map.insert(key, item);
        }

        self.pos += 1;

        Ok(Value::Dict(map))
    }
}

pub fn decode(buf: &[u8]) -> Result<Value> {
    let (v, used) = decode_prefix(buf)?;
    if used != buf.len() {
        bail!("trailing data after value");
    }

    Ok(v)
}

pub fn decode_prefix(buf: &[u8]) -> Result<(Value, usize)> {
    let mut p = Parser { buf, pos: 0, depth: 0 };
    let v = p.value()?;

    Ok((v, p.pos))
}

pub fn raw_value<'a>(buf: &'a [u8], key: &str) -> Result<Option<&'a [u8]>> {
    let mut p = Parser { buf, pos: 0, depth: 0 };
    if p.peek()? != b'd' {
        bail!("not a dictionary");
    }

    p.pos += 1;
    while p.peek()? != b'e' {
        let k = p.bytes()?;
        let start = p.pos;
        p.value()?;
        if k == key.as_bytes() {
            return Ok(Some(&buf[start..p.pos]));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let v = dict(vec![("a", Value::Int(-3)), ("list", Value::List(vec![text("x"), Value::Int(0)])), ("z", text("spam"))]);
        let enc = v.encode();
        assert_eq!(enc, b"d1:ai-3e4:listl1:xi0ee1:z4:spame");
        assert_eq!(decode(&enc).unwrap(), v);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(decode(b"i03e").is_err());
        assert!(decode(b"i-0e").is_err());
        assert!(decode(b"5:abc").is_err());
        assert!(decode(b"l").is_err());
        assert!(decode(b"i1ei2e").is_err());
        let deep = "l".repeat(100) + &"e".repeat(100);
        assert!(decode(deep.as_bytes()).is_err());
    }

    #[test]
    fn finds_raw_info() {
        let data = b"d8:announce3:url4:infod4:name1:xee";
        assert_eq!(raw_value(data, "info").unwrap().unwrap(), b"d4:name1:xe");
        assert!(raw_value(data, "nope").unwrap().is_none());
    }

    #[test]
    fn prefix_reports_length() {
        let (v, used) = decode_prefix(b"d1:ai1ee extra").unwrap();
        assert_eq!(used, 8);
        assert_eq!(v.get("a").and_then(Value::int), Some(1));
    }
}
