use super::bulk::{Bulk,MIN};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};

const MAGIC: &[u8; 4] = b"BAP1";

#[derive(Debug)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
    Missing,
}

impl Value {
    pub fn text(&self) -> Option<&str> {
        if let Self::Text(s) = self { Some(s) } else { None }
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        if let Self::List(v) = self { Some(v) } else { None }
    }

    pub fn map(items: impl IntoIterator<Item = (impl Into<String>, Value)>) -> Self {
        Self::Map(items.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self { Self::Text(s.to_owned()) }
}

impl From<String> for Value {
    fn from(s: String) -> Self { Self::Text(s) }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Python bridge frame (BAP1)")
}

fn count(out: &mut Vec<u8>, n: usize) -> io::Result<()> {
    out.extend_from_slice(&u32::try_from(n).map_err(|_| invalid())?.to_le_bytes());
    Ok(())
}

fn bytes(out: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    count(out, bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(())
}

fn encode(out: &mut Vec<u8>, value: &Value,bulk:Option<&Bulk>,used:&mut usize) -> io::Result<()> {
    match value {
        Value::Null => out.push(0),
        Value::Bool(false) => out.push(1),
        Value::Bool(true) => out.push(2),
        Value::Int(n) => { out.push(3); out.extend_from_slice(&n.to_le_bytes()); }
        Value::Float(n) => { out.push(4); out.extend_from_slice(&n.to_le_bytes()); }
        Value::Text(s) => { out.push(5); bytes(out, s.as_bytes())?; }
        Value::Bytes(b) => {
            if let Some(bulk)=bulk.filter(|bulk|b.len()>=MIN && b.len()<=bulk.size-*used) {
                bulk.write(*used,b)?;
                out.push(10);
                count(out,*used)?;
                count(out,b.len())?;
                *used+=b.len();
            } else {
                out.push(6);
                bytes(out, b)?;
            }
        }
        Value::List(l) => {
            out.push(7);
            count(out, l.len())?;
            for value in l { encode(out, value,bulk,used)?; }
        }
        Value::Map(m) => {
            out.push(8);
            count(out, m.len())?;
            for (key, value) in m {
                bytes(out, key.as_bytes())?;
                encode(out, value,bulk,used)?;
            }
        }
        Value::Missing => out.push(9),
    }
    Ok(())
}

fn sized<'a>(cursor: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let n = take_count(cursor)?;
    cursor.split_off(..n).ok_or_else(invalid)
}

fn take_count(cursor: &mut &[u8]) -> io::Result<usize> {
    let (n, tail) = cursor.split_first_chunk::<4>().ok_or_else(invalid)?;
    *cursor = tail;
    Ok(u32::from_le_bytes(*n) as usize)
}

fn charge(left: &mut usize, bytes: usize) -> io::Result<()> {
    *left = left.checked_sub(bytes).ok_or_else(|| io::Error::other("decoded Python frame exceeds the script heap budget"))?;
    Ok(())
}

fn decode(cursor: &mut &[u8], levels: usize, left: &mut usize,bulk:Option<&Bulk>) -> io::Result<Value> {
    if levels == 0 { return Err(invalid()); }
    let (&tag, tail) = cursor.split_first().ok_or_else(invalid)?;
    *cursor = tail;
    Ok(match tag {
        0 => Value::Null,
        1 => Value::Bool(false),
        2 => Value::Bool(true),
        3 | 4 => {
            let (bytes, tail) = cursor.split_first_chunk::<8>().ok_or_else(invalid)?;
            *cursor = tail;
            if tag == 3 { Value::Int(i64::from_le_bytes(*bytes)) } else { Value::Float(f64::from_le_bytes(*bytes)) }
        }
        5 | 6 => {
            let contents = sized(cursor)?;
            charge(left, contents.len())?;
            if tag == 5 {
                Value::Text(std::str::from_utf8(contents).map_err(|_| invalid())?.into())
            } else {
                Value::Bytes(contents.to_vec())
            }
        }
        7 => {
            let n = take_count(cursor)?;
            if n > cursor.len() { return Err(invalid()); }
            charge(left, n.checked_mul(size_of::<Value>()).ok_or_else(invalid)?)?;
            Value::List((0..n).map(|_| decode(cursor, levels - 1, left,bulk)).collect::<io::Result<_>>()?)
        }
        8 => {
            let n = take_count(cursor)?;
            if n > cursor.len() / 5 { return Err(invalid()); }
            let mut map = BTreeMap::new();
            for _ in 0..n {
                let key = sized(cursor)?;
                charge(left, key.len()+size_of::<(String,Value)>()+2*size_of::<usize>())?;
                let key = std::str::from_utf8(key).map_err(|_| invalid())?.to_owned();
                if map.insert(key, decode(cursor, levels - 1, left,bulk)?).is_some() { return Err(invalid()); }
            }
            Value::Map(map)
        }
        9 => Value::Missing,
        10 => {
            let bulk=bulk.ok_or_else(invalid)?;
            let offset=take_count(cursor)?;
            let len=take_count(cursor)?;
            if offset>bulk.size || len>bulk.size-offset || len<MIN {return Err(invalid());}
            charge(left,len)?;
            Value::Bytes(bulk.read(offset,len)?)
        }
        _ => return Err(invalid()),
    })
}

pub(crate) fn write_frame(mut pipe: impl Write, value: &Value,bulk:Option<&Bulk>) -> io::Result<()> {
    let mut frame = vec![0; 4];
    frame.extend_from_slice(MAGIC);
    encode(&mut frame, value,bulk,&mut 0)?;
    let n = u32::try_from(frame.len() - 4).map_err(|_| invalid())?;
    frame[..4].copy_from_slice(&n.to_le_bytes());
    pipe.write_all(&frame)
}

pub(crate) fn read_frame(mut pipe: impl Read, limit: &std::sync::atomic::AtomicU64,bulk:Option<&Bulk>) -> io::Result<Value> {
    let mut bytes = [0; 4];
    pipe.read_exact(&mut bytes)?;
    let n = u32::from_le_bytes(bytes) as usize;
    let mut budget = usize::try_from(limit.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(usize::MAX);
    if n > budget {
        return Err(io::Error::other("Python frame exceeds the script heap budget"));
    }
    // Grow only as bytes actually arrive, not according to an untrusted length alone.
    let mut body = Vec::new();
    pipe.take(n as u64).read_to_end(&mut body)?;
    if body.len() != n { return Err(invalid()); }
    let mut payload = body.strip_prefix(MAGIC).ok_or_else(invalid)?;
    charge(&mut budget, body.capacity())?;
    let value = decode(&mut payload, 256, &mut budget,bulk)?;
    if !payload.is_empty() { return Err(invalid()); }
    Ok(value)
}
