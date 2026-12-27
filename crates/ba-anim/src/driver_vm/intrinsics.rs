use super::{
    BinOp, CmpOp, EvalError, MAX_VALUE_LEN, NumKind, Val, finish2, format, iterable_extremum, join_kind,
    typed_bin, unique,
};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug)]
pub(super) enum Intrinsic {
    Len,
    Min,
    Max,
    Float,
    Int,
    Sum,
    Fsum,
    Prod,
    Dist,
    Sumprod,
    Factorial,
    Comb,
    Perm,
    Gcd,
    Lcm,
    Frexp,
    Modf,
    Nextafter,
    Isclose,
    Str,
    Repr,
    Ord,
    Chr,
    Divmod,
    Any,
    All,
    Sorted,
    Reversed,
    Iter,
    Next,
    List,
    Tuple,
    Set,
    Enumerate,
    Zip,
    Range,
}

impl Intrinsic {
    pub(super) fn eval(self, args: &[Val]) -> Result<Val, EvalError> {
        use Intrinsic::*;
        let num = |i: usize| args[i].as_num();
        let default = |i: usize, fallback| args.get(i).map_or(Ok(fallback), Val::as_num);
        let nat = |i| u64::try_from(exact_integer(num(i)?)?).map_err(|_| EvalError::Math);
        let pair = |a, b| Ok(Val::Seq(vec![a, b], false));
        let all_of = |i: usize| args.get(i).map_or(Ok(Cow::Borrowed(&[][..])), elements);
        // `int` when the start value and every item are integers or booleans.
        let total_kind = |items: &[Val], start: NumKind| {
            items.iter().fold(start, |kind, item| join_kind(kind, item.kind()))
        };
        let (result, kind) = match self {
            Str => return match args.first() {
                None => Ok(Val::Text("".into())),
                Some(value) => Ok(Val::Text(format::str_of(value)?)),
            },
            Repr => {
                let mut out = String::new();
                format::repr(&args[0], &mut out)?;
                return Ok(Val::Text(out.into()));
            }
            Ord => match &args[0] {
                Val::Text(t) => {
                    let mut chars = t.chars();
                    let (Some(c), None) = (chars.next(), chars.next()) else { return Err(EvalError::Type) };
                    (f64::from(u32::from(c)), NumKind::Int)
                }
                _ => return Err(EvalError::Type),
            },
            Chr => {
                let code = u32::try_from(exact_integer(num(0)?)?).map_err(|_| EvalError::Math)?;
                let c = char::from_u32(code).ok_or(EvalError::Math)?;
                return Ok(Val::Text(c.to_string().into()));
            }
            Divmod => {
                let a = (num(0)?, args[0].kind());
                let b = (num(1)?, args[1].kind());
                let (q, qk) = typed_bin(BinOp::FloorDiv, a, b)?;
                let (r, rk) = typed_bin(BinOp::Mod, a, b)?;
                return pair(Val::Num(q, qk), Val::Num(r, rk));
            }
            Any => return Ok(Val::bool(all_of(0)?.iter().any(Val::is_truthy))),
            All => return Ok(Val::bool(all_of(0)?.iter().all(Val::is_truthy))),
            Sorted => {
                let reverse = args.get(1).is_some_and(Val::is_truthy);
                let items = all_of(0)?;
                let order = sorted(&items, reverse)?;
                return Ok(Val::Seq(order.into_iter().map(|i| items[i].clone()).collect(), true));
            }
            Reversed => {
                if matches!(args[0], Val::Set(_) | Val::Iter(_)) {
                    return Err(EvalError::Type);
                }
                let mut items = all_of(0)?.into_owned();
                items.reverse();
                return Ok(Val::Iter(items.into_iter()));
            }
            Iter => return Ok(Val::Iter(all_of(0)?.into_owned().into_iter())),
            Next => {
                let Val::Iter(items) = &args[0] else { return Err(EvalError::Type) };
                return items.as_slice().first().or_else(|| args.get(1)).cloned().ok_or(EvalError::Math);
            }
            List => return Ok(Val::Seq(all_of(0)?.into_owned(), true)),
            Tuple => return Ok(Val::Seq(all_of(0)?.into_owned(), false)),
            Set => return Ok(Val::Set(unique(all_of(0)?.into_owned()))),
            Enumerate => {
                let start = default(1, 0.0)?;
                let rows: Vec<_> = all_of(0)?.iter().enumerate()
                    .map(|(i, item)| Val::Seq(vec![Val::int(start + i as f64), item.clone()], false))
                    .collect();
                return Ok(Val::Iter(rows.into_iter()));
            }
            Zip => {
                let columns = args.iter().map(elements).collect::<Result<Vec<_>, _>>()?;
                let len = columns.iter().map(|column| column.len()).min().unwrap_or(0);
                let rows: Vec<_> = (0..len)
                    .map(|i| Val::Seq(columns.iter().map(|column| column[i].clone()).collect(), false))
                    .collect();
                return Ok(Val::Iter(rows.into_iter()));
            }
            Range => {
                let int = |i: usize| exact_integer(num(i)?);
                let (start, stop) = if args.len() == 1 { (0, int(0)?) } else { (int(0)?, int(1)?) };
                let step = if args.len() == 3 { int(2)? } else { 1 };
                if step == 0 {
                    return Err(EvalError::Math);
                }
                let mut items = Vec::new();
                let mut value = start;
                while if step > 0 { value < stop } else { value > stop } {
                    if items.len() == MAX_VALUE_LEN {
                        return Err(EvalError::Limit);
                    }
                    items.push(Val::int(value as f64));
                    value = value.saturating_add(step);
                }
                return Ok(Val::Seq(items, false));
            }
            Len => (args[0].len()? as f64, NumKind::Int),
            Min => return iterable_extremum(&args[0], CmpOp::Lt),
            Max => return iterable_extremum(&args[0], CmpOp::Gt),
            Int | Float => {
                let value = match args {
                    [] => 0.0,
                    [Val::Text(text), ..] if matches!(self, Int) => {
                        parse_int(text, exact_integer(default(1, 10.0)?)?)?
                    }
                    [Val::Text(text)] => text.trim().parse().map_err(|_| EvalError::Math)?,
                    [value] => value.as_num()?,
                    _ => return Err(EvalError::Type),
                };
                if matches!(self, Int) {
                    if !value.is_finite() {
                        return Err(EvalError::Math);
                    }
                    (value.trunc(), NumKind::Int)
                } else {
                    (value, NumKind::Float)
                }
            }
            Sum => {
                let start = default(1, 0.0)?;
                let (sum, correction) = args[0].items()?.iter().try_fold(
                    (start, 0.0),
                    |(sum, correction), item| -> Result<_, EvalError> {
                        let x = item.as_num()?;
                        let joined = sum + x;
                        let delta = if sum.abs() >= x.abs() {
                            (sum - joined) + x
                        } else {
                            (x - joined) + sum
                        };
                        Ok((joined, correction + delta))
                    },
                )?;
                let sum = if correction.is_finite() { sum + correction } else { sum };
                let start = args.get(1).map_or(NumKind::Int, Val::kind);
                (sum, total_kind(args[0].items()?, start))
            }
            Fsum => (compensated_sum(args[0].items()?.iter().map(Val::as_num))?, NumKind::Float),
            Prod => {
                let product = args[0].items()?.iter().try_fold(default(1, 1.0)?, |a, b| {
                    let b = b.as_num()?;
                    finish2(a * b, a, b)
                })?;
                let start = args.get(1).map_or(NumKind::Int, Val::kind);
                (product, total_kind(args[0].items()?, start))
            }
            Dist | Sumprod => {
                let (a, b) = (args[0].items()?, args[1].items()?);
                if a.len() != b.len() {
                    return Err(EvalError::Math);
                }
                let mut pairs = a.iter().zip(b).map(|(a, b)| Ok((a.as_num()?, b.as_num()?)));
                if matches!(self, Dist) {
                    let length = pairs.try_fold(0.0_f64, |length, pair| {
                        let (a, b) = pair?;
                        Ok(length.hypot(a - b))
                    })?;
                    (length, NumKind::Float)
                } else {
                    // Include the product residual, rather than compensating only
                    // for addition of the already rounded products.
                    let sum = compensated_sum(pairs.flat_map(|pair| match pair {
                        Ok((a, b)) => {
                            let high = a * b;
                            let low = if high.is_finite() { a.mul_add(b, -high) } else { 0.0 };
                            [Ok(high), Ok(low)]
                        }
                        Err(error) => [Err(error), Ok(0.0)],
                    }))?;
                    (sum, total_kind(args[1].items()?, total_kind(args[0].items()?, NumKind::Int)))
                }
            }
            Factorial | Comb | Perm => {
                let n = nat(0)?;
                let mut k = if args.len() == 1 { n } else { nat(1)? };
                if k > n {
                    return Ok(Val::int(0.0));
                }
                if matches!(self, Comb) {
                    k = k.min(n - k);
                }
                if k > 1024 {
                    return Err(EvalError::Limit);
                }
                let mut result = 1.0;
                for i in 1..=k {
                    result *= if matches!(self, Comb) {
                        (n - k + i) as f64 / i as f64
                    } else {
                        (n - k + i) as f64
                    };
                    if !result.is_finite() {
                        return Err(EvalError::Math);
                    }
                }
                (if result < 2.0_f64.powi(53) { result.round() } else { result }, NumKind::Int)
            }
            Gcd | Lcm => {
                let mut a = u64::from(matches!(self, Lcm));
                for b in args {
                    let b = exact_integer(b.as_num()?)?.unsigned_abs();
                    let d = gcd(a, b);
                    a = if matches!(self, Gcd) || d == 0 { d } else {
                        (a / d).checked_mul(b).ok_or(EvalError::Limit)?
                    };
                }
                (a as f64, NumKind::Int)
            }
            Frexp => {
                let (fraction, exponent) = libm::frexp(num(0)?);
                return pair(Val::float(fraction), Val::int(f64::from(exponent)));
            }
            Modf => {
                let (fraction, integer) = libm::modf(num(0)?);
                return pair(Val::float(fraction), Val::float(integer));
            }
            Nextafter => (next_steps(num(0)?, num(1)?, if args.len() == 2 { 1 } else { nat(2)? }), NumKind::Float),
            Isclose => {
                let (a, b) = (num(0)?, num(1)?);
                let (rel, abs) = (default(2, 1e-9)?, default(3, 0.0)?);
                if rel < 0.0 || abs < 0.0 {
                    return Err(EvalError::Math);
                }
                let difference = (a - b).abs();
                return Ok(Val::bool(a == b || (a.is_finite() && b.is_finite()
                    && (difference <= rel * a.abs() || difference <= rel * b.abs() || difference <= abs))));
            }
        };
        Ok(Val::Num(result, kind))
    }
}

/// The values iteration visits, borrowed where the value already holds them.
fn elements(value: &Val) -> Result<Cow<'_, [Val]>, EvalError> {
    match value.items() {
        Ok(items) => Ok(Cow::Borrowed(items)),
        Err(_) => Ok(Cow::Owned(value.clone().into_elements()?)),
    }
}

/// Indices of `keys` in stable ascending order by `<`, as `sorted`; ties
/// keep their order under `reverse` too.
pub(super) fn sorted(keys: &[Val], reverse: bool) -> Result<Vec<usize>, EvalError> {
    let mut out: Vec<usize> = Vec::with_capacity(keys.len());
    let mut failed = None;
    let mut insert = |index: usize| {
        let at = out.partition_point(|&kept| match keys[index].compare(CmpOp::Lt, &keys[kept]) {
            Ok(less) => !less,
            Err(error) => {
                failed = Some(error);
                true
            }
        });
        out.insert(at, index);
    };
    if reverse {
        (0..keys.len()).rev().for_each(&mut insert);
        out.reverse();
    } else {
        (0..keys.len()).for_each(&mut insert);
    }
    failed.map_or(Ok(out), Err)
}

pub(super) fn exact_integer(n: f64) -> Result<i64, EvalError> {
    if n.fract() == 0.0 && n >= i64::MIN as f64 && n < -(i64::MIN as f64) {
        Ok(n as i64)
    } else {
        Err(EvalError::Math)
    }
}

pub(super) fn round_digits(x: f64, digits: i64) -> Result<f64, EvalError> {
    if !x.is_finite() || digits > 323 {
        Ok(x)
    } else if digits < -308 {
        Ok(0.0_f64.copysign(x))
    } else if digits > 0 {
        // Formatting rounds the exact binary input to decimal digits, avoiding
        // a multiply that prematurely rounds values such as 2.675 to a tie.
        format!("{:.*}", digits as usize, x).parse().map_err(|_| EvalError::Math)
    } else {
        let scale = 10.0_f64.powi(-digits as i32);
        let rounded = (x / scale).round_ties_even() * scale;
        if rounded.is_finite() { Ok(rounded) } else { Err(EvalError::Math) }
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn compensated_sum(terms: impl Iterator<Item = Result<f64, EvalError>>) -> Result<f64, EvalError> {
    // Non-overlapping partial sums, as in CPython's math.fsum. The common
    // short-sequence case stays entirely on the stack.
    let mut partials = [0.0_f64; 32];
    let mut len = 0;
    let mut nonfinite = 0.0;
    let mut infinities = 0.0;
    for term in terms {
        let mut hi = term?;
        if !hi.is_finite() {
            nonfinite += hi;
            if hi.is_infinite() {
                infinities += hi;
            }
            continue;
        }
        let mut used = 0;
        for i in 0..len {
            let mut lo = partials[i];
            if hi.abs() < lo.abs() {
                std::mem::swap(&mut hi, &mut lo);
            }
            let x = hi + lo;
            let residual = lo - (x - hi);
            if residual != 0.0 {
                partials[used] = residual;
                used += 1;
            }
            hi = x;
        }
        if !hi.is_finite() || used == partials.len() {
            return Err(EvalError::Math);
        }
        partials[used] = hi;
        len = used + usize::from(hi != 0.0);
    }
    if infinities.is_nan() {
        return Err(EvalError::Math);
    }
    if nonfinite != 0.0 {
        return Ok(nonfinite);
    }
    let mut hi = 0.0;
    while len > 0 {
        len -= 1;
        let x = hi;
        let y = partials[len];
        hi = x + y;
        let lo = y - (hi - x);
        if lo != 0.0 {
            // Round correctly when the low partial is exactly half an ulp
            // and a still lower partial resolves the tie.
            if len > 0 && lo.is_sign_positive() == partials[len - 1].is_sign_positive() {
                let twice = lo * 2.0;
                let adjusted = hi + twice;
                if adjusted - hi == twice {
                    hi = adjusted;
                }
            }
            break;
        }
    }
    Ok(hi)
}

fn parse_int(text: &str, base: i64) -> Result<f64, EvalError> {
    if base != 0 && !(2..=36).contains(&base) {
        return Err(EvalError::Math);
    }
    let text = text.trim();
    let negative = text.starts_with('-');
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let prefix = match digits.as_bytes().get(..2) {
        Some(b"0b" | b"0B") => 2,
        Some(b"0o" | b"0O") => 8,
        Some(b"0x" | b"0X") => 16,
        _ => 0,
    };
    let prefixed = prefix != 0 && (base == 0 || prefix == base);
    let digits = if prefixed {
        digits[2..].strip_prefix('_').unwrap_or(&digits[2..])
    } else {
        digits
    };
    let radix = if prefixed { prefix } else if base == 0 { 10 } else { base };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return Err(EvalError::Math);
    }
    let mut value = 0.0_f64;
    for ch in digits.chars().filter(|&ch| ch != '_') {
        let digit = ch.to_digit(radix as u32).ok_or(EvalError::Math)?;
        value = value.mul_add(radix as f64, f64::from(digit));
    }
    if !value.is_finite() || (base == 0 && !prefixed && digits.starts_with('0') && value != 0.0) {
        return Err(EvalError::Math);
    }
    Ok(if negative { -value } else { value })
}

fn next_steps(x: f64, y: f64, steps: u64) -> f64 {
    if steps == 0 { return x; }
    if steps == 1 || x.is_nan() || y.is_nan() { return libm::nextafter(x, y); }
    let rank = |f: f64| {
        let bits = i128::from(f.to_bits() & !(1_u64 << 63));
        if f.is_sign_negative() { -bits } else { bits }
    };
    let (a, b) = (rank(x), rank(y));
    if u128::from(steps) >= a.abs_diff(b) { return y; }
    let result = a + if b < a { -i128::from(steps) } else { i128::from(steps) };
    let negative = result < 0 || (result == 0 && x.is_sign_negative());
    f64::from_bits(result.unsigned_abs() as u64 | (u64::from(negative) << 63))
}
