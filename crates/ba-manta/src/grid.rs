use glam::{Vec3, Vec3A};
use rayon::prelude::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Grid {
    pub dims: [usize; 3],
    pub stride: [usize; 3],
    pub len: usize,
}

pub(crate) const AXIS: [Vec3; 3] = [Vec3::X, Vec3::Y, Vec3::Z];

/// Copy the overlap of an old grid and a new grid in old-grid coordinates.
pub(crate) fn copy_overlap<T: Copy>(old:Grid,src:&[T],new:Grid,dst:&mut[T],offset:[i64;3]) {
    let begin:[usize;3]=std::array::from_fn(|a|(-offset[a]).clamp(0,new.dims[a] as i64) as usize);
    let end:[usize;3]=std::array::from_fn(|a|(old.dims[a] as i64-offset[a]).clamp(0,new.dims[a] as i64) as usize);
    if (0..3).any(|a|begin[a]>=end[a]) {return;}
    let width=end[0]-begin[0];
    for z in begin[2]..end[2] {
        for y in begin[1]..end[1] {
            let co=[begin[0],y,z];
            let from=old.index(std::array::from_fn(|a|(co[a] as i64+offset[a]) as usize));
            let to=new.index(co);
            dst[to..to+width].copy_from_slice(&src[from..from+width]);
        }
    }
}

pub(crate) fn remap_column<T: Copy>(field:&mut Vec<T>,scratch:&mut Vec<T>,old:Grid,new:Grid,offset:[i64;3],default:T) {
    if field.is_empty() {return;}
    scratch.resize(new.len,default);
    scratch.fill(default);
    if old.len>1 && new.len>1 {copy_overlap(old,field,new,scratch,offset);}
    std::mem::swap(field,scratch);
}

pub(crate) fn update<T:Send>(out:&mut[T],f:impl Fn(usize,&mut T)+Send+Sync) {
    if out.len()>=65_536 {
        out.par_iter_mut().enumerate().for_each(|(i,x)|f(i,x));
    } else {
        for (i,x) in out.iter_mut().enumerate() {f(i,x);}
    }
}

 pub(crate) fn update_pair<A: Send, B: Send>(
    a: &mut [A], b: &mut [B], f: impl Fn(usize, &mut A, &mut B) + Send + Sync,
) {
    debug_assert_eq!(a.len(), b.len());
    if a.len() >= 65_536 {
        a.par_iter_mut().zip(b).enumerate().for_each(|(i, (a, b))| f(i, a, b));
    } else {
        a.iter_mut().zip(b).enumerate().for_each(|(i, (a, b))| f(i, a, b));
    }
}

pub(crate) fn update_cells<T:Send>(g:Grid,out:&mut[T],f:impl Fn(usize,[usize;3],&mut T)+Send+Sync) {
    debug_assert_eq!(g.len,out.len());
    let [width,height,_]=g.dims;
    let write_row=|(row,values):(usize,&mut [T])| {
        let (y,z)=(row%height,row/height);
        let start=row*width;
        for (x,value) in values.iter_mut().enumerate() {f(start+x,[x,y,z],value);}
    };
    if out.len()>=65_536 {out.par_chunks_mut(width).enumerate().for_each(write_row);}
    else {out.chunks_mut(width).enumerate().for_each(write_row);}
}

pub(crate) fn update_pair_cells<A:Send,B:Send>(
    g:Grid,a:&mut[A],b:&mut[B],f:impl Fn(usize,[usize;3],&mut A,&mut B)+Send+Sync,
) {
    debug_assert_eq!(g.len,a.len());
    debug_assert_eq!(g.len,b.len());
    let [width,height,_]=g.dims;
    let write_row=|(row,values):(usize,(&mut [A],&mut [B]))| {
        let (y,z)=(row%height,row/height);
        let start=row*width;
        for (x,(a,b)) in values.0.iter_mut().zip(values.1).enumerate() {f(start+x,[x,y,z],a,b);}
    };
    if a.len()>=65_536 {a.par_chunks_mut(width).zip(b.par_chunks_mut(width)).enumerate().for_each(write_row);}
    else {a.chunks_mut(width).zip(b.chunks_mut(width)).enumerate().for_each(write_row);}
}

pub(crate) fn fill<T: Send>(out: &mut [T], f: impl Fn(usize) -> T + Send + Sync) {
    update(out,|i,x|*x=f(i));
}

pub(crate) fn fill_cells<T:Send>(g:Grid,out:&mut[T],f:impl Fn(usize,[usize;3])->T+Send+Sync) {
    debug_assert_eq!(g.len,out.len());
    let [width,height,_]=g.dims;
    let write_row=|(row,values):(usize,&mut [T])| {
        let (y,z)=(row%height,row/height);
        let start=row*width;
        for (x,value) in values.iter_mut().enumerate() {*value=f(start+x,[x,y,z]);}
    };
    if out.len()>=65_536 {out.par_chunks_mut(width).enumerate().for_each(write_row);}
    else {out.chunks_mut(width).enumerate().for_each(write_row);}
}

pub(crate) struct CenteredStencil {
    indices:[usize;8],
    weights:[f32;8],
}
impl CenteredStencil {
    pub fn scalar(&self,data:&[f32])->f32 {
        (0..8).map(|j|data[self.indices[j]]*self.weights[j]).sum()
    }

    pub fn vector(&self,data:&[[f32;3]])->Vec3 {
        (0..8).fold(Vec3A::ZERO,|value,i|value+Vec3A::from_array(data[self.indices[i]])*self.weights[i]).into()
    }

    pub fn mac(&self,data:&[[f32;3]])->[f32;3] {
        std::array::from_fn(|axis|(0..8).map(|j|data[self.indices[j]][axis]*self.weights[j]).sum())
    }
}

impl Grid {
    pub fn new(dims: [usize; 3]) -> Option<Self> {
        let xy = dims[0].checked_mul(dims[1])?;
        let len = xy.checked_mul(dims[2])?;
        (len != 0 && len <= isize::MAX as usize / 16).then_some(Self { dims, stride: [1, dims[0], xy], len })
    }
    pub fn index(self, [x, y, z]: [usize; 3]) -> usize { x + y * self.stride[1] + z * self.stride[2] }
    pub fn coord(self, i: usize) -> [usize; 3] { [i % self.dims[0], (i / self.dims[0]) % self.dims[1], i / self.stride[2]] }
    pub fn cell(self, i: usize) -> Vec3 { Vec3::from_array(self.coord(i).map(|v| v as f32 + 0.5)) }
    pub fn adjacent(self, i: usize, c: [usize; 3], a: usize, positive: bool) -> Option<usize> {
        if positive { (c[a] + 1 < self.dims[a]).then(|| i + self.stride[a]) }
        else { (c[a] != 0).then(|| i - self.stride[a]) }
    }
    pub fn containing(self, p: Vec3) -> Option<usize> {
        let p = p.floor();
        (p.is_finite() && p.cmpge(Vec3::ZERO).all() && p.cmplt(Vec3::from_array(self.dims.map(|n| n as f32))).all())
            .then(|| self.index(p.to_array().map(|v| v as usize)))
    }
    #[inline]
    fn sample_cell(self, p: Vec3, offset: Vec3) -> ([usize; 3], [usize; 3], Vec3) {
        let [nx, ny, nz] = self.dims;
        let q = (p - offset).clamp(Vec3::ZERO, Vec3::new((nx - 1) as f32, (ny - 1) as f32, (nz - 1) as f32));
        let floor = q.floor();
        let (x, y, z) = (floor.x as usize, floor.y as usize, floor.z as usize);
        ([x, y, z], [(x + 1).min(nx - 1), (y + 1).min(ny - 1), (z + 1).min(nz - 1)], q - floor)
    }

    #[inline]
    fn stencil_indices(self, lo: [usize; 3], hi: [usize; 3]) -> [usize; 8] {
        let dx = hi[0] - lo[0];
        let dy = (hi[1] - lo[1]) * self.stride[1];
        let dz = (hi[2] - lo[2]) * self.stride[2];
        let base = self.index(lo);
        let a = base + dy;
        let b = base + dz;
        let c = b + dy;
        [base, base + dx, a, a + dx, b, b + dx, c, c + dx]
    }

    #[inline]
    fn interpolate_stencil(self, p: Vec3, offset: Vec3) -> ([usize; 8], [f32; 8], [usize; 3], [usize; 3]) {
        let (lo, hi, t) = self.sample_cell(p, offset);
        let (x, y, z) = (1. - t.x, 1. - t.y, 1. - t.z);
        let a = x * y;
        let b = t.x * y;
        let c = x * t.y;
        let d = t.x * t.y;
        (self.stencil_indices(lo, hi), [a * z, b * z, c * z, d * z, a * t.z, b * t.z, c * t.z, d * t.z], lo, hi)
    }
    pub fn stencil(self, p: Vec3, offset: Vec3) -> ([usize; 8], [f32; 8], [Vec3; 8]) {
        let (ids, weights, lo, hi) = self.interpolate_stencil(p, offset);
        let points = std::array::from_fn(|j| Vec3::from_array(std::array::from_fn(|a| {
            if j & (1 << a) == 0 { lo[a] as f32 } else { hi[a] as f32 }
        })) + offset);
        (ids, weights, points)
    }
    pub fn stencil_weights(self, p: Vec3, offset: Vec3) -> ([usize; 8], [f32; 8]) {
        let (ids, weights, _, _) = self.interpolate_stencil(p, offset);
        (ids, weights)
    }
    pub fn component(self, data: &[[f32; 3]], p: Vec3, a: usize) -> f32 {
        let (ids, weights, _, _) = self.interpolate_stencil(p, Vec3::splat(0.5) - 0.5 * AXIS[a]);
        (0..8).map(|j| data[ids[j]][a] * weights[j]).sum()
    }
    pub fn component_gradient(self, data:&[[f32;3]], p:Vec3, axis:usize)->[f32;3] {
        let offset=Vec3::splat(0.5)-0.5*AXIS[axis];
        let (lo,hi,t)=self.sample_cell(p,offset);
        let ids=self.stencil_indices(lo,hi);
        std::array::from_fn(|a| {
            let b=(a+1)%3;
            let c=(a+2)%3;
            let mut dx=0.;
            for j in 0..4 {
                let base=((j&1)<<b) | ((j>>1)<<c);
                let w=(if j&1==0{1.-t[b]}else{t[b]})*(if j&2==0{1.-t[c]}else{t[c]});
                dx+=w*(data[ids[base|(1<<a)]][axis]-data[ids[base]][axis]);
            }
            dx
        })
    }
    pub fn velocity(self, data: &[[f32; 3]], p: Vec3) -> Vec3 {
        Vec3::from_array(std::array::from_fn(|a| self.component(data, p, a)))
    }
    pub fn interpolate_mac(self,data:&[[f32;3]],p:Vec3)->[f32;3] {
        std::array::from_fn(|a|self.component(data,p-0.5*AXIS[a],a))
    }
    pub fn centered(self, data:&[[f32;3]], i:usize, c:[usize;3])->Vec3 {
        Vec3::from_array(std::array::from_fn(|a|0.5*(data[i][a]+data[self.adjacent(i,c,a,true).unwrap_or(i)][a])))
    }
    pub fn boundary(self,c:[usize;3])->bool {
        (0..3).any(|a|c[a]==0 || c[a]+1==self.dims[a])
    }
    pub fn children(self, c: [usize; 3]) -> impl Iterator<Item = (usize, [usize; 3])> {
        let start = c.map(|v| 2 * v);
        let end: [usize; 3] = std::array::from_fn(|a| (start[a] + 2).min(self.dims[a]));
        (start[2]..end[2]).flat_map(move |z| {
            (start[1]..end[1]).flat_map(move |y| {
                (start[0]..end[0]).map(move |x| {
                    let p = [x, y, z];
                    (self.index(p), p)
                })
            })
        })
    }
    pub fn neighbors(self,i:usize,c:[usize;3])->impl Iterator<Item=usize> {
        (0..3).flat_map(move |a|[true,false].into_iter().filter_map(move |plus|self.adjacent(i,c,a,plus)))
    }
    #[inline]
    fn clamp_stencil(self, p:Vec3)->[usize;8] {
        let [nx, ny, nz] = self.dims;
        let x = (p.x.max(0.) as usize).min(nx.saturating_sub(2));
        let y = (p.y.max(0.) as usize).min(ny.saturating_sub(2));
        let z = (p.z.max(0.) as usize).min(nz.saturating_sub(2));
        self.stencil_indices([x, y, z], [(x + 1).min(nx - 1), (y + 1).min(ny - 1), (z + 1).min(nz - 1)])
    }
    pub fn centered_stencil(self,p:Vec3)->CenteredStencil {
        let (indices,weights,_,_)=self.interpolate_stencil(p,Vec3::splat(0.5));
        CenteredStencil{indices,weights}
    }
    pub fn scalar(self,data:&[f32],p:Vec3)->f32 {
        self.centered_stencil(p).scalar(data)
    }
    pub fn centered_vector(self,data:&[[f32;3]],p:Vec3)->Vec3 {
        self.centered_stencil(p).vector(data)
    }
}

pub(crate) fn advect(g: Grid, velocity: &[[f32; 3]], valid: &[u8], dt: f32, field: &mut Vec<f32>, first: &mut [f32], result: &mut Vec<f32>) {
    fill_cells(g,first,|i,c| {
        if g.boundary(c) {return 0.;}
        let p=Vec3::from_array(c.map(|v|v as f32+0.5));
        g.scalar(field,p-dt*g.centered(velocity,i,c))
    });
    fill_cells(g,result,|i,c| {
        if valid[i]==0 || g.boundary(c) {return first[i];}
        let pos=Vec3::from_array(c.map(|v|v as f32));
        let travel=dt*g.centered(velocity,i,c);
        let (low,high)=g.clamp_stencil(pos-travel).into_iter().filter(|&j|valid[j]!=0)
            .fold((f32::INFINITY,f32::NEG_INFINITY),|(lo,hi),j|(lo.min(field[j]),hi.max(field[j])));
        // A zero predictor and zero clamp interval cannot produce a nonzero result.
        if first[i].to_bits() == 0 && low.to_bits() == 0 && high.to_bits() == 0 {
            return 0.;
        }
        let corrected=first[i]+0.5*(field[i]-g.scalar(first,pos+Vec3::splat(0.5)+travel));
        if corrected>=low && corrected<=high {corrected}else{first[i]}
    });
    std::mem::swap(field, result);
}

pub(crate) fn advect_centered_vec(g:Grid,velocity:&[[f32;3]],valid:&[u8],dt:f32,field:&mut Vec<[f32;3]>,first:&mut[[f32;3]],result:&mut Vec<[f32;3]>) {
    fill_cells(g,first,|i,c|{
        if g.boundary(c){return [0.;3];}
        g.centered_vector(field,Vec3::from_array(c.map(|v|v as f32+0.5))-dt*g.centered(velocity,i,c)).to_array()
    });
    fill_cells(g,result,|i,c|{
        if valid[i]==0 || g.boundary(c){return first[i];}
        let p=Vec3::from_array(c.map(|v|v as f32+0.5));
        let travel=dt*g.centered(velocity,i,c);
        let fwd=Vec3::from_array(first[i]);
        let v=fwd+0.5*(Vec3::from_array(field[i])-g.centered_vector(first,p+travel));
        let (lo,hi)=g.clamp_stencil(p-Vec3::splat(0.5)-travel).into_iter().filter(|&j|valid[j]!=0)
            .map(|j|Vec3::from_array(field[j])).fold((Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY)),|(lo,hi),x|(lo.min(x),hi.max(x)));
        if v.cmpge(lo).all() && v.cmple(hi).all(){v.to_array()}else{first[i]}
    });
    std::mem::swap(field, result);
}

// Liquid uses a zero border for the predictors and corrects only between two
// liquid cells. The free surface and the surrounding air use the first pass.
pub(crate) fn advect_liquid_mac(g:Grid,fluid:&[u8],dt:f32,vel:&mut Vec<[f32;3]>,first:&mut[[f32;3]],out:&mut Vec<[f32;3]>) {
    let trace=|i:usize,a:usize|{
        let left=i-g.stride[a];
        dt*Vec3::from_array(std::array::from_fn(|b|{
            if a==b {vel[i][a]} else {
                let d=g.stride[b];
                0.25*(vel[i][b]+vel[left][b]+vel[i+d][b]+vel[left+d][b])
            }
        }))
    };
    fill_cells(g,first,|i,c|{
        if g.boundary(c) {return [0.;3];}
        let p=Vec3::from_array(c.map(|v|v as f32+0.5));
        std::array::from_fn(|a|g.component(vel,p-0.5*AXIS[a]-trace(i,a),a))
    });
    fill_cells(g,out,|i,c|{
        if g.boundary(c) {return [0.;3];}
        if fluid[i]==0 {return first[i];}
        let p=Vec3::from_array(c.map(|v|v as f32+0.5));
        let index=Vec3::from_array(c.map(|n|n as f32));
        std::array::from_fn(|a|{
            let fwd=first[i][a];
            if fluid[i-g.stride[a]]==0 {return fwd;}
            let travel=trace(i,a);
            let ids=g.clamp_stencil(index-travel);
            let (lo,hi)=ids.into_iter().fold((f32::INFINITY,f32::NEG_INFINITY),|(lo,hi),j|(lo.min(vel[j][a]),hi.max(vel[j][a])));
            let v=fwd+0.5*(vel[i][a]-g.component(first,p-0.5*AXIS[a]+travel,a));
            if v>=lo && v<=hi {v}else{fwd}
        })
    });
    std::mem::swap(vel, out);
}

pub(crate) fn advect_mac(g: Grid, valid: &[u8], dt: f32, velocity: &mut Vec<[f32; 3]>, first: &mut [[f32; 3]], result: &mut Vec<[f32; 3]>) {
    fill_cells(g, first, |i,c| std::array::from_fn(|a| {
        if valid[i] == 0 { return velocity[i][a]; }
        let p = Vec3::from_array(c.map(|v|v as f32+0.5)) - 0.5 * AXIS[a];
        g.component(velocity, p - dt * g.velocity(velocity, p), a)
    }));
    fill_cells(g, result, |i,c| std::array::from_fn(|a| {
        if valid[i] == 0 { return first[i][a]; }
        let offset = Vec3::splat(0.5) - 0.5 * AXIS[a];
        let p = Vec3::from_array(c.map(|v|v as f32+0.5)) - 0.5 * AXIS[a];
        let travel = dt * g.velocity(velocity, p);
        if g.adjacent(i,c,a,false).is_none_or(|j|valid[j]==0) { return first[i][a]; }
        let ids=g.clamp_stencil(p-offset-travel);
        let value = first[i][a] + 0.5 * (velocity[i][a] - g.component(first, p + travel, a));
        let (low, high) = ids.into_iter().fold((velocity[ids[0]][a], velocity[ids[0]][a]), |(l, h), j| (l.min(velocity[j][a]), h.max(velocity[j][a])));
        if value>=low && value<=high {value}else{first[i][a]}
    }));
    std::mem::swap(velocity, result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stencil_lanes_match_reference_on_clamped_and_collapsed_axes() {
        for dims in [[7, 6, 5], [1, 6, 1]] {
            let grid = Grid::new(dims).unwrap();
            for p in [
                Vec3::new(3.75, 2.1, 1.5), Vec3::new(-0.0, 0.125, -0.5),
                Vec3::new(6.0, 5.75, 4.0), Vec3::splat(10.0),
            ] {
                for offset in [Vec3::splat(0.5), Vec3::new(0.5, 0., 0.5)] {
                    let q = (p - offset).clamp(Vec3::ZERO, Vec3::from_array(dims.map(|n| (n - 1) as f32)));
                    let floor = q.floor();
                    let lo = floor.to_array().map(|x| x as usize);
                    let hi: [usize; 3] = std::array::from_fn(|a| (lo[a] + 1).min(dims[a] - 1));
                    let t = q - floor;
                    let ids = std::array::from_fn(|j| grid.index(std::array::from_fn(|a| {
                        if j & (1 << a) == 0 { lo[a] } else { hi[a] }
                    })));
                    let weights = std::array::from_fn(|j| {
                        let axis = |a: usize| if j & (1 << a) == 0 { 1. - t[a] } else { t[a] };
                        ((axis(0) * axis(1)) * axis(2)).to_bits()
                    });
                    let (actual_ids, actual_weights, _, _) = grid.interpolate_stencil(p, offset);
                    assert_eq!(actual_ids, ids);
                    assert_eq!(actual_weights.map(f32::to_bits), weights);
                }
                let lo = std::array::from_fn::<_, 3, _>(|a| {
                    (p[a].max(0.) as usize).min(dims[a].saturating_sub(2))
                });
                assert_eq!(grid.clamp_stencil(p), std::array::from_fn(|j| {
                    grid.index(std::array::from_fn(|a| (lo[a] + ((j >> a) & 1)).min(dims[a] - 1)))
                }));
            }
        }
    }

    #[test]
    fn scalar_advection_reuses_output_and_keeps_boundary_predictor() {
        let g = Grid::new([3, 3, 3]).unwrap();
        let (mut field, mut first, mut result) = (vec![5.; g.len], vec![1.; g.len], vec![-1.; g.len]);
        let result_ptr = result.as_ptr();
        let field_ptr = field.as_ptr();
        advect(g, &vec![[0.; 3]; g.len], &vec![1; g.len], 0.25, &mut field, &mut first, &mut result);
        assert_eq!(field[g.index([1; 3])].to_bits(), 5f32.to_bits());
        assert!(field.iter().enumerate().all(|(i, x)| i == g.index([1; 3]) || x.to_bits() == 0));
        assert_eq!(field.as_ptr(), result_ptr);
        assert_eq!(result.as_ptr(), field_ptr);
    }
}
