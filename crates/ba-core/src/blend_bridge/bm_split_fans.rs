use super::{BMesh, NIL};
use crate::bmesh::EditSelection;
use rustc_hash::FxHashSet;

impl BMesh {
    pub(super) fn split_selected_fans(&mut self, selection: &EditSelection, vertices: bool) {
        let selected = |d: usize, i: usize| selection.flags[d][i] != 0 && selection.hidden[d][i] == 0;
        let original_edges = self.edges.len();
        if vertices {
            for (i, vert) in self.verts.items.iter_mut().enumerate() {
                vert.tag = selected(0, i);
            }
        }
        for (i, edge) in self.edges.items.iter_mut().enumerate() {
            let [a, b] = edge.v.map(|v| v as usize);
            edge.tag = if vertices {
                edge.l != NIL && selection.hidden[1][i] == 0 && (selected(0, a) || selected(0, b))
            } else {
                selected(1, i)
            };
            if edge.tag && (!vertices || !self.verts.items[a].tag && !self.verts.items[b].tag) {
                self.verts.items[a].tag = true;
                self.verts.items[b].tag = true;
            }
        }
        for i in 0..original_edges {
            if !self.edges.items[i].tag { continue; }
            for end in 0..2 {
                let v = self.edges.items[i].v[end];
                if self.verts.items[v as usize].tag {
                    self.verts.items[v as usize].tag = false;
                    self.split_fan_edges(v);
                }
            }
        }
        if vertices {
            for i in 0..self.edges.len() {
                if !self.edges.alive[i] || self.edges.items[i].l != NIL { continue; }
                for end in 0..2 {
                    let v = self.edges.items[i].v[end];
                    let src = self.verts.items[v as usize].src as usize;
                    if selected(0, src) && self.disk_next(i as u32, v) != i as u32 {
                        self.separate_disks(v);
                    }
                }
            }
        }
    }

    fn split_fan_edges(&mut self, v: u32) {
        let mut cut = Vec::new();
        for e in self.edges_of_vert(v) {
            if !self.edges.items[e as usize].tag { continue; }
            let mut copies = Vec::new();
            loop {
                let edge = &self.edges.items[e as usize];
                let l = edge.l;
                if l == NIL || self.loops.items[l as usize].radial_next == l { break; }
                let source = edge.clone();
                let copy = self.edge_create(source.v[0], source.v[1]);
                let target = &mut self.edges.items[copy as usize];
                target.src = source.src;
                target.smooth = source.smooth;
                target.seam = source.seam;
                target.weight = source.weight;
                target.tag = source.tag;
                self.radial_remove(e, l);
                self.loops.items[l as usize].e = copy;
                self.radial_append(copy, l);
                copies.push(copy);
            }
            if !copies.is_empty() {
                copies.reverse();
                copies.insert(0, e);
                cut.push(copies);
            }
        }
        self.separate_disks(v);
        // Some pairs still touch both same vertices after the fan split. Blender
        // splices those pairs back together in reverse separation order.
        for copies in cut.into_iter().rev() {
            for (i, &target) in copies.iter().enumerate() {
                if !self.edges.alive[target as usize] { continue; }
                for &source in &copies[i+1..] {
                    if self.edges.alive[source as usize] && self.edges.items[source as usize].v == self.edges.items[target as usize].v {
                        while self.edges.items[source as usize].l != NIL {
                            let l = self.edges.items[source as usize].l;
                            self.radial_remove(source, l);
                            self.loops.items[l as usize].e = target;
                            self.radial_append(target, l);
                        }
                        self.edge_kill(source);
                    }
                }
            }
        }
    }

    fn separate_disks(&mut self, v: u32) {
        let mut unseen: FxHashSet<_> = self.edges_of_vert(v).into_iter().collect();
        let mut stack = Vec::new();
        let mut fan = Vec::new();
        while !unseen.is_empty() {
            let first = self.verts.items[v as usize].e;
            unseen.remove(&first);
            stack.push(first);
            while let Some(e) = stack.pop() {
                fan.push(e);
                for l in self.loops_of_edge(e) {
                    let lp = &self.loops.items[l as usize];
                    let adjacent = if lp.v == v { lp.prev } else { lp.next };
                    let edge = self.loops.items[adjacent as usize].e;
                    if unseen.remove(&edge) { stack.push(edge); }
                }
            }
            if unseen.is_empty() { break; }
            let copy = self.vert_create(self.verts.items[v as usize].co, v);
            for e in fan.drain(..).rev() {
                for l in self.loops_of_edge(e) {
                    let corner = &self.loops.items[l as usize];
                    let moved = if corner.v == v { l } else { corner.next };
                    if self.loops.items[moved as usize].v == v {
                        self.loops.items[moved as usize].v = copy;
                    }
                }
                let side = self.disk_side(e, v);
                self.disk_remove(e, v);
                self.edges.items[e as usize].v[side] = copy;
                self.disk_append(e, copy);
            }
        }
    }
}
