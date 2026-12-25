use super::*;

impl Mesh {
    pub(super) fn subdivide(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        self.subdivide_directed(op,ids,None)
    }

    pub(super) fn subdivide_directed(&mut self, op: &Value, ids: &BTreeSet<usize>, directions: Option<&BTreeMap<Edge,Edge>>) -> Result<()> {
        self.subdivide_tagged(op, ids, directions, None)
    }

    pub(super) fn subdivide_tagged(
        &mut self, op: &Value, ids: &BTreeSet<usize>,
        directions: Option<&BTreeMap<Edge, Edge>>,
        mut tags: Option<&mut super::stock::SubdivisionTags>,
    ) -> Result<()> {
        let n = count(op, "cuts", 1, 64)? + 1;
        let slide = number(op,"slide",0.);
        ensure!(slide.is_finite() && (-1. ..=1.).contains(&slide),"invalid edge slide fraction");
        ensure!(slide==0. || (n==2 && directions.is_some()),"edge slide currently requires one cut");
        let factor = |a,b,j| {
            let t=j as f32/n as f32;
            if slide==0. { return t; }
            if directions.and_then(|row| row.get(&key(a,b))).is_some_and(|&e| e==[a,b]) {
                t+slide*0.5
            } else { t-slide*0.5 }
        };
        let start = self.positions.len();
        ensure!(
            start + (n - 1) * ids.len() <= LIMIT,
            "subdivision budget exceeded"
        );
        let mut splits = FxHashMap::with_capacity_and_hasher(ids.len(), Default::default());
        let old_edges = std::mem::take(&mut self.edges);
        self.edges.reserve_exact(old_edges.len() + (n - 1) * ids.len());
        let mut selected = ids.iter().copied().peekable();
        let mut chain = Vec::with_capacity(n + 1);
        for (i, [a, b]) in old_edges.into_iter().enumerate() {
            if selected.next_if_eq(&i).is_none() {
                self.edges.push([a, b]);
                continue;
            }
            let first = self.positions.len() as u32;
            chain.clear();
            chain.push(a);
            for j in 1..n {
                let t = factor(a,b,j);
                let p = self.positions[a].lerp(self.positions[b], t);
                chain.push(self.add_lerp(a, b, t, p));
            }
            chain.push(b);
            self.attrs.propagate_edge_split(key(a, b), &chain);
            if let Some(tags) = &mut tags {
                tags.split_edges.extend(chain.windows(2).map(|w| key(w[0], w[1])));
            }
            self.edges.extend(chain.windows(2).map(|w| [w[0], w[1]]));
            // New vertices for one edge occupy a contiguous run.
            splits.insert(packed_edge(key(a, b)), (first << 1) | u32::from(a < b));
        }

        if let Some(tags) = &mut tags {
            tags.split_vert_end = self.positions.len();
        }
        let old_faces = std::mem::take(&mut self.faces);
        let old_attrs = attrs::MeshAttrs {
            face_attrs: self.attrs.face_attrs.iter_mut().map(|a| attrs::DomainAttr {
                name: String::new(), data_type: a.data_type, values: std::mem::take(&mut a.values),
            }).collect(),
            corner_attrs: self.attrs.corner_attrs.iter_mut().map(|a| attrs::CornerDomainAttr {
                name: String::new(), data_type: a.data_type, default: a.default, values: std::mem::take(&mut a.values),
            }).collect(),
            ..Default::default()
        };
        let mut cuts = Vec::new();
        for (fi, f) in old_faces.into_iter().enumerate() {
            let sides = f.corners.len();
            let f_attr = old_attrs.capture_face(fi);
            let c_attrs = old_attrs.capture_face_corners(fi, sides);
            let mut ring = Vec::with_capacity(sides);
            let mut ring_ca = Vec::with_capacity(sides);
            cuts.clear();
            for ci in 0..sides {
                let ni = (ci + 1) % sides;
                let a = f.corners[ci];
                let b = f.corners[ni];
                ring.push(a);
                ring_ca.push(c_attrs[ci].clone());
                if let Some(&split) = splits.get(&packed_edge(key(a.vertex, b.vertex))) {
                    cuts.push((ci, ring.len() - 1));
                    let first = (split >> 1) as usize;
                    let forward = (a.vertex < b.vertex) == (split & 1 != 0);
                    for j in 1..n {
                        let t = factor(a.vertex,b.vertex,j);
                        let vertex = first + if forward { j - 1 } else { n - j - 1 };
                        ring.push(Corner {
                            vertex,
                            uv: a.uv.lerp(b.uv, t),
                        });
                        ring_ca.push(self.attrs.lerp_corner(&c_attrs[ci], &c_attrs[ni], t));
                    }
                }
            }
            let cut = cuts.len();
            let start_face = self.faces.len();
            if cut == 0 {
                self.faces.push(f);
                self.attrs.push_face(&f_attr, &c_attrs);
            } else if sides == 4 && cut == 2 && cuts[1].0 - cuts[0].0 == 2 {
                ensure!(self.faces.len() + n <= LIMIT, "strip budget exceeded");
                let first = cuts[0].1;
                let second = cuts[1].1;
                for j in 0..n {
                    let indices = [first+j, first+j+1, (second+n-j-1)%ring.len(), (second+n-j)%ring.len()];
                    self.faces.push(f.child(indices.map(|k| ring[k])));
                    self.attrs.push_face(&f_attr,&indices.map(|k| ring_ca[k].clone()));
                }
            } else if cut == sides && sides <= 4 && flag(op, "use_grid_fill", true) {
                ensure!(
                    self.positions.len() + n * n <= LIMIT && self.faces.len() + n * n <= LIMIT,
                    "grid budget exceeded"
                );
                self.grid(&f, &f_attr, &ring, &ring_ca, n);
            } else if flag(op, "ring_only", false)
                || (cut == 1 && flag(op, "keep_single_edge_face", true))
            {
                self.faces.push(f.child(ring));
                self.attrs.push_face(&f_attr, &ring_ca);
            } else {
                ensure!(
                    self.faces.len() + ring.len() <= LIMIT,
                    "fan budget exceeded"
                );
                let inv = 1.0 / sides as f32;
                let p = f
                    .corners
                    .iter()
                    .map(|c| self.positions[c.vertex])
                    .sum::<Vec3>()
                    * inv;
                let uv = f.corners.iter().map(|c| c.uv).sum::<Vec2>() * inv;
                let vert_sources: Vec<(usize, f32)> =
                    f.corners.iter().map(|c| (c.vertex, inv)).collect();
                let center = Corner {
                    vertex: self.add_bary(&vert_sources, p),
                    uv,
                };
                let ca_sources: Vec<(&[attrs::AttrElem], f32)> =
                    c_attrs.iter().map(|row| (row.as_slice(), inv)).collect();
                let center_ca = self.attrs.bary_corner(&ca_sources);
                for i in 0..ring.len() {
                    let ni = (i + 1) % ring.len();
                    self.faces.push(f.child([ring[i], ring[ni], center]));
                    self.attrs.push_face(
                        &f_attr,
                        &[ring_ca[i].clone(), ring_ca[ni].clone(), center_ca.clone()],
                    );
                }
            }
            if cut != 0 && let Some(tags) = &mut tags {
                tags.face_groups.push(start_face..self.faces.len());
            }
        }
        let smoothness = number(op, "smoothness", 0.);
        if smoothness != 0. {
            self.rebuild(&FxHashSet::default());
            self.relax(&(start..self.positions.len()).collect(), smoothness, 1);
        }
        let strength = number(op, "fractal", 0.);
        if strength != 0. {
            let normals = self.normals();
            let seed = seed(op)?;
            for (p, &normal) in self.positions.iter_mut().zip(&normals).skip(start) {
                *p += normal * (strength * deform::noise(*p, seed));
            }
        }
        Ok(())
    }

    fn grid(
        &mut self,
        f: &Face,
        f_attr: &[attrs::AttrElem],
        ring: &[Corner],
        ring_ca: &[Vec<attrs::AttrElem>],
        n: usize,
    ) {
        let tri = f.corners.len() == 3;
        let mut last = ring[..=n].to_vec();
        let mut last_ca = ring_ca[..=n].to_vec();
        for j in 1..=n {
            let width = if tri { n - j } else { n };
            let left_idx = ring.len() - j;
            let right_idx = n + j;
            let left = ring[left_idx];
            let right = ring[right_idx];
            let left_ca = &ring_ca[left_idx];
            let right_ca = &ring_ca[right_idx];
            let mut row = vec![left];
            let mut row_ca = vec![left_ca.clone()];
            for i in 1..width {
                if j == n {
                    row.push(ring[3 * n - i]);
                    row_ca.push(ring_ca[3 * n - i].clone());
                    continue;
                }
                let t = i as f32 / width as f32;
                let p = self.positions[left.vertex].lerp(self.positions[right.vertex], t);
                let vertex = self.add_lerp(left.vertex, right.vertex, t, p);
                row.push(Corner {
                    vertex,
                    uv: left.uv.lerp(right.uv, t),
                });
                row_ca.push(self.attrs.lerp_corner(left_ca, right_ca, t));
            }
            if width > 0 {
                row.push(right);
                row_ca.push(right_ca.clone());
            }
            for i in 0..width {
                if tri {
                    self.faces.push(f.child([last[i], last[i + 1], row[i]]));
                    self.attrs.push_face(
                        f_attr,
                        &[last_ca[i].clone(), last_ca[i + 1].clone(), row_ca[i].clone()],
                    );
                    self.faces
                        .push(f.child([row[i], last[i + 1], row[i + 1]]));
                    self.attrs.push_face(
                        f_attr,
                        &[
                            row_ca[i].clone(),
                            last_ca[i + 1].clone(),
                            row_ca[i + 1].clone(),
                        ],
                    );
                } else {
                    self.faces
                        .push(f.child([last[i], last[i + 1], row[i + 1], row[i]]));
                    self.attrs.push_face(
                        f_attr,
                        &[
                            last_ca[i].clone(),
                            last_ca[i + 1].clone(),
                            row_ca[i + 1].clone(),
                            row_ca[i].clone(),
                        ],
                    );
                }
            }
            if tri {
                self.faces
                    .push(f.child([last[width], last[width + 1], row[width]]));
                self.attrs.push_face(
                    f_attr,
                    &[
                        last_ca[width].clone(),
                        last_ca[width + 1].clone(),
                        row_ca[width].clone(),
                    ],
                );
            }
            last = row;
            last_ca = row_ca;
        }
    }
}