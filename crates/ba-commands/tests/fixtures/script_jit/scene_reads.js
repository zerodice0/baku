// Reads scene objects, whose missing keys run the host's own program code, inside hot code.
const out=[]; const S=(f)=>{try{return f()}catch(e){return String(e)}};
const o=D.objects.new("x",D.meshes.new("x")); o.data.vertices.add(3); C.scene.collection.objects.link(o); o.modifiers.new("S","SUBSURF"); o["own"]=7;
const ev=(n)=>D.objects.get(n).evaluated_get(C.evaluated_depsgraph_get());
out.push(S(()=>{let s=0;for(let i=0;i<3000;i++){const m=ev("x").to_mesh();s+=m.vertices.length;ev("x").to_mesh_clear();}return s;}));
function reads(o,n){let s=0,t="";for(let i=0;i<n;i++){const a=i*2,b=o.empty_display_size,c=o.name;s+=a+b+c.length+o.location.x;t=c+a;}return [s,t];}
out.push(S(()=>reads(o,5000)));
function keyed(o,n){const keys=["own","none"];let s=0;for(let i=0;i<n;i++){const a=i+1,v=S(()=>o[keys[i&1]]);s+=a+(typeof v==="number"?v:1);}return s;}
out.push(S(()=>keyed(o,5000)));
function mixed(xs,n){let s=0;for(let i=0;i<n;i++){const x=xs[i%xs.length],k=i&3;s+=k+x.name.length+(x.type===undefined?1:x.type.length);}return s;}
out.push(S(()=>mixed([{name:"ab"},o,{name:"c",type:"zz"},o.data],8000)));
function nested(o,n){const f=(a,b)=>a.name.length*b,g=(a,b)=>f(a,b)+f(a,b+1);let s=0;for(let i=0;i<n;i++)s+=g(o,i);return s;}
out.push(S(()=>nested(o,8000)));
return out;
