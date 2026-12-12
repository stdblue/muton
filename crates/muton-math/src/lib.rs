//! High-performance numerical, trigonometric, integer, and statistical library for `muton.math`.
//!
//! Built as a standalone zero-IPC native Rust crate (`crates/muton-math`) directly backed by
//! hardware `f64` / `i64` instructions with zero external runtime overhead.

pub const PI: f64 = std::f64::consts::PI;
pub const E: f64 = std::f64::consts::E;
pub const TAU: f64 = std::f64::consts::TAU;

// ----------------------------------------------------------------------------
// Scalar floating-point operations
// ----------------------------------------------------------------------------

pub fn abs(x: f64) -> f64 {
    x.abs()
}

pub fn floor(x: f64) -> f64 {
    x.floor()
}

pub fn ceil(x: f64) -> f64 {
    x.ceil()
}

pub fn round(x: f64) -> f64 {
    x.round()
}

pub fn trunc(x: f64) -> f64 {
    x.trunc()
}

pub fn sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}

pub fn sqrt(x: f64) -> Result<f64, String> {
    if x < 0.0 {
        return Err(format!("muton.math:sqrt domain error for negative value {x}"));
    }
    Ok(x.sqrt())
}

pub fn cbrt(x: f64) -> f64 {
    x.cbrt()
}

pub fn exp(x: f64) -> f64 {
    x.exp()
}

pub fn ln(x: f64) -> Result<f64, String> {
    if x <= 0.0 {
        return Err(format!("muton.math:ln domain error for non-positive value {x}"));
    }
    Ok(x.ln())
}

pub fn log10(x: f64) -> Result<f64, String> {
    if x <= 0.0 {
        return Err(format!("muton.math:log10 domain error for non-positive value {x}"));
    }
    Ok(x.log10())
}

pub fn log2(x: f64) -> Result<f64, String> {
    if x <= 0.0 {
        return Err(format!("muton.math:log2 domain error for non-positive value {x}"));
    }
    Ok(x.log2())
}

pub fn sin(x: f64) -> f64 {
    x.sin()
}

pub fn cos(x: f64) -> f64 {
    x.cos()
}

pub fn tan(x: f64) -> f64 {
    x.tan()
}

pub fn asin(x: f64) -> Result<f64, String> {
    if !(-1.0..=1.0).contains(&x) {
        return Err(format!("muton.math:asin domain error for {x} (expected [-1, 1])"));
    }
    Ok(x.asin())
}

pub fn acos(x: f64) -> Result<f64, String> {
    if !(-1.0..=1.0).contains(&x) {
        return Err(format!("muton.math:acos domain error for {x} (expected [-1, 1])"));
    }
    Ok(x.acos())
}

pub fn atan(x: f64) -> f64 {
    x.atan()
}

pub fn atan2(y: f64, x: f64) -> f64 {
    y.atan2(x)
}

pub fn sinh(x: f64) -> f64 {
    x.sinh()
}

pub fn cosh(x: f64) -> f64 {
    x.cosh()
}

pub fn tanh(x: f64) -> f64 {
    x.tanh()
}

pub fn deg(rad: f64) -> f64 {
    rad.to_degrees()
}

pub fn rad(deg: f64) -> f64 {
    deg.to_radians()
}

pub fn pow(base: f64, exp: f64) -> f64 {
    base.powf(exp)
}

pub fn min(a: f64, b: f64) -> f64 {
    a.min(b)
}

pub fn max(a: f64, b: f64) -> f64 {
    a.max(b)
}

pub fn clamp(x: f64, lo: f64, hi: f64) -> Result<f64, String> {
    if lo > hi {
        return Err(format!("muton.math:clamp invalid bounds [{lo}, {hi}]"));
    }
    Ok(x.clamp(lo, hi))
}

// ----------------------------------------------------------------------------
// Integer math
// ----------------------------------------------------------------------------

pub fn gcd(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

pub fn lcm(a: i64, b: i64) -> i64 {
    if a == 0 || b == 0 {
        return 0;
    }
    (a / gcd(a, b)).abs().saturating_mul(b.abs())
}

pub fn factorial(n: i64) -> Result<i64, String> {
    if !(0..=20).contains(&n) {
        return Err(format!(
            "muton.math:factorial out of i64 range (expected 0..=20, got {n})"
        ));
    }
    let mut acc: i64 = 1;
    for k in 2..=n {
        acc *= k;
    }
    Ok(acc)
}

// ----------------------------------------------------------------------------
// Vector & statistical operations (pipeline-friendly on numeric arrays)
// ----------------------------------------------------------------------------

pub fn sum(xs: &[f64]) -> f64 {
    xs.iter().copied().sum()
}

pub fn mean(xs: &[f64]) -> Result<f64, String> {
    if xs.is_empty() {
        return Err("muton.math:mean requires a non-empty array".to_string());
    }
    Ok(sum(xs) / xs.len() as f64)
}

pub fn median(xs: &[f64]) -> Result<f64, String> {
    if xs.is_empty() {
        return Err("muton.math:median requires a non-empty array".to_string());
    }
    let mut sorted = xs.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Ok(sorted[mid])
    } else {
        Ok((sorted[mid - 1] + sorted[mid]) * 0.5)
    }
}

pub fn variance(xs: &[f64]) -> Result<f64, String> {
    let m = mean(xs)?;
    let sq_sum: f64 = xs.iter().map(|x| (x - m) * (x - m)).sum();
    Ok(sq_sum / xs.len() as f64)
}

pub fn stddev(xs: &[f64]) -> Result<f64, String> {
    Ok(variance(xs)?.sqrt())
}

pub fn min_all(xs: &[f64]) -> Result<f64, String> {
    xs.iter()
        .copied()
        .reduce(f64::min)
        .ok_or_else(|| "muton.math:min_all requires a non-empty array".to_string())
}

pub fn max_all(xs: &[f64]) -> Result<f64, String> {
    xs.iter()
        .copied()
        .reduce(f64::max)
        .ok_or_else(|| "muton.math:max_all requires a non-empty array".to_string())
}

pub fn dot(a: &[f64], b: &[f64]) -> Result<f64, String> {
    if a.len() != b.len() {
        return Err(format!(
            "muton.math:dot dimension mismatch ({} vs {})",
            a.len(),
            b.len()
        ));
    }
    Ok(a.iter().zip(b.iter()).map(|(x, y)| x * y).sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_integer_and_vector_math() {
        assert!((sqrt(9.0).unwrap() - 3.0).abs() < 1e-12);
        assert!(sqrt(-1.0).is_err());
        assert_eq!(gcd(48, 18), 6);
        assert_eq!(lcm(12, 18), 36);
        assert_eq!(factorial(5).unwrap(), 120);
        assert!((mean(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]).unwrap() - 5.0).abs() < 1e-12);
        assert!((stddev(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]).unwrap() - 2.0).abs() < 1e-12);
        assert!((median(&[10.0, 2.0, 8.0, 4.0]).unwrap() - 6.0).abs() < 1e-12);
        assert!((dot(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]).unwrap() - 32.0).abs() < 1e-12);
    }
}
