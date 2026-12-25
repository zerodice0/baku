import { Vector } from "mathutils";

const handles = new WeakMap();
const elements = new WeakMap();

function meshHandle(bm) {
  const state = handles.get(bm);
  if (!state) throw new TypeError("Expected a live BMesh");
  return state;
}

function snapshot(bm) {
  const state = meshHandle(bm);
  if (state.view !== null) return state.view;
  const data = __rna.bmesh("snapshot", state.id);
  const track = (type, index, value) => {
    const element = Object.freeze({index, ...value});
    elements.set(element, {owner: bm, revision: state.revision, type});
    return element;
  };
  const verts = data[0].map((p, i) => track(0, i, {co: Vector(p)}));
  state.view = [
    Object.freeze(verts),
    Object.freeze(data[1].map((edge, i) => track(1, i, {verts: Object.freeze(edge.map(v => verts[v]))}))),
    Object.freeze(data[2].map((face, i) => track(2, i, {verts: Object.freeze(face.map(v => verts[v]))}))),
  ];
  return state.view;
}

function invalidate(state) {
  state.view = null;
  state.revision++;
}

function create() {
  const state = {id: __rna.bmesh("new"), revision: 0, view: null};
  const bm = {
    get verts() { return snapshot(this)[0]; },
    get edges() { return snapshot(this)[1]; },
    get faces() { return snapshot(this)[2]; },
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
  return bm;
}

const ops = Object.freeze({
  bevel(bm, options = {}) {
    const state = meshHandle(bm);
    for (const key of Object.keys(options)) {
      if (!["geom", "offset", "segments", "profile", "affect", "clamp_overlap"].includes(key)) {
        throw new TypeError("Unsupported bmesh.ops.bevel option: " + key);
      }
    }
    const {geom = [], affect = "VERTICES", offset = 0, segments = 1, profile = 0, clamp_overlap = false} = options;
    if (affect !== "VERTICES" && affect !== "EDGES") throw new TypeError("Invalid bevel affect");
    if (![offset, segments, profile].every(Number.isFinite) || typeof clamp_overlap !== "boolean") {
      throw new TypeError("Invalid bevel options");
    }
    const ids = new Set();
    for (const element of geom) {
      const info = elements.get(element);
      if (!info || info.owner !== bm || info.revision !== state.revision) {
        throw new TypeError("Expected an element of this BMesh");
      }
      if (affect === "EDGES" && info.type === 1) ids.add(element.index);
      if (affect === "VERTICES" && info.type === 0) ids.add(element.index);
      if (affect === "VERTICES" && info.type === 1) for (const v of element.verts) ids.add(v.index);
    }
    if (ids.size === 0 || offset === 0) return {verts: [], edges: [], faces: []};
    const rows = __rna.bmesh("bevel", state.id, JSON.stringify({
      affect, offset, segments, profile, clamp_overlap, indices: Array.from(ids),
    }));
    invalidate(state);
    const view = snapshot(bm);
    return {verts: rows[0].map(i => view[0][i]), edges: rows[1].map(i => view[1][i]), faces: rows[2].map(i => view[2][i])};
  },
});

const bmesh = Object.freeze({new: create, ops});
export {create as new, ops};
export default bmesh;
