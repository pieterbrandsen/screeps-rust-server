//! ECMAScript `Number.prototype.toString(10)` formatting (ECMA-262 §6.1.6.1.20).
//!
//! Zero-dependency exact-shortest round-trip formatter using Rust's standard
//! Ryu/shortest `f64::fmt` digits + ECMA-262 exponent formatting rules:
//! - `-0.0` -> `"0"`
//! - `NaN` -> `"NaN"`, `±Infinity` -> `"Infinity"` / `"-Infinity"`
//! - Fixed notation when `-6 <= e < 21` (`1e-6` -> `"0.000001"`, `1e20` -> `"100000000000000000000"`)
//! - Exponential notation otherwise (`1e-7` -> `"1e-7"`, `1e21` -> `"1e+21"`, `1.5e25` -> `"1.5e+25"`)

/// Writes a whole number that a `f64` holds exactly. Returns false for any other number.
fn write_whole(out: &mut String, n: f64) -> bool {
    if n.fract() != 0.0 || n.abs() >= 9_007_199_254_740_992.0 {
        return false;
    }
    let mut left = n.abs() as u64;
    let mut digits = [0u8; 16];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 {
            break;
        }
    }
    if n < 0.0 {
        out.push('-');
    }
    digits[at..].iter().for_each(|d| out.push(*d as char));
    true
}

/// Adds a number to `out` as `JSON.stringify` writes it.
pub fn write_json_number(out: &mut String, n: f64) {
    if !write_whole(out, n) {
        out.push_str(&format_json_number(n));
    }
}

pub fn format_js_number(n: f64) -> String {
    let mut whole = String::new();
    if write_whole(&mut whole, n) {
        return whole;
    }
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }
    if n.is_infinite() {
        return if n.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }

    let neg = n.is_sign_negative();
    let abs = n.abs();

    // Rust's Display for f64 uses shortest exact round-trip representation (ECMA-262 requirement).
    // Note: Rust formats without exponent for normal floats like `1e20` and with `e` for very large/small.
    let s = format!("{abs:e}");
    let (mant, exp_str) = s.split_once('e').unwrap();
    let exp: i32 = exp_str.parse().unwrap();

    // Strip decimal point from mantissa to obtain significant digits.
    let mut digits = String::with_capacity(mant.len());
    for b in mant.bytes() {
        if b != b'.' {
            digits.push(b as char);
        }
    }
    // Trim any trailing zeros (safety).
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }

    let k = digits.len() as i32;
    let n_exp = exp + 1; // ECMA-262: value = 0.<digits> * 10^n_exp

    let mut out = String::with_capacity(k as usize + 12);
    if neg {
        out.push('-');
    }

    if k <= n_exp && n_exp <= 21 {
        // Case 6: integer with trailing zeros
        out.push_str(&digits);
        for _ in 0..(n_exp - k) {
            out.push('0');
        }
    } else if 0 < n_exp && n_exp <= 21 {
        // Case 7: decimal point inside digits
        let split = n_exp as usize;
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    } else if -6 < n_exp && n_exp <= 0 {
        // Case 8: 0.000...<digits>
        out.push_str("0.");
        for _ in 0..(-n_exp) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        // Cases 9-10: exponential notation
        if k == 1 {
            out.push_str(&digits);
        } else {
            out.push_str(&digits[..1]);
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        let e = n_exp - 1;
        if e >= 0 {
            out.push('+');
            out.push_str(&e.to_string());
        } else {
            out.push_str(&e.to_string());
        }
    }
    out
}

/// Formats a finite JS number suitable for `JSON.stringify` (`NaN`/`±Infinity` -> `"null"`).
pub fn format_json_number(n: f64) -> String {
    if n.is_finite() {
        format_js_number(n)
    } else {
        "null".to_string()
    }
}

/// ECMAScript `ToInt32` (`value | 0`).
#[inline]
pub fn to_int32(n: f64) -> i32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let int = n.trunc();
    // Modulo 2^32 in [-2^32, 2^32]
    let rem = int.rem_euclid(4294967296.0);
    let u = rem as u32;
    u as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecma_number_vectors() {
        assert_eq!(format_js_number(-0.0), "0");
        assert_eq!(format_js_number(0.0), "0");
        assert_eq!(format_js_number(f64::NAN), "NaN");
        assert_eq!(format_js_number(f64::INFINITY), "Infinity");
        assert_eq!(format_js_number(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(format_js_number(1.0), "1");
        assert_eq!(format_js_number(-42.5), "-42.5");
        assert_eq!(format_js_number(1e-6), "0.000001");
        assert_eq!(format_js_number(1e-7), "1e-7");
        assert_eq!(format_js_number(1e20), "100000000000000000000");
        assert_eq!(format_js_number(1e21), "1e+21");
        assert_eq!(format_js_number(1.5e25), "1.5e+25");
        assert_eq!(format_js_number(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(format_json_number(f64::NAN), "null");
        assert_eq!(format_json_number(f64::INFINITY), "null");
        for (n, text) in [
            (-0.0, "0"), (7.0, "7"), (-120.0, "-120"), (9007199254740991.0, "9007199254740991"),
            (9007199254740992.0, "9007199254740992"), (-9007199254740994.0, "-9007199254740994"), (0.5, "0.5"),
            (f64::NAN, "null"), (f64::NEG_INFINITY, "null"),
        ] {
            let mut out = String::from("=");
            write_json_number(&mut out, n);
            assert_eq!(out, format!("={text}"));
        }
        assert_eq!(to_int32(4294967297.9), 1);
        assert_eq!(to_int32(-1.5), -1);
        assert_eq!(to_int32(f64::NAN), 0);
    }
}
