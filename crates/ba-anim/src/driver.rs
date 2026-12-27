//! Compiled simple-expression drivers (Blender's ExprPyLike subset).
//!
//! Drivers are read from the owning ID's AnimData and evaluated without executing
//! arbitrary code. Driver variables resolve custom ID properties on their target
//! IDs through SDNA views. A rig evaluation can additionally supply sampled
//! local rotations for swing/twist drivers; unsupported targets retain the
//! same zero fallback as other unresolved variables.

use crate::action::Values;
use crate::driver_vm::{MAX_VALUE_LEN, NumKind, Val};
pub use crate::driver_vm::{CompileError, CompiledExpr, EvalError, MAX_EXPRESSION_BYTES};
use anyhow::{Context, bail};
use ba_blend::{Endian, Value};
use std::collections::{BTreeSet, HashMap, HashSet, hash_map::Entry};
use std::sync::{Arc, Mutex};

const CONSTRAINT_OFF: i64 = 1 << 9;
const KEYBLOCK_MUTE: i64 = 1 << 0;
const MODIFIER_MODE_REALTIME: i64 = 1 << 0;
const MODIFIER_MODE_RENDER: i64 = 1 << 1;
const MODIFIER_MODE_EDITMODE: i64 = 1 << 2;
const OB_HIDE_VIEWPORT: i64 = 1 << 0;
const OB_HIDE_RENDER: i64 = 1 << 2;
const VIEW_LAYER_RENDER: i64 = 1 << 0;

const FCURVE_MUTED: i64 = 1 << 4;
const FCURVE_DISABLED: i64 = 1 << 10;
const DRIVER_FLAG_USE_SELF: i64 = 1 << 6;


const IDP_STRING: i32 = 0;
const IDP_INT: i32 = 1;
const IDP_FLOAT: i32 = 2;
const IDP_ARRAY: i32 = 5;
const IDP_GROUP: i32 = 6;
const IDP_DOUBLE: i32 = 8;
const IDP_IDPARRAY: i32 = 9;
const IDP_BOOLEAN: i32 = 10;

const DTAR_OPTION_USE_FALLBACK: i64 = 1;

/// All driver channels owned by one ID. Construction compiles and validates
/// every simple expression; evaluation writes the resulting channel values.
pub struct Drivers {
    drivers: Vec<Driver>,
    failed: Vec<DriverFailure>,
    twists: Vec<Twist>,
    /// Animated channels a variable was read from in the file, with the
    /// value read. Blender only writes an animated value that differs from
    /// the stored one, so an equal value leaves the variable as read.
    guards: Vec<((String, i32), f32)>,
    cached: Mutex<Vec<Option<DriverSample>>>,
}

struct DriverSample {
    frame: Option<f32>,
    variables: Vec<f64>,
    value: f32,
}

struct DriverFailure {
    path: String,
    index: i32,
    warning: String,
    value: Option<f32>,
}

#[derive(Clone)]
pub struct DriverFault {
    pub signature: u64,
    pub value: f32,
    pub warning: String,
}

pub type DriverFaults = HashMap<u64, DriverFault>;

/// Driver configuration, not its current value or runtime error flags.
pub fn driver_signature(driver: Value<'_>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::hash::DefaultHasher::new();
    driver.string("expression").hash(&mut hash);
    driver.int("type").hash(&mut hash);
    (driver.int("flag") & DRIVER_FLAG_USE_SELF).hash(&mut hash);
    for variable in driver.list("variables") {
        variable.bytes().hash(&mut hash);
        if let Some(targets) = variable.field("targets") {
            for target in (0..8).map_while(|i| targets.at(i)) {
                target.string("rna_path").hash(&mut hash);
            }
        }
    }
    hash.finish()
}

#[derive(Default)]
pub struct DriverSamples {
    pub values: Values,
    pub warnings: Vec<String>,
    pub faults: DriverFaults,
    pub failed_channels: Vec<(String, i32)>,
}

struct Twist {
    channel: usize,
    variable: usize,
    bone: String,
    axis: usize,
    constrained_space: bool,
}

struct Driver {
    path: String,
    index: i32,
    remap: ba_blend::rig::FCurve,
    kind: DriverKind,
    vars: Vec<f64>,
    /// Python types of `vars`.
    kinds: Vec<NumKind>,
    expr: Option<CompiledExpr>,
    self_vals: Vec<Val>,
    diagnostic: Option<String>,
    source: Option<(u64, u64)>,
    syntax_error: Option<String>,
    guards: std::ops::Range<usize>,
}

#[derive(Clone, Copy)]
enum DriverKind {
    Average,
    Python,
    Sum,
    Min,
    Max,
    Stored(f32),
}

#[derive(Default)]
struct Dependencies<'a> {
    visiting: HashSet<(usize, u64)>,
    previous: Option<&'a HashMap<u64, Arc<Values>>>,
    faults: Option<&'a DriverFaults>,
}

impl Drivers {
    /// Read the drivers from `owner`'s AnimData. Muted or disabled driver curves
    /// are skipped as Blender does. Unsupported (non-simple) expressions are
    /// rejected rather than executed.
    pub fn read(owner: Value<'_>) -> anyhow::Result<Self> {
        Self::read_inner(owner, None, &mut Dependencies::default())
    }

    /// Read the drivers from `owner`'s AnimData, evaluating property, transform,
    /// distance, rotation-difference and context variables at `frame`.
    pub fn read_at(owner: Value<'_>, frame: f32) -> anyhow::Result<Self> {
        Self::read_inner(owner, Some(frame), &mut Dependencies::default())
    }

    /// Resolve dependencies with the same previous-frame samples as the owner.
    pub fn read_at_with_previous(
        owner: Value<'_>,
        frame: f32,
        previous: &HashMap<u64, Arc<Values>>,
        faults: &DriverFaults,
    ) -> anyhow::Result<Self> {
        let mut deps = Dependencies { visiting: HashSet::new(), previous: Some(previous), faults: Some(faults) };
        deps.visiting.insert(file_key(owner));
        Self::read_inner(owner, Some(frame), &mut deps)
    }

    /// Yield the `(rna_path, array_index)` pair of every active driver channel.
    pub fn driven_channels(&self) -> impl Iterator<Item = (&str, i32)> {
        self.drivers
            .iter()
            .map(|driver| (driver.path.as_str(), driver.index))
    }

    fn read_inner(
        owner: Value<'_>,
        frame: Option<f32>,
        visited: &mut Dependencies<'_>,
    ) -> anyhow::Result<Self> {
        let Some(adt) = owner.follow("adt") else {
            return Ok(Self {
                drivers: Vec::new(),
                failed: Vec::new(),
                twists: Vec::new(),
                guards: Vec::new(),
                cached: Mutex::default(),
            });
        };
        Self::read_curves(owner, frame, visited, list_values(adt, "drivers")?)
    }

    /// Evaluate one ChannelDriver's input before its curve remaps it.
    pub fn remap_input_at(owner: Value<'_>, curve: Value<'_>, frame: f32) -> anyhow::Result<f32> {
        let mut visited = Dependencies::default();
        visited.visiting.insert(file_key(owner));
        let mut data = Self::read_curves(owner, Some(frame), &mut visited, [curve])?;
        if let Some(failure) = data.failed.pop() {
            anyhow::bail!("{}", failure.warning);
        }
        let driver = data.drivers.pop().ok_or_else(|| anyhow::anyhow!("inactive driver curve"))?;
        if driver.syntax_error.is_some() {
            return Ok(0.0);
        }
        match driver.evaluate(frame, &driver.vars) {
            Ok(value) if value.is_finite() => Ok(value),
            Err(EvalError::Limit) => anyhow::bail!("driver expression exceeds evaluator limits"),
            _ => Ok(0.0),
        }
    }

    fn read_curves<'a>(
        owner: Value<'a>,
        frame: Option<f32>,
        visited: &mut Dependencies<'_>,
        curves: impl IntoIterator<Item = Value<'a>>,
    ) -> anyhow::Result<Self> {
        let mut drivers = Vec::new();
        let mut failed = Vec::new();
        let mut twists = Vec::new();
        let mut guards = Vec::new();
        let mut budget = Budget::default();
        'channel: for curve in curves {
            let guard_start = guards.len();
            let twist_start = twists.len();
            let flags = curve.int("flag");
            if flags & (FCURVE_MUTED | FCURVE_DISABLED) != 0 {
                continue;
            }
            let path = field_string(curve, &["rna_path", "rna_path_ptr"]);
            if path.is_empty() {
                continue;
            }
            let index = i32::try_from(curve.int("array_index")).unwrap_or(0);
            let driver = curve.follow("driver").filter(|d| d.ty() == "ChannelDriver");
            let text = driver.map_or("", |d| d.string("expression"));
            let diagnostic = || format!("driver on '{}' at {path}[{index}]: {text:?}", owner.id_name());
            let mut fail = |cause: &dyn std::fmt::Display| failed.push(DriverFailure {
                path: path.clone(), index, warning: format!("{}: {cause}", diagnostic()), value: None,
            });
            let Some(driver) = driver else {
                fail(&"missing or invalid ChannelDriver");
                continue;
            };
            let signature = driver_signature(driver);
            if let Some(fault) = visited.faults.and_then(|faults| faults.get(&driver.old()))
                .filter(|fault| fault.signature == signature)
            {
                failed.push(DriverFailure { path, index, warning: fault.warning.clone(), value: Some(fault.value) });
                continue;
            }
            let variables = match list_values(driver, "variables") {
                Ok(variables) => variables,
                Err(error) => {
                    fail(&error);
                    continue;
                }
            };
            let mut names = Vec::with_capacity(variables.len() + 1);
            names.push("frame".to_owned());
            let mut vars = Vec::with_capacity(variables.len());
            let mut kinds = Vec::with_capacity(variables.len());
            for variable in variables {
                names.push(variable.string("name").to_owned());
                // TRANSFORMS variable, same armature, local or raw
                // transform space. The axial component is a signed angle,
                // not the Y/X/Z component of an Euler decomposition.
                if variable.int("type") == 3
                    && let Some(target) = variable.field("targets").and_then(|v| v.at(0))
                    && target.ptr("id") == owner.old()
                    && target.int("flag") & 4 != 0
                    && (8..=10).contains(&target.int("rotation_mode"))
                    && target.int("transChan") == target.int("rotation_mode") - 5
                    && !target.string("pchan_name").is_empty()
                {
                    twists.push(Twist {
                        channel: drivers.len(),
                        variable: vars.len(),
                        bone: target.string("pchan_name").to_owned(),
                        axis: (target.int("rotation_mode") - 8) as usize,
                        constrained_space: target.int("flag") & 8 != 0,
                    });
                }
                let mut animated = Vec::new();
                let mut indexed_guard = None;
                let value = match read_variable(
                    variable,
                    owner,
                    frame,
                    &mut budget,
                    &mut animated,
                    &mut indexed_guard,
                    visited,
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        fail(&error);
                        guards.truncate(guard_start);
                        twists.truncate(twist_start);
                        continue 'channel;
                    }
                };
                guards.extend(animated.into_iter().map(|path| ((path, 0), value as f32)));
                if let Some((gpath, gidx)) = indexed_guard {
                    guards.push(((gpath, gidx), value as f32));
                }
                vars.push(value);
                kinds.push(variable_kind(variable, &mut budget));
            }
            let kind = match i32::try_from(driver.int("type")).unwrap_or(-1) {
                0 => DriverKind::Average,
                1 => DriverKind::Python,
                2 => DriverKind::Sum,
                3 => DriverKind::Min,
                4 => DriverKind::Max,
                _ => DriverKind::Stored(driver.float("curval")),
            };
            let mut syntax_error = None;
            let mut self_vals = Vec::new();
            let expression = if matches!(kind, DriverKind::Python) && !text.is_empty() {
                let use_self = driver.int("flag") & DRIVER_FLAG_USE_SELF != 0;
                match CompiledExpr::compile_blender(text, &names, use_self) {
                    Ok(expr) => {
                        let prefix = self_owner_prefix(&path);
                        let resolved: Option<Vec<_>> = expr.self_paths().iter().map(|relative| {
                            resolve_self_prop(owner, &join_self_path(prefix, relative), frame, &mut budget, visited)
                        }).collect();
                        let Some(resolved) = resolved else {
                            fail(&"unresolved self RNA property");
                            guards.truncate(guard_start);
                            twists.truncate(twist_start);
                            continue;
                        };
                        self_vals = resolved;
                        Some(expr)
                    }
                    Err(CompileError::Syntax(error)) => {
                        syntax_error = Some(error);
                        None
                    }
                    Err(CompileError::RequiresPython(reason)) => {
                        // The saved ChannelDriver value is already the result of
                        // the driver; neither execute Python nor re-map it.
                        failed.push(DriverFailure {
                            path: path.clone(),
                            index,
                            warning: format!("{}: {reason}; using stored value", diagnostic()),
                            value: Some(driver.float("curval")).filter(|value| value.is_finite()),
                        });
                        guards.truncate(guard_start);
                        twists.truncate(twist_start);
                        continue;
                    }
                }
            } else {
                None
            };
            let Some(remap) = ba_blend::rig::driver_curve(curve) else {
                fail(&"invalid driver remapping curve");
                guards.truncate(guard_start);
                twists.truncate(twist_start);
                continue;
            };
            let diagnostic = Some(diagnostic());
            drivers.push(Driver {
                remap,
                path,
                index,
                kind,
                vars,
                kinds,
                expr: expression,
                self_vals,
                diagnostic,
                source: Some((driver.old(), signature)),
                syntax_error,
                guards: guard_start..guards.len(),
            });
        }
        // A driver targeting another driven bone needs a full dependency
        // schedule. Never substitute a stale action value for that result.
        let driven: HashSet<String> = drivers
            .iter()
            .filter_map(|d| {
                crate::binding::parse_named(&d.path, "pose.bones")
                    .ok()
                    .flatten()
                    .map(|(name, _)| name)
            })
            .collect();
        twists.retain(|t| !driven.contains(&t.bone));
        Ok(Self { drivers, failed, twists, guards, cached: Mutex::default() })
    }

    /// Evaluate all driver channels for `frame` and write them into `values`.
    pub fn evaluate(&self, frame: f32, values: &mut Values) -> anyhow::Result<()> {
        self.evaluate_with_pose(frame, values, None)
    }

    /// Sample driver channels independently. Blender errors write zero through
    /// the F-Curve; expressions that require Python stay at their last sample.
    pub fn evaluate_reported(
        &self,
        frame: f32,
        action: &Values,
        previous: Option<&Values>,
    ) -> DriverSamples {
        let mut sampled = DriverSamples::default();
        self.sample(frame, action, None, None, |path, index, value, warning, fault| {
            let key = (path.to_owned(), index);
            if let Some(warning) = warning {
                sampled.warnings.push(warning.to_owned());
                if value.is_some() {
                    sampled.failed_channels.push(key.clone());
                }
            }
            if let Some(value) = value.or_else(|| previous?.get(&key).copied()) {
                sampled.values.insert(key, value);
            }
            if let Some((driver, fault)) = fault {
                sampled.faults.insert(driver, fault);
            }
        });
        sampled
    }

    pub(crate) fn needs_pose(&self) -> bool {
        !self.twists.is_empty()
    }

    /// Whether evaluation has to see every animated channel of the owner.
    pub(crate) fn reads_animation(&self) -> bool {
        !self.guards.is_empty()
    }

    pub(crate) fn evaluate_with_pose(
        &self,
        frame: f32,
        values: &mut Values,
        pose: Option<(&crate::pose::PosePlan, &[crate::armature::Transform])>,
    ) -> anyhow::Result<()> {
        let mut sampled = Vec::new();
        let mut cached = self.cached.try_lock().ok();
        if let Some(rows) = &mut cached { rows.resize_with(self.drivers.len(), || None); }
        let rows = cached.as_mut().map(|rows| rows.as_mut_slice());
        self.sample(frame, values, pose, rows, |path, index, value, warning, _| {
            if let Some(value) = value {
                sampled.push(((path.to_owned(), index), value));
            }
            if let Some(warning) = warning {
                eprintln!("warning: {warning}");
            }
        });
        values.extend(sampled);
        Ok(())
    }

    fn sample(
        &self,
        frame: f32,
        action: &Values,
        pose: Option<(&crate::pose::PosePlan, &[crate::armature::Transform])>,
        mut cached: Option<&mut [Option<DriverSample>]>,
        mut report: impl FnMut(&str, i32, Option<f32>, Option<&str>, Option<(u64, DriverFault)>),
    ) {
        for failure in &self.failed {
            report(&failure.path, failure.index, failure.value, Some(&failure.warning), None);
        }
        let mut targets = self.twists.iter().peekable();
        'channel: for (index, driver) in self.drivers.iter().enumerate() {
            let mut fail = |reason: &str| {
                let warning = driver.diagnostic.as_ref().map(|label| format!("{label}: {reason}"));
                report(&driver.path, driver.index, None, warning.as_deref(), None);
            };
            let mut vars = std::borrow::Cow::Borrowed(driver.vars.as_slice());
            while let Some(t) = targets.next_if(|t| t.channel == index) {
                if let Some((plan, local)) = pose
                    && let Some(&i) = plan.names().get(&t.bone)
                    && (!t.constrained_space || plan.unconstrained(i))
                {
                    let transform = local[i];
                    let angles = transform.matrix().and_then(|matrix| crate::constraints::driver_rotation_channels(
                        matrix, transform.rotation_mode, 8 + t.axis as i32,
                    ));
                    match angles {
                        Ok(angles) => vars.to_mut()[t.variable] = f64::from(angles[t.axis]),
                        Err(error) => {
                            fail(&error.to_string());
                            while targets.next_if(|t| t.channel == index).is_some() {}
                            continue 'channel;
                        }
                    }
                }
            }
            if let Some((key, _)) = self.guards[driver.guards.clone()].iter().find(|(key, read)| {
                action.get(key).is_some_and(|value| (*value - *read).abs() > 1e-4 * read.abs().max(1.0))
            }) {
                fail(&format!("variable reads the animated pose bone property {}", key.0));
                continue;
            }
            let cache = cached.as_deref_mut().map(|rows| &mut rows[index]);
            let frame_key = driver.expr.as_ref().is_some_and(CompiledExpr::reads_frame).then_some(frame);
            if let Some(Some(last)) = cache.as_deref()
                && last.frame.map(f32::to_bits) == frame_key.map(f32::to_bits)
                && last.variables.len() == vars.len()
                && last.variables.iter().zip(vars.iter()).all(|(a, b)| a.to_bits() == b.to_bits())
            {
                report(&driver.path, driver.index, Some(last.value), None, None);
                continue;
            }
            let (input, reason) = match (driver.syntax_error.as_deref(), driver.evaluate(frame, &vars)) {
                (Some(reason), _) => (0.0, Some(reason)),
                (None, Ok(value)) if value.is_finite() => (value, None),
                (None, Ok(_)) | (None, Err(EvalError::Math)) => (0.0, Some("division by zero or math domain error")),
                (None, Err(EvalError::Type | EvalError::Index)) => (0.0, Some("invalid expression value or index")),
                (None, Err(EvalError::Limit)) => {
                    fail("expression exceeds evaluator limits");
                    continue;
                }
            };
            let seed = if driver.remap.modifiers.iter().any(|m| {
                m.flag & (1 << 4) != 0 && !(m.range[0] <= input && input <= m.range[1])
            }) { 0.0 } else { input };
            match crate::fcurve::evaluate_seeded(&driver.remap, input, seed) {
                Ok(value) if value.is_finite() => {
                    if reason.is_none() && let Some(cache) = cache {
                        let result = cache.get_or_insert_with(|| DriverSample {
                            frame: frame_key, variables: Vec::new(), value,
                        });
                        result.frame = frame_key;
                        result.variables.clear();
                        result.variables.extend_from_slice(&vars);
                        result.value = value;
                    }
                    let warning = reason.and_then(|reason| driver.diagnostic.as_ref().map(|label| format!("{label}: {reason}")));
                    let fault = driver.source.zip(warning.as_ref()).map(|((id, signature), warning)| {
                        (id, DriverFault { signature, value, warning: warning.clone() })
                    });
                    report(&driver.path, driver.index, Some(value), warning.as_deref(), fault);
                }
                _ => {
                    fail("invalid F-curve remap");
                }
            }
        }
    }
}

impl Driver {
    fn evaluate(&self, frame: f32, vars: &[f64]) -> Result<f32, EvalError> {
        let value = match self.kind {
            DriverKind::Python => match &self.expr {
                Some(expr) => {
                    expr.eval_typed(f64::from(frame), vars, &self.kinds, &self.self_vals)? as f32
                }
                None => 0.0,
            },
            DriverKind::Average => mode_sum(vars, true),
            DriverKind::Sum => mode_sum(vars, false),
            DriverKind::Min => mode_min_max(vars, false),
            DriverKind::Max => mode_min_max(vars, true),
            DriverKind::Stored(value) => value,
        };
        Ok(value)
    }
}

fn self_owner_prefix(driven_path: &str) -> &str {
    let bytes = driven_path.as_bytes();
    let mut in_quote: Option<u8> = None;
    let mut escaped = false;
    let mut last_dot = None;
    let mut last_bracket = None;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                in_quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => in_quote = Some(b),
            b'.' => last_dot = Some(i),
            b'[' => last_bracket = Some(i),
            _ => {}
        }
    }
    if driven_path.ends_with(']')
        && let Some(lb) = last_bracket
        && last_dot.is_none_or(|d| lb > d)
    {
        return &driven_path[..lb];
    }
    match last_dot {
        Some(d) => &driven_path[..d],
        None => "",
    }
}

fn join_self_path(prefix: &str, rel: &str) -> String {
    if prefix.is_empty() {
        rel.to_owned()
    } else if rel.starts_with('[') {
        format!("{prefix}{rel}")
    } else {
        format!("{prefix}.{rel}")
    }
}

fn resolve_self_prop(
    owner: Value<'_>,
    full_path: &str,
    frame: Option<f32>,
    budget: &mut Budget,
    visited: &mut Dependencies<'_>,
) -> Option<Val> {
    if full_path == "name" {
        return Some(Val::Text(Arc::from(owner.id_name())));
    }
    if owner.ty() == "Object" && full_path.starts_with("matrix_world.translation") {
        let (path, component) = split_trailing_component(full_path);
        if path == "matrix_world.translation" {
            let frame = frame.or_else(|| {
                active_scene_of(owner.file())
                    .map(|scene| scene.int("r.cfra") as f32 + scene.float("r.subframe"))
            })?;
            let matrix = object_world_matrix_at(owner, frame, visited, &mut HashSet::new())?;
            let translation = matrix.w_axis.truncate().to_array();
            return match component {
                Some(index) => translation.get(index as usize).map(|&v| Val::float(f64::from(v))),
                None => Some(Val::Seq(
                    translation.into_iter().map(|v| Val::float(f64::from(v))).collect(),
                    false,
                )),
            };
        }
    }
    if let Some(segments) = parse_rna_path(full_path)
        && pose_bone_property(&segments).is_some()
    {
        budget.pose_properties(owner).ok()?;
    }
    if let Ok(CustomProperty::Record(prop)) = resolve_custom_property_raw(owner, full_path, budget) {
        match prop_type(prop) {
            IDP_STRING if prop.int("subtype") == 0 => {
                let bytes = prop.data("data.pointer")?.get(..array_len(prop).ok()?)?;
                let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
                if bytes.len() > MAX_VALUE_LEN {
                    return None;
                }
                return Some(Val::Text(Arc::from(std::str::from_utf8(bytes).ok()?)));
            }
            IDP_ARRAY => {
                let count = array_len(prop).ok()?;
                if count > MAX_VALUE_LEN {
                    return None;
                }
                let kind = idp_kind(i32::try_from(prop.int("subtype")).unwrap_or(-1));
                let items = (0..count).map(|i| scalar_array_element(prop, i).ok()?.map(|v| Val::Num(v, kind)))
                    .collect::<Option<Vec<_>>>()?;
                return Some(Val::Seq(items, false));
            }
            _ => {}
        }
    }
    let number = if let Some(frame) = frame {
        resolve_single_prop_at(owner, full_path, frame, budget, visited)
    } else if let Ok(PropValue::Number(value)) = resolve_custom_property(owner, full_path, budget) {
        Some(value)
    } else {
        resolve_builtin_rna(owner, full_path).map(|(value, _)| value)
            .or_else(|| resolve_static_rna(owner, full_path))
    };
    let number = number?;
    Some(Val::Num(number, property_kind(owner, full_path, budget)))
}

fn idp_kind(idp_type: i32) -> NumKind {
    match idp_type {
        IDP_INT => NumKind::Int,
        IDP_BOOLEAN => NumKind::Bool,
        _ => NumKind::Float,
    }
}

/// `int` and `bool` properties stay integers and booleans in Python;
/// anything unrecognised is a `float`.
fn property_kind(id: Value<'_>, path: &str, budget: &mut Budget) -> NumKind {
    if id.ty() == "Object"
        && let Some(data) = id.follow("data")
        && let Some(rest) = path
            .strip_prefix("data.")
            .or_else(|| path.strip_prefix("data").filter(|rest| rest.starts_with('[')))
    {
        return property_kind(data, rest, budget);
    }
    if id.ty() == "ViewLayer"
        && let Some(segments) = parse_rna_path(path)
        && let [PathSegment::Key(key)] = segments.as_slice()
    {
        return id.follow("id_properties")
            .and_then(|group| find_group_child(group, key))
            .map_or(NumKind::Float, |prop| idp_kind(prop_type(prop)));
    }
    match resolve_custom_property_raw(id, path, budget) {
        Ok(CustomProperty::Record(prop)) => idp_kind(prop_type(prop)),
        Ok(CustomProperty::Fixed(_)) => {
            // An array item has the array's element type.
            let (base, _) = split_trailing_component(path);
            match resolve_custom_property_raw(id, base, budget) {
                Ok(CustomProperty::Record(array)) => {
                    idp_kind(i32::try_from(array.int("subtype")).unwrap_or(-1))
                }
                _ => NumKind::Float,
            }
        }
        Err(()) => match path.rsplit('.').next().unwrap_or(path) {
            "pass_index" | "levels" | "render_levels" | "segments" | "samples" | "frame_start" | "frame_end"
            | "frame_current" | "frame_step" | "fps" | "resolution_x" | "resolution_y" | "resolution_percentage"
            | "chain_count" | "iterations" => NumKind::Int,
            "mute" | "enabled" | "use" => NumKind::Bool,
            name if name.starts_with("use_") || name.starts_with("show_") || name.starts_with("hide_") => {
                NumKind::Bool
            }
            _ => NumKind::Float,
        },
    }
}

/// The Python type a single-property or context variable has in a driver.
fn variable_kind(variable: Value<'_>, budget: &mut Budget) -> NumKind {
    let Some(target) = variable.field("targets").and_then(|targets| targets.at(0)) else {
        return NumKind::Float;
    };
    let id = match variable.int("type") {
        0 => target.follow("id"),
        4 => {
            let file = variable.file();
            active_scene_of(file).and_then(|scene| match target.int("context_property") {
                0 => Some(scene),
                1 => active_view_layer_of(file, scene),
                _ => None,
            })
        }
        _ => None,
    };
    id.map_or(NumKind::Float, |id| {
        property_kind(id, &field_string(target, &["rna_path", "rna_path_ptr"]), budget)
    })
}
fn read_sdna_scalar(owner: Value<'_>, field_name: &str, idx: usize) -> Option<f64> {
    let field = owner.field(field_name).and_then(|f| f.at(idx))?;
    match field.ty() {
        "float" if field.bytes().len() == 4 => Some(f64::from(field.float(""))),
        "double" if field.bytes().len() == 8 => {
            let raw: [u8; 8] = field.bytes().try_into().ok()?;
            Some(f64::from_bits(owner.header().endian.u64(raw)))
        }
        "int" | "short" | "char" | "uchar" | "ushort" | "uint" | "int8_t" | "uint8_t"
        | "int16_t" | "uint16_t" | "int32_t" | "uint32_t" | "bool" => Some(field.int("") as f64),
        _ => None,
    }
}

fn resolve_constraint_prop(con: Value<'_>, rest: &[PathSegment]) -> Option<f64> {
    match rest {
        [PathSegment::Member(name)] => match name.as_str() {
            "influence" => Some(f64::from(con.float("enforce"))),
            "mute" => Some(if con.int("flag") & CONSTRAINT_OFF != 0 {
                1.0
            } else {
                0.0
            }),
            "enabled" => Some(if con.int("flag") & CONSTRAINT_OFF == 0 {
                1.0
            } else {
                0.0
            }),
            other => con
                .follow("data")
                .and_then(|d| read_sdna_scalar(d, other, 0))
                .or_else(|| read_sdna_scalar(con, other, 0)),
        },
        [PathSegment::Member(name), last] => {
            let idx = match last {
                PathSegment::Index(i) => usize::try_from(*i).ok()?,
                PathSegment::Member(m) => member_index(m, 4)?,
                _ => return None,
            };
            con.follow("data")
                .and_then(|d| read_sdna_scalar(d, name, idx))
                .or_else(|| read_sdna_scalar(con, name, idx))
        }
        _ => None,
    }
}

fn resolve_modifier_prop(md: Value<'_>, rest: &[PathSegment]) -> Option<f64> {
    match rest {
        [PathSegment::Key(key)] => {
            let group = md
                .follow("settings.properties")
                .or_else(|| md.follow("settings_legacy.properties"))
                .or_else(|| md.follow("properties"))?;
            let child = find_group_child(group, key)?;
            property_number(child)
        }
        [PathSegment::Key(key), PathSegment::Index(i)] => {
            let idx = usize::try_from(*i).ok()?;
            let group = md
                .follow("settings.properties")
                .or_else(|| md.follow("settings_legacy.properties"))
                .or_else(|| md.follow("properties"))?;
            let child = find_group_child(group, key)?;
            match resolve_array_member(child, idx).ok()? {
                PropValue::Number(v) => Some(v),
                PropValue::NonNumeric => Some(0.0),
            }
        }
        [PathSegment::Member(name)] => {
            let mode = if md.field("modifier.mode").is_some() {
                md.int("modifier.mode")
            } else {
                md.int("mode")
            };
            match name.as_str() {
                "show_viewport" => {
                    return Some(if mode & MODIFIER_MODE_REALTIME != 0 {
                        1.0
                    } else {
                        0.0
                    });
                }
                "show_render" => {
                    return Some(if mode & MODIFIER_MODE_RENDER != 0 {
                        1.0
                    } else {
                        0.0
                    });
                }
                "show_in_editmode" => {
                    return Some(if mode & MODIFIER_MODE_EDITMODE != 0 {
                        1.0
                    } else {
                        0.0
                    });
                }
                _ => {}
            }
            let alias = match name.as_str() {
                "render_levels" => "renderLevels",
                "thickness"
                    if md.field("offset").is_some() && md.ty() == "SolidifyModifierData" =>
                {
                    "offset"
                }
                "offset" if md.ty() == "SolidifyModifierData" => "offset_fac",
                "width" if md.ty() == "BevelModifierData" => "value",
                "segments" if md.ty() == "BevelModifierData" => "res",
                "angle_limit" if md.ty() == "BevelModifierData" => "bevel_angle",
                "ratio" if md.ty() == "DecimateModifierData" => "percent",
                "mid_level" if md.ty() == "DisplaceModifierData" => "midlevel",
                other => other,
            };
            read_sdna_scalar(md, alias, 0).or_else(|| read_sdna_scalar(md, name, 0))
        }
        [PathSegment::Member(name), last] => {
            let idx = match last {
                PathSegment::Index(i) => usize::try_from(*i).ok()?,
                PathSegment::Member(m) => member_index(m, 4)?,
                _ => return None,
            };
            read_sdna_scalar(md, name, idx)
        }
        _ => None,
    }
}

fn resolve_key_block_prop(
    key: Value<'_>,
    selector: &PathSegment,
    rest: &[PathSegment],
) -> Option<f64> {
    let blocks = list_values(key, "block").ok()?;
    let kb = match selector {
        PathSegment::Key(name) => blocks.into_iter().find(|b| b.string("name") == name)?,
        PathSegment::Index(i) => blocks.into_iter().nth(usize::try_from(*i).ok()?)?,
        _ => return None,
    };
    match rest {
        [PathSegment::Member(name)] => match name.as_str() {
            "value" => Some(f64::from(kb.float("curval"))),
            "slider_min" => Some(f64::from(kb.float("slidermin"))),
            "slider_max" => Some(f64::from(kb.float("slidermax"))),
            "mute" => Some(if kb.int("flag") & KEYBLOCK_MUTE != 0 {
                1.0
            } else {
                0.0
            }),
            other => read_sdna_scalar(kb, other, 0),
        },
        _ => None,
    }
}

fn resolve_view_layer_prop(vl: Value<'_>, path: &str) -> Option<f64> {
    let segments = parse_rna_path(path)?;
    match segments.as_slice() {
        [PathSegment::Key(key)] => {
            let group = vl.follow("id_properties")?;
            let child = find_group_child(group, key)?;
            property_number(child)
        }
        [PathSegment::Member(name)] => match name.as_str() {
            "use" => Some(if vl.int("flag") & VIEW_LAYER_RENDER != 0 {
                1.0
            } else {
                0.0
            }),
            "samples" => read_sdna_scalar(vl, "samples", 0),
            "pass_alpha_threshold" => read_sdna_scalar(vl, "passalpha", 0)
                .or_else(|| read_sdna_scalar(vl, "pass_alpha_threshold", 0)),
            other => read_sdna_scalar(vl, other, 0),
        },
        _ => None,
    }
}

fn active_scene_of<'a>(file: &'a ba_blend::Blend<'a>) -> Option<Value<'a>> {
    file.ids("GLOB")
        .next()
        .and_then(|g| g.follow("curscene"))
        .filter(|s| s.ty() == "Scene")
        .or_else(|| file.ids("SC").next())
}

fn active_view_layer_of<'a>(
    file: &'a ba_blend::Blend<'a>,
    scene: Value<'a>,
) -> Option<Value<'a>> {
    let layers = list_values(scene, "view_layers").ok()?;
    if let Some(wm) = file.ids("WM").next()
        && let Ok(windows) = list_values(wm, "windows")
    {
        for win in windows {
            let name = win.string("view_layer_name");
            if !name.is_empty()
                && let Some(vl) = layers.iter().find(|l| l.string("name") == name)
            {
                return Some(*vl);
            }
        }
    }
    layers.into_iter().next()
}

fn resolve_static_rna(id: Value<'_>, path: &str) -> Option<f64> {
    let segments = parse_rna_path(path)?;
    match segments.as_slice() {
        [PathSegment::Member(m), sel, rest @ ..] if m == "key_blocks" && id.ty() == "Key" => {
            return resolve_key_block_prop(id, sel, rest);
        }
        [PathSegment::Member(m), PathSegment::Key(name), rest @ ..]
            if m == "modifiers" && id.ty() == "Object" =>
        {
            let md = id.list("modifiers").find(|m| {
                let n = if m.field("modifier.name").is_some() {
                    m.string("modifier.name")
                } else {
                    m.string("name")
                };
                n == name
            })?;
            return resolve_modifier_prop(md, rest);
        }
        [PathSegment::Member(m), PathSegment::Key(name), rest @ ..]
            if m == "constraints" && id.ty() == "Object" =>
        {
            let con = list_values(id, "constraints")
                .ok()?
                .into_iter()
                .find(|c| c.string("name") == name)?;
            return resolve_constraint_prop(con, rest);
        }
        [
            PathSegment::Member(pose_m),
            PathSegment::Member(bones_m),
            PathSegment::Key(bone_name),
            PathSegment::Member(con_m),
            PathSegment::Key(con_name),
            rest @ ..,
        ] if pose_m == "pose" && bones_m == "bones" && con_m == "constraints" => {
            let pose = id.follow("pose")?;
            let chan = list_values(pose, "chanbase")
                .ok()?
                .into_iter()
                .find(|c| c.string("name") == bone_name)?;
            let con = list_values(chan, "constraints")
                .ok()?
                .into_iter()
                .find(|c| c.string("name") == con_name)?;
            return resolve_constraint_prop(con, rest);
        }
        [
            PathSegment::Member(pose_m),
            PathSegment::Member(bones_m),
            PathSegment::Key(bone_name),
            PathSegment::Member(field),
        ] if pose_m == "pose" && bones_m == "bones" => {
            let pose = id.follow("pose")?;
            let chan = list_values(pose, "chanbase")
                .ok()?
                .into_iter()
                .find(|c| c.string("name") == bone_name)?;
            if field == "rotation_mode" {
                return Some(chan.int("rotmode") as f64);
            }
            return read_sdna_scalar(chan, field, 0);
        }
        [PathSegment::Member(m), PathSegment::Key(name), ..]
            if m == "view_layers" && id.ty() == "Scene" =>
        {
            let vl = list_values(id, "view_layers")
                .ok()?
                .into_iter()
                .find(|l| l.string("name") == name)?;
            let after = path.find(']')? + 1;
            let tail = path[after..].strip_prefix('.').unwrap_or(&path[after..]);
            return resolve_view_layer_prop(vl, tail);
        }
        _ => {}
    }
    let (base_path, comp) = split_trailing_component(path);
    let idx = comp.unwrap_or(0) as usize;
    match (id.ty(), base_path) {
        ("Material", "diffuse_color") => {
            let rgba = [id.float("r"), id.float("g"), id.float("b"), id.float("a")];
            return rgba.get(idx).copied().map(f64::from);
        }
        ("Material", "metallic") if comp.is_none() => return Some(f64::from(id.float("metallic"))),
        ("Material", "roughness") if comp.is_none() => {
            return Some(f64::from(id.float("roughness")));
        }
        ("Material", "specular_intensity") if comp.is_none() => {
            return Some(f64::from(id.float("spec")));
        }
        ("Material", "pass_index") if comp.is_none() => return Some(id.int("index") as f64),
        ("World", "color") => {
            let rgb = [id.float("horr"), id.float("horg"), id.float("horb")];
            return rgb.get(idx).copied().map(f64::from);
        }
        ("Camera", "lens") if comp.is_none() => return Some(f64::from(id.float("lens"))),
        ("Camera", "ortho_scale") if comp.is_none() => {
            return Some(f64::from(id.float("ortho_scale")));
        }
        ("Camera", "clip_start") if comp.is_none() => return Some(f64::from(id.float("clipsta"))),
        ("Camera", "clip_end") if comp.is_none() => return Some(f64::from(id.float("clipend"))),
        ("Camera", "shift_x") if comp.is_none() => return Some(f64::from(id.float("shiftx"))),
        ("Camera", "shift_y") if comp.is_none() => return Some(f64::from(id.float("shifty"))),
        ("Camera", "sensor_width") if comp.is_none() => {
            return Some(f64::from(id.float("sensor_x")));
        }
        ("Camera", "sensor_height") if comp.is_none() => {
            return Some(f64::from(id.float("sensor_y")));
        }
        ("Camera", "dof.focus_distance") if comp.is_none() => {
            return Some(f64::from(id.float("dof.focus_distance")));
        }
        ("Camera", "dof.aperture_fstop") if comp.is_none() => {
            return Some(f64::from(id.float("dof.aperture_fstop")));
        }
        ("Lamp", "energy") if comp.is_none() => {
            let field = if id.field("energy_new").is_some() {
                "energy_new"
            } else {
                "energy"
            };
            return Some(f64::from(id.float(field)));
        }
        ("Lamp", "color") => {
            let rgb = [id.float("r"), id.float("g"), id.float("b")];
            return rgb.get(idx).copied().map(f64::from);
        }
        ("Lamp", "shadow_soft_size") if comp.is_none() => {
            return Some(f64::from(id.float("radius")));
        }
        ("Lamp", "spot_size") if comp.is_none() => return Some(f64::from(id.float("spotsize"))),
        ("Lamp", "spot_blend") if comp.is_none() => return Some(f64::from(id.float("spotblend"))),
        ("Lamp", "size") if comp.is_none() => return Some(f64::from(id.float("area_size"))),
        ("Lamp", "size_y") if comp.is_none() => return Some(f64::from(id.float("area_sizey"))),
        ("Lamp", "angle") if comp.is_none() => return Some(f64::from(id.float("sun_angle"))),
        ("Object", "delta_location") => {
            return id.floats::<3>("dloc").get(idx).copied().map(f64::from);
        }
        ("Object", "delta_rotation_euler") => {
            return id.floats::<3>("drot").get(idx).copied().map(f64::from);
        }
        ("Object", "delta_rotation_quaternion") => {
            return id.floats::<4>("dquat").get(idx).copied().map(f64::from);
        }
        ("Object", "delta_scale") if id.field("dscale").is_some() => {
            return id.floats::<3>("dscale").get(idx).copied().map(f64::from);
        }
        ("Object", "color") if id.field("color").is_some() => {
            return id.floats::<4>("color").get(idx).copied().map(f64::from);
        }
        ("Object", "hide_viewport") if comp.is_none() => {
            return Some(if id.int("visibility_flag") & OB_HIDE_VIEWPORT != 0 {
                1.0
            } else {
                0.0
            });
        }
        ("Object", "hide_render") if comp.is_none() => {
            return Some(if id.int("visibility_flag") & OB_HIDE_RENDER != 0 {
                1.0
            } else {
                0.0
            });
        }
        ("Object", "pass_index") if comp.is_none() => return Some(id.int("index") as f64),
        ("Object", "rotation_mode") if comp.is_none() => return Some(id.int("rotmode") as f64),
        ("Scene", "gravity") => {
            return id
                .floats::<3>("physics_settings.gravity")
                .get(idx)
                .copied()
                .map(f64::from);
        }
        ("Scene", "view_settings.exposure") if comp.is_none() => {
            return Some(f64::from(id.float("view_settings.exposure")));
        }
        ("Scene", "view_settings.gamma") if comp.is_none() => {
            return Some(f64::from(id.float("view_settings.gamma")));
        }
        _ => {}
    }
    read_sdna_scalar(id, base_path, idx)
}

fn field_string(value: Value<'_>, fields: &[&str]) -> String {
    for field in fields {
        if value.field(field).is_some() {
            return value.string(field).to_owned();
        }
    }
    String::new()
}

fn list_first<'a>(owner: Value<'a>, list: &str) -> Option<Value<'a>> {
    let first = format!("{list}.first");
    if owner.field(&first).is_some() {
        if owner.ptr(&first) == 0 {
            return None;
        }
        return owner.follow(&first);
    }
    let first_ = format!("{list}.first_");
    if owner.field(&first_).is_some() && owner.ptr(&first_) != 0 {
        return owner.follow(&first_);
    }
    None
}

fn has_list_field(owner: Value<'_>, list: &str) -> bool {
    let first = format!("{list}.first");
    if owner.field(&first).is_some() {
        return true;
    }
    let first_ = format!("{list}.first_");
    owner.field(&first_).is_some()
}

fn list_values<'a>(owner: Value<'a>, list: &str) -> anyhow::Result<Vec<Value<'a>>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut current = list_first(owner, list);
    while let Some(item) = current {
        if !seen.insert((item.old(), item.offset())) {
            bail!("cyclic list in {list}");
        }
        let next = if item.ptr("next") == 0 {
            None
        } else {
            let link = item.follow("next");
            Some(link.context("invalid list link")?)
        };
        out.push(item);
        current = next;
    }
    Ok(out)
}

#[derive(Default)]
struct Budget {
    /// Pose channel properties per target ID (file and block address).
    poses: HashMap<(usize, u64), Option<PoseProperties>>,
    /// Animated pose bone properties per action, read once and shared by
    /// every ID the action is assigned to.
    actions: HashMap<(usize, u64), ActionCurves>,
}

/// Bone and key of a pose bone custom property.
type Property = (String, String);

/// The pose bone properties the curves of one action write.
#[derive(Default)]
struct ActionCurves {
    /// Paths of the curves on a property itself.
    animated: HashMap<Property, BTreeSet<String>>,
    /// Properties animated below the value.
    unsupported: HashSet<Property>,
}

/// What `pose.bones["bone"]["key"]` paths of one ID resolve through.
#[derive(Default)]
struct PoseProperties {
    /// Address of each pose channel's property group, by bone name.
    groups: HashMap<String, u64>,
    /// The actions of the ID's animation, each once.
    actions: Vec<(usize, u64)>,
    /// Properties a driver of the ID writes.
    unsupported: HashSet<Property>,
}

/// The bone and key of a `pose.bones["bone"]["key"]...` path.
fn pose_bone_property(segments: &[PathSegment]) -> Option<(&str, &str)> {
    match segments {
        [
            PathSegment::Member(pose),
            PathSegment::Member(bones),
            PathSegment::Key(bone),
            PathSegment::Key(key),
            ..,
        ] if pose == "pose" && bones == "bones" => Some((bone, key)),
        _ => None,
    }
}

fn file_key(value: Value<'_>) -> (usize, u64) {
    (std::ptr::from_ref(value.file()) as usize, value.old())
}

impl Budget {
    /// Index the pose channels of `id` once, charging every channel, and
    /// collect the pose bone properties its animation writes. `None` when
    /// the ID has no pose.
    fn pose_properties(&mut self, id: Value<'_>) -> anyhow::Result<Option<&mut PoseProperties>> {
        let key = file_key(id);
        if !self.poses.contains_key(&key) {
            let properties = self.read_pose_properties(id)?;
            self.poses.insert(key, properties);
        }
        Ok(self.poses.get_mut(&key).and_then(Option::as_mut))
    }

    fn read_pose_properties(&mut self, id: Value<'_>) -> anyhow::Result<Option<PoseProperties>> {
        let Some(pose) = id.follow("pose") else {
            return Ok(None);
        };
        let mut properties = PoseProperties::default();
        for channel in list_values(pose, "chanbase")? {
            properties
                .groups
                .entry(channel.string("name").to_owned())
                .or_insert(channel.ptr("prop"));
        }
        let Some(adt) = id.follow("adt") else {
            return Ok(Some(properties));
        };
        // The property a path writes, and whether it is the value itself.
        let written = |path: &str| {
            let segments = parse_rna_path(path)?;
            let (bone, key) = pose_bone_property(&segments)?;
            Some(((bone.to_owned(), key.to_owned()), segments.len() == 4))
        };
        for curve in list_values(adt, "drivers")? {
            let path = field_string(curve, &["rna_path", "rna_path_ptr"]);
            properties
                .unsupported
                .extend(written(&path).map(|(property, _)| property));
        }
        let data = ba_blend::rig::anim_data(adt).context("invalid animation data")?;
        let actions = [data.action, data.temporary_action].into_iter()
            .chain(data.strips().map(|strip| strip.action));
        let mut seen = HashSet::new();
        for old in actions.filter(|&old| old != 0) {
            let source = id
                .file()
                .get(old)
                .context("missing action of a driver target")?;
            if !seen.insert(file_key(source)) {
                continue;
            }
            properties.actions.push(file_key(source));
            if let Entry::Vacant(entry) = self.actions.entry(file_key(source)) {
                let action = ba_blend::rig::action(source)
                    .context("unreadable action of a driver target")?;
                let mut curves = ActionCurves::default();
                for curve in action.all_fcurves() {
                    let Some((property, value)) = written(curve.path()) else {
                        continue;
                    };
                    if value && curve.array_index == 0 {
                        let paths = curves.animated.entry(property).or_default();
                        paths.insert(curve.path().to_owned());
                    } else {
                        curves.unsupported.insert(property);
                    }
                }
                entry.insert(curves);
            }
        }
        Ok(Some(properties))
    }

    /// Whether something animates `property` of the ID behind `id` that
    /// cannot be followed, and the action curves on the property itself.
    fn animation<'a>(
        &'a self,
        id: (usize, u64),
        property: &'a Property,
    ) -> (bool, impl Iterator<Item = &'a String>) {
        let properties = self.poses.get(&id).and_then(Option::as_ref);
        let actions = properties.map_or(&[][..], |p| &p.actions);
        let curves = || actions.iter().filter_map(|key| self.actions.get(key));
        let unsupported = properties.is_some_and(|p| p.unsupported.contains(property))
            || curves().any(|c| c.unsupported.contains(property));
        let paths = curves().filter_map(move |c| c.animated.get(property));
        (unsupported, paths.flatten())
    }
}

fn prop_type(prop: Value<'_>) -> i32 {
    i32::try_from(prop.int("type")).unwrap_or(-1)
}

fn property_number(prop: Value<'_>) -> Option<f64> {
    if prop.ty() != "IDProperty" {
        return None;
    }
    match prop_type(prop) {
        IDP_INT => Some((prop.int("data.val") as i32 as f32) as f64),
        IDP_FLOAT => Some(prop.float("data.val") as f64),
        IDP_DOUBLE => scalar_double(prop).map(|value| (value as f32) as f64),
        IDP_BOOLEAN => Some(if prop.int("data.val") != 0 { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn scalar_double(prop: Value<'_>) -> Option<f64> {
    let data = prop.field("data")?;
    let val = data.field("val")?;
    let offset = val.offset().checked_sub(data.offset())?;
    let bytes = data.bytes().get(offset..offset + 8)?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(bytes);
    Some(f64::from_bits(prop.header().endian.u64(raw)))
}

fn array_len(prop: Value<'_>) -> Result<usize, ()> {
    let len = prop.int("len");
    if len < 0 {
        return Err(());
    }
    let len = usize::try_from(len).map_err(|_| ())?;
    Ok(len)
}

fn pointer_at(bytes: &[u8], index: usize, pointer_size: usize, endian: Endian) -> Option<u64> {
    let start = index.checked_mul(pointer_size)?;
    let chunk = bytes.get(start..start + pointer_size)?;
    match pointer_size {
        4 => Some(endian.u32(chunk.try_into().ok()?) as u64),
        _ => Some(endian.u64(chunk.try_into().ok()?)),
    }
}

fn scalar_array_element(prop: Value<'_>, index: usize) -> Result<Option<f64>, ()> {
    let len = array_len(prop)?;
    if index >= len {
        return Err(());
    }
    let subtype = i32::try_from(prop.int("subtype")).unwrap_or(-1);
    let element_size = match subtype {
        IDP_INT | IDP_FLOAT => 4,
        IDP_DOUBLE => 8,
        IDP_BOOLEAN => 1,
        _ => return Ok(None),
    };
    let data = prop.data("data.pointer").ok_or(())?;
    let start = index.checked_mul(element_size).ok_or(())?;
    let bytes = data.get(start..start + element_size).ok_or(())?;
    let endian = prop.header().endian;
    let value = match subtype {
        IDP_INT => {
            let raw: [u8; 4] = bytes.try_into().map_err(|_| ())?;
            ((endian.u32(raw) as i32) as f32) as f64
        }
        IDP_FLOAT => {
            let raw: [u8; 4] = bytes.try_into().map_err(|_| ())?;
            endian.f32(raw) as f64
        }
        IDP_DOUBLE => {
            let raw: [u8; 8] = bytes.try_into().map_err(|_| ())?;
            let value = f64::from_bits(endian.u64(raw));
            (value as f32) as f64
        }
        IDP_BOOLEAN => {
            if bytes[0] != 0 {
                1.0
            } else {
                0.0
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

fn id_array_group_item<'a>(prop: Value<'a>, index: usize) -> Result<Option<Value<'a>>, ()> {
    let len = array_len(prop)?;
    if index >= len {
        return Err(());
    }
    let bytes = prop.data("data.pointer").ok_or(())?;
    let old = pointer_at(
        bytes,
        index,
        prop.header().pointer_size,
        prop.header().endian,
    )
    .ok_or(())?;
    if old == 0 {
        return Ok(None);
    }
    prop.get(old)
        .filter(|child| child.ty() == "IDProperty")
        .map(Some)
        .ok_or(())
}

fn idparray_item<'a>(prop: Value<'a>, index: usize) -> Result<Option<Value<'a>>, ()> {
    let len = array_len(prop)?;
    if index >= len {
        return Err(());
    }
    prop.array("data.pointer")
        .nth(index)
        .filter(|child| child.ty() == "IDProperty")
        .map(Some)
        .ok_or(())
}

fn packed_group_child<'a>(group: Value<'a>, name: &str) -> Option<Value<'a>> {
    let declared = group.int("len");
    if declared > 0
        && let Some(bytes) = group
            .ptr("data.pointer")
            .checked_add(0)
            .filter(|&p| p != 0)
            .and_then(|_| group.data("data.pointer"))
    {
        let pointer_size = group.header().pointer_size;
        let available = bytes.len() / pointer_size;
        let requested = usize::try_from(declared).unwrap_or(usize::MAX);
        let count = requested.min(available);
        for index in 0..count {
            let Some(old) = pointer_at(bytes, index, pointer_size, group.header().endian) else {
                break;
            };
            if old == 0 {
                continue;
            }
            if let Some(child) = group.get(old)
                && child.ty() == "IDProperty"
                && child.string("name") == name
            {
                return Some(child);
            }
        }
    }
    let limit = if declared > 0 {
        usize::try_from(declared).unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    group
        .array("data.pointer")
        .take(limit)
        .find(|child| child.ty() == "IDProperty" && child.string("name") == name)
}

fn find_group_child<'a>(group: Value<'a>, name: &str) -> Option<Value<'a>> {
    if group.ty() != "IDProperty" || prop_type(group) != IDP_GROUP {
        return None;
    }
    if has_list_field(group, "data.group") {
        if let Some(mut child) = list_first(group, "data.group") {
            let mut seen = HashSet::new();
            loop {
                if !seen.insert((child.old(), child.offset())) {
                    return None;
                }
                if child.ty() == "IDProperty" && child.string("name") == name {
                    return Some(child);
                }
                if child.ptr("next") == 0 {
                    break;
                }
                child = match child.follow("next") {
                    Some(next) => next,
                    None => break,
                };
            }
            return None;
        }
        if group.int("len") <= 0 {
            return None;
        }
    }
    packed_group_child(group, name)
}

#[derive(Clone, Debug, PartialEq)]
enum PathSegment {
    Key(String),
    Index(i64),
    Member(String),
}

fn unescape_key(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' && index + 1 < bytes.len() {
            let mapped = match bytes[index + 1] {
                b'"' => Some(b'"'),
                b'\\' => Some(b'\\'),
                b't' => Some(b'\t'),
                b'n' => Some(b'\n'),
                b'r' => Some(b'\r'),
                b'a' => Some(0x07),
                b'b' => Some(0x08),
                b'f' => Some(0x0c),
                _ => None,
            };
            if let Some(value) = mapped {
                out.push(value);
                index += 2;
                continue;
            }
        }
        out.push(byte);
        index += 1;
    }
    String::from_utf8(out)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

fn parse_atoi_i64(text: &str) -> i64 {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
    {
        index += 1;
    }
    let mut negative = false;
    if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
        negative = bytes[index] == b'-';
        index += 1;
    }
    let mut value = 0i64;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        let digit = i64::from(bytes[index] - b'0');
        value = value.saturating_mul(10).saturating_add(digit);
        index += 1;
    }
    if negative {
        value.saturating_neg()
    } else {
        value
    }
}

fn parse_rna_path(path: &str) -> Option<Vec<PathSegment>> {
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < bytes.len() {
        if bytes[pos] == b'[' {
            pos += 1;
            if pos >= bytes.len() {
                return None;
            }
            if bytes[pos] == b'"' || bytes[pos] == b'\'' {
                let quote = bytes[pos];
                pos += 1;
                let start = pos;
                let mut escaped = false;
                let mut end = None;
                while pos < bytes.len() {
                    let byte = bytes[pos];
                    if escaped {
                        escaped = false;
                        pos += 1;
                    } else if byte == b'\\' {
                        escaped = true;
                        pos += 1;
                    } else if byte == quote {
                        end = Some(pos);
                        pos += 1;
                        break;
                    } else {
                        pos += 1;
                    }
                }
                let end = end?;
                if pos >= bytes.len() || bytes[pos] != b']' {
                    return None;
                }
                pos += 1;
                let key = unescape_key(&bytes[start..end]);
                out.push(PathSegment::Key(key));
            } else {
                let start = pos;
                while pos < bytes.len() && bytes[pos] != b']' {
                    pos += 1;
                }
                if pos >= bytes.len() || pos == start {
                    return None;
                }
                let text = std::str::from_utf8(&bytes[start..pos]).ok()?;
                pos += 1;
                let index = parse_atoi_i64(text);
                if index == 0 && text != "0" {
                    return None;
                }
                out.push(PathSegment::Index(index));
            }
            if pos < bytes.len() && bytes[pos] == b'.' {
                pos += 1;
            }
        } else {
            let start = pos;
            while pos < bytes.len() && bytes[pos] != b'.' && bytes[pos] != b'[' {
                pos += 1;
            }
            if pos == start {
                return None;
            }
            let text = std::str::from_utf8(&bytes[start..pos]).ok()?;
            out.push(PathSegment::Member(text.to_owned()));
            if pos < bytes.len() && bytes[pos] == b'.' {
                pos += 1;
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

enum PropValue {
    Number(f64),
    NonNumeric,
}

fn member_index(name: &str, len: usize) -> Option<usize> {
    let bytes = name.as_bytes();
    if bytes.len() != 1 {
        return None;
    }
    let index = match bytes[0] {
        b'x' | b'r' => 0,
        b'y' | b'g' => 1,
        b'z' | b'b' => 2,
        b'w' | b'a' => 3,
        _ => return None,
    };
    (index < len).then_some(index)
}

fn resolve_array_member<'a>(prop: Value<'a>, index: usize) -> Result<PropValue, ()> {
    let kind = prop_type(prop);
    if kind == IDP_IDPARRAY {
        let child = idparray_item(prop, index)?.ok_or(())?;
        if matches!(prop_type(child), IDP_ARRAY | IDP_IDPARRAY) {
            return Err(());
        }
        return Ok(property_number(child)
            .map(PropValue::Number)
            .unwrap_or(PropValue::NonNumeric));
    }
    let subtype = i32::try_from(prop.int("subtype")).unwrap_or(-1);
    if subtype == IDP_GROUP {
        let child = id_array_group_item(prop, index)?.ok_or(())?;
        if matches!(prop_type(child), IDP_ARRAY | IDP_IDPARRAY) {
            return Err(());
        }
        return Ok(property_number(child)
            .map(PropValue::Number)
            .unwrap_or(PropValue::NonNumeric));
    }
    match scalar_array_element(prop, index)? {
        Some(value) => Ok(PropValue::Number(value)),
        None => Ok(PropValue::NonNumeric),
    }
}

enum CustomProperty<'a> {
    Record(Value<'a>),
    Fixed(PropValue),
}

fn resolve_custom_property(id: Value<'_>, path: &str, budget: &mut Budget) -> Result<PropValue, ()> {
    match resolve_custom_property_raw(id, path, budget)? {
        CustomProperty::Fixed(prop) => Ok(prop),
        CustomProperty::Record(prop) if matches!(prop_type(prop), IDP_ARRAY | IDP_IDPARRAY) => Err(()),
        CustomProperty::Record(prop) => Ok(property_number(prop)
            .map(PropValue::Number)
            .unwrap_or(PropValue::NonNumeric)),
    }
}

fn resolve_custom_property_raw<'a>(
    id: Value<'a>,
    path: &str,
    budget: &mut Budget,
) -> Result<CustomProperty<'a>, ()> {
    let segments = parse_rna_path(path).ok_or(())?;
    // `pose.bones["name"]["key"]` reads the pose channel's own property group.
    let (root, skip) = match segments.as_slice() {
        _ if pose_bone_property(&segments).is_some() => {
            let (bone, _) = pose_bone_property(&segments).ok_or(())?;
            let properties = budget.poses.get(&file_key(id)).ok_or(())?;
            let group = *properties.as_ref().ok_or(())?.groups.get(bone).ok_or(())?;
            (id.file().get(group).ok_or(())?, 3)
        }
        [PathSegment::Key(_), ..] => (
            id.follow("id.properties")
                .or_else(|| id.follow("properties"))
                .ok_or(())?,
            0,
        ),
        _ => return Err(()),
    };
    let PathSegment::Key(first) = &segments[skip] else {
        return Err(());
    };
    if prop_type(root) != IDP_GROUP {
        return Err(());
    }
    let mut prop = find_group_child(root, first).ok_or(())?;
    let mut position = skip + 1;
    while position < segments.len() {
        let segment = &segments[position];
        position += 1;
        match segment {
            PathSegment::Key(key) => {
                if prop_type(prop) != IDP_GROUP {
                    return Err(());
                }
                prop = find_group_child(prop, key).ok_or(())?;
            }
            PathSegment::Member(name) => {
                let kind = prop_type(prop);
                if kind == IDP_GROUP {
                    prop = find_group_child(prop, name).ok_or(())?;
                } else if kind == IDP_ARRAY || kind == IDP_IDPARRAY {
                    let len = array_len(prop)?;
                    let index = member_index(name, len).ok_or(())?;
                    if position != segments.len() {
                        return Err(());
                    }
                    return resolve_array_member(prop, index).map(CustomProperty::Fixed);
                } else {
                    return Err(());
                }
            }
            PathSegment::Index(raw) => {
                let index = usize::try_from(*raw).map_err(|_| ())?;
                let kind = prop_type(prop);
                if kind == IDP_ARRAY {
                    let subtype = i32::try_from(prop.int("subtype")).unwrap_or(-1);
                    if subtype == IDP_GROUP {
                        prop = id_array_group_item(prop, index)?.ok_or(())?;
                    } else {
                        if position != segments.len() {
                            return Err(());
                        }
                        return Ok(CustomProperty::Fixed(scalar_array_element(prop, index)?
                            .map(PropValue::Number).unwrap_or(PropValue::NonNumeric)));
                    }
                } else if kind == IDP_IDPARRAY {
                    prop = idparray_item(prop, index)?.ok_or(())?;
                } else {
                    return Err(());
                }
            }
        }
    }
    Ok(CustomProperty::Record(prop))
}

/// The value of a variable as stored in the file. `animated` receives the
/// action channels of `owner` that animate the property it was read from.
fn resolve_builtin_rna(id: Value<'_>, path: &str) -> Option<(f64, Option<(String, i32)>)> {
    let segments = parse_rna_path(path)?;
    let channel_comp = |v: Value<'_>,
                        field: &str,
                        idx: usize,
                        prefix: &str|
     -> Option<(f64, Option<(String, i32)>)> {
        let val = match field {
            "location" => *v.floats::<3>("loc").get(idx)?,
            "rotation_euler" => *v
                .floats::<3>(if prefix.is_empty() { "rot" } else { "eul" })
                .get(idx)?,
            "rotation_quaternion" => *v.floats::<4>("quat").get(idx)?,
            "rotation_axis_angle" => {
                let ax = v.floats::<3>("rotAxis");
                *[v.float("rotAngle"), ax[0], ax[1], ax[2]].get(idx)?
            }
            "scale" => *v.floats::<3>("size").get(idx)?,
            _ => return None,
        };
        let key_path = if prefix.is_empty() {
            field.to_owned()
        } else {
            format!("{prefix}.{field}")
        };
        Some((f64::from(val), Some((key_path, idx as i32))))
    };
    let index_of = |seg: &PathSegment, max: usize| -> Option<usize> {
        match seg {
            PathSegment::Index(i) => usize::try_from(*i).ok().filter(|&k| k < max),
            PathSegment::Member(m) => member_index(m, max),
            _ => None,
        }
    };
    match segments.as_slice() {
        [PathSegment::Member(field), last] if id.ty() == "Object" => {
            let max = if field.starts_with("rotation_q") || field.starts_with("rotation_a") {
                4
            } else {
                3
            };
            let idx = index_of(last, max)?;
            channel_comp(id, field, idx, "")
        }
        [
            PathSegment::Member(pose_m),
            PathSegment::Member(bones_m),
            PathSegment::Key(bone_name),
            PathSegment::Member(field),
            last,
        ] if pose_m == "pose" && bones_m == "bones" => {
            let pose = id.follow("pose")?;
            let chan = list_values(pose, "chanbase")
                .ok()?
                .into_iter()
                .find(|c| c.string("name") == bone_name)?;
            let max = if field.starts_with("rotation_q") || field.starts_with("rotation_a") {
                4
            } else {
                3
            };
            let idx = index_of(last, max)?;
            let escaped = bone_name.replace('\\', "\\\\").replace('"', "\\\"");
            let prefix = format!("pose.bones[\"{escaped}\"]");
            channel_comp(chan, field, idx, &prefix)
        }
        _ => None,
    }
}

fn sample_datablock_at(target: Value<'_>, frame: f32, visited: &mut Dependencies<'_>) -> Values {
    let mut out = Values::new();
    let file = target.file();
    if let Some(data) = crate::action::anim_data(target)
        && (data.action != 0 || !data.tracks.is_empty())
    {
        let actions: Vec<_> = file.actions().collect();
        let stacks = crate::fmodifier::stacks(file, &actions);
        if let Ok(sampled) =
            crate::action::evaluate_with(&data, &actions, frame, &Values::new(), &stacks)
        {
            out = sampled;
        }
    }
    let key = file_key(target);
    if target
        .follow("adt")
        .is_some_and(|adt| adt.ptr("drivers.first") != 0)
        && visited.visiting.insert(key)
    {
        if let Ok(drivers) = Drivers::read_inner(target, Some(frame), visited) {
            let previous = visited.previous.and_then(|p| p.get(&target.old())).map(Arc::as_ref);
            let driven = drivers.evaluate_reported(frame, &out, previous);
            out.extend(driven.values);
        }
        visited.visiting.remove(&key);
    }
    out
}

fn split_trailing_component(path: &str) -> (&str, Option<i32>) {
    if let Some(open) = path.rfind('[')
        && path.ends_with(']')
    {
        let inner = &path[open + 1..path.len() - 1];
        if let Ok(idx) = inner.parse::<i32>()
            && idx >= 0
        {
            return (&path[..open], Some(idx));
        }
    }
    if let Some((base, tail)) = path.rsplit_once('.')
        && let Some(idx) = member_index(tail, 4)
    {
        return (base, Some(idx as i32));
    }
    (path, None)
}

fn resolve_node_tree_value(
    tree_val: Value<'_>,
    rel_path: &str,
    frame: f32,
    visited: &mut Dependencies<'_>,
) -> Option<f64> {
    let (socket_path, comp) = split_trailing_component(rel_path);
    let (node_name, is_output, selector) =
        crate::binding::parse_node_socket_default_path(socket_path).ok()??;
    let mut tree = ba_blend::material::NodeTree::from_value(tree_val);
    let sampled = sample_datablock_at(tree_val, frame, visited);
    for ((p, idx), &v) in &sampled {
        let _ = crate::binding::apply_node_tree(&mut tree, p, *idx, v);
    }
    let node = tree
        .nodes
        .iter()
        .find(|n| n.name == node_name || n.label == node_name)?;
    let sockets = if is_output {
        &node.outputs
    } else {
        &node.inputs
    };
    let sock = match selector {
        crate::binding::SocketSelector::Index(i) => sockets.get(i)?,
        crate::binding::SocketSelector::Name(ref name) => sockets
            .iter()
            .find(|s| s.identifier == *name)
            .or_else(|| sockets.iter().find(|s| s.name == *name))?,
    };
    let idx = comp.unwrap_or(0) as usize;
    match &sock.default {
        ba_blend::material::SocketValue::Float(v) if comp.unwrap_or(0) == 0 => Some(f64::from(*v)),
        ba_blend::material::SocketValue::Int(v) if comp.unwrap_or(0) == 0 => Some(f64::from(*v)),
        ba_blend::material::SocketValue::Menu(v) if comp.unwrap_or(0) == 0 => Some(f64::from(*v)),
        ba_blend::material::SocketValue::Bool(v) if comp.unwrap_or(0) == 0 => {
            Some(if *v { 1.0 } else { 0.0 })
        }
        ba_blend::material::SocketValue::Color(c) => c.get(idx).copied().map(f64::from),
        ba_blend::material::SocketValue::Vector(v) if idx < 3 => v.get(idx).copied().map(f64::from),
        _ => None,
    }
}

fn object_local_transform_at(
    ob: Value<'_>,
    frame: f32,
    visited: &mut Dependencies<'_>,
) -> Option<(crate::armature::Transform, glam::Mat4)> {
    let [w, x, y, z] = ob.floats::<4>("quat");
    let mut t = crate::armature::Transform {
        location: ob.floats::<3>("loc").into(),
        rotation_mode: ob.int("rotmode") as i32,
        rotation_euler: ob.floats::<3>("rot").into(),
        rotation_quaternion: glam::Quat::from_xyzw(x, y, z, w),
        axis: ob.floats::<3>("rotAxis").into(),
        angle: ob.float("rotAngle"),
        scale: ob.floats::<3>("size").into(),
    };
    let sampled = sample_datablock_at(ob, frame, visited);
    for ((name, index), &v) in &sampled {
        let _ = crate::binding::apply_transform(&mut t, name, *index, v);
    }
    let [dw, dx, dy, dz] = ob.floats::<4>("dquat");
    let delta = crate::armature::Transform {
        rotation_mode: t.rotation_mode,
        rotation_euler: ob.floats::<3>("drot").into(),
        rotation_quaternion: glam::Quat::from_xyzw(dx, dy, dz, dw),
        axis: ob.floats::<3>("drotAxis").into(),
        angle: ob.float("drotAngle"),
        ..crate::armature::Transform::default()
    };
    let mut full = t;
    full.location += glam::Vec3::from(ob.floats::<3>("dloc"));
    if ob.field("dscale").is_some() {
        full.scale *= glam::Vec3::from(ob.floats::<3>("dscale"));
    }
    let m = full.matrix().ok()?;
    let dm = delta.matrix().ok()?;
    let local = glam::Mat4 {
        w_axis: m.w_axis,
        ..dm * m
    };
    Some((t, local))
}

fn object_world_matrix_at(
    ob: Value<'_>,
    frame: f32,
    visited: &mut Dependencies<'_>,
    chain: &mut HashSet<u64>,
) -> Option<glam::Mat4> {
    if !chain.insert(ob.old()) {
        return None;
    }
    let out = (|| {
        let (trs, local) = object_local_transform_at(ob, frame, visited)?;
        let parent_space = if let Some(parent) = ob.follow("parent").filter(|p| p.ty() == "Object") {
            let inv = ob.floats::<16>("parentinv");
            let world = object_world_matrix_at(parent, frame, visited, chain)?;
            if inv == [0.0; 16] { world } else { world * glam::Mat4::from_cols_array(&inv) }
        } else {
            glam::Mat4::IDENTITY
        };
        let mut world = parent_space * local;
        if ob.ptr("constraints.first") != 0 {
            for c in crate::constraints::constraints(ob).ok()? {
                if c.flags & ((1 << 2) | (1 << 9)) != 0 || c.influence == 0.0 {
                    continue;
                }
                let target = match ob.get(c.target) {
                    Some(target) if c.subtarget.is_empty() => match c.target_space {
                        0 => Some(object_world_matrix_at(target, frame, visited, chain)?),
                        1 => Some(object_local_transform_at(target, frame, visited)?.1),
                        _ => return None,
                    },
                    Some(_) => return None,
                    None => None,
                };
                let base = match c.owner_space {
                    0 => glam::Mat4::IDENTITY,
                    1 => parent_space,
                    _ => return None,
                };
                let owner = base.inverse() * world;
                world = base * crate::constraints::apply_with_transform(
                    &c, owner, target, None, trs.rotation_mode,
                ).ok()?;
            }
        }
        Some(world)
    })();
    chain.remove(&ob.old());
    out
}

fn bone_local_transform_at(
    ob: Value<'_>,
    bone_name: &str,
    frame: f32,
    visited: &mut Dependencies<'_>,
) -> Option<crate::armature::Transform> {
    let pose = ob.follow("pose")?;
    let chan = list_values(pose, "chanbase")
        .ok()?
        .into_iter()
        .find(|c| c.string("name") == bone_name)?;
    let [w, x, y, z] = chan.floats::<4>("quat");
    let mut t = crate::armature::Transform {
        location: chan.floats::<3>("loc").into(),
        rotation_mode: chan.int("rotmode") as i32,
        rotation_euler: chan.floats::<3>("eul").into(),
        rotation_quaternion: glam::Quat::from_xyzw(x, y, z, w),
        axis: chan.floats::<3>("rotAxis").into(),
        angle: chan.float("rotAngle"),
        scale: chan.floats::<3>("size").into(),
    };
    let sampled = sample_datablock_at(ob, frame, visited);
    let escaped = bone_name.replace('\\', "\\\\").replace('"', "\\\"");
    let prefix_dq = format!("pose.bones[\"{escaped}\"]");
    let prefix_sq = format!("pose.bones['{bone_name}']");
    for ((path, index), &v) in &sampled {
        if let Some(prop) = path
            .strip_prefix(&prefix_dq)
            .or_else(|| path.strip_prefix(&prefix_sq))
            .and_then(|rest| rest.strip_prefix('.'))
        {
            let _ = crate::binding::apply_transform(&mut t, prop, *index, v);
        }
    }
    Some(t)
}

fn target_matrix_and_trs_at(
    target: Value<'_>,
    frame: f32,
    visited: &mut Dependencies<'_>,
) -> Option<(glam::Mat4, crate::armature::Transform, bool)> {
    let id = target.follow("id")?;
    if id.ty() != "Object" {
        return None;
    }
    let flag = target.int("flag");
    let local_space = flag & 4 != 0;
    let transform_space = local_space && (flag & 8 == 0);
    let bone_name = target.string("pchan_name");
    if !bone_name.is_empty() {
        let bt = bone_local_transform_at(id, bone_name, frame, visited)?;
        let bm = bt.matrix().ok()?;
        if local_space {
            return Some((bm, bt, transform_space));
        }
        let ob_world = object_world_matrix_at(id, frame, visited, &mut HashSet::new())?;
        if id.follow("data").is_some_and(|d| d.ty() == "bArmature")
            && !id.id_name().is_empty()
            && let Ok(rig) = crate::rig::Rig::read(id.file(), id.id_name(), &[])
            && let Some(&bone_idx) = rig.pose().names().get(bone_name)
            && let Ok(eval) = rig.evaluate(frame)
            && let Some(&posed) = eval.bones.get(bone_idx)
        {
            return Some((eval.world * posed, bt, false));
        }
        return Some((ob_world * bm, bt, false));
    }
    let (trs, local) = object_local_transform_at(id, frame, visited)?;
    if transform_space {
        return Some((local, trs, true));
    }
    let world = object_world_matrix_at(id, frame, visited, &mut HashSet::new())?;
    if !local_space {
        return Some((world, trs, false));
    }
    // `BKE_constraint_mat_convertspace` world to local: undo the parent, or
    // for a parentless object its own rotation.
    let base = match id.follow("parent").filter(|p| p.ty() == "Object") {
        Some(parent) => {
            let parent_world = object_world_matrix_at(parent, frame, visited, &mut HashSet::new())?;
            let inverse = id.floats::<16>("parentinv");
            if inverse == [0.0; 16] {
                parent_world
            } else {
                parent_world * glam::Mat4::from_cols_array(&inverse)
            }
        }
        None => {
            let axis = |v: glam::Vec4| v.truncate().normalize_or_zero().extend(0.0);
            glam::Mat4::from_cols(axis(local.x_axis), axis(local.y_axis), axis(local.z_axis), glam::Vec4::W)
        }
    };
    let inverse = crate::rig::matrix::invert_m4_m4(base).unwrap_or(glam::Mat4::IDENTITY);
    Some((inverse * world, trs, false))
}

fn compatible_euler(angles: &mut [f32; 3], previous: [f32; 3]) {
    use std::f32::consts::{FRAC_PI_2, PI, TAU};
    let wrap = |value: f32, prior: f32| {
        let delta = value - prior;
        if delta.abs() > PI {
            value - delta.signum() * ((delta.abs() + PI) / TAU).floor() * TAU
        } else {
            value
        }
    };
    for (angle, prior) in angles.iter_mut().zip(previous) {
        *angle = wrap(*angle, prior);
    }
    let distance = |a: [f32; 3]| std::array::from_fn::<_, 3, _>(|i| (a[i] - previous[i]).abs());
    let delta = distance(*angles);
    if delta.iter().all(|&d| d > FRAC_PI_2) {
        let [x, y, z] = *angles;
        let alt = [wrap(x + PI, previous[0]), wrap(PI - y, previous[1]), wrap(z + PI, previous[2])];
        if distance(alt).into_iter().sum::<f32>() < delta.into_iter().sum() {
            *angles = alt;
        }
    }
}

fn eval_transform_var_at(
    variable: Value<'_>,
    frame: f32,
    visited: &mut Dependencies<'_>,
) -> Option<f64> {
    let target = variable.field("targets")?.at(0)?;
    let (mat, trs, raw_transform_space) = target_matrix_and_trs_at(target, frame, visited)?;
    let chan = i32::try_from(target.int("transChan")).ok()?;
    let rot_mode = i32::try_from(target.int("rotation_mode")).unwrap_or(0);
    match chan {
        0..=2 => {
            let loc = if raw_transform_space {
                trs.location
            } else {
                mat.w_axis.truncate()
            };
            Some(f64::from(loc[chan as usize]))
        }
        6..=8 => {
            let sc = if raw_transform_space {
                trs.scale
            } else {
                glam::Vec3::new(
                    mat.x_axis.truncate().length(),
                    mat.y_axis.truncate().length(),
                    mat.z_axis.truncate().length(),
                )
            };
            Some(f64::from(sc[(chan - 6) as usize]))
        }
        9 => Some(f64::from(glam::Mat3::from_mat4(mat).determinant().abs().cbrt())),
        3..=5 | 10 => {
            if rot_mode == 7 {
                let q = if raw_transform_space {
                    let q = if trs.rotation_quaternion.length_squared() > 0.0 {
                        trs.rotation_quaternion.normalize()
                    } else {
                        glam::Quat::IDENTITY
                    };
                    [q.w, q.x, q.y, q.z]
                } else {
                    crate::constraints::mat4_to_quat_blender(mat)
                };
                let idx = if chan == 10 { 0 } else { (chan - 2) as usize };
                Some(f64::from(q[idx]))
            } else if chan == 10 {
                let angle = if (8..=10).contains(&rot_mode) {
                    let (swing, _) = crate::constraints::driver_swing_twist(mat, (rot_mode - 8) as usize);
                    2.0 * swing.w.clamp(-1.0, 1.0).acos()
                } else {
                    0.0
                };
                Some(f64::from(angle))
            } else {
                let mut angles =
                    crate::constraints::driver_rotation_channels(mat, trs.rotation_mode, rot_mode)
                        .ok()?;
                if rot_mode == 0 && trs.rotation_mode > 0 {
                    compatible_euler(&mut angles, trs.rotation_euler.to_array());
                }
                Some(f64::from(angles[(chan - 3) as usize]))
            }
        }
        _ => None,
    }
}

fn target_rotdiff_matrix_at(
    target: Value<'_>,
    frame: f32,
    visited: &mut Dependencies<'_>,
) -> Option<glam::Mat4> {
    let id = target.follow("id").filter(|id| id.ty() == "Object")?;
    let name = target.string("pchan_name");
    if name.is_empty() {
        return object_world_matrix_at(id, frame, visited, &mut HashSet::new());
    }
    // ROTATION_DIFF reads a bone's pose matrix in armature space,
    // independent of the transform space selected for TRANSFORMS.
    if id.follow("data").is_some_and(|d| d.ty() == "bArmature")
        && !id.id_name().is_empty()
        && !visited.visiting.contains(&file_key(id))
        && let Ok(rig) = crate::rig::Rig::read(id.file(), id.id_name(), &[])
        && let Some(&index) = rig.pose().names().get(name)
        && let Ok(sample) = rig.evaluate(frame)
        && let Some(&pose) = sample.bones.get(index)
    {
        return Some(pose);
    }
    if let Some(pose) = id.follow("pose")
        && let Some(channel) = pose.list("chanbase").find(|c| c.string("name") == name)
    {
        let mat = channel.floats::<16>("pose_mat");
        if mat != [0.0; 16] {
            return Some(glam::Mat4::from_cols_array(&mat));
        }
    }
    bone_local_transform_at(id, name, frame, visited)?.matrix().ok()
}

fn resolve_single_prop_at(
    id: Value<'_>,
    path: &str,
    frame: f32,
    budget: &mut Budget,
    visited: &mut Dependencies<'_>,
) -> Option<f64> {
    if path.is_empty() {
        return None;
    }
    if id.ty() == "ViewLayer" {
        return resolve_view_layer_prop(id, path);
    }
    if id.ty() == "bNodeTree" && path.starts_with("nodes[") {
        return resolve_node_tree_value(id, path, frame, visited);
    }
    if let Some(rest) = path
        .strip_prefix("node_tree.")
        .or_else(|| path.strip_prefix("nodetree."))
        && let Some(tree) = id.follow("nodetree").filter(|t| t.ty() == "bNodeTree")
    {
        return resolve_node_tree_value(tree, rest, frame, visited);
    }
    if id.ty() == "Object" && let Some(data) = id.follow("data") {
        if let Some(rest) = path.strip_prefix("data.") {
            return resolve_single_prop_at(data, rest, frame, budget, visited);
        }
        if let Some(rest) = path.strip_prefix("data").filter(|rest| rest.starts_with('[')) {
            return resolve_single_prop_at(data, rest, frame, budget, visited);
        }
    }
    if matches!(id.ty(), "Mesh" | "Curve" | "Lattice")
        && let Some(rest) = path.strip_prefix("shape_keys.")
        && let Some(key) = id.follow("key").filter(|k| k.ty() == "Key")
    {
        return resolve_single_prop_at(key, rest, frame, budget, visited);
    }
    if id.ty() == "Scene" {
        if let Some(rest) = path.strip_prefix("world.")
            && let Some(world) = id.follow("world")
        {
            return resolve_single_prop_at(world, rest, frame, budget, visited);
        }
        if let Some(rest) = path.strip_prefix("camera.")
            && let Some(cam) = id.follow("camera")
        {
            return resolve_single_prop_at(cam, rest, frame, budget, visited);
        }
        match path {
            "frame_current" => return Some(f64::from(frame.floor())),
            "frame_subframe" => return Some(f64::from(frame - frame.floor())),
            "frame_float" => return Some(f64::from(frame)),
            "frame_start" => return Some(id.int("r.sfra") as f64),
            "frame_end" => return Some(id.int("r.efra") as f64),
            "render.fps" => return Some(id.int("r.frs_sec") as f64),
            "render.fps_base" => return Some(f64::from(id.float("r.frs_sec_base"))),
            "render.resolution_x" => return Some(id.int("r.xsch") as f64),
            "render.resolution_y" => return Some(id.int("r.ysch") as f64),
            "render.dither_intensity" if id.field("r.dither_intensity").is_some() => {
                return Some(f64::from(id.float("r.dither_intensity")));
            }
            _ => {}
        }
    }
    let sampled = sample_datablock_at(id, frame, visited);
    if let Some(&v) = sampled.get(&(path.to_owned(), 0)) {
        return Some(f64::from(v));
    }
    let (base_path, comp) = split_trailing_component(path);
    if let Some(idx) = comp
        && let Some(&v) = sampled.get(&(base_path.to_owned(), idx))
    {
        return Some(f64::from(v));
    }
    if let Some(segments) = parse_rna_path(path)
        && pose_bone_property(&segments).is_some()
    {
        let _ = budget.pose_properties(id);
    }
    if let Ok(prop) = resolve_custom_property(id, path, budget) {
        return Some(match prop {
            PropValue::Number(v) => v,
            PropValue::NonNumeric => 0.0,
        });
    }
    if let Some((val, guard)) = resolve_builtin_rna(id, path) {
        if let Some((gpath, gidx)) = guard
            && let Some(&anim_val) = sampled.get(&(gpath, gidx))
        {
            return Some(f64::from(anim_val));
        }
        return Some(val);
    }
    resolve_static_rna(id, path)
}

fn read_variable(
    variable: Value<'_>,
    owner_val: Value<'_>,
    frame: Option<f32>,
    budget: &mut Budget,
    animated: &mut Vec<String>,
    indexed_guard: &mut Option<(String, i32)>,
    visited: &mut Dependencies<'_>,
) -> anyhow::Result<f64> {
    let owner = file_key(owner_val);
    let kind = i32::try_from(variable.int("type")).unwrap_or(-1);
    if let Some(frame) = frame {
        match kind {
            0 => {
                let Some(target) = variable.field("targets").and_then(|t| t.at(0)) else {
                    return Ok(0.0);
                };
                let fallback = f64::from(target.float("fallback_value"));
                let use_fallback = target.int("options") & DTAR_OPTION_USE_FALLBACK != 0;
                let Some(id) = target.follow("id") else {
                    return Ok(if use_fallback { fallback } else { 0.0 });
                };
                let path = field_string(target, &["rna_path", "rna_path_ptr"]);
                return Ok(resolve_single_prop_at(id, &path, frame, budget, visited)
                    .unwrap_or(if use_fallback { fallback } else { 0.0 }));
            }
            1 => {
                let (Some(t0), Some(t1)) = (
                    variable.field("targets").and_then(|t| t.at(0)),
                    variable.field("targets").and_then(|t| t.at(1)),
                ) else {
                    return Ok(0.0);
                };
                let (Some(m0), Some(m1)) = (
                    target_rotdiff_matrix_at(t0, frame, visited),
                    target_rotdiff_matrix_at(t1, frame, visited),
                ) else {
                    return Ok(0.0);
                };
                let q0 = crate::constraints::mat4_to_quat_blender(m0);
                let q1 = crate::constraints::mat4_to_quat_blender(m1);
                let dot = (q0[0] * q1[0] + q0[1] * q1[1] + q0[2] * q1[2] + q0[3] * q1[3]).abs();
                return Ok(f64::from(2.0 * dot.clamp(0.0, 1.0).acos()));
            }
            2 => {
                let (Some(t0), Some(t1)) = (
                    variable.field("targets").and_then(|t| t.at(0)),
                    variable.field("targets").and_then(|t| t.at(1)),
                ) else {
                    return Ok(0.0);
                };
                let (Some((m0, trs0, raw0)), Some((m1, trs1, raw1))) = (
                    target_matrix_and_trs_at(t0, frame, visited),
                    target_matrix_and_trs_at(t1, frame, visited),
                ) else {
                    return Ok(0.0);
                };
                let p0 = if raw0 {
                    trs0.location
                } else {
                    m0.w_axis.truncate()
                };
                let p1 = if raw1 {
                    trs1.location
                } else {
                    m1.w_axis.truncate()
                };
                return Ok(f64::from((p0 - p1).length()));
            }
            3 => {
                return Ok(eval_transform_var_at(variable, frame, visited).unwrap_or(0.0));
            }
            4 => {
                let Some(target) = variable.field("targets").and_then(|t| t.at(0)) else {
                    return Ok(0.0);
                };
                let fallback = f64::from(target.float("fallback_value"));
                let use_fallback = target.int("options") & DTAR_OPTION_USE_FALLBACK != 0;
                let file = owner_val.file();
                let path = field_string(target, &["rna_path", "rna_path_ptr"]);
                let source = active_scene_of(file).and_then(|scene| match target.int("context_property") {
                    0 => Some(scene),
                    1 => active_view_layer_of(file, scene),
                    _ => None,
                });
                return Ok(source.and_then(|id| resolve_single_prop_at(id, &path, frame, budget, visited))
                    .unwrap_or(if use_fallback { fallback } else { 0.0 }));
            }
            _ => return Ok(0.0),
        }
    }
    if kind != 0 {
        // Transform-derived and context variables would require evaluated
        // transforms. They are not snapshotted; Blender's invalid-target
        // value of zero is used instead.
        return Ok(0.0);
    }
    let Some(target) = variable.field("targets").and_then(|targets| targets.at(0)) else {
        return Ok(0.0);
    };
    let fallback = f64::from(target.float("fallback_value"));
    let use_fallback = target.int("options") & DTAR_OPTION_USE_FALLBACK != 0;
    let Some(id) = target.follow("id") else {
        return Ok(if use_fallback { fallback } else { 0.0 });
    };
    let path = field_string(target, &["rna_path", "rna_path_ptr"]);
    // The value is read once from the file. Animation of it is only
    // followed on the owner, where evaluation can compare the channels.
    if let Some(segments) = parse_rna_path(&path)
        && let Some((bone, key)) = pose_bone_property(&segments)
        && budget.pose_properties(id)?.is_some()
    {
        let property = (bone.to_owned(), key.to_owned());
        let target = file_key(id);
        let (unsupported, animates) = {
            let (unsupported, mut paths) = budget.animation(target, &property);
            (unsupported, paths.next().is_some())
        };
        if unsupported || (animates && (target != owner || segments.len() != 4)) {
            bail!("driver variable reads the animated pose bone property {path}");
        }
        if animates {
            let paths: BTreeSet<&String> = budget.animation(target, &property).1.collect();
            animated.extend(paths.into_iter().cloned());
        }
    }
    match resolve_custom_property(id, &path, budget) {
        Ok(PropValue::Number(value)) => Ok(value),
        _ if !animated.is_empty() => {
            bail!("driver variable reads the animated pose bone property {path}")
        }
        Ok(PropValue::NonNumeric) => Ok(0.0),
        Err(()) => {
            if let Some((val, guard)) = resolve_builtin_rna(id, &path) {
                if file_key(id) == owner {
                    *indexed_guard = guard;
                }
                Ok(val)
            } else {
                Ok(resolve_static_rna(id, &path).unwrap_or(if use_fallback { fallback } else { 0.0 }))
            }
        }
    }
}

fn mode_sum(vars: &[f64], average: bool) -> f32 {
    if vars.len() == 1 {
        return vars[0] as f32;
    }
    let mut value = 0.0f32;
    let mut total = 0u32;
    for &item in vars {
        value += item as f32;
        total = total.saturating_add(1);
    }
    if average {
        if total == 0 {
            0.0
        } else {
            value / total as f32
        }
    } else {
        value
    }
}

fn mode_min_max(vars: &[f64], maximum: bool) -> f32 {
    let mut iter = vars.iter();
    let Some(&first) = iter.next() else {
        return 0.0;
    };
    let mut value = first as f32;
    for &item in iter {
        let temp = item as f32;
        if maximum {
            if temp.partial_cmp(&value) != Some(std::cmp::Ordering::Less) {
                value = temp;
            }
        } else if value.partial_cmp(&temp) != Some(std::cmp::Ordering::Less) {
            value = temp;
        }
    }
    value
}

pub fn supports_expression(expression: &str, names: &[String], self_owner: Option<Value<'_>>) -> bool {
    expression.is_empty() || CompiledExpr::compile_blender(expression, names, self_owner.is_some()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn names(vars: &[&str]) -> Vec<String> {
        let mut result = vec!["frame".to_owned()];
        result.extend(vars.iter().map(|name| (*name).to_owned()));
        result
    }

    fn compile(expression: &str) -> CompiledExpr {
        CompiledExpr::compile(expression, &names(&["x", "y"])).unwrap()
    }

    fn eval_with(expression: &str, frame: f64, vars: &[f64]) -> f64 {
        let expr = compile(expression);
        expr.eval(frame, vars).unwrap()
    }

    fn eval(expression: &str, x: f64) -> f64 {
        eval_with(expression, 0.0, &[x])
    }

    #[test]
    fn arithmetic_and_precedence_match_blender() {
        assert_eq!(eval_with("0", 0.0, &[]), 0.0);
        assert_eq!(eval_with("00", 0.0, &[]), 0.0);
        assert_eq!(eval_with("1.", 0.0, &[]), 1.0);
        assert_eq!(eval_with(".5", 0.0, &[]), 0.5);
        assert_eq!(eval_with("1.e+1", 0.0, &[]), 10.0);
        assert_eq!(eval_with("pi", 0.0, &[]), std::f64::consts::PI);
        assert_eq!(eval_with("True", 0.0, &[]), 1.0);
        assert_eq!(eval_with("False", 0.0, &[]), 0.0);
        assert_eq!(eval_with("1 + -2 * 3", 0.0, &[]), -5.0);
        assert_eq!(eval_with("(1 + -2) * 3", 0.0, &[]), -3.0);
        assert_eq!(eval_with("-1 + 2 * 3", 0.0, &[]), 5.0);
        assert_eq!(eval_with("3 * (-2 + 1)", 0.0, &[]), -3.0);
        assert_eq!(eval_with("+1", 0.0, &[]), 1.0);
        assert_eq!(eval("-x", 1.0), -1.0);
        assert_eq!(eval("3/x", 2.0), 1.5);
        assert_eq!(eval_with("x*10 + y", 0.0, &[1.0, 2.0]), 12.0);
    }

    #[test]
    fn comparisons_boolean_logic_and_ternary() {
        assert_eq!(eval("1 == x", 1.0), 1.0);
        assert_eq!(eval("1 == x", 2.0), 0.0);
        assert_eq!(eval("1 != x", 2.0), 1.0);
        assert_eq!(eval("1 < x", 2.0), 1.0);
        assert_eq!(eval("1 <= x", 1.0), 1.0);
        assert_eq!(eval("x > 1", 2.0), 1.0);
        assert_eq!(eval("x >= 1", 1.0), 1.0);
        assert_eq!(eval_with("1 < 2 < 3", 0.0, &[]), 1.0);
        assert_eq!(eval_with("1 < 2 == 2", 0.0, &[]), 1.0);
        assert_eq!(eval_with("1 < 2 < 2 < 3", 0.0, &[]), 0.0);
        assert_eq!(eval_with("1 < 2 <= 2 < 3", 0.0, &[]), 1.0);
        assert_eq!(eval("1 < x < 3", 2.0), 1.0);
        assert_eq!(eval("1 < x < 3", 1.0), 0.0);
        assert_eq!(eval_with("not 2", 0.0, &[]), 0.0);
        assert_eq!(eval_with("not 0", 0.0, &[]), 1.0);
        assert_eq!(eval_with("not not 2", 0.0, &[]), 1.0);
        assert_eq!(eval_with("2 and 3", 0.0, &[]), 3.0);
        assert_eq!(eval_with("0 and 3", 0.0, &[]), 0.0);
        assert_eq!(eval_with("2 or 3", 0.0, &[]), 2.0);
        assert_eq!(eval_with("0 or 3", 0.0, &[]), 3.0);
        assert_eq!(eval_with("2 or 3 and 4", 0.0, &[]), 2.0);
        assert_eq!(eval_with("not 2 or 3 and 4", 0.0, &[]), 4.0);
        for i in 0..=10 {
            let x = f64::from(i);
            let expected = if x < 4.0 {
                x / 2.0
            } else if x < 8.0 {
                x - 2.0
            } else {
                x * 2.0 - 12.0
            };
            assert_eq!(
                eval("x / 2 if x < 4 else x - 2 if x < 8 else x*2 - 12", x),
                expected
            );
        }
        assert_eq!(eval_with("0 > 1 > 1/0", 0.0, &[]), 0.0);
    }

    #[test]
    fn builtin_functions_match_blender() {
        assert_eq!(eval_with("sqrt(4)", 0.0, &[]), 2.0);
        assert_eq!(eval("sqrt(x)", 4.0), 2.0);
        assert_eq!(eval_with("fmod(3.5, 2)", 0.0, &[]), 1.5);
        assert_eq!(eval_with("pow(4, 0.5)", 0.0, &[]), 2.0);
        assert_eq!(eval_with("log(4, 2)", 0.0, &[]), 2.0);
        assert_eq!(eval_with("round(-0.5)", 0.0, &[]), -1.0);
        assert_eq!(eval_with("round(-0.4)", 0.0, &[]), 0.0);
        assert_eq!(eval_with("round(0.5)", 0.0, &[]), 1.0);
        assert_eq!(eval_with("clamp(-0.1)", 0.0, &[]), 0.0);
        assert_eq!(eval_with("clamp(0.5)", 0.0, &[]), 0.5);
        assert_eq!(eval_with("clamp(1.5)", 0.0, &[]), 1.0);
        assert_eq!(eval_with("clamp(0.5, 0.2, 0.3)", 0.0, &[]), 0.3);
        assert_eq!(eval_with("clamp(0.0, 0.2, 0.3)", 0.0, &[]), 0.2);
        assert_eq!(eval_with("lerp(-10, 10, 0.25)", 0.0, &[]), -5.0);
        assert_eq!(eval_with("smoothstep(-10, 10, -5)", 0.0, &[]), 0.15625);
        assert_eq!(eval_with("smoothstep(-10, 10, 5)", 0.0, &[]), 0.84375);
        assert_eq!(eval_with("min(3, 1, 2)", 0.0, &[]), 1.0);
        assert_eq!(eval_with("max(3, 1, 2)", 0.0, &[]), 3.0);
        assert_eq!(eval_with("min(1, 1e999)", 0.0, &[]), 1.0);
        assert_eq!(eval_with("abs(-3)", 0.0, &[]), 3.0);
        assert_eq!(eval_with("floor(1.5)", 0.0, &[]), 1.0);
        assert_eq!(eval_with("ceil(1.5)", 0.0, &[]), 2.0);
        assert_eq!(eval_with("int(-1.5)", 0.0, &[]), -1.0);
        assert!((eval_with("radians(180)", 0.0, &[]) - std::f64::consts::PI).abs() < 1e-12);
        assert!((eval_with("degrees(pi)", 0.0, &[]) - 180.0).abs() < 1e-12);
        assert!((eval_with("sin(0)", 0.0, &[]) - 0.0).abs() < 1e-12);
        assert!((eval_with("cos(0)", 0.0, &[]) - 1.0).abs() < 1e-12);
        assert!((eval_with("atan2(1, 1)", 0.0, &[]) - std::f64::consts::FRAC_PI_4).abs() < 1e-12);
    }

    /// Blender 5.3.1 answers for the driver variables `a` = 1.5 and `b` = 2.5
    /// (floats), `n` = 7 (int) and `f` = True; `None` is a driver error.
    #[test]
    fn python_expression_features_match_blender() {
        use NumKind::{Bool, Float, Int};
        let names = names(&["a", "b", "n", "f"]);
        let cases: &[(&str, Option<f64>)] = &[
            ("(lambda v: v + a)(1)", None),
            ("sum(x * a for x in (1, 2))", None),
            ("sum([x * a for x in (1,2)])", Some(4.5)),
            ("sum(x for x in (a,b))", Some(4.0)),
            ("(lambda v, k=a: v+k)(1)", Some(2.5)),
            ("sum(f() for f in [lambda: i for i in range(3)])", Some(6.0)),
            ("(lambda x: (lambda y: x * y)(3))(5)", Some(15.0)),
            ("[[lambda: i for i in (k,)][0] for k in range(3)][0]()", Some(0.0)),
            ("(lambda x, y=2, *r, z=3, **kw: x+y+len(r)+z+len(kw))(1, 5, 6, 7, z=1, q=2)", Some(10.0)),
            ("(lambda x: x)(1, x=3)", None),
            ("(lambda *, k: k)(2)", None),
            ("(lambda: zz) and 1", Some(1.0)),
            ("(lambda f: f(f))(lambda f: f(f))", None),
            ("len(list(map(lambda u, v: u+v, [1,2,3], [4,5])))", Some(2.0)),
            ("sum(filter(lambda v: v > 1, [1,2,3]))", Some(5.0)),
            ("type(a) == float and type(n) == int and type(f) is bool", Some(1.0)),
            ("str(type(a)) == \"<class 'float'>\"", Some(1.0)),
            ("isinstance(f, int) and not isinstance(n, bool)", Some(1.0)),
            ("isinstance(a, (int, (str, float)))", Some(1.0)),
            ("isinstance(1,5)", None),
            ("isinstance(abs, type(abs)) and isinstance(None, type(None))", Some(1.0)),
            ("isinstance(n ** 2, int) and isinstance(n ** -1, float) and isinstance(pow(n, 2), float)", Some(1.0)),
            ("a & 1", None),
            ("~n", Some(-8.0)),
            ("type(f & f) == bool and type(f | n) == int", Some(1.0)),
            ("max([1,-3,2], key=abs)", Some(-3.0)),
            ("min((), default=a)", Some(1.5)),
            ("max(1,2,default=3)", None),
            ("max([], key=abs)", None),
            ("max([], default=2, key=abs)", Some(2.0)),
            ("max(1,2,key=None)", Some(2.0)),
            ("sorted([(1,2),(0,3),(1,0)], key=lambda t: t[0], reverse=True)[0][1]", Some(2.0)),
            ("type(max(2, 2.0, key=lambda v: 0)) == int", Some(1.0)),
            ("a.real + n.numerator + f.real + a.imag", Some(9.5)),
            ("a.numerator", None),
            ("a.is_integer() + (2.0).is_integer() + n.is_integer()", Some(2.0)),
            ("a.is_integer", None),
            ("'{0} {1} {0}'.format(1, 2) == '1 2 1' and '{x:>4}|'.format(x=n) == '   7|'", Some(1.0)),
            ("'{:{}.{}f}'.format(a, 6, 2) == '  1.50' and '{:010,}'.format(1234) == '00,001,234'", Some(1.0)),
            ("'{:.3}'.format(100.0) == '1e+02' and '{:.5}'.format(100.0) == '100.0'", Some(1.0)),
            ("'{:z.1f}'.format(-0.01) == '0.0' and '{:_x}'.format(65535*16) == 'f_fff0'", Some(1.0)),
            ("len('{2}'.format(a))", None),
            ("len('{:d}'.format(a))", None),
            ("format(a, '.3f') == '1.500' and format(n, '03') == '007' and format(f) == 'True'", Some(1.0)),
            ("'%s %s' % (a, n) == '1.5 7' and '%(x)s-%(x)d' % {'x': n} == '7-7'", Some(1.0)),
            ("'%05d' % -n == '-0007' and '%*d' % (4, n) == '   7' and '%#o' % n == '0o7'", Some(1.0)),
            ("len('%s %s' % 1)", None),
            ("len('abc' % 1)", None),
            ("len('%x' % a)", None),
            ("float(f'{a:.2f}')", Some(1.5)),
            ("f'{a=}' == 'a=1.5' and f'{n = }' == 'n = 7' and f'{n=:03}' == 'n=007'", Some(1.0)),
            ("f'{a!r:>6}' == '   1.5' and f'{a:{n}.{2}f}' == '   1.50'", Some(1.0)),
            ("f'{a}{b}' 'c' == '1.52.5c' and f'x{{y}}' == 'x{y}'", Some(1.0)),
            ("f'{(lambda: n)()}' == '7'", None),
            ("str([n, a, f, None]) == '[7, 1.5, True, None]' and str(n / 1) == '7.0'", Some(1.0)),
        ];
        for &(expression, expected) in cases {
            let got = CompiledExpr::compile_with_options(expression, &names, false, false)
                .unwrap_or_else(|e| panic!("compile {expression:?}: {e}"))
                .eval_typed(1.0, &[1.5, 2.5, 7.0, 1.0], &[Float, Float, Int, Bool], &[]);
            match expected {
                Some(value) => assert_eq!(got, Ok(value), "{expression:?}"),
                None => assert!(got.is_err(), "{expression:?}: {got:?}"),
            }
        }
        for invalid in ["f'{}'", "f'{a!x}'", "sorted([1],2)", "max(1,2,foo=1)"] {
            assert!(CompiledExpr::compile(invalid, &names).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn duplicate_parameters_resolve_to_last() {
        let all = names(&["x", "y", "x"]);
        let expr = CompiledExpr::compile("x*10 + y", &all).unwrap();
        assert_eq!(expr.eval(0.0, &[1.0, 2.0, 3.0]).unwrap(), 32.0);
    }

    #[test]
    fn frame_and_variables_are_parameters() {
        assert_eq!(eval_with("frame*0.5 + x", 10.0, &[2.0]), 7.0);
        assert_eq!(eval_with("1 + x if frame > 3 else 2", 4.0, &[0.0]), 1.0);
        assert_eq!(eval_with("1 + x if frame > 3 else 2", 2.0, &[0.0]), 2.0);
    }

    #[test]
    fn parse_failures_match_blender() {
        for expression in [
            "",
            "0x",
            "0x0_",
            "01",
            "0 0",
            "0.5e+",
            "Pi",
            "sqrt",
            "sqrt()",
            "sqrt(1,2)",
            "pi()",
            "max()",
            "min()",
            "(1+2",
            "1 if 2",
            "1 if 2 else",
            "1 < 2 <",
            "1 +",
            "1 *",
            "1 and",
            "1 or",
            "sqrt(1",
            "fmod(1,",
            "x**",
            "location",
            "1 if 2 else 3 else 4",
            "clamp(-0.5, 0.2)",
        ] {
            assert!(
                CompiledExpr::compile(expression, &names(&["x", "y"])).is_err(),
                "{expression:?} should fail"
            );
        }
        // A set is a Python value but not a driver result.
        let expr = CompiledExpr::compile("{1}", &names(&[])).unwrap();
        assert_eq!(expr.eval(1.0, &[]), Err(EvalError::Type));
        // Stock's full driver marks min(1,) invalid and writes zero: the
        // trailing comma leaves the simple path, and Python requires an iterable.
        let expr = CompiledExpr::compile("min(1,)", &names(&[])).unwrap();
        assert_eq!(expr.eval(1.0, &[]), Err(EvalError::Type));
        assert_eq!(expr.eval_f32(1.0, &[], &[]), 0.0);
    }

    #[test]
    fn extended_math_and_short_circuiting_are_safe() {
        let names = names(&[]);
        for (expression, expected) in [
            ("sum([2, frexp(8)[1], gamma(4)])", 12.0),
            ("noise.noise((1,2,3)) + 4", 4.0),
            ("-2**2 + 2**-2 + (-7 // 3) + (-7 % 3)", -4.75),
            ("max((1, 3, 2)) if 'a' < '한글'[-1] else 1/0", 3.0),
            ("int('2') if not [] and 0 < frame <= 2 else 0", 2.0),
            ("len('한글') + hypot(3,4) - round(2.5, 0)", 5.0),
            ("int('-0x_FF', base=0) + prod([2, 3], start=5)", -225.0),
            ("isclose(1, 1.25, abs_tol=0.25) and not isclose(1, 1.25, rel_tol=0.1)", 1.0),
            ("(nextafter(1, 2, steps=3) - 1) / ulp(1)", 3.0),
            ("noise.noise((1,2,3), noise_basis='PERLIN_ORIGINAL')", 0.0),
            ("dist((0, 0), (3, 4)) + gcd(12, 8) + lcm(4, 6)", 21.0),
            ("factorial(4) + comb(7, 3) + perm(4, 2) + isqrt(63)", 78.0),
            ("erf(0) + erfc(0) + lgamma(1) + ldexp(modf(4.5)[0], 2)", 3.0),
            ("fma(2, 3, 4) + fmax(1, 2) + fmin(3, 4)", 15.0),
            ("float('2.5') + len('a한글'[::-1]) + bool('한')", 6.5),
            ("sumprod([2, 3], [4, 5]) + fsum([1e16, 1, -1e16])", 24.0),
            ("sum([1e16, 1, -1e16]) + hypot(1e200, 0)/1e200", 2.0),
        ] {
            let expr = CompiledExpr::compile(expression, &names).unwrap();
            assert_eq!(expr.eval(2.0, &[]).unwrap(), expected, "{expression}");
        }
        for expression in ["__import__('os')", "open('x')", "self.__dict__", "('a').upper()", "sum([1], start=3, start=4)", "noise.noise((1,2,3), 4)"] {
            assert!(CompiledExpr::compile(expression, &names).is_err(), "{expression}");
        }
        for (expression, expected) in [
            ("str(-2.0) == '-2.0' and str(len('ab')) == '2' and str(1 > 0) == 'True'", 1.0),
            ("divmod(5, 2)[1] + sorted([3, 1, 2])[0] + reversed([4, 5]).__next__()", 7.0),
            ("sum(x * x for x in (1, 2, 3)) + max([v for v in (-1, 2) if v > 0])", 16.0),
            ("{'k': 3}['k'] + {k: v for k, v in zip('ab', (1, 2))}['b']", 5.0),
            ("any([0, frame]) + all(v for v in (1, 1)) + (None is None) + (frame is not None)", 4.0),
            ("list(map(abs, [-2]))[0] + next(filter(None, [0, 7])) + sum(i for i in range(4) for j in range(i))", 23.0),
        ] {
            let expr = CompiledExpr::compile(expression, &names).unwrap();
            assert_eq!(expr.eval(2.0, &[]).unwrap(), expected, "{expression}");
        }
        for expression in ["[x for x in (1,)]", "2**1000000", "factorial(1000000)"] {
            let expr = CompiledExpr::compile(expression, &names).unwrap();
            assert!(expr.eval(1.0, &[]).is_err(), "{expression}");
        }
    }

    #[test]
    fn limits_are_enforced() {
        let long = "1+".repeat(200) + "1";
        assert!(CompiledExpr::compile(&long, &names(&[])).is_err());
        let mut nested = String::new();
        for _ in 0..200 {
            nested.push('(');
        }
        nested.push('1');
        for _ in 0..200 {
            nested.push(')');
        }
        assert!(CompiledExpr::compile(&nested, &names(&[])).is_err());
    }

    #[test]
    fn math_errors_are_detected() {
        for (expression, x) in [
            ("1/0", 0.0),
            ("0/0", 0.0),
            ("1/x", 0.0),
            ("sqrt(-1)", 0.0),
            ("sqrt(x)", -1.0),
            ("pow(-1, 0.5)", 0.0),
            ("pow(0, -1)", 0.0),
            ("fmod(1, 0)", 0.0),
            ("log(0)", 0.0),
            ("log(-1)", 0.0),
            ("asin(2)", 0.0),
            ("1/0 + 1", 0.0),
            ("atan(1/0)", 0.0),
            ("min(3, 1/0)", 0.0),
        ] {
            let expr = compile(expression);
            assert_eq!(expr.eval(0.0, &[x]),
                Err(EvalError::Math),
                "{expression} at x={x}"
            );
        }
        let expr = compile("sqrt(x) + 1 / max(0, x)");
        for (x, expected) in [
            (-1.0, Err(EvalError::Math)),
            (0.0, Err(EvalError::Math)),
            (1.0, Ok(2.0)),
        ] {
            assert_eq!(expr.eval(0.0, &[x]), expected);
        }
    }

    #[test]
    fn path_parser_matches_blender() {
        assert_eq!(
            parse_rna_path("[\"cog_turn\"]"),
            Some(vec![PathSegment::Key("cog_turn".to_owned())])
        );
        assert_eq!(
            parse_rna_path("[\"a b\"][\"c\"]"),
            Some(vec![
                PathSegment::Key("a b".to_owned()),
                PathSegment::Key("c".to_owned()),
            ])
        );
        assert_eq!(
            parse_rna_path("[\"q\\\"uote\"]"),
            Some(vec![PathSegment::Key("q\"uote".to_owned())])
        );
        assert_eq!(
            parse_rna_path("[\"vec\"][0]"),
            Some(vec![
                PathSegment::Key("vec".to_owned()),
                PathSegment::Index(0),
            ])
        );
        assert_eq!(
            parse_rna_path("[\"vec\"].x"),
            Some(vec![
                PathSegment::Key("vec".to_owned()),
                PathSegment::Member("x".to_owned()),
            ])
        );
        assert_eq!(parse_rna_path(""), None);
        assert_eq!(parse_rna_path("[\"unterminated]"), None);
        assert_eq!(parse_rna_path("[]"), None);
        assert_eq!(parse_rna_path("[\"a\""), None);
        assert_eq!(parse_rna_path("[00]"), None);
        assert_eq!(parse_rna_path("[-1]"), Some(vec![PathSegment::Index(-1)]));
    }

    #[test]
    fn driver_modes_and_channels_write_values() {
        let expr = compile("x*3");
        let drivers = Drivers {
            cached: Mutex::default(),
            failed: Vec::new(),
            twists: Vec::new(),
            guards: Vec::new(),
            drivers: vec![
                Driver {
                    remap: Default::default(),
                    path: "pose.bones[\"a\"].location".to_owned(),
                    index: 0,
                    kind: DriverKind::Python,
                    vars: vec![2.0],
                    expr: Some(expr),
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "sum".to_owned(),
                    index: 0,
                    kind: DriverKind::Sum,
                    vars: vec![1.0, 2.0, 3.0],
                    expr: None,
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "avg".to_owned(),
                    index: 1,
                    kind: DriverKind::Average,
                    vars: vec![2.0, 4.0],
                    expr: None,
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "min".to_owned(),
                    index: 0,
                    kind: DriverKind::Min,
                    vars: vec![3.0, 1.0, 2.0],
                    expr: None,
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "max".to_owned(),
                    index: 0,
                    kind: DriverKind::Max,
                    vars: vec![3.0, 1.0, 2.0],
                    expr: None,
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "stored".to_owned(),
                    index: 0,
                    kind: DriverKind::Stored(0.25),
                    vars: Vec::new(),
                    expr: None,
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "frame".to_owned(),
                    index: 0,
                    kind: DriverKind::Python,
                    vars: Vec::new(),
                    expr: Some(compile("frame*2")),
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "error".to_owned(),
                    index: 0,
                    kind: DriverKind::Python,
                    vars: Vec::new(),
                    expr: Some(compile("1/0")),
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "nonfinite".to_owned(),
                    index: 0,
                    kind: DriverKind::Python,
                    vars: Vec::new(),
                    expr: Some(compile("1e999")),
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
                Driver {
                    remap: Default::default(),
                    path: "empty".to_owned(),
                    index: 0,
                    kind: DriverKind::Python,
                    vars: Vec::new(),
                    expr: None,
                    kinds: Vec::new(),
                    self_vals: Vec::new(),
                    diagnostic: None,
                    source: None,
                    syntax_error: None,
                    guards: 0..0,
                },
            ],
        };
        let mut values = BTreeMap::new();
        drivers.evaluate(3.0, &mut values).unwrap();
        assert_eq!(values[&("pose.bones[\"a\"].location".to_owned(), 0)], 6.0);
        assert_eq!(values[&("sum".to_owned(), 0)], 6.0);
        assert_eq!(values[&("avg".to_owned(), 1)], 3.0);
        assert_eq!(values[&("min".to_owned(), 0)], 1.0);
        assert_eq!(values[&("max".to_owned(), 0)], 3.0);
        assert_eq!(values[&("stored".to_owned(), 0)], 0.25);
        assert_eq!(values[&("frame".to_owned(), 0)], 6.0);
        assert_eq!(values[&("error".to_owned(), 0)], 0.0);
        assert_eq!(values[&("nonfinite".to_owned(), 0)], 0.0);
        assert_eq!(values[&("empty".to_owned(), 0)], 0.0);
    }
}
