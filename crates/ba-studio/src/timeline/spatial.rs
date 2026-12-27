use super::Bounds;

/// Flat bounding-volume hierarchy. Leaves store indices into immutable editor data.
#[derive(Default)]
pub(crate) struct Spatial(Vec<Node>);

struct Node {
    bounds: Bounds,
    end: usize,
    item: Option<usize>,
}

impl Spatial {
    pub fn new(entries: impl IntoIterator<Item = (usize, Bounds)>) -> Self {
        let mut entries: Vec<_> = entries.into_iter().collect();
        if entries.is_empty() { return Self::default(); }
        let mut nodes = Vec::with_capacity(entries.len() * 2 - 1);
        Self::build(&mut nodes, &mut entries);
        Self(nodes)
    }

    fn build(nodes: &mut Vec<Node>, entries: &mut [(usize, Bounds)]) {
        let bounds = entries.iter().skip(1).fold(entries[0].1, |a, &(_, b)| Bounds {
            x: [a.x[0].min(b.x[0]), a.x[1].max(b.x[1])],
            y: [a.y[0].min(b.y[0]), a.y[1].max(b.y[1])],
        });
        let parent = nodes.len();
        let len = entries.len();
        let item = (len == 1).then_some(entries[0].0);
        nodes.push(Node { bounds, end: parent + 1, item });
        if len > 1 {
            // Split by finite centers, not by the extent of a linear extrapolation,
            // whose bounds can span the entire time or value axis.
            let midpoint=|[a,b]:[f32;2]|match (a.is_finite(),b.is_finite()){
                (true,true)=>0.5*a+0.5*b,(true,false)=>a,(false,true)=>b,_=>0.,
            };
            let center=|b:Bounds|[midpoint(b.x),midpoint(b.y)];
            let (low,high)=entries.iter().map(|(_,b)|center(*b)).fold(
                ([f32::INFINITY;2],[f32::NEG_INFINITY;2]),|(a,b),c|
                    (std::array::from_fn(|i|a[i].min(c[i])),std::array::from_fn(|i|b[i].max(c[i]))));
            let axis=usize::from(high[0]-low[0]<high[1]-low[1]);
            let half = len / 2;
            entries.select_nth_unstable_by(half, |a,b|center(a.1)[axis].total_cmp(&center(b.1)[axis]));
            let (left, right) = entries.split_at_mut(half);
            Self::build(nodes, left);
            Self::build(nodes, right);
            nodes[parent].end = nodes.len();
        }
    }

    pub fn visible(&self, region: Bounds) -> impl Iterator<Item = usize> + '_ {
        let mut i = 0;
        std::iter::from_fn(move || {
            while let Some(n) = self.0.get(i) {
                if n.bounds.overlaps(region) {
                    i += 1;
                    if let Some(item) = n.item { return Some(item); }
                } else {
                    i = n.end;
                }
            }
            None
        })
    }
}
