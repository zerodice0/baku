use crate::grid::{Grid, fill, fill_cells, update, update_pair, update_cells, update_pair_cells};

struct Level {
    grid: Grid,
    diagonal: Vec<f32>,
    plus: Vec<[f32; 3]>,
    rhs: Vec<f32>,
    x: Vec<f32>,
    work: Vec<f32>,
}

impl Level {
    fn new(grid: Grid) -> Self {
        let n = grid.len;
        Self { grid, diagonal: vec![0.; n], plus: vec![[0.; 3]; n], rhs: vec![0.; n], x: vec![0.; n], work: vec![0.; n] }
    }
    fn apply(&mut self) {
        matrix_times(self.grid,&self.diagonal,&self.plus,&self.x,&mut self.work);
    }
    fn smooth(&mut self, count: usize) {
        for _ in 0..count {
            self.apply();
            let Self { grid, diagonal, rhs, work, x, .. } = self;
            update_cells(*grid, x, |i, _, value| {
                if diagonal[i] > 0. { *value += (2. / 3.) * (rhs[i] - work[i]) / diagonal[i]; }
            });
        }
    }
    fn restrict_matrix(&self, coarse: &mut Self) {
        let grid = coarse.grid;
        update_pair_cells(grid, &mut coarse.diagonal, &mut coarse.plus, |j, c, diagonal, plus| {
            *diagonal = 0.;
            *plus = [0.; 3];
            // Independent coarse rows, with the fine contributions still in grid order.
            for (i, child) in self.grid.children(c) {
                *diagonal += self.diagonal[i];
                for a in 0..3 {
                    if child[a] % 2 == 0 { *diagonal -= 2. * self.plus[i][a]; }
                    else { plus[a] += self.plus[i][a]; }
                }
            }
        });
    }
}

fn cycle(levels: &mut [Level]) {
    let (fine, tail) = levels.split_first_mut().unwrap();
    if tail.is_empty() { fine.smooth(24); return; }
    fine.smooth(2);
    fine.apply();
    let coarse = &mut tail[0];
    coarse.x.fill(0.);
    let grid = coarse.grid;
    fill_cells(grid, &mut coarse.rhs, |j, c| {
        fine.grid.children(c)
            .fold(0., |rhs, (i, _)| rhs + (fine.rhs[i] - fine.work[i]))
    });
    cycle(tail);
    let coarse = &tail[0];
    let Level { grid: fine_grid, diagonal, x, .. } = fine;
    update_cells(*fine_grid, x, |i, c, x| {
        if diagonal[i] > 0. {
            *x += coarse.x[coarse.grid.index(c.map(|v| v / 2))];
        }
    });
    fine.smooth(2);
}

fn matrix_times(g:Grid,diag:&[f32],plus:&[[f32;3]],x:&[f32],work:&mut[f32]) {
    let [nx,ny,nz]=g.dims;
    let [sx,sy,sz]=g.stride;
    fill_cells(g,work,|i,c|{
        let mut value=diag[i]*x[i];
        if c[0]+1<nx {value-=plus[i][0]*x[i+sx];}
        if c[0]>0 {let j=i-sx;value-=plus[j][0]*x[j];}
        if c[1]+1<ny {value-=plus[i][1]*x[i+sy];}
        if c[1]>0 {let j=i-sy;value-=plus[j][1]*x[j];}
        if c[2]+1<nz {value-=plus[i][2]*x[i+sz];}
        if c[2]>0 {let j=i-sz;value-=plus[j][2]*x[j];}
        value
    });
}

pub(crate) struct Pressure {
    levels: Vec<Level>,
    active_levels: usize,
    mic:bool,
    mic_rows:Vec<usize>,
    p: Vec<f32>,
    r: Vec<f32>,
    dir: Vec<f32>,
}

fn dot(a: &[f32], b: &[f32]) -> f64 { a.iter().zip(b).map(|(&x, &y)| f64::from(x) * f64::from(y)).sum() }

fn theta(a: f32, b: f32) -> f32 { (-a / (b - a).max(1e-6)).clamp(0.01, 1.) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_preserves_order_across_worker_counts() {
        let g = Grid::new([65, 65, 17]).unwrap();
        let mut active = vec![0; g.len];
        let mut velocity = vec![[0.; 3]; g.len];
        for z in 4..9 {
            for y in 4..9 {
                for x in 4..9 {
                    let i = g.index([x, y, z]);
                    active[i] = 1;
                    velocity[i] = [
                        (x % 3) as f32 * 0.1,
                        (y % 4) as f32 * -0.2,
                        (z % 5) as f32 * 0.3,
                    ];
                }
            }
        }
        let faces = vec![[1.; 3]; g.len];
        let walls = vec![[0.; 3]; g.len];
        let run = |threads| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let mut v = velocity.clone();
                let mut p = Pressure::new(g);
                p.prepare(None, &active, &faces, [false; 6],false);
                p.project(&mut v, None, &active, &faces, &walls, [false; 6], &[], None);
                v
            })
        };
        let serial = run(1);
        let parallel = run(4);
        assert_ne!(serial, velocity);
        for (a, b) in serial.into_iter().zip(parallel) {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
        }
    }
}

impl Pressure {
    pub fn new(grid: Grid) -> Self {
        let mut levels = vec![Level::new(grid)];
        let mut g = grid;
        while g.len > 32 {
            g = Grid::new(g.dims.map(|v| v.div_ceil(2))).unwrap();
            levels.push(Level::new(g));
        }
        Self { active_levels: levels.len(),levels,mic:false,mic_rows:Vec::new(),p:vec![0.;grid.len],r:vec![0.;grid.len],dir:vec![0.;grid.len] }
    }

    pub fn resize(&mut self,grid:Grid) {
        let mut g=grid;
        let mut active=0;
        loop {
            if let Some(level)=self.levels.get_mut(active) {
                level.grid=g;
                level.diagonal.resize(g.len,0.);
                level.plus.resize(g.len,[0.;3]);
                level.rhs.resize(g.len,0.);
                level.x.resize(g.len,0.);
                level.work.resize(g.len,0.);
            } else {self.levels.push(Level::new(g));}
            active+=1;
            if g.len<=32 {break;}
            g=Grid::new(g.dims.map(|n|n.div_ceil(2))).unwrap();
        }
        self.active_levels=active;
        self.p.resize(grid.len,0.);
        self.r.resize(grid.len,0.);
        self.dir.resize(grid.len,0.);
    }

    pub fn prepare(&mut self, phi: Option<&[f32]>, active: &[u8], faces: &[[f32; 3]], open: [bool; 6],mic:bool) {
        self.mic=mic;
        let fine = &mut self.levels[0];
        let g = fine.grid;
        let interface = |inside:usize,outside:usize| phi.map_or(1.,|p|theta(p[inside],p[outside]));
        update_pair_cells(g, &mut fine.diagonal, &mut fine.plus, |i, c, diagonal, plus| {
            *diagonal = 0.;
            *plus = [0.; 3];
            if active[i] == 0 { return; }
            for a in 0..3 {
                let stride=g.stride[a];
                if c[a] > 0 {
                    let j=i-stride;
                    let w=faces[i][a];
                    if w != 0. {
                        if active[j] != 0 {*diagonal += w;}
                        else {*diagonal += w / interface(i,j);}
                    }
                } else if open[2*a] {*diagonal += 1.;}
                if c[a]+1 < g.dims[a] {
                    let j=i+stride;
                    let w=faces[j][a];
                    if w != 0. {
                        if active[j] != 0 {*diagonal += w; plus[a]=w;}
                        else {*diagonal += w / interface(i,j);}
                    }
                } else if open[2*a+1] {*diagonal += 1.;}
            }
        });
        if mic {
            self.mic_rows.clear();
            self.mic_rows.extend(fine.diagonal.iter().enumerate().filter_map(|(i,&d)|{
                (d>0. && !g.boundary(g.coord(i))).then_some(i)
            }));
            return;
        }
        for l in 1..self.active_levels {
            let (head, tail) = self.levels.split_at_mut(l);
            head[l - 1].restrict_matrix(&mut tail[0]);
        }
    }

    pub fn project(&mut self, vel: &mut [[f32; 3]], phi: Option<&[f32]>, active: &[u8], faces: &[[f32; 3]], wall: &[[f32; 3]], open: [bool; 6], jump: &[f32], liquid:Option<(&[u8],&[f32])>) {
        let g = self.levels[0].grid;
        let flux = |i: usize, a: usize| faces[i][a] * vel[i][a] + (1. - faces[i][a]) * wall[i][a];
        let interface = |inside:usize,outside:usize| phi.map_or(1.,|p|theta(p[inside],p[outside]));
        let diagonal=&self.levels[0].diagonal;
        let mic=self.mic;
        fill_cells(g,&mut self.r,|i,c| {
            if diagonal[i] == 0. { return 0.; }
            let mut rhs=0.;
            if mic && !g.boundary(c) {
                let [x,y,z]=g.stride;
                let f=|j:usize,a:usize|faces[j][a]*vel[j][a];
                let w=|j:usize,a:usize|(1.-faces[j][a])*wall[j][a];
                rhs=f(i,0)-f(i+x,0)+f(i,1)-f(i+y,1);
                rhs+=f(i,2)-f(i+z,2);
                rhs+=w(i,0)-w(i+x,0)+w(i,1)-w(i+y,1);
                rhs+=w(i,2)-w(i+z,2);
            }else{
                for a in 0..3 {
                    rhs+=flux(i,a);
                    if let Some(j)=g.adjacent(i,c,a,true) {rhs-=flux(j,a);}
                    else if open[2*a+1] {rhs-=vel[i][a];}
                }
            }
            if let Some(&p)=jump.get(i) {
                for a in 0..3 {
                    for positive in [false,true] {
                        if let Some(j)=g.adjacent(i,c,a,positive).filter(|&j|active[j]==0) {
                            rhs+=faces[if positive {j}else{i}][a]/interface(i,j)*p;
                        }
                    }
                }
            }
            rhs
        });
        self.p.fill(0.);
        if mic {
            self.solve_mic();
        }else{
            self.solve_multigrid();
        }
        let pressure=&self.p;
        update_cells(g,vel,|i,c,v| {
            if let Some((valid,outflow))=liquid {
                if g.boundary(c) || valid[i]==0 || outflow[i]<0. {return;}
            }
            for a in 0..3 {
                let left = g.adjacent(i, c, a, false);
                let inside_r = active[i] != 0;
                let inside_l = left.is_some_and(|j| active[j] != 0);
                if let Some((valid,_))=liquid {
                    if !inside_r && !inside_l {v[a]=0.;continue;}
                    if left.is_some_and(|j|valid[j]==0) {continue;}
                }else if faces[i][a] == 0. {
                    v[a]=wall[i][a];
                    continue;
                }
                let dp = match (inside_l, inside_r, left) {
                    (true, true, Some(j)) => pressure[i] - pressure[j],
                    (true, false, Some(j)) => (jump.get(j).copied().unwrap_or(0.) - pressure[j]) / interface(j,i),
                    (false, true, Some(j)) => (pressure[i] - jump.get(i).copied().unwrap_or(0.)) / interface(i,j),
                    (false, true, None) => pressure[i],
                    _ => 0.,
                };
                v[a] -= dp;
            }
        });
    }

    fn solve_multigrid(&mut self) {
        let g=self.levels[0].grid;
        let tolerance = 1e-10 * dot(&self.r, &self.r).max(1.);
        let mut previous = 0.;
        let max_iterations = 4 * g.dims.into_iter().max().unwrap();
        for step in 0..max_iterations {
            if dot(&self.r, &self.r) <= tolerance { break; }
            std::mem::swap(&mut self.levels[0].rhs,&mut self.r);
            self.levels[0].x.fill(0.);
            cycle(&mut self.levels[..self.active_levels]);
            std::mem::swap(&mut self.levels[0].rhs,&mut self.r);
            let l = &mut self.levels[0];
            let rz = dot(&self.r, &l.x);
            if rz <= 0. || !rz.is_finite() { break; }
            let beta = if step == 0 { 0. } else { (rz / previous) as f32 };
            let x=&l.x;
            update(&mut self.dir,|i,d|*d=x[i]+beta* *d);
            matrix_times(g,&l.diagonal,&l.plus,&self.dir,&mut l.work);
            let den = dot(&self.dir, &l.work);
            if den <= 0. { break; }
            let alpha = (rz / den) as f32;
            update_pair(&mut self.p, &mut self.r, |i, p, r| {
                *p += alpha * self.dir[i];
                *r -= alpha * l.work[i];
            });
            previous = rz;
        }
    }

    // Match Mantaflow's residual on closed liquid domains. The wet rows are
    // fixed during the solve, so the substitutions and dot products skip air.
    fn solve_mic(&mut self) {
        let l=&mut self.levels[0];
        let g=l.grid;
        let d=&l.diagonal;
        let plus=&l.plus;
        let [x,y,z]=g.stride;
        let inverse=&mut l.rhs;
        inverse.fill(0.);
        let rows=&self.mic_rows;
        for &i in rows {
            let xx=plus[i-x];
            let yy=plus[i-y];
            let zz=plus[i-z];
            let square=|v:f32|v*v;
            let mut e=d[i]-square(xx[0]*inverse[i-x])-square(yy[1]*inverse[i-y])-square(zz[2]*inverse[i-z]);
            e-=0.97*(xx[0]*(xx[1]+xx[2])*square(inverse[i-x])
                +yy[1]*(yy[0]+yy[2])*square(inverse[i-y])+zz[2]*(zz[0]+zz[1])*square(inverse[i-z]));
            inverse[i]=1./if e<0.25*d[i] {d[i]}else{e}.sqrt();
        }
        let precondition=|r:&[f32],q:&mut[f32]|{
            q.fill(0.);
            for &i in rows {
                let p=inverse[i];
                q[i]=p*(r[i]+q[i-x]*plus[i-x][0]*inverse[i-x]+q[i-y]*plus[i-y][1]*inverse[i-y]
                    +q[i-z]*plus[i-z][2]*inverse[i-z]);
            }
            for &i in rows.iter().rev() {
                let p=inverse[i];
                q[i]=p*(q[i]+q[i+x]*plus[i][0]*p+q[i+y]*plus[i][1]*p+q[i+z]*plus[i][2]*p);
            }
        };
        let dot=|a:&[f32],b:&[f32]|rows.iter().map(|&i|f64::from(a[i]*b[i])).sum::<f64>() as f32;
        precondition(&self.r,&mut self.dir);
        let mut sigma=dot(&self.r,&self.dir);
        let max=g.dims.into_iter().max().unwrap();
        for _ in 0..(max+max/2) {
            let dir=&self.dir;
            for &i in rows {
                l.work[i]=d[i]*dir[i]-plus[i-x][0]*dir[i-x]-plus[i][0]*dir[i+x]
                    -plus[i-y][1]*dir[i-y]-plus[i][1]*dir[i+y]
                    -plus[i-z][2]*dir[i-z]-plus[i][2]*dir[i+z];
            }
            let denom=dot(dir,&l.work);
            if denom==0. {break;}
            let alpha=sigma/denom;
            let mut peak=0f32;
            for &i in rows {
                self.p[i]+=alpha*dir[i];
                self.r[i]+=(-alpha)*l.work[i];
                peak=peak.max(self.r[i].abs());
            }
            if peak<0.001 {break;}
            precondition(&self.r,&mut l.x);
            let next=dot(&l.x,&self.r);
            let beta=next/sigma;
            for &i in rows {self.dir[i]=l.x[i]+beta*self.dir[i];}
            sigma=next;
        }
    }
}
