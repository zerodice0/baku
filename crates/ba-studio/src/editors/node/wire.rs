use crate::canvas::Canvas;
use egui::{Color32,Mesh,Pos2,Rect,Stroke,Vec2,epaint::{CubicBezierShape,Vertex,WHITE_UV},vec2};

pub(super) fn wire_points(a:Pos2,b:Pos2,curving:f32)->[Pos2;4] {
    if curving==0. {return [a,a.lerp(b,1./3.),a.lerp(b,2./3.),b];}
    let d=(b-a).abs();
    let handle=if d.x==0. {0.} else {curving*0.1*d.x*(d.y/d.x*(4.5-0.25*curving)).min(1.)};
    [a,a+vec2(handle,0.),b-vec2(handle,0.),b]
}

pub(super) fn dragged(c:&Canvas,ends:(Pos2,Pos2),curving:f32,stroke:Stroke) {
    c.painter.add(CubicBezierShape::from_points_stroke(wire_points(ends.0,ends.1,curving).map(|p|c.screen(p)),false,Color32::TRANSPARENT,stroke));
}

pub(super) fn dim(rect:Rect,a:Pos2,b:Pos2,flags:i64,selected:bool)->f32 {
    if selected{return 1.;}
    if flags&32!=0{return 0.2;}
    let distance=|p:Pos2| (rect.min.x-p.x).max(p.x-rect.max.x).max(rect.min.y-p.y).max(p.y-rect.max.y).max(0.);
    (1.-10.*distance(a).min(distance(b))/rect.width().max(f32::EPSILON)).clamp(0.05,1.)
}

const FEATHER:f32=0.5;

pub(super) struct Wire {
    pub points:[Pos2;4],
    pub fill:[Color32;2],
    pub outline:Color32,
    pub selection:Option<Color32>,
    pub highlight:Option<Color32>,
    pub field:bool,
    pub muted:bool,
    pub arrow:bool,
    /// The value flows back from a gizmo: arrows point at the source.
    pub gizmo:bool,
    pub dim:f32,
    pub dash_alpha:f32,
}

impl Wire {
    pub(super) fn draw(self,c:&Canvas,mesh:&mut Mesh) {
        self.mesh(c.view.zoom,c.response.rect.size().length(),|p|c.screen(p),mesh);
    }

    pub(super) fn mesh(self,zoom:f32,viewport_diagonal:f32,to_screen:impl Fn(Pos2)->Pos2,mesh:&mut Mesh) {
        let [a,b,c0,d]=self.points.map(|p|to_screen(p).to_vec2());
        let chord=(self.points[3]-self.points[0]).length();
        if chord==0. {return;}
        let at=|t:f32|{
            let u=1.-t;
            let p=a*(u*u*u)+b*(3.*u*u*t)+c0*(3.*u*t*t)+d*(t*t*t);
            let v=(b-a)*(u*u)+(c0-b)*(2.*u*t)+(d-c0)*(t*t);
            let tangent=if v==Vec2::ZERO{(d-a).normalized()}else{v.normalized()};
            (p.to_pos2(),tangent)
        };
        let thickness=2.5*zoom.max(1.)*if self.field{0.7}else{1.};
        let fill=self.fill.map(|c|self.selection.map_or(c,|ink|c.lerp_to_gamma(ink,0.65)));
        let smooth=0.75/zoom.max(f32::MIN_POSITIVE);
        for outline in [true,false] {
            let color=|t:f32|{
                let c=if outline {self.outline} else {
                    fill[0].lerp_to_gamma(self.highlight.unwrap_or(fill[1]),((t-0.35)/0.30).clamp(0.,1.))
                };
                let dash=if !self.field {1.}else if zoom<0.15{0.75+0.25*self.dash_alpha}else{
                    let phase=(t*chord).rem_euclid(10.);
                    let edge=(3.75-(phase-3.75).abs())/smooth+0.5;
                    edge.clamp(self.dash_alpha,1.)
                };
                c.gamma_multiply(self.dim*dash*if self.muted&&!outline{0.65}else{1.})
            };
            let radius=0.5*thickness*if outline{1.}else{0.65};
            let count=(chord*zoom/4.).ceil().max(12.) as usize;
            let count=count.min((viewport_diagonal/2.).ceil() as usize+12);
            let start=mesh.vertices.len() as u32;
            // Meshes get no feathering from the tessellator: fade both edges over a point.
            let (core,edge)=((radius-FEATHER).max(0.),radius+FEATHER);
            for i in 0..=count {
                let t=i as f32/count as f32;
                let (p,v)=at(t);
                let normal=vec2(-v.y,v.x);
                let ink=color(t);
                for (offset,ink) in [(-edge,Color32::TRANSPARENT),(-core,ink),(core,ink),(edge,Color32::TRANSPARENT)] {
                    vertex(mesh,p+normal*offset,ink);
                }
                if i!=0 {
                    let n=start+(i as u32-1)*4;
                    for k in n..n+3 {mesh.indices.extend([k,k+1,k+4,k+1,k+5,k+4]);}
                }
            }
            let ink=color(0.5);
            let (p,v)=at(0.5);
            let n=vec2(-v.y,v.x);
            if self.arrow {
                let size=6.*zoom;
                triangle(mesh,[p+v*size,p-v*size+n*size*0.65,p-v*size-n*size*0.65],ink);
            }
            if self.gizmo&&!outline {
                let size=4.*zoom;
                for t in [0.3,0.5,0.7] {
                    let (p,v)=at(t);
                    let n=vec2(-v.y,v.x);
                    triangle(mesh,[p-v*size,p+v*size+n*size*0.8,p+v*size-n*size*0.8],color(t));
                }
            }
            if self.muted {
                let size=5.*zoom;
                let f=v*(radius*0.75);
                let k=n*size;
                triangle(mesh,[p-f-k,p+f-k,p+f+k],ink);
                triangle(mesh,[p-f-k,p+f+k,p-f+k],ink);
            }
        }
    }
}

fn vertex(mesh:&mut Mesh,pos:Pos2,color:Color32) {mesh.vertices.push(Vertex{pos,color,uv:WHITE_UV});}
fn triangle(mesh:&mut Mesh,points:[Pos2;3],color:Color32) {
    let n=mesh.vertices.len() as u32;
    mesh.indices.extend([n,n+1,n+2]);
    for p in points {vertex(mesh,p,color);}
}
