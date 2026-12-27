use crate::{Error, Result};
use std::{collections::HashMap, sync::Mutex};

pub(crate) const DATA: u64 = 1 << 63;
const MAX_ENTRIES: usize = 1 << 20;
const MAX_NAME: usize = 4096;
const MAX_METADATA: usize = 1 << 20;
pub const MAX_FILE_BYTES: u64 = 512 << 20;

pub fn read_file(path: &std::path::Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.len() > MAX_FILE_BYTES {
        return Err(Error::Invalid(
            "archive is not a regular file within the size limit",
        ));
    }
    let mut bytes = Vec::with_capacity(info.len() as usize);
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::Invalid("archive exceeds the size limit"));
    }
    Ok(bytes)
}

#[derive(Clone, Copy)]
struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self
            .0
            .split_at_checked(n)
            .ok_or(Error::Invalid("truncated record"))?;
        self.0 = b;
        Ok(a)
    }
    fn uint(&mut self, n: usize) -> Result<usize> {
        let mut bytes = [0; 4];
        bytes[..n].copy_from_slice(self.bytes(n)?);
        Ok(u32::from_le_bytes(bytes) as usize)
    }
    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    fn text(&mut self, n: usize, limit: usize) -> Result<&'a str> {
        if n > limit {
            return Err(Error::Invalid("text exceeds the length limit"));
        }
        std::str::from_utf8(self.bytes(n)?).map_err(|_| Error::Invalid("text is not UTF-8"))
    }
}

#[derive(Clone, Copy, Debug)]
struct Group<'a>(&'a [u8]);
impl Group<'_> {
    fn len(self) -> usize {
        self.0.len() / 8
    }
    fn get(self, i: usize) -> Result<u64> {
        let start = i
            .checked_mul(8)
            .ok_or(Error::Invalid("child index overflow"))?;
        let bytes = self
            .0
            .get(start..start.saturating_add(8))
            .ok_or(Error::Invalid("missing child"))?;
        Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
    }
}

#[derive(Debug)]
struct TimeSampling<'a> {
    cycle: f64,
    times: &'a [u8],
    max: usize,
}
impl TimeSampling<'_> {
    fn time(&self, i: usize) -> Result<f64> {
        let count = self.times.len() / 8;
        let acyclic = self.cycle >= 1e300;
        let j = if acyclic { i } else { i % count };
        let start = j
            .checked_mul(8)
            .ok_or(Error::Invalid("time index overflow"))?;
        let t = Cursor(
            self.times
                .get(start..)
                .ok_or(Error::Invalid("time index out of range"))?,
        )
        .f64()?;
        Ok(if acyclic {
            t
        } else {
            t + (i / count) as f64 * self.cycle
        })
    }
}

pub struct Archive<'a> {
    bytes: &'a [u8],
    top: Group<'a>,
    times: Vec<TimeSampling<'a>>,
    metadata: Vec<&'a str>,
    layers: Option<Layers<'a>>,
}

type ObjectSource<'a> = (usize, Object<'a>);
struct Layers<'a> {
    archives: Vec<Archive<'a>>,
    objects: Mutex<Vec<Vec<ObjectSource<'a>>>>,
    compounds: Mutex<Vec<Vec<Property<'a>>>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Object<'a> {
    group: Group<'a>,
    pub name: &'a str,
    pub metadata: &'a str,
    composite: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyKind {
    Compound,
    Scalar,
    Array,
}

#[derive(Clone, Copy, Debug)]
pub struct Property<'a> {
    group: Group<'a>,
    pub name: &'a str,
    pub metadata: &'a str,
    pub kind: PropertyKind,
    pub pod: u8,
    pub extent: u8,
    pub samples: usize,
    sampling: usize,
    first: usize,
    last: usize,
    source: usize,
    composite: Option<usize>,
}

impl Property<'_> {
    pub fn is_animated(self) -> bool {
        self.last != 0
    }
}

pub fn metadata<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split(';')
        .filter_map(|entry| entry.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
}

impl<'a> Archive<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.starts_with(b"\x89HDF\r\n\x1a\n") {
            return Err(Error::Unsupported(
                "HDF5 Alembic archives; re-export as Ogawa",
            ));
        }
        if !bytes.starts_with(b"Ogawa\xff\0\x01") || bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(Error::Invalid(
                "expected a frozen little-endian Ogawa v1 archive within the size limit",
            ));
        }
        let mut a = Self {
            bytes,
            top: Group(&[]),
            times: Vec::new(),
            metadata: vec![""],
            layers: None,
        };
        let root = a.group(u64::from_le_bytes(
            bytes
                .get(8..16)
                .ok_or(Error::Invalid("missing root"))?
                .try_into()
                .unwrap(),
        ))?;
        if root.len() < 6 || a.data(root.get(0)?)? != [0, 0, 0, 0] {
            return Err(Error::Unsupported("Ogawa Alembic core archive version"));
        }
        a.top = a.group(root.get(2)?)?;
        let mut table = Cursor(a.data(root.get(5)?)?);
        while !table.0.is_empty() {
            if a.metadata.len() >= 255 {
                return Err(Error::Invalid("metadata table exceeds the entry limit"));
            }
            let size = table.uint(1)?;
            a.metadata.push(table.text(size, 255)?);
        }
        let mut table = Cursor(a.data(root.get(4)?)?);
        while !table.0.is_empty() {
            if a.times.len() >= MAX_ENTRIES {
                return Err(Error::Invalid("too many time samplings"));
            }
            let max = table.uint(4)?;
            let cycle = table.f64()?;
            let count = table.uint(4)?;
            if !cycle.is_finite()
                || cycle <= 0.
                || count == 0
                || count > MAX_ENTRIES
                || (cycle >= 1e300 && max > count)
            {
                return Err(Error::Invalid("invalid time sampling"));
            }
            let times = table.bytes(count * 8)?;
            let mut previous = f64::NEG_INFINITY;
            let mut first = 0.;
            for (i, pair) in times.chunks_exact(8).enumerate() {
                let t = f64::from_le_bytes(pair.try_into().unwrap());
                if !t.is_finite() || t <= previous {
                    return Err(Error::Invalid("unsorted sample times"));
                }
                if i == 0 {
                    first = t;
                }
                previous = t;
            }
            if previous - first >= cycle {
                return Err(Error::Invalid("sample times exceed their cycle"));
            }
            a.times.push(TimeSampling { cycle, times, max });
        }
        if a.times.is_empty() {
            return Err(Error::Invalid("missing time sampling table"));
        }
        Ok(a)
    }

    /// Compose Ogawa archives in Blender's CacheFile order. A stronger scalar
    /// replaces a weaker one; compound children and object hierarchies merge.
    /// Samples remain slices of their original archive with their own clocks.
    pub fn layered(base: &'a [u8], layers: &[&'a [u8]]) -> Result<Self> {
        let mut base = Self::parse(base)?;
        if layers.is_empty() { return Ok(base); }
        let archives = layers.iter().map(|bytes| Self::parse(bytes)).collect::<Result<Vec<_>>>()?;
        let mut roots = Vec::with_capacity(archives.len() + 1);
        roots.push((0, base.top()));
        roots.extend(archives.iter().enumerate().map(|(i, archive)| (i + 1, archive.top())));
        base.layers = Some(Layers { archives, objects: Mutex::new(vec![roots]), compounds: Mutex::new(Vec::new()) });
        Ok(base)
    }

    fn source_archive(&self, source: usize) -> &Self {
        if source == 0 { self } else { &self.layers.as_ref().unwrap().archives[source - 1] }
    }

    fn merged_properties(&self, properties: impl IntoIterator<Item = Property<'a>>) -> Result<Vec<Property<'a>>> {
        let mut names = HashMap::new();
        let mut layers: Vec<Vec<Property<'a>>> = Vec::new();
        for property in properties {
            let index = *names.entry(property.name).or_insert_with(|| { layers.push(Vec::new()); layers.len() - 1 });
            let group = &mut layers[index];
            if metadata(property.metadata, "prune") == Some("1") {
                group.clear();
                continue;
            }
            if property.kind != PropertyKind::Compound
                || metadata(property.metadata, "replace") == Some("1")
                || group.last().is_some_and(|p| p.kind != PropertyKind::Compound)
            {
                group.clear();
            }
            group.push(property);
        }
        let mut slots = self.layers.as_ref().unwrap().compounds.lock().unwrap_or_else(|err| err.into_inner());
        let mut out = Vec::with_capacity(layers.len());
        for group in layers {
            let Some(mut property) = group.last().copied() else { continue; };
            if group.len() > 1 {
                if slots.len() >= MAX_ENTRIES { return Err(Error::Invalid("too many layered archive properties")); }
                property.composite = Some(slots.len());
                slots.push(group);
            }
            out.push(property);
        }
        Ok(out)
    }

    fn object_sources(&self, index: usize) -> Vec<ObjectSource<'a>> {
        self.layers.as_ref().unwrap().objects.lock().unwrap_or_else(|err| err.into_inner())[index].clone()
    }

    fn physical_children(&self, object: Object<'a>) -> Result<Vec<Object<'a>>> {
        let n = object.group.len();
        if n <= 1 { return Ok(Vec::new()); }
        let data = self.data(object.group.get(n - 1)?)?;
        let lengths = data.len().checked_sub(32).ok_or(Error::Invalid("missing object hashes"))?;
        if n - 2 > lengths / 5 { return Err(Error::Invalid("object group count exceeds header data")); }
        let mut c = Cursor(&data[..lengths]);
        let mut out = Vec::with_capacity(n - 2);
        for i in 1..n - 1 {
            let len = c.uint(4)?;
            let name = c.text(len, MAX_NAME)?;
            let index = c.uint(1)?;
            let metadata = self.read_metadata(&mut c, index, 4)?;
            out.push(Object { group: self.group(object.group.get(i)?)?, name, metadata, composite: None });
        }
        if !c.0.is_empty() { return Err(Error::Invalid("object count does not match header")); }
        Ok(out)
    }

    fn block(&self, offset: u64, stride: usize) -> Result<&'a [u8]> {
        if offset == 0 {
            return Ok(&[]);
        }
        let offset =
            usize::try_from(offset).map_err(|_| Error::Invalid("block offset overflow"))?;
        if offset < 16 {
            return Err(Error::Invalid("block overlaps file header"));
        }
        let mut c = Cursor(
            self.bytes
                .get(offset..)
                .ok_or(Error::Invalid("block offset outside archive"))?,
        );
        let n = usize::try_from(u64::from_le_bytes(c.bytes(8)?.try_into().unwrap()))
            .map_err(|_| Error::Invalid("block length overflow"))?;
        if stride == 8 && n > MAX_ENTRIES {
            return Err(Error::Invalid("too many group entries"));
        }
        c.bytes(
            n.checked_mul(stride)
                .ok_or(Error::Invalid("block length overflow"))?,
        )
    }
    fn group(&self, h: u64) -> Result<Group<'a>> {
        if h & DATA != 0 {
            return Err(Error::Invalid("expected group handle"));
        }
        Ok(Group(self.block(h, 8)?))
    }
    fn data(&self, h: u64) -> Result<&'a [u8]> {
        if h & DATA == 0 {
            return Err(Error::Invalid("expected data handle"));
        }
        self.block(h ^ DATA, 1)
    }
    fn read_metadata(&self, c: &mut Cursor<'a>, index: usize, width: usize) -> Result<&'a str> {
        if index == 255 {
            let n = c.uint(width)?;
            c.text(n, MAX_METADATA)
        } else {
            self.metadata
                .get(index)
                .copied()
                .ok_or(Error::Invalid("metadata index out of range"))
        }
    }
    pub fn top(&self) -> Object<'a> {
        Object {
            group: self.top,
            name: "",
            metadata: "",
            composite: self.layers.as_ref().map(|_| 0),
        }
    }
    pub fn object(&self, path: &str) -> Result<Object<'a>> {
        let mut object = self.top();
        let mut count = 0;
        for part in path.split('/').filter(|s| !s.is_empty()) {
            count += 1;
            if count > 128 {
                return Err(Error::Invalid("object hierarchy too deep"));
            }
            object = self
                .children(object)?
                .into_iter()
                .find(|child| child.name == part)
                .ok_or(Error::Invalid("object path not found"))?;
        }
        Ok(object)
    }
    pub fn children(&self, object: Object<'a>) -> Result<Vec<Object<'a>>> {
        let Some(index) = object.composite else { return self.physical_children(object); };
        let mut names = HashMap::new();
        let mut groups: Vec<Vec<ObjectSource<'a>>> = Vec::new();
        for (source, object) in self.object_sources(index) {
            for child in self.source_archive(source).physical_children(object)? {
                let index = *names.entry(child.name).or_insert_with(|| { groups.push(Vec::new()); groups.len() - 1 });
                let children = &mut groups[index];
                if metadata(child.metadata, "prune") == Some("1") {
                    children.clear();
                    continue;
                }
                if metadata(child.metadata, "replace") == Some("1") { children.clear(); }
                children.push((source, child));
            }
        }
        let mut slots = self.layers.as_ref().unwrap().objects.lock().unwrap_or_else(|err| err.into_inner());
        let mut out = Vec::with_capacity(groups.len());
        for children in groups {
            let Some((_, mut strongest)) = children.last().copied() else { continue; };
            if slots.len() >= MAX_ENTRIES { return Err(Error::Invalid("too many layered archive objects")); }
            if metadata(strongest.metadata, "schema").is_none() {
                strongest.metadata = children.iter().rev().map(|(_, object)| object.metadata)
                    .find(|text| metadata(text, "schema").is_some()).unwrap_or(strongest.metadata);
            }
            strongest.composite = Some(slots.len());
            slots.push(children);
            out.push(strongest);
        }
        Ok(out)
    }
    pub fn properties(&self, object: Object<'a>) -> Result<Vec<Property<'a>>> {
        let Some(index) = object.composite else { return self.property_group(self.group(object.group.get(0)?)?); };
        let mut props = Vec::new();
        for (source, object) in self.object_sources(index) {
            let archive = self.source_archive(source);
            props.extend(archive.property_group(archive.group(object.group.get(0)?)?)?.into_iter()
                .map(|property| Property { source, ..property }));
        }
        self.merged_properties(props)
    }
    pub fn compound(&self, property: Property<'a>) -> Result<Vec<Property<'a>>> {
        if property.kind != PropertyKind::Compound {
            return Err(Error::Invalid("expected compound property"));
        }
        if let Some(index) = property.composite {
            let sources = self.layers.as_ref().unwrap().compounds.lock().unwrap_or_else(|err| err.into_inner())[index].clone();
            let mut props = Vec::new();
            for property in sources {
                props.extend(self.source_archive(property.source).property_group(property.group)?.into_iter()
                    .map(|child| Property { source: property.source, ..child }));
            }
            return self.merged_properties(props);
        }
        let mut props = self.source_archive(property.source).property_group(property.group)?;
        if property.source != 0 {
            for child in &mut props { child.source = property.source; }
        }
        if self.layers.is_some() {
            props.retain(|child| metadata(child.metadata, "prune") != Some("1"));
        }
        Ok(props)
    }
    fn property_group(&self, group: Group<'a>) -> Result<Vec<Property<'a>>> {
        let n = group.len();
        if n == 0 {
            return Ok(Vec::new());
        }
        let mut c = Cursor(self.data(group.get(n - 1)?)?);
        if n - 1 > c.0.len() / 5 {
            return Err(Error::Invalid("property group count exceeds header data"));
        }
        let mut out = Vec::with_capacity(n - 1);
        for i in 0..n - 1 {
            let info = c.uint(4)?;
            let width = [1, 2, 4]
                .get((info >> 2) & 3)
                .copied()
                .ok_or(Error::Invalid("invalid size hint"))?;
            let kind = match info & 3 {
                0 => PropertyKind::Compound,
                1 => PropertyKind::Scalar,
                _ => PropertyKind::Array,
            };
            let child = self.group(group.get(i)?)?;
            let (mut samples, mut first, mut last, mut sampling) = (0, 0, 0, 0);
            let pod = ((info >> 4) & 15) as u8;
            let extent = ((info >> 12) & 255) as u8;
            if kind != PropertyKind::Compound {
                samples = c.uint(width)?;
                if info & 0x200 != 0 {
                    first = c.uint(width)?;
                    last = c.uint(width)?;
                } else if info & 0x800 == 0 && samples > 1 {
                    first = 1;
                    last = samples - 1;
                }
                if info & 0x100 != 0 {
                    sampling = c.uint(width)?;
                }
                let ts = self
                    .times
                    .get(sampling)
                    .ok_or(Error::Invalid("time sampling index out of range"))?;
                let stored = if samples == 0 {
                    0
                } else if last == 0 {
                    1
                } else {
                    last.checked_sub(first)
                        .ok_or(Error::Invalid("invalid repeated samples"))?
                        + 2
                };
                if (samples != 0 && last >= samples)
                    || (last > 0 && ts.cycle >= 1e300 && samples > ts.times.len() / 8)
                    || extent == 0
                    || pod > 13
                    || stored.checked_mul(if kind == PropertyKind::Array { 2 } else { 1 })
                        != Some(child.len())
                {
                    return Err(Error::Invalid(
                        "invalid property sample count, extent or type",
                    ));
                }
            }
            let length = c.uint(width)?;
            let name = c.text(length, MAX_NAME)?;
            let metadata = self.read_metadata(&mut c, (info >> 20) & 255, width)?;
            out.push(Property {
                group: child,
                name,
                metadata,
                kind,
                pod,
                extent,
                samples,
                sampling,
                first,
                last,
                source: 0,
                composite: None,
            });
        }
        if !c.0.is_empty() {
            return Err(Error::Invalid("property count does not match header"));
        }
        Ok(out)
    }
    pub fn sample_bounds(&self, p: Property<'a>, time: f64) -> Result<(usize, usize, f64)> {
        if p.samples == 0 || !time.is_finite() {
            return Err(Error::Invalid("no sample for time"));
        }
        if !p.is_animated() {
            return Ok((0, 0, 0.));
        }
        let ts = &self.source_archive(p.source).times[p.sampling];
        let (mut lower, mut upper) = (0, p.samples - 1);
        if lower == upper || time <= ts.time(lower)? {
            return Ok((lower, lower, 0.));
        }
        if time >= ts.time(upper)? {
            return Ok((upper, upper, 0.));
        }
        while upper - lower > 1 {
            let i = lower + (upper - lower) / 2;
            if ts.time(i)? > time {
                upper = i;
            } else {
                lower = i;
            }
        }
        let low = ts.time(lower)?;
        let high = ts.time(upper)?;
        if (time - low).abs() < 0.0001 {
            Ok((lower, lower, 0.))
        } else if (high - time).abs() < 0.0001 {
            Ok((upper, upper, 0.))
        } else {
            Ok((lower, upper, (time - low) / (high - low)))
        }
    }
    pub fn sample_time(&self, p: Property<'a>, i: usize) -> Result<f64> {
        if i >= p.samples {
            return Err(Error::Invalid("sample index out of range"));
        }
        self.source_archive(p.source).times[p.sampling].time(i)
    }
    pub fn sample_times(&self, p: Property<'a>) -> Result<Vec<f64>> {
        if !p.is_animated() {
            return Ok(Vec::new());
        }
        if p.samples > MAX_ENTRIES {
            return Err(Error::Invalid("too many animation samples"));
        }
        let time = &self.source_archive(p.source).times[p.sampling];
        (0..p.samples)
            .map(|i| time.time(i))
            .collect()
    }
    pub fn time_range(&self) -> Option<(f64, f64)> {
        self.times
            .iter()
            .skip(1)
            .filter(|t| t.max > 1)
            .filter_map(|t| Some((t.time(0).ok()?, t.time(t.max - 1).ok()?)))
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
    }
    pub fn sample(&self, p: Property<'a>, i: usize) -> Result<&'a [u8]> {
        if i >= p.samples || p.kind == PropertyKind::Compound {
            return Err(Error::Invalid("sample index out of range"));
        }
        let i = if p.last == 0 || i < p.first {
            0
        } else {
            i.min(p.last) - p.first + 1
        };
        let archive = self.source_archive(p.source);
        let raw = archive.data(p.group.get(if p.kind == PropertyKind::Array {
            i * 2
        } else {
            i
        })?)?;
        let data = if raw.is_empty() && p.kind == PropertyKind::Array {
            raw
        } else {
            raw.get(16..)
                .ok_or(Error::Invalid("missing sample digest"))?
        };
        let pod_size = [1, 1, 1, 2, 2, 4, 4, 8, 8, 2, 4, 8, 0, 4][p.pod as usize];
        let stride = pod_size * usize::from(p.extent);
        if p.kind == PropertyKind::Scalar {
            if p.pod < 12 && data.len() != stride {
                return Err(Error::Invalid("scalar sample size does not match extent"));
            }
        } else {
            let dims = archive.data(p.group.get(i * 2 + 1)?)?;
            if !dims.len().is_multiple_of(8) || dims.len() > 32 * 8 {
                return Err(Error::Invalid("invalid dimensions"));
            }
            if p.pod < 12 {
                if !data.len().is_multiple_of(stride) {
                    return Err(Error::Invalid("partial array element"));
                }
                if !dims.is_empty() {
                    let count = dims.chunks_exact(8).try_fold(1usize, |n, v| {
                        n.checked_mul(
                            usize::try_from(u64::from_le_bytes(v.try_into().unwrap())).ok()?,
                        )
                    });
                    if count != Some(data.len() / stride) {
                        return Err(Error::Invalid("array size does not match dimensions"));
                    }
                }
            }
        }
        Ok(data)
    }
    pub fn discrete(&self, p: Property<'a>, time: f64) -> Result<&'a [u8]> {
        self.sample(p, self.sample_bounds(p, time)?.0)
    }
}
