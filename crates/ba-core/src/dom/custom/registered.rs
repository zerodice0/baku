//! Registered RNA properties use the system tree, with property groups stored
//! inline in an IDP_IDPARRAY and material links stored as owning ID pointers.

use super::{
    Edit, Handle, IDP_GROUP, IDP_ID, IDP_IDPARRAY, IDP_INT, IDP_STRING, JsonValue, Key,
    Layout, MAX_NESTING, NativeEngine, Result, ShimError, clear_property, depth_error,
    field_span, find_child_edit, prop_to_json, read_only_find_child, validate_key,
};

const IDP_FLAG_STATIC_TYPE: i64 = 1 << 4;

pub type RegisteredFields<'a> = Vec<(&'a str, RegisteredProperty<'a>)>;

pub enum RegisteredProperty<'a> {
    Int(i32),
    Text(&'a str),
    Id(Option<Handle>),
    Group(RegisteredFields<'a>),
    Collection(Vec<RegisteredFields<'a>>),
}

struct Writer<'a, 'b> {
    edit: &'a mut Edit<'b>,
    owner: u64,
    layout: Layout,
    flag_offset: usize,
    group_last_offset: usize,
}

impl Writer<'_, '_> {
    fn fields(&mut self, fields: &RegisteredFields<'_>, depth: usize) -> Result<(u64, u64)> {
        if depth > MAX_NESTING {
            return Err(depth_error());
        }
        let mut first = 0;
        let mut last = 0;
        for (name, value) in fields {
            let child = self.edit.add(self.owner, "IDProperty", 1)?;
            self.property(child, name, value, depth)?;
            if last == 0 {
                first = child.old;
            } else {
                self.edit.ptr(Key::data(self.owner, last), "next", child.old)?;
                self.edit.ptr(child, "prev", last)?;
            }
            last = child.old;
        }
        Ok((first, last))
    }

    fn property(
        &mut self, key: Key, name: &str, value: &RegisteredProperty<'_>, depth: usize,
    ) -> Result<()> {
        use RegisteredProperty::*;
        validate_key(name)?;
        self.edit.string(key, "name", name)?;
        let (kind, flag) = match value {
            Int(value) => {
                self.edit.int(key, "data.val", i64::from(*value))?;
                (IDP_INT, IDP_FLAG_STATIC_TYPE)
            }
            Text(text) => {
                if text.contains('\0') {
                    return Err(ShimError::value("registered property contains a NUL byte"));
                }
                let raw = self.edit.c_string(self.owner, text)?;
                self.edit.ptr(key, "data.pointer", raw.old)?;
                self.edit.int(key, "len", (text.len() + 1) as i64)?;
                self.edit.int(key, "totallen", (text.len() + 1) as i64)?;
                (IDP_STRING, IDP_FLAG_STATIC_TYPE)
            }
            Id(id) => {
                if let Some(id) = id {
                    let target = Key::id(id.old());
                    let users = self.edit.value(target)?.int("id.us");
                    self.edit.ptr(key, "data.pointer", target.old)?;
                    self.edit.int(target, "id.us", users + 1)?;
                }
                (IDP_ID, IDP_FLAG_STATIC_TYPE)
            }
            Group(fields) => {
                let (first, last) = self.fields(fields, depth + 1)?;
                self.edit.ptr(key, "data.group.first", first)?;
                self.edit.ptr(key, "data.group.last", last)?;
                self.edit.int(key, "len", fields.len() as i64)?;
                (IDP_GROUP, IDP_FLAG_STATIC_TYPE)
            }
            Collection(rows) => {
                if !rows.is_empty() {
                    let array = self.edit.add(self.owner, "IDProperty", rows.len())?;
                    for (index, fields) in rows.iter().enumerate() {
                        let (first, last) = self.fields(fields, depth + 1)?;
                        let start = index * self.layout.elem_size;
                        let bytes = self.edit.bytes_mut(array)?;
                        let row = &mut bytes[start..start + self.layout.elem_size];
                        row[self.layout.type_off] = IDP_GROUP;
                        row[self.flag_offset..][..2]
                            .copy_from_slice(&(IDP_FLAG_STATIC_TYPE as i16).to_le_bytes());
                        row[self.layout.group_first_off..][..8].copy_from_slice(&first.to_le_bytes());
                        row[self.group_last_offset..][..8].copy_from_slice(&last.to_le_bytes());
                        let n = i32::try_from(fields.len())
                            .map_err(|_| ShimError::range("too many registered group fields"))?;
                        row[self.layout.len_off..][..4].copy_from_slice(&n.to_le_bytes());
                    }
                    self.edit.ptr(key, "data.pointer", array.old)?;
                }
                self.edit.int(key, "len", rows.len() as i64)?;
                self.edit.int(key, "totallen", rows.len() as i64)?;
                (IDP_IDPARRAY, 0)
            }
        };
        self.edit.int(key, "type", i64::from(kind))?;
        self.edit.int(key, "flag", flag)
    }
}

pub enum ListEntryEdit {
    Insert(usize),
    Remove(usize),
    Move {from:usize,to:usize},
}

impl NativeEngine {
    pub fn ui_list_property_len(&self,handle:Handle,name:&str)->Result<Option<usize>> {
        Ok(self.ui_list_property(handle,name)?.map(|p|p.int("len").max(0) as usize))
    }

    fn ui_list_member(&self,handle:Handle,name:&str,ty:u8)->Result<Option<ba_blend::Value<'_>>> {
        let raw=self.value(handle)?;
        if raw.ty()=="IDProperty"&&raw.int("type")==i64::from(IDP_GROUP) {
            return Ok(read_only_find_child(raw,name)?.filter(|p|p.int("type")==i64::from(ty)));
        }
        for field in ["id.system_properties","system_properties","system_idproperties","id.properties","prop"] {
            if let Some(group)=raw.follow(field)
                &&let Some(prop)=read_only_find_child(group,name)?.filter(|p|p.int("type")==i64::from(ty))
            {
                return Ok(Some(prop));
            }
        }
        Ok(None)
    }

    fn ui_list_property(&self,handle:Handle,name:&str)->Result<Option<ba_blend::Value<'_>>> {
        self.ui_list_member(handle,name,IDP_IDPARRAY)
    }

    pub fn ui_list_group(&self,handle:Handle,name:&str)->Result<Option<Handle>> {
        self.ui_list_member(handle,name,IDP_GROUP)?
            .map(|group|self.handle(Key::data(handle.owner(),group.old()))).transpose()
    }

    pub fn ui_list_group_index(&self,group:Handle,name:&str)->Result<Option<i64>> {
        if self.value(group)?.ty()!="IDProperty" {return Ok(None);}
        Ok(self.ui_list_member(group,name,IDP_INT)?.map(|row|row.int("data.val")))
    }

    pub fn ui_list_set_group_index(&mut self,group:Handle,name:&str,index:i64)->Result<()> {
        self.writable(group)?;
        let row=self.ui_list_member(group,name,IDP_INT)?.ok_or_else(||ShimError::missing("UI list active index"))?;
        let key=Key::data(group.owner(),row.old());
        self.edit(|e|e.int(key,"data.val",index))
    }

    pub fn ui_list_edit_property(&mut self,handle:Handle,name:&str,op:ListEntryEdit,initialize:bool)->Result<()> {
        use super::{free_meta, read_meta_at};
        self.writable(handle)?;
        self.transaction(|engine| {
            if engine.ui_list_property(handle,name)?.is_none() {
                if !initialize || !matches!(op,ListEntryEdit::Insert(0)) {return Err(ShimError::missing("UI list collection"));}
                let raw=engine.value(handle)?;
                let nested=raw.ty()=="IDProperty"&&raw.int("type")==i64::from(IDP_GROUP);
                let first=RegisteredProperty::Collection(vec![Vec::new()]);
                if !nested&&raw.field("id.system_properties").is_some() {
                    if let Some(root)=raw.follow("id.system_properties")
                        &&read_only_find_child(root,name)?.is_some()
                    {
                        return Err(ShimError::rna_type("UI list path does not name a collection"));
                    }
                    return engine.system_idprops_set(handle,&[(name,first)]);
                }
                let group=if nested {raw}
                    else if let Some(group)=super::system_property_path(raw).and_then(|path|raw.follow(path)) {group}
                    else {return Err(ShimError::missing("UI list collection owner"));};
                if read_only_find_child(group,name)?.is_some() {
                    return Err(ShimError::rna_type("UI list path does not name a collection"));
                }
                let owner=handle.owner();
                let parent=Key::data(owner,group.old());
                let len=group.int("len");
                return engine.edit(|edit|{
                    let layout=Layout::load(edit.file.dna())?;
                    let (flag_offset,_)=field_span(edit.file.dna(),"IDProperty","flag")?;
                    let (group_last_offset,_)=field_span(edit.file.dna(),"IDProperty","data.group.last")?;
                    let row=edit.add(owner,"IDProperty",1)?;
                    Writer {edit,owner,layout,flag_offset,group_last_offset}.property(row,name,&first,0)?;
                    edit.push(parent,"data.group",row)?;
                    edit.int(parent,"len",len+1)
                });
            }
            let source=engine.ui_list_property(handle,name)?.ok_or_else(||ShimError::missing("UI list collection"))?;
            let owner=handle.owner();
            let prop=Key::data(owner,source.old());
            let old_array=source.ptr("data.pointer");
            let len=source.int("len").max(0) as usize;
            let (new_len,from,to)= match op {
                ListEntryEdit::Insert(at) if at<=len=>(len.checked_add(1).ok_or_else(||ShimError::range("UI list length"))?,None,at),
                ListEntryEdit::Remove(at) if at<len=>(len-1,Some(at),usize::MAX),
                ListEntryEdit::Move {from,to} if from<len&&to<len=>{
                    if from==to {return Ok(());}
                    (len,Some(from),to)
                }
                _=>return Err(ShimError::range("UI list index")),
            };
            let len_i32=i32::try_from(new_len).map_err(|_|ShimError::range("UI list length"))?;
            let layout=Layout::load(engine.document().dna())?;
            let header=engine.document().header();
            let data_key=Key::data(owner,old_array);
            engine.edit(|e|{
                if let ListEntryEdit::Move {from,to}=op {
                    let bytes=e.bytes_mut(data_key)?;
                    let lo=from.min(to)*layout.elem_size;
                    let hi=(from.max(to)+1)*layout.elem_size;
                    let rows=bytes.get_mut(lo..hi).ok_or_else(||ShimError::invalid("truncated UI list array"))?;
                    if from<to {rows.rotate_left(layout.elem_size);}else{rows.rotate_right(layout.elem_size);}
                    return Ok(());
                }
                let deleted=matches!(op,ListEntryEdit::Remove(_));
                let bytes=if len==0 {Vec::new()}else{e.bytes(data_key)?.to_vec()};
                let row=|i|bytes.get(i*layout.elem_size..(i+1)*layout.elem_size)
                    .ok_or_else(||ShimError::invalid("truncated UI list array"));
                if deleted {
                    let from=from.expect("removed row");
                    let meta=read_meta_at(&bytes,&layout,header,from*layout.elem_size)?;
                    free_meta(e,&layout,header,owner,row(from)?,&meta,true,1)?;
                }
                let next=if new_len==0 {0}else{
                    let next=e.add(owner,"IDProperty",new_len)?;
                    let (flag_offset,_)=field_span(e.file.dna(),"IDProperty","flag")?;
                    let mut remaining=(0..len).filter(|i|Some(*i)!=from);
                    let out=e.bytes_mut(next)?;
                    for (i,dest) in out.chunks_exact_mut(layout.elem_size).enumerate() {
                        if i==to {
                            if let Some(from)=from {dest.copy_from_slice(row(from)?);}
                            else{
                                dest[layout.type_off]=IDP_GROUP;
                                dest[flag_offset..][..2].copy_from_slice(
                                    &match header.endian {
                                        ba_blend::Endian::Little=>(IDP_FLAG_STATIC_TYPE as i16).to_le_bytes(),
                                        ba_blend::Endian::Big=>(IDP_FLAG_STATIC_TYPE as i16).to_be_bytes(),
                                    });
                            }
                        }else if let Some(i)=remaining.next() {dest.copy_from_slice(row(i)?);}
                    }
                    next.old
                };
                e.ptr(prop,"data.pointer",next)?;
                e.int(prop,"len",i64::from(len_i32))?;
                e.int(prop,"totallen",i64::from(len_i32))?;
                if old_array!=0 {e.delete(data_key)?;}
                Ok(())
            })
        })
    }
}

impl NativeEngine {
    /// Read a registered property without exposing it as a user custom property.
    pub fn system_idprop_get(&self, handle: Handle, key: &str) -> Result<Option<JsonValue>> {
        let Some(root) = self.value(handle)?.follow("id.system_properties") else {
            return Ok(None);
        };
        read_only_find_child(root, key)?.map(|prop| prop_to_json(prop, 0)).transpose()
    }

    /// Set properties owned by RNA or an add-on, preserving other registered settings.
    pub fn system_idprops_set(&mut self, handle: Handle, fields: &[(&str, RegisteredProperty<'_>)]) -> Result<()> {
        self.writable(handle)?;
        let id = handle.key;
        let owner = handle.owner();
        self.edit(|edit| {
            let layout = Layout::load(edit.file.dna())?;
            let header = edit.file.header();
            let (flag_offset, _) = field_span(edit.file.dna(), "IDProperty", "flag")?;
            let (group_last_offset, _) = field_span(edit.file.dna(), "IDProperty", "data.group.last")?;
            let existing = edit.value(id)?.follow("id.system_properties");
            let (root, mut len) = if let Some(root) = existing {
                if root.int("type") != i64::from(IDP_GROUP) {
                    return Err(ShimError::invalid("system properties root is not a group"));
                }
                (Key::data(owner, root.old()), root.int("len"))
            } else {
                let root = edit.add(owner, "IDProperty", 1)?;
                edit.string(root, "name", "system_properties")?;
                edit.int(root, "type", i64::from(IDP_GROUP))?;
                edit.int(root, "flag", IDP_FLAG_STATIC_TYPE)?;
                edit.ptr(id, "id.system_properties", root.old)?;
                (root, 0)
            };
            let mut writer = Writer { edit, owner, layout, flag_offset, group_last_offset };
            for (name, value) in fields {
                if let Some(key) = find_child_edit(writer.edit, &layout, header, owner, root, name)? {
                    clear_property(writer.edit, &layout, header, owner, key)?;
                    writer.property(key, name, value, 0)?;
                } else {
                    let key = writer.edit.add(owner, "IDProperty", 1)?;
                    writer.property(key, name, value, 0)?;
                    writer.edit.push(root, "data.group", key)?;
                    len += 1;
                }
            }
            writer.edit.int(root, "len", len)
        })
    }
}
