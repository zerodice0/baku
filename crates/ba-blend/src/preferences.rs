//! The Blender USER stream is independent of Main. Direct data follows USER
//! in file order, including raw string/array payloads with SDNA index zero.
use crate::{Blend, Block, Dna, Error, Header, Result};
use std::{collections::{BTreeMap, HashMap, HashSet}, sync::Arc};

const USER: [u8; 4] = *b"USER";
const DATA: [u8; 4] = *b"DATA";
const DNA: [u8; 4] = *b"DNA1";

#[derive(Clone)]
struct Record { header: Block, bytes: Vec<u8> }

#[derive(Clone)]
pub struct UserPreferences {
    header: Header,
    dna: Arc<Dna>,
    dna_bytes: Arc<[u8]>,
    root: u64,
    next: u64,
    records: BTreeMap<u64, Record>,
    order: Vec<u64>,
}

impl UserPreferences {
    pub fn new(schema: &Blend<'_>) -> Result<Self> {
        let dna = schema.blocks().iter().find(|b| b.code == DNA).ok_or(Error::Invalid("missing DNA1"))?;
        let mut result = Self { header: schema.header(), dna: schema.dna_arc(), dna_bytes: Arc::from(schema.payload(dna)),
            root: 0, next: 8, records: BTreeMap::new(), order: Vec::new() };
        let root = result.add("UserDef")?;
        result.records.get_mut(&root).unwrap().header.code = USER;
        result.root = root;
        Ok(result)
    }

    pub fn read(input: Vec<u8>) -> Result<Self> {
        let file = Blend::from_owned(input)?;
        let mut result = Self::new(&file)?;
        result.records.clear();
        result.order.clear();
        result.root = 0;
        let mut user_data = false;
        for b in file.blocks() {
            if b.code == USER {
                if result.root != 0 || b.old == 0 || result.dna.structure(b.sdna).is_none_or(|s| s.name != "UserDef" || b.count != 1 || b.len != s.size) {
                    return Err(Error::Invalid("invalid USER block"));
                }
                result.root = b.old;
                user_data = true;
            } else if b.code != DATA { user_data = false; }
            if !user_data { continue; }
            if b.old == 0 || result.records.insert(b.old, Record { header: b.clone(), bytes: file.payload(b).to_vec() }).is_some() {
                return Err(Error::Invalid("duplicate USER data address"));
            }
            result.order.push(b.old);
        }
        if result.root == 0 { return Err(Error::Invalid("missing USER block")); }
        while result.records.contains_key(&result.next) { result.next += 8; }
        Ok(result)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = self.header.encode()?;
        for record in self.order.iter().filter_map(|addr| self.records.get(addr)) {
            record.header.encode_into(self.header, &mut out)?;
            out.extend_from_slice(&record.bytes);
        }
        Block { code: DNA, sdna: 0, old: 0, len: self.dna_bytes.len(), count: 1, start: 0 }.encode_into(self.header, &mut out)?;
        out.extend_from_slice(&self.dna_bytes);
        Block { code: *b"ENDB", sdna: 0, old: 0, len: 0, count: 0, start: 0 }.encode_into(self.header, &mut out)?;
        Ok(out)
    }

    pub fn root(&self) -> u64 { self.root }
    pub fn payload(&self, addr: u64) -> Option<&[u8]> { self.records.get(&addr).map(|r|r.bytes.as_slice()) }
    pub fn ty(&self, addr: u64) -> Option<&str> { Some(&self.dna.structure(self.records.get(&addr)?.header.sdna)?.name) }
    fn allocate(&mut self) -> Result<u64> {
        let addr = self.next;
        loop {
            self.next = self.next.checked_add(8).ok_or(Error::Invalid("too many USER records"))?;
            if !self.records.contains_key(&self.next) { break; }
        }
        Ok(addr)
    }

    pub fn add(&mut self, ty: &str) -> Result<u64> {
        let sdna = self.dna.find(ty).ok_or(Error::Invalid("USER record type not in SDNA"))?;
        let len = self.dna.structure(sdna).ok_or(Error::Invalid("invalid USER record schema"))?.size;
        let addr = self.allocate()?;
        self.records.insert(addr, Record { header: Block { code: DATA, sdna, old: addr, len, count: 1, start: 0 }, bytes: vec![0;len] });
        self.order.push(addr);
        Ok(addr)
    }

    pub fn add_bytes(&mut self, bytes: &[u8]) -> Result<u64> {
        let addr = self.allocate()?;
        let len = bytes.len().checked_next_multiple_of(4).ok_or(Error::Invalid("USER block is too large"))?;
        let mut payload = vec![0; len];
        payload[..bytes.len()].copy_from_slice(bytes);
        self.records.insert(addr, Record { header: Block { code: DATA, sdna: 0, old: addr, len, count: 1, start: 0 }, bytes: payload });
        self.order.push(addr);
        Ok(addr)
    }

    fn range(&self, addr: u64, path: &str) -> Option<(std::ops::Range<usize>, &str)> {
        let mut sdna = self.records.get(&addr)?.header.sdna;
        let mut start = 0;
        let mut fields = path.split('.').peekable();
        while let Some(key) = fields.next() {
            let (name, index) = if let Some((name, tail)) = key.split_once('[') { (name, Some(tail.strip_suffix(']')?.parse::<usize>().ok()?)) } else { (key, None) };
            let field = self.dna.field(sdna, name)?;
            start += field.offset;
            let ty = self.dna.type_name(field.ty);
            let mut size = field.size;
            if let Some(i) = index {
                let stride = if field.pointer { 8 } else { self.dna.type_size(field.ty) };
                if i.checked_add(1)?.checked_mul(stride)? > size { return None; }
                start += i*stride;
                size = stride;
            }
            if fields.peek().is_none() { return Some((start..start+size,ty)); }
            if field.pointer { return None; }
            sdna = self.dna.find(ty)?;
        }
        None
    }

    pub fn field_type(&self, addr: u64, path: &str) -> Option<&str> { Some(self.range(addr,path)?.1) }

    pub fn field(&self, addr: u64, path: &str) -> Option<&[u8]> {
        self.records.get(&addr)?.bytes.get(self.range(addr,path)?.0)
    }
    pub fn field_mut(&mut self, addr: u64, path: &str) -> Result<&mut [u8]> {
        let range = self.range(addr,path).ok_or(Error::Invalid("unknown USER field"))?.0;
        self.records.get_mut(&addr).and_then(|r| r.bytes.get_mut(range)).ok_or(Error::Invalid("truncated USER field"))
    }
    pub fn int(&self, addr: u64, path: &str) -> Option<i64> {
        let bytes = self.field(addr,path)?;
        Some(match bytes.len() {
            1 => i64::from(bytes[0] as i8), 2 => i64::from(i16::from_le_bytes(bytes.try_into().ok()?)),
            4 => i64::from(i32::from_le_bytes(bytes.try_into().ok()?)), 8 => i64::from_le_bytes(bytes.try_into().ok()?),
            _ => return None,
        })
    }
    pub fn set_int(&mut self, addr: u64, path: &str, value: i64) -> Result<()> {
        let field = self.field_mut(addr,path)?;
        let bytes = value.to_le_bytes();
        let n = field.len();
        field.copy_from_slice(bytes.get(..n).ok_or(Error::Invalid("not a USER integer"))?);
        Ok(())
    }
    pub fn float(&self, addr: u64, path: &str) -> Option<f32> {
        Some(f32::from_le_bytes(self.field(addr,path)?.try_into().ok()?))
    }
    pub fn set_float(&mut self, addr: u64, path: &str, value: f32) -> Result<()> {
        self.field_mut(addr,path)?.get_mut(..4).ok_or(Error::Invalid("not a USER float"))?.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
    pub fn text(&self, addr: u64, path: &str) -> Option<&str> {
        std::str::from_utf8(self.field(addr,path)?.split(|&x|x==0).next()?).ok()
    }
    pub fn text_pointer(&self, addr: u64, path: &str) -> Option<&str> {
        let address = self.int(addr, path)? as u64;
        let record = self.records.get(&address)?;
        let end = record.bytes.iter().position(|&byte| byte == 0)?;
        std::str::from_utf8(&record.bytes[..end]).ok()
    }
    pub fn set_text(&mut self, addr: u64, path: &str, text: &str) -> Result<()> {
        let output = self.field_mut(addr,path)?;
        if text.len() >= output.len() || text.contains('\0') { return Err(Error::Invalid("USER string is too long or contains a NUL")); }
        output.fill(0);
        output[..text.len()].copy_from_slice(text.as_bytes());
        Ok(())
    }
    pub fn list(&self, owner: u64, path: &str) -> impl Iterator<Item=u64> + '_ {
        let mut addr = self.int(owner,&format!("{path}.first")).unwrap_or(0) as u64;
        let mut seen = HashSet::new();
        std::iter::from_fn(move || {
            if addr == 0 || !self.records.contains_key(&addr) || !seen.insert(addr) { return None; }
            let current = addr;
            addr = self.int(addr,"next").unwrap_or(0) as u64;
            Some(current)
        })
    }
    pub fn push(&mut self, owner: u64, path: &str, addr: u64) -> Result<()> {
        let first = format!("{path}.first");
        let last = format!("{path}.last");
        let prev = self.int(owner,&last).ok_or(Error::Invalid("unknown USER list"))?;
        self.set_int(addr,"prev",prev)?;
        self.set_int(addr,"next",0)?;
        if prev == 0 { self.set_int(owner,&first,addr as i64)?; }
        else { self.set_int(prev as u64,"next",addr as i64)?; }
        self.set_int(owner,&last,addr as i64)
    }
    /// Apply only the fields Blender's app-template path swaps into the active UserDef.
    pub fn apply_app_template(&mut self, source: &Self) -> Result<()> {
        use crate::linker::compatible_type;
        const LISTS: [&str; 6] = ["uistyles", "uifonts", "themes", "addons", "user_keymaps", "user_keyconfig_prefs"];
        const TEMPLATE_UI: i64 = (1 << 17) | (1 << 27) | (1 << 30);

        if self.header.endian != source.header.endian
            || self.header.pointer_size != source.header.pointer_size {
            return Err(Error::Invalid("incompatible USER app template encoding"));
        }
        let heads = |u: &Self| LISTS.map(|list| u.int(u.root,&format!("{list}.first")).unwrap_or(0) as u64);
        // Allocate all relocated addresses before fixing the list links and its direct data.
        let old = self.reachable(heads(self))?;
        let src = source.reachable(heads(source))?;
        let mut addresses = HashMap::with_capacity(src.len());
        for &addr in source.order.iter().filter(|addr| src.contains(addr)) {
            addresses.insert(addr, self.allocate()?);
        }
        let mut checked = HashSet::new();
        for &addr in source.order.iter().filter(|addr| src.contains(addr)) {
            let mut record = source.records[&addr].clone();
            for (offset, value) in source.record_pointers(addr)? {
                let mapped = addresses.get(&value).copied().unwrap_or(0);
                let end = offset + source.header.pointer_size;
                record.bytes[offset..end].copy_from_slice(&mapped.to_le_bytes()[..source.header.pointer_size]);
            }
            if record.header.sdna != 0 {
                let source_sdna = record.header.sdna;
                let target_sdna = compatible_type(&source.dna, &self.dna, source_sdna, &mut checked)?;
                crate::linker::convert_compatible_payload(
                    &source.dna, &self.dna, source_sdna, target_sdna, &mut record.bytes)?;
                record.header.sdna = target_sdna;
                record.header.len = record.bytes.len();
            }
            record.header.old = addresses[&addr];
            self.order.push(record.header.old);
            self.records.insert(record.header.old, record);
        }
        for list in LISTS {
            for endpoint in ["first", "last"] {
                let field = format!("{list}.{endpoint}");
                let prior = source.int(source.root, &field).unwrap_or(0) as u64;
                self.set_int(self.root,&field,addresses.get(&prior).copied().unwrap_or(0) as i64)?;
            }
        }
        let retained = self.reachable([self.root])?;
        self.records.retain(|addr, _| !old.contains(addr) || retained.contains(addr));
        self.order.retain(|addr| self.records.contains_key(addr));
        for path in ["font_path_ui","font_path_ui_mono","keyconfigstr"] {
            self.set_text(self.root,path,source.text(source.root,path).unwrap_or(""))?;
        }
        for path in ["gizmo_flag","app_flag"] {
            self.set_int(self.root,path,source.int(source.root,path).unwrap_or(0))?;
        }
        self.set_float(self.root,"ui_scale",source.float(source.root,"ui_scale").unwrap_or(1.0))?;
        let flags = (self.int(self.root,"uiflag").unwrap_or(0) & !TEMPLATE_UI)
            | (source.int(source.root,"uiflag").unwrap_or(0) & TEMPLATE_UI);
        self.set_int(self.root,"uiflag",flags)
    }

    fn reachable(&self, roots: impl IntoIterator<Item=u64>) -> Result<HashSet<u64>> {
        let mut seen = HashSet::new();
        let mut next = roots.into_iter().collect::<Vec<_>>();
        while let Some(addr) = next.pop() {
            if !self.records.contains_key(&addr) || !seen.insert(addr) { continue; }
            next.extend(self.record_pointers(addr)?.into_iter().map(|(_, val)| val));
        }
        Ok(seen)
    }

    fn record_pointers(&self, addr: u64) -> Result<Vec<(usize,u64)>> {
        let record = &self.records[&addr];
        let mut pointers = Vec::new();
        if record.header.sdna == 0 || record.header.count == 0 { return Ok(pointers); }
        let mut layout = Vec::new();
        crate::linker::pointers(&self.dna,record.header.sdna,0,&mut layout)?;
        let width = record.bytes.len()/record.header.count;
        for row in 0..record.header.count {
            for field in &layout {
                let offset = row*width + field.offset;
                let bytes = record.bytes.get(offset..offset+self.header.pointer_size)
                    .ok_or(Error::Invalid("truncated USER record pointer"))?;
                let mut value = [0;8];
                value[..bytes.len()].copy_from_slice(bytes);
                let value = u64::from_le_bytes(value);
                if value != 0 { pointers.push((offset,value)); }
            }
        }
        Ok(pointers)
    }

    pub fn unlink(&mut self, owner: u64, path: &str, addr: u64) -> Result<()> {
        if !self.list(owner,path).any(|id| id == addr) { return Err(Error::Invalid("USER list item not found")); }
        let prev = self.int(addr,"prev").ok_or(Error::Invalid("invalid USER list item"))?;
        let next = self.int(addr,"next").ok_or(Error::Invalid("invalid USER list item"))?;
        if prev == 0 { self.set_int(owner,&format!("{path}.first"),next)?; }
        else { self.set_int(prev as u64,"next",next)?; }
        if next == 0 { self.set_int(owner,&format!("{path}.last"),prev)?; }
        else { self.set_int(next as u64,"prev",prev)?; }
        let token_field = match path {
            "extension_repos" => Some("access_token"),
            "asset_libraries" => Some("auth_token"),
            _ => None,
        };
        let token = token_field.and_then(|field| {
            let token = self.int(addr, field)? as u64;
            self.records.get(&token).is_some_and(|record|record.header.code==DATA && record.header.sdna==0)
                .then_some(token)
        });
        self.records.remove(&addr);
        if let Some(token) = token { self.records.remove(&token); }
        self.order.retain(|&id|id!=addr && Some(id)!=token);
        Ok(())
    }
}
