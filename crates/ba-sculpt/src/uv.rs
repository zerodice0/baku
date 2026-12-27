use glam::Vec2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UvSculptTool { Grab, Pinch, Laplacian, Hc, Cotan }

pub struct UvSculpt<'a> {
    pub locked: &'a [bool],
    pub boundary: &'a [bool],
    pub edges: &'a [(usize, usize, f32)],
    pub bounds: Option<Vec2>,
    pub radius: f32,
    pub aspect: f32,
    pub strength: f32,
    pub invert: bool,
}

impl UvSculpt<'_> {
    pub fn constrain(&self, p:Vec2)->Vec2 {
        self.bounds.map_or(p,|base|p.clamp(base,base+Vec2::ONE))
    }

    pub fn grab_weight(&self, p:Vec2,start:Vec2,falloff:&impl Fn(f32)->f32)->Option<f32> {
        let d=((p-start)/Vec2::new(1.,self.aspect)).length_squared();
        (self.radius>0. && d<=self.radius*self.radius)
            .then(||self.strength*falloff(d.sqrt()/self.radius).clamp(0.,1.))
    }

    pub fn apply(&self, tool: UvSculptTool, uv: &mut [Vec2], stroke: &[Vec2], falloff: impl Fn(f32) -> f32) {
        let Some(&start) = stroke.first() else { return; };
        if self.radius <= 0. { return; }
        let diff = |p: Vec2, mouse: Vec2| (p - mouse) / Vec2::new(1., self.aspect);
        let weight = |d: Vec2| self.strength * falloff(d.length() / self.radius).clamp(0., 1.);
        let constrain = |p| self.constrain(p);
        let radius2 = self.radius * self.radius;
        if tool == UvSculptTool::Grab {
            let delta = stroke[stroke.len() - 1] - start;
            for (p, &locked) in uv.iter_mut().zip(self.locked) {
                if !locked && let Some(weight)=self.grab_weight(*p,start,&falloff) {
                    *p = constrain(*p + weight * delta);
                }
            }
            return;
        }
        if tool == UvSculptTool::Pinch {
            let scale = if self.invert { 0.001 } else { -0.001 };
            for &mouse in stroke {
                for (p, &locked) in uv.iter_mut().zip(self.locked) {
                    let d = diff(*p, mouse);
                    if !locked && d.length_squared() <= radius2 {
                        *p = constrain(*p + scale * weight(d) * d.normalize_or_zero());
                    }
                }
            }
            return;
        }
        let mut delta = vec![Vec2::ZERO; uv.len()];
        let mut sum = vec![0.; uv.len()];
        let mut correction = if tool == UvSculptTool::Hc { vec![Vec2::ZERO; uv.len()] } else { Vec::new() };
        for &mouse in stroke {
            delta.fill(Vec2::ZERO);
            sum.fill(0.);
            let hc = tool == UvSculptTool::Hc;
            for &(a,b,w) in self.edges {
                let d = (uv[b] - uv[a]) * w;
                if hc || !self.boundary[a] || self.boundary[b] { delta[a] += d; sum[a] += w.abs(); }
                if hc || !self.boundary[b] || self.boundary[a] { delta[b] -= d; sum[b] += w.abs(); }
            }
            for (d, &w) in delta.iter_mut().zip(&sum) { if w != 0. { *d /= w; } }
            if hc {
                correction.fill(Vec2::ZERO);
                for &(a,b,_) in self.edges { correction[a] += delta[b]; correction[b] += delta[a]; }
            }
            for i in 0..uv.len() {
                if self.locked[i] || sum[i] == 0. { continue; }
                let d = diff(uv[i], mouse);
                if d.length_squared() <= radius2 {
                    let target = if hc { (delta[i] - correction[i] / sum[i]) * 0.5 } else { delta[i] };
                    uv[i] = constrain(uv[i] + weight(d) * target);
                }
            }
        }
    }
}
