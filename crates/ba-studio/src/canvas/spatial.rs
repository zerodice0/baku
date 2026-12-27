use egui::Rect;

#[derive(Default)]
pub(crate) struct Spatial {
    leaves: Vec<(Rect, usize)>,
    branches: Vec<Branch>,
}

struct Branch {
    bounds: Rect,
    split: Split,
}

enum Split {
    Leaf(std::ops::Range<usize>),
    Pair(usize, usize),
}

impl Spatial {
    pub fn rebuild(&mut self, bounds: impl Iterator<Item = Rect>) {
        self.leaves.clear();
        self.branches.clear();
        self.leaves.extend(bounds.enumerate().filter_map(|(i, r)| r.is_finite().then_some((r, i))));
        if !self.leaves.is_empty() {
            let n = self.leaves.len();
            self.partition(0, n);
        }
    }

    fn partition(&mut self, left: usize, right: usize) -> usize {
        let range = left..right;
        let bounds = self.leaves[range.clone()].iter().fold(Rect::NOTHING, |all, (r, _)| all.union(*r));
        let i = self.branches.len();
        self.branches.push(Branch { bounds, split: Split::Leaf(range.clone()) });
        if range.len() > 8 {
            let mid = range.len() / 2;
            let horizontal = bounds.width() >= bounds.height();
            let center = |r: &Rect| if horizontal { r.center().x } else { r.center().y };
            self.leaves[range].select_nth_unstable_by(mid, |(a, _), (b, _)| center(a).total_cmp(&center(b)));
            let a = self.partition(left, left + mid);
            let b = self.partition(left + mid, right);
            self.branches[i].split = Split::Pair(a, b);
        }
        i
    }

    pub fn bounds(&self) -> Option<Rect> { self.branches.first().map(|r| r.bounds) }

    pub fn visit(&self, area: Rect, mut hit: impl FnMut(usize)) {
        if !self.branches.is_empty() { self.visit_branch(0, area, &mut hit); }
    }

    fn visit_branch(&self, i: usize, area: Rect, hit: &mut impl FnMut(usize)) {
        let node = &self.branches[i];
        if !node.bounds.intersects(area) { return; }
        match &node.split {
            Split::Pair(a, b) => { self.visit_branch(*a, area, hit); self.visit_branch(*b, area, hit); }
            Split::Leaf(range) => {
                for (bounds, index) in &self.leaves[range.clone()] {
                    if bounds.intersects(area) { hit(*index); }
                }
            }
        }
    }
}
