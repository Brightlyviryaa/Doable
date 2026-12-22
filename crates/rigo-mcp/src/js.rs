//! The few JavaScript conversions the original output depends on.

use serde_json::Value;

/// `String(value ?? "")`, except that objects become JSON.
pub fn string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Number(number) => match number.as_i64() {
            Some(whole) => whole.to_string(),
            None => decimal(number.as_f64().unwrap_or_default()),
        },
        other => other.to_string(),
    }
}

pub fn decimal(number: f64) -> String {
    ryu_js::Buffer::new().format(number).to_owned()
}

pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64() != Some(0.0),
        _ => true,
    }
}

/// `Number(text)`, or `None` for what is not one.
pub fn number(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0.0);
    }
    // Rust also reads "inf" and "nan".
    let plain = text.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b));
    plain.then(|| text.parse().ok()).flatten().filter(|number: &f64| number.is_finite())
}

/// `number.toFixed(digits)`: unlike Rust's, it rounds an exact half up.
pub fn fixed(number: f64, digits: usize) -> String {
    if number.abs() >= 1e21 {
        return decimal(number);
    }
    // An f64 has at most 1074 decimals, so this is its exact value.
    let exact = format!("{:.1074}", number.abs());
    let cut = exact.len() - 1074 + digits;
    let half = exact[cut..].starts_with('5') && exact[cut + 1..].bytes().all(|b| b == b'0');
    let rounded = if half {
        // One step up in the first digit that is dropped cannot change others.
        let nudged = format!("{}6", &exact[..cut]).parse().unwrap_or(number.abs());
        format!("{nudged:.digits$}")
    } else {
        format!("{:.digits$}", number.abs())
    };
    let sign = if number < 0.0 { "-" } else { "" };
    format!("{sign}{rounded}")
}

/// `number.toLocaleString()` in English: groups of three, up to 3 decimals.
/// It rounds the shortest form of the number, not its exact value.
pub fn grouped(number: f64) -> String {
    let text = if number.abs() < 1e21 { decimal(number.abs()) } else { format!("{:.0}", number.abs()) };
    let (whole, decimals) = text.split_once('.').unwrap_or((&text, ""));
    // Numbers below 1e-6 are written with an exponent, and round to zero.
    let (whole, decimals) = if text.contains('e') { ("0", "") } else { (whole, decimals) };
    let mut digits = format!("{whole}{:0<3}", &decimals[..decimals.len().min(3)]).into_bytes();
    if decimals.as_bytes().get(3).is_some_and(|digit| *digit >= b'5') {
        let mut at = digits.len();
        loop {
            if at == 0 {
                digits.insert(0, b'1');
                break;
            }
            at -= 1;
            if digits[at] < b'9' {
                digits[at] += 1;
                break;
            }
            digits[at] = b'0';
        }
    }
    let digits: String = digits.into_iter().map(char::from).collect();
    let (whole, decimals) = digits.split_at(digits.len() - 3);
    let mut out = String::from(if number < 0.0 { "-" } else { "" });
    for (index, digit) in whole.char_indices() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    let decimals = decimals.trim_end_matches('0');
    if !decimals.is_empty() {
        out.push('.');
        out.push_str(decimals);
    }
    out
}

/// The first `units` UTF-16 units, without splitting a character.
pub fn cut(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (index, char) in text.char_indices() {
        used += char.len_utf16();
        if used > units {
            return &text[..index];
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_look_as_in_javascript() {
        for (value, expected) in [
            (json!(1), "1"),
            (json!(1.0), "1"),
            (json!(0.1), "0.1"),
            (json!(1e21), "1e+21"),
            (json!(-2.50), "-2.5"),
        ] {
            assert_eq!(string(&value), expected);
        }
        for (number, digits, expected) in [
            (0.125, 2, "0.13"),
            (2.5, 0, "3"),
            (-2.5, 0, "-3"),
            (2.675, 2, "2.67"),
            (1.005, 2, "1.00"),
            (0.5, 0, "1"),
            (12.0, 1, "12.0"),
            (1e21, 2, "1e+21"),
        ] {
            assert_eq!(fixed(number, digits), expected, "{number}");
        }
        for (number, expected) in [
            (1_234_567.891, "1,234,567.891"),
            (0.5, "0.5"),
            (-1000.0, "-1,000"),
            (999.0, "999"),
            (0.0, "0"),
            (1235567.8915, "1,235,567.892"),
            (999.9996, "1,000"),
            (1.0005, "1.001"),
            (1e-7, "0"),
            (1e21, "1,000,000,000,000,000,000,000"),
        ] {
            assert_eq!(grouped(number), expected);
        }
    }

    #[test]
    fn text_as_numbers() {
        assert_eq!(number(" 12.5 "), Some(12.5));
        assert_eq!(number(""), Some(0.0));
        for text in ["abc", "inf", "nan", "1e999", "1 2"] {
            assert_eq!(number(text), None, "{text}");
        }
    }

    #[test]
    fn cutting_keeps_characters_whole() {
        assert_eq!(cut("a😀b", 2), "a");
        assert_eq!(cut("a😀b", 3), "a😀");
        assert_eq!(cut("ab", 9), "ab");
    }
}
