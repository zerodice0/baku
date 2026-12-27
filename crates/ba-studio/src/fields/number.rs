struct Expression<'a>(&'a str);

impl<'a> Expression<'a> {
    fn token(&mut self, token: &str) -> bool {
        self.0 = self.0.trim_start();
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn sum(&mut self) -> Option<f64> {
        let mut value = self.product()?;
        loop {
            if self.token("+") {
                value += self.product()?;
            } else if self.token("-") {
                value -= self.product()?;
            } else {
                return Some(value);
            }
        }
    }

    fn product(&mut self) -> Option<f64> {
        let mut value = self.signed()?;
        loop {
            if self.token("*") {
                value *= self.signed()?;
            } else if self.token("/") {
                value /= self.signed()?;
            } else if self.token("%") {
                value %= self.signed()?;
            } else {
                return Some(value);
            }
        }
    }

    fn signed(&mut self) -> Option<f64> {
        if self.token("-") {
            return Some(-self.signed()?);
        }
        if self.token("+") {
            return self.signed();
        }
        let value = self.atom()?;
        if self.token("**") || self.token("^") {
            Some(value.powf(self.signed()?))
        } else {
            Some(value)
        }
    }

    fn atom(&mut self) -> Option<f64> {
        if self.token("(") {
            let value = self.sum()?;
            return self.token(")").then_some(value);
        }
        for (symbol, value) in [("pi", std::f64::consts::PI), ("tau", std::f64::consts::TAU), ("e", std::f64::consts::E)] {
            if self.token(symbol) {
                return Some(value);
            }
        }
        let mut end = 0;
        let bytes = self.0.as_bytes();
        while bytes.get(end).is_some_and(|b| b.is_ascii_digit() || *b == b'.') {
            end += 1;
        }
        if end == 0 {
            return None;
        }
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            end += 1;
            if matches!(bytes.get(end), Some(b'-' | b'+')) {
                end += 1;
            }
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
        }
        let (number, rest) = self.0.split_at(end);
        self.0 = rest;
        number.parse().ok()
    }
}

pub(crate) fn expression(input: &str, scale: f64, unit: &str) -> Option<f64> {
    let text = input.trim();
    let (text, factor) = match unit {
        "ROTATION" => text.strip_suffix("rad").map(|v| (v, 1.0))
            .or_else(|| text.strip_suffix("deg").or_else(|| text.strip_suffix('°')).map(|v| (v, scale)))
            .unwrap_or((text, scale)),
        "LENGTH" if scale != 1.0 => (text, scale),
        "LENGTH" => [("mm", 0.001), ("cm", 0.01), ("km", 1000.0), ("m", 1.0)]
            .into_iter().find_map(|(label, factor)| text.strip_suffix(label).map(|v| (v, factor)))
            .unwrap_or((text, scale)),
        "PERCENTAGE" => (text.strip_suffix('%').unwrap_or(text), scale),
        _ => (text, scale),
    };
    let mut expression = Expression(text);
    let value = expression.sum()? * factor;
    (expression.0.trim().is_empty() && value.is_finite()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::expression;

    #[test]
    fn parses_arithmetic_precedence_and_rotation_units() {
        assert_eq!(expression("-2**2 + (3+1)*2^3 - 1e+1", 1.0, "NONE"), Some(18.0));
        assert_eq!(expression("180/2°", std::f64::consts::PI / 180.0, "ROTATION"), Some(std::f64::consts::FRAC_PI_2));
        assert_eq!(expression("pi/2 rad", std::f64::consts::PI / 180.0, "ROTATION"), Some(std::f64::consts::FRAC_PI_2));
        assert_eq!(expression("1 / 0", 1.0, "NONE"), None);
        assert_eq!(expression("2 +", 1.0, "NONE"), None);
    }
}
