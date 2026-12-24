// The shape of the serializable records is the modifier command schema.
// Never pass host-backed values or live object wrappers through JSON.
const modifierDefaults={
    BOOLEAN:{operation:"DIFFERENCE",solver:"EXACT",operand_type:"OBJECT",object:null,collection:null,
        use_self:false,use_hole_tolerant:false,double_threshold:0.000001,material_mode:"INDEX"},
    SUBSURF:{levels:1,render_levels:2,subdivision_type:"CATMULL_CLARK"},
    MIRROR:{use_axis:[true,false,false],use_mirror_merge:true,merge_threshold:0.001},
    ARRAY:{count:2,use_relative_offset:true,relative_offset_displace:[1,0,0],
        use_constant_offset:false,constant_offset_displace:[1,0,0],use_merge_vertices:false,merge_threshold:0.01},
    SOLIDIFY:{thickness:0.01,offset:-1,use_rim:true},
    BEVEL:{width:0.1,segments:1,limit_method:"ANGLE",angle_limit:Math.PI/6,affect:"EDGES"},
    DISPLACE:{strength:1,mid_level:0.5,direction:"NORMAL"},
    TRIANGULATE:{quad_method:"BEAUTY",ngon_method:"BEAUTY",min_vertices:4}
};
function setActiveModifier(o,activeModifier){
    for(const modifier of o.modifiers)modifier.is_active=modifier===activeModifier;
    changed();
}
function moveModifier(o,from,to,partial=false){
    if(!Number.isInteger(from) || from<0 || from>=o.modifiers.length)
        throw new RangeError("Invalid original modifier index '"+from+"'");
    if(!Number.isInteger(to) || to<0 || to>=o.modifiers.length)
        throw new RangeError("Cannot move modifier beyond the end of the stack");
    if(from!==to){
        const pinned=!!o.modifiers[from].use_pin_to_last;
        const step=from<to?1:-1;
        for(let i=from+step;i!==to+step;i+=step){
            if(pinned!==!!o.modifiers[i].use_pin_to_last && pinned===(step<0)){
                if(!partial || i===from+step)return false;
                to=i-step;
                break;
            }
        }
        o.modifiers.splice(to,0,o.modifiers.splice(from,1)[0]);
        changed();
    }
    return true;
}
function removeModifierAt(o,index){
    const activeModifier=o.modifiers[index].is_active;
    o.modifiers.splice(index,1);
    if(activeModifier)setActiveModifier(o,o.modifiers[index] ?? o.modifiers[index-1]);
    else changed();
}
function insertModifier(o,raw){
    let index=o.modifiers.length;
    if(!raw.use_pin_to_last)
        while(index && o.modifiers[index-1].use_pin_to_last)index--;
    o.modifiers.splice(index,0,raw);
    setActiveModifier(o,raw);
}
function modifierList(o){
    const path="bpy.types.Object.modifiers";
    const view=m=>wrap(m,raw=>{
        const fields={
            get name(){return raw.name;},get type(){return raw.type;},
            get is_active(){return !!raw.is_active;},
            get use_pin_to_last(){return !!raw.use_pin_to_last;},
            set use_pin_to_last(pin){
                if(typeof pin!=="boolean")throw new TypeError("use_pin_to_last: expected a boolean");
                if(pin===!!raw.use_pin_to_last)return;
                const index=o.modifiers.indexOf(raw);
                if(index<0)throw new Error("modifier not found");
                o.modifiers.splice(index,1);
                raw.use_pin_to_last=pin;
                let to=o.modifiers.length;
                while(to && o.modifiers[to-1].use_pin_to_last)to--;
                o.modifiers.splice(to,0,raw);
                changed();
            }
        };
        if(raw.type==="BOOLEAN"){
            for(const key of ["object","collection"])Object.defineProperty(fields,key,{
                get:()=>raw[key]===null?null:D[key==="object"?"objects":"collections"].get(raw[key]),
                set:value=>{raw[key]=value?.name??null;changed();}
            });
        }
        return bag(path+"."+raw.type,raw,fields);
    });
    return list(path,()=>o.modifiers,view,{
        new:(name,type)=>{
            if(typeof name==="object")({name,type}=name);
            if(o.type!=="MESH" || !Object.hasOwn(modifierDefaults,type))return unsupported(path+".new: "+type);
            const raw={name:unique(o.modifiers,name,false),type,show_viewport:true,show_render:true,
                use_pin_to_last:false,...JSON.parse(JSON.stringify(modifierDefaults[type]))};
            insertModifier(o,raw);
            return view(raw);
        },
        remove:mod=>{
            const index=o.modifiers.findIndex(m=>view(m)===mod);
            if(index===-1)throw new Error("modifier not found");
            removeModifierAt(o,index);
        },
        move:(from,to)=>{moveModifier(o,from,to);},
        clear:()=>{o.modifiers.length=0;changed();}
    },false,{active:{
        get:()=>view(o.modifiers.find(m=>m.is_active)),
        set:modifier=>{
            const raw=o.modifiers.find(m=>view(m)===modifier);
            if(!raw && modifier!==null)throw new Error("modifier not found");
            setActiveModifier(o,raw);
        }
    }});
}
function modifierContext(ctx){
    check("modifier context",ctx,["active_object","object","selected_objects","selected_editable_objects"]);
    const ob=ctx.object ?? ctx.active_object ?? active();
    const record=ob && findObject(typeof ob==="string"?ob:ob.name);
    const selection=()=>Array.from(ctx.selected_editable_objects ?? ctx.selected_objects
        ?? (ctx.object || ctx.active_object ? [ob] : selected()),item=>{
        return item && findObject(typeof item==="string"?item:item.name);
    }).filter(o=>o?.type==="MESH");
    return {record,selection};
}
function applyModifier(options={},ctx={}){
    const path="modifier_apply";
    check(path,options,["modifier","single_user","report","merge_customdata","all_keyframes","use_selected_objects"]);
    const {record,selection}=modifierContext(ctx);
    if(record?.type!=="MESH" || record.mode==="EDIT")
        throw new Error("modifier_apply: context is incorrect");
    let applied=false;
    for(const o of options.use_selected_objects?selection():[record]){
        const index=o.modifiers.findIndex(m=>m.name===options.modifier);
        if(index<0)continue;
        const m=o.modifiers[index];
        if(m.type==="BOOLEAN"){
            if(!["UNION","INTERSECT","DIFFERENCE"].includes(m.operation))
                return unsupported("BooleanModifier.operation: "+m.operation);
            const usesModifiedOperand=other=>other?.modifiers.some(modifier=>modifier.show_viewport!==false);
            const modifiedOperand=m.operand_type==="COLLECTION"
                ? state.objects.some(other=>other!==o && other.type==="MESH" && other.collections.includes(m.collection) && usesModifiedOperand(other))
                : usesModifiedOperand(findObject(m.object));
            if(modifiedOperand)return unsupported("BooleanModifier: evaluated operands require the daemon");
        }
        if(find(state.meshes,o.data)?.shape_keys)
            throw new Error("Modifier cannot be applied to a mesh with shape keys");
        let copy;
        if(state.objects.some(other=>other.name!==o.name && other.type==="MESH" && other.data===o.data)){
            if(!options.single_user)throw new Error("Modifiers cannot be applied to multi-user data");
            copy={...find(state.meshes,o.data),name:unique(state.meshes,o.data)};
        }
        const batch=m.type==="BOOLEAN" && index===0 && !copy && !options.report && options.merge_customdata!==false
            && !Array.isArray(o.uv) && !m.use_self && !m.use_hole_tolerant && m.material_mode==="INDEX"
            && m.double_threshold===0.000001;
        let result;
        if(batch){
            const modifier=m.solver==="FLOAT"?{...m,solver:"FAST"}:m;
            result=call("studio.apply",{object:o.name,modifier});
        }else{
            __flush();
            result=__call("studio.apply",{object:o.name,modifier:{...m,
                _apply_to_original:true,_report:!!options.report,
                _merge_customdata:options.merge_customdata!==false}});
        }
        if(copy){append(state.meshes,copy);o.data=copy.name;}
        o.faces=result?.faces??null;
        o.uv=result?.uv??null;
        o.primitive=null;
        removeModifierAt(o,index);
        applied=true;
    }
    return [applied?"FINISHED":"CANCELLED"];
}
function modifierMoveOperator(options,ctx,step){
    const path=step===0?"modifier_move_to_index":step<0?"modifier_move_up":"modifier_move_down";
    check(path,options,step===0?["modifier","index","use_selected_objects"]:["modifier"]);
    const {record,selection}=modifierContext(ctx);
    if(record?.type!=="MESH")throw new Error(path+": context is incorrect");
    let moved=false;
    for(const o of options.use_selected_objects?selection():[record]){
        const from=o.modifiers.findIndex(m=>m.name===options.modifier);
        if(from<0)continue;
        const to=step?from+step:Math.max(0,options.index??0);
        if(!Number.isInteger(to) || to<0 || to>=o.modifiers.length)continue;
        moved=moveModifier(o,from,to,step===0) || moved;
    }
    return [moved?"FINISHED":"CANCELLED"];
}
function directModifierOperator(run,poll){
    run.poll=(ctx={})=>poll(modifierContext(ctx));
    return run;
}
function directModifierEditable({record}){return record?.type==="MESH";}
function directModifierApplyPoll({record}){return record?.type==="MESH" && record.mode!=="EDIT";}
function directModifierCopyPoll({record,selection}){return record?.type==="MESH" && selection().some(o=>o!==record);}
const modifierOps={
    modifier_add:directModifierOperator((options={},ctx={})=>{
        check("modifier_add",options,["type","use_selected_objects"]);
        const {record,selection}=modifierContext(ctx);
        if(!directModifierEditable({record}))throw new Error("modifier_add: context is incorrect");
        const type=options.type??"SUBSURF";
        if(!Object.hasOwn(modifierDefaults,type))return unsupported("modifier_add: "+type);
        const name=type==="SUBSURF"?"Subdivision":type[0]+type.slice(1).toLowerCase();
        const targets=options.use_selected_objects?selection():[record];
        for(const o of targets)modifierList(o).new(name,type);
        return [targets.length?"FINISHED":"CANCELLED"];
    },directModifierEditable),
    modifier_remove:directModifierOperator((options={},ctx={})=>{
        check("modifier_remove",options,["modifier","report","use_selected_objects"]);
        const {record,selection}=modifierContext(ctx);
        if(!directModifierEditable({record}))throw new Error("modifier_remove: context is incorrect");
        let removed=false;
        for(const o of options.use_selected_objects?selection():[record]){
            const index=o.modifiers.findIndex(m=>m.name===options.modifier);
            if(index<0)continue;
            removeModifierAt(o,index);removed=true;
        }
        return [removed?"FINISHED":"CANCELLED"];
    },directModifierEditable),
    modifier_move_up:directModifierOperator((options={},ctx={})=>modifierMoveOperator(options,ctx,-1),directModifierEditable),
    modifier_move_down:directModifierOperator((options={},ctx={})=>modifierMoveOperator(options,ctx,1),directModifierEditable),
    modifier_move_to_index:directModifierOperator((options={},ctx={})=>modifierMoveOperator(options,ctx,0),directModifierEditable),
    modifier_apply:directModifierOperator(applyModifier,directModifierApplyPoll),
    modifier_copy_to_selected:directModifierOperator((options={},ctx={})=>{
        check("modifier_copy_to_selected",options,["modifier"]);
        const {record,selection}=modifierContext(ctx);
        if(!directModifierCopyPoll({record,selection}))throw new Error("modifier_copy_to_selected: context is incorrect");
        const m=record.modifiers.find(modifier=>modifier.name===options.modifier);
        if(!m)return ["CANCELLED"];
        for(const o of selection())if(o!==record){
            const raw=JSON.parse(JSON.stringify(m));
            raw.name=unique(o.modifiers,m.name,false);
            insertModifier(o,raw);
        }
        return ["FINISHED"];
    },directModifierCopyPoll),
    modifier_set_active:directModifierOperator((options={},ctx={})=>{
        check("modifier_set_active",options,["modifier"]);
        const {record}=modifierContext(ctx);
        if(!record)throw new Error("modifier_set_active: context is incorrect");
        setActiveModifier(record,record.modifiers.find(m=>m.name===options.modifier));
        return ["FINISHED"];
    },({record})=>!!record)
};
