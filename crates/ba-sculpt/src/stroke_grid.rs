use std::{collections::HashMap, sync::Arc};

pub(super) struct GridLayout {
    pub side:usize,
    pub vertices:Arc<Vec<usize>>,
    pub faces:Vec<i32>,
    pub corners:Vec<i32>,
}

struct CageEdge {
    ends:[i32;2],
    /// The two corner grids, ordered by the oriented cage edge's endpoints.
    halves:Vec<[usize;2]>,
}

pub(super) struct GridAdjacency<'a> {
    pub layout:&'a GridLayout,
    edges:Vec<CageEdge>,
    vertex_edges:Vec<Vec<usize>>,
    vertex_grids:Vec<Vec<usize>>,
    next_grid:Vec<usize>,
    prev_grid:Vec<usize>,
    corner_edges:Vec<usize>,
    boundary_verts:Vec<bool>,
}

fn key(a:i32,b:i32)->[i32;2] {[a.min(b),a.max(b)]}

impl<'a> GridAdjacency<'a> {
    pub fn new(layout:&'a GridLayout)->Self {
        let vertices=layout.corners.iter().copied().max().map_or(0,|v|v as usize+1);
        let mut edges = Vec::<CageEdge>::new();
        let mut edge_ids = HashMap::with_capacity(layout.corners.len() / 2);
        let mut vertex_grids=vec![Vec::new();vertices];
        let mut vertex_edges=vec![Vec::new();vertices];
        let mut next_grid=vec![0;layout.corners.len()];
        let mut prev_grid=vec![0;layout.corners.len()];
        let mut corner_edges=vec![0;layout.corners.len()];
        for face in layout.faces.windows(2) {
            let (start,end)=(face[0] as usize,face[1] as usize);
            for g in start..end {
                let next=if g+1==end{start}else{g+1};
                let prev=if g==start{end-1}else{g-1};
                let a=layout.corners[g];
                vertex_grids[a as usize].push(g);
                next_grid[g]=next;
                prev_grid[g]=prev;
                let b = layout.corners[next];
                let e = *edge_ids.entry(key(a, b)).or_insert_with(|| {
                    let id = edges.len();
                    edges.push(CageEdge { ends: [a, b], halves: Vec::new() });
                    id
                });
                corner_edges[g] = e;
                let edge = &mut edges[e];
                edge.halves.push(if edge.ends[0] == a { [g, next] } else { [next, g] });
            }
        }
        let mut boundary_verts=vec![false;vertices];
        for (e,edge) in edges.iter().enumerate() {
            for &v in &edge.ends {
                vertex_edges[v as usize].push(e);
                boundary_verts[v as usize]|=edge.halves.len()==1;
            }
        }
        // The CCG converter supplies only face vertices to OpenSubdiv. Its
        // vertex fans therefore start at the first face or the outgoing
        // boundary edge, not at the first authored mesh edge.
        let mut fan = Vec::new();
        for (v, (grids, incident)) in vertex_grids.iter().zip(&mut vertex_edges).enumerate() {
            if incident.iter().any(|&e| {
                let halves = &edges[e].halves;
                halves.len() > 2 || halves.len() == 2
                    && (next_grid[halves[0][0]] == halves[0][1])
                        == (next_grid[halves[1][0]] == halves[1][1])
            }) {
                continue;
            }
            let start = if grids.len() == incident.len() {
                grids.first().copied()
            } else if grids.len() + 1 == incident.len() {
                grids.iter().copied().find(|&g| edges[corner_edges[g]].halves.len() == 1)
            } else {
                None
            };
            let Some(mut g) = start else { continue; };
            fan.clear();
            fan.push(corner_edges[g]);
            while fan.len() < incident.len() {
                let next = corner_edges[prev_grid[g]];
                if fan.contains(&next) { break; }
                fan.push(next);
                if fan.len() == incident.len() { break; }
                let CageEdge { ends, halves } = &edges[next];
                let [first, second] = halves.as_slice() else { break; };
                let endpoint = usize::from(ends[1] as usize == v);
                let (a, b) = (first[endpoint], second[endpoint]);
                if a == g { g = b; }
                else if b == g { g = a; }
                else { break; }
            }
            if fan.len() == incident.len() {
                incident.copy_from_slice(&fan);
            }
        }
        Self{layout,edges,vertex_edges,vertex_grids,next_grid,prev_grid,corner_edges,boundary_verts}
    }

    fn xyz(&self,row:usize)->(usize,usize,usize) {
        let side=self.layout.side;
        (row/(side*side),row%side,row/side%side)
    }

    fn row(&self,g:usize,x:usize,y:usize)->usize {
        let side=self.layout.side;
        (g*side+y)*side+x
    }

    fn edge_index(&self,g:usize,x:usize)->usize {
        self.corner_edges[if x+1==self.layout.side{g}else{self.prev_grid[g]}]
    }

    pub fn is_boundary(&self,row:usize)->bool {
        let (g,x,y)=self.xyz(row);
        let last=self.layout.side-1;
        match (x==last,y==last) {
            (true,true)=>self.boundary_verts[self.layout.corners[g] as usize],
            (false,false)=>false,
            _=>self.edges[self.edge_index(g,x)].halves.len()==1,
        }
    }

    fn edge_row(&self,edge:&CageEdge,halves:[usize;2],index:usize)->usize {
        let side=self.layout.side;
        let last=side-1;
        let (a,b)=(halves[0],halves[1]);
        if self.next_grid[a] == b {
            if index<side{self.row(a,last,last-index)}else{self.row(b,index-side,last)}
        }else if index<side{self.row(a,last-index,last)}else{self.row(b,last,index-side)}
    }

    /// Fill this chart's ordered regular neighbors and its coincident chart rows separately.
    pub fn neighbors(&self,row:usize,unique:&mut Vec<usize>,duplicates:&mut Vec<usize>) {
        unique.clear();duplicates.clear();
        let (g,x,y)=self.xyz(row);
        let side=self.layout.side;
        let last=side-1;
        if x==0 && y==0 {
            let f=self.layout.faces.partition_point(|&offset|offset<=g as i32)-1;
            for other in self.layout.faces[f] as usize..self.layout.faces[f+1] as usize {
                unique.push(self.row(other,1,0));
                if other!=g{duplicates.push(self.row(other,0,0));}
            }
        }else if x==last && y==last {
            let vertex=self.layout.corners[g];
            for &e in &self.vertex_edges[vertex as usize] {
                let edge=&self.edges[e];
                unique.push(self.edge_row(edge,edge.halves[0],if edge.ends[0]==vertex{1}else{2*side-2}));
            }
            for &other in &self.vertex_grids[vertex as usize] {
                if other!=g{duplicates.push(self.row(other,last,last));}
            }
        }else if x==last || y==last {
            let edge=&self.edges[self.edge_index(g,x)];
            let (mut i,endpoint)=if x==last{(last-y,edge.ends[0])}else{(side+x,edge.ends[1])};
            if self.layout.corners[g]!=endpoint{i=2*side-1-i;}
            let middle=i==last || i==side;
            unique.extend([0,0]);
            for &pair in &edge.halves {
                let at=self.edge_row(edge,pair,i);
                let (other,u,v)=self.xyz(at);
                unique.push(if u==last{self.row(other,u-1,v)}else{self.row(other,u,v-1)});
                if other==g {
                    unique[0]=self.edge_row(edge,pair,i-if i==side{2}else{1});
                    unique[1]=self.edge_row(edge,pair,i+if i==last{2}else{1});
                }else{duplicates.push(at);}
                if middle{duplicates.push(self.edge_row(edge,pair,2*side-1-i));}
            }
        }else if x==0 {
            unique.extend([row-side,row+side,row+1,self.row(self.prev_grid[g],y,1)]);
            duplicates.push(self.row(self.prev_grid[g],y,0));
        }else if y==0 {
            unique.extend([row-1,row+1,row+side,self.row(self.next_grid[g],1,x)]);
            duplicates.push(self.row(self.next_grid[g],0,x));
        }else {
            unique.extend([row-side,row+side,row-1,row+1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_neighbors_follow_the_same_edge_across_opposed_chart_axes() {
        let grid=GridLayout{
            side:3,vertices:Arc::new((0..72).collect()),faces:vec![0,4,8],
            corners:vec![0,1,4,3,1,2,5,4],
        };
        let adjacency=GridAdjacency::new(&grid);
        let active=adjacency.row(1,2,1);
        let (mut nearby,mut duplicates)=(Vec::new(),Vec::new());
        adjacency.neighbors(active,&mut nearby,&mut duplicates);
        assert_eq!(nearby,[adjacency.row(1,2,2),adjacency.row(1,2,0),adjacency.row(1,1,1),adjacency.row(4,1,1)]);
        assert_eq!(duplicates,[adjacency.row(4,1,2)]);
        assert!(!adjacency.is_boundary(active));
        assert!(adjacency.is_boundary(adjacency.row(1,2,2)));

        // Vertex 1's fan runs from its outgoing boundary edge, across
        // the shared edge, to its incoming boundary edge.
        adjacency.neighbors(adjacency.row(1, 2, 2), &mut nearby, &mut duplicates);
        assert_eq!(nearby, [adjacency.row(4, 2, 1), adjacency.row(1, 2, 1), adjacency.row(1, 1, 2)]);
        assert_eq!(duplicates, [adjacency.row(4, 2, 2)]);
    }
}
