use super::{CmpOp, EvalError, Val, finish2, iterable_extremum};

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
}

impl Intrinsic {
    pub(super) fn eval(self, args: &[Val]) -> Result<Val, EvalError> {
        use Intrinsic::*;
        let num = |i: usize| args[i].as_num();
        let default = |i: usize, fallback| args.get(i).map_or(Ok(fallback), Val::as_num);
        let nat = |i| u64::try_from(exact_integer(num(i)?)?).map_err(|_| EvalError::Math);
        let pair = |a, b| Ok(Val::Seq(vec![Val::Num(a), Val::Num(b)], false));
        let result = match self {
            Len => args[0].len()? as f64,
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
                    value.trunc()
                } else {
                    value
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
                if correction.is_finite() { sum + correction } else { sum }
            }
            Fsum => compensated_sum(args[0].items()?.iter().map(Val::as_num))?,
            Prod => args[0].items()?.iter().try_fold(default(1, 1.0)?, |a, b| {
                let b = b.as_num()?;
                finish2(a * b, a, b)
            })?,
            Dist | Sumprod => {
                let (a, b) = (args[0].items()?, args[1].items()?);
                if a.len() != b.len() {
                    return Err(EvalError::Math);
                }
                let mut pairs = a.iter().zip(b).map(|(a, b)| Ok((a.as_num()?, b.as_num()?)));
                if matches!(self, Dist) {
                    pairs.try_fold(0.0_f64, |length, pair| {
                        let (a, b) = pair?;
                        Ok(length.hypot(a - b))
                    })?
                } else {
                    // Include the product residual, rather than compensating only
                    // for addition of the already rounded products.
                    compensated_sum(pairs.flat_map(|pair| match pair {
                        Ok((a, b)) => {
                            let high = a * b;
                            let low = if high.is_finite() { a.mul_add(b, -high) } else { 0.0 };
                            [Ok(high), Ok(low)]
                        }
                        Err(error) => [Err(error), Ok(0.0)],
                    }))?
                }
            }
            Factorial | Comb | Perm => {
                let n = nat(0)?;
                let mut k = if args.len() == 1 { n } else { nat(1)? };
                if k > n {
                    return Ok(Val::Num(0.0));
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
                if result < 2.0_f64.powi(53) { result.round() } else { result }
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
                a as f64
            }
            Frexp => {
                let (fraction, exponent) = libm::frexp(num(0)?);
                return pair(fraction, f64::from(exponent));
            }
            Modf => {
                let (fraction, integer) = libm::modf(num(0)?);
                return pair(fraction, integer);
            }
            Nextafter => next_steps(num(0)?, num(1)?, if args.len() == 2 { 1 } else { nat(2)? }),
            Isclose => {
                let (a, b) = (num(0)?, num(1)?);
                let (rel, abs) = (default(2, 1e-9)?, default(3, 0.0)?);
                if rel < 0.0 || abs < 0.0 {
                    return Err(EvalError::Math);
                }
                let difference = (a - b).abs();
                f64::from(a == b || (a.is_finite() && b.is_finite()
                    && (difference <= rel * a.abs() || difference <= rel * b.abs() || difference <= abs)))
            }
        };
        Ok(Val::Num(result))
    }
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
