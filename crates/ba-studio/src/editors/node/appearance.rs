use egui::{Color32, Painter, Pos2, Rect, Stroke, StrokeKind, vec2};
use std::{collections::HashMap, sync::LazyLock};

pub(super) const BODY: Color32 = Color32::from_gray(48);
pub(super) const NORMAL_OUTLINE: Color32 = Color32::from_rgba_premultiplied(38,38,38,38);
pub(super) const SELECTED: Color32 = Color32::from_rgb(237, 87, 0);
pub(super) const ACTIVE: Color32 = Color32::WHITE;
pub(super) const WIRE: Color32 = Color32::from_gray(26);
pub(super) const WIRE_INNER: Color32 = Color32::from_gray(141);
pub(super) const WIRE_SELECTED: Color32 = Color32::from_rgba_premultiplied(179,179,179,179);

pub(super) fn header(kind: &str, is_output: bool) -> Color32 {
    static CLASSES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
        let mut categories = HashMap::new();
        for entry in super::menu() {
            if entry.output.is_empty() {
                categories.entry(entry.id).or_insert_with(|| entry.path.split('/').next().unwrap_or_default().trim());
            }
        }
        categories
    });
    let color = match kind {
        "NodeFrame"=>[15,15,15],
        "NodeGroupInput"|"NodeGroupOutput"=>[29,29,29],
        "ShaderNodeMath"|"ShaderNodeVectorMath"|"FunctionNodeIntegerMath"|"FunctionNodeBooleanMath"|
        "CompositorNodeMath"|"TextureNodeMath"=>[36,98,131],
        "GeometryNodeSimulationInput"|"GeometryNodeSimulationOutput"=>[102,65,98],
        "GeometryNodeRepeatInput"|"GeometryNodeRepeatOutput"=>[118,81,47],
        "GeometryNodeForeachGeometryElementInput"|"GeometryNodeForeachGeometryElementOutput"=>[51,82,127],
        "GeometryNodeClosureInput"|"GeometryNodeClosureOutput"=>[125,125,58],
        "CompositorNodeOutputFile"=>[62,35,42],
        _ if is_output=>[62,35,42],
        _ if kind.ends_with("NodeGroup")=>[55,71,37],
        _ => match CLASSES.get(kind).copied().unwrap_or_default() {
            "Input"=>[130,53,76], "Output"=>[48,48,48],
            "Shader"=>[43,101,43], "Texture"|"Textures"=>[121,70,29],
            "Color"|"Color & Color Space"=>[110,110,35], "Vector"|"Rotation"=>[60,60,131],
            "Converter"|"Utilities"=>[36,98,131], "Filter"=>[65,43,81],
            "Matte"|"Keying"=>[90,56,56], "Distort"=>[62,90,91],
            "Script"=>[32,60,60], "Geometry"|"Mesh"|"Curve"|"Instances"|"Point"|"Volume"|"Grease Pencil"=>[30,112,92],
            "Attribute"=>[29,37,70], _=>[48,48,48],
        },
    };
    Color32::from_rgb(color[0],color[1],color[2])
}

pub(super) fn socket_color(kind:&str)->Color32 {
    let [r,g,b]=match kind {
        "VALUE"|"FLOAT"=>[161,161,161], "VECTOR"=>[99,99,199], "RGBA"=>[199,199,41],
        "SHADER"=>[99,199,99], "BOOLEAN"=>[204,166,214], "INT"=>[89,140,92], "STRING"=>[112,179,255],
        "OBJECT"=>[237,158,92], "IMAGE"=>[99,56,99], "GEOMETRY"=>[0,214,163], "COLLECTION"=>[245,245,245],
        "TEXTURE"=>[158,79,163], "MATERIAL"=>[235,117,130], "ROTATION"=>[166,99,199], "MENU"=>[102,102,102],
        "MATRIX"=>[184,51,133], "BUNDLE"=>[77,128,128], "CLOSURE"=>[125,125,59], "FONT"|"SOUND"=>[99,87,66],
        "SCENE"|"TEXT"|"MASK"=>[0,0,0], "INT_VECTOR"=>[92,120,156], _=>[128,128,128],
    };
    Color32::from_rgb(r,g,b)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SocketShape {Circle,Square,Diamond,CircleDot,SquareDot,DiamondDot,Line,Grid,List}

impl SocketShape {
    pub fn read(name:&str)->Self {
        match name {
            "SQUARE"=>Self::Square,"DIAMOND"=>Self::Diamond,"CIRCLE_DOT"=>Self::CircleDot,
            "SQUARE_DOT"=>Self::SquareDot,"DIAMOND_DOT"=>Self::DiamondDot,"LINE"=>Self::Line,
            "VOLUME_GRID"=>Self::Grid,"LIST"=>Self::List,_=>Self::Circle,
        }
    }

    pub fn draw(self,p:&Painter,at:Pos2,r:f32,span:f32,multi:bool,fill:Color32,outline:Color32) {
        let edge=Stroke::new(1.0,outline);
        let box_at=|w,h|Rect::from_center_size(at,vec2(w,h));
        if multi {
            p.rect(box_at(r*1.75,2.0*(r+span)),r,fill,edge,StrokeKind::Inside);
            return;
        }
        match self {
            Self::Circle|Self::CircleDot|Self::Grid|Self::List=>{p.circle(at,r,fill,edge);}
            Self::Square|Self::SquareDot=>{p.rect(box_at(r*1.7,r*1.7),1.0,fill,edge,StrokeKind::Inside);}
            Self::Diamond|Self::DiamondDot=>{
                let points=vec![at+vec2(-r,0.),at+vec2(0.,-r),at+vec2(r,0.),at+vec2(0.,r)];
                p.add(egui::Shape::convex_polygon(points,fill,edge));
            }
            Self::Line=>{p.line_segment([at-vec2(0.,r),at+vec2(0.,r)],Stroke::new(2.,fill));}
        }
        match self {
            Self::CircleDot|Self::SquareDot|Self::DiamondDot=>{p.circle_filled(at,r*0.27,outline);}
            Self::Grid=>for x in [-0.4,0.4] {for y in [-0.4,0.4] {
                p.rect_filled(Rect::from_center_size(at+vec2(x,y)*r,vec2(r*0.45,r*0.45)),0.0,outline);
            }},
            Self::List=>for y in [-0.4,0.0,0.4] {
                p.line_segment([at+vec2(-0.45,y)*r,at+vec2(0.45,y)*r],edge);
            },
            _=>{}
        }
    }
}

pub(super) fn chevron(p:&Painter,at:Pos2,r:f32,closed:bool,ink:Color32) {
    let points=if closed {vec![at+vec2(-r,-r),at+vec2(r,0.),at+vec2(-r,r)]}
        else {vec![at+vec2(-r,-r*0.5),at+vec2(0.,r*0.5),at+vec2(r,-r*0.5)]};
    p.line(points,Stroke::new(1.,ink));
}
