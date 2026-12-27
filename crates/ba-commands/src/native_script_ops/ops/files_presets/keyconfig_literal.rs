use super::{Map, Rna, ShimError, Value};

pub(in crate::native_script_ops) fn parse(source: &str) -> Rna<Option<Vec<Value>>> {
    let Some(start)=source.split_inclusive('\n').scan(0,|offset,line|{
        let at=*offset;
        *offset+=line.len();
        let found=line.strip_prefix("keyconfig_data").and_then(|s|s.trim_start().strip_prefix('='));
        Some(found.map(|tail|at+line.len()-tail.len()))
    }).flatten().next() else {return Ok(None);};
    let mut parser=Parser {rest:&source[start..]};
    let Some(Value::Array(rows))=parser.value(0) else {return Err(ShimError::value("keyconfig_data must be a Python list of literal keymap tuples"));};
    Ok(Some(rows))
}

/// One Python literal that is the whole of `source`, with an optional trailing comment.
pub(super) fn literal(source: &str) -> Option<Value> {
    let mut parser=Parser {rest:source};
    let value=parser.value(0)?;
    parser.space();
    parser.rest.is_empty().then_some(value)
}

struct Parser<'a> { rest: &'a str }
impl Parser<'_> {
    fn space(&mut self) {
        loop {
            self.rest=self.rest.trim_start();
            if let Some(rest)=self.rest.strip_prefix("\\\n").or_else(||self.rest.strip_prefix("\\\r\n")) {self.rest=rest;}
            else if self.rest.starts_with('#') {self.rest=self.rest.split_once('\n').map_or("",|(_,tail)|tail);}
            else {break;}
        }
    }
    fn consume(&mut self, token: char) -> bool {
        self.space();
        if let Some(rest)=self.rest.strip_prefix(token) {self.rest=rest;true} else {false}
    }
    fn take(&mut self) -> Option<char> {
        let c=self.rest.chars().next()?;
        self.rest=&self.rest[c.len_utf8()..];
        Some(c)
    }
    fn quoted(&mut self, quote: char) -> Option<String> {
        let mut text=String::new();
        loop {
            let c=self.take()?;
            if c==quote {return Some(text);}
            if c!='\\' {text.push(c);continue;}
            match self.take()? {
                c@('\\'|'\''|'"')=>text.push(c),
                'n'=>text.push('\n'), 'r'=>text.push('\r'), 't'=>text.push('\t'),
                '\n'=>(),
                c@('x'|'u'|'U')=>{
                    let width=match c {'x'=>2,'u'=>4,_=>8};
                    let code=u32::from_str_radix(self.rest.get(..width)?,16).ok()?;
                    self.rest=&self.rest[width..];
                    text.push(char::from_u32(code)?);
                }
                _=>return None,
            }
        }
    }
    fn series(&mut self, close: char, level: u8) -> Option<Vec<Value>> {
        let mut values=Vec::new();
        while !self.consume(close) {
            values.push(self.value(level)?);
            if !self.consume(',') {return self.consume(close).then_some(values);}
        }
        Some(values)
    }
    fn value(&mut self, level: u8) -> Option<Value> {
        if level==64 {return None;}
        self.space();
        let tail=self.rest;
        match self.take()? {
            quote@('\''|'"')=>self.quoted(quote).map(Value::String),
            '['=>self.series(']',level+1).map(Value::Array),
            '('=>self.series(')',level+1).map(Value::Array),
            '{'=>{
                if self.consume('}') {return Some(Value::Object(Map::new()));}
                let first=self.value(level+1)?;
                if self.consume(':') {
                    let mut map=Map::new();
                    map.insert(first.as_str()?.to_owned(),self.value(level+1)?);
                    while self.consume(',') {
                        if self.consume('}') {return Some(Value::Object(map));}
                        let key=self.value(level+1)?.as_str()?.to_owned();
                        if !self.consume(':') {return None;}
                        map.insert(key,self.value(level+1)?);
                    }
                    self.consume('}').then_some(Value::Object(map))
                } else {
                    let mut set=vec![first];
                    while self.consume(',') {
                        if self.consume('}') {return Some(Value::Array(set));}
                        set.push(self.value(level+1)?);
                    }
                    self.consume('}').then_some(Value::Array(set))
                }
            }
            _=>{
                let end=tail.find(|c:char|c.is_whitespace() || matches!(c,','|':'|')'|']'|'}')).unwrap_or(tail.len());
                self.rest=&tail[end..];
                match &tail[..end] {
                    "True"=>Some(Value::Bool(true)), "False"=>Some(Value::Bool(false)), "None"=>Some(Value::Null),
                    n=>serde_json::from_str::<Value>(n).ok().filter(Value::is_number),
                }
            }
        }
    }
}
