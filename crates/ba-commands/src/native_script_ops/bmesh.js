import { Vector } from "mathutils";

const handles = new WeakMap();
const elements = new WeakMap();
const collections = new WeakMap();
const empty = new Int32Array(0);

function meshHandle(bm) {
  const state = handles.get(bm);
  if (!state) throw new TypeError("Expected a live BMesh");
  return state;
}

function elementInfo(element, state, type = -1) {
  const info = elements.get(element);
  if (!info || info.state !== state || info.revision !== state.revision || (type >= 0 && info.type !== type)) {
    throw new TypeError("Expected an element of this BMesh");
  }
  return info;
}

function readElement(element, kind) {
  const stored = elements.get(element);
  const info = elementInfo(element, meshHandle(stored.state.owner));
  const row = kind === "verts" && info.type === 1
    ? edgeVertices(info.state, info.index)
    : __rna.bmesh(kind, info.state.id, info.type, info.index);
  return kind === "co" ? Vector(row) : Array.from(row, i => at(info.state, kind === "edges" ? 1 : 0, i));
}

function edgeVertices(state, index) {
  const offset = index - state.edgePageStart;
  const sequential = index === state.lastEdge + 1;
  state.lastEdge = index;
  if (state.edgePage !== null && offset >= 0 && offset * 2 < state.edgePage.length) {
    return [state.edgePage[offset * 2], state.edgePage[offset * 2 + 1]];
  }
  if (sequential) {
    state.edgePageStart = index;
    state.edgePage = __rna.bmesh("edge_page", state.id, index);
    return [state.edgePage[0], state.edgePage[1]];
  }
  return __rna.bmesh("verts", state.id, 1, index);
}

const vertex = { get co() { return readElement(this, "co"); } };
const edge = { get verts() { return readElement(this, "verts"); } };
const face = { get verts() { return readElement(this, "verts"); }, get edges() { return readElement(this, "edges"); } };
const prototypes = [vertex, edge, face];

function at(state, type, index) {
  let element = state.elements[type].get(index);
  if (element === undefined) {
    element = Object.create(prototypes[type]);
    Object.defineProperty(element, "index", {value: index, enumerable: true});
    state.elements[type].set(index, element);
    elements.set(element, {state, type, index, revision: state.revision});
  }
  return element;
}

function collection(bm, type) {
  const state = meshHandle(bm);
  const length = () => {
    const live = meshHandle(bm);
    if (live.lengths === null) live.lengths = __rna.bmesh("lengths", live.id);
    return live.lengths[type];
  };
  const proto = {
    get length() { return length(); },
    ensure_lookup_table() { length(); },
    [Symbol.iterator]() {
      const n = length();
      const revision = state.revision;
      let i = 0;
      return {
        [Symbol.iterator]() { return this; },
        next() {
          if (state.revision !== revision) throw new TypeError("BMesh changed during iteration");
          return i < n ? {value: at(state, type, i++), done: false} : {done: true};
        },
      };
    },
    slice(start = 0, end = length()) {
      const n = length();
      const bound = x => { const i = Math.trunc(Number(x)) || 0; return i < 0 ? Math.max(0, n + i) : Math.min(n, i); };
      const out = [];
      const stop = bound(end);
      for (let i = bound(start); i < stop; ++i) out.push(at(state, type, i));
      return out;
    },
    map(fn) { return Array.from(this, fn); },
    forEach(fn) { let i = 0; for (const item of this) fn(item, i++, this); },
    filter(fn) {
      const out = [];
      this.forEach((item, i) => { if (fn(item, i, this)) out.push(item); });
      return out;
    },
  };
  const view = __rna.hi(proto, k => {
    if (typeof k !== "string" || k === "") return undefined;
    const n = Number(k);
    if (!Number.isInteger(n) || String(n) !== k) return undefined;
    const len = length();
    const i = n < 0 ? n + len : n;
    return i >= 0 && i < len ? at(state, type, i) : undefined;
  }, () => { throw new TypeError("BMesh element collection is read-only"); });
  collections.set(view, {state, type});
  return view;
}

function invalidate(state) {
  state.lengths = null;
  state.edgePage = null;
  state.lastEdge = -2;
  state.elements = [new Map(), new Map(), new Map()];
  state.revision++;
}

function create() {
  const state = {id: __rna.bmesh("new"), revision: 0};
  invalidate(state);
  const bm = {
    get verts() { return meshHandle(this).views[0]; },
    get edges() { return meshHandle(this).views[1]; },
    get faces() { return meshHandle(this).views[2]; },
    from_mesh(mesh) {
      const state = meshHandle(this);
      __rna.bmesh("from_mesh", state.id, mesh.__h);
      invalidate(state);
    },
    to_mesh(mesh) { __rna.bmesh("to_mesh", meshHandle(this).id, mesh.__h); },
    free() {
      const state = meshHandle(this);
      __rna.bmesh("free", state.id);
      invalidate(state);
      handles.delete(this);
    },
  };
  handles.set(bm, state);
  state.owner = bm;
  state.views = [0, 1, 2].map(type => collection(bm, type));
  return bm;
}

function indices(state, sequence = [], type) {
  const view = collections.get(sequence);
  if (view && view.state === state && view.type === type) return null; // All indices of this domain.
  if (sequence.length === 0) return empty;
  const list = Array.isArray(sequence) ? sequence : Array.from(sequence);
  const row = new Int32Array(list.length);
  for (let i = 0; i < list.length; ++i) row[i] = elementInfo(list[i], state, type).index;
  return row;
}

function geometry(state, sequence = []) {
  const view = collections.get(sequence);
  if (view && view.state === state) {
    const rows = [empty, empty, empty];
    rows[view.type] = null;
    return rows;
  }
  const list = Array.isArray(sequence) ? sequence : Array.from(sequence);
  let tagged = list.length === 0 ? empty : new Int32Array(list.length);
  let n = 0;
  for (const item of list) {
    const info = elementInfo(item, state);
    if (n === tagged.length) {
      const grown = new Int32Array((n + 1) * 2);
      grown.set(tagged);
      tagged = grown;
    }
    tagged[n++] = info.index * 4 + info.type;
  }
  return [n === tagged.length ? tagged : tagged.subarray(0, n)];
}

function optionsFor(name, options, defaults) {
  const result = {...defaults};
  for (const [key, value] of Object.entries(options)) {
    if (!Object.prototype.hasOwnProperty.call(defaults, key)) throw new TypeError("Unsupported bmesh.ops." + name + " option: " + key);
    const expected = typeof defaults[key];
    if ((expected === "boolean" || expected === "number") && (typeof value !== expected || (expected === "number" && !Number.isFinite(value)))) {
      throw new TypeError("Invalid bmesh.ops." + name + " option: " + key);
    }
    result[key] = value;
  }
  return result;
}

function unsupported(name, value) {
  if (value) throw new TypeError("Unsupported bmesh.ops option: " + name);
}

function run(bm, name, settings, rows, changesIndices = true) {
  const state = meshHandle(bm);
  const output = __rna.bmesh(rows.length === 1 ? "operate_geom" : "operate", state.id, name, JSON.stringify(settings), ...rows);
  if (changesIndices) invalidate(state);
  if (output.length === 0) return undefined;
  const result = {};
  const revision = state.revision;
  for (const [name, verts, edges, faces] of output) {
    let resultItems;
    Object.defineProperty(result, name, {enumerable: true, get() {
      meshHandle(bm);
      if (state.revision !== revision) throw new TypeError("BMesh changed since this operation");
      if (resultItems === undefined) {
        resultItems = [];
        const domains = [verts, edges, faces];
        for (let type = 0; type < domains.length; ++type) {
          for (const i of domains[type]) resultItems.push(at(state, type, i));
        }
      }
      return resultItems;
    }});
  }
  return result;
}

const ops = Object.freeze({
  bevel(bm, options = {}) {
    const state = meshHandle(bm);
    const {geom, affect, offset, segments, profile, clamp_overlap} = optionsFor("bevel", options, {
      geom: [], affect: "VERTICES", offset: 0, segments: 1, profile: 0, clamp_overlap: false,
    });
    if (affect !== "VERTICES" && affect !== "EDGES") throw new TypeError("Invalid bevel affect");
    const ids = new Set();
    for (const element of geom) {
      const info = elementInfo(element, state);
      if (affect === "EDGES" && info.type === 1) ids.add(info.index);
      if (affect === "VERTICES" && info.type === 0) ids.add(info.index);
      if (affect === "VERTICES" && info.type === 1) for (const v of element.verts) ids.add(v.index);
    }
    if (ids.size === 0 || offset === 0) return {verts: [], edges: [], faces: []};
    const rows = __rna.bmesh("bevel", state.id, JSON.stringify({
      affect, offset, segments, profile, clamp_overlap, indices: Array.from(ids),
    }));
    invalidate(state);
    return {verts: rows[0].map(i => at(state, 0, i)), edges: rows[1].map(i => at(state, 1, i)), faces: rows[2].map(i => at(state, 2, i))};
  },
  extrude_face_region(bm, options = {}) {
    const {geom, edges_exclude, use_keep_orig, use_normal_flip, use_normal_from_adjacent,
      use_dissolve_ortho_edges, use_select_history, skip_input_flip} = optionsFor("extrude_face_region", options, {
      geom: [], edges_exclude: new Set(), use_keep_orig: false, use_normal_flip: false,
      use_normal_from_adjacent: false, use_dissolve_ortho_edges: false, use_select_history: false, skip_input_flip: false,
    });
    unsupported("edges_exclude", edges_exclude.size || edges_exclude.length);
    unsupported("use_normal_from_adjacent", use_normal_from_adjacent);
    unsupported("use_dissolve_ortho_edges", use_dissolve_ortho_edges);
    unsupported("use_select_history", use_select_history);
    return run(bm, "extrude_face_region", {op: "extrude", use_keep_orig, use_normal_flip, skip_input_flip}, geometry(meshHandle(bm), geom));
  },
  inset_individual(bm, options = {}) {
    const {faces, ...params} = optionsFor("inset_individual", options, {
      faces: [], thickness: 0, depth: 0, use_even_offset: false, use_interpolate: false, use_relative_offset: false,
    });
    return run(bm, "inset_individual", {op: "inset", individual: true, ...params}, [empty, empty, indices(meshHandle(bm), faces, 2)]);
  },
  subdivide_edges(bm, options = {}) {
    const {edges, smooth, smooth_falloff, fractal, along_normal, cuts, seed, custom_patterns,
      edge_percents, quad_corner_type, use_grid_fill, use_single_edge, use_only_quads,
      use_sphere, use_smooth_even} = optionsFor("subdivide_edges", options, {
      edges: [], smooth: 0, smooth_falloff: "SMOOTH", fractal: 0, along_normal: 0, cuts: 0, seed: 0,
      custom_patterns: null, edge_percents: null, quad_corner_type: "STRAIGHT_CUT", use_grid_fill: false,
      use_single_edge: false, use_only_quads: false, use_sphere: false, use_smooth_even: false,
    });
    unsupported("custom_patterns", custom_patterns && (custom_patterns.size || Object.keys(custom_patterns).length));
    unsupported("edge_percents", edge_percents && (edge_percents.size || Object.keys(edge_percents).length));
    unsupported("quad_corner_type", quad_corner_type !== "STRAIGHT_CUT");
    unsupported("smooth_falloff", smooth !== 0 && smooth_falloff !== "SMOOTH");
    unsupported("along_normal", fractal !== 0 && along_normal !== 0);
    unsupported("use_sphere", use_sphere);
    unsupported("use_smooth_even", use_smooth_even);
    if (!Number.isInteger(cuts) || cuts < 0) throw new TypeError("Invalid cuts");
    return run(bm, "subdivide_edges", {op: "subdivide", smoothness: smooth, fractal, cuts: Math.max(cuts, 1), seed,
      use_grid_fill, keep_single_edge_face: !use_single_edge, use_only_quads}, [empty, indices(meshHandle(bm), edges, 1), empty]);
  },
  bisect_plane(bm, options = {}) {
    const {geom, dist, plane_co, plane_no, use_snap_center, clear_inner, clear_outer} = optionsFor("bisect_plane", options, {
      geom: [], dist: 0, plane_co: [0, 0, 0], plane_no: [0, 0, 0], use_snap_center: false, clear_inner: false, clear_outer: false,
    });
    return run(bm, "bisect_plane", {op: "bisect", threshold: dist, plane_co: Array.from(plane_co), plane_no: Array.from(plane_no),
      use_snap_center, clear_inner, clear_outer}, geometry(meshHandle(bm), geom));
  },
  dissolve_faces(bm, options = {}) {
    const {faces, use_verts} = optionsFor("dissolve_faces", options, {faces: [], use_verts: false});
    return run(bm, "dissolve_faces", {op: "dissolve_faces", use_verts}, [empty, empty, indices(meshHandle(bm), faces, 2)]);
  },
  remove_doubles(bm, options = {}) {
    const {verts, dist, use_connected} = optionsFor("remove_doubles", options, {verts: [], dist: 0, use_connected: false});
    return run(bm, "remove_doubles", {op: "merge_by_distance", distance: dist, use_connected}, [indices(meshHandle(bm), verts, 0), empty, empty]);
  },
  recalc_face_normals(bm, options = {}) {
    const {faces} = optionsFor("recalc_face_normals", options, {faces: []});
    return run(bm, "recalc_face_normals", {}, [empty, empty, indices(meshHandle(bm), faces, 2)], false);
  },
  translate(bm, options = {}) {
    const {verts, vec, space, use_shapekey} = optionsFor("translate", options, {verts: [], vec: [0, 0, 0], space: null, use_shapekey: false});
    const params = {vec: Array.from(vec), use_shapekey};
    if (space !== null) params.space = Array.from(space, row => Array.from(row));
    return run(bm, "translate", params, [indices(meshHandle(bm), verts, 0), empty, empty], false);
  },
});

const bmesh = Object.freeze({new: create, ops});
export {create as new, ops};
export default bmesh;
