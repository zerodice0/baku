use super::{Key, NativeEngine, Result, ShimError};
use ba_blend::Blend;
use std::collections::HashMap;

/// An ID or one of its owned records. A serialized address by itself is not
/// an identity: a new file or a new record may reuse the same address.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Handle {
    pub(super) key: Key,
    pub(super) generation: u64,
    pub(super) row: Option<usize>,
}
impl Handle {
    pub fn old(self) -> u64 {
        self.key.old
    }

    pub fn owner(self) -> u64 {
        self.key.owner
    }

    /// Names an owned record (window, area, region, node) to a client within one document.
    /// Data-blocks use [`NativeEngine::id_session_uid`]. Fits exactly in a JavaScript number.
    pub fn token(self) -> u64 {
        const MASK: u64 = (1 << 52) - 1;
        ((self.key.old ^ (self.key.old >> 52)) & MASK) + 1
    }
}

/// Session identifiers belong to live ID handles, not to their serialized addresses.
#[derive(Default)]
pub(super) struct IdUids {
    by_uid: HashMap<u64, Handle>,
    by_handle: HashMap<Handle, u64>,
}

impl NativeEngine {
    pub fn id_session_uid(&self, handle: Handle) -> Result<u64> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if self.value(handle)?.field("id.name").is_none() {
            return Err(ShimError::rna_type("session_uid requires an ID data-block"));
        }
        let mut ids = self.doc.id_uids.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(&uid) = ids.by_handle.get(&handle) {
            return Ok(uid);
        }
        let uid = NEXT.fetch_add(1, Ordering::Relaxed);
        if uid >= 1 << 53 {
            return Err(ShimError::range("session identifier space exhausted"));
        }
        ids.by_handle.insert(handle, uid);
        ids.by_uid.insert(uid, handle);
        Ok(uid)
    }

    pub fn id_from_session_uid(&self, kind: Kind, uid: u64) -> Option<Handle> {
        let id = self.id_session_handle(uid)?;
        (self.kind(id).ok()? == kind).then_some(id)
    }

    pub(super) fn id_session_handle(&self, uid: u64) -> Option<Handle> {
        self.doc.id_uids.lock().unwrap_or_else(|error| error.into_inner()).by_uid.get(&uid).copied()
    }
}

macro_rules! kinds {
    ($($variant:ident => ($code:literal,$ty:literal)),+ $(,)?) => {
        #[derive(Debug,Clone,Copy,PartialEq,Eq,Hash)]
        #[repr(u16)]
        pub enum Kind { $($variant),+, Other }
        impl Kind {
            pub fn code(self)->&'static str { match self {$(Self::$variant=>$code,)+ Self::Other=>""}}
            pub fn sdna(self)->&'static str { match self {$(Self::$variant=>$ty,)+ Self::Other=>""}}
            pub fn from_id_code(code: &[u8])->Self {
                $(if !$code.is_empty() && code == $code.as_bytes() { return Self::$variant; })+
                Self::Other
            }
            pub fn from_type(ty:&str)->Self{
                match ty {
                    $($ty=>Self::$variant,)+
                    "Light"=>Self::Light,
                    "Action"=>Self::Action,
                    name if name.ends_with("ModifierData")=>Self::Modifier,
                    _=>Self::Other,
                }
            }
        }
    }
}
kinds! {
    Scene=>("SC","Scene"),
    Object=>("OB","Object"),
    Mesh=>("ME","Mesh"),
    Material=>("MA","Material"),
    ShaderNodeTree=>("NT","bNodeTree"),
    Camera=>("CA","Camera"),
    Light=>("LA","Lamp"),
    Collection=>("GR","Collection"),
    Armature=>("AR","bArmature"),
    Action=>("AC","bAction"),
    ActionSlot=>("","ActionSlot"),
    FCurve=>("","FCurve"),
    Modifier=>("","ModifierData"),
    Constraint=>("","bConstraint"),
    Image=>("IM","Image"),
    World=>("WO","World"),
    Text=>("TX","Text"),
    Font=>("VF","VFont"),
    Sound=>("SO","bSound"),
    MovieClip=>("MC","MovieClip"),
    Mask=>("MS","Mask"),
    Volume=>("VO","Volume"),
    CacheFile=>("CF","CacheFile"),
    Annotation=>("GD","bGPdata"),
    Brush=>("BR","Brush"),
    GreasePencil=>("GP","GreasePencil"),
    Lattice=>("LT","Lattice"),
    LightProbe=>("LP","LightProbe"),
    LineStyle=>("LS","FreestyleLineStyle"),
    MetaBall=>("MB","MetaBall"),
    PaintCurve=>("PC","PaintCurve"),
    Palette=>("PL","Palette"),
    ParticleSettings=>("PA","ParticleSettings"),
    Screen=>("SR","bScreen"),
    Speaker=>("SK","Speaker"),
    Texture=>("TE","Tex"),
    WindowManager=>("WM","wmWindowManager"),
    WorkSpace=>("WS","WorkSpace"),
    Curve=>("CU","Curve"),
    Curves=>("CV","Curves"),
    PointCloud=>("PT","PointCloud"),
    ShapeKey=>("KE","Key"),
    KeyBlock=>("","KeyBlock"),
    TimeMarker=>("","TimeMarker"),
    VertexGroup=>("","bDeformGroup"),
    SoftBody=>("","SoftBody"),
    ToolSettings=>("","ToolSettings"),
    IDProperty=>("","IDProperty"),
    Library=>("LI","Library"),
    Node=>("","bNode"),
    Socket=>("","bNodeSocket"),
    Bone=>("","Bone"),
}

/// Script-scoped encoded handles. The low 16 bits select the accessor kind;
/// the upper bits are dense table indices so no pointer is rounded via f64.
#[derive(Default)]
pub struct HandleTable {
    slots: Vec<(Handle, Kind)>,
    index: HashMap<Handle, usize>,
}
impl HandleTable {
    pub fn encode(&mut self, engine: &NativeEngine, h: Handle) -> Result<f64> {
        let kind = engine.kind(h)?;
        let index = *self.index.entry(h).or_insert_with(|| {
            self.slots.push((h, kind));
            self.slots.len()
        });
        let encoded = (index as u64) * 65536 + kind as u64;
        if encoded >= 1 << 53 {
            return Err(ShimError::range("handle table exhausted"));
        }
        Ok(encoded as f64)
    }
    pub fn decode(&self, engine: &NativeEngine, encoded: f64) -> Result<Handle> {
        if !encoded.is_finite()
            || encoded.fract() != 0.
            || !(65536.0..(1u64 << 53) as f64).contains(&encoded)
        {
            return Err(ShimError::invalid("invalid RNA handle"));
        }
        let n = encoded as u64;
        let &(handle, kind) = self
            .slots
            .get(((n >> 16) - 1) as usize)
            .filter(|(_, kind)| *kind as u16 == n as u16)
            .ok_or_else(|| ShimError::removed("unknown RNA handle"))?;
        if engine.kind(handle)? != kind {
            return Err(ShimError::removed("RNA type changed"));
        }
        Ok(handle)
    }
}

pub(super) fn default_id_name(code: &str) -> &'static str {
    match code {
        "SC" => "Scene",
        "OB" => "Object",
        "ME" => "Mesh",
        "MA" => "Material",
        "NT" => "NodeTree",
        "CA" => "Camera",
        "LA" => "Light",
        "GR" => "Collection",
        "AR" => "Armature",
        "AC" => "Action",
        "IM" => "Image",
        "WO" => "World",
        "TX" => "Text",
        "VF" => "Font",
        "VO" => "Volume",
        "CF" => "CacheFile",
        "CV" => "Curves",
        "PT" => "PointCloud",
        "KE" => "Key",
        "CU" => "Curve",
        "MB" => "Metaball",
        "LT" => "Lattice",
        "LI" => "Library",
        _ => "ID",
    }
}

pub(super) fn unique_name(file: &Blend<'_>, kind: Kind, name: &str) -> Result<String> {
    if name.contains('\0') || kind.code().is_empty() {
        return Err(ShimError::value("expected a named ID"));
    }
    let base = if name.is_empty() {
        default_id_name(kind.code())
    } else {
        name
    };
    let max = file
        .dna()
        .find("ID")
        .and_then(|i| file.dna().field(i, "name"))
        .map_or(63, |f| f.size.saturating_sub(3));
    let truncated = &base[..base.floor_char_boundary(max.min(base.len()))];
    file.unique_name(kind.code(), truncated, max)
        .ok_or_else(|| ShimError::range("no free datablock name"))
}
