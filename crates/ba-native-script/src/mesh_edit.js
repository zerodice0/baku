function meshObjectMethods(o) {
    let temporary;
    const snapshot = (evaluated) => {
        __flush();
        return call("object.evaluated_mesh", { object:o.name,evaluated });
    };
    const toMesh = (evaluated, options={}) => {
        check("Object.to_mesh",options,["preserve_all_data_layers","depsgraph"]);
        if (options.preserve_all_data_layers && !options.depsgraph)
            throw new TypeError("preserve_all_data_layers requires a depsgraph");
        if (temporary) temporary.clear();
        const data = snapshot(evaluated);
        temporary = data ? meshObjectView(data) : null;
        return temporary?.data ?? null;
    };
    const clear = () => { temporary?.clear(); temporary=null; };
    return {
        to_mesh:opts=>toMesh(false,opts),
        to_mesh_clear:clear,
        evaluated_get:()=>{
            let evaluated;
            let owned;
            const base = object(o);
            return closed("Object.evaluated", {
                get name(){return o.name;}, get type(){return o.type;},
                get original(){return base;},get is_evaluated(){return true;},
                get data(){
                    if (o.type!=="MESH") return base.data;
                    if (evaluated===undefined) {
                        const raw=snapshot(true);
                        evaluated=raw ? meshObjectView(raw) : null;
                    }
                    return evaluated?.data ?? null;
                },
                get matrix_world(){return base.matrix_world;},
                get location(){return base.location;},
                get dimensions(){return base.dimensions;},
                to_mesh:(opts={})=>{
                    check("Object.to_mesh",opts,["preserve_all_data_layers","depsgraph"]);
                    if (opts.preserve_all_data_layers && !opts.depsgraph)
                        throw new TypeError("preserve_all_data_layers requires a depsgraph");
                    owned?.clear();
                    const raw=snapshot(true);
                    owned=raw ? meshObjectView(raw) : null;
                    return owned?.data ?? null;
                },
                to_mesh_clear:()=>{owned?.clear();owned=null;},
            });
        },
    };
}

function meshObjectView(initial) {
    let data=initial;
    const live=()=>{
        if(data===null)throw new ReferenceError("the temporary mesh was cleared");
        return data;
    };
    const collection=(getRows, read)=>closed("Mesh collection", {
        get length(){return getRows(live()).length;},
        *[Symbol.iterator](){for(let i=0;i<getRows(live()).length;i++)yield read(live(),i);},
        foreach_get:(attr, out)=>{
            let n=0;
            for(let i=0;i<getRows(live()).length;i++) {
                const value=read(live(),i)[attr];
                if (value===undefined) throw new Error("unsupported mesh column: "+attr);
                if (value!==null && typeof value==="object") {
                    for(const x of value) out[n++]=x;
                } else out[n++]=value;
            }
            if(n!==out.length)throw new RangeError("mesh column length does not match buffer");
        },
    },key=>{
        if(!/^\d+$/.test(key))return undefined;
        const i=Number(key), d=live();
        return i<getRows(d).length ? read(d,i) : undefined;
    });
    const offsets=[];
    const loopRows=[];
    const edgeIndices=new Map(live().edges.map(([a,b],i)=>[Math.min(a,b)+":"+Math.max(a,b),i]));
    for(const f of live().faces) {
        offsets.push(loopRows.length);
        for(let i=0;i<f.length;i++) {
            const a=f[i],b=f[(i+1)%f.length];
            loopRows.push([a,edgeIndices.get(Math.min(a,b)+":"+Math.max(a,b))]);
        }
    }
    const vertices=collection(d=>d.positions,(d,i)=>({index:i,co:Vector(d.positions[i])}));
    const edges=collection(d=>d.edges,(d,i)=>({index:i,vertices:d.edges[i].slice()}));
    const polygons=collection(d=>d.faces,(d,i)=>({index:i,vertices:d.faces[i].slice(),loop_start:offsets[i],loop_total:d.faces[i].length,use_smooth:d.smooth,material_index:0}));
    const loops=collection(()=>loopRows,(_,i)=>({index:i,vertex_index:loopRows[i][0],edge_index:loopRows[i][1]}));
    return {
        clear(){data=null;},
        data:closed("Mesh",{
            get name(){return live().name;},
            get vertices(){live();return vertices;}, get edges(){live();return edges;},
            get polygons(){live();return polygons;}, get loops(){live();return loops;},
            get materials(){return live().materials.map(n=>D.materials.get(n));},
        }),
    };
}

const meshObjectOps={
    convert(opts={},ctx){
        check("object.convert",opts,["target","keep_original","merge_customdata"]);
        const target=opts.target??"MESH";
        if(target!=="MESH")return unsupported("object.convert: "+target);
        if(opts.merge_customdata===false)return unsupported("object.convert.merge_customdata=false");
        __flush();
        const made=[];
        let updated=false;
        for(const ob of targets(ctx)) {
            const src=findObject(ob.name);
            if(!src)continue;
            if(!["MESH","FONT"].includes(src.type)) {
                if (["CURVE","SURFACE","META","CURVES"].includes(src.type))
                    return unsupported("object.convert: "+src.type+" source");
                continue;
            }
            const name=opts.keep_original ? unique(state.objects,src.name) : src.name;
            const data=unique(state.meshes,name);
            const rec=call("object.convert",{object:src.name,target,result:name,data});
            if(opts.keep_original) {append(state.objects,rec);made.push(rec);}
            else Object.assign(src,rec);
            append(state.meshes,{name:data});
            updated=true;
        }
        if(!updated)return ["CANCELLED"];
        if(made.length){selectOnly(made[made.length-1]);for(const rec of made)rec.selected=true;}
        changed();
        return ["FINISHED"];
    },
};
