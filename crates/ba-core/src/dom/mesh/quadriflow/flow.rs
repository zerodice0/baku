// SPDX-FileCopyrightText: 2006 Stephan Diederich
// SPDX-FileCopyrightText: 2024 Blender Authors
// SPDX-License-Identifier: MIT

use super::topology::NONE;
use glam::IVec2;
use std::collections::VecDeque;

struct Arc { from: usize, to: usize, cap: i32, residual: i32, variable: Option<usize> }

pub(super) struct Flow { out: Vec<Vec<usize>>, edges: Vec<Arc> }

impl Flow {
    pub fn new(n: usize, arcs: usize) -> Self { Self { out: vec![Vec::new(); n], edges: Vec::with_capacity(arcs * 2) } }

    pub fn add(&mut self, from: usize, to: usize, cap: i32, reverse: i32, variable: Option<usize>) {
        for (a,b,c) in [(from,to,cap),(to,from,reverse)] {
            self.out[a].push(self.edges.len());
            self.edges.push(Arc { from:a,to:b,cap:c,residual:c,variable });
        }
    }

    fn augment(&mut self, e: usize, amount: i32) {
        self.edges[e].residual -= amount;
        self.edges[e ^ 1].residual += amount;
    }

    fn small(&mut self) -> i32 {
        let n = self.out.len();
        let sink = n-1;
        let mut via = vec![NONE; n];
        let mut queue = Vec::new();
        let mut total = 0;
        loop {
            via.fill(NONE);
            queue.clear();
            queue.push(0);
            let mut i = 0;
            while i < queue.len() && via[sink] == NONE {
                let a = queue[i];
                i += 1;
                for &e in &self.out[a] {
                    let b = self.edges[e].to;
                    if b != 0 && via[b] == NONE && self.edges[e].residual > 0 {
                        via[b] = e;
                        queue.push(b);
                        if b == sink { break; }
                    }
                }
            }
            if via[sink] == NONE { return total; }
            let mut b = sink;
            while b != 0 {
                let e = via[b];
                b = self.edges[e].from;
                self.augment(e, 1);
            }
            total += 1;
        }
    }

    pub fn run(&mut self, supply: i32, deltas: &mut [IVec2]) -> i32 {
        let total = if supply < 20 { self.small() } else { Boykov::new(self).run() };
        for &e in self.out.iter().flatten() {
            let edge = &self.edges[e];
            if let Some(v) = edge.variable {
                let used = edge.cap - edge.residual;
                if used > 0 && (supply < 20 || edge.cap > 0) {
                    deltas[v / 2][v % 2] += if e & 1 == 0 { -used } else { used };
                }
            }
        }
        total
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side { Free, Source, Sink }

#[derive(Clone, Copy)]
struct Node { side: Side, time: usize, distance: usize, parent: usize, active: bool }

struct Boykov<'a> {
    net: &'a mut Flow,
    nodes: Vec<Node>,
    active: VecDeque<usize>,
    orphan: VecDeque<usize>,
    child: VecDeque<usize>,
    terminal: usize,
    last: usize,
    cursor: usize,
    time: usize,
    total: i32,
}

impl<'a> Boykov<'a> {
    fn new(net: &'a mut Flow) -> Self {
        let n = net.out.len();
        let mut nodes = vec![Node { side:Side::Free,time:0,distance:0,parent:NONE,active:false }; n];
        nodes[0].side = Side::Source;
        nodes[0].time = 1;
        nodes[n-1].side = Side::Sink;
        nodes[n-1].time = 1;
        Self { net,nodes,active:VecDeque::new(),orphan:VecDeque::new(),child:VecDeque::new(),terminal:n-1,last:NONE,cursor:0,time:1,total:0 }
    }

    fn activate(&mut self, v: usize) {
        if self.nodes[v].active {
            if self.last == v { self.last = NONE; }
        } else {
            self.nodes[v].active = true;
            self.active.push_back(v);
        }
    }

    fn start(&mut self, v: usize, e: usize, side: Side) {
        self.nodes[v].side = side;
        self.nodes[v].parent = e;
        self.nodes[v].distance = 1;
        self.nodes[v].time = 1;
        self.activate(v);
    }

    fn direct(&mut self) {
        for i in 0..self.net.out[0].len() {
            let e = self.net.out[0][i];
            let v = self.net.edges[e].to;
            let cap = self.net.edges[e].residual;
            if v == self.terminal {
                self.total += cap;
                self.net.edges[e].residual = 0;
                continue;
            }
            if let Some(f) = self.net.out[v].iter().copied().find(|&f| self.net.edges[f].to == self.terminal) {
                let available = self.net.edges[f].residual;
                if cap > available { self.start(v,e,Side::Source); }
                else if available > 0 { self.start(v,f,Side::Sink); }
                let amount = cap.min(available);
                self.net.edges[e].residual -= amount;
                self.net.edges[f].residual -= amount;
                self.total += amount;
            } else if cap > 0 { self.start(v,e,Side::Source); }
        }
        for i in 0..self.net.out[self.terminal].len() {
            let e = self.net.out[self.terminal][i] ^ 1;
            if self.net.edges[e].residual > 0 { self.start(self.net.edges[e].from,e,Side::Sink); }
        }
    }

    fn grow(&mut self) -> Option<usize> {
        while let Some(&v) = self.active.front() {
            if self.nodes[v].parent == NONE && v != 0 && v != self.terminal {
                self.active.pop_front(); self.nodes[v].active = false; continue;
            }
            if self.last != v { self.last = v; self.cursor = 0; }
            let node = self.nodes[v];
            while self.cursor < self.net.out[v].len() {
                let mut e = self.net.out[v][self.cursor];
                if node.side == Side::Sink { e ^= 1; }
                let arc = &self.net.edges[e];
                if arc.residual > 0 {
                    let u = if node.side == Side::Source { arc.to } else { arc.from };
                    let other = self.nodes[u];
                    if other.side == Side::Free {
                        self.nodes[u].side = node.side;
                        self.nodes[u].parent = e;
                        self.nodes[u].distance = node.distance + 1;
                        self.nodes[u].time = node.time;
                        self.activate(u);
                    } else if other.side != node.side { return Some(e); }
                    else if other.time <= node.time && other.distance > node.distance + 1 {
                        self.nodes[u].parent = e;
                        self.nodes[u].distance = node.distance + 1;
                        self.nodes[u].time = node.time;
                    }
                }
                self.cursor += 1;
            }
            self.active.pop_front();
            self.nodes[v].active = false;
            self.last = NONE;
        }
        None
    }

    fn backward(&self, e: usize, side: Side) -> usize {
        if side == Side::Source { self.net.edges[e].from } else { self.net.edges[e].to }
    }

    fn connect(&mut self, edge: usize) {
        let ends = [(self.net.edges[edge].from,0,Side::Source),(self.net.edges[edge].to,self.terminal,Side::Sink)];
        let mut amount = self.net.edges[edge].residual;
        for (mut v,end,side) in ends {
            while v != end {
                let e = self.nodes[v].parent;
                amount = amount.min(self.net.edges[e].residual);
                v = self.backward(e,side);
            }
        }
        self.net.augment(edge,amount);
        for (mut v,end,side) in ends {
            while v != end {
                let e = self.nodes[v].parent;
                self.net.augment(e,amount);
                if self.net.edges[e].residual == 0 {
                    self.nodes[v].parent = NONE;
                    self.orphan.push_front(v);
                }
                v = self.backward(e,side);
            }
        }
        self.total += amount;
    }

    fn distance(&mut self, v: usize, end: usize, side: Side) -> Option<usize> {
        let mut u = v;
        let mut d = 0;
        loop {
            let node = self.nodes[u];
            if node.time == self.time { d += node.distance; break; }
            if u == end { self.nodes[u].time = self.time; break; }
            if node.parent == NONE { return None; }
            u = self.backward(node.parent,side);
            d += 1;
        }
        u = v;
        let result = d;
        while self.nodes[u].time != self.time {
            self.nodes[u].distance = d;
            self.nodes[u].time = self.time;
            d -= 1;
            u = self.backward(self.nodes[u].parent,side);
        }
        Some(result)
    }

    fn adopt(&mut self) {
        while let Some(v) = self.child.pop_front().or_else(|| self.orphan.pop_front()) {
            let side = self.nodes[v].side;
            let end = if side == Side::Source { 0 } else { self.terminal };
            let mut choice = (usize::MAX,NONE);
            for i in 0..self.net.out[v].len() {
                let e = self.net.out[v][i] ^ usize::from(side == Side::Source);
                let u = self.backward(e,side);
                if self.net.edges[e].residual > 0 && self.nodes[u].side == side {
                    if let Some(distance) = self.distance(u,end,side) {
                        if distance < choice.0 { choice = (distance,e); }
                    }
                }
            }
            if choice.1 != NONE {
                self.nodes[v].parent = choice.1;
                self.nodes[v].distance = choice.0 + 1;
                self.nodes[v].time = self.time;
            } else {
                self.nodes[v].time = 0;
                for i in 0..self.net.out[v].len() {
                    let e = self.net.out[v][i] ^ usize::from(side == Side::Source);
                    let u = self.backward(e,side);
                    if u == end || self.nodes[u].side != side { continue; }
                    if self.net.edges[e].residual > 0 { self.activate(u); }
                    let p = self.nodes[u].parent;
                    if p != NONE && self.backward(p,side) == v {
                        self.nodes[u].parent = NONE;
                        self.child.push_back(u);
                    }
                }
                self.nodes[v].side = Side::Free;
            }
        }
    }

    fn run(mut self) -> i32 {
        self.direct();
        while let Some(e) = self.grow() {
            self.time += 1;
            self.connect(e);
            self.adopt();
        }
        self.total
    }
}
