//! Resolve closure and bundle values while compiling image planes. Each call
//! owns its socket memoization scope; links outside the body use its definition.
use super::{CommandError, Compiler, Record, Step, ValueType, group_output, node_error, SOCKET_UNAVAILABLE};
use std::{collections::{HashMap, HashSet}, rc::Rc};

type SocketPath<'a> = (usize, Record<'a>, Record<'a>);

#[derive(Clone)]
pub(super) struct Call<'a> {
    pub definition: usize,
    pub inside: Rc<HashSet<u64>>,
    caller: usize,
    evaluate: Record<'a>,
    entry: u64,
    end: Record<'a>,
}

fn signature<'a>(node: Record<'a>, name: &str) -> Option<Record<'a>> {
    node.list("inputs").find(|socket| socket.string("name") == name
        && socket.string("idname") != "NodeSocketVirtual"
        && socket.int("flag") & SOCKET_UNAVAILABLE == 0)
}

fn port<'a>(node: Record<'a>, identifier: &str) -> Option<Record<'a>> {
    node.list("inputs").find(|socket| socket.string("identifier") == identifier)
}

impl<'a> Compiler<'a> {
    pub(super) fn lexical_scope(&self, mut scope: usize, node: Record<'a>) -> usize {
        while let Some(call) = &self.scopes[scope].closure {
            if call.inside.contains(&node.old()) { break; }
            scope = call.definition;
        }
        scope
    }

    fn closure_arg(&self, scope: usize, node: Record<'a>, socket: Record<'a>) -> Option<(usize,Record<'a>)> {
        let call = self.scopes[scope].closure.as_ref().filter(|call| call.entry == node.old())?;
        let input = signature(call.evaluate,socket.string("name"))?;
        (input.string("identifier") != "Closure").then_some((call.caller,input))
    }

    pub(super) fn closure_input(&mut self, scope: usize, node: Record<'a>, socket: Record<'a>, ty: ValueType) -> Result<usize,CommandError> {
        if let Some((caller,input)) = self.closure_arg(scope,node,socket) { return self.input(caller,input,ty); }
        Ok(self.default_input(socket, ty, ty))
    }

    fn resolve_symbolic(&mut self, mut scope: usize, mut input: Record<'a>, mut members: Vec<&'a str>) -> Result<Option<SocketPath<'a>>,CommandError> {
        let mut seen = HashSet::new();
        while let Some(link) = self.scopes[scope].incoming.get(&input.old()).copied() {
            let node = link.follow("fromnode").ok_or_else(|| super::invalid("missing compositor source node"))?;
            let output = link.follow("fromsock").ok_or_else(|| node_error(node,"missing source socket"))?;
            scope = self.lexical_scope(scope,node);
            if !seen.insert((scope,output.old())) { return Err(node_error(node,"cyclic closure or bundle link")); }
            if input.int("flag") & SOCKET_UNAVAILABLE != 0 || output.int("flag") & SOCKET_UNAVAILABLE != 0 { return Ok(None); }
            match node.string("idname") {
                "NodeReroute" => {
                    let Some(socket) = node.list("inputs").next() else { return Ok(None); };
                    input = socket;
                }
                "NodeGroupInput" => {
                    let Some((parent,group)) = self.scopes[scope].parent else { return Ok(None); };
                    let Some(socket) = port(group,output.string("identifier")) else { return Ok(None); };
                    scope = parent;
                    input = socket;
                }
                "CompositorNodeGroup" => {
                    scope = self.child(scope,node)?;
                    let Some(socket) = group_output(self.scopes[scope].tree).and_then(|node| port(node,output.string("identifier"))) else { return Ok(None); };
                    input = socket;
                }
                "NodeClosureInput" => {
                    let Some((caller,socket)) = self.closure_arg(scope,node,output) else { return Ok(None); };
                    scope = caller;
                    input = socket;
                }
                "NodeEvaluateClosure" => {
                    let Some((body,socket)) = self.evaluate_input(scope,node,output)? else { return Ok(None); };
                    scope = body;
                    input = socket;
                }
                "NodeSeparateBundle" => {
                    members.push(output.string("name"));
                    let Some(socket) = port(node,"Bundle") else { return Ok(None); };
                    input = socket;
                }
                "GeometryNodeSwitch" | "GeometryNodeIndexSwitch" | "GeometryNodeMenuSwitch"
                    if output.int("type") == 17 || output.int("type") == 18 =>
                {
                    let Some(socket) = self.selected_switch_input(scope, node)? else { return Ok(None); };
                    input = socket;
                }
                "NodeCombineBundle" if !members.is_empty() => {
                    let name = members.pop().unwrap();
                    let Some(socket) = signature(node,name) else { return Ok(None); };
                    input = socket;
                }
                _ => return Ok(members.is_empty().then_some((scope,node,output))),
            }
        }
        Ok(None)
    }

    fn enter_closure(&mut self, caller: usize, evaluate: Record<'a>) -> Result<Option<usize>,CommandError> {
        let key = (caller,evaluate.old());
        if let Some(&scope) = self.closure_scopes.get(&key) { return Ok(scope); }
        if self.closure_visiting.len() >= 128 || !self.closure_visiting.insert(key) {
            return Err(node_error(evaluate,"recursive compositor closure"));
        }
        let result = self.build_closure(caller,evaluate);
        self.closure_visiting.remove(&key);
        let scope = result?;
        self.closure_scopes.insert(key,scope);
        Ok(scope)
    }

    fn build_closure(&mut self, caller: usize, evaluate: Record<'a>) -> Result<Option<usize>,CommandError> {
        let Some(input) = port(evaluate,"Closure") else { return Ok(None); };
        let Some((definition,end,_)) = self.resolve_symbolic(caller,input,Vec::new())? else { return Ok(None); };
        if end.string("idname") != "NodeClosureOutput" || end.int("flag") & super::NODE_MUTED != 0 { return Ok(None); }
        let tree = self.scopes[definition].tree;
        let id = end.int("identifier");
        let Some(entry) = tree.list("nodes").find(|node| node.string("idname") == "NodeClosureInput"
            && node.follow("storage").is_some_and(|s| s.int("output_node_id") == id)) else { return Ok(None); };
        let mut ancestors = Some(caller);
        while let Some(i) = ancestors {
            if let Some(call) = &self.scopes[i].closure {
                if call.definition == definition && call.end.old() == end.old() {
                    return Err(node_error(evaluate,"recursive compositor closure"));
                }
                ancestors = Some(call.caller);
            } else { ancestors = self.scopes[i].parent.map(|(parent,_)| parent); }
        }
        let mut children: HashMap<u64,Vec<u64>> = HashMap::new();
        for link in self.scopes[definition].incoming.values() {
            children.entry(link.ptr("fromnode")).or_default().push(link.ptr("tonode"));
        }
        let mut pend = vec![entry.old()];
        let mut inside = HashSet::new();
        while let Some(node) = pend.pop() {
            if inside.insert(node) && node != end.old() {
                pend.extend(children.get(&node).into_iter().flatten().copied());
            }
        }
        let call = Call {definition,inside:Rc::new(inside),caller,evaluate,entry:entry.old(),end};
        let base = &self.scopes[definition];
        let scope = self.scopes.len();
        self.scopes.push(super::Scope {tree,parent:base.parent,effect:base.effect,incoming:base.incoming.clone(),closure:Some(call)});
        Ok(Some(scope))
    }

    fn evaluate_input(&mut self, scope: usize, evaluate: Record<'a>, output: Record<'a>) -> Result<Option<(usize,Record<'a>)>,CommandError> {
        let name = output.string("name");
        if let Some(child) = self.enter_closure(scope,evaluate)? {
            let end = self.scopes[child].closure.as_ref().expect("closure scope").end;
            Ok(signature(end,name).map(|socket| (child,socket)))
        } else {
            Ok(signature(evaluate,name).filter(|socket| socket.string("identifier") != "Closure").map(|socket| (scope,socket)))
        }
    }

    pub(super) fn evaluate_closure(&mut self, scope: usize, node: Record<'a>, socket: Record<'a>, ty: ValueType) -> Result<usize,CommandError> {
        match self.evaluate_input(scope,node,socket)? {
            Some((child,input)) => self.input(child,input,ty),
            None => Ok(self.default_input(socket, ty, ty)),
        }
    }

    pub(super) fn separate_bundle(&mut self, scope: usize, node: Record<'a>, socket: Record<'a>, ty: ValueType) -> Result<usize,CommandError> {
        if let Some(input) = port(node,"Bundle")
            && let Some((scope,node,found)) = self.resolve_symbolic(scope,input,vec![socket.string("name")])?
        {
            let value = self.output(scope,node,found)?;
            return Ok(self.cast(value,ValueType::from_socket(found),ty));
        }
        Ok(self.push(Step::Constant(ty.default_value(socket))))
    }
}
