use super::{Edit,Handle,Key,NativeEngine,Result,ShimError};
use ba_blend::Value;

const NAMES: &[&str] = &[
    "EMPTY","VIEW_3D","GRAPH_EDITOR","OUTLINER","PROPERTIES","FILE_BROWSER","IMAGE_EDITOR",
    "INFO","SEQUENCE_EDITOR","TEXT_EDITOR","","","DOPESHEET_EDITOR","NLA_EDITOR","","",
    "NODE_EDITOR","","CONSOLE","PREFERENCES","CLIP_EDITOR","TOPBAR","STATUSBAR","SPREADSHEET","PROJECT",
];
const NODE_TYPES:&[&str]=&["ShaderNodeTree","CompositorNodeTree","TextureNodeTree","GeometryNodeTree"];

fn subtype(space:Value<'_>)->&str {
    match space.int("spacetype") {
        2=>if space.int("mode")==1 {"DRIVERS"}else{"FCURVES"},
        5=>if space.int("browse_mode")==1 {"ASSETS"}else{"FILES"},
        6=>if space.int("mode")==3 {"UV"}else{"IMAGE_EDITOR"},
        12=>if space.int("mode")==6 {"TIMELINE"}else{"DOPESHEET"},
        16=>space.string("tree_idname"),
        i=>NAMES.get(i as usize).copied().unwrap_or("EMPTY"),
    }
}
fn choices(ty:usize)->&'static [&'static str] {
    match ty {2=>&["FCURVES","DRIVERS"],5=>&["FILES","ASSETS"],6=>&["IMAGE_EDITOR","UV"],
        12=>&["DOPESHEET","TIMELINE"],16=>NODE_TYPES,_=>&[]}
}
fn set_subtype(e:&mut Edit<'_>,key:Key,old:Option<Value<'_>>,name:&str)->Result<()> {
    let mode=old.map_or(0,|v|v.int("mode"));
    let prev=old.map_or(0,|v|v.int("mode_prev"));
    match name {
        "FILES"|"ASSETS"=>e.int(key,"browse_mode",i64::from(name=="ASSETS")),
        "DRIVERS"|"FCURVES"=>e.int(key,"mode",i64::from(name=="DRIVERS")),
        "UV"=>{if mode!=3 {e.int(key,"mode_prev",mode)?;} e.int(key,"mode",3)},
        "IMAGE_EDITOR"=>e.int(key,"mode",prev),
        "TIMELINE"=>{if mode!=6 {e.int(key,"mode_prev",mode.max(3))?;} e.int(key,"mode",6)},
        "DOPESHEET"=>e.int(key,"mode",if prev==6||prev==0 {3}else{prev}),
        node if NODE_TYPES.contains(&node)=>super::screen_rna::set_node_tree_type(e,key,node),
        _=>Ok(()),
    }
}
fn set_regions(e:&mut Edit<'_>, to:Key, first:u64,last:u64)->Result<()> {
    e.ptr(to,"regionbase.first",first)?;
    e.ptr(to,"regionbase.last",last)
}

pub(super) fn create(e:&mut Edit<'_>,area:Key,ty:usize,scene:Value<'_>,header:i64)->Result<Key> {
    const UI:[i64;3]=[4,4,1];
    const TOOLS:[i64;3]=[5,3,1];
    const SHELF:[i64;3]=[14,2,1];
    const SHELF_HEADER:[i64;3]=[15,130,0];
    let h=[1,header,0];
    let foot=[11,3-header,0];
    let channel=[2,3,0];
    let win=[0,0,0];
    let th=[12,header,129];
    let (structure,regions):(_, &[[i64;3]])=match ty {
        0=>("SpaceLink",&[]),
        1=>("View3D",&[h,th,SHELF,SHELF_HEADER,TOOLS,UI,win]),
        2=>("SpaceIpo",&[h,[11,3-header,1],channel,[4,4,0],win]),
        3=>("SpaceOops",&[h,win]),
        4=>("SpaceButs",&[h,[9,3,0],[2,1,0],win]),
        5=>("SpaceFile",&[[1,1,0],[5,3,0],[4,1,20],[10,2,20],[6,4,1],win]),
        6=>("SpaceImage",&[h,SHELF,SHELF_HEADER,th,UI,TOOLS,win]),
        7=>("SpaceInfo",&[h,win]),
        8=>("SpaceSeq",&[h,th,foot,[16,386,0],UI,[5,3,0],channel,[7,1,1],win]),
        9=>("SpaceText",&[h,foot,UI,win]),
        12=>("SpaceAction",&[h,foot,channel,UI,win]),
        13=>("SpaceNla",&[h,[11,3-header,1],channel,[4,4,0],win]),
        16=>("SpaceNode",&[h,SHELF,SHELF_HEADER,[4,4,0],TOOLS,win]),
        18=>("SpaceConsole",&[h,win]),
        19=>("SpaceUserPref",&[[1,2,0],[4,3,0],[10,34,20],win]),
        20=>("SpaceClip",&[h,[5,3,0],[4,4,0],channel,[7,0,0],win]),
        21=>("SpaceTopBar",&[h]),
        22=>("SpaceStatusBar",&[h]),
        23=>("SpaceSpreadsheet",&[h,foot,[5,3,0],UI,win]),
        24=>("SpaceProject",&[[1,2,0],[4,3,0],[10,34,20],win]),
        _=>return Err(ShimError::value("unsupported editor type")),
    };
    let space=e.add(area.owner,structure,1)?;
    e.int(space,"spacetype",ty as i64)?;
    match ty {
        1=>{
            e.ptr(space,"camera",scene.ptr("camera"))?;
            for (k,v) in [("scenelock",1),("flag",2048),("flag2",(1<<3)|(1<<4)|(1<<7)|(1<<18)|(1<<19)),
                ("gridflag",23),("gridlines",16),("gridsubdiv",10),("shading.type",3),("shading.prev_type",3)] {e.int(space,k,v)?;}
            e.floats(space,"lens",&[50.])?;
            e.floats(space,"grid",&[1.])?;
            let dna = e.file.dna();
            let modern = dna.find("View3D").is_some_and(|s| dna.field(s, "clip_start").is_some());
            if modern {
                e.floats(space,"clip_start",&[0.01])?;
                e.floats(space,"clip_end",&[1000.])?;
            } else {
                e.floats(space,"near",&[0.01])?;
                e.floats(space,"far",&[1000.])?;
            }
        }
        2=>{
            let ads=e.add(area.owner,"bDopeSheet",1)?;
            e.ptr(ads,"source",scene.old())?;
            e.ptr(space,"ads",ads.old)?;
            e.int(space,"flag",1<<16)?;
        }
        3=>{
            e.int(space,"filter_id_type",i64::from(u16::from_le_bytes(*b"GR")))?;
            e.int(space,"flag",224)?;
            e.int(space,"outlinevis",15)?;
            e.int(space,"show_restrict_flags",(1 << 0) | (1 << 2) | (1 << 4))?;
            e.int(space,"filter",1<<18)?;
        }
        4=>e.int(space,"visible_tabs",u32::MAX.into())?,
        6=>{e.int(space,"flag",(1<<9)|(1<<12)|(1<<22))?;e.int(space,"overlay.flag",3)?;e.floats(space,"overlay.passepartout_alpha",&[0.5])?;}
        8=>e.int(space,"view",1)?,
        12=>{e.int(space,"mode",3)?;e.int(space,"mode_prev",3)?;}
        16=>{e.string(space,"tree_idname","ShaderNodeTree")?;e.floats(space,"overlay.passepartout_alpha",&[0.5])?;}
        23=>e.int(space,"filter_flag",2)?,
        _=>{},
    }
    for &[kind,alignment,flags] in regions {
        let r=e.add(area.owner,"ARegion",1)?;
        e.int(r,"regiontype",kind)?;
        e.int(r,"alignment",alignment)?;
        e.int(r,"flag",flags)?;
        if ty==1&&kind==0 {
            let rv=e.add(area.owner,"RegionView3D",1)?;
            e.floats(rv,"viewquat",&[1.,0.,0.,0.])?;
            e.floats(rv,"dist",&[10.])?;
            e.int(rv,"persp",1)?;
            e.ptr(r,"regiondata",rv.old)?;
        }
        if ty==16&&kind==0 {
            for parent in ["v2d.tot","v2d.cur"] {
                for (axis,val) in [("xmin",-256.),("xmax",768.),("ymin",-256.),("ymax",768.)] {
                    e.floats(r,&format!("{parent}.{axis}"),&[val])?;
                }
            }
        }
        e.push(area,"regionbase",r)?;
    }
    Ok(space)
}

impl NativeEngine {
    pub fn screen_space_type(&self, area:Handle, ui:bool)->Result<&str> {
        let a=self.value(area)?;
        if a.ty()!="ScrArea" {return Err(ShimError::value("expected Area"));}
        if ui && let Some(space)=a.list("spacedata").next() {return Ok(subtype(space));}
        Ok(NAMES.get(a.int("spacetype") as usize).copied().unwrap_or("EMPTY"))
    }
    pub fn screen_set_space(&mut self,area:Handle,scene:Handle,name:&str,ui:bool,cycle:bool)->Result<bool> {
        self.writable(area)?;
        let a=self.value(area)?;
        if a.ty()!="ScrArea" || matches!(a.int("spacetype"),21|22) {return Ok(false);}
        let ty=if ui {
            (0..NAMES.len()).find(|&i|choices(i).contains(&name)).or_else(||NAMES.iter().position(|&n|n==name))
        }else{NAMES.iter().position(|&n|n==name)};
        let Some(ty)=ty.filter(|_|!name.is_empty()) else {return Err(ShimError::value(format!("unknown editor type '{name}'")));};
        let changed=ty as i64!=a.int("spacetype");
        let selected=a.list("spacedata").find(|space|space.int("spacetype")==ty as i64);
        let options=choices(ty);
        let sub=if ui&&options.contains(&name) {Some(name)}else if cycle&&!changed&&!options.is_empty(){
            let old=selected.map(subtype).unwrap_or("");
            let next=options.iter().position(|&name|name==old).map_or(0,|i|(i+1)%options.len());
            Some(options[next])
        }else{None};
        self.edit_view_state(|e|{
            let a=e.value(area.key)?;
            let selected=a.list("spacedata").find(|space|space.int("spacetype")==ty as i64);
            let key=if changed {
                if let Some(active)=a.list("spacedata").next() {
                    set_regions(e,Key::data(area.owner(),active.old()),a.ptr("regionbase.first"),a.ptr("regionbase.last"))?;
                }
                let key=if let Some(old)=selected {
                    let key=Key::data(area.owner(),old.old());
                    e.unlink(area.key,"spacedata",key)?;
                    set_regions(e,area.key,old.ptr("regionbase.first"),old.ptr("regionbase.last"))?;
                    set_regions(e,key,0,0)?;
                    key
                }else{
                    let header=a.list("regionbase").find(|r|r.int("regiontype")==1).map_or(1,|r|r.int("alignment")&15);
                    set_regions(e,area.key,0,0)?;
                    let scene=e.value(scene.key)?;
                    create(e,area.key,ty,scene,if header==2 {2}else{1})?
                };
                e.prepend(area.key,"spacedata",key)?;
                e.int(area.key,"spacetype",ty as i64)?;
                e.int(area.key,"butspacetype",0)?;
                e.int(area.key,"butspacetype_subtype",0)?;
                e.int(area.key,"region_active_win",0)?;
                key
            }else if let Some(old)=selected {Key::data(area.owner(),old.old())}else{return Ok(());};
            if let Some(sub)=sub {set_subtype(e,key,selected,sub)?;}
            Ok(())
        })?;
        if changed {self.screen_arrange_regions(area)?;}
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{RnaRef, RnaValue};

    #[test]
    fn new_editor_spaces_and_regions_are_live_rna_records() -> Result<()> {
        let mut engine = NativeEngine::init_default(false)?;
        let scene = engine.active_scene()?;
        let screen = engine.screen_active(None).unwrap();
        let area = engine.collection_items(screen, "areas")?.into_iter()
            .find(|&area| engine.screen_space_type(area, false).is_ok_and(|kind|kind=="VIEW_3D")).unwrap();
        let RnaValue::Ref(spaces) = RnaRef::Record(area).get(&engine, "spaces")? else { panic!("expected Area.spaces"); };
        let RnaValue::Ref(regions) = RnaRef::Record(area).get(&engine, "regions")? else { panic!("expected Area.regions"); };
        let original = spaces.at(&engine, 0)?;

        assert!(engine.screen_set_space(area, scene, "UV", true, false)?);
        let image = spaces.at(&engine, 0)?;
        assert_eq!(engine.value(image)?.ty(), "SpaceImage");
        assert_eq!(spaces.get(&engine, "active")?, RnaValue::Ref(RnaRef::Record(image)));
        assert_eq!(engine.screen_space_type(area, true)?, "UV");
        let image_window = regions.items(&engine)?.into_iter().find(|&region| {
            engine.value(region).is_ok_and(|value| value.int("regiontype") == 0)
        }).unwrap();

        assert!(engine.screen_set_space(area, scene, "TEXT_EDITOR", false, false)?);
        let text_space = spaces.at(&engine, 0)?;
        assert_eq!(engine.value(text_space)?.ty(), "SpaceText");
        let text = engine.create_text("Workspace Script", "print('hello')")?;
        engine.set_ptr(text_space, "text", Some(text))?;
        assert_eq!(engine.ptr(text_space, "text")?, Some(text));
        engine.set_ptr(text_space, "text", None)?;
        assert_eq!(engine.ptr(text_space, "text")?, None);
        assert!(!regions.items(&engine)?.contains(&image_window));
        assert!(engine.screen_set_space(area, scene, "UV", true, false)?);
        assert_eq!(spaces.at(&engine, 0)?, image);
        assert!(regions.items(&engine)?.contains(&image_window));
        assert!(engine.screen_set_space(area, scene, "VIEW_3D", false, false)?);
        assert_eq!(spaces.at(&engine, 0)?, original);
        Ok(())
    }
}
