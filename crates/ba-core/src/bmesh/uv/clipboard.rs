use glam::DVec2;

#[derive(Debug)]
pub struct ClipboardIsland {
    adjacency: Vec<Vec<usize>>,
    coords: Vec<DVec2>,
}

impl ClipboardIsland {
    pub fn new(adjacency:Vec<Vec<usize>>,coords:Vec<DVec2>)->Self {Self{adjacency,coords}}

    pub fn coordinates(&self)->&[DVec2] {&self.coords}

    pub fn matching_order(&self,dest:&Self)->anyhow::Result<Option<Vec<usize>>> {
        let n=self.adjacency.len();
        if n!=dest.adjacency.len(){return Ok(None);}
        if self.adjacency==dest.adjacency{return Ok(Some((0..n).collect()));}
        if n>=253{return Ok(None);}
        let degree_order=|graph:&Self|{
            let mut indices=(0..n).collect::<Vec<_>>();
            indices.sort_by_key(|&i|graph.adjacency[i].len());
            indices
        };
        let a=degree_order(self);
        let b=degree_order(dest);
        if a.iter().zip(&b).any(|(&i,&j)|self.adjacency[i].len()!=dest.adjacency[j].len()){return Ok(None);}
        let mut order=vec![usize::MAX;n];
        let mut source=vec![false;n];
        let mut left=100_000usize;
        let result=solve(self,dest,&a,&b,&mut source,&mut order,&mut left,n)?;
        Ok(result.then_some(order))
    }
}

fn solve(a:&ClipboardIsland,b:&ClipboardIsland,la:&[usize],lb:&[usize],used:&mut [bool],mapping:&mut [usize],budget:&mut usize,remaining:usize)->anyhow::Result<bool> {
    if remaining==0{return Ok(true);}
    *budget=budget.checked_sub(1).ok_or_else(||anyhow::anyhow!("UV islands are too ambiguous for background clipboard matching"))?;
    let neighbors=|g:&ClipboardIsland,v:usize,w:usize|g.adjacency[v].binary_search(&w).is_ok();
    let mut best:Option<(usize,Vec<usize>)>=None;
    for &i in la.iter().filter(|&&i|!used[i]) {
        let candidates=lb.iter().copied().filter(|&j|mapping[j]==usize::MAX &&
            a.adjacency[i].len()==b.adjacency[j].len() && mapping.iter().enumerate().all(|(q,&p)|p==usize::MAX||neighbors(a,i,p)==neighbors(b,j,q)))
            .collect::<Vec<_>>();
        if candidates.is_empty(){return Ok(false);}
        if best.as_ref().is_none_or(|(_,m)|candidates.len()<m.len()){best=Some((i,candidates));}
    }
    let (i,candidates)=best.unwrap();
    used[i]=true;
    for j in candidates {
        mapping[j]=i;
        if solve(a,b,la,lb,used,mapping,budget,remaining-1)?{return Ok(true);}
        mapping[j]=usize::MAX;
    }
    used[i]=false;
    Ok(false)
}
