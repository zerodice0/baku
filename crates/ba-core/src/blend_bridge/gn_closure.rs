//! A closure carries a lexical frame, not the frame of the evaluate node.
use super::{default_value, find_input, Frame, Interp, Node, Socket, Value, Field, Scalar, charge, literal,
    mesh_nodes::{Data, Kind}};
use anyhow::{Context, Result, ensure};
use std::{collections::{HashMap, HashSet}, rc::Rc};

pub(super) struct Body {
    input: usize,
    output: usize,
    inside: HashSet<usize>,
}

pub(super) struct Closure {
    definition: Rc<Frame>,
    body: Rc<Body>,
}

impl Closure {
    pub(super) fn signature(&self) -> (&[Socket],&[Socket]) {
        let nodes = &self.definition.tree.nodes;
        (&nodes[self.body.input].outputs,&nodes[self.body.output].inputs)
    }
}

pub(super) struct Call {
    closure: Rc<Closure>,
    caller: Rc<Frame>,
    evaluate: usize,
    list_index: Option<i32>,
}

pub(super) struct ListRun {
    values: Vec<Value>,
    body: Option<Rc<Frame>>,
}

impl Call {
    pub(super) fn contains(&self, node: usize) -> bool { self.closure.body.inside.contains(&node) }
    pub(super) fn definition_frame(&self) -> &Rc<Frame> { &self.closure.definition }
}

fn has_signature_name(socket: &Socket, name: &str) -> bool {
    socket.flag & 8 == 0 && socket.identifier != "__extend__" && socket.name == name
}

impl Interp<'_, '_> {
    fn closure_body(&mut self, frame: &Frame, output: usize) -> Result<Option<Rc<Body>>> {
        let tree = &frame.tree;
        let key = (tree.old, output);
        if let Some(body) = self.closure_bodies.get(&key) {
            return Ok(Some(body.clone()));
        }
        let mut indices = HashMap::with_capacity(tree.nodes.len());
        for (i, node) in tree.nodes.iter().enumerate() {
            if let Some(raw) = self.file.get(node.old) { indices.insert(raw.int("identifier"), i); }
        }
        let mut entries = Vec::new();
        for (i, node) in tree.nodes.iter().enumerate() {
            if !matches!(node.idname.as_str(), "NodeClosureInput" | "GeometryNodeRepeatInput" |
                "GeometryNodeSimulationInput" | "GeometryNodeForeachGeometryElementInput") { continue; }
            let Some(storage) = self.file.get(node.old).and_then(|node| node.follow("storage")) else { continue; };
            if let Some(&end) = indices.get(&storage.int("output_node_id")) { entries.push((i, end)); }
        }
        let Some(input) = entries.iter().find_map(|&(i, end)| {
            (end == output && tree.nodes[i].idname == "NodeClosureInput").then_some(i)
        }) else { return Ok(None); };
        let mut users = vec![Vec::new(); tree.nodes.len()];
        for link in tree.links_to.values().flatten() {
            if let (Some(&source), Some(&target)) = (tree.by_old.get(&link.from_node), tree.by_old.get(&link.to_node)) {
                users[source].push(target);
            }
        }
        for (entry, exit) in entries { users[entry].push(exit); }
        charge(self.remaining, tree.nodes.len())?;
        let mut frontier = vec![input];
        let mut inside = HashSet::new();
        while let Some(node) = frontier.pop() {
            // Edges leaving the closure output are in its parent's scope.
            if inside.insert(node) && node != output { frontier.extend(users[node].iter().copied()); }
        }
        let body = Rc::new(Body { input, output, inside });
        self.closure_bodies.insert(key, body.clone());
        Ok(Some(body))
    }

    pub(super) fn closure_output(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        Ok(Value::Closure(self.closure_body(frame, index)?.map(|body| Rc::new(Closure {
            definition: frame.clone(), body,
        }))))
    }

    fn closure_value(&mut self, node: &Node, from: &Socket, to: &Socket, value: Value) -> Result<Value> {
        if from.type_code == to.type_code { return Ok(value); }
        self.adapt_link(node, to, value).or_else(|_| default_value(to))
    }

    pub(super) fn closure_input(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let mut frame = frame;
        while let Some(call) = &frame.closure {
            if call.closure.body.input == index {
                if let Some(index_value) = call.list_index {
                    if out.name == "Index" {
                        let value = literal(Scalar::Int(index_value));
                        return self.adapt_link(&frame.tree.nodes[index],out,value).or_else(|_| default_value(out));
                    }
                    return default_value(out);
                }
                let evaluate = &call.caller.tree.nodes[call.evaluate];
                if let Some(input) = evaluate.inputs.iter().find(|socket| {
                    socket.identifier != "Closure" && has_signature_name(socket, &out.name)
                }) {
                    let value = self.input(&call.caller, call.evaluate, input)?;
                    return self.closure_value(&frame.tree.nodes[index], input, out, value);
                }
                let raw = self.file.get(out.old).and_then(|s| s.follow("default_value"));
                return super::socket_default(out, raw, false);
            }
            frame = call.definition_frame();
        }
        default_value(out)
    }

    fn closure_source(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Option<Rc<Closure>>> {
        let source = find_input(&frame.tree.nodes[index], &["Closure"])?;
        let Value::Closure(closure) = self.input(frame,index,source)? else {
            anyhow::bail!("expected a closure input");
        };
        Ok(closure)
    }

    fn call_frame(&mut self, frame: &Rc<Frame>, index: usize, closure: Rc<Closure>, list_index: Option<i32>) -> Result<Rc<Frame>> {
        let mut caller = frame;
        while let Some(call) = &caller.closure {
            ensure!(call.closure.definition.id != closure.definition.id || !Rc::ptr_eq(&call.closure.body,&closure.body),
                "recursive closure evaluation");
            caller = &call.caller;
        }
        charge(self.remaining,1)?;
        self.frame_count += 1;
        let definition = &closure.definition;
        Ok(Rc::new(Frame {
            id:self.frame_count,depth:definition.depth,tree:definition.tree.clone(),
            parent:definition.parent.clone(),repeat:definition.repeat.clone(),
            closure:Some(Rc::new(Call {closure,caller:frame.clone(),evaluate:index,list_index})),
        }))
    }

    pub(super) fn closure_frame(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Option<(Rc<Frame>,usize)>> {
        let Some(closure) = self.closure_source(frame,index)? else { return Ok(None); };
        let key = (frame.id,index);
        let body = if let Some(body) = self.closure_calls.get(&key) { body.clone() } else {
            let body = self.call_frame(frame,index,closure.clone(),None)?;
            self.closure_calls.insert(key,body.clone());
            body
        };
        Ok(Some((body,closure.body.output)))
    }

    pub(super) fn evaluate_closure(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let evaluate = &frame.tree.nodes[index];
        let Some((body,end)) = self.closure_frame(frame,index)? else {
            if let Some(input) = evaluate.inputs.iter().find(|socket| {
                socket.identifier != "Closure" && has_signature_name(socket, &out.name)
            }) {
                let value = self.input(frame,index,input)?;
                return self.closure_value(evaluate,input,out,value);
            }
            return default_value(out);
        };
        let Some(output) = body.tree.nodes[end].inputs.iter().find(|socket| has_signature_name(socket, &out.name)) else {
            return default_value(out);
        };
        let value = self.input(&body, end, output)?;
        self.closure_value(evaluate, output, out, value)
    }

    pub(super) fn closure_to_list(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let count = self.int_input(frame,index,"Count")?;
        let empty = || Value::List(Rc::default(),out.type_code);
        if count <= 0 { return Ok(empty()); }
        let Some(closure) = self.closure_source(frame,index)? else { return Ok(empty()); };
        let key = (frame.id,out.old);
        if !self.closure_lists.contains_key(&key) {
            charge(self.remaining,count as usize)?;
            self.closure_lists.insert(key,ListRun { values:Vec::with_capacity(count as usize),body:None });
        }
        let end = closure.body.output;
        let Some(source) = closure.definition.tree.nodes[end].inputs.iter().find(|socket| has_signature_name(socket,&out.name)) else {
            self.closure_lists.remove(&key);
            return Ok(Value::List(Rc::new(vec![default_value(out)?;count as usize]),out.type_code));
        };
        while self.closure_lists[&key].values.len() < count as usize {
            let run = &self.closure_lists[&key];
            let body = if let Some(body) = &run.body { body.clone() } else {
                let body = self.call_frame(frame,index,closure.clone(),Some(run.values.len() as i32))?;
                self.closure_lists.get_mut(&key).unwrap().body = Some(body.clone());
                body
            };
            let value = self.input(&body,end,source)?;
            let value = self.closure_value(&frame.tree.nodes[index],source,out,value)?;
            let value = match value {
                Value::Field(field) if self.is_const(&field) && !matches!(&*field,Field::Const(_)) => {
                    if out.type_code == 2 {
                        let (rgb,alpha) = super::simzone_values::color_fields(Value::Field(field))?;
                        if let (Scalar::Vector([r,g,b]),Scalar::Float(a)) = (self.constant(&rgb)?,self.constant(&alpha)?) {
                            Value::Color([r,g,b,a])
                        } else { anyhow::bail!("closure output has invalid color components"); }
                    } else if field.kind() == Kind::Matrix {
                        Value::Matrix(self.constant_matrix(&field)?)
                    } else { literal(self.constant(&field)?) }
                }
                value => value,
            };
            let run = self.closure_lists.get_mut(&key).unwrap();
            run.values.push(value);
            run.body = None;
        }
        Ok(Value::List(Rc::new(self.closure_lists.remove(&key).unwrap().values),out.type_code))
    }

    pub(super) fn list_consumer(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let Value::List(list,_) = self.input(frame,index,find_input(node,&["List"])?)? else {
            return default_value(out);
        };
        if node.idname == "GeometryNodeListLength" {
            return Ok(literal(Scalar::Int(list.len() as i32)));
        }
        let field = self.field(frame,index,&["Index"])?;
        if let Ok(Scalar::Int(i)) = self.constant(&field) {
            return usize::try_from(i).ok().and_then(|i| list.get(i)).cloned().map_or_else(|| default_value(out),Ok);
        }
        if list.is_empty() { return default_value(out); }
        let Some(kind) = super::socket_kind(out) else { return default_value(out); };
        let sample = |values| Rc::new(Field::SampleIndex { values:Rc::new(values),index:field.clone(),clamp:false });
        if out.type_code == 2 {
            let mut rgb = Vec::with_capacity(list.len());
            let mut alpha = Vec::with_capacity(list.len());
            for value in list.iter() {
                let Value::Color([r,g,b,a]) = value else { return default_value(out); };
                rgb.push([*r,*g,*b]);
                alpha.push(*a);
            }
            charge(self.remaining,list.len()*2)?;
            return Ok(Value::Field(Rc::new(Field::Color(sample(Data::Vector(rgb)),sample(Data::Float(alpha))))));
        }
        charge(self.remaining,list.len())?;
        let mut column = Data::zeros(kind,list.len());
        for (i,value) in list.iter().enumerate() {
            if let (Data::Matrix(column),Value::Matrix(matrix)) = (&mut column,value) {
                column[i] = *matrix;
                continue;
            }
            let Value::Field(value) = value else { return default_value(out); };
            let Field::Const(value) = &**value else { return default_value(out); };
            super::simzone_foreach::assign(&mut column,i,*value)?;
        }
        Ok(Value::Field(sample(column)))
    }
}
