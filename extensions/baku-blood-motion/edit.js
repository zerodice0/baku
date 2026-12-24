// Lower a generic export without decoding, copying or re-timing its media.
function check(ok, field) {
  if (!ok) throw new Error("Blood Motion: invalid " + field);
}
function integer(n, lo, hi) {
  return Number.isSafeInteger(n) && n >= lo && n <= hi;
}
function id(s) {
  check(typeof s === "string" && /^[A-Za-z0-9_.-]{1,128}$/.test(s), "id " + s);
  return s;
}
function relative(path) {
  check(typeof path === "string" && path.split("/").every(part =>
    part && part !== "." && part !== ".." && !/[\\:]/.test(part)), "relative media path");
  return path;
}
function pictureEvent(e, origin, end, correction) {
  id(e.id);
  check(typeof e.kind === "string" && Array.from(e.kind).length <= 64 && e.kind.length &&
    !/[\x00-\x1f\x7f-\x9f]/.test(e.kind), "event kind");
  const tags = e.tags || [];
  check(tags.length <= 32 && tags.length === new Set(tags).size &&
    tags.every(s => typeof s === "string" && integer(Array.from(s).length,1,64)), "event tags");
  if (e.world_pos_mm) check(e.world_pos_mm.length === 3 &&
    e.world_pos_mm.every(v => integer(v,-1e12,1e12)), "world_pos_mm");
  if (e.uv_ppm) check(e.uv_ppm.length === 2 &&
    e.uv_ppm.every(v => integer(v,0,1000000)), "uv_ppm");
  if (e.intensity_ppm !== undefined) check(integer(e.intensity_ppm,0,1000000), "intensity_ppm");
  check(integer(e.source_frame,origin,end-1) && integer(e.sub_frame_ppm,0,999999), "event time");
  const out = {...e, picture:e.source_frame-origin, sample_offset:e.sample_offset+correction};
  delete out.source_frame;
  check(integer(out.sample_offset,-480000,480000), "event sample offset");
  // A zero displacement makes #17 fall back to phase. Baku's sample
  // displacement is authoritative even at zero; preserve phase as metadata.
  if (!out.sample_offset && out.sub_frame_ppm) {
    out.meta = {...out.meta, sub_frame_ppm:out.sub_frame_ppm};
    out.sub_frame_ppm = 0;
  }
  return out;
}

// A directory relative to script.run root, or {take,sources,shots} with
// parsed manifests keyed by source ID. Paths in the result are relative
// to root; opts.out optionally publishes a new sibling edit document.
export function toBloodMotionEdit(bundle = ".", opts = {}) {
  const disk = typeof bundle === "string";
  const dir = disk ? bundle : (opts.prefix || ".");
  const prefix = dir === "." ? "" : relative(dir) + "/";
  function read(file) {
    const path = prefix + relative(file);
    check(fs.stat(path).bytes <= 8388608, "manifest size");
    return JSON.parse(fs.read(path));
  }
  const take = disk ? read("take.json") : bundle.take;
  const sources = disk ? read("sources.json") : bundle.sources;
  const [num,den] = take.rate, [first,end] = take.available;
  check(take.schema === "baku.take/1" && first === 0 && integer(end,1,100000), "take range");
  check(integer(den,1,1000000) && integer(num,den,240*den), "rate");
  check(take.size.length === 2 && take.size.every(v => integer(v,16,7680) && v%2 === 0), "size");
  check(take.events.length <= 10000 && take.audio.length <= 64, "event/stem count");
  const rate = den === 1 ? String(num) : num + "/" + den;
  const files = take.passes.plate.files;
  check(files.length === end, "picture count");
  const media = {}, clips = [], shots = new Map(), ids = new Set();
  for (const key of Object.keys(sources.shots)) {
    const info = sources.shots[key];
    const shot = disk ? read(info.manifest) : bundle.shots[key];
    const [a,b] = shot.available;
    check(/^shot-[0-9]+$/.test(key) && integer(a,-1e9,1e9) && integer(b,a+1,1e9) &&
      b-a <= 100000 && shot.events.length <= 10000, "source range");
    shots.set(info.shot,key);
    media[key] = {type:"exr_sequence",pattern:prefix+key+"/%d.exr",count:b-a,frame_origin:a,
      rate,events:shot.events.map(e => pictureEvent(e,a,b,0))};
  }
  let cursor = 0, hit = 0;
  for (const c of sources.clips) {
    const [a,b] = c.at;
    check(a === cursor && integer(b,a+1,end) && !ids.has(id(c.id)), "cut " + c.id);
    ids.add(c.id);
    cursor = b;
    let src = shots.get(c.shot);
    check(src !== undefined, "shot " + c.shot);
    let input = c.source_in - media[src].frame_origin;
    let baked = c.ramp.length > 0;
    for (let f=a; f<b && !baked; ++f) {
      baked = files[f] !== src+"/"+(c.source_in+f-a)+".exr";
    }
    const events = [];
    while (hit < take.events.length && take.events[hit].source_frame < b) {
      const e = take.events[hit++];
      // Positive record boundaries: Baku rounds half up, #17 ties to
      // even. With the bounds above the product is exact (< 2^53).
      const scaled = e.source_frame * 48000 * den;
      const delta = 2*(scaled%num) === num && Math.floor(scaled/num)%2 === 0 ? 1 : 0;
      if (delta) baked = true;
      events.push(pictureEvent(e,a,b,delta));
    }
    if (baked) {
      src = "cut-" + clips.length;
      media[src] = {type:"exr_sequence",files:files.slice(a,b).map(f => prefix+relative(f)),
        frame_origin:a,rate,events};
      input = 0;
    }
    clips.push({id:c.id,src,track:0,at:a,in:input,duration:b-a,clock:"pictures",video:true,audio:false});
  }
  check(cursor === end && hit === take.events.length, "cut coverage");
  for (let i=0; i<take.audio.length; ++i) {
    const stem = take.audio[i], src = id("audio."+id(stem.id));
    check(!ids.has(src) && stem.sample_rate === 48000 && stem.channels === 2 &&
      stem.codec === "pcm_s24le" && integer(stem.start_offset_samples,-480000,480000), "stem " + src);
    ids.add(src);
    media[src] = prefix + relative(stem.path);
    clips.push({id:src,src,track:10+i,at:0,in:0,duration:end,video:false,audio:true,
      audio_offset_samples:stem.start_offset_samples});
  }
  const doc = {version:1,size:take.size,rate,media,clips};
  if (opts.out !== undefined) {
    check(/^[A-Za-z0-9_.-]+\.json$/.test(opts.out) && !fs.exists(opts.out), "new edit filename");
    fs.write(opts.out, JSON.stringify(doc));
  }
  return doc;
}
