//! Direct columns from a composed attribute's winning USDC default opinion.
use super::values;
use openusd::{
    ar::SharedBuffer,
    sdf::{PathMap, SpecType},
    usd::{Attribute, ResolveInfoSource, Stage},
    usdc::{CrateFile, version},
    vt::Value,
};
use std::borrow::Cow;

pub(super) struct CrateColumns {
    file: CrateFile,
    attributes: PathMap<usize>,
    root: String,
}

impl CrateColumns {
    pub(super) fn new(bytes: SharedBuffer, stage: &Stage) -> Option<Self> {
        // Avoid a second structure walk on files that have no sizable columns.
        if bytes.len() < 1 << 20 || !bytes.starts_with(b"PXR-USDC") {
            return None;
        }
        let file = CrateFile::open(bytes).ok()?;
        file.validate().ok()?;
        let attributes = file.specs.iter().filter(|s| s.spec_type == SpecType::Attribute)
            .map(|s| (file.paths[s.path_index].clone(), s.fieldset_index)).collect();
        Some(Self { file, attributes, root: stage.root_layer().identifier().to_owned() })
    }

    pub(super) fn field(&self, attribute: &Attribute) -> Option<usize> {
        // References can change the path and sublayers or samples can override a
        // root default. Let composition choose before reading any payload.
        let resolve = attribute.resolve_info_at(values::now()).ok()?;
        if resolve.source() != ResolveInfoSource::Default {
            return None;
        }
        let site = resolve.spec_site()?;
        if site.layer.identifier() != self.root {
            return None;
        }
        let &start = self.attributes.get(&site.path)?;
        self.file.fieldsets.get(start..)?.iter().copied().map_while(|i| i)
            .find(|&i| self.file.tokens[self.file.fields[i].token_index] == "default")
    }

    fn raw<T: bytemuck::Pod>(&self, field: usize, kind: u32) -> Option<&[T]> {
        let rep = self.file.fields.get(field)?.value_rep;
        if rep.ty().ok()? as u32 != kind || !rep.is_array() || rep.is_inlined() || rep.is_compressed() {
            return None;
        }
        if rep.payload() == 0 {
            return Some(&[]);
        }
        if !cfg!(target_endian = "little") {
            return None;
        }
        let file_version = self.file.version();
        let pos = usize::try_from(rep.payload()).ok()?;
        let mut data = self.file.bytes().get(pos..)?;
        if file_version < version(0, 5, 0) {
            data = data.get(4..)?; // legacy shape length
        }
        let count = if file_version < version(0, 7, 0) {
            u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize
        } else {
            usize::try_from(u64::from_le_bytes(data.get(..8)?.try_into().ok()?)).ok()?
        };
        let header = if file_version < version(0, 7, 0) { 4 } else { 8 };
        let payload = data.get(header..)?.get(..count.checked_mul(size_of::<T>())?)?;
        bytemuck::try_cast_slice(payload).ok()
    }

    pub(super) fn ints(&self, field: usize) -> Option<Cow<'_, [i32]>> {
        const INT: u32 = 3;
        if let Some(values) = self.raw::<i32>(field, INT) {
            return Some(Cow::Borrowed(values));
        }
        match self.file.value(self.file.fields.get(field)?.value_rep).ok()? {
            Value::IntVec(values) => Some(Cow::Owned(values)),
            _ => None,
        }
    }

    pub(super) fn vectors(&self, field: usize) -> Option<Vec<[f32; 3]>> {
        const VEC3F: u32 = 24;
        if let Some(values) = self.raw::<[f32; 3]>(field, VEC3F) {
            return Some(values.to_vec());
        }
        values::float3s(self.file.value(self.file.fields.get(field)?.value_rep).ok()?)
    }
}
