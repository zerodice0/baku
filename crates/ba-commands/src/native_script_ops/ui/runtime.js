// Runs Blender's interface classes (translated into bl_ui.js) against the document and
// records their layouts. Python semantics the translation cannot express in JavaScript
// live here.
import { data as __D, context as __C, ops as __OPS, path as __ENGINE_PATH, __table_has, __table_poll,
    __ui_pack, __ui_meta, __ui_presets, __ui_region_categories, __track_origins, __wrap,
    app as __BAPP, types as __BTYPES } from "bpy";
import * as __mathutils from "mathutils";

// ------------------------------------------------------------------ symbols

const __N = Object.create(null);
function __ns(name) {
    let ns = __N[name];
    if (ns === undefined) { ns = { __name__: name }; __N[name] = ns; }
    return ns;
}
function __module(name) { return __ns(name); }
function __lazy(ns, name, thunk) {
    Object.defineProperty(ns, name, {
        configurable: true, enumerable: true,
        get() {
            Object.defineProperty(ns, name, { configurable: true, enumerable: true, writable: true, value: undefined });
            thunk();
            return ns[name];
        },
        set(value) { Object.defineProperty(ns, name, { configurable: true, enumerable: true, writable: true, value }); },
    });
}
function __split(key) { const i = key.indexOf(":"); return [key.slice(0, i), key.slice(i + 1)]; }
function __def(key, thunk) { const [module, name] = __split(key); __lazy(__ns(module), name, thunk); }
function __alias(key, first) {
    const [module, name] = __split(key);
    const [from, source] = __split(first);
    __lazy(__ns(module), name, () => { void __ns(from)[source]; });
}
let __MODULES = [], __CLASSES = {}, __OPERATOR_CLASSES = [];
function __catalog(modules, classes, operators) {
    __MODULES = modules; __CLASSES = classes; __OPERATOR_CLASSES = operators;
    __catalogTypes();
}
function __symbol(key) { const [module, name] = __split(key); return __ns(module)[name]; }

// ------------------------------------------------------------------ values

class __Dict {
    constructor(pairs) {
        this.m = new Map();
        if (pairs) for (const [k, v] of pairs) this.set(k, v);
    }
    static key(k) { return Array.isArray(k) ? "\u0000" + JSON.stringify(k) : k; }
    set(k, v) { this.m.set(__Dict.key(k), [k, v]); }
    has(k) { return this.m.has(__Dict.key(k)); }
    get(k, d) { const e = this.m.get(__Dict.key(k)); return e === undefined ? (d === undefined ? null : d) : e[1]; }
    item(k) { const e = this.m.get(__Dict.key(k)); if (e === undefined) throw __KeyError(__repr(k)); return e[1]; }
    delete(k) { if (!this.m.delete(__Dict.key(k))) throw __KeyError(__repr(k)); }
    keys() { return [...this.m.values()].map(e => e[0]); }
    values() { return [...this.m.values()].map(e => e[1]); }
    items() { return [...this.m.values()].map(e => [e[0], e[1]]); }
    get size() { return this.m.size; }
    update(other) { for (const [k, v] of __entries(other)) this.set(k, v); }
    setdefault(k, d) { if (!this.has(k)) this.set(k, d === undefined ? null : d); return this.item(k); }
    pop(k, d) {
        if (this.has(k)) { const v = this.item(k); this.m.delete(__Dict.key(k)); return v; }
        if (d !== undefined) return d;
        throw __KeyError(__repr(k));
    }
    copy() { return new __Dict(this.items()); }
    clear() { this.m.clear(); }
}

function __isRna(x) { return x !== null && typeof x === "object" && x.__h !== undefined; }
function __rnaKey(x) { return x.__h + "/" + (x.__ui_prefix ?? ""); }

function __t(x) {
    if (x === null || x === undefined || x === false) return false;
    if (x === true) return true;
    switch (typeof x) {
        case "number": return x !== 0;
        case "string": return x.length > 0;
        case "function": return true;
    }
    if (Array.isArray(x)) return x.length > 0;
    if (x instanceof Set || x instanceof __Dict || x instanceof Map) return x.size > 0;
    if (typeof x.__bool__ === "function") return !!x.__bool__();
    if (typeof x.__len__ === "function") return x.__len__() > 0;
    if (typeof x.length === "number" && typeof x.values === "function") return x.length > 0;
    return true;
}
const __bool = __t;

function __eq(a, b) {
    if (a === b) return true;
    if (a === null || a === undefined) return b === null || b === undefined;
    if (b === null || b === undefined) return false;
    const ta = typeof a, tb = typeof b;
    if (ta === "boolean" && tb === "number" || ta === "number" && tb === "boolean") return Number(a) === Number(b);
    if (ta !== "object" || tb !== "object") return false;
    if (Array.isArray(a) || Array.isArray(b)) {
        const x = Array.isArray(a) ? a : __list(a), y = Array.isArray(b) ? b : __list(b);
        return x.length === y.length && x.every((v, i) => __eq(v, y[i]));
    }
    if (a instanceof Set) return b instanceof Set && a.size === b.size && [...a].every(v => __in(v, b));
    if (a instanceof __Dict) return b instanceof __Dict && a.size === b.size && a.items().every(([k, v]) => b.has(k) && __eq(v, b.item(k)));
    if (__isRna(a)) return __isRna(b) && __rnaKey(a) === __rnaKey(b);
    return false;
}
function __is(a, b) { return a === b || __isRna(a) && __isRna(b) && __rnaKey(a) === __rnaKey(b) || (a ?? null) === (b ?? null); }

function __in(x, c) {
    if (typeof c === "string") return c.includes(x);
    if (Array.isArray(c)) return c.some(v => __eq(v, x));
    if (c instanceof Set) return c.has(x) || typeof x === "object" && [...c].some(v => __eq(v, x));
    if (c instanceof __Dict) return c.has(x);
    if (c === null || c === undefined) throw __TypeError("argument of type 'NoneType' is not iterable");
    if (typeof c.__contains__ === "function") return c.__contains__(x);
    if (typeof c.values === "function") {
        if (typeof x === "string" && typeof c.get === "function") return c.get(x) != null;
        return c.values().some(v => __eq(v, x));
    }
    if (typeof c[Symbol.iterator] === "function") return [...c].some(v => __eq(v, x));
    return c[x] !== undefined;
}

function __cmp(op, a, b) {
    if (a instanceof Set && b instanceof Set) {
        const sub = (x, y) => [...x].every(v => __in(v, y));
        if (op === "<") return a.size < b.size && sub(a, b);
        if (op === "<=") return sub(a, b);
        if (op === ">") return b.size < a.size && sub(b, a);
        return sub(b, a);
    }
    let c;
    if (a !== null && typeof a === "object") {
        const x = __list(a), y = __list(b);
        let i = 0;
        while (i < x.length && i < y.length && __eq(x[i], y[i])) i++;
        c = i < x.length && i < y.length ? (x[i] < y[i] ? -1 : 1) : x.length - y.length;
    } else {
        if (a === null || b === null) throw __TypeError("unorderable types");
        c = a < b ? -1 : a > b ? 1 : 0;
    }
    return op === "<" ? c < 0 : op === "<=" ? c <= 0 : op === ">" ? c > 0 : c >= 0;
}

function __add(a, b) {
    if (Array.isArray(a)) return a.concat(__list(b));
    if (a !== null && typeof a === "object" && typeof a.__add__ === "function") return a.__add__(b);
    return a + b;
}
function __sub(a, b) {
    if (a instanceof Set) return new Set([...a].filter(v => !__in(v, b)));
    if (a !== null && typeof a === "object" && typeof a.__sub__ === "function") return a.__sub__(b);
    return a - b;
}
function __mul(a, b) {
    if (typeof a === "string") return a.repeat(Math.max(0, b));
    if (typeof b === "string") return b.repeat(Math.max(0, a));
    if (Array.isArray(a)) { const r = []; for (let i = 0; i < b; i++) r.push(...a); return r; }
    if (a !== null && typeof a === "object" && typeof a.__mul__ === "function") return a.__mul__(b);
    return a * b;
}
function __mod(a, b) {
    if (typeof a === "string") return __percent(a, b);
    return ((a % b) + b) % b;
}
function __floordiv(a, b) { return Math.floor(a / b); }
function __or(a, b) {
    if (a instanceof Set) return new Set([...a, ...__iter(b)]);
    if (a instanceof __Dict) { const d = a.copy(); d.update(b); return d; }
    if (typeof a === "boolean" && typeof b === "boolean") return a || b;
    return a | b;
}
function __and(a, b) {
    if (a instanceof Set) return new Set([...a].filter(v => __in(v, b)));
    if (typeof a === "boolean" && typeof b === "boolean") return a && b;
    return a & b;
}
function __xor(a, b) {
    if (a instanceof Set) return new Set([...[...a].filter(v => !__in(v, b)), ...[...__iter(b)].filter(v => !__in(v, a))]);
    return a ^ b;
}
function __iadd(a, b) { if (Array.isArray(a)) { a.push(...__iter(b)); return a; } return __add(a, b); }
function __ior(a, b) {
    if (a instanceof Set) { for (const v of __iter(b)) a.add(v); return a; }
    if (a instanceof __Dict) { a.update(b); return a; }
    return __or(a, b);
}
function __land(a, b) { return __t(a) ? b() : a; }
function __lor(a, b) { return __t(a) ? a : b(); }

function __len(x) {
    if (x === null || x === undefined) throw __TypeError("object of type 'NoneType' has no len()");
    if (typeof x === "string" || Array.isArray(x)) return x.length;
    if (x instanceof Set || x instanceof Map || x instanceof __Dict) return x.size;
    if (typeof x.__len__ === "function") return x.__len__();
    if (typeof x.length === "number") return x.length;
    return [...__iter(x)].length;
}
function __index(x, k) { return k < 0 ? x.length + k : k; }
function __get(o, k) {
    if (Array.isArray(o) || typeof o === "string") {
        const i = __index(o, k);
        if (i < 0 || i >= o.length) throw __IndexError("index out of range");
        return o[i];
    }
    if (o instanceof __Dict) return o.item(k);
    if (o === null || o === undefined) throw __TypeError("'NoneType' object is not subscriptable");
    if (typeof o.__getitem__ === "function") return o.__getitem__(k);
    if (typeof k === "number" && typeof o.values === "function" && typeof o.length === "number") {
        const i = __index(o, k);
        const v = o[i] ?? o.values()[i];
        if (v === undefined) throw __IndexError("index out of range");
        return v;
    }
    if (typeof k === "string" && typeof o.get === "function" && o[k] === undefined) {
        const v = o.get(k);
        if (v === null || v === undefined) throw __KeyError(__repr(k));
        return v;
    }
    const v = o[k];
    if (v === undefined) throw __KeyError(__repr(k));
    return v;
}
function __setitem(o, k, v) {
    if (Array.isArray(o)) { o[__index(o, k)] = v; return; }
    if (o instanceof __Dict) { o.set(k, v); return; }
    if (typeof o.__setitem__ === "function") { o.__setitem__(k, v); return; }
    o[k] = v;
}
function __delitem(o, k) {
    if (Array.isArray(o)) { o.splice(__index(o, k), 1); return; }
    if (o instanceof __Dict) { o.delete(k); return; }
    delete o[k];
}
function __bounds(n, start, stop, step) {
    const s = step ?? 1;
    const clamp = (v, d) => {
        if (v === null || v === undefined) return d;
        let i = v < 0 ? v + n : v;
        return s > 0 ? Math.min(Math.max(i, 0), n) : Math.min(Math.max(i, -1), n - 1);
    };
    return [clamp(start, s > 0 ? 0 : n - 1), clamp(stop, s > 0 ? n : -1), s];
}
function __slice(o, start, stop, step) {
    const seq = Array.isArray(o) || typeof o === "string" ? o : __list(o);
    const [a, b, s] = __bounds(seq.length, start, stop, step);
    const out = [];
    for (let i = a; s > 0 ? i < b : i > b; i += s) out.push(seq[i]);
    return typeof o === "string" ? out.join("") : out;
}
function __setslice(o, start, stop, step, values) {
    if ((step ?? 1) !== 1) throw __ValueError("extended slice assignment");
    const [a, b] = __bounds(o.length, start, stop, 1);
    o.splice(a, Math.max(0, b - a), ...__iter(values));
}

function __iter(x) {
    if (Array.isArray(x) || typeof x === "string" || x instanceof Set) return x;
    if (x instanceof __Dict) return x.keys();
    if (x === null || x === undefined) throw __TypeError("'NoneType' object is not iterable");
    if (typeof x.next === "function") return x;
    if (typeof x.__iter__ === "function") return __iter(x.__iter__());
    if (typeof x[Symbol.iterator] === "function") return x;
    if (typeof x.values === "function") return x.values();
    return Object.keys(x);
}
function __list(x) { return x === undefined ? [] : Array.isArray(x) ? x.slice() : [...__iter(x)]; }
function __set(x) { return new Set(x); }
function __setOf(x) { return x === undefined ? new Set() : new Set(__iter(x)); }
function __dict(pairs) { return new __Dict(pairs); }
function __entries(x) {
    if (x instanceof __Dict) return x.items();
    if (Array.isArray(x)) return x;
    return Object.entries(x);
}
function __dictOf(...args) {
    const kw = __takeKw(args);
    const d = new __Dict(args.length ? __entries(args[0]).map(([k, v]) => [k, v]) : []);
    if (kw) for (const [k, v] of Object.entries(kw)) d.set(k, v);
    return d;
}
function __plain(x) { if (x instanceof __Dict) { const o = {}; for (const [k, v] of x.items()) o[k] = v; return o; } return x; }

// ------------------------------------------------------------------ calls

const __KW = new WeakSet();
// Keywords travel as a plain options object, which host functions accept as they are.
function __kw(o) { __KW.add(o); return o; }
function __takeKw(args) {
    return args.length && typeof args[args.length - 1] === "object" && args[args.length - 1] !== null
        && __KW.has(args[args.length - 1]) ? args.pop() : null;
}
function __fn(f, names, npos, vararg, kwarg) {
    const w = function (...a) {
        const kw = __takeKw(a);
        if (!kw && !vararg && !kwarg) return f.apply(this, a);
        const out = a.slice(0, npos);
        while (out.length < names.length) out.push(undefined);
        const rest = {};
        if (kw) for (const key in kw) {
            const i = names.indexOf(key);
            if (i >= 0) out[i] = kw[key];
            else if (kwarg) rest[key] = kw[key];
            else throw __TypeError(`unexpected keyword argument '${key}'`);
        }
        if (vararg) out.push(a.slice(npos));
        if (kwarg) out.push(new __Dict(Object.entries(rest)));
        return f.apply(this, out);
    };
    w.__py = true;
    return w;
}
function __classmethod(f) { return { __kind: "classmethod", f }; }
function __staticmethod(f) { return { __kind: "staticmethod", f }; }
function __property(f) { return { __kind: "property", f }; }

// Arguments of a recorder method: positional names plus keywords.
function __args(a, names) {
    const kw = __takeKw(a);
    const out = kw ? { ...kw } : {};
    for (let i = 0; i < a.length && i < names.length; i++) out[names[i]] = a[i];
    return out;
}

// ------------------------------------------------------------------ classes

const __TYPES = {XrSessionState:__BTYPES.XrSessionState};
const __REGISTERED = Object.create(null);

function __linearize(cls, bases) {
    const seqs = bases.map(b => b.__mro__.slice());
    seqs.push(bases.slice());
    const out = [cls];
    for (;;) {
        const left = seqs.filter(s => s.length);
        if (!left.length) return out;
        let head = null;
        for (const s of left) {
            if (!left.some(q => q.indexOf(s[0]) > 0)) { head = s[0]; break; }
        }
        if (head === null) throw __TypeError("inconsistent method resolution order");
        out.push(head);
        for (const s of left) if (s[0] === head) s.shift();
    }
}

function __defineStatic(cls, name, value) {
    Object.defineProperty(cls, name, { value, writable: true, configurable: true, enumerable: false });
}

function __member(cls, proto, name, owner) {
    const raw = owner.__raw[name];
    let onClass, onProto;
    if (raw !== null && typeof raw === "object" && raw.__kind !== undefined) {
        if (raw.__kind === "classmethod") {
            onClass = onProto = function (...a) { return raw.f(cls, ...a); };
            onClass.__py = true;
        } else if (raw.__kind === "staticmethod") {
            onClass = onProto = raw.f;
        } else {
            Object.defineProperty(proto, name, { get() { return raw.f(this); }, configurable: true });
            __defineStatic(cls, name, raw);
            return;
        }
        __defineStatic(cls, name, onClass);
        Object.defineProperty(proto, name, { value: onProto, writable: true, configurable: true });
        return;
    }
    if (typeof raw === "function" && !raw.__isclass) {
        const bound = function (...a) { return raw(this, ...a); };
        bound.__py = true;
        Object.defineProperty(proto, name, { value: bound, writable: true, configurable: true });
        __defineStatic(cls, name, raw);
        return;
    }
    if (owner === cls) __defineStatic(cls, name, raw);
    else Object.defineProperty(cls, name, { get() { return owner[name]; }, set(v) { __defineStatic(cls, name, v); },
        configurable: true });
    Object.defineProperty(proto, name, {
        get() { return cls[name]; },
        set(v) { Object.defineProperty(this, name, { value: v, writable: true, configurable: true, enumerable: true }); },
        configurable: true,
    });
}

let __SUBCLASS_MODULES = {};
function __subclassIndex(modules) { __SUBCLASS_MODULES = modules; }

// The functions add-ons append to interface classes, by class name.
const __APPENDS = new Map();
function __addons(rows) {
    for (const [name, mode, key] of rows) {
        let list = __APPENDS.get(name);
        if (list === undefined) __APPENDS.set(name, list = []);
        list.push([mode, key]);
    }
}
// Panels of the bundled render engines that the Cycles add-on leaves to them.
const __NOT_CYCLES = new Set(["DATA_PT_camera_dof", "DATA_PT_falloff_curve", "DATA_PT_light", "DATA_PT_preview",
    "DATA_PT_spot", "MATERIAL_PT_context_material", "MATERIAL_PT_preview", "NODE_DATA_PT_light", "NODE_DATA_PT_spot",
    "OBJECT_PT_visibility", "VIEWLAYER_PT_filter", "VIEWLAYER_PT_layer_passes", "RENDER_PT_post_processing",
    "RENDER_PT_simplify"]);

// Direct subclasses, kept apart from the classes: a list on the base would contain the base.
const __SUBCLASSES = new Map();

function __class(name, module, bases, body) {
    const d = {};
    body(d);
    bases = bases.filter(b => b !== null && b !== undefined && b.__isclass);
    const proto = {};
    const cls = function (...args) {
        const self = Object.create(proto);
        if (typeof self.__init__ === "function") self.__init__(...args);
        return self;
    };
    __defineStatic(cls, "__isclass", true);
    __defineStatic(cls, "__name__", name);
    __defineStatic(cls, "__qualname__", name);
    __defineStatic(cls, "__module__", module);
    __defineStatic(cls, "__raw", d);
    Object.defineProperty(cls, "__dict__", { get: () => new __Dict(Object.entries(d)) });
    __defineStatic(cls, "__bases__", bases);
    // The engine refuses values that contain themselves, so back references are getters.
    const mro = __linearize(cls, bases);
    const tail = mro.slice(1);
    Object.defineProperty(cls, "__mro__", { get: () => [cls, ...tail] });
    const appended = __APPENDS.get(name);
    if (appended !== undefined) {
        const own = mro.find(c => "draw" in c.__raw)?.__raw.draw;
        d.draw = (self, context) => {
            const initial = self.layout.operator_context;
            const draw = callback => {
                try { callback?.(self, context); }
                finally { self.layout.operator_context = initial; }
            };
            for (const [mode, key] of appended) if (mode === "prepend") draw(__symbol(key));
            draw(own);
            for (const [mode, key] of appended) if (mode === "append") draw(__symbol(key));
        };
    }
    const seen = new Set();
    for (const c of mro) for (const k of Object.keys(c.__raw)) {
        if (seen.has(k)) continue;
        seen.add(k);
        __member(cls, proto, k, c);
    }
    Object.defineProperty(proto, "__class__", { get: () => cls, configurable: true });
    if (cls.__doc__ === undefined) __defineStatic(cls, "__doc__", null);
    if (!("bl_idname" in d)) {
        __defineStatic(cls, "bl_idname", name);
        // Instances read class attributes too (`self.bl_idname` in the preset menus).
        Object.defineProperty(proto, "bl_idname", { get: () => cls.bl_idname, configurable: true });
    }
    for (const base of bases) {
        let list = __SUBCLASSES.get(base);
        if (list === undefined) __SUBCLASSES.set(base, list = []);
        list.push(cls);
    }
    // cycles.ui get_panels(): the engine sets of Blender's own panels gain Cycles, shared
    // sets included.
    if (bases.includes(__TYPES.Panel) && !__NOT_CYCLES.has(name)) {
        const engines = cls.COMPAT_ENGINES;
        if (engines instanceof Set && engines.has("BLENDER_RENDER")) engines.add("CYCLES");
    }
    if (!("__subclasses__" in d)) {
        __defineStatic(cls, "__subclasses__", () => {
            // Only the modules the index names define subclasses of an interface mix-in.
            for (const m of __SUBCLASS_MODULES[`${cls.__module__}:${cls.__name__}`] ?? []) __moduleClasses(m);
            return (__SUBCLASSES.get(cls) ?? []).slice();
        });
    }
    if (mro.some(c => c.__ui_base !== undefined)) {
        __REGISTERED[cls.bl_idname] = cls;
        // `_GenericUI.is_extended`, which the translated `Menu` does not inherit.
        if (!("is_extended" in cls.__raw)) {
            const extended = () => __APPENDS.has(name);
            __defineStatic(cls, "is_extended", extended);
            proto.is_extended = extended;
        }
    }
    return cls;
}

function __uiBase(name) {
    const cls = __class(name, "bpy.types", [], d => {});
    __defineStatic(cls, "__ui_base", name);
    return cls;
}

function __super(cls, self) {
    const type = self.__isclass ? self : self.__class__;
    const mro = type.__mro__;
    const out = {};
    for (const next of mro.slice(mro.indexOf(cls) + 1)) {
        for (const k of Object.keys(next.__raw)) {
            if (k in out) continue;
            const v = next.__raw[k];
            if (v !== null && typeof v === "object" && v.__kind === "classmethod") out[k] = (...a) => v.f(type, ...a);
            else if (v !== null && typeof v === "object" && v.__kind !== undefined) out[k] = v.__kind === "property" ? v.f(self) : v.f;
            else if (typeof v === "function" && !v.__isclass) out[k] = (...a) => v(self, ...a);
            else out[k] = v;
        }
    }
    return out;
}

function __isinstance(x, t) {
    if (Array.isArray(t)) return t.some(u => __isinstance(x, u));
    if (t === __str) return typeof x === "string";
    if (t === __int) return typeof x === "boolean" || Number.isInteger(x);
    if (t === __float) return typeof x === "number";
    if (t === __bool) return typeof x === "boolean";
    if (t === __list) return Array.isArray(x);
    if (t === __dictOf) return x instanceof __Dict;
    if (t === __setOf) return x instanceof Set;
    if (x === null || x === undefined) return false;
    if (t.__isclass) return x.__class__ !== undefined && x.__class__.__mro__ !== undefined && x.__class__.__mro__.includes(t);
    if (t.__rna !== undefined) {
        for (let s = x.bl_rna; s !== null && s !== undefined; s = s.base) if (s.identifier === t.__rna) return true;
        return false;
    }
    return false;
}
function __issubclass(a, b) { return Array.isArray(b) ? b.some(t => __issubclass(a, t)) : a.__mro__.includes(b); }
function __type(x, bases, dict) {
    if (bases !== undefined) {
        return __class(x, "builtins", __list(bases), d => { for (const [k, v] of __entries(dict)) d[k] = v; });
    }
    if (typeof x === "string") return __str;
    if (Number.isInteger(x)) return __int;
    if (typeof x === "number") return __float;
    if (typeof x === "boolean") return __bool;
    if (Array.isArray(x)) return __list;
    if (x instanceof __Dict) return __dictOf;
    if (x instanceof Set) return __setOf;
    if (x !== null && x !== undefined && x.__class__ !== undefined) return x.__class__;
    const name = x?.bl_rna?.identifier;
    // `type(a) is bpy.types.Curve` compares the one object of the type.
    return name === undefined ? { __name__: "NoneType" } : __TYPES[name] ?? __dataType(name);
}

// ------------------------------------------------------------------ exceptions

function __exception(name, ...parents) {
    const make = (...args) => {
        const e = new Error(args.length ? args.map(__str).join(", ") : "");
        e.__py = [name, ...parents];
        return e;
    };
    make.__exc = name;
    return make;
}
const __Exception = __exception("Exception");
const __AttributeError = __exception("AttributeError");
const __KeyError = __exception("KeyError", "LookupError");
const __IndexError = __exception("IndexError", "LookupError");
const __TypeError = __exception("TypeError");
const __ValueError = __exception("ValueError");
const __RuntimeError = __exception("RuntimeError");
const __NotImplementedError = __exception("NotImplementedError", "RuntimeError");
const __OSError = __exception("OSError");
const __StopIteration = __exception("StopIteration");
const __ImportError = __exception("ImportError");
const __ReferenceError = __exception("ReferenceError");
const __AssertionError = __exception("AssertionError");
function __raise(x) { return typeof x === "function" && x.__exc !== undefined ? x() : x; }
function __catches(e, types) {
    return types.some(t => {
        const name = t.__exc ?? t.__name__;
        if (name === "Exception" || name === "BaseException") return true;
        if (e?.__py !== undefined) return e.__py.includes(name);
        // Host errors: a missing member reads as TypeError in JavaScript.
        if (name === "AttributeError") return e instanceof TypeError;
        if (name === "KeyError" || name === "IndexError") return e instanceof RangeError;
        return e?.name === name || name === "RuntimeError";
    });
}
function __enter(x) { return typeof x?.__enter__ === "function" ? x.__enter__() : x; }
function __exit(x) { if (typeof x?.__exit__ === "function") x.__exit__(null, null, null); }

// ------------------------------------------------------------------ builtins

function __str(x) {
    if (x === undefined) return "";
    if (x === null) return "None";
    if (x === true) return "True";
    if (x === false) return "False";
    if (typeof x === "string") return x;
    if (typeof x === "number") return String(x);
    if (Array.isArray(x)) return "[" + x.map(__repr).join(", ") + "]";
    if (x instanceof Set) return "{" + [...x].map(__repr).join(", ") + "}";
    if (x.__class__?.__str__ !== undefined) return x.__str__();
    if (x.__isclass) return `<class '${x.__name__}'>`;
    return String(x);
}
function __repr(x) {
    if (typeof x === "string") return x.includes("'") && !x.includes('"') ? `"${x}"` : `'${x.replaceAll("\\", "\\\\").replaceAll("'", "\\'")}'`;
    return __str(x);
}
function __int(x, base) {
    if (x === undefined) return 0;
    if (typeof x === "string") {
        const n = base === undefined ? Number(x.trim()) : parseInt(x.trim(), base);
        if (!Number.isInteger(n)) throw __ValueError(`invalid literal for int(): ${__repr(x)}`);
        return n;
    }
    if (typeof x === "boolean") return x ? 1 : 0;
    if (x === null) throw __TypeError("int() argument must be a number, not 'NoneType'");
    return Math.trunc(x);
}
function __float(x) {
    if (x === undefined) return 0;
    const n = Number(typeof x === "string" ? x.trim() : x);
    if (Number.isNaN(n) && !(typeof x === "string" && x.trim().toLowerCase() === "nan")) throw __ValueError("could not convert to float");
    return n;
}
function __abs(x) { return Math.abs(x); }
function __round(x, n) {
    const f = 10 ** (n ?? 0);
    const v = x * f;
    let r = Math.round(v);
    if (Math.abs(v % 1) === 0.5 && r % 2 !== 0) r -= 1;
    return r / f;
}
function __range(a, b, s) {
    let start = 0, stop = a, step = 1;
    if (b !== undefined) { start = a; stop = b; }
    if (s !== undefined) step = s;
    const out = [];
    for (let i = start; step > 0 ? i < stop : i > stop; i += step) out.push(i);
    return out;
}
function __enumerate(x, ...rest) {
    const kw = __takeKw(rest);
    const start = kw?.start ?? rest[0] ?? 0;
    return __list(x).map((v, i) => [i + start, v]);
}
function __reversed(x) { return __list(x).reverse(); }
function __sorted(x, ...rest) {
    const kw = __takeKw(rest) ?? {};
    const list = __list(x);
    __sortInPlace(list, kw.key, kw.reverse);
    return list;
}
function __sortInPlace(list, key, reverse) {
    const keys = list.map(v => [key ? key(v) : v, v]);
    keys.sort((a, b) => __eq(a[0], b[0]) ? 0 : __cmp("<", a[0], b[0]) ? -1 : 1);
    if (__t(reverse)) keys.reverse();
    for (let i = 0; i < list.length; i++) list[i] = keys[i][1];
}
function __extreme(args, sign) {
    const kw = __takeKw(args) ?? {};
    const items = args.length === 1 ? __list(args[0]) : args;
    if (!items.length) {
        if (kw.default !== undefined) return kw.default;
        throw __ValueError("arg is an empty sequence");
    }
    const key = kw.key ?? (v => v);
    let best = items[0], k = key(best);
    for (const v of items.slice(1)) {
        const kv = key(v);
        if (__cmp(sign > 0 ? ">" : "<", kv, k)) { best = v; k = kv; }
    }
    return best;
}
function __min(...args) { return __extreme(args, -1); }
function __max(...args) { return __extreme(args, 1); }
function __any(x) { for (const v of __iter(x)) if (__t(v)) return true; return false; }
function __all(x) { for (const v of __iter(x)) if (!__t(v)) return false; return true; }
function __sum(x, start) { let s = start ?? 0; for (const v of __iter(x)) s = __add(s, v); return s; }
function __zip(...args) {
    __takeKw(args);
    const lists = args.map(__list);
    const n = lists.length ? Math.min(...lists.map(l => l.length)) : 0;
    return Array.from({ length: n }, (_, i) => lists.map(l => l[i]));
}
function __getattr(o, name, fallback) {
    const v = o === null || o === undefined ? undefined : o[name];
    if (v !== undefined) return v;
    if (fallback !== undefined) return fallback;
    throw __AttributeError(`object has no attribute '${name}'`);
}
// The property names of each operator, for the properties a layout's button returns: they
// read as unset until assigned, but the operator has them.
const __OPERATOR_PROPERTIES = new Map();
function __hasattr(o, name) {
    if (o === null || o === undefined) return false;
    if (o[name] !== undefined) return true;
    const idname = o.__ui_operator;
    if (typeof idname !== "string") return false;
    let names = __OPERATOR_PROPERTIES.get(idname);
    if (names === undefined) {
        const meta = JSON.parse(__ui_meta("op:" + idname) || "null");
        __OPERATOR_PROPERTIES.set(idname, names = new Set((meta?.properties ?? []).map(p => p.id)));
    }
    return names.has(name);
}
function __setattr(o, name, value) { o[name] = value; }
function __callable(x) { return typeof x === "function"; }
function __print(...args) { __takeKw(args); console.log(args.map(__str).join(" ")); }
function __next(it, fallback) {
    const iterator = typeof it.next === "function" ? it : __iter(it)[Symbol.iterator]();
    const step = iterator.next();
    if (!step.done) return step.value;
    if (fallback !== undefined) return fallback;
    throw __StopIteration();
}
function __iterOf(x) { return __iter(x)[Symbol.iterator](); }
function __dir(x) {
    const names = new Set(Object.keys(x));
    const cls = x.__isclass ? x : x.__class__;
    if (cls !== undefined) for (const c of cls.__mro__) for (const k of Object.keys(c.__raw)) names.add(k);
    return [...names].sort();
}
function __map(f, ...its) { return __zip(...its).map(args => f(...args)); }
function __filter(f, it) { return __list(it).filter(v => __t(f === null ? v : f(v))); }
function __ord(c) { return c.codePointAt(0); }
function __chr(n) { return String.fromCodePoint(n); }
function __pow(a, b) { return a ** b; }
function __hash(x) { const s = __repr(x); let h = 0; for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; return h; }
function __divmod(a, b) { return [__floordiv(a, b), __mod(a, b)]; }
const __object = __class("object", "builtins", [], d => {});
function __id(x) { return __isRna(x) ? x.__h : __hash(x); }
const __Ellipsis = Object.freeze({ __name__: "Ellipsis" });
function __exec() { throw __RuntimeError("exec is not available while drawing"); }
function __globals() { throw __RuntimeError("globals is not available while drawing"); }
function __locals() { return new __Dict(); }
function __open() { throw __OSError("files are not read while drawing"); }
function __importModule(name) { return __import(name); }
// Dotted attribute and subscript paths, the only expressions interface code evaluates.
function __eval(expr, scope) {
    const tokens = String(expr).match(/[A-Za-z_]\w*|\[\s*(?:"[^"]*"|'[^']*'|-?\d+)\s*\]|\./g) ?? [];
    if (tokens.join("").replaceAll(" ", "") !== String(expr).replaceAll(" ", "")) throw __ValueError("unsupported expression " + expr);
    const root = tokens.shift();
    let value = root === "bpy" ? __BPY : root === "context" ? __CTX : root === "C" ? __CTX
        : scope instanceof __Dict && scope.has(root) ? scope.item(root) : undefined;
    if (value === undefined) throw __ValueError("unsupported name " + root);
    for (const t of tokens) {
        if (t === ".") continue;
        if (t.startsWith("[")) {
            const inner = t.slice(1, -1).trim();
            value = __get(value, /^-?\d+$/.test(inner) ? Number(inner) : inner.slice(1, -1));
        } else value = __getattr(value, t);
    }
    return value;
}

// ------------------------------------------------------------------ formatting

function __formatSpec(value, spec) {
    if (!spec) return __str(value);
    const m = /^(?:([^<>=^])?([<>=^]))?([+\- ])?(#)?(0)?(\d+)?([,_])?(?:\.(\d+))?([bcdeEfFgGnosxX%])?$/.exec(spec);
    if (!m) throw __ValueError("invalid format specifier " + spec);
    let [, fill, align, sign, alt, zero, width, group, precision, type] = m;
    const numeric = typeof value === "number" || typeof value === "boolean";
    let body;
    const n = Number(value);
    switch (type) {
        case "d": body = Math.trunc(Math.abs(n)).toString(); break;
        case "f": case "F": body = Math.abs(n).toFixed(precision === undefined ? 6 : Number(precision)); break;
        case "%": body = Math.abs(n * 100).toFixed(precision === undefined ? 6 : Number(precision)) + "%"; break;
        case "e": case "E": body = Math.abs(n).toExponential(precision === undefined ? 6 : Number(precision)); break;
        case "x": body = Math.trunc(Math.abs(n)).toString(16); break;
        case "X": body = Math.trunc(Math.abs(n)).toString(16).toUpperCase(); break;
        case "o": body = Math.trunc(Math.abs(n)).toString(8); break;
        case "b": body = Math.trunc(Math.abs(n)).toString(2); break;
        case "c": body = String.fromCodePoint(n); break;
        case "g": case "G": case "n":
            body = String(precision === undefined ? Math.abs(n) : Number(Math.abs(n).toPrecision(Number(precision) || 1))); break;
        default:
            body = numeric ? String(Math.abs(n)) : __str(value);
            if (!numeric && precision !== undefined) body = body.slice(0, Number(precision));
    }
    let prefix = "";
    if (numeric && type !== "c") {
        if (n < 0) prefix = "-";
        else if (sign === "+" || sign === " ") prefix = sign;
        if (alt && (type === "x" || type === "X" || type === "o" || type === "b")) prefix += "0" + type;
        if (group) {
            const [whole, frac] = body.split(".");
            body = whole.replace(/\B(?=(\d{3})+(?!\d))/g, group) + (frac === undefined ? "" : "." + frac);
        }
    }
    const w = Number(width ?? 0);
    if (zero && !align) return prefix + body.padStart(Math.max(0, w - prefix.length), "0");
    const pad = w - prefix.length - body.length;
    if (pad <= 0) return prefix + body;
    const f = fill ?? " ";
    const a = align ?? (numeric ? ">" : "<");
    if (a === "<") return prefix + body + f.repeat(pad);
    if (a === "^") { const l = pad >> 1; return f.repeat(l) + prefix + body + f.repeat(pad - l); }
    if (a === "=") return prefix + f.repeat(pad) + body;
    return f.repeat(pad) + prefix + body;
}
function __fmt(value, conversion, spec) {
    if (conversion === "r") value = __repr(value);
    else if (conversion === "s") value = __str(value);
    return __formatSpec(value, spec);
}
function __format(template, args) {
    const kw = __takeKw(args) ?? {};
    let auto = 0;
    return template.replace(/\{\{|\}\}|\{([^{}!:]*)(?:!([rsa]))?(?::((?:[^{}]|\{[^{}]*\})*))?\}/g, (m, field, conversion, spec) => {
        if (m === "{{") return "{";
        if (m === "}}") return "}";
        const [head, ...path] = field.split(".");
        let value = head === "" ? args[auto++] : /^\d+$/.test(head) ? args[Number(head)] : kw[head];
        for (const p of path) value = __getattr(value, p);
        const inner = spec === undefined ? "" : spec.replace(/\{([^{}]*)\}/g, (_, f) => __str(f === "" ? args[auto++] : kw[f]));
        return __fmt(value, conversion ?? "", inner);
    });
}
function __percent(template, values) {
    const tuple = Array.isArray(values) ? values : [values];
    let i = 0;
    return template.replace(/%(?:\((\w+)\))?([-+ #0]*)(\*|\d+)?(?:\.(\d+))?([diouxXeEfFgGcrs%])/g,
        (m, name, flags, width, precision, type) => {
            if (type === "%") return "%";
            const value = name !== undefined ? __get(values, name) : tuple[i++];
            let spec = (flags.includes("-") ? "<" : ">") + (flags.includes("+") ? "+" : "") + (flags.includes("0") ? "0" : "")
                + (width ?? "") + (precision !== undefined ? "." + precision : "") + (type === "i" ? "d" : type === "r" || type === "s" ? "" : type);
            if (flags.includes("0") && !flags.includes("-")) spec = spec.replace(">", "");
            if (type === "r") return __formatSpec(__repr(value), spec);
            if (type === "s") return __formatSpec(__str(value), spec);
            return __formatSpec(value, spec);
        });
}

// ------------------------------------------------------------------ methods of builtin types

const __WHITESPACE = /\s+/;
const __STR = {
    // `bytes.decode`: the build strings are text already.
    decode: s => s,
    split(s, sep, max) {
        if (sep === undefined || sep === null) {
            const parts = s.trim().split(__WHITESPACE).filter(p => p !== "");
            if (max === undefined || max < 0 || parts.length <= max) return parts;
            let rest = s.trimStart();
            const out = [];
            for (let i = 0; i < max; i++) { const m = __WHITESPACE.exec(rest); out.push(rest.slice(0, m.index)); rest = rest.slice(m.index + m[0].length); }
            out.push(rest);
            return out;
        }
        const parts = s.split(sep);
        if (max === undefined || max < 0 || parts.length <= max + 1) return parts;
        return [...parts.slice(0, max), parts.slice(max).join(sep)];
    },
    rsplit(s, sep, max) {
        if (max === undefined || max < 0) return __STR.split(s, sep);
        const parts = __STR.split(s, sep);
        if (parts.length <= max + 1) return parts;
        return [parts.slice(0, parts.length - max).join(sep ?? " "), ...parts.slice(parts.length - max)];
    },
    join(s, items) { return __list(items).map(v => { if (typeof v !== "string") throw __TypeError("sequence item: expected str"); return v; }).join(s); },
    format(s, ...args) { return __format(s, args); },
    startswith(s, p, a) { const t = a ? s.slice(a) : s; return Array.isArray(p) ? p.some(q => t.startsWith(q)) : t.startsWith(p); },
    endswith(s, p) { return Array.isArray(p) ? p.some(q => s.endsWith(q)) : s.endsWith(p); },
    replace(s, a, b, count) {
        if (count === undefined || count < 0) return s.split(a).join(b);
        let out = s, from = 0;
        for (let i = 0; i < count; i++) { const at = out.indexOf(a, from); if (at < 0) break; out = out.slice(0, at) + b + out.slice(at + a.length); from = at + b.length; }
        return out;
    },
    strip(s, chars) { return __STR.lstrip(__STR.rstrip(s, chars), chars); },
    lstrip(s, chars) { if (chars === undefined || chars === null) return s.trimStart(); let i = 0; while (i < s.length && chars.includes(s[i])) i++; return s.slice(i); },
    rstrip(s, chars) { if (chars === undefined || chars === null) return s.trimEnd(); let i = s.length; while (i > 0 && chars.includes(s[i - 1])) i--; return s.slice(0, i); },
    lower: s => s.toLowerCase(), upper: s => s.toUpperCase(), casefold: s => s.toLowerCase(),
    title: s => s.toLowerCase().replace(/(^|[^a-z])([a-z])/g, (_, a, b) => a + b.toUpperCase()),
    capitalize: s => s.slice(0, 1).toUpperCase() + s.slice(1).toLowerCase(),
    find: (s, sub, start) => s.indexOf(sub, start ?? 0),
    rfind: (s, sub) => s.lastIndexOf(sub),
    index(s, sub) { const i = s.indexOf(sub); if (i < 0) throw __ValueError("substring not found"); return i; },
    count(s, sub) { return sub === "" ? s.length + 1 : s.split(sub).length - 1; },
    partition(s, sep) { const i = s.indexOf(sep); return i < 0 ? [s, "", ""] : [s.slice(0, i), sep, s.slice(i + sep.length)]; },
    rpartition(s, sep) { const i = s.lastIndexOf(sep); return i < 0 ? ["", "", s] : [s.slice(0, i), sep, s.slice(i + sep.length)]; },
    splitlines: s => { const l = s.split(/\r\n|\r|\n/); if (l[l.length - 1] === "") l.pop(); return l; },
    isdigit: s => s.length > 0 && /^\d+$/.test(s),
    isalpha: s => s.length > 0 && /^[A-Za-z]+$/.test(s),
    isalnum: s => s.length > 0 && /^[A-Za-z0-9]+$/.test(s),
    islower: s => s !== s.toUpperCase() && s === s.toLowerCase(),
    isupper: s => s !== s.toLowerCase() && s === s.toUpperCase(),
    zfill(s, w) { const sign = s[0] === "-" || s[0] === "+" ? s[0] : ""; return sign + s.slice(sign.length).padStart(w - sign.length, "0"); },
    ljust: (s, w, f) => s.padEnd(w, f ?? " "),
    rjust: (s, w, f) => s.padStart(w, f ?? " "),
    encode: s => s,
};
const __LIST = {
    append(a, v) { a.push(v); return null; },
    extend(a, it) { a.push(...__iter(it)); return null; },
    insert(a, i, v) { a.splice(i < 0 ? Math.max(0, a.length + i) : i, 0, v); return null; },
    pop(a, i) {
        if (!a.length) throw __IndexError("pop from empty list");
        return i === undefined ? a.pop() : a.splice(__index(a, i), 1)[0];
    },
    remove(a, v) { const i = a.findIndex(x => __eq(x, v)); if (i < 0) throw __ValueError("list.remove(x): x not in list"); a.splice(i, 1); return null; },
    index(a, v) { const i = a.findIndex(x => __eq(x, v)); if (i < 0) throw __ValueError(`${__repr(v)} is not in list`); return i; },
    count(a, v) { return a.filter(x => __eq(x, v)).length; },
    sort(a, ...rest) { const kw = __takeKw(rest) ?? {}; __sortInPlace(a, kw.key, kw.reverse); return null; },
    reverse(a) { a.reverse(); return null; },
    copy: a => a.slice(),
    clear(a) { a.length = 0; return null; },
};
const __SET = {
    add(s, v) { if (!__in(v, s)) s.add(v); return null; },
    discard(s, v) { for (const x of s) if (__eq(x, v)) s.delete(x); return null; },
    remove(s, v) { if (!__in(v, s)) throw __KeyError(__repr(v)); return __SET.discard(s, v); },
    update(s, ...its) { for (const it of its) for (const v of __iter(it)) __SET.add(s, v); return null; },
    union(s, ...its) { const out = new Set(s); __SET.update(out, ...its); return out; },
    intersection(s, it) { return __and(s, __setOf(it)); },
    difference(s, it) { return __sub(s, __setOf(it)); },
    symmetric_difference(s, it) { return __xor(s, __setOf(it)); },
    issubset(s, it) { return __cmp("<=", s, __setOf(it)); },
    issuperset(s, it) { return __cmp(">=", s, __setOf(it)); },
    isdisjoint(s, it) { return __and(s, __setOf(it)).size === 0; },
    copy: s => new Set(s),
    clear(s) { s.clear(); return null; },
    pop(s) { const v = s.values().next().value; s.delete(v); return v; },
};
function __method(obj, name, ...args) {
    if (obj === null || obj === undefined) throw __AttributeError(`'NoneType' object has no attribute '${name}'`);
    let table;
    if (typeof obj === "string") table = __STR;
    else if (Array.isArray(obj)) table = __LIST;
    else if (obj instanceof Set) table = __SET;
    if (table !== undefined) {
        const f = table[name];
        if (f !== undefined) return f(obj, ...args);
        if (typeof obj[name] !== "function") throw __AttributeError(`no attribute '${name}'`);
    }
    const f = obj[name];
    if (typeof f === "function") return f.apply(obj, args);
    if (name === "send" && typeof obj.next === "function") {
        const step = obj.next(args[0]);
        if (step.done) throw __StopIteration();
        return step.value;
    }
    // Engine collections without the mapping methods: name their items.
    if (typeof obj.values === "function") {
        const items = obj.values();
        if (name === "keys") return items.map(v => v.name);
        if (name === "items") return items.map(v => [v.name, v]);
        if (name === "get") return items.find(v => v.name === args[0]) ?? args[1] ?? null;
        if (name === "find") return items.findIndex(v => v.name === args[0]);
    }
    throw __AttributeError(`no attribute '${name}'`);
}

// ------------------------------------------------------------------ standard modules

const __MATH = {
    pi: Math.PI, tau: 2 * Math.PI, e: Math.E, inf: Infinity, nan: NaN,
    ceil: Math.ceil, floor: Math.floor, trunc: Math.trunc, sqrt: Math.sqrt, sin: Math.sin, cos: Math.cos, tan: Math.tan,
    asin: Math.asin, acos: Math.acos, atan: Math.atan, atan2: Math.atan2, log: (x, b) => b === undefined ? Math.log(x) : Math.log(x) / Math.log(b),
    log2: Math.log2, log10: Math.log10, exp: Math.exp, pow: Math.pow, fabs: Math.abs,
    degrees: r => r * 180 / Math.PI, radians: d => d * Math.PI / 180,
    isclose: (a, b, ...r) => { const kw = __takeKw(r) ?? {}; return Math.abs(a - b) <= Math.max((kw.rel_tol ?? 1e-9) * Math.max(Math.abs(a), Math.abs(b)), kw.abs_tol ?? 0); },
    isfinite: Number.isFinite, isinf: x => x === Infinity || x === -Infinity, isnan: Number.isNaN,
};
const __PATH = {
    join: (...parts) => parts.reduce((a, b) => b.startsWith("/") ? b : a === "" || a.endsWith("/") ? a + b : a + "/" + b, ""),
    basename: p => p.slice(p.lastIndexOf("/") + 1),
    dirname: p => p.lastIndexOf("/") < 0 ? "" : p.slice(0, p.lastIndexOf("/")) || "/",
    splitext: p => { const base = __PATH.basename(p); const dot = base.lastIndexOf("."); return dot <= 0 ? [p, ""] : [p.slice(0, p.length - base.length + dot), base.slice(dot)]; },
    exists: p => __pathEntry(p) !== undefined,
    isdir: p => __pathEntry(p)?.is_dir() ?? false, isfile: p => __pathEntry(p)?.is_file() ?? false,
    normpath: p => p, abspath: p => p, sep: "/",
};
// The host supplies only preset and template inventories, not general filesystem access.
const __presetFiles = new Map();
function __presetPaths(subdir) {
    return JSON.parse(__ui_presets(subdir))[1].map(([folder, names]) => {
        __presetFiles.set(folder, names);
        return folder;
    });
}
function __scandir(folder) {
    const names = new Map();
    for (const [root, files] of __presetFiles) {
        if (folder !== root && !folder.startsWith(root + "/")) continue;
        const relative = folder === root ? "" : folder.slice(root.length + 1) + "/";
        for (const entry of files) {
            if (!entry.startsWith(relative)) continue;
            const tail = entry.slice(relative.length);
            const slash = tail.indexOf("/");
            const name = slash < 0 ? tail : tail.slice(0, slash);
            if (name) names.set(name, slash >= 0);
        }
        break;
    }
    return [...names].map(([name, directory]) => ({
        name, path: folder + "/" + name, is_dir: () => directory, is_file: () => !directory,
    }));
}
function __pathEntry(path) {
    if (__presetFiles.has(path)) return { is_dir: () => true, is_file: () => false };
    return __scandir(__PATH.dirname(path)).find(entry => entry.name === __PATH.basename(path));
}
const __OS = { path: __PATH, sep: "/", environ: new __Dict(), listdir: folder => __scandir(folder).map(entry => entry.name), scandir: __scandir, getpid: () => 0 };
const __SYS = { platform: "linux", path: [], modules: new __Dict(), version_info: [3, 13, 0] };
function __pattern(source, flags) {
    const re = new RegExp(source, flags?.ignorecase ? "i" : "");
    const match = m => m === null ? null : { group: (i) => m[i ?? 0] ?? null, groups: () => m.slice(1).map(v => v ?? null), start: () => m.index };
    return {
        match: s => match(new RegExp("^(?:" + source + ")", re.flags).exec(s)),
        search: s => match(re.exec(s)),
        split: s => s.split(re),
        fullmatch: s => match(new RegExp("^(?:" + source + ")$", re.flags).exec(s)),
        sub: (repl, s) => s.replace(new RegExp(source, re.flags + "g"), typeof repl === "function" ? (...m) => repl(match(m)) : repl.replace(/\\(\d)/g, "$$$1")),
        findall: s => [...s.matchAll(new RegExp(source, re.flags + "g"))].map(m => m.length > 2 ? m.slice(1) : m[m.length - 1]),
    };
}
const __RE = {
    IGNORECASE: { ignorecase: true }, I: { ignorecase: true },
    compile: (p, f) => __pattern(p, f),
    match: (p, s, f) => __pattern(p, f).match(s),
    search: (p, s, f) => __pattern(p, f).search(s),
    fullmatch: (p, s, f) => __pattern(p, f).fullmatch(s),
    sub: (p, r, s) => __pattern(p).sub(r, s),
    split: (p, s, f) => __pattern(p, f).split(s),
    escape: s => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"),
};
const __FNMATCH = {
    translate: glob => "(?:" + glob.replace(/[.+^${}()|\\]/g, "\\$&").replaceAll("*", ".*").replaceAll("?", ".") + ")$",
    fnmatch: (name, glob) => new RegExp("^" + __FNMATCH.translate(glob), "i").test(name),
};
const __TRANSLATIONS = {
    pgettext: s => s, pgettext_iface: s => s, pgettext_tip: s => s, pgettext_rpt: s => s, pgettext_data: s => s,
    pgettext_n: s => s, contexts: {
        // Blender 5.3.1 BLT_I18NCONTEXTS_LIST.
        default_real: null, default: "*", operator_default: "Operator", ui_events_keymaps: "UI_Events_KeyMaps",
        plural: "Plural", countable: "Countable", no_translation: "Do not translate",
        id_action: "Action", id_armature: "Armature", id_brush: "Brush", id_cachefile: "CacheFile",
        id_camera: "Camera", id_collection: "Collection", id_curves: "Curves", id_curve: "Curve",
        id_fs_linestyle: "FreestyleLineStyle", id_gpencil: "GPencil", id_id: "ID", id_image: "Image",
        id_lattice: "Lattice", id_library: "Library", id_light: "Light", id_lightprobe: "LightProbe",
        id_mask: "Mask", id_material: "Material", id_mesh: "Mesh", id_metaball: "Metaball",
        id_movieclip: "MovieClip", id_nodetree: "NodeTree", id_object: "Object", id_paintcurve: "PaintCurve",
        id_palette: "Palette", id_particlesettings: "ParticleSettings", id_pointcloud: "PointCloud",
        id_scene: "Scene", id_screen: "Screen", id_sequence: "Sequence", id_shapekey: "Key",
        id_simulation: "Simulation", id_sound: "Sound", id_speaker: "Speaker", id_text: "Text",
        id_texture: "Texture", id_vfont: "VFont", id_volume: "Volume", id_windowmanager: "WindowManager",
        id_workspace: "WorkSpace", id_world: "World", editor_filebrowser: "File browser",
        editor_python_console: "Python console", editor_preferences: "Preferences", editor_view3d: "View3D",
        amount: "Amount", color: "Color", color_management: "Color Management", constraint: "Constraint",
        modifier: "Modifier", navigation: "Navigation", render_layer: "Render Layer", time: "Time", unit: "Unit",
    }, contexts_C_to_py: new __Dict(),
};
function __smpte(frame, ...rest) {
    const kw = __takeKw(rest) ?? {};
    const scene = __CTX.scene;
    const fps = Math.round(kw.fps ?? scene.render.fps / scene.render.fps_base);
    const sign = frame < 0 ? "-" : "";
    const f = Math.abs(Math.trunc(frame));
    const two = n => String(n).padStart(2, "0");
    const seconds = Math.floor(f / fps);
    return `${sign}${two(Math.floor(seconds / 3600))}:${two(Math.floor(seconds / 60) % 60)}:${two(seconds % 60)}:${two(f % fps)}`;
}
const __UTILS = {
    register_class: () => null, unregister_class: () => null, register_tool: () => null,
    preset_paths: __presetPaths, preset_find: () => null,
    script_paths: (...args) => {
        const subdir = __takeKw(args)?.subdir ?? "";
        return ["templates_py", "templates_osl", "templates_toml"].includes(subdir) ? __presetPaths(subdir) : [];
    },
    script_paths_pref: () => [], system_resource: () => "", user_resource: () => "",
    app_template_paths: () => __presetPaths("startup/bl_app_templates_system"), resource_path: () => "",
    smpte_from_frame: __smpte,
    escape_identifier: s => s.replaceAll("\\", "\\\\").replaceAll("\"", "\\\""),
    units: { to_string: (system, category, value) => String(value) },
    previews: { new: () => new __Dict(), remove: () => null },
    is_path_builtin: () => false, is_path_extension: () => false, extension_path_user: () => "",
    flip_name: n => n,
};
// The build strings are `bytes` in Blender; Baku has no build information to report.
const __NO_BYTES = Object.freeze({ decode: () => "" });
const __APP = {
    build_options: { freestyle: true, cycles: true, fluid: true, bullet: true, mod_fluid: true, mod_oceansim: true,
        mod_remesh: true, alembic: true, usd: true, openvdb: true, opensubdiv: true, image_openexr: true, codec_ffmpeg: true,
        international: true, input_ndof: true, audaspace: true, openal: true, sdl: true, jack: true, pipewire: true,
        pulseaudio: true, xr_openxr: __BAPP.build_options.xr_openxr, potrace: true, haru: true, pugixml: true, collada: false, io_wavefront_obj: true,
        io_ply: true, io_stl: true, io_fbx: true, io_spz: true, io_gpencil: true, opentimelineio: false,
        codec_avi: false, codec_sndfile: true, coreaudio: false, openmp: false, wasapi: false,
        image_cineon: true, image_dds: true, image_hdr: true, image_openjpeg: true,
        image_tiff: true, image_webp: true, mod_skin: true, cycles_osl: true, libmv: true, gameengine: false,
        opencolorio: true, fftw3: true, manifold: true, hydra: true, compositor_cpu: true, experimental_features: false },
    version: [5, 3, 1], version_string: "5.3.1", background: false, debug_value: 0, tempdir: "",
    build_hash: __NO_BYTES, build_branch: __NO_BYTES, build_date: __NO_BYTES, build_time: __NO_BYTES,
    build_commit_date: __NO_BYTES, build_commit_time: __NO_BYTES,
    translations: __TRANSLATIONS,
    handlers: { ...__BAPP.handlers, translation_update_post: [], load_post: [] },
    icons: { new_triangles_from_file: () => 0, new_triangles: () => 0, release: () => null },
    get online_access() { return !!__C.preferences?.system?.use_online_access; },
    is_job_running: () => false,
};
function __propStub(kind) { return (...args) => ({ __property: kind, args: __takeKw(args) ?? {} }); }
const __PROPS = {
    BoolProperty: __propStub("bool"), IntProperty: __propStub("int"), FloatProperty: __propStub("float"),
    StringProperty: __propStub("string"), EnumProperty: __propStub("enum"), PointerProperty: __propStub("pointer"),
    CollectionProperty: __propStub("collection"), BoolVectorProperty: __propStub("bool[]"),
    IntVectorProperty: __propStub("int[]"), FloatVectorProperty: __propStub("float[]"), RemoveProperty: () => null,
};
const __PATH_UTILS = {
    ...__ENGINE_PATH,
    display_name(name, ...rest) {
        const kw = __takeKw(rest) ?? {};
        let n = kw.has_ext ?? true ? __PATH.splitext(__PATH.basename(name))[0] : name;
        n = n.replaceAll("_colon_", ":").replaceAll("_plus_", "+").replaceAll("_slash_", "/")
            .replaceAll("_", " ").replace(/^ +/, "");
        if ((kw.title_case ?? true) && n === n.toLowerCase() && n !== n.toUpperCase()) n = __STR.title(n);
        return n;
    },
    display_name_from_filepath: p => __PATH.splitext(__PATH.basename(p))[0],
    abspath: p => p,
};
const __ASSET_INFO = __class("SpaceAssetInfo", "bpy_extras.asset_utils", [], d => {
    d.is_asset_browser = __classmethod((cls, space) => space?.type === "FILE_BROWSER" && space.browse_mode === "ASSETS");
    d.is_asset_browser_poll = __classmethod((cls, context) => cls.is_asset_browser(context.space_data));
    d.get_active_asset = __classmethod((cls, space) => space?.active_asset ?? null);
});
const __BPY_EXTRAS = {
    asset_utils: { SpaceAssetInfo: __ASSET_INFO },
    node_utils: {
        find_node_input: (node, name) => {
            for (const input of node.inputs.values()) if (input.name === name) return input;
            return null;
        },
    },
    anim_utils: { AutoKeying: {
        active_keyingset(context) {
            const scene = context.scene;
            if (!scene?.tool_settings.use_keyframe_insert_keyingset) return null;
            const active = scene.keying_sets_all.active;
            active?.refresh?.();
            return active?.is_path_absolute === false ? active : null;
        },
    } },
};
const __NODEITEMS = { has_node_categories: () => false, draw_node_categories_menu: () => null, node_categories_iter: () => [] };

// What the Cycles add-on asks its engine while drawing; Baku's Cycles has OSL, path
// guiding and Embree.
const __CYCLES = { engine: { with_osl: () => true, with_path_guiding: () => true, osl_version: () => [1, 14, 0] } };
const __CYCLES_HOST = { with_embree: true, with_embree_gpu: false, with_debug: false, with_osl: true,
    with_path_guiding: true };

function __import(name, attribute) {
    const modules = {
        "bpy": () => __BPY, "_bpy": () => __BPY, "bpy.types": () => __TYPES, "bpy.props": () => __PROPS,
        "bpy.utils": () => __UTILS, "bpy.app": () => __APP, "bpy.app.translations": () => __TRANSLATIONS,
        "bpy.path": () => __PATH_UTILS, "math": () => __MATH, "os": () => __OS, "os.path": () => __PATH,
        "sys": () => __SYS, "re": () => __RE, "fnmatch": () => __FNMATCH, "mathutils": () => __mathutils,
        "bpy_extras": () => __BPY_EXTRAS, "bpy_extras.asset_utils": () => __BPY_EXTRAS.asset_utils,
        "bpy_extras.node_utils": () => __BPY_EXTRAS.node_utils, "bpy_extras.anim_utils": () => __BPY_EXTRAS.anim_utils,
        "addon_utils": () => ({
            _addons_hidden_core: __set(["bl_pkg", "io_anim_bvh", "io_curve_svg", "io_mesh_uv_layout", "io_scene_fbx"]),
            modules: () => [__STORM_ADDON],
            check: name => {
                const enabled = name === "hydra_storm" && __quiet(() => __CTX.preferences.addons.get(name)) != null;
                return [enabled, enabled];
            },
            module_bl_info: module => module.bl_info, paths: () => [], error_duplicates: [], error_encoding: false,
        }),
        "traceback": () => ({ print_exc: () => null, format_exc: () => "" }),
        "copy": () => ({ copy: x => x instanceof __Dict ? x.copy() : Array.isArray(x) ? x.slice() : x, deepcopy: x => x }),
        "collections": () => ({ defaultdict: factory => Object.assign(new __Dict(), { item(k) { if (!this.has(k)) this.set(k, factory()); return this.get(k); } }),
            OrderedDict: () => new __Dict(), namedtuple: (_, fields) => (...a) => Object.fromEntries(__STR.split(String(fields)).map((f, i) => [f, a[i]])) }),
        "contextlib": () => ({
            suppress: () => ({}),
            contextmanager: f => (...args) => {
                const generator = f(...args);
                return {
                    __enter__: () => generator.next().value,
                    __exit__: () => generator.next(),
                };
            },
        }),
        "platform": () => ({ system: () => "Linux", machine: () => "x86_64" }),
        "struct": () => ({
            calcsize: () => 8,
            // Interface code only rounds floats through `pack`/`unpack`.
            pack: (format, ...values) => values.map(v => format.includes("f") ? Math.fround(v) : v),
            unpack: (_, packed) => packed,
        }),
        "gpu": () => ({ platform: { backend_type_get: () => "VULKAN", vendor_get: () => "" }, shader: {}, types: {} }),
        "gpu_extras.presets": () => ({ draw_circle_2d: () => null, draw_texture_2d: () => null }),
        "nodeitems_utils": () => __NODEITEMS, "nodeitems_builtins": () => ({}),
        "cycles": () => __CYCLES, "cycles.engine": () => __CYCLES.engine, "_cycles": () => __CYCLES_HOST,
        "idprop.types": () => ({ IDPropertyArray: __list, IDPropertyGroup: __dictOf }),
        "_rna_xml": () => ({}), "pathlib": () => ({ Path: p => ({ __str__: () => String(p), name: __PATH.basename(String(p)) }) }),
        "bl_ui": () => __ns("bl_ui"),
    };
    let module = modules[name];
    if (module === undefined) {
        if (__N[name] === undefined) throw __ImportError("No module named " + name);
        module = () => __ns(name);
    }
    const value = module();
    if (attribute === undefined) return value;
    let v = value[attribute];
    if (v === undefined && name === "bpy.types") v = __dataType(attribute);
    if (v === undefined) throw __ImportError(`cannot import name '${attribute}' from '${name}'`);
    return v;
}

// ------------------------------------------------------------------ bpy and bpy.types

let __CTX = null;
const __BPY = {
    _ghost_backend: () => "NONE",
    get context() { return __CTX; },
    data: __D, ops: __OPS, types: __TYPES, app: __APP, path: __PATH_UTILS, utils: __UTILS, props: __PROPS,
};

__TYPES.UILayout = { __rna: "UILayout", __name__: "UILayout" };
for (const name of ["Panel", "Header", "UIList", "AssetShelf", "Operator", "PropertyGroup", "FileHandler"]) {
    __TYPES[name] = __uiBase(name);
}
Object.defineProperty(__TYPES, "Menu", {
    configurable: true, enumerable: true,
    get() {
        const menu = __ns("_bpy_types").Menu;
        if (menu.__ui_base === undefined) __defineStatic(menu, "__ui_base", "Menu");
        return menu;
    },
});
// Baku keeps no preferences of an earlier Blender version to import.
__TYPES.PREFERENCES_OT_copy_prev = { previous_version: () => null, poll: () => false };
// The file handlers Blender registers in C, as their menu labels name them.
const __FILE_HANDLERS = {
    IO_FH_alembic: "Alembic (.abc)", IO_FH_usd: "Universal Scene Description (.usd*)",
    IO_FH_obj: "Wavefront OBJ (.obj)", IO_FH_ply: "Stanford PLY (.ply)", IO_FH_stl: "STL (.stl)",
    IO_FH_fbx: "FBX (.fbx)", IO_FH_gltf2: "glTF 2.0 (.glb/.gltf)", IO_FH_spz: "SPZ (.spz)",
    IO_FH_grease_pencil_svg: "SVG as Grease Pencil (.svg)", IO_FH_svg_as_curves: "SVG as Curves (.svg)",
};
__defineStatic(__TYPES.FileHandler, "label_with_extensions", idname => __FILE_HANDLERS[idname] ?? "");

// Data types, for isinstance checks and RNA metadata of a type.
function __dataType(name) {
    let meta;
    const type = {
        __rna: name, __name__: name,
        get bl_rna() {
            meta ??= __rnaType(name);
            return meta;
        },
        bl_rna_get_subclass_py: id => __find(id) ?? null,
        // Blender answers with the RNA struct, C types (nodes) included.
        bl_rna_get_subclass: id => __find(id) ?? __rnaType(id),
    };
    Object.defineProperty(__TYPES, name, { configurable: true, enumerable: true, value: type });
    return type;
}
for (const name of ["Action", "Armature", "Bone", "BoneCollection", "Brush", "Camera", "Collection", "Curve", "Curves",
    "EditBone", "EffectStrip", "Event", "FreestyleLineStyle", "GreasePencil", "GreasePencilLayer",
    "GreasePencilLayerGroup", "ID", "Lattice", "Light", "Material", "Mesh", "MetaBall", "Modifier", "Node", "NodeTree",
    "Object", "OperatorProperties", "ParticleEdit", "ParticleSettings", "PointCloud", "PoseBone", "Region", "Scene",
    "ShaderNodeMix", "SpaceProperties", "Speaker", "Strip", "StripModifier", "SurfaceCurve", "TextCurve", "Texture",
    "Theme", "ToolSettings", "ViewLayer", "Volume", "WindowManager", "WorkSpace", "World", "bpy_prop_array",
    "bpy_prop"]) __dataType(name);

function __rnaCollection(rows, key) {
    const byKey = new Map(rows.map(r => [r[key], r]));
    return {
        length: rows.length,
        values: () => rows.slice(), keys: () => rows.map(r => r[key]), items: () => rows.map(r => [r[key], r]),
        get: (k, d) => byKey.get(k) ?? (d === undefined ? null : d),
        __getitem__: k => { const v = typeof k === "number" ? rows[k < 0 ? rows.length + k : k] : byKey.get(k); if (v === undefined) throw __KeyError(__repr(k)); return v; },
        __contains__: k => byKey.has(k),
        [Symbol.iterator]: () => rows[Symbol.iterator](),
    };
}
// A property of the host's metadata table as `bl_rna.properties` shows it.
function __rnaProperty(p) {
    const items = __rnaCollection((p.items ?? []).map(([identifier, name, description, icon, value]) =>
        ({ identifier, name: name ?? "", description: description ?? "", icon: icon || "NONE", value: value ?? 0 })), "identifier");
    const range = p.range ?? [];
    return { identifier: p.id, name: p.name, description: p.desc ?? "", type: p.type, subtype: p.subtype ?? "NONE",
        unit: p.unit ?? "NONE", is_readonly: p.ro ?? false, is_array: (p.length ?? 0) > 0,
        array_length: p.length ?? 0, is_enum_flag: p.flag ?? false,
        hard_min: range[0], hard_max: range[1], soft_min: range[2], soft_max: range[3], step: range[4],
        precision: p.precision ?? 0, enum_items: items, enum_items_static: items, enum_items_static_ui: items,
        get fixed_type() { return p.of === undefined ? null : __rnaType(p.of); } };
}
const __RNA_TYPES = new Map();
function __rnaType(name) {
    // The old Glossy identifier creates the same RNA type as Anisotropic.
    if (name === "ShaderNodeBsdfGlossy") name = "ShaderNodeBsdfAnisotropic";
    let result = __RNA_TYPES.get(name);
    if (result !== undefined) return result;
    const meta = JSON.parse(__ui_meta(name) || "null");
    result = meta === null ? null : { identifier: name, name: meta.name, description: meta.desc ?? "",
        properties: __rnaCollection(meta.properties.map(__rnaProperty), "identifier") };
    __RNA_TYPES.set(name, result);
    return result;
}

// ------------------------------------------------------------------ registration

function __catalogTypes() {
    for (const key of __OPERATOR_CLASSES) __CLASSES[__split(key)[1]] ??= key;
    for (const [name, key] of Object.entries(__CLASSES)) {
        if (Object.getOwnPropertyDescriptor(__TYPES, name) !== undefined) continue;
        Object.defineProperty(__TYPES, name, {
            configurable: true, enumerable: true,
            get() { return __symbol(key); },
        });
    }
}

let __registry = null;
// Every interface class in Blender's registration order. Only the index builder runs this;
// a draw registers the modules of the classes it needs.
function __registerAll() {
    if (__registry !== null) return __registry;
    __registry = [];
    for (const module of __MODULES) for (const cls of __moduleClasses(module)) __registry.push(cls);
    return __registry;
}
const __registeredModules = new Map();
function __moduleClasses(module) {
    let list = __registeredModules.get(module);
    if (list === undefined) {
        list = [];
        for (const cls of __iter(__ns(module).classes ?? [])) if (cls?.__isclass) list.push(cls);
        __registeredModules.set(module, list);
    }
    return list;
}

// The index of registered classes: [kind, idname, module, then per kind].
const __INDEXED = new Map();
const __REGION_INDEX = new Map();
function __classIndex(rows) {
    for (const row of rows) {
        __INDEXED.set(row[1], row);
        if (row[0] !== "P" && row[0] !== "H") continue;
        const key = `${row[0]}:${row[3]}:${row[4]}`;
        let region = __REGION_INDEX.get(key);
        if (region === undefined) __REGION_INDEX.set(key, region = []);
        region.push(row);
    }
    for (const [key, region] of __REGION_INDEX) {
        if (key.startsWith("P:")) region.sort((a, b) => a[8] - b[8]);
    }
}
function __find(idname) {
    let cls = __REGISTERED[idname];
    if (cls !== undefined) return cls;
    const key = __CLASSES[idname];
    if (key !== undefined) return __symbol(key);
    const row = __INDEXED.get(idname);
    if (row === undefined) return undefined;
    // `type()` copies (the node editor's material panels) are made while another module's
    // class list is evaluated.
    if (row[2] === "builtins") __registerAll();
    else __moduleClasses(row[2]);
    return __REGISTERED[idname];
}

// ------------------------------------------------------------------ the layout recorder

const __MACRO_PROPS = ["MESH_OT_loopcut", "MESH_OT_polybuild_face_at_cursor", "MESH_OT_rip", "NODE_OT_translate_attach",
    "TRANSFORM_OT_translate", "TRANSFORM_OT_edge_slide", "TRANSFORM_OT_shrink_fatten"];

function __operatorMember(props, name, create) {
    const store = value => Object.defineProperty(props, name, { configurable: true, enumerable: true, writable: true, value });
    Object.defineProperty(props, name, { configurable: true, get() { const v = create(); store(v); return v; }, set: store });
}
// Properties code reads before assigning them: macro sub-operators and array defaults.
function __operatorProperties() {
    const props = {};
    for (const name of __MACRO_PROPS) __operatorMember(props, name, () => __operatorProperties());
    __operatorMember(props, "constraint_axis", () => [false, false, false]);
    __operatorMember(props, "settings", () => {
        const list = [];
        Object.defineProperty(list, "add", { value: () => { const item = {}; list.push(item); return item; } });
        return list;
    });
    return props;
}

// Blender polls each operator in its call context, not merely the region drawing it.
function __operatorPoll(idname, shared) {
    const context = shared.context;
    const key = idname + ":" + context;
    let value = shared.polls.get(key);
    if (value === undefined) {
        const [module, name] = idname.split(".");
        const scope = context.slice(context.indexOf("_") + 1);
        const regionType = { REGION_WIN: "WINDOW", REGION_CHANNELS: "CHANNELS", REGION_PREVIEW: "PREVIEW" }[scope];
        const override = scope === "SCREEN" ? { area: null, space_data: null, region: null, region_data: null }
            : scope === "AREA" ? { region: null, region_data: null } : {};
        const region = __CTX.region;
        if (regionType && region?.type !== regionType) {
            const other = __quiet(() => {
                const area = __CTX.area;
                const active = regionType === "WINDOW" ? area?.regions[area._studio_region_active_win] : null;
                return active?.type === regionType ? active : area?.regions.find(r => r.type === regionType);
            });
            if (other) override.region = other;
        }
        value = __quiet(() => __OPS[module][name].poll(override)) === true;
        shared.polls.set(key, value);
    }
    return value;
}

function __node(type, props) { return { type, props: props ?? {}, children: [] }; }

// State shared by one layout and its sublayouts: the operator call context.
const __DEFAULT_CONTEXT = "INVOKE_REGION_WIN";

// Template arguments that may be passed positionally (their required ones).
const __TEMPLATES = {
    template_header: "", template_ID: "data property", template_ID_session_uid: "data property id_type",
    template_ID_preview: "data property", template_matrix: "data property",
    template_any_ID: "data property type_property", template_ID_tabs: "data property", template_action: "id",
    template_search: "data property search_data search_property",
    template_search_preview: "data property search_data search_property", template_filepath: "data property",
    template_path_builder: "data property root", template_modifiers: "", template_strip_modifiers: "",
    template_scene_compositor_effects: "", template_collection_importer: "", template_collection_exporters: "",
    template_constraints: "", template_shaderfx: "", template_greasepencil_color: "data property",
    template_constraint_header: "data", template_preview: "id", template_curve_mapping: "data property",
    template_curveprofile: "data property", template_color_ramp: "data property", template_icon: "icon_value",
    template_icon_view: "data property", template_histogram: "data property", template_waveform: "data property",
    template_vectorscope: "data property",
    template_layers: "data property used_layers_data used_layers_property active_layer",
    template_color_picker: "data property", template_palette: "data property",
    template_image_layers: "image image_user", template_image: "data property image_user",
    template_image_settings: "image_settings", template_image_stereo_3d: "stereo_3d_format",
    template_image_views: "image_settings", template_movieclip: "data property", template_track: "data property",
    template_marker: "data property clip_user track", template_movieclip_information: "data property clip_user",
    template_running_jobs: "", template_operator_search: "", template_menu_search: "", template_header_3D_mode: "",
    template_edit_mode_selection: "", template_reports_banner: "", template_input_status: "",
    template_status_info: "", template_node_link: "ntree node socket", template_node_view: "ntree node socket",
    template_node_operator_registration_errors: "", template_node_asset_menu_items: "",
    template_modifier_asset_menu_items: "", template_node_operator_asset_menu_items: "",
    template_node_operator_asset_root_items: "", template_texture_user: "",
    template_keymap_item_properties: "item", template_component_menu: "data property",
    template_colorspace_settings: "data property", template_colormanaged_view_settings: "data property",
    template_node_socket: "", template_cache_file: "data property", template_cache_file_velocity: "data property",
    template_cache_file_time_settings: "data property", template_cache_file_layers: "data property",
    template_recent_files: "", template_recent_projects: "", template_project_splash: "",
    template_file_select_path: "params", template_event_from_keymap_item: "item",
    template_light_linking_collection: "context_layout data property", template_bone_collection_tree: "",
    template_project_asset_libraries_tree: "", template_grease_pencil_layer_tree: "",
    template_node_tree_interface: "interface", template_node_inputs: "node",
    template_compositor_strip_inputs: "strip", template_asset_shelf_popover: "asset_shelf",
    template_shape_key_tree: "",
};

// A bpy expression for `data` that a later write can evaluate, or "@handle" when there is none.
function __operatorOf(data) { const id = data.__ui_operator; return typeof id === "string" ? id : undefined; }
// Where the records of this draw were read from (bpy.js), for those with no RNA path.
let __origins = new Map();
const __resolvedRefs = new Map();
const __owners = new Map();
const __resolvedPaths = new Map();

function __owner(data) {
    const key = data.__h ?? data;
    let id = __owners.get(key);
    if (id === undefined) {
        id = __quiet(() => data.id_data);
        if (id !== null) __owners.set(key, id);
    }
    return id;
}
function __dataPath(data, id) {
    const key = data.__h ?? data;
    if ((id.__h ?? id) === key) return "";
    let path = __resolvedPaths.get(key);
    if (path === undefined) {
        path = __quiet(() => data.path_from_id());
        if (path !== null && path !== "") __resolvedPaths.set(key, path);
    }
    return path;
}

function __ref(data, depth = 0) {
    if (data === null || data === undefined) return null;
    const operator = __operatorOf(data);
    // A dialog's own properties have no owner: the record carries their definition.
    if (operator !== undefined) return data.__ui_local === undefined ? "op:" + operator : "";
    const key = data.__h ?? data;
    const known = __known.get(key) ?? __resolvedRefs.get(key);
    if (known !== undefined) return known;
    const expression = __findRef(data, depth);
    if (!expression.startsWith("@")) __resolvedRefs.set(key, expression);
    return expression;
}

function __findRef(data, depth) {
    const sub = data.__ui_sub;
    if (sub !== undefined) return __ref(sub[0], depth) + "." + sub[1];
    const id = __owner(data);
    if (id !== null) {
        const path = __dataPath(data, id);
        if (path === "") return __idExpression(data) ?? "@" + data.__h;
        if (path !== null) {
            const base = __ref(id, depth + 1);
            if (!base.startsWith("@")) return base + (path.startsWith("[") ? "" : ".") + path;
        }
    }
    if (__knownScreen !== undefined) {
        __knowAll();
        const known = __known.get(data.__h ?? data);
        if (known !== undefined) return known;
    }
    const origin = __origins.get(data.__h);
    // A record read back from one it led to would name itself, so the walk is bounded.
    if (origin !== undefined && depth < 8) {
        const [handle, key, member] = origin;
        const owner = __ref(__wrap(handle), depth + 1);
        if (!owner.startsWith("@")) return owner + (member ? "." + key : "[" + JSON.stringify(key) + "]");
    }
    return "@" + data.__h;
}

const __ID_COLLECTION = { Object: "objects", Mesh: "meshes", Material: "materials", Scene: "scenes", World: "worlds",
        Camera: "cameras", Curve: "curves", SurfaceCurve: "curves", TextCurve: "curves", Armature: "armatures",
        Lattice: "lattices", MetaBall: "metaballs", Speaker: "speakers", Volume: "volumes", PointCloud: "pointclouds",
        Curves: "hair_curves", GreasePencil: "grease_pencils", Image: "images", ParticleSettings: "particles",
        Brush: "brushes", Collection: "collections", Action: "actions", Key: "shape_keys", Text: "texts",
        Sound: "sounds", VectorFont: "fonts", MovieClip: "movieclips", Mask: "masks", FreestyleLineStyle: "linestyles",
        Palette: "palettes", PaintCurve: "paint_curves", WorkSpace: "workspaces", Screen: "screens",
        WindowManager: "window_managers", Library: "libraries", CacheFile: "cache_files", Annotation: "annotations" };

function __idCollection(type) {
    if (Object.hasOwn(__ID_COLLECTION, type)) return __ID_COLLECTION[type];
    if (type.endsWith("Probe")) return "lightprobes";
    if (type.endsWith("Light")) return "lights";
    if (type.endsWith("NodeTree")) return "node_groups";
    if (type.endsWith("Texture")) return "textures";
}
function __idExpression(id) {
    const collection = __idCollection(id.bl_rna?.identifier ?? "");
    if (collection === undefined || __quiet(() => __D[collection].get(id.name)?.__h) !== id.__h) return null;
    return `bpy.data.${collection}.get(${JSON.stringify(id.name)})`;
}

// Records with no path from a data-block, keyed by handle or object.
let __known = new Map();
function __know(value, expression) { if (value !== null && value !== undefined) __known.set(value.__h ?? value, expression); }

// Most draws name no context record, so the names are made at the first one that does.
let __knownScreen;
function __knowContext(screen) {
    __known.clear();
    __resolvedRefs.clear();
    __owners.clear();
    __resolvedPaths.clear();
    __knownScreen = screen;
}
function __knowAll() {
    const screen = __knownScreen;
    __knownScreen = undefined;
    __know(__quiet(() => __C.scene), "bpy.context.scene");
    __know(__quiet(() => __C.view_layer), "bpy.context.view_layer");
    __know(__quiet(() => __C.view_layer.objects), "bpy.context.view_layer.objects");
    __know(__quiet(() => __C.window), "bpy.context.window");
    __know(__quiet(() => __C.window_manager), "bpy.context.window_manager");
    __know(screen, "bpy.context.window.screen");
    __know(__D, "bpy.data");
    const preferences = __quiet(() => __C.preferences);
    __know(preferences, "bpy.context.preferences");
    for (const group of ["view", "edit", "inputs", "keymap", "system", "filepaths", "experimental", "extensions",
        "apps", "addons"]) {
        __know(__quiet(() => preferences[group]), "bpy.context.preferences." + group);
    }
    __quiet(() => __list(screen.areas).forEach((area, i) => {
        const base = `bpy.context.window.screen.areas[${i}]`;
        __know(area, base);
        __quiet(() => __list(area.spaces).forEach((space, j) => __know(space, `${base}.spaces[${j}]`)));
        __quiet(() => __list(area.regions).forEach((region, j) => __know(region, `${base}.regions[${j}]`)));
    }));
}

// Embedded node trees have no name of their own: they belong to the data-block that holds them.
function __knowTrees(override) {
    for (const [value, expression] of [[__CTX.scene, "bpy.context.scene"], [override.material, null],
        [override.world, null], [override.light, null], [override.line_style, null]]) {
        const tree = __quiet(() => value?.node_tree);
        if (tree !== null) __know(tree, (expression ?? __idExpression(value) ?? __ref(value)) + ".node_tree");
    }
}

function __plainValue(v) {
    if (v === null || v === undefined) return null;
    if (typeof v !== "object") return v;
    if (Array.isArray(v)) return v.map(__plainValue);
    if (v instanceof Set) return [...v];
    if (v instanceof __Dict) { const o = {}; for (const [k, x] of v.items()) o[k] = __plainValue(x); return o; }
    if (v.__h !== undefined) return { pointer: __quiet(() => v.name) ?? __quiet(() => v.bl_rna?.identifier) ?? "" };
    const identifier = __quiet(() => v.bl_rna?.identifier);
    if (identifier !== null) return { pointer: __quiet(() => v.name) ?? identifier };
    if (typeof v.toFlat === "function") return v.toFlat();
    if (typeof v.toArray === "function") return v.toArray().map(__plainValue);
    if (typeof v.length === "number") return { length: v.length };
    return { pointer: __quiet(() => v.name) ?? "" };
}

// The f-curves and drivers of a data-block by "path/index", read once per draw.
const __animation = new Map();
function __animationPaths(id) {
    let paths = __animation.get(id.__h);
    if (paths !== undefined) return paths;
    paths = new Map();
    __animation.set(id.__h, paths);
    const data = __quiet(() => id.animation_data);
    if (data === null) return paths;
    const frame = __C.scene.frame_current;
    const action = __quiet(() => data.action);
    for (const layer of __quiet(() => __list(action.layers)) ?? []) {
        for (const strip of __list(layer.strips)) {
            const bag = __quiet(() => strip.channelbag(data.action_slot));
            for (const curve of __quiet(() => __list(bag.fcurves)) ?? []) {
                const keyed = __quiet(() => __list(curve.keyframe_points).some(k => Math.abs(k.co[0] - frame) < 0.01));
                paths.set(curve.data_path + "/" + curve.array_index, keyed ? "keyed" : "animated");
            }
        }
    }
    for (const driver of __quiet(() => __list(data.drivers)) ?? []) paths.set(driver.data_path + "/" + driver.array_index, "driven");
    return paths;
}

function __animationState(data, property, length, index) {
    const id = __owner(data);
    if (id === null) return undefined;
    const paths = __animationPaths(id);
    if (!paths.size) return undefined;
    const base = __dataPath(data, id);
    if (base === null) return undefined;
    const path = base === "" ? property : base + "." + property;
    if (length <= 1 || index !== undefined && index >= 0) return paths.get(path + "/" + Math.max(index ?? 0, 0));
    const states = [];
    for (let i = index ?? 0; i < (index !== undefined && index >= 0 ? index + 1 : Math.max(length, 1)); i++) {
        states.push(paths.get(path + "/" + (i < 0 ? 0 : i)) ?? null);
    }
    if (states.every(s => s === null)) return undefined;
    return states.length === 1 ? states[0] : states;
}

const __TABLE_ITEMS = new Map();
function __tableHasItems(type, property) {
    let names = __TABLE_ITEMS.get(type);
    if (names === undefined) {
        const meta = __quiet(() => JSON.parse(__ui_meta(type) || "null"));
        names = new Set((meta?.properties ?? []).filter(p => p.items?.length).map(p => p.id));
        __TABLE_ITEMS.set(type, names);
    }
    return names.has(property);
}

const __LIGHT_STRUCTS = { POINT: "PointLight", SUN: "SunLight", SPOT: "SpotLight", AREA: "AreaLight" };

// The RNA paths a library override changes, per data-block, read once per draw.
const __overrides = new Map();
function __isOverridden(data, property) {
    const id = __owner(data);
    if (id === null) return false;
    let paths = __overrides.get(id.__h);
    if (paths === undefined) {
        paths = new Set();
        const library = __quiet(() => id.override_library);
        if (library !== null) for (const p of __list(library.properties)) paths.add(p.rna_path);
        __overrides.set(id.__h, paths);
    }
    if (!paths.size) return false;
    const base = __dataPath(data, id);
    return base !== null && paths.has(base === "" ? property : base + "." + property);
}

// What a property item shows: the owner's RNA type, the value and its animation.
function __describe(props, data, property) {
    const operator = __operatorOf(data);
    if (operator !== undefined) {
        const local = data.__ui_local;
        props.value = __plainValue(data[property]);
        if (local === undefined) { props.rna = "op:" + operator; return; }
        props.id = local.prefix + property;
        const { id, ro, of, items, ...rest } = local.meta.get(property) ?? {};
        const offered = local.items[property];
        props.rna = { ...rest, readonly: ro, pointer: of,
            items: offered === undefined ? items : offered.map(v => items?.find(item => item[0] === v) ?? [v, v]) };
        return;
    }
    props.rna = __quiet(() => data.bl_rna?.identifier);
    // A light's RNA struct is named by its type, and only that struct has `shape`, `angle`, ...
    if (props.rna === "Light") props.rna = __LIGHT_STRUCTS[__quiet(() => data.type)] ?? "Light";
    const rna = __quiet(() => data.bl_rna?.properties.get(property));
    let value;
    try { value = data[property]; } catch (e) { props.missing = true; return; }
    if (value === undefined) { props.missing = true; return; }
    props.value = __plainValue(value);
    // Static enum items come from Blender's table when the record is packed; only the
    // items the engine computes are listed here.
    if ((props.rna === "BlenderKeyConfigPreferences" || props.rna === "Blender27xKeyConfigPreferences") && rna !== null) {
        props.type = rna.type;
        props.label = rna.name;
        props.desc = rna.description;
        if (rna.type === "ENUM") props.items = __list(rna.enum_items).map(i => [i.identifier, i.name, i.description, "NONE", i.value]);
    } else if (props.rna === "SpaceProject" && property === "active_section") {
        props.items = ["General", "Variables", "Asset Libraries"].map(section => [section, section, "", "NONE"]);
    } else if (props.rna === "SpaceNodeEditor" && property === "node_tree_sub_type") {
        props.items = data.tree_type === "GeometryNodeTree" ? [
            ["MODIFIER", "Modifier", "Edit node group from active object's active modifier", "MODIFIER_DATA", 0],
            ["TOOL", "Tool", "Edit any geometry node group for use as an operator", "TOOL_SETTINGS", 1],
        ] : [
            ["SCENE", "Scene", "Edit compositor node group for the active scene compositor effect", "SCENE_DATA", 0],
            ["SEQUENCER", "Sequencer", "Edit compositing node group for Sequencer strip modifiers", "SEQUENCE", 1],
        ];
    } else if (rna !== null && rna.type === "ENUM" && (!__tableHasItems(props.rna, property)
        || (props.rna === "RenderSettings" && property === "engine"))) {
        const items = __quiet(() => __list(rna.enum_items).map(i => [i.identifier, i.name, i.description ?? "", i.icon ?? "NONE", i.value]));
        if (items !== null && items.length) props.items = items;
    }
    if (props.rna === "RenderProperties" && rna !== null) {
        props.label = rna.name;
        props.type = rna.type;
        props.desc = rna.description;
        if (rna.hard_min !== undefined) props.range = [rna.hard_min, rna.hard_max, rna.soft_min, rna.soft_max, rna.step];
        if (rna.precision !== undefined) props.precision = rna.precision;
        props.animatable = true;
    }
    if (__isOverridden(data, property)) props.override = true;
    if (rna !== null && rna.type !== "COLLECTION" && rna.is_animatable !== false) {
        const state = __animationState(data, property, rna.array_length ?? 0, props.index);
        if (state !== undefined) props.state = state;
    }
}

// A property item: owner and identifier plus the keywords that change how it draws.
function __propNode(type, args, names) {
    const a = __args(args, names);
    const { data, property, ...rest } = a;
    if (data === null || data === undefined) throw __TypeError(`UILayout.${type}: data is None`);
    const props = { owner: __ref(data), id: property, ...rest };
    __describe(props, data, property);
    return __node(type, props);
}

// A preset menu is titled by the preset last applied from it, as `script.execute_preset` does.
function __label(cls) {
    const dir = cls.preset_subdir;
    const active = typeof dir === "string" ? JSON.parse(__ui_presets(dir))[0] : null;
    return active === null ? cls.bl_label ?? "" : __PATH_UTILS.display_name(active, __kw({ has_ext: false, title_case: false }));
}

class __Layout {
    constructor(node, shared, from) {
        this.__n = node;
        this.__s = shared;
        this.__split = from?.__split ?? false;
        this.__decorate = from?.__decorate ?? true;
        this.__emboss = from?.__emboss ?? "NORMAL";
        if (from !== undefined) {
            if (this.__split) node.props.use_property_split = true;
            if (!this.__decorate) node.props.use_property_decorate = false;
            if (this.__emboss !== "NORMAL") node.props.emboss = this.__emboss;
        }
    }
    __flag(name, value, standard) { if (value === standard) delete this.__n.props[name]; else this.__n.props[name] = value; }
    get active() { return this.__n.props.active ?? true; }
    set active(v) { this.__flag("active", __t(v), true); }
    get enabled() { return this.__n.props.enabled ?? true; }
    set enabled(v) { this.__flag("enabled", __t(v), true); }
    get alert() { return this.__n.props.alert ?? false; }
    set alert(v) { this.__flag("alert", __t(v), false); }
    get active_default() { return this.__n.props.active_default ?? false; }
    set active_default(v) { this.__flag("active_default", __t(v), false); }
    get activate_init() { return this.__n.props.activate_init ?? false; }
    set activate_init(v) { this.__flag("activate_init", __t(v), false); }
    get alignment() { return this.__n.props.alignment ?? "EXPAND"; }
    set alignment(v) { this.__flag("alignment", v, "EXPAND"); }
    get scale_x() { return this.__n.props.scale_x ?? 0; }
    set scale_x(v) { this.__flag("scale_x", v, 0); }
    get scale_y() { return this.__n.props.scale_y ?? 0; }
    set scale_y(v) { this.__flag("scale_y", v, 0); }
    get ui_units_x() { return this.__n.props.ui_units_x ?? 0; }
    set ui_units_x(v) { this.__flag("ui_units_x", v, 0); }
    get ui_units_y() { return this.__n.props.ui_units_y ?? 0; }
    set ui_units_y(v) { this.__flag("ui_units_y", v, 0); }
    get emboss() { return this.__emboss; }
    set emboss(v) { this.__keepPrior("emboss", this.__emboss, v); this.__emboss = v; this.__flag("emboss", v, "NORMAL"); }
    get use_property_split() { return this.__split; }
    set use_property_split(v) {
        const next = __t(v);
        this.__keepPrior("use_property_split", this.__split, next);
        this.__split = next;
        this.__flag("use_property_split", next, false);
    }
    get use_property_decorate() { return this.__decorate; }
    set use_property_decorate(v) {
        const next = __t(v);
        this.__keepPrior("use_property_decorate", this.__decorate, next);
        this.__decorate = next;
        this.__flag("use_property_decorate", next, true);
    }
    get operator_context() { return this.__s.context; }
    set operator_context(v) { this.__s.context = v; }
    get direction() { return this.__n.type === "row" ? "HORIZONTAL" : "VERTICAL"; }
    get property_split_factor() { return 0.4; }

    // These flags configure newly added buttons, not the buttons already in the row.
    __keepPrior(key, previous, next) {
        if (previous === next) return;
        for (const child of this.__n.children) if (!Object.hasOwn(child.props, key)) child.props[key] = previous;
    }
    __push(node) { this.__n.children.push(node); return node; }
    __child(type, props) { const node = this.__push(__node(type, props)); return new __Layout(node, this.__s, this); }

    row(...a) { return this.__child("row", __args(a, [])); }
    column(...a) { return this.__child("column", __args(a, [])); }
    column_flow(...a) { return this.__child("column_flow", __args(a, [])); }
    grid_flow(...a) { return this.__child("grid_flow", __args(a, [])); }
    box() { return this.__child("box"); }
    split(...a) { return this.__child("split", __args(a, [])); }
    menu_pie() { return this.__child("menu_pie"); }
    __panel(props, open) {
        const node = this.__push(__node("panel", { ...props, open }));
        const header = new __Layout(__node("panel_header"), this.__s, this);
        node.children.push(header.__n);
        let body = null;
        if (open) {
            body = new __Layout(__node("panel_body"), this.__s, this);
            node.children.push(body.__n);
        }
        return [header, body];
    }
    panel(...a) {
        const { idname, default_closed = false } = __args(a, ["idname"]);
        return this.__panel({ idname, default_closed }, this.__s.open[idname] ?? !__t(default_closed));
    }
    panel_prop(...a) {
        const { data, property } = __args(a, ["data", "property"]);
        return this.__panel({ owner: __ref(data), id: property }, __t(data[property]));
    }

    __drawLegacyBlenderKeyConfig(prefs) {
        this.use_property_split = true;
        this.use_property_decorate = false;
        this.column().row().prop(prefs, "select_mouse", __kw({text: "Select with Mouse Button", expand: true}));
    }

    // scripts/presets/keyconfig/Blender.py: Prefs.draw.
    __drawBlenderKeyConfig(prefs, input) {
        this.use_property_split = true;
        this.use_property_decorate = false;
        const left = prefs.select_mouse === "LEFT";
        const expanded = (col, property, text) => col.row().prop(prefs, property, __kw({ expand: true, text }));
        const heading = (col, text) => col.label(__kw({ text }));
        let col = this.column();
        expanded(col, "select_mouse", "Select with Mouse Button");
        expanded(col, "spacebar_action", "Spacebar Action");
        if (left) expanded(col, "gizmo_action", "Activate Gizmo Event");
        else expanded(col, "rmb_action", "Right Mouse Select Action");
        expanded(col, "tool_key_mode");
        let sub = this.column().column(__kw({ align: true }));
        const row = sub.row();
        row.prop(prefs, "use_alt_click_leader");
        const modifier = row.row();
        modifier.prop(prefs, left ? "use_alt_tool" : "use_alt_cursor");
        modifier.active = !(input.use_mouse_emulate_3_button && input.mouse_emulate_3_button_modifier === "ALT");
        sub.row().prop(prefs, "use_select_all_toggle");
        sub.row().prop(prefs, "use_region_toggle_pie");
        col = this.column();
        heading(col, "3D View");
        expanded(col, "v3d_tilde_action", "Grave Accent / Tilde Action");
        expanded(col, "v3d_mmb_action", "Middle Mouse Action");
        expanded(col, "v3d_alt_mmb_drag_action", "Alt Middle Mouse Drag Action");
        sub = this.column().column(__kw({ align: true }));
        for (const property of ["use_v3d_tab_menu", "use_pie_click_drag", "use_v3d_shade_ex_pie", "use_alt_navigation"])
            sub.prop(prefs, property);
        col = this.column();
        heading(col, "File Browser");
        col.row().prop(prefs, "use_file_single_click");
    }

    prop(...a) { this.__push(__propNode("prop", a, ["data", "property"])); }
    props_enum(...a) { this.__push(__propNode("props_enum", a, ["data", "property"])); }
    prop_menu_enum(...a) { this.__push(__propNode("prop_menu_enum", a, ["data", "property"])); }
    prop_with_popover(...a) { this.__push(__propNode("prop_with_popover", a, ["data", "property"])); }
    prop_with_menu(...a) { this.__push(__propNode("prop_with_menu", a, ["data", "property"])); }
    prop_tabs_enum(...a) { this.__push(__propNode("prop_tabs_enum", a, ["data", "property"])); }
    prop_enum(...a) {
        const { value, ...rest } = __args(a, ["data", "property", "value"]);
        this.__push(__propNode("prop_enum", [__kw({ ...rest, enum_value: value })], ["data", "property"]));
    }
    prop_decorator(...a) { this.__push(__propNode("prop_decorator", a, ["data", "property"])); }
    textbox(...a) { this.__push(__propNode("textbox", a, ["data", "property"])); }
    textbox_with_state(...a) { this.__push(__propNode("textbox", a, ["data", "property", "textbox_state"])); }
    prop_search(...a) {
        const node = __propNode("prop_search", a, ["data", "property", "search_data", "search_property"]);
        const search = node.props.search_data;
        node.props.search_owner = __ref(search);
        node.props.search_items = __quiet(() => __list(search[node.props.search_property]).map(i => i.name));
        delete node.props.search_data;
        this.__push(node);
    }

    __operator(type, args, names) {
        const a = __args(args, names);
        const { operator, ...rest } = a;
        // `FONT_OT_text_insert_unicode` names the same operator as `font.text_insert_unicode`.
        const idname = operator.includes("_OT_")
            ? operator.replace(/^(.*?)_OT_/, (_, module) => module.toLowerCase() + ".") : operator;
        const node = __node(type, { idname, ...rest });
        if (this.__s.context !== __DEFAULT_CONTEXT) node.props.context = this.__s.context;
        // Blender finds `bpy.ops.POSELIB.create_pose_asset` whatever the module's case.
        const found = idname.replace(/^[^.]*/, module => module.toLowerCase());
        if (!__table_has(found)) node.props.missing = true;
        else if (found !== "script.python_file_run" && !__operatorPoll(found, this.__s)) node.props.poll = false;
        this.__push(node);
        const properties = __operatorProperties();
        Object.defineProperty(properties, "__ui_operator", { value: found });
        this.__s.operators.push([node, properties]);
        return properties;
    }
    operator(...a) { return this.__operator("operator", a, ["operator"]); }
    operator_menu_hold(...a) { return this.__operator("operator_menu_hold", a, ["operator"]); }
    operator_menu_enum(...a) { return this.__operator("operator_menu_enum", a, ["operator", "property"]); }
    operator_enum(...a) { this.__operator("operator_enum", a, ["operator", "property"]); }
    template_popup_confirm(...a) { return this.__operator("template_popup_confirm", a, ["operator"]); }

    label(...a) { this.__push(__node("label", __args(a, ["text"]))); }
    label_multiline(...a) { this.__push(__node("label", { ...__args(a, []), multiline: true })); }
    label_markdown(...a) { this.__push(__node("label", { ...__args(a, []), markdown: true })); }
    link(...a) { this.__push(__node("link", __args(a, []))); }
    separator(...a) { this.__push(__node("separator", __args(a, []))); }
    separator_spacer() { this.__push(__node("separator_spacer")); }
    progress(...a) { this.__push(__node("progress", __args(a, []))); }
    context_pointer_set(...a) {
        const { name, data } = __args(a, ["name", "data"]);
        this.__push(__node("context_pointer_set", { name, data: __ref(data) }));
    }
    context_string_set(...a) {
        const { name, value } = __args(a, ["name", "value"]);
        this.__push(__node("context_string_set", { name, value }));
    }

    menu(...a) {
        const { menu, ...rest } = __args(a, ["menu"]);
        const cls = __find(menu);
        if (cls !== undefined && rest.text === undefined) rest.text = __label(cls);
        this.__push(__node("menu", { menu, ...rest, missing: cls === undefined ? true : undefined }));
    }
    popover(...a) {
        const { panel, ...rest } = __args(a, ["panel"]);
        const cls = __find(panel);
        if (cls !== undefined && rest.text === undefined) rest.text = __label(cls);
        this.__push(__node("popover", { panel, ...rest }));
    }
    popover_group(...a) {
        this.__push(__node("popover_group", __args(a, ["space_type", "region_type", "context", "category"])));
    }
    menu_contents(...a) {
        const { menu } = __args(a, ["menu"]);
        const cls = __find(menu);
        if (cls === undefined) return;
        if (typeof cls.poll === "function" && !__t(cls.poll(__CTX))) return;
        __drawInto(cls, this, "draw");
    }

    template_list(...a) {
        const args = __args(a, ["listtype_name", "list_id", "dataptr", "propname", "active_dataptr", "active_propname"]);
        const { listtype_name, list_id, dataptr, propname, active_dataptr, active_propname, ...rest } = args;
        const node = this.__push(__node("template_list", { listtype_name, list_id, owner: __ref(dataptr), id: propname,
            active_owner: __ref(active_dataptr), active_id: active_propname, ...rest }));
        const cls = __find(listtype_name);
        if (cls === undefined || dataptr === null || dataptr === undefined) return;
        const collection = dataptr[propname];
        if (collection === null || collection === undefined) return;
        const list = cls();
        list.layout_type = rest.type === "GRID" ? "GRID" : "DEFAULT";
        list.bitflag_filter_item = 1 << 30;
        list.filter_name = "";
        list.use_filter_show = false;
        list.use_filter_invert = false;
        list.use_filter_sort_alpha = false;
        list.use_filter_sort_reverse = false;
        list.use_filter_sort_lock = false;
        list.list_id = list_id;
        const items = __list(collection);
        let flags = [], order = [];
        if (typeof list.filter_items === "function") {
            const result = list.filter_items(__CTX, dataptr, propname);
            flags = result[0] ?? []; order = result[1] ?? [];
        }
        const shown = [];
        items.forEach((item, i) => {
            if (!flags.length || (flags[i] & list.bitflag_filter_item)) shown.push([order.length ? order[i] : i, i]);
        });
        shown.sort((x, y) => x[0] - y[0]);
        node.props.active_index = active_dataptr?.[active_propname];
        for (const [, i] of shown) {
            const item = items[i];
            const row = __node("list_item", { index: i, item: __ref(item) });
            node.children.push(row);
            const layout = new __Layout(row, this.__s, this);
            if (typeof list.draw_item === "function") {
                list.draw_item(__CTX, layout, dataptr, item, 0, active_dataptr, active_propname, i, flags[i] ?? list.bitflag_filter_item);
            } else if (__quiet(() => item.bl_rna.properties.get("name")) !== null) {
                layout.prop(item, "name", __kw({text: "", emboss: false}));
            } else {
                layout.label(__kw({text: ""}));
            }
        }
    }

    icon(data) { return data?.__ui_icon ?? 0; }
    enum_item_name(...a) { return this.__enumItem(a)?.name ?? ""; }
    enum_item_description(...a) { return this.__enumItem(a)?.description ?? ""; }
    enum_item_icon(...a) { return this.__enumItem(a)?.icon_value ?? 0; }
    __enumItem(a) {
        const { data, property, identifier } = __args(a, ["data", "property", "identifier"]);
        return data?.bl_rna?.properties.get(property)?.enum_items.get(identifier);
    }
    introspect() { return []; }
}

for (const [name, positional] of Object.entries(__TEMPLATES)) {
    const names = positional ? positional.split(" ") : [];
    if (__Layout.prototype[name] !== undefined) continue;
    __Layout.prototype[name] = function (...a) {
        const props = __args(a, names);
        const given = { ...props };
        const { data, property } = props;
        if (data !== null && data !== undefined && typeof property === "string") {
            delete props.data;
            delete props.property;
            props.owner = __ref(data);
            props.id = property;
            __describe(props, data, property);
        }
        for (const [key, value] of Object.entries(props)) {
            if (__isRna(value) || (value?.__ui_sub !== undefined && value.bl_rna)) {
                props[key] = { owner: __ref(value), name: __quiet(() => value.name), rna: __quiet(() => value.bl_rna.identifier) };
            }
        }
        const node = this.__push(__node(name, props));
        // Templates Blender fills from C++ (cpp_templates.js).
        __expandTemplate(name, this, node, given);
        return name.startsWith("template_recent_") ? false : undefined;
    };
}

// ------------------------------------------------------------------ context

const __MEMBERS = ("active_action active_annotation_layer active_bone active_editable_fcurve active_file " +
    "active_gpencil_layer_group active_nla_strip active_nla_track active_node active_object active_operator active_pose_bone " +
    "active_strip annotation_data annotation_data_owner area armature asset asset_shelf asset_library_reference blend_data " +
    "bone brush button_operator button_pointer button_prop camera cloth collection collision curve curves dynamic_paint " +
    "edit_bone edit_image edit_mask edit_movieclip edit_object edit_text engine fluid gizmo_group grease_pencil id " +
    "image_paint_object is_menu_search lattice layer layer_collection light lightprobe line_style link material " +
    "material_slot mesh meta_ball mode node object objects_in_mode objects_in_mode_unique_data particle_edit_object " +
    "particle_settings particle_system particle_system_editable pointcloud pose_bone pose_object preferences region " +
    "region_data region_popup scene screen sculpt_object selected_editable_objects selected_ids selected_markers " +
    "selected_nla_strips selected_nodes selected_objects selected_strips sequencer_scene soft_body space_data speaker " +
    "strips texture texture_node texture_slot texture_user texture_user_property tool tool_settings " +
    "vertex_paint_object view_layer visible_objects volume weight_paint_object window window_manager workspace world " +
    "selected_editable_fcurves selected_editable_keyframes selected_editable_strips selected_visible_actions selected_visible_fcurves " +
    "selected_movieclip_tracks editable_fcurves visible_fcurves selected_bones selected_editable_bones editable_bones " +
    "visible_bones selected_pose_bones selected_pose_bones_from_active_object visible_pose_bones vertex_paint_object").split(" ");

// One context object serves every draw; `__makeContext` gives it the draw's members.
let __OVERRIDE = {};
let __CONTEXT;
function __makeContext(override) {
    __OVERRIDE = override;
    if (__CONTEXT !== undefined) return __CONTEXT;
    const ctx = {};
    for (const name of new Set(__MEMBERS)) {
        Object.defineProperty(ctx, name, {
            configurable: true, enumerable: true,
            get() {
                if (Object.hasOwn(__OVERRIDE, name)) return __OVERRIDE[name];
                let value;
                try { value = __C[name]; } catch (e) { value = null; }
                return value === undefined ? null : value;
            },
            set(value) { __OVERRIDE[name] = value; },
        });
    }
    Object.defineProperty(ctx, "temp_override", { value: (...a) => __C.temp_override(...a) });
    Object.defineProperty(ctx, "path_resolve", { value: (path, ...args) => {
        const member = /^[A-Za-z_]\w*/.exec(path)?.[0];
        if (member === undefined || !Object.hasOwn(__OVERRIDE, member)) return __C.path_resolve(path, ...args);
        return __resolvePath(path, ctx[member] ?? null, member);
    } });
    Object.defineProperty(ctx, "evaluated_depsgraph_get", { value: () => __C.evaluated_depsgraph_get() });
    Object.defineProperty(ctx, "copy", { value: () => ({ ...ctx }) });
    return __CONTEXT = ctx;
}

const __PAINT = { SCULPT: "sculpt", PAINT_VERTEX: "vertex_paint", PAINT_WEIGHT: "weight_paint", PAINT_TEXTURE: "image_paint",
    PAINT_GREASE_PENCIL: "gpencil_paint", SCULPT_GREASE_PENCIL: "gpencil_sculpt_paint",
    WEIGHT_GREASE_PENCIL: "gpencil_weight_paint", VERTEX_GREASE_PENCIL: "gpencil_vertex_paint",
    SCULPT_CURVES: "curves_sculpt" };

function __quiet(f) { try { return f() ?? null; } catch (e) { return null; } }

// ------------------------------------------------------------------ the Properties context
// buttons_context.cc: each tab walks a chain of records; its members are read from that chain.

const __DATA_TYPES = { MESH: "Mesh", CURVE: "Curve", SURFACE: "Curve", FONT: "Curve", ARMATURE: "Armature",
    META: "MetaBall", LATTICE: "Lattice", CAMERA: "Camera", LIGHT: "Light", SPEAKER: "Speaker",
    LIGHT_PROBE: "LightProbe", GREASEPENCIL: "GreasePencil", CURVES: "Curves", POINTCLOUD: "PointCloud",
    VOLUME: "Volume" };
const __MODIFIER_OBJECTS = new Set(["EMPTY", "MESH", "CURVE", "FONT", "SURFACE", "LATTICE", "GREASEPENCIL",
    "CURVES", "POINTCLOUD", "VOLUME"]);
const __MATERIAL_OBJECTS = new Set(["MESH", "CURVE", "SURFACE", "FONT", "META", "GREASEPENCIL", "CURVES",
    "POINTCLOUD", "VOLUME"]);
const __PIN_KINDS = ["Scene", "Object", "Mesh", "Curve", "Armature", "MetaBall", "Lattice", "Camera", "Light",
    "Speaker", "LightProbe", "GreasePencil", "Curves", "PointCloud", "Volume", "Material", "World", "Texture",
    "ParticleSettings", "Brush", "FreestyleLineStyle", "Collection"];
const __TABS = ["TOOL", "RENDER", "OUTPUT", "SCENE", "VIEW_LAYER", "COMPOSITOR", "WORLD", "COLLECTION", "OBJECT",
    "MODIFIER", "SHADERFX", "PARTICLES", "PHYSICS", "CONSTRAINT", "DATA", "BONE", "BONE_CONSTRAINT", "MATERIAL",
    "TEXTURE", "STRIP", "STRIP_MODIFIER"];

function __isA(value, name) { return value !== null && value !== undefined && __isinstance(value, { __rna: name }); }

// The texture users the Texture tab lists, as [record, property] pairs.
function __textureUsers(object) {
    const users = [];
    if (object !== null) {
        for (const modifier of __quiet(() => __list(object.modifiers)) ?? []) {
            if (["DISPLACE", "WAVE", "WARP"].includes(modifier.type)) users.push([modifier, "texture"]);
            else if (modifier.type.startsWith("VERTEX_WEIGHT")) users.push([modifier, "mask_texture"]);
        }
        const system = __quiet(() => object.particle_systems.active);
        if (system !== null) {
            for (const slot of __quiet(() => __list(system.settings.texture_slots)) ?? []) {
                if (slot !== null) users.push([slot, "texture"]);
            }
        }
        if (__quiet(() => object.field.type) === "TEXTURE") users.push([object.field, "texture"]);
    }
    const paint = __PAINT[__C.mode];
    const brush = paint === undefined ? null : __quiet(() => __C.tool_settings[paint].brush);
    if (brush !== null) {
        users.push([brush.texture_slot, "texture"]);
        users.push([brush.mask_texture_slot, "texture"]);
    }
    return users;
}

// The chain of [kind, record] a tab walks, or null when the tab is not shown.
function __buttonsPath(space, tab) {
    const scene = __C.scene, viewLayer = __C.view_layer;
    const pin = __t(space?.use_pin_id) ? __quiet(() => space.pin_id) : null;
    const path = [];
    if (pin !== null) path.push([__PIN_KINDS.find(k => __isA(pin, k)) ?? "ID", pin]);
    else if (tab !== "TOOL") {
        if (tab === "STRIP" || tab === "STRIP_MODIFIER") {
            const sequencer = __quiet(() => __C.workspace.sequencer_scene);
            if (sequencer === null) return null;
            path.push(["Scene", sequencer]);
        } else path.push(["Scene", scene]);
        if (!["SCENE", "RENDER", "OUTPUT", "VIEW_LAYER", "WORLD", "STRIP", "STRIP_MODIFIER", "COMPOSITOR"].includes(tab)) {
            path.push(["ViewLayer", viewLayer]);
        }
    }
    const last = () => path.length ? path[path.length - 1] : [null, null];
    const hasViewLayer = () => {
        if (last()[0] === "ViewLayer") return true;
        if (last()[0] !== "Scene") return false;
        path.push(["ViewLayer", viewLayer]);
        return true;
    };
    const hasObject = () => {
        if (last()[0] === "Object") return true;
        if (last()[0] !== "ViewLayer") return false;
        const object = __quiet(() => last()[1].objects.active);
        if (object === null) return false;
        path.push(["Object", object]);
        return true;
    };
    const hasData = type => {
        const kind = last()[0];
        if (Object.entries(__DATA_TYPES).some(([t, name]) => name === kind && (type === null || type === t))) return true;
        if (!hasObject()) return false;
        const object = last()[1];
        if (type !== null && type !== object.type) return false;
        path.push([__DATA_TYPES[object.type] ?? "ID", __quiet(() => object.data)]);
        return true;
    };
    const push = (kind, value) => { if (value !== null && value !== undefined) path.push([kind, value]); };
    let found = false;
    switch (tab) {
        case "SCENE": case "RENDER": case "OUTPUT": case "COMPOSITOR": found = last()[0] === "Scene"; break;
        case "VIEW_LAYER": {
            const linestyle = __t(__quiet(() => scene.render.use_freestyle))
                && __quiet(() => viewLayer.freestyle_settings.mode) === "EDITOR"
                && !(pin !== null && pin.__h === scene.__h)
                ? __quiet(() => viewLayer.freestyle_settings.linesets.active.linestyle) : null;
            found = hasViewLayer();
            if (found && linestyle !== null) push("FreestyleLineStyle", linestyle);
            break;
        }
        case "WORLD":
            if (last()[0] === "World") found = true;
            else if (last()[0] === "Scene") { push("World", __quiet(() => last()[1].world)); found = true; }
            break;
        case "COLLECTION":
            if (last()[0] === "Collection") found = true;
            else if (hasViewLayer()) {
                const collection = __quiet(() => viewLayer.active_layer_collection.collection);
                if (collection !== null && collection.__h !== scene.collection.__h) {
                    push("Collection", collection);
                    found = true;
                }
            }
            break;
        case "TOOL": found = true; break;
        case "OBJECT": case "PHYSICS": case "CONSTRAINT": found = hasObject(); break;
        case "MODIFIER":
            if (hasObject() && __MODIFIER_OBJECTS.has(last()[1].type)) {
                push("Modifier", __quiet(() => last()[1].modifiers.active));
                found = true;
            }
            break;
        case "SHADERFX": found = hasObject() && last()[1].type === "GREASEPENCIL"; break;
        case "DATA": found = hasData(null); break;
        case "PARTICLES":
            if (last()[0] === "ParticleSettings") found = true;
            else if (hasObject() && last()[1].type === "MESH") {
                push("ParticleSystem", __quiet(() => last()[1].particle_systems.active));
                found = true;
            }
            break;
        case "MATERIAL":
            if (last()[0] === "Material") found = true;
            else if (hasObject() && __MATERIAL_OBJECTS.has(last()[1].type)) {
                const object = last()[1];
                const material = __quiet(() => object.active_material);
                const slot = Math.max(__quiet(() => object.active_material_index) ?? 0, 0);
                if (__quiet(() => object.material_slots[slot].link) === "DATA") hasData(null);
                push("Material", material);
                found = true;
            }
            break;
        case "TEXTURE": {
            const users = __textureUsers(__quiet(() => viewLayer.objects.active));
            if (last()[0] === "Texture") found = true;
            else if (users.length) {
                const [user, property] = users[0];
                const block = __quiet(() => user.id_data);
                if (__isA(block, "Object")) hasObject();
                else if (__isA(block, "ParticleSettings") && hasObject()) {
                    push("ParticleSystem", __quiet(() => last()[1].particle_systems.active));
                }
                push("Texture", __quiet(() => user[property]));
                found = true;
            }
            break;
        }
        case "BONE":
            if (hasData("ARMATURE")) {
                const armature = last()[1];
                if (__t(armature.is_editmode)) {
                    const bone = __quiet(() => armature.edit_bones.active);
                    push("EditBone", bone);
                    found = bone !== null;
                } else {
                    const bone = __quiet(() => armature.bones.active);
                    push("Bone", bone);
                    found = bone !== null;
                }
            }
            if (!found) found = hasData("ARMATURE");
            break;
        case "BONE_CONSTRAINT":
            if (last()[0] === "PoseBone") found = true;
            else if (hasObject() && last()[1].type === "ARMATURE") {
                const object = last()[1];
                const bone = __t(__quiet(() => object.data.is_editmode)) ? null : __quiet(() => object.data.bones.active);
                const pose = bone === null ? null : __quiet(() => object.pose.bones.get(bone.name));
                push("PoseBone", pose);
                found = pose !== null;
            }
            break;
        case "STRIP": case "STRIP_MODIFIER":
            found = last()[0] === "Strip";
            if (!found && last()[0] === "Scene") {
                const strip = __quiet(() => last()[1].sequence_editor.active_strip);
                push("Strip", strip);
                found = strip !== null;
            }
            if (found && tab === "STRIP_MODIFIER") push("StripModifier", __quiet(() => last()[1].modifiers.active));
            break;
    }
    return found ? path : null;
}

// The tabs of the Properties editor showing `params.area`.
function tabs(params) {
    const { space } = __setupContext({ ...params, space: "PROPERTIES" });
    return __TABS.filter(tab => __buttonsPath(space, tab) !== null);
}

const __PATH_MEMBERS = { world: "World", object: "Object", mesh: "Mesh", armature: "Armature", lattice: "Lattice",
    curve: "Curve", meta_ball: "MetaBall", light: "Light", camera: "Camera", speaker: "Speaker",
    lightprobe: "LightProbe", curves: "Curves", pointcloud: "PointCloud", volume: "Volume", material: "Material",
    bone: "Bone", edit_bone: "EditBone", pose_bone: "PoseBone", particle_system: "ParticleSystem", brush: "Brush",
    line_style: "FreestyleLineStyle", gpencil: "Annotation", grease_pencil: "GreasePencil", strip: "Strip",
    strip_modifier: "StripModifier" };
const __MODIFIER_MEMBERS = { cloth: "CLOTH", soft_body: "SOFT_BODY", fluid: "FLUID", collision: "COLLISION",
    dynamic_paint: "DYNAMIC_PAINT" };

// Polls and draw methods often ask for only one of the context's editor records.
function __deferMember(override, member, read) {
    let pending = true, value;
    Object.defineProperty(override, member, {
        configurable: true, enumerable: true,
        get() {
            if (pending) {
                value = read();
                pending = false;
            }
            return value;
        },
        set(next) { value = next; pending = false; },
    });
}

function __buttonsMembers(override, space, tab) {
    if (tab === "TOOL") return;
    const path = __buttonsPath(space, tab) ?? [];
    const find = kind => path.find(p => p[0] === kind)?.[1] ?? null;
    for (const [member, kind] of Object.entries(__PATH_MEMBERS)) override[member] = find(kind);
    for (const [member, kind] of [["scene", "Scene"], ["collection", "Collection"]]) {
        const value = find(kind);
        if (value !== null) override[member] = value;
    }
    const object = find("Object");
    if (object !== null) override.active_object = object;
    __deferMember(override, "material_slot", () => object !== null && __MATERIAL_OBJECTS.has(object.type)
        ? __quiet(() => object.material_slots[Math.max(object.active_material_index, 0)]) : null);
    let texture;
    const activeTexture = () => texture ??= __textureUsers(__quiet(() => __C.view_layer.objects.active))[0] ?? [null, null];
    __deferMember(override, "texture_user", () => activeTexture()[0]);
    __deferMember(override, "texture_user_property", () => {
        const [user, property] = activeTexture();
        return user === null ? null : __quiet(() => user.bl_rna.properties.get(property));
    });
    __deferMember(override, "texture", () => {
        const [user, property] = activeTexture();
        return user === null ? null : __quiet(() => user[property]);
    });
    override.texture_node = null;
    const system = find("ParticleSystem");
    if (system !== null) {
        override.texture_slot = __quiet(() => system.settings.texture_slots[system.settings.active_texture_index]);
    }
    override.particle_system_editable = object !== null && __C.mode === "PARTICLE"
        ? __quiet(() => object.particle_systems.active) : null;
    override.particle_settings = find("ParticleSettings") ?? (system === null ? null : __quiet(() => system.settings));
    let modifiers;
    for (const [member, type] of Object.entries(__MODIFIER_MEMBERS)) {
        __deferMember(override, member, () => {
            if (object === null) return null;
            modifiers ??= __quiet(() => __list(object.modifiers)) ?? [];
            return modifiers.find(m => m.type === type) ?? null;
        });
    }
}

function __toolMembers(override) {
    const ts = __quiet(() => __C.tool_settings);
    const paint = __PAINT[__C.mode];
    override.brush = paint === undefined ? null : __quiet(() => ts[paint].brush);
    if (!Object.hasOwn(override, "texture")) override.texture = __quiet(() => override.brush?.texture ?? null);
    if (!Object.hasOwn(override, "texture_slot")) override.texture_slot = __quiet(() => override.brush?.texture_slot ?? null);
    if (!Object.hasOwn(override, "texture_user")) override.texture_user = override.brush;
}

// Finds the screen area a region belongs to: the one Studio names, else one of the space.
function __findArea(params) {
    const screen = __quiet(() => __C.window.screen);
    if (params.space === "TOPBAR" || params.space === "STATUSBAR") {
        const global = __quiet(() => __C.window.global_areas.find(a => a.type === params.space));
        return [screen, global ?? null];
    }
    if (params.area !== undefined && params.area !== null && screen !== null) return [screen, screen.areas[params.area] ?? null];
    if (screen !== null) {
        const area = screen.areas.find(a => a.type === params.space);
        if (area !== undefined) return [screen, area];
    }
    for (const s of __D.screens) {
        if (s === screen) continue;
        const area = s.areas.find(a => a.type === params.space);
        if (area !== undefined) return [s, area];
    }
    return [screen, null];
}

// The workspace's tools with the operator properties interface code edits on them.
function __tools(engine) {
    const properties = idname => { const p = __operatorProperties(); Object.defineProperty(p, "__ui_operator", { value: idname }); return p; };
    const tool = found => found === null ? null : Object.assign(found, {
        canvas: null, type: "UNIFIED", refresh_from_context: () => null, setup: () => null,
        operator_properties: properties, gizmo_group_properties: properties,
    });
    return {
        from_space_view3d_mode: mode => tool(engine.from_space_view3d_mode(mode)),
        from_space_image_mode: mode => tool(engine.from_space_image_mode(mode)),
        from_space_node: () => tool(engine.from_space_node()),
        from_space_sequencer: mode => tool(engine.from_space_sequencer(mode)),
    };
}

// Methods Blender defines on records in C that draw code calls.
function __recordMembers(params, space) {
    // `ViewLayer.objects` is a struct of its own in Blender (`LayerObjects`).
    const layer = __quiet(() => __C.view_layer);
    const objects = __quiet(() => layer.objects);
    if (objects !== null) {
        __quiet(() => Object.defineProperties(objects, {
            bl_rna: { configurable: true, value: { identifier: "LayerObjects", properties: new __Dict([]) } },
            id_data: { configurable: true, get: () => layer.id_data },
            path_from_id: { configurable: true, value: () => layer.path_from_id() + ".objects" },
        }));
    }
    const workspace = __quiet(() => __C.workspace);
    if (workspace !== null && !Object.hasOwn(workspace, "tools")) {
        const tools = __quiet(() => workspace.tools);
        if (tools !== null) __quiet(() => Object.defineProperty(workspace, "tools", { configurable: true, value: __tools(tools) }));
    }
    if (space !== null && params.space === "TEXT_EDITOR") {
        __quiet(() => Object.defineProperty(space, "is_syntax_highlight_supported", { configurable: true,
            value: () => /\.(py|glsl|osl|h|c|cpp|sh|json|xml|toml|md)$/i.test(space.text?.name ?? "") }));
    }
}

const __ANIMATION_MEMBERS = {
    GRAPH_EDITOR: ["visible_fcurves", "editable_fcurves", "selected_visible_fcurves", "selected_editable_fcurves",
        "active_editable_fcurve"],
    DOPESHEET_EDITOR: ["visible_fcurves", "editable_fcurves", "selected_visible_fcurves", "selected_editable_fcurves"],
    NLA_EDITOR: ["active_nla_track", "active_nla_strip", "selected_nla_strips"],
};

function __editorMembers(override, params, space) {
    if (space === null) return;
    if (params.space === "DOPESHEET_EDITOR") {
        __deferMember(override, "active_action", () => {
            const object = __C.active_object;
            if (space.mode === "ACTION") return object?.animation_data?.action ?? null;
            if (space.mode === "SHAPEKEY") return object?.data?.shape_keys?.animation_data?.action ?? null;
            return null;
        });
    }
    for (const member of __ANIMATION_MEMBERS[params.space] ?? []) {
        const area = override.area;
        __deferMember(override, member, () => {
            const items = __C._studio_animation_context(area, member);
            return member.startsWith("active_") ? items[0] ?? null : items;
        });
    }
    if (params.space === "NODE_EDITOR") {
        let resolved;
        const tree = () => resolved === undefined ? (resolved = __quiet(() => space.edit_tree ?? space.node_tree) ?? (__quiet(() => space.pin) ? null :
            __quiet(() => {
                const object = __C.object;
                switch (space.tree_type) {
                    case "ShaderNodeTree": {
                        const owner = space.shader_type === "WORLD" ? __C.scene.world
                            : object?.type === "LIGHT" ? object.data : object?.active_material;
                        return owner?.node_tree;
                    }
                    case "CompositorNodeTree": return __C.scene.compositing_node_group;
                    case "GeometryNodeTree": {
                        const modifier = object?.modifiers.active;
                        return modifier?.type === "NODES" ? modifier.node_group : null;
                    }
                    default: return null;
                }
            }))) : resolved;
        __deferMember(override, "selected_nodes", () => __quiet(() => tree()?.nodes.filter(n => n.select)) ?? []);
        __deferMember(override, "active_node", () => __quiet(() => tree()?.nodes.active));
    } else if (params.space === "IMAGE_EDITOR") {
        override.edit_image = __quiet(() => space.image);
    } else if (params.space === "TEXT_EDITOR") {
        override.edit_text = __quiet(() => space.text);
    } else if (params.space === "CLIP_EDITOR") {
        override.edit_movieclip = __quiet(() => space.clip);
        override.edit_mask = __quiet(() => space.mask);
    }
    if (params.space === "IMAGE_EDITOR") {
        override.edit_mask = __quiet(() => space.mode) === "MASK" ? __quiet(() => space.mask) : null;
    }
    if (params.space === "NODE_EDITOR") {
        const id = __quiet(() => space.id);
        for (const [member, kind] of [["material", "Material"], ["light", "Light"], ["world", "World"]]) {
            override[member] = __isA(id, kind) ? id : null;
        }
        __deferMember(override, "edit_image", () => __quiet(() => override.active_node?.image));
    }
}

function __setupContext(params) {
    __origins = __track_origins();
    const [screen, area] = __findArea(params);
    if (!params.space && area !== null) params.space = area.type;
    // The first space of an area is its active one.
    const space = area === null ? null : __quiet(() => area.spaces.find(s => s.type === params.space) ?? null);
    const region = area === null ? null : __quiet(() => area.regions.find(r =>
        r.type === (params.region ?? "WINDOW") &&
        (params.space !== "TOPBAR" || !params.alignment ||
            (r.alignment === "RIGHT") === (params.alignment === "RIGHT"))) ?? null);
    const override = { area, region, space_data: space, screen };
    if (params.space === "PROPERTIES") {
        __buttonsMembers(override, space, params.context ?? String(__quiet(() => space.context) ?? "OBJECT"));
    }
    __editorMembers(override, params, space);
    __recordMembers(params, space);
    __toolMembers(override);
    __knowContext(screen);
    for (const [name, value] of Object.entries(params.members ?? {})) override[name] = value;
    __CTX = __makeContext(override);
    __animation.clear();
    __overrides.clear();
    __knowTrees(override);
    return { area, region, space, override };
}

// ------------------------------------------------------------------ drawing

let __SHARED = null;
function __shared(params) {
    __SHARED = { context: __DEFAULT_CONTEXT, operators: [], open: params.open ?? {}, errors: [], polls: new Map() };
    return __SHARED;
}

function __errorText(e) { return `${e?.__py?.[0] ?? e?.name ?? "Error"}: ${e?.message ?? e}`; }

// Blender calls a class's `register` when it registers it; do so before its first use.
const __ran = new Set();
function __register(cls) {
    if (__ran.has(cls)) return;
    __ran.add(cls);
    if (typeof cls.register !== "function") return;
    try { cls.register(); }
    catch (e) { __SHARED.errors.push(`${cls.__name__}.register: ${__errorText(e)}`); }
}

function __instance(cls, layout) {
    __register(cls);
    const self = cls();
    self.layout = layout;
    self.is_popover = false;
    self.custom_data = null;
    self.bl_label = cls.bl_label;
    self.text = "";
    return self;
}

// Runs one draw method of `cls` into `layout`, keeping what was drawn before an error.
function __drawInto(cls, layout, method) {
    if (typeof cls[method] !== "function") return;
    const self = __instance(cls, layout);
    try { self[method](__CTX); }
    catch (e) {
        layout.__s.errors.push(`${cls.__name__}.${method}: ${__errorText(e)}`);
        layout.__n.children.push(__node("error", { message: __errorText(e) }));
    }
}

function __polled(cls) {
    __register(cls);
    if (__CTX.engine === "HYDRA_STORM" && cls.COMPAT_ENGINES instanceof Set
        && (cls.COMPAT_ENGINES.has("BLENDER_RENDER") && !__STORM_EXCLUDED.has(cls.__name__)
            || cls.COMPAT_ENGINES.has("BLENDER_EEVEE") && __STORM_EEVEE.has(cls.__name__))) {
        cls.COMPAT_ENGINES.add("HYDRA_STORM");
    }
    if (typeof cls.poll !== "function") return true;
    try { return __t(cls.poll(__CTX)); }
    catch (e) { __SHARED.errors.push(`${cls.__name__}.poll: ${__errorText(e)}`); return false; }
}

function __options(cls) { const o = cls.bl_options; return o instanceof Set ? o : new Set(o ?? []); }

const __MODE_CONTEXTS = {
    EDIT_MESH: ["mesh_edit", ".mesh_edit"], EDIT_CURVE: ["curve_edit", ".curve_edit"],
    EDIT_SURFACE: ["surface_edit", ".curve_edit"], EDIT_TEXT: ["text_edit", ".text_edit"],
    EDIT_ARMATURE: ["armature_edit", ".armature_edit"], EDIT_METABALL: ["mball_edit", ".mball_edit"],
    EDIT_LATTICE: ["lattice_edit", ".lattice_edit"], EDIT_CURVES: ["curves_edit", ".curves_edit"],
    EDIT_GREASE_PENCIL: ["grease_pencil_edit", ".grease_pencil_edit"],
    EDIT_POINTCLOUD: ["pointcloud_edit", ".pointcloud_edit"], POSE: ["posemode", ".posemode"],
    SCULPT: ["sculpt_mode", ".paint_common", ".sculpt_mode"],
    PAINT_WEIGHT: ["weightpaint", ".paint_common", ".weightpaint"],
    PAINT_VERTEX: ["vertexpaint", ".paint_common", ".vertexpaint"],
    PAINT_TEXTURE: ["imagepaint", ".paint_common", ".imagepaint"],
    PARTICLE: ["particlemode", ".paint_common", ".particlemode"], OBJECT: ["objectmode", ".objectmode"],
    PAINT_GREASE_PENCIL: ["grease_pencil_paint", ".grease_pencil_paint"],
    SCULPT_GREASE_PENCIL: ["grease_pencil_sculpt", ".grease_pencil_sculpt"],
    WEIGHT_GREASE_PENCIL: ["grease_pencil_weight", ".greasepencil_weight"],
    VERTEX_GREASE_PENCIL: ["grease_pencil_vertex", ".greasepencil_vertex"],
    SCULPT_CURVES: ["curves_sculpt", ".paint_common", ".curves_sculpt"],
};

// The panel contexts each editor's region layout passes, and its forced category.
function __regionContexts(params, space, region, tab) {
    if (space === "PROPERTIES" && region === "WINDOW") {
        if (tab === "TOOL") return [__MODE_CONTEXTS[__C.mode], "Tool"];
        return [[tab === "PARTICLES" ? "particle" : tab.toLowerCase()], null];
    }
    if (space === "VIEW_3D" && region === "UI") return [__MODE_CONTEXTS[__C.mode], null];
    if (space === "IMAGE_EDITOR" && region === "UI") {
        const mode = __quiet(() => __CTX.space_data.mode);
        if (mode === "PAINT") return [[".paint_common_2d", ".imagepaint_2d"], null];
        return [mode === "UV" && __C.mode === "EDIT_MESH" ? [".uv_sculpt"] : [], null];
    }
    if (space === "PREFERENCES" && region === "WINDOW") {
        return [[String(__quiet(() => __C.preferences.active_section) ?? "INTERFACE").toLowerCase()], null];
    }
    return [params.contexts ?? null, null];
}

// The panel rows of one region in Blender's order: registration order, moved by bl_order.
function __panels(space, region) {
    return __REGION_INDEX.get(`P:${space}:${region}`) ?? [];
}

// One panel: header, body when open, then its sub-panels inside the body.
function __drawPanel(idname, children, params, shared) {
    const cls = __find(idname);
    if (cls === undefined) return null;
    const options = __options(cls);
    if (options.has("INSTANCED") || !shared.polled(cls)) return null;
    const hidden = options.has("HIDE_HEADER");
    const open = hidden || (shared.open[cls.bl_idname] ?? !options.has("DEFAULT_CLOSED"));
    const node = __node("panel", { idname: cls.bl_idname, label: cls.bl_label ?? "", open,
        default_closed: options.has("DEFAULT_CLOSED") || undefined, hide_header: hidden || undefined,
        category: cls.bl_category, description: cls.bl_description });
    shared.context = __DEFAULT_CONTEXT;
    if (!hidden) {
        if (typeof cls.draw_header_preset === "function") {
            const preset = new __Layout(__node("panel_preset"), shared, undefined);
            __drawInto(cls, preset, "draw_header_preset");
            if (preset.__n.children.length) node.children.push(preset.__n);
        }
        const header = new __Layout(__node("panel_header"), shared, undefined);
        __drawInto(cls, header, "draw_header");
        if (header.__n.children.length) node.children.push(header.__n);
    }
    // buttons_context.cc registers the header-less breadcrumb with PANEL_TYPE_NO_SEARCH.
    if (params.search && (idname === "PROPERTIES_PT_context" || options.has("NO_SEARCH"))) node.props.no_search = true;
    if (open || params.search || options.has("HEADER_LAYOUT_EXPAND")) {
        const body = new __Layout(__node("panel_body"), shared, undefined);
        node.children.push(body.__n);
        shared.context = __DEFAULT_CONTEXT;
        __drawInto(cls, body, "draw");
        for (const child of children.get(cls.bl_idname) ?? []) {
            const sub = __drawPanel(child, children, params, shared);
            if (sub !== null) body.__n.children.push(sub);
        }
    }
    return node;
}

const __SEARCH_META = new Map();

function __searchMeta(type) {
    if (!__SEARCH_META.has(type)) {
        __SEARCH_META.set(type, __quiet(() => JSON.parse(__ui_meta(type) || "null")));
    }
    return __SEARCH_META.get(type);
}

function __searchLayout(node, query, open, tagged = false) {
    const props = node.props;
    const panel = node.type === "panel";
    if (props.no_search) return false;
    const has = text => typeof text === "string" && text.toLowerCase().includes(query);
    const rna = typeof props.rna === "string"
        ? __searchMeta(props.rna)?.properties?.find(p => p.id === props.id)
        : props.rna;
    const self = tagged || (panel ? has(props.label) :
        has(props.text) || has(props.label) || has(props.heading) || has(rna?.name)
        || (node.type === "operator" && has(__searchMeta("op:" + props.idname)?.name))
        || (props.items ?? rna?.items)?.some(item => has(item[1])));
    let matched = self;
    for (const child of node.children) {
        const result = __searchLayout(child, query, open, self && child.type !== "panel");
        matched = result || matched;
    }
    if (panel) {
        props.search_match = matched;
        props.open = !!(props.hide_header || (open[props.idname] ?? matched));
    } else if (!node.children.length && !matched) {
        props.search_miss = true;
    }
    return !!matched;
}

function __drawRegion(params, root) {
    const shared = __shared(params);
    let space = params.space, region = params.region ?? "WINDOW";
    let tab = null;
    if (space === "PROPERTIES" && region === "WINDOW") {
        tab = params.context ?? String(__quiet(() => __CTX.space_data.context) ?? "OBJECT");
        root.props.context = tab;
    }
    const [contexts, override] = __regionContexts(params, space, region, tab);
    if (override !== null) { space = "VIEW_3D"; region = "UI"; }
    const polled = new Map();
    shared.polled = cls => {
        let value = polled.get(cls);
        if (value === undefined) polled.set(cls, value = __polled(cls));
        return value;
    };
    const children = new Map();
    const rootRows = [];
    for (const row of __panels(space, region)) {
        const parent = row[5];
        if (parent) {
            let list = children.get(parent);
            if (list === undefined) children.set(parent, list = []);
            list.push(row[1]);
        } else if ((override === null || row[7] === override) && (contexts === null || !row[6] || contexts.includes(row[6]))) {
            rootRows.push(row);
        }
    }
    // Sidebars and toolbars show one category of the panels that poll.
    let categories = [], history = [];
    if (override === null && (region === "UI" || region === "TOOLS")) {
        categories = [...new Set(rootRows.filter(r => {
            const cls = __find(r[1]);
            return r[7] && cls !== undefined && !__options(cls).has("INSTANCED") && shared.polled(cls);
        }).map(r => r[7]))];
        const handle = __CTX.region?.__h;
        if (handle !== undefined && (params.category == null || categories.length)) {
            history = __ui_region_categories(handle, params.category == null ? categories : undefined);
        }
    }
    let active = null;
    if (space === "PROJECT" && region === "WINDOW") {
        active = __D.project === null ? "General" : __CTX.space_data?.active_section ?? "General";
    } else if (categories.length) {
        active = params.category ?? history.find(name => categories.includes(name)) ?? categories[0];
        root.props.categories = categories;
        root.props.category = active;
        if (history.length) root.props.category_history = history;
    }
    for (const row of rootRows) {
        if (active !== null && row[7] && row[7] !== active) continue;
        const node = __drawPanel(row[1], children, params, shared);
        if (node !== null) root.children.push(node);
    }
    if (params.search) {
        const query = params.search.toLowerCase();
        let matches = 0;
        for (const panel of root.children) if (__searchLayout(panel, query, shared.open)) matches++;
        root.props.search_matches = matches;
    }
    return shared;
}

// The request kinds whose drawing is not a region, a header or a class.
function __drawRequest(params, root) {
    return params.what === "operator" ? __drawOperator(params, root) : __drawClass(params, root);
}

function __drawHeader(params, root) {
    const shared = __shared(params);
    const region = params.region ?? "HEADER";
    for (const row of __REGION_INDEX.get(`H:${params.space}:${region}`) ?? []) {
        const cls = __find(row[1]);
        if (cls === undefined || !__polled(cls)) continue;
        shared.context = __DEFAULT_CONTEXT;
        __drawInto(cls, new __Layout(root, shared, undefined), "draw");
    }
    return shared;
}

// A menu, a popover panel or one class by name.
function __drawClass(params, root) {
    const shared = __shared(params);
    const cls = __find(params.name);
    if (cls === undefined) { shared.errors.push(`unknown interface class ${params.name}`); return shared; }
    root.props.name = params.name;
    root.props.label = cls.bl_label;
    if (!__polled(cls)) { root.props.poll = false; return shared; }
    const layout = new __Layout(root, shared, undefined);
    if (cls.__mro__.includes(__TYPES.Panel)) layout.__s.context = __DEFAULT_CONTEXT;
    __drawInto(cls, layout, "draw");
    return shared;
}

function __argument(v) {
    if (v !== null && typeof v === "object") {
        if (v.__h !== undefined) return __quiet(() => v.name);
        if (v instanceof __Dict) return __plainValue(v);
        if (v instanceof Set) return [...v];
        if (Array.isArray(v)) return v.map(__argument);
        if (typeof v.toArray === "function" || typeof v.toFlat === "function") return __plainValue(v);
        const out = {};
        for (const key of Object.keys(v)) out[key] = __argument(v[key]);
        return out;
    }
    return v;
}
function __finish(shared, root) {
    for (const [node, properties] of shared.operators) {
        if (Object.keys(properties).length) node.props.args = __argument(properties);
        // A bundled preset has a native implementation even when arbitrary Python is disabled.
        if (properties.__ui_operator === "script.python_file_run" && !node.props.missing &&
            !__quiet(() => __table_poll(properties.__ui_operator, __C, __D, null, properties))) {
            node.props.poll = false;
        }
    }
    if (shared.errors.length) root.props.errors = shared.errors;
    return root;
}

// The draw entry: `params` name what to draw ({what, space, region, area, context, name,
// category, open, members}); the result is the layout tree.
function tree(params) {
    const what = params.what ?? "region";
    if (what === "property_search") {
        const matches = [];
        for (const context of params.contexts ?? []) {
            if (context === "TOOL") continue;
            const tab = tree({ ...params, what: "region", context });
            if (tab.props.search_matches) matches.push([context, tab.props.search_matches]);
        }
        return __node("property_search", { matches });
    }
    const { override } = __setupContext(params);
    const root = __node(what === "region" || what === "header" ? what : "layout");
    if (what === "region" || what === "header") { root.props.space = params.space; root.props.region = params.region; }
    const windowed = { area: override.area, space_data: override.space_data };
    if (override.region?.__h !== undefined) windowed.region = override.region;
    return __C.temp_override(windowed, () => {
        const shared = what === "region" ? __drawRegion(params, root) : what === "header" ? __drawHeader(params, root)
            : __drawRequest(params, root);
        return __finish(shared, root);
    });
}

// The same drawing as one packed record (base64), enriched with RNA metadata by the host.
function draw(params) { return __ui_pack(JSON.stringify(tree(params))); }

// The data a `bpy.…` path names, as the records' owners and members write it.
const __PATH_STEP = /^([A-Za-z_]\w*)|\.get\(\s*("(?:[^"\\]|\\.)*")\s*\)|\.([A-Za-z_]\w*)|\[\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|-?\d+)\s*\]/y;
function __resolvePath(path, root, rootName) {
    const text = String(path);
    const key = t => t[0] === '"' ? JSON.parse(t) : t[0] === "'" ? t.slice(1, -1).replace(/\\(.)/g, "$1") : Number(t);
    let value, at = 0;
    while (at < text.length) {
        __PATH_STEP.lastIndex = at;
        const m = __PATH_STEP.exec(text);
        if (m === null || (at === 0) !== (m[1] != null) || at === 0 && m[1] !== rootName) throw __ValueError("not a data path: " + text);
        at = __PATH_STEP.lastIndex;
        if (m[1] != null) value = root;
        else if (m[2] != null) value = value.get(key(m[2]));
        else if (m[3] != null) value = value[m[3]];
        else { const k = key(m[4]); value = value[typeof k === "number" && k < 0 ? value.length + k : k]; }
    }
    return value;
}

function resolve(path) { return __resolvePath(path, __BPY, "bpy"); }

export { tree, draw, tabs, resolve };
