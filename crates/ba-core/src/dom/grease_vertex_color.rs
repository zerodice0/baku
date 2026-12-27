use super::*;

fn hsv([mut r, mut g, mut b]: [f32; 3], hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    let mut k = 0.;
    if g < b { std::mem::swap(&mut g, &mut b); k = -1.; }
    let mut min = b;
    if r < g { std::mem::swap(&mut r, &mut g); k = -2. / 6. - k; min = g.min(b); }
    let c = r - min;
    let h = (k + (g-b) / (6.*c + 1e-20)).abs() + hue - 0.5;
    let h = if h > 1. { h - 1. } else if h < 0. { h + 1. } else { h } * 6.;
    let s = c / (r + 1e-20) * saturation;
    let v = r * value;
    [(h-3.).abs()-1., 2.-(h-2.).abs(), 2.-(h-4.).abs()].map(|n| ((n.clamp(0.,1.)-1.)*s+1.)*v)
}

impl NativeEngine {
    pub fn gp_vertex_color_edit(&mut self, object: Handle, data: Handle, scene: Handle, domain: &str,
                                action: &str, params: [f32; 3], target: [f32; 3]) -> Result<()> {
        let masked = self.value(scene)?.follow("toolsettings").is_some_and(|v| v.int("gpencil_selectmode_vertex") & 7 != 0);
        let style = self.gp_edit_styles(object)?;
        let match_name = |name: &str| (domain != "STROKE" && name == "fill_color") || (domain != "FILL" && name == "vertex_color");
        for (layer,d) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            if v.count(CURVE) == 0 { continue; }
            if action == "reset" && !masked {
                if gp::attributes(v.value, gp::GEOMETRY).any(|a| match_name(a.name)) {
                    self.edit(|e| attrs::remove_matching(e,d.key,gp::GEOMETRY,match_name))?;
                }
                continue;
            }
            let mut ops = Vec::new();
            let default = [0.;4];
            for (name, domain) in [("vertex_color",POINT),("fill_color",CURVE)] {
                if !match_name(name) { continue; }
                let a = v.attr(name);
                if a.is_none() && action != "set" { continue; }
                let mut changes = Vec::new();
                let mut adjust = |i| {
                    let old = float(a,i,default);
                    if old[3] <= 0. { return; }
                    let (rgb, alpha) = match action {
                        "invert" => ([1.-old[0],1.-old[1],1.-old[2]], old[3]),
                        "levels" => ([old[0],old[1],old[2]].map(|n| n*params[0]+params[1]), old[3]),
                        "hsv" => (hsv([old[0],old[1],old[2]],params[0],params[1],params[2]), old[3]),
                        "set" => (std::array::from_fn(|k| old[k] * (1.-params[0]) + target[k] * params[0]), old[3] * (1.-params[0]) + params[0]),
                        "reset" => ([0.;3],0.),
                        _ => unreachable!(),
                    };
                    let [r,g,b] = rgb;
                    let new = [r,g,b,alpha];
                    if new != old { changes.push((i,floats::<4,16>(new))); }
                };
                for (c, points) in v.curves().filter(|(c,_)| v.editable(&style,*c)) {
                    if domain == CURVE {
                        if !masked || v.selected(c,points) { adjust(c); }
                    } else {
                        for p in points { if !masked || gp_point_selection(v.selection,c,p) { adjust(p); } }
                    }
                }
                if !changes.is_empty() || a.is_none() { ops.push((name,domain,v.count(domain),changes)); }
            }
            if !ops.is_empty() { self.edit(|e| {
                for (name,domain,n,changes) in ops {
                    patch(e,d.key,name,COLOR,domain,n,floats::<4,16>(default),&changes)?;
                }
                Ok(())
            })?; }
        }
        Ok(())
    }
}
