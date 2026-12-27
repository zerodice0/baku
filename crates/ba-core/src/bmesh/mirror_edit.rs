use super::{EditSelection, Mesh};
use glam::Vec3;

impl Mesh {
    pub fn edit_mirror_map(&self,state:&EditSelection,axis:usize,topology:bool,limit:f32,mut map:Vec<i32>)->Vec<i32> {
        map.resize(self.positions.len(),0);
        if topology {
            let pairs=topological_pairs(self);
            return selected_pairs(state,map,|i|pairs[i]);
        }
        let (lo,hi)=self.positions.iter().copied().fold((Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY)),
            |(lo,hi),p|(lo.min(p),hi.max(p)));
        let size=hi-lo;
        let sort=if size.x>=size.y && size.x>=size.z {0}else if size.y>=size.z {1}else{2};
        let mut order:Vec<_>=(0..self.positions.len()).collect();
        order.sort_by(|&a,&b|self.positions[a][sort].total_cmp(&self.positions[b][sort]));
        let limit2=limit*limit;
        selected_pairs(state,map,|i| {
            let mut target=self.positions[i];
            target[axis]=-target[axis];
            let upper=target[sort]+limit;
            let low=order.partition_point(|&j|self.positions[j][sort]<target[sort]-limit);
            order[low..].iter().copied().take_while(|&j|self.positions[j][sort]<=upper)
                .filter_map(|v| {
                    let d=target.distance_squared(self.positions[v]);
                    (d<limit2).then_some((v,d))
                }).min_by(|a,b|a.1.total_cmp(&b.1).then(a.0.cmp(&b.0))).map_or(-1,|(i,_)|i as i32)
        })
    }
}

fn selected_pairs(state:&EditSelection,mut map:Vec<i32>,pair:impl Fn(usize)->i32)->Vec<i32> {
    for (i,&flag) in state.flags[0].iter().enumerate() {
        if flag==0 {continue;}
        let j=pair(i);
        map[i]=j;
        if j>=0 {map[j as usize]=i as i32;}
    }
    map
}

fn topological_pairs(mesh:&Mesh)->Vec<i32> {
    let n=mesh.positions.len();
    let mut hash=vec![0u32;n];
    for e in &mesh.edges {for &v in e {hash[v]+=1;}}
    let mut last=hash.clone();
    let (mut previous_verts,mut previous_edges)=(0,0);
    for pass in 1u32.. {
        let mut edge_count=0;
        for &[a,b] in &mesh.edges {
            hash[a]=hash[a].wrapping_add(last[b].wrapping_mul(pass));
            hash[b]=hash[b].wrapping_add(last[a].wrapping_mul(pass));
            edge_count+=usize::from(hash[a]!=hash[b]);
        }
        // Blender's count pass compares sort-slot addresses, so it preserves pool order.
        let vert_count=1+hash.windows(2).filter(|w|w[0]!=w[1]).count();
        if vert_count<=previous_verts && edge_count<=previous_edges {break;}
        previous_verts=vert_count;previous_edges=edge_count;
        last.copy_from_slice(&hash);
    }
    let mut order:Vec<_>=(0..n).collect();
    order.sort_unstable_by_key(|&i|hash[i]);
    let mut map=vec![-1;n];
    for group in order.chunk_by(|&a,&b|hash[a]==hash[b]) {
        match *group {
            [a]=>map[a]=a as i32,
            [a,b]=>{map[a]=b as i32;map[b]=a as i32;}
            _=>(),
        }
    }
    map
}
