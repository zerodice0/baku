use ba_blend::Blend;
use std::sync::LazyLock;

/// Essentials assets resaved in Blender 5.3.1. Import the original records to
/// preserve the authored settings, curves, packed textures and previews.
pub struct Essentials {
    pub slot: &'static str,
    pub rna: &'static str,
    pub path: &'static str,
    pub default: &'static str,
    pub mode: i64,
    pub file: LazyLock<Option<Blend<'static>>>,
}

macro_rules! essential {
    ($slot:literal,$rna:literal,$name:literal,$default:literal,$mode:literal) => {
        Essentials { slot:$slot, rna:$rna, path:concat!("brushes/essentials_brushes-",$name,".blend"),
            default:$default, mode:$mode, file:LazyLock::new(|| {
                Blend::parse(include_bytes!(concat!("brush_essentials/essentials_brushes-",$name,".blend"))).ok()
            }) }
    };
}

pub static ESSENTIALS: [Essentials;9] = [
    essential!("sculpt","sculpt","mesh_sculpt","Draw",2),
    essential!("vpaint","vertex_paint","mesh_vertex","Paint Hard",4),
    essential!("wpaint","weight_paint","mesh_weight","Add Weight",8),
    essential!("imapaint","image_paint","mesh_texture","Paint Hard",16),
    essential!("gp_paint","gpencil_paint","gp_draw","Pencil",256),
    essential!("gp_sculptpaint","gpencil_sculpt_paint","gp_sculpt","Smooth",512),
    essential!("gp_weightpaint","gpencil_weight_paint","gp_weight","Paint",1024),
    essential!("gp_vertexpaint","gpencil_vertex_paint","gp_vertex","Paint",2048),
    essential!("curves_sculpt","curves_sculpt","curve_sculpt","Comb",4096),
];
