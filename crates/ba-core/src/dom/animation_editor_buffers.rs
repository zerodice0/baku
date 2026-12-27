use super::*;
use crate::dom::edit::write_uint;

struct RecordCopy {
    bytes: Vec<u8>,
    ty: String,
    ptr_width: usize,
    endian: ba_blend::Endian,
}

impl RecordCopy {
    fn new(v: Value<'_>) -> Self {
        let header = v.header();
        Self { bytes: v.bytes().to_vec(), ty: v.ty().to_owned(), ptr_width: header.pointer_size, endian: header.endian }
    }

    fn write(&self, e: &mut Edit<'_>, key: Key) -> Result<()> {
        let h = e.file.header();
        if h.pointer_size != self.ptr_width || h.endian != self.endian || e.bytes(key)?.len() != self.bytes.len() {
            return Err(ShimError::unsupported("incompatible animation clipboard record layout"));
        }
        e.bytes_mut(key)?.copy_from_slice(&self.bytes);
        Ok(())
    }

    fn allocate(&self, e: &mut Edit<'_>, owner: u64) -> Result<Key> {
        let key = e.add(owner, &self.ty, 1)?;
        self.write(e, key)?;
        Ok(key)
    }
}

pub(in crate::dom) struct ModifierCopy {
    main: RecordCopy,
    data: Option<RecordCopy>,
    child: Option<(&'static str, Vec<u8>, usize)>,
    flag: i64,
}

impl ModifierCopy {
    fn read(v: Value<'_>) -> Self {
        let data = v.follow("data");
        let child = data.and_then(|data| match data.ty() {
            "FMod_Generator" => Some(("coefficients", data.data("coefficients")?.to_vec(), data.int("arraysize").max(0) as usize)),
            "FMod_Envelope" => Some(("data", data.data("data")?.to_vec(), data.int("totvert").max(0) as usize)),
            _ => None,
        });
        Self { main: RecordCopy::new(v), data: data.map(RecordCopy::new), child, flag: v.int("flag") }
    }

    fn append(&self, e: &mut Edit<'_>, parent: Key, curve: bool, clear_active: bool) -> Result<()> {
        let key = self.main.allocate(e, parent.owner)?;
        e.ptr(key, "next", 0)?;
        e.ptr(key, "prev", 0)?;
        e.ptr(key, "curve", if curve { parent.old } else { 0 })?;
        let data = if let Some(copy) = &self.data {
            let data = copy.allocate(e, parent.owner)?;
            if let Some((field, bytes, count)) = &self.child {
                let child = if *field == "data" {
                    let child = e.add(parent.owner, "FCM_EnvelopeData", *count)?;
                    let payload = e.bytes_mut(child)?;
                    if bytes.len() != payload.len() { return Err(ShimError::invalid("invalid envelope clipboard data")); }
                    payload.copy_from_slice(bytes);
                    child
                } else { e.raw(parent.owner, bytes)? };
                e.ptr(data, field, child.old)?;
            } else if copy.ty == "FMod_Generator" || copy.ty == "FMod_Envelope" {
                e.ptr(data, if copy.ty == "FMod_Generator" { "coefficients" } else { "data" }, 0)?;
            }
            data.old
        } else { 0 };
        e.ptr(key, "data", data)?;
        if clear_active {
            let mut flags = self.flag & !(1 << 2);
            if matches!(e.value(key)?.int("type"), 4 | 10) {
                let first = e.value(parent)?.ptr("modifiers.first") == 0;
                flags = (flags & !1) | i64::from(!first);
            }
            e.int(key, "flag", flags)?;
        }
        e.push(parent, "modifiers", key)
    }
}

struct VariableTarget {
    id: u64,
    id_offset: usize,
    path_offset: usize,
    path: Option<Vec<u8>>,
}

pub(in crate::dom) struct VariableCopy {
    record: RecordCopy,
    targets: Vec<VariableTarget>,
}

impl VariableCopy {
    fn read(v: Value<'_>) -> Self {
        let targets = v.field("targets").into_iter().flat_map(|a| (0..8).filter_map(move |i| a.at(i)))
            .filter_map(|target| Some(VariableTarget {
                id: target.ptr("id"),
                id_offset: target.field("id")?.offset().checked_sub(v.offset())?,
                path_offset: target.field("rna_path")?.offset().checked_sub(v.offset())?,
                path: target.data("rna_path").map(<[u8]>::to_vec),
            })).collect();
        Self { record: RecordCopy::new(v), targets }
    }

    fn append(&self, e: &mut Edit<'_>, driver: Key) -> Result<()> {
        let key = self.record.allocate(e, driver.owner)?;
        e.ptr(key, "next", 0)?;
        e.ptr(key, "prev", 0)?;
        let header = e.file.header();
        for target in &self.targets {
            let id = if e.file.id_block_meta(target.id).is_some() { target.id } else { 0 };
            let path = match &target.path { Some(path) => e.raw(driver.owner, path)?.old, None => 0 };
            let bytes = e.bytes_mut(key)?;
            for (offset, old) in [(target.id_offset, id), (target.path_offset, path)] {
                let dst = bytes.get_mut(offset..offset + header.pointer_size).ok_or_else(|| ShimError::invalid("invalid driver target pointer offset"))?;
                write_uint(header.endian, dst, old)?;
            }
        }
        e.push(driver, "variables", key)
    }
}

pub(in crate::dom) struct DriverCopy {
    driver: RecordCopy,
    variables: Vec<VariableCopy>,
    modifiers: Vec<ModifierCopy>,
    keys: Option<(&'static str, &'static str, Vec<u8>)>,
    count: usize,
    extend: i64,
}

pub(in crate::dom) struct DriverReference {
    owner: Handle,
    path: String,
    name: String,
}

impl DriverReference {
    fn variable(&self, e: &mut NativeEngine, curve: Handle) -> Result<Handle> {
        let existing=e.driver_variables(curve)?;
        let exact=e.value(self.owner).is_ok().then_some(self.owner);
        let v=if existing.iter().any(|&id|e.value(id).is_ok_and(|v|v.string("name")==self.name)) {
            e.driver_variable_new(curve)?
        }else{e.driver_variable_add(curve,&self.name)?};
        e.driver_set_target(v,0,exact,&self.path)?;
        Ok(v)
    }
}

impl NativeEngine {
    pub fn editor_copy_modifiers(&mut self, parents: &[Handle]) -> Result<bool> {
        let mut rows = Vec::new();
        for &parent in parents { rows.extend(self.value(parent)?.list("modifiers").map(ModifierCopy::read)); }
        let nonempty = !rows.is_empty();
        self.editor_clipboard.anim_modifiers = nonempty.then(|| std::sync::Arc::new(rows));
        Ok(nonempty)
    }

    pub fn editor_paste_modifiers(&mut self, parents: &[Handle], replace: bool) -> Result<bool> {
        let Some(rows) = self.editor_clipboard.anim_modifiers.clone() else { return Ok(false); };
        let mut cycles = Vec::new();
        for &parent in parents {
            let raw = self.value(parent)?;
            if raw.ty() == "FCurve" { cycles.push((parent, cycle_kind(raw))); }
        }
        self.edit(|e| {
            for &parent in parents {
                let raw = e.value(parent.key)?;
                let curve = raw.ty() == "FCurve";
                if replace {
                    let previous = records(raw, "modifiers");
                    for old in previous {
                        let key = Key::data(parent.owner(), old);
                        e.unlink(parent.key, "modifiers", key)?;
                        delete_modifier(e, key)?;
                    }
                }
                for row in rows.iter() { row.append(e, parent.key, curve, true)?; }
            }
            Ok(())
        })?;
        // Pasted modifiers are readable once the edit above has been applied.
        self.edit(|e| {
            for (parent, cycle) in cycles {
                if cycle_kind(e.value(parent.key)?) != cycle {
                    recalculate_editor_handles(e, parent.key)?;
                }
            }
            Ok(!parents.is_empty())
        })
    }

    pub fn editor_copy_driver_variables(&mut self, curve: Handle) -> Result<bool> {
        let Some(driver) = self.value(curve)?.follow("driver") else { return Ok(false); };
        let variables: Vec<_> = driver.list("variables").map(VariableCopy::read).collect();
        if variables.is_empty() { return Ok(false); }
        self.editor_clipboard.driver_variables = Some(std::sync::Arc::new(variables));
        self.editor_clipboard.driver_variables_reference = None;
        Ok(true)
    }

    pub fn editor_paste_driver_variables(&mut self, curve: Handle, replace: bool) -> Result<bool> {
        if let Some(source)=self.editor_clipboard.driver_variables_reference.clone() {
            if replace {
                for variable in self.driver_variables(curve)? { self.driver_variable_remove(variable)?; }
            }
            source.variable(self,curve)?;
            return Ok(true);
        }
        let Some(variables) = self.editor_clipboard.driver_variables.clone() else { return Ok(false); };
        let Some(driver) = self.value(curve)?.follow("driver") else { return Ok(false); };
        let key = Key::data(curve.owner(), driver.old());
        self.writable(curve)?;
        if replace {
            for variable in self.driver_variables(curve)? { self.driver_variable_remove(variable)?; }
        }
        self.edit(|e| {
            for variable in variables.iter() { variable.append(e, key)?; }
            let flags = e.value(key)?.int("flag");
            e.int(key, "flag", flags | (1 << 3) | (1 << 4))
        })?;
        Ok(true)
    }

    pub fn editor_copy_driver_reference(&mut self, owner:Handle, path:String, property:&str) -> Result<()> {
        self.value(owner)?;
        let name=property.bytes().take(63).enumerate().map(|(i,b)|
            if b.is_ascii_alphabetic()||i>0&&b.is_ascii_digit() {char::from(b)}else{'_'}).collect();
        let source=std::sync::Arc::new(DriverReference {owner,path,name});
        let clip=&mut self.editor_clipboard;
        clip.driver=None;
        clip.driver_variables=None;
        clip.driver_reference=Some(source.clone());
        clip.driver_variables_reference=Some(source);
        Ok(())
    }

    fn read_driver_copy(&self,curve:Handle)->Result<Option<DriverCopy>> {
        let raw=self.value(curve)?;
        let Some(driver)=raw.follow("driver") else {return Ok(None);};
        let keys=[("bezt","BezTriple"),("fpt","FPoint")].into_iter().find_map(|(field,ty)|Some((field,ty,raw.data(field)?.to_vec())));
        Ok(Some(DriverCopy {
            driver:RecordCopy::new(driver),variables:driver.list("variables").map(VariableCopy::read).collect(),
            modifiers:raw.list("modifiers").map(ModifierCopy::read).collect(),keys,
            count:raw.int("totvert").max(0) as usize,extend:raw.int("extend"),
        }))
    }

    /// Copy to other properties without replacing either session clipboard.
    pub fn editor_copy_driver_targets(&mut self,curve:Handle,targets:&[(Handle,&str,i32,Option<Handle>)])->Result<bool> {
        let Some(copy)=self.read_driver_copy(curve)? else {return Ok(false);};
        for &(pointer,path,index,existing) in targets {
            self.apply_driver_copy(&copy,pointer,path,index,existing)?;
        }
        Ok(!targets.is_empty())
    }

    pub fn editor_copy_driver(&mut self, curve: Handle) -> Result<bool> {
        let Some(copy)=self.read_driver_copy(curve)? else {return Ok(false);};
        self.editor_clipboard.driver=Some(std::sync::Arc::new(copy));
        self.editor_clipboard.driver_reference=None;
        Ok(true)
    }

    pub fn editor_paste_driver(&mut self, pointer: Handle, path: &str, index: i32, existing: Option<Handle>) -> Result<bool> {
        if let Some(source)=self.editor_clipboard.driver_reference.clone() {
            if let Some(old)=existing {self.fcurve_remove_disposable(old)?;}
            let Some(curve)=self.driver_add(pointer,path,index.max(0))?.into_iter().next() else {return Ok(false);};
            let variable=source.variable(self,curve)?;
            let name=self.value(variable)?.string("name").to_owned();
            self.driver_store_expression(curve,&name)?;
            self.fcurve_editor_insert(curve,0.,0.,0)?;
            self.fcurve_editor_insert(curve,1.,1.,0)?;
            self.editor_animation_set_bits(curve,"flag",3,true)?;
            self.set_json(curve,"extrapolation",json!("LINEAR"))?;
            return Ok(true);
        }
        let Some(clip) = self.editor_clipboard.driver.clone() else { return Ok(false); };
        self.apply_driver_copy(&clip,pointer,path,index,existing)
    }

    fn apply_driver_copy(&mut self,clip:&DriverCopy,pointer:Handle,path:&str,index:i32,existing:Option<Handle>)->Result<bool> {
        if let Some(old) = existing { self.fcurve_remove_disposable(old)?; }
        let Some(curve) = self.driver_add(pointer, path, index.max(0))?.into_iter().next() else { return Ok(false); };
        let channel = Key::data(curve.owner(), self.value(curve)?.ptr("driver"));
        self.edit(|e| {
            clip.driver.write(e, channel)?;
            for field in ["variables.first", "variables.last", "expr_comp", "expr_simple"] {
                e.ptr(channel, field, 0)?;
            }
            for variable in &clip.variables { variable.append(e, channel)?; }
            for modifier in &clip.modifiers { modifier.append(e, curve.key, true, false)?; }
            if let Some((field, ty, bytes)) = &clip.keys {
                let key = e.add(curve.owner(), ty, clip.count)?;
                let payload = e.bytes_mut(key)?;
                if bytes.len() != payload.len() { return Err(ShimError::invalid("invalid driver clipboard key layout")); }
                payload.copy_from_slice(bytes);
                e.ptr(curve.key, field, key.old)?;
            }
            e.int(curve.key, "flag", 3)?;
            e.int(curve.key, "active_keyframe_index", -1)?;
            e.int(curve.key, "totvert", clip.count as i64)?;
            e.int(curve.key, "extend", clip.extend)
        })?;
        Ok(true)
    }
}
