use super::*;
use ba_core::bmesh::uv::ClipboardIsland;

struct Island {
    graph:ClipboardIsland,
    corners:Vec<Vec<usize>>,
}

fn islands(m:&Uv,s:Settings)->Vec<Island> {
    let len=m.coords.len();
    let mut per_vertex=vec![Vec::new();m.mesh.positions.len()];
    let mut owner=vec![usize::MAX;len];
    let mut group=vec![usize::MAX;len];
    let mut members=Vec::new();
    for f in 0..m.visible.len() {
        if !m.visible[f] {continue;}
        for c in m.range(f).filter(|&i|m.selected(f,i,s)){
            owner[c]=f;
            per_vertex[m.mesh.corner_verts[c] as usize].push(c);
        }
    }
    for mut row in per_vertex {
        while let Some(last)=row.pop() {
            let mut together=Vec::new();
            row.retain(|&i| {
                if m.coords[i].abs_diff_eq(m.coords[last],0.0001){together.push(i);false}else{true}
            });
            together.push(last);
            for &i in &together {group[i]=members.len();}
            members.push(together);
        }
    }
    let mut seen=vec![false;m.visible.len()];
    let mut labels=vec![usize::MAX;members.len()];
    let mut result=Vec::new();
    for seed in 0..seen.len() {
        if seen[seed]||m.range(seed).all(|i|owner[i]==usize::MAX){continue;}
        let mut stack=vec![seed];
        let mut faces=Vec::new();
        let mut units=Vec::new();
        seen[seed]=true;
        while let Some(f)=stack.pop(){
            faces.push(f);
            for i in m.range(f) {
                let g=group[i];
                if g==usize::MAX {continue;}
                let row=&members[g];
                if row[0]==i {labels[g]=units.len();units.push(g);}
                for &c in row {
                    let f=owner[c];
                    if !seen[f]{seen[f]=true;stack.push(f);}
                }
            }
        }
        let mut graph=vec![Vec::new();units.len()];
        for f in faces {
            let range=m.range(f);
            for i in range.clone() {
                let j=if i+1==range.end {range.start}else{i+1};
                if group[i]==usize::MAX||group[j]==usize::MAX {continue;}
                let [a,b]=[labels[group[i]],labels[group[j]]];
                if a!=b {graph[a].push(b);graph[b].push(a);}
            }
        }
        for row in &mut graph {row.sort_unstable();row.dedup();}
        let coords=units.iter().map(|&g|m.coords[members[g][0]]).collect();
        let corners=units.into_iter().map(|g|std::mem::take(&mut members[g])).collect();
        result.push(Island{graph:ClipboardIsland::new(graph,coords),corners});
    }
    result
}

pub(super) fn copy(e:&mut NativeEngine,_:&Kw,t:&Targets)->Rna<&'static str> {
    let s=Settings::read(e)?;
    let selected=load(e,t,s)?.iter().flat_map(|m|islands(m,s)).map(|i|i.graph).collect();
    e.uv_copy_islands(selected);
    OK
}

pub(super) fn paste(e:&mut NativeEngine,_:&Kw,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let Some(source)=e.uv_clipboard() else {return OK;};
    let s=Settings::read(e)?;
    let mut matched=false;
    let (mut skipped,mut total)=(0,0);
    for mut m in load(e,t,s)? {
        let mut changed=false;
        for i in islands(&m,s) {
            total+=1;
            let mut abandoned=false;
            for src in source.iter(){
                match src.matching_order(&i.graph) {
                    Ok(Some(order))=>{
                        for (corners,j) in i.corners.iter().zip(order) {
                            for &c in corners {m.coords[c]=src.coordinates()[j];}
                        }
                        changed=true;
                        abandoned=false;
                        break;
                    }
                    Ok(None)=>{},
                    Err(_)=>abandoned=true,
                }
            }
            skipped+=usize::from(abandoned);
        }
        if changed {m.save_uv(e)?;matched=true;}
    }
    if skipped!=0 {
        reports.push(format!("Skipped {skipped} of {total} island(s), geometry was too complicated to detect a match"));
    }
    if matched {OK}else{CANCEL}
}
