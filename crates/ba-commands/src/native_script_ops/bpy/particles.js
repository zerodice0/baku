/* The evaluated particle collection is a frame snapshot, not authored SDNA. */
const __PARTICLE_FOREACH = new WeakMap();
const __PARTICLE_EVALUATED_ARRAYS = new WeakMap();
const __PARTICLE_EVALUATED_ITEMS = new WeakSet();
const __PARTICLE_PACKED_EMITTERS = new WeakSet();
let __particleEvaluatedTemplate;

/* Packed snapshots already hold evaluated coordinates. Keep only the row
   address until a caller asks for a vector or a less common RNA member. */
function __particleOriginal(state) {
  const {source, at, begin, end} = state;
  return state.raw ??= __adEvalView(source.raw(at, begin, end), source.graph);
}
function __particleEvaluated(source, at, begin, end) {
  __particleEvaluatedTemplate ??= __host.hi(null, function(key, computed, state) {
    if (key === "__eval") return true;
    if (key === "then" || key === "toJSON") return undefined;
    const { source, at, begin, end } = state;
    if (key === source.vector) {
      return state.vector ??= __adEvalView(source.read(at), source.graph);
    }
    if (key === "hair_keys" && source.keys !== undefined) {
      // The evaluated array is a fresh view; its snapshot key objects are shared.
      const strand = state.strand ??= source.keys(begin, end);
      const copy = strand.slice();
      __particleForeach(copy, __PARTICLE_FOREACH.get(strand));
      return copy;
    }
    return __particleOriginal(state)[key];
  }, function(key, value) {
    __particleOriginal(__host.itemState(this))[key] = value;
  }, function(key) {
    delete __particleOriginal(__host.itemState(this))[key];
  });
  const state = {source, at, begin, end, raw:undefined, strand:undefined, vector:undefined};
  const item = __host.cloneTemplate(__particleEvaluatedTemplate, state, {});
  __PARTICLE_EVALUATED_ITEMS.add(item);
  return item;
}
function __particleForeach(rows, copy) {
  __PARTICLE_FOREACH.set(rows, copy);
  __method(rows, "foreach_get", copy);
}
function __particleColumn(buffer, attr, count, data, start, stride, width, boolean = false) {
  if (!Array.isArray(buffer) && (!ArrayBuffer.isView(buffer) || typeof buffer.length !== "number")) {
    throw __err(TypeError, "collection column requires an array or typed array", "RNA_TYPE");
  }
  const length = count * width;
  if (buffer.length !== length) throw __err(RangeError, "collection column buffer must have length " + length, "RNA_RANGE");
  let offset = 0;
  for (let i = 0; i < count; ++i, start += stride) {
    for (let j = 0; j < width; ++j) {
      const v = data[start + j];
      if (typeof v !== "boolean" && !Number.isFinite(v)) {
        throw __err(TypeError, "unsupported collection column '" + attr + "'", "RNA_TYPE");
      }
      buffer[offset++] = boolean ? !!v : v;
    }
  }
}
function __particleMembers(p, type) {
  if (type === "ParticleSettingsTextureSlot") {
    __member(p, "name", function () { return this.texture?.name ?? ""; });
  }
  if (type === "ParticleSettings") {
    __member(p, "texture_slots", function () {
      const h = this.__h;
      const read = () => __host.particleTextureSlots(h).map(ref => ref === null ? null : __wrap(ref));
      const slots = read();
      __adRna(slots, "ParticleSettingsTextureSlots");
      const refresh = () => slots.splice(0, slots.length, ...read());
      __method0(slots, "add", function () {
        const slot = __wrap(__host.particleTextureSlotCreate(h));
        refresh();
        return slot;
      });
      __method(slots, "create", function (index) {
        if (!Number.isInteger(index)) throw new TypeError("texture slot index must be an integer");
        const slot = __wrap(__host.particleTextureSlotCreate(h, index));
        refresh();
        return slot;
      });
      __method(slots, "clear", function (index) {
        __host.particleTextureSlotClear(h, index);
        refresh();
      });
      return slots;
    });
  }
  if (type === "ParticleSystem") {
    __member(p, "is_editable", function () {
      return this.settings?.type === "HAIR" && !!(__adRaw(this, "flag") & (1 << 11));
    });
    __member(p, "particles", function () {
      const system = this;
      const graph = __adInGraph.active;
      const data = __host.particleFrame(this.__h, true, !!graph);
      let active_uv;
      const makeHairKey = (co, local, time, weight) => {
        const hair = {
          co: __Vector(co), co_local: __Vector(local), time, weight,
          co_object(object, modifier, particle) {
            if (object == null || modifier == null || particle == null) {
              throw new TypeError("co_object requires an object, a particle modifier and a particle");
            }
            return __Vector(co);
          },
        };
        __adRna(hair, "ParticleHairKey");
        return Object.freeze(hair);
      };
      const make = (p, index, readKeys) => {
        const particle = {
          ...p, location: __Vector(p.location), velocity: __Vector(p.velocity),
          angular_velocity: __Vector(p.angular_velocity), rotation: __Quaternion(p.rotation),
          prev_location: __Vector(p.prev_location), prev_velocity: __Vector(p.prev_velocity),
          prev_angular_velocity: __Vector(p.prev_angular_velocity), prev_rotation: __Quaternion(p.prev_rotation),
          particle_keys: Object.freeze([]),
          hair_keys: readKeys === undefined ? Object.freeze([]) : undefined,
        };
        if (readKeys !== undefined) {
          let keys;
          Object.defineProperty(particle, "hair_keys", {
            enumerable: true, get() {
              if (keys === undefined) {
                keys = readKeys();
                readKeys = undefined;
              }
              return keys;
            },
          });
        }
        __adRna(particle, "Particle");
        __member(particle, "__particle_index", () => index);
        __method(particle, "uv_on_emitter", function (modifier) {
          __adEmitterModifier(modifier?.modifier ?? modifier, "uv_on_emitter");
          active_uv ??= __host.particleEmitterValues(system.__h, false);
          const uv = active_uv[index] ?? [0, 0];
          return __Vector([uv[0], uv[1]]);
        });
        return Object.freeze(particle);
      };
      if (data.hair_parents !== undefined) {
        const parents = data.hair_parents, keys = data.hair_keys;
        const finite = value => Number.isFinite(value) ? value : null;
        const xyz = (words, at) => [finite(words[at]), finite(words[at + 1]), finite(words[at + 2])];
        const birth = finite(parents[0]), death = finite(parents[1]), lifetime = finite(parents[2]);
        const zero = [0, 0, 0], identity = [1, 0, 0, 0], prev_rotation = [0, 0, 0, 0];
        const readKey = k => makeHairKey(xyz(keys, k), xyz(keys, k + 3), finite(keys[k + 6]), finite(keys[k + 7]));
        const keySource = {graph, vector:"co", raw:readKey, read:k=>__Vector(xyz(keys,k))};
        const makeKeys = (first, end, evaluated = false) => {
          const rows = new Array(end - first);
          for (let i = first; i < end; ++i) {
            const k = 8 * i;
            rows[i - first] = evaluated ? __particleEvaluated(keySource,k) : readKey(k);
          }
          __particleForeach(rows, function (attr, buffer) {
            const spec = attr === "co" ? [0, 3] : attr === "co_local" ? [3, 3]
              : attr === "time" ? [6, 1] : attr === "weight" ? [7, 1] : null;
            if (spec === null) return __collection_column(rows, attr, buffer, false);
            __particleColumn(buffer, attr, rows.length, keys, first * 8 + spec[0], 8, spec[1]);
          });
          return Object.freeze(rows);
        };
        const readParent = (at, begin, end) => {
          const particle = {
            alive_state: "DEAD", angular_velocity: zero, birth_time: birth, die_time: death,
            ...(parents[at + 5] + 65536 * parents[at + 6] >= 0 ? {hair_keys: undefined} : {}),
            is_exist: true, is_visible: !!parents[at + 4],
            lifetime, location: xyz(parents, at), particle_keys: undefined, prev_angular_velocity: zero,
            prev_location: zero, prev_rotation, prev_velocity: zero, rotation: identity,
            size: finite(parents[at + 3]), velocity: zero,
          };
          return make(particle, (at - 3) / 7, () => makeKeys(begin, end));
        };
        const source = {graph, vector:"location", raw:readParent, read:at=>__Vector(xyz(parents,at)),
          keys:(begin,end)=>makeKeys(begin,end,true)};
        const rows = [];
        let first = 0;
        for (let at = 3; at < parents.length; at += 7) {
          const n = parents[at + 5] + 65536 * parents[at + 6];
          const begin = first, end = begin + Math.max(n, 0);
          rows.push(graph ? __particleEvaluated(source,at,begin,end) : readParent(at,begin,end));
          first = end;
        }
        __particleForeach(rows, function (attr, buffer) {
          const copy = (data, start, stride, width, boolean) =>
            __particleColumn(buffer, attr, rows.length, data, start, stride, width, boolean);
          switch (attr) {
            case "location": return copy(parents, 3, 7, 3);
            case "size": return copy(parents, 6, 7, 1);
            case "birth_time": return copy(parents, 0, 0, 1);
            case "die_time": return copy(parents, 1, 0, 1);
            case "lifetime": return copy(parents, 2, 0, 1);
            case "velocity": case "angular_velocity": case "prev_velocity":
            case "prev_angular_velocity": case "prev_location": return copy(zero, 0, 0, 3);
            case "rotation": return copy(identity, 0, 0, 4);
            case "prev_rotation": return copy(prev_rotation, 0, 0, 4);
            case "is_visible": return copy(parents, 7, 7, 1, true);
            case "is_exist": return copy([true], 0, 0, 1);
            default: return __collection_column(rows, attr, buffer, false);
          }
        });
        if (graph) {
          __PARTICLE_EVALUATED_ARRAYS.set(rows, graph);
          return rows;
        }
        return Object.freeze(rows);
      }
      if (!(data instanceof Float32Array)) return Object.freeze(data.particles.map((p, i) => make(p, i)));
      const view = {};
      const length = data.length / 32;
      for (const name of ["every", "some", "findIndex", "reduce"]) {
        __method(view, name, function (...args) { return Array.from(this)[name](...args); });
      }
      const readEmitter = at => {
        const row = (offset, width) => data.subarray(at + offset, at + offset + width);
        return make({
          location: row(0, 3), velocity: row(3, 3), angular_velocity: row(6, 3), rotation: row(9, 4),
          prev_location: row(13, 3), prev_velocity: row(16, 3),
          prev_angular_velocity: row(19, 3), prev_rotation: row(22, 4),
          birth_time: data[at + 26], die_time: data[at + 27], lifetime: data[at + 28], size: data[at + 29],
          alive_state: ["UNBORN", "ALIVE", "DYING", "DEAD"][data[at + 30]],
          is_exist: true, is_visible: !!data[at + 31],
        }, at / 32);
      };
      const source = {graph, vector:"location", raw:readEmitter, read:at=>__Vector(data.subarray(at,at+3))};
      const indexed = __indexed_view(view, () => length, i =>
        graph ? __particleEvaluated(source,i*32) : readEmitter(i*32));
      if (graph) __PARTICLE_PACKED_EMITTERS.add(indexed);
      return indexed;
    });
    // `particle` wins over `particle_no`, as in Blender.
    const onEmitter = (color, layer_key, name) => function (modifier, particle, particle_no, layer) {
      const options = modifier?.modifier !== undefined ? modifier
        : { modifier, particle, particle_no, [layer_key]: layer };
      __adEmitterModifier(options.modifier, name);
      const number = options.particle?.__particle_index ?? options.particle_no ?? 0;
      const values = __host.particleEmitterValues(this.__h, color, options[layer_key] ?? 0);
      const value = values[number] ?? [0, 0, 0];
      return __Vector(color ? [value[0], value[1], value[2]] : [value[0], value[1]]);
    };
    __method(p, "uv_on_emitter", onEmitter(false, "uv_no", "uv_on_emitter"));
    __method(p, "mcol_on_emitter", onEmitter(true, "vcol_no", "mcol_on_emitter"));
    __member(p, "child_particles", function () {
      const data = __host.particleFrame(this.__h, false, !!__adInGraph.active);
      if (data.offsets === undefined) return [];
      const children = [];
      for (let i = 0; i < data.path_indices.length; i++) {
        const index = data.path_indices[i] - data.parent_count;
        if (index >= 0) children.push(Object.freeze({ index, points: data.paths.slice(data.offsets[i],data.offsets[i+1]).map(p => __Vector(p)) }));
      }
      return children;
    });
    __method(p, "co_hair", function (object, opts) {
      const data = __host.particleFrame(this.__h, false, true);
      const particle = opts === undefined || opts.particle_no === undefined ? 0 : opts.particle_no;
      const step = opts === undefined || opts.step === undefined ? 0 : opts.step;
      const index = data.path_indices === undefined ? -1 : data.path_indices.indexOf(particle);
      const first = index < 0 ? undefined : data.offsets[index];
      if (first === undefined || step < 0 || first+step >= data.offsets[index+1]) return __Vector([0,0,0]);
      return __Vector(data.paths[first+step]);
    });
  }
}

function __adEmitterModifier(modifier, name) {
  if (modifier == null || modifier.type !== "PARTICLE_SYSTEM") {
    throw new TypeError(`${name}() requires a particle system modifier`);
  }
}

function __particleCollection(p, info) {
  if (info.of === "particle_systems") {
    __member(p, "active", function () { return __wrap(__host.particleActive(this.__h)); });
    __member(p, "active_index", function () {
      const h = __host.particleActive(this.__h);
      // `psys_get_current_num` returns the count when no system is current.
      for (let i = 0; i < this.length; i++) if (this[i].__h === h) return i;
      return this.length;
    }, function (index) { __host.particleSetActive(this.__h, index); });
  }
}
