use super::*;
use std::ops::Range;

/// A resolved RNA column owns its payload, not a borrow into the mutable SDNA
/// tables. Writes copy each touched page at most once before publication.
pub struct MeshFloatColumn {
    requester: Handle,
    mesh: Handle,
    plan: TargetPlan,
    payload: BlockPayload,
    changed: Option<Range<usize>>,
    validated: bool,
}

impl NativeEngine {
    pub fn resolve_mesh_float_column(
        &self, mesh: Handle, collection: &str, field: &str, width: usize,
    ) -> Result<Option<MeshFloatColumn>> {
        let requester = mesh;
        let (data, _) = self.mesh_and_object(requester)?;
        let mesh = self.handle(Key::id(data.old()))?;
        let plan = resolve_write_target(data, collection, field)?;
        let Location::Existing { old, offset: 0, stride, .. } = plan.location else { return Ok(None) };
        if plan.single || plan.width != width || stride != width * 4 || !matches!(plan.encoding, Encoding::F32)
            || !data.file().local_block_meta(data.old(), old).is_some_and(|meta| meta.sdna == 0)
        {
            return Ok(None);
        }
        let payload = data.file().shared_local_payload(data.old(), old)
            .filter(|payload| plan.count <= payload.len() / stride)
            .ok_or_else(|| ShimError::invalid("invalid float attribute payload"))?;
        Ok(Some(MeshFloatColumn { requester, mesh, plan, payload, changed: None, validated: false }))
    }
}

impl MeshFloatColumn {
    fn scalar_offset(&self, row: usize, component: usize) -> Result<usize> {
        check_mesh_row(row, self.plan.count)?;
        if component >= self.plan.width {
            return Err(ShimError::range("attribute component out of range"));
        }
        Ok((row * self.plan.width + component) * 4)
    }

    pub fn read(&self, row: usize, component: usize) -> Result<f32> {
        let mut bytes = [0; 4];
        self.payload.read_at(self.scalar_offset(row, component)?, &mut bytes)
            .ok_or_else(|| ShimError::invalid("invalid float attribute row"))?;
        Ok(draw_f32(self.plan.endian, &bytes, 0))
    }

    pub fn read_vector(&self, row: usize) -> Result<[f32; 3]> {
        let mut bytes = [0; 12];
        let end = self.scalar_offset(row, 2)? + 4;
        self.payload.read_at(end - 12, &mut bytes)
            .ok_or_else(|| ShimError::invalid("invalid float attribute row"))?;
        Ok(std::array::from_fn(|component| draw_f32(self.plan.endian, &bytes, component * 4)))
    }

    pub fn write(&mut self, engine: &NativeEngine, path: (&str, &str), row: usize, component: usize, value: f32) -> Result<()> {
        if !self.validated {
            engine.writable(self.requester)?;
            if self.mesh != self.requester { engine.writable(self.mesh)?; }
            let (collection, field) = path;
            engine.check_driven(self.requester, &format!("{collection}.{field}"))?;
            self.validated = true;
        }
        if self.read(row, component)?.to_bits() == value.to_bits() {
            return Ok(());
        }
        let bytes = match self.plan.endian {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        };
        self.payload.write_at(self.scalar_offset(row, component)?, &bytes)
            .ok_or_else(|| ShimError::invalid("invalid float attribute row"))?;
        let changed = self.changed.get_or_insert(row..row + 1);
        changed.start = changed.start.min(row);
        changed.end = changed.end.max(row + 1);
        Ok(())
    }

    pub fn changed(&self) -> bool { self.changed.is_some() }

    pub fn publish(self, engine: &mut NativeEngine) -> Result<()> {
        let Some(changed) = self.changed else { return Ok(()) };
        let Location::Existing { old, attr, .. } = self.plan.location else { unreachable!() };
        let owner = self.mesh.old();
        engine.edit(|edit| {
            edit.set_shared_data(Key::data(owner, old), self.payload)?;
            if let Some(kind) = attr.and_then(|target| target.kind) {
                edit.note_mesh_row(owner, kind, changed);
            }
            if let Some(attr) = attr.filter(|target| target.storage_type == 0) {
                clear_array_sharing(edit, owner, attr.data_ptr)?;
            }
            Ok(())
        })
    }
}
