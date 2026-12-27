use super::*;
use super::super::{Member,data_blocks::{operator_bool,operator_int}};
use ba_core::dom::screen_session::{ScreenModal,ScreenModalData};

struct View<'a> {id:&'a str,kind:&'a str,rows:&'a [Value],records:&'a [Handle],owner:Option<Handle>,active:Option<&'a str>,library:&'a str}
impl<'a> View<'a> {
    fn new(t:&'a Targets)->Option<Self> {
        let data=t.member_value("ui_view")?;
        let id=data.get("id")?.as_str().filter(|s|!s.is_empty()&&s.len()<64&&!s.contains('\0'))?;
        let kind=data.get("kind")?.as_str()?;
        if !matches!(kind,"OUTLINER"|"ASSET_CATALOG"|"BONE_COLLECTION"|"LAYER_GROUP"|"NODE_INTERFACE"|"LIGHT_LINKING"|"SHAPE_KEY") {return None;}
        Some(Self {id,kind,rows:data.get("items")?.as_array()?,records:t.member_list("ui_view_records").unwrap_or_default(),
            owner:t.member("ui_view_owner"),active:data.get("active").and_then(Value::as_str),
            library:data.get("library").and_then(Value::as_str).unwrap_or("")})
    }
    fn path(&self,i:usize)->Option<&'a str> {self.rows.get(i)?.get("path")?.as_str()}
    fn index(&self,path:&str)->Option<usize> {self.rows.iter().position(|row|row.get("path").and_then(Value::as_str)==Some(path))}
    fn row(&self,i:usize)->Rna<Handle> {
        self.rows.get(i).and_then(|row|row.get("record_index")).and_then(Value::as_u64)
            .and_then(|i|usize::try_from(i).ok()).or(Some(i)).and_then(|i|self.records.get(i)).copied()
            .ok_or_else(||ShimError::missing("native data for this view item"))
    }
    fn parent(&self,i:usize)->Option<usize> {self.index(self.rows[i].get("parent")?.as_str()?)}
    fn collapsed(&self,i:usize,state:Option<&ba_core::dom::screen_session::ScreenViewItems>)->bool {
        self.path(i).and_then(|path|state?.collapsed.get(path)).copied()
            .or_else(||self.rows[i].get("collapsed").and_then(Value::as_bool)).unwrap_or(false)
    }
    fn visible(&self,i:usize,state:Option<&ba_core::dom::screen_session::ScreenViewItems>)->bool {
        if self.rows[i].get("filtered_visible").and_then(Value::as_bool)==Some(false) {return false;}
        let mut node=i;
        for _ in 0..self.rows.len() {
            let Some(parent)=self.parent(node) else {return true;};
            if self.collapsed(parent,state) {return false;}
            node=parent;
        }
        false
    }
    fn required_owner(&self)->Rna<Handle> {self.owner.ok_or_else(||ShimError::missing("owner of focused data view"))}
    fn outliner_event(&self,t:&Targets,i:usize,event:&Value)->Rna<Targets> {
        let mut t=t.clone();
        let mut input=event.as_object().cloned().unwrap_or_default();
        let row=self.rows[i].get("row").and_then(Value::as_u64).ok_or_else(||ShimError::missing("native outliner row"))?;
        input.insert("target_row".into(),json!(row));
        if let Some(source)=input.get("source_path").and_then(Value::as_str).and_then(|src|self.index(src))
            .and_then(|i|self.rows[i].get("row")).and_then(Value::as_u64) {
            input.insert("source_row".into(),json!(source));
        }
        t.members.insert("event".into(),Member::Value(Value::Object(input)));
        Ok(t)
    }
}

pub(super) fn state(e:&NativeEngine,t:&Targets)->Option<(Handle,Option<Handle>)> {
    let region=t.region?;
    if let Some(view)=t.member("ui_view_state") {
        let value=e.value(view).ok()?;
        if value.ty()=="uiViewStateLink"&&e.value(region).ok()?.list("view_states").any(|v|v.old()==view.old()) {
            return Some((region,Some(view)));
        }
    }
    let id=View::new(t)?.id;
    Some((region,e.screen_view_state(region,id).ok()?))
}
pub(super) fn ensure(e:&mut NativeEngine,t:&Targets)->Rna<Option<(Handle,Handle)>> {
    let Some((region,state))=state(e,t) else {return Ok(None);};
    let state=if let Some(state)=state {state}else{
        let Some(view)=View::new(t) else {return Ok(None);};
        e.screen_ensure_view_state(region,view.id)?
    };
    Ok(Some((region,state)))
}
pub(super) fn poll(e:&NativeEngine,t:&Targets,_:&str)->bool {View::new(t).is_some()&&state(e,t).is_some()}

fn call(e:&mut NativeEngine,id:&str,k:&Map<String,Value>,t:&Targets,r:&mut Vec<String>)->Rna<&'static str> {
    let op=super::super::extension(id).ok_or_else(||ShimError::missing(id))?;
    (op.run)(e,k,t,r)
}
fn select(e:&mut NativeEngine,t:&Targets,view:&View<'_>,i:usize,event:&Value,extend:bool,range:bool,r:&mut Vec<String>)->Rna<bool> {
    let result=match view.kind {
        "OUTLINER"=>{
            let t=view.outliner_event(t,i,event)?;
            let args=Map::from_iter([("extend".into(),json!(extend)),("extend_range".into(),json!(range))]);
            call(e,"outliner.item_activate",&args,&t,r)?.contains(FINISHED)
        }
        "ASSET_CATALOG"=>{
            let browser=view.owner.or_else(||t.area_space(e).map(|(_,h)|h)).ok_or_else(||ShimError::missing("File Browser"))?;
            e.asset_catalog_select_entry(view.library,browser,view.path(i).unwrap_or_default())?
        }
        "BONE_COLLECTION"=>{e.set_active_bone_collection(view.required_owner()?,Some(view.row(i)?))?;true}
        "LAYER_GROUP"=>{e.gp_set_active(view.required_owner()?,Some(view.row(i)?))?;true}
        "NODE_INTERFACE"=>{
            let tree=view.required_owner()?;
            let item=view.row(i)?;
            let Some(index)=e.geometry_interface_items(tree)?.iter().position(|&h|h==item) else {return Ok(false);};
            e.set_i32(tree,"interface.active_index",index as i32)?;true
        }
        "SHAPE_KEY"=>{
            let object=view.required_owner()?;
            let item=view.row(i)?;
            let Some(key)=e.ptr(object,"data")?.and_then(|d|e.ptr(d,"shape_keys").ok().flatten()) else {return Ok(false);};
            let Some(index)=e.collection_items(key,"key_blocks")?.iter().position(|&h|h==item) else {return Ok(false);};
            e.set_i32(object,"active_shape_key_index",index as i32)?;true
        }
        _=>e.value(view.row(i)?).is_ok(),
    };
    Ok(result)
}
fn delete(e:&mut NativeEngine,t:&Targets,view:&View<'_>,indices:&[usize],event:&Value,r:&mut Vec<String>)->Rna<bool> {
    if view.kind=="OUTLINER" {
        if !t.member_value("ui_view").and_then(|v|v.get("selected")).is_some_and(|v|v.as_array().is_some_and(|a|!a.is_empty()))
            && let Some(&i)=indices.first() {select(e,t,view,i,event,false,false,r)?;}
        return Ok(call(e,"outliner.delete",&Map::new(),t,r)?.contains(FINISHED));
    }
    e.transaction(|e|{
        let mut changed=false;
        for &i in indices {
            match view.kind {
                "ASSET_CATALOG"=>{changed|=e.asset_catalog_delete(view.library,view.path(i).unwrap_or_default());continue;}
                "BONE_COLLECTION"=>e.bone_collection_remove(view.required_owner()?,view.row(i)?)?,
                "LAYER_GROUP"=>e.gp_remove_node(view.row(i)?,false)?,
                "NODE_INTERFACE"=>e.geometry_interface_remove(view.required_owner()?,view.row(i)?,false)?,
                "LIGHT_LINKING"=>{
                    let owner=view.required_owner()?;
                    let item=view.row(i)?;
                    match e.kind(item)? {Kind::Collection=>e.unlink_child(owner,item)?,Kind::Object=>e.unlink_object(owner,item)?,_=>continue}
                }
                "SHAPE_KEY"=>e.remove_mesh_shape_key_operator(view.required_owner()?,view.row(i)?)?,
                _=>continue,
            }
            changed=true;
        }
        Ok(changed)
    })
}
fn rename(e:&mut NativeEngine,t:&Targets,view:&View<'_>,i:usize,event:&Value,r:&mut Vec<String>)->Rna<bool> {
    let name=event.get("name").and_then(Value::as_str);
    if view.kind=="OUTLINER"&&name.is_none() {
        let status=call(e,"outliner.item_rename",&Map::new(),&view.outliner_event(t,i,event)?,r)?;
        return Ok(status.contains(FINISHED)||status.contains(INTERFACE));
    }
    let Some(name)=name else {return Ok(true);};
    if name.is_empty()||name.contains('\0') {return Ok(false);}
    if view.kind=="ASSET_CATALOG" {
        return e.asset_catalog_relocate(view.library,view.path(i).unwrap_or_default(),None,Some(name));
    }
    let item=view.row(i)?;
    if item.old()==item.owner() {e.apidata_rename(item,name,"NEVER")?;}
    else {e.set_json(item,"name",json!(name))?;}
    Ok(true)
}
fn drop_item(e:&mut NativeEngine,t:&Targets,view:&View<'_>,i:usize,event:&Value,r:&mut Vec<String>)->Rna<bool> {
    if view.kind=="OUTLINER" {
        return Ok(call(e,"outliner.item_drag_drop",&Map::new(),&view.outliner_event(t,i,event)?,r)?.contains(FINISHED));
    }
    let path=event.get("source_path").and_then(Value::as_str);
    if view.kind=="ASSET_CATALOG" {
        let target=view.path(i).unwrap_or_default();
        if let Some(path)=path {return e.asset_catalog_relocate(view.library,path,Some(target),None);}
        let Some(asset)=t.member("ui_view_drag") else {return Ok(false);};
        let name=view.rows[i].get("name").and_then(Value::as_str).unwrap_or("");
        e.asset_assign_catalog(asset,target,name)?;
        return Ok(true);
    }
    let source=t.member("ui_view_drag").or_else(||path.and_then(|p|view.index(p)).and_then(|i|view.row(i).ok()));
    let Some(source)=source else {return Ok(false);};
    let target=view.row(i)?;
    if source==target {return Ok(false);}
    match view.kind {
        "BONE_COLLECTION"=>e.bone_collection_set_parent(source,Some(target))?,
        "LAYER_GROUP"=>e.gp_move_node(source,"GROUP",Some(target))?,
        "NODE_INTERFACE"=>{
            let tree=view.required_owner()?;
            let panel=e.value(target)?.ty()=="bNodeTreeInterfacePanel";
            let parent=if panel {Some(target)}else{e.geometry_interface_parent(target)?};
            let items=e.geometry_interface_items(tree)?;
            let mut at=0;
            for item in items.into_iter().filter(|&h|h!=source) {
                if e.geometry_interface_parent(item)?==parent {
                    if item==target {break;}
                    at+=1;
                }
            }
            e.geometry_interface_move(tree,source,parent,at)?;
        }
        "LIGHT_LINKING"=>{
            let owner=view.required_owner()?;
            let location=event.get("drop_location").and_then(Value::as_str).unwrap_or("INTO");
            if !matches!(location,"BEFORE"|"AFTER"|"INTO")||!matches!(e.kind(source)?,Kind::Collection|Kind::Object) {return Ok(false);}
            e.light_linking_drop(owner,source,target,location)?;
        }
        "SHAPE_KEY"=>{
            let object=view.required_owner()?;
            let Some(key)=e.ptr(object,"data")?.and_then(|d|e.ptr(d,"shape_keys").ok().flatten()) else {return Ok(false);};
            let items=e.collection_items(key,"key_blocks")?;
            let Some((from,to))=items.iter().position(|&h|h==source).zip(items.iter().position(|&h|h==target)) else {return Ok(false);};
            e.move_mesh_shape_key(object,&items,from,to)?;
        }
        _=>return Ok(false),
    }
    Ok(true)
}

pub(super) fn act<const MODE:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,r:&mut Vec<String>)->Rna<&'static str> {
    if matches!(MODE,1|4)&&!t.invoked() {return Ok("PASS_THROUGH");}
    let Some(view)=View::new(t) else {return Ok(CANCELLED);};
    let event=super::modal::event(t).unwrap_or(&Value::Null);
    let Some((region,state))=ensure(e,t)? else {return Ok(CANCELLED);};
    let items=e.screen_view_items(state);
    let active=items.and_then(|s|s.active.as_deref()).or(view.active).and_then(|p|view.index(p));
    let mut target=event.get("item_path").and_then(Value::as_str).and_then(|p|view.index(p));
    if target.is_none()&&MODE==0 {
        let x=operator_int(k,"mouse_x",event.get("mouse_region_x").and_then(Value::as_f64).unwrap_or(0.) as i32)?;
        let y=operator_int(k,"mouse_y",event.get("mouse_region_y").and_then(Value::as_f64).unwrap_or(0.) as i32)?;
        target=view.rows.iter().enumerate().find_map(|(i,row)| {
            let [x0,x1,y0,y1]=super::modal::vector::<4>(row,"bounds")?;
            (view.visible(i,items)&&x0<=x as f32&&x1>=x as f32&&y0<=y as f32&&y1>=y as f32).then_some(i)
        });
    }
    let multiselect=t.member_value("ui_view").and_then(|v|v.get("multiselect")).and_then(Value::as_bool).unwrap_or(true);
    let mut extend=MODE==0&&multiselect&&operator_bool(k,"extend",false)?;
    let mut range=MODE==0&&multiselect&&operator_bool(k,"range_select",false)?;
    if MODE==0 {
        let id="ui.view_item_select";
        let phase=super::modal::phase(t);
        if let Some(modal)=e.screen_modal(region).filter(|modal|modal.operator==id).cloned() {
            let ScreenModalData::ViewSelection {view:owner,path,extend:was_extend,range:was_range}=modal.data else {return Ok(CANCELLED);};
            if phase=="CANCEL"||owner!=state||event.get("dragged").and_then(Value::as_bool)==Some(true) {
                e.screen_set_modal(region,None);
                return Ok("CANCELLED|PASS_THROUGH");
            }
            if phase!="CONFIRM" {return Ok("RUNNING_MODAL");}
            target=path.as_deref().and_then(|p|view.index(p));
            extend=was_extend;
            range=was_range;
            e.screen_set_modal(region,None);
        }else{
            let path=target.and_then(|i|view.path(i));
            let selected=path.is_some_and(|p| items.is_some_and(|s|s.selected.iter().any(|n|n==p))
                ||t.member_value("ui_view").and_then(|v|v.get("selected")).and_then(Value::as_array)
                    .is_some_and(|rows|rows.iter().any(|v|v.as_str()==Some(p))));
            let wait=selected&&!extend&&!range&&operator_bool(k,"wait_to_deselect_others",false)?;
            let click=operator_bool(k,"use_select_on_click",false)?||target.is_some_and(|i|
                view.rows[i].get("select_on_click").and_then(Value::as_bool)==Some(true));
            if phase=="BEGIN"&&(wait||t.invoked()&&click)&&e.screen_modal(region).is_none() {
                e.screen_set_modal(region,Some(ScreenModal {operator:id,initial_pixel:[0.;2],pixel:[0.;2],
                    data:ScreenModalData::ViewSelection {view:state,path:path.map(str::to_owned),extend,range}}));
                return Ok("RUNNING_MODAL");
            }
        }
        if target.is_none() {
            if !extend {e.screen_edit_view_items(state,|s|s.selected.clear());}
            return Ok(FINISHED);
        }
    }
    let items=e.screen_view_items(state);
    let idx=match MODE {
        0|4=>target,
        1=>{
            let dir=choice(k,"direction","UP",&["UP","DOWN","LEFT","RIGHT"])?;
            if let Some(i)=active.filter(|&i|view.visible(i,items)) {
                let collapsed=view.collapsed(i,items);
                let child=view.rows.iter().position(|v|v.get("parent").and_then(Value::as_str)==view.path(i));
                let collapsible=child.is_some()||view.rows[i].get("has_children").and_then(Value::as_bool)==Some(true);
                match dir {
                    "UP"=>(0..i).rev().find(|&j|view.visible(j,items)),
                    "DOWN"=>(i+1..view.rows.len()).find(|&j|view.visible(j,items)),
                    "LEFT" if !collapsed&&collapsible=>{
                        if let Some(path)=view.path(i) {e.screen_edit_view_items(state,|s|{s.collapsed.insert(path.to_owned(),true);});}
                        Some(i)
                    }
                    "LEFT"=>view.parent(i),
                    "RIGHT" if collapsed&&collapsible=>{
                        if let Some(path)=view.path(i) {e.screen_edit_view_items(state,|s|{s.collapsed.insert(path.to_owned(),false);});}
                        Some(i)
                    }
                    _=>child.filter(|&j|view.visible(j,items)),
                }
            }else{(0..view.rows.len()).find(|&j|view.visible(j,items))}
        }
        _=>active.or(target),
    };
    let Some(i)=idx else {return Ok(if MODE==1 {FINISHED}else{"CANCELLED|PASS_THROUGH"});};
    let Some(path)=view.path(i) else {return Ok(CANCELLED);};
    let selected=if MODE==3 {
        let indices=t.member_value("ui_view").and_then(|v|v.get("selected")).and_then(Value::as_array)
            .into_iter().flatten().filter_map(|p|view.index(p.as_str()?)).collect::<Vec<_>>();
        if !indices.is_empty() {indices}else{
            let indices=e.screen_view_items(state).into_iter().flat_map(|s|&s.selected)
                .filter_map(|p|view.index(p)).collect::<Vec<_>>();
            if indices.is_empty() {vec![i]}else{indices}
        }
    }else{Vec::new()};
    let changed=match MODE {
        0 if range&&view.kind!="OUTLINER"=>true,
        0|1=>select(e,t,&view,i,event,extend,range,r)?,
        2=>rename(e,t,&view,i,event,r)?,
        3=>delete(e,t,&view,&selected,event,r)?,
        _=>drop_item(e,t,&view,i,event,r)?,
    };
    if !changed {return Ok(CANCELLED);}
    if MODE<=3 {
        e.screen_edit_view_items(state,|s|match MODE {
            0|1=>{
                if !extend&&!range {s.selected.clear();}
                if range {
                    let from=active.unwrap_or(i);
                    let rows=(from.min(i)..=from.max(i)).filter(|&j|j==from||j==i||view.visible(j,Some(s)))
                        .filter_map(|j|view.path(j).map(str::to_owned)).collect::<Vec<_>>();
                    s.selected.extend(rows);
                    s.selected.sort_unstable();s.selected.dedup();
                }else{
                    if !s.selected.iter().any(|p|p==path) {s.selected.push(path.to_owned());}
                    s.active=Some(path.to_owned());
                }
            }
            2=>s.renaming=if event.get("name").is_none(){Some(path.to_owned())}else{None},
            _=>{s.active=None;s.selected.clear();s.renaming=None;}
        });
    }
    if matches!(MODE,0..=2) {
        let visible=event.get("rows_visible").and_then(Value::as_i64).filter(|&n|n>0).unwrap_or(1);
        let scroll=e.value(state)?.int("state.scroll_offset");
        let row=i as i64;
        let next=if row<scroll {row}else if row>=scroll.saturating_add(visible) {row-visible+1}else{scroll};
        if next!=scroll {e.screen_fields(&[(state,&[Field::Int("state.scroll_offset",next)])])?;}
    }
    Ok(FINISHED)
}
