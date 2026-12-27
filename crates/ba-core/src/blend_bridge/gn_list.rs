use super::{charge, default_value, find_input, literal, Field, FieldEval, Frame, Interp, Scalar, Socket, Value, SOCK_UNAVAIL};
use super::mesh_nodes::{Data, Domain, Geo};
use anyhow::{Context, Result, bail, ensure};
use std::{cmp::Ordering, rc::Rc};

pub(super) fn field_rows(field: &Rc<Field>, len: usize, budget: &mut usize) -> Result<Rc<Data>> {
    let geo = Geo::default();
    let mut eval = FieldEval::new(&geo,Domain::Point,budget);
    eval.list_len = Some(len);
    eval.eval(field)
}

pub(super) fn constant_row(value: &Value) -> Option<Scalar> {
    let Value::Field(field) = value else { return None; };
    let Field::Const(value) = &**field else { return None; };
    Some(*value)
}

/// List field contexts expose Index and ID but no geometry attributes.
enum Rows {
    Single(Scalar),
    List(Rc<Vec<Value>>, Scalar),
    Field(Rc<Data>),
}

impl Rows {
    fn at(&self,i:usize) -> Scalar {
        match self {
            Self::Single(v) => *v,
            Self::List(v,default) => v.get(i).and_then(constant_row).unwrap_or(*default),
            Self::Field(v) => match &**v {
                Data::Bool(v) => Scalar::Bool(v[i]),
                Data::Int(v) => Scalar::Int(v[i]),
                Data::Float(v) => Scalar::Float(v[i]),
                Data::Vector(v) => Scalar::Vector(v[i]),
                Data::Matrix(_) => unreachable!("list control value is scalar"),
            },
        }
    }
}

impl Interp<'_, '_> {
    fn list_rows(&mut self, value: Value, len: usize, default: Scalar, exact_len: bool) -> Result<Rows> {
        match value {
            Value::List(list,_) if !exact_len || list.len() == len => Ok(Rows::List(list,default)),
            Value::List(..) => Ok(Rows::Single(default)),
            Value::Field(field) if self.is_const(&field) => Ok(Rows::Single(self.constant(&field)?)),
            Value::Field(field) => Ok(Rows::Field(field_rows(&field,len,self.remaining)?)),
            _ => bail!("expected a list or field"),
        }
    }

    pub(super) fn list_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        if node.idname == "GeometryNodeCombineList" {
            let inputs = node.inputs.iter().filter(|s| s.flag & SOCK_UNAVAIL == 0 && s.idname != "NodeSocketVirtual");
            let rows = inputs.map(|s| self.input(frame,index,s)).collect::<Result<Vec<_>>>()?;
            charge(self.remaining,rows.len())?;
            return Ok(Value::List(Rc::new(rows),out.type_code));
        }
        if node.idname == "GeometryNodeFieldToList" {
            let count = self.int_input(frame,index,"Count")?;
            if count <= 0 { return Ok(Value::List(Rc::new(Vec::new()),out.type_code)); }
            let len = count as usize;
            let suffix = out.identifier.strip_prefix("List_").context("invalid Field to List output")?;
            let input = find_input(node,&[&format!("Field_{suffix}")])?;
            let value = self.input(frame,index,input)?;
            charge(self.remaining,len)?;
            let values = if out.type_code == 2 {
                let (rgb,alpha) = super::simzone_values::color_fields(value)?;
                let rgb = field_rows(&rgb,len,self.remaining)?;
                let alpha = field_rows(&alpha,len,self.remaining)?;
                let (Data::Vector(rgb),Data::Float(alpha)) = (&*rgb,&*alpha) else { bail!("invalid list color field"); };
                rgb.iter().zip(alpha).map(|(&[r,g,b],&a)| Value::Color([r,g,b,a])).collect()
            } else {
                match value {
                    Value::Field(field) => {
                        let data = field_rows(&field,len,self.remaining)?;
                        (0..len).map(|i| super::simzone_foreach::element_value(&data,i)).collect()
                    }
                    v @ (Value::Rotation(_) | Value::Matrix(_)) => vec![v;len],
                    _ => bail!("expected Field to List field"),
                }
            };
            return Ok(Value::List(Rc::new(values),out.type_code));
        }
        let Value::List(list,ty) = self.input(frame,index,find_input(node,&["List"])?)? else {
            return default_value(out);
        };
        let filter = node.idname == "GeometryNodeFilterList";
        let len = list.len();
        if len == 0 || !filter && len == 1 { return Ok(Value::List(list,ty)); }
        let selection = self.input(frame,index,find_input(node,&["Selection"])?)?;
        if filter && matches!(&selection,Value::List(values,_) if values.len() < len) {
            return default_value(out);
        }
        let selection = self.list_rows(selection,len,Scalar::Bool(false),false)?;
        let selected = |i| matches!(selection.at(i),Scalar::Bool(true));
        if filter {
            let expected = out.identifier == "Selection";
            if let Rows::Single(Scalar::Bool(all)) = &selection {
                return Ok(Value::List(if *all == expected {list} else {Rc::new(Vec::new())},ty));
            }
            let rows = list.iter().enumerate().filter(|(i,_)| selected(*i) == expected).map(|(_,v)| v.clone()).collect::<Vec<_>>();
            charge(self.remaining,rows.len())?;
            return Ok(Value::List(Rc::new(rows),ty));
        }
        if matches!(&selection,Rows::Single(Scalar::Bool(false))) { return Ok(Value::List(list,ty)); }
        let group = self.input(frame,index,find_input(node,&["Group ID"])?)?;
        let weight = self.input(frame,index,find_input(node,&["Sort Weight"])?)?;
        let group = self.list_rows(group,len,Scalar::Int(0),true)?;
        let weight = self.list_rows(weight,len,Scalar::Float(0.),true)?;
        if matches!((&group,&weight),(Rows::Single(_),Rows::Single(_))) { return Ok(Value::List(list,ty)); }
        let mut indices = (0..len).filter(|&i| selected(i)).collect::<Vec<_>>();
        charge(self.remaining,indices.len())?;
        indices.sort_unstable_by(|&a,&b| {
            let (Scalar::Int(ga),Scalar::Int(gb)) = (group.at(a),group.at(b)) else { unreachable!("integer group ID"); };
            let (Scalar::Float(wa),Scalar::Float(wb)) = (weight.at(a),weight.at(b)) else { unreachable!("floating sort weight"); };
            ga.cmp(&gb).then_with(|| {
                if wa == wb { Ordering::Equal } else { wa.total_cmp(&wb) }
            }).then_with(|| a.cmp(&b))
        });
        let destinations = (0..len).filter(|&i| selected(i));
        if indices.iter().copied().eq(destinations.clone()) { return Ok(Value::List(list,ty)); }
        charge(self.remaining,len)?;
        let mut sorted = (*list).clone();
        for (dst,src) in destinations.zip(indices) { sorted[dst] = list[src].clone(); }
        Ok(Value::List(Rc::new(sorted),ty))
    }
}
