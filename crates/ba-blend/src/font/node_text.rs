use super::{Face, Faces, Layout, TextSettings, Value, is_builtin_font, layout, load_face, packed_font};
use std::{collections::HashMap, path::Path};

pub struct NodeGlyph {
    pub contours: Vec<Vec<GlyphPoint>>,
    pub advance: f32,
}

#[derive(Clone, Copy)]
pub struct GlyphPoint {
    pub handle_left: [f32; 2],
    pub position: [f32; 2],
    pub handle_right: [f32; 2],
    pub vector_left: bool,
    pub vector_right: bool,
}

pub struct GlyphPlacement {
    pub character: char,
    pub position: [f32; 2],
    pub line: i32,
    pub word: i32,
}

pub struct NodeTextLayout {
    pub glyphs: HashMap<char, NodeGlyph>,
    pub placements: Vec<GlyphPlacement>,
    pub remainder: String,
    pub size: f32,
}

#[derive(Clone, Copy)]
pub struct NodeTextSettings {
    pub size: f32,
    pub alignment: [i32; 2],
    pub spacing: [f32; 3],
    pub text_box: [f32; 2],
    pub overflow: i32,
}

/// Evaluate the node's temporary FONT curve, retaining one untransformed
/// spline outline for each character used by its instances.
pub fn node_text_layout(
    text: &str,
    font: Option<Value<'_>>,
    directory: Option<&Path>,
    external: bool,
    options: NodeTextSettings,
) -> Option<NodeTextLayout> {
    let face = match font {
        Some(font) if external || packed_font(font).is_some() => load_face(font, directory),
        Some(font) if is_builtin_font(font) => Face::builtin(),
        Some(_) => return None,
        None => Face::builtin(),
    };
    let faces = Faces(std::array::from_fn(|_| face.clone()));
    let text = text.split('\0').next().unwrap_or_default();
    let settings = TextSettings::from_node(text.chars().collect(), options);
    let placeholders = layout::placeholders(faces.primary_metrics());
    let layout = Layout::new(&settings, &faces, &placeholders, None);
    let mut placements = Vec::with_capacity(settings.text.len());
    let mut glyphs = HashMap::new();
    let mut remainder = String::new();
    for (i, &ch) in settings.text.iter().enumerate() {
        let pos = layout.chars[i];
        glyphs.entry(ch).or_insert_with(|| {
            if (ch as u32) < 32 {
                return NodeGlyph { contours: Vec::new(), advance: 0.0 };
            }
            let glyph = layout::character(&faces, 0, ch, &placeholders);
            let xy = |[x, y, _]: [f32; 3]| [x, y];
            NodeGlyph {
                advance: glyph.width,
                contours: glyph.contours.iter().filter(|contour| contour.len() >= 2).map(|contour| {
                    contour.iter().map(|b| GlyphPoint {
                        handle_left: xy(b.vec[0]),
                        position: xy(b.vec[1]),
                        handle_right: xy(b.vec[2]),
                        vector_left: b.h1 == 2,
                        vector_right: b.h2 == 2,
                    }).collect()
                }).collect(),
            }
        });
        placements.push(GlyphPlacement {
            character: ch,
            position: layout.position(i),
            line: pos.line as i32,
            word: pos.wordnr as i32,
        });
        // Blender includes the first overflow marker in the output instances.
        if settings.overflow == layout::OVERFLOW_TRUNCATE && pos.overflow {
            remainder.extend(&settings.text[i + 1..]);
            break;
        }
    }
    Some(NodeTextLayout { glyphs, placements, remainder, size: layout.font_size })
}
