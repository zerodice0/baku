/* The evaluated particle collection is a frame snapshot, not authored SDNA. */
function __particleMembers(p, type) {
  if (type === "ParticleSettingsTextureSlot") {
    __member(p, "name", function () { return this.texture?.name ?? ""; });
  }
  if (type === "ParticleSettings") {
    __member(p, "texture_slots", function () {
      const h = this.__h;
      const read = () => __host.particleTextureSlots(h).map(ref => ref === null ? null : __wrap(ref));
      const slots = read();
      const refresh = () => slots.splice(0, slots.length, ...read());
      __method(slots, "add", function () {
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
    __member(p, "particles", function () {
      const data = __host.particleFrame(this.__h, true);
      return data.particles.map(p => Object.freeze({
        ...p, location: __Vector(p.location), velocity: __Vector(p.velocity),
        angular_velocity: __Vector(p.angular_velocity), rotation: __Quaternion(p.rotation),
        hair_keys: Object.freeze((p.hair_keys ?? []).map(key => Object.freeze({
          ...key, co: __Vector(key.co), co_local: __Vector(key.co_local),
        }))),
      }));
    });
    __member(p, "child_particles", function () {
      const data = __host.particleFrame(this.__h);
      if (data.offsets === undefined) return [];
      const children = [];
      for (let i = 0; i < data.path_indices.length; i++) {
        const index = data.path_indices[i] - data.parent_count;
        if (index >= 0) children.push(Object.freeze({ index, points: data.paths.slice(data.offsets[i],data.offsets[i+1]).map(p => __Vector(p)) }));
      }
      return children;
    });
    __method(p, "co_hair", function (object, opts) {
      const data = __host.particleFrame(this.__h);
      const particle = opts === undefined || opts.particle_no === undefined ? 0 : opts.particle_no;
      const step = opts === undefined || opts.step === undefined ? 0 : opts.step;
      const index = data.path_indices === undefined ? -1 : data.path_indices.indexOf(particle);
      const first = index < 0 ? undefined : data.offsets[index];
      if (first === undefined || step < 0 || first+step >= data.offsets[index+1]) return __Vector([0,0,0]);
      return __Vector(data.paths[first+step]);
    });
  }
}

function __particleCollection(p, info) {
  if (info.of === "particle_systems") {
    __member(p, "active", function () { return __wrap(__host.particleActive(this.__h)); });
    __member(p, "active_index", function () {
      const h = __host.particleActive(this.__h);
      for (let i = 0; i < this.length; i++) if (this[i].__h === h) return i;
      return -1;
    }, function (index) { __host.particleSetActive(this.__h, index); });
  }
}
