// Writes to the runtime's own objects between and inside hot code.
const out=[]; const S=(f)=>{try{return f()}catch(e){return String(e)}};
function hot(n){let s=0;for(let i=0;i<n;i++){s+=Math.sin(i*0.1)+Math.floor(i/3);}return s;}
out.push(hot(6000)); const sin=Math.sin; Math.sin=Math.cos; out.push(hot(6000)); Math.sin=x=>x*2; out.push(hot(6000)); Math.sin=sin; out.push(hot(6000));
function cnt(k,n){const m=new Map();for(let i=0;i<n;i++){m.set(i%7,(m.get(i%7)||0)+k);}return [...m.values()].join();}
out.push(cnt(1,5000)); const get=Map.prototype.get; let calls=0; Map.prototype.get=function(k){calls++;return get.call(this,k)}; out.push(cnt(2,5000),calls); Map.prototype.get=get; out.push(cnt(3,5000),calls);
function props(n){const o={a:1};let s=0;for(let i=0;i<n;i++){s+=o.zz===undefined?1:o.zz;}return s;}
out.push(props(5000)); Object.prototype.zz=5; out.push(props(5000)); delete Object.prototype.zz; out.push(props(5000));
function shared(n){let s=0;for(let i=0;i<n;i++){Array.shared=i;s+=Array.shared+[1,2,i].length;}return s;}
out.push(shared(20000)); delete Array.shared;
const w=new WeakMap(); Object.defineProperty(Array,'w',{value:w,configurable:true});
function weak(n){let s=0;for(let i=0;i<n;i++){const k={i};w.set(k,i);s+=w.get(k)+Math.abs(-i);}return s;}
out.push(weak(60000)); delete Array.w;
function str(n){let s=0;for(let i=0;i<n;i++)s+='abcdef'.charCodeAt(i%6);return s;}
out.push(str(5000)); const cc=String.prototype.charCodeAt; String.prototype.charCodeAt=function(){return 1}; out.push(str(5000)); String.prototype.charCodeAt=cc; out.push(str(5000));
const push=Array.prototype.push, pop=Array.prototype.pop; function pp(n){const a=[];for(let i=0;i<n;i++){a.push(i,i+1);a.pop();}return a.length+a.slice(-2).join();}
out.push(pp(3000)); Array.prototype.pop=function(){return pop.call(this)}; out.push(pp(3000)); Array.prototype.pop=pop; out.push(pp(3000));
return out;
