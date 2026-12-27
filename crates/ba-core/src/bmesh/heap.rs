//! `BLI_heap`, keyed by dense element ids.

// BLI_heap bubbles up an equal insertion, but does not sink an equal
// replacement. The tie order controls both the output face slots and loops.
pub(crate) struct Heap {
    tree: Vec<usize>,
    indices: Vec<usize>,
    cost: Vec<f32>,
}
impl Heap {
    pub(crate) fn new(size: usize) -> Self {
        Self {
            tree: Vec::with_capacity(size),
            indices: vec![usize::MAX; size],
            cost: vec![f32::INFINITY; size],
        }
    }
    fn swap(&mut self, a: usize, b: usize) {
        self.tree.swap(a, b);
        self.indices[self.tree[a]] = a;
        self.indices[self.tree[b]] = b;
    }
    fn up(&mut self, mut i: usize) {
        while i > 0 {
            let p = (i - 1) / 2;
            if self.cost[self.tree[p]] < self.cost[self.tree[i]] {
                break;
            }
            self.swap(i, p);
            i = p;
        }
    }
    fn down(&mut self, mut i: usize) {
        loop {
            let mut next = i;
            for j in [2 * i + 1, 2 * i + 2] {
                if j < self.tree.len() && self.cost[self.tree[j]] < self.cost[self.tree[next]] {
                    next = j;
                }
            }
            if i == next {
                break;
            }
            self.swap(i, next);
            i = next;
        }
    }
    pub(crate) fn insert(&mut self, id: usize, cost: f32) {
        let i = self.tree.len();
        self.indices[id] = i;
        self.cost[id] = cost;
        self.tree.push(id);
        self.up(i);
    }
    pub(crate) fn update(&mut self, id: usize, cost: f32) {
        let i = self.indices[id];
        if i == usize::MAX {
            return;
        }
        let old = std::mem::replace(&mut self.cost[id], cost);
        if cost < old {
            self.up(i);
        }
        if cost > old {
            self.down(i);
        }
    }
    pub(crate) fn top(&self, limit: f32) -> Option<usize> {
        self.tree
            .first()
            .copied()
            .filter(|&id| self.cost[id] < limit)
    }
    /// The stored key of an element, queued or not.
    pub(crate) fn cost(&self, id: usize) -> f32 {
        self.cost[id]
    }
    pub(crate) fn contains(&self, id: usize) -> bool {
        self.indices[id] != usize::MAX
    }
    /// `BLI_heap_remove`: bubble to the root, then pop.
    pub(crate) fn remove(&mut self, id: usize) {
        let mut i = self.indices[id];
        if i == usize::MAX {
            return;
        }
        while i > 0 {
            let p = (i - 1) / 2;
            self.swap(p, i);
            i = p;
        }
        self.pop();
    }
    pub(crate) fn pop(&mut self) {
        self.swap(0, self.tree.len() - 1);
        self.indices[self.tree.pop().unwrap()] = usize::MAX;
        self.down(0);
    }
}

