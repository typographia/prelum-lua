//! `string.format`: C's `printf` conversions over Lua values.
//!
//! `piccolo` ships no `string.format` and pgf's binding writes every
//! coordinate through it (`string.format("%.12fpt", x)`), so this is the
//! conversion set of Lua 5.4's `lstrlib.c`: the flags `-+ #0`, a width, a
//! precision, and the `cdiuoxXfFeEgGaqsp%` conversions.  The number
//! formatting is done here rather than through Rust's `{}` because C's
//! printf and Rust's `Display` disagree exactly where TeX output would
//! notice: `%e` writes two exponent digits and `%g` trims zeros.
//!
//! Two conversions are deliberately smaller than the reference: `%p` prints
//! a type name instead of an address, because an address would make the
//! page depend on the run, and `%s` of a table is an error rather than
//! `table: 0x...`, for the same reason.

use piccolo::{Callback, CallbackReturn, Context, Error, IntoValue, Value};

/// Register the formatting half of the `string` library.
pub(crate) fn register<'gc>(ctx: Context<'gc>, string: piccolo::Table<'gc>) {
    string.set_field(
        ctx,
        "format",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let spec = match args.first() {
                Some(Value::String(text)) => *text,
                Some(value @ (Value::Integer(_) | Value::Number(_))) => {
                    ctx.intern(value.display().to_string().as_bytes())
                }
                Some(value) => {
                    return Err(raised(
                        ctx,
                        format!(
                            "bad argument #1 to 'format' (string expected, got {})",
                            value.type_name()
                        ),
                    ))
                }
                None => {
                    return Err(raised(
                        ctx,
                        "bad argument #1 to 'format' (string expected, got no value)".to_string(),
                    ))
                }
            };
            let out = format(ctx, spec.as_bytes(), &args[1..])?;
            stack.push_back(ctx.intern(&out).into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
}

fn raised<'gc>(ctx: Context<'gc>, message: String) -> Error<'gc> {
    message.into_value(ctx).into()
}

/// The flags of one conversion.
#[derive(Default, Clone, Copy)]
struct Flags {
    left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    zero: bool,
}

/// One formatted piece: a prefix (sign, `0x`) and a body.
#[derive(Default)]
struct Item {
    prefix: Vec<u8>,
    body: Vec<u8>,
}

/// Format a Lua `string.format` call.
fn format<'gc>(ctx: Context<'gc>, spec: &[u8], args: &[Value<'gc>]) -> Result<Vec<u8>, Error<'gc>> {
    let mut out = Vec::with_capacity(spec.len() + 16);
    let mut at = 0;
    let mut arg = 0;
    while at < spec.len() {
        let byte = spec[at];
        at += 1;
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        if spec.get(at).copied() == Some(b'%') {
            out.push(b'%');
            at += 1;
            continue;
        }
        let mut flags = Flags::default();
        loop {
            match spec.get(at).copied() {
                Some(b'-') => flags.left = true,
                Some(b'+') => flags.plus = true,
                Some(b' ') => flags.space = true,
                Some(b'#') => flags.alternate = true,
                Some(b'0') => flags.zero = true,
                _ => break,
            }
            at += 1;
        }
        let mut width = 0usize;
        while let Some(digit) = spec.get(at).copied().and_then(decimal) {
            width = width.saturating_mul(10).saturating_add(digit);
            at += 1;
        }
        let mut precision = None;
        if spec.get(at).copied() == Some(b'.') {
            at += 1;
            let mut value = 0usize;
            while let Some(digit) = spec.get(at).copied().and_then(decimal) {
                value = value.saturating_mul(10).saturating_add(digit);
                at += 1;
            }
            precision = Some(value);
        }
        let Some(conversion) = spec.get(at).copied() else {
            return Err(raised(ctx, "invalid format (conversion missing)".to_string()));
        };
        at += 1;
        let Some(value) = args.get(arg).copied() else {
            return Err(raised(
                ctx,
                format!("bad argument #{} to 'format' (no value)", arg + 2),
            ));
        };
        arg += 1;
        let mut item = Item::default();
        match conversion {
            b'c' => {
                let code = integer(ctx, value, arg)?;
                item.body.push((code as u32 & 0xff) as u8);
            }
            b'd' | b'i' | b'u' | b'o' | b'x' | b'X' => {
                let number = integer(ctx, value, arg)?;
                let mut body = match conversion {
                    b'd' | b'i' => number.unsigned_abs().to_string(),
                    b'u' => (number as u64).to_string(),
                    b'o' => format!("{:o}", number as u64),
                    b'x' => format!("{:x}", number as u64),
                    _ => format!("{:X}", number as u64),
                };
                match conversion {
                    b'd' | b'i' => {
                        if number < 0 {
                            item.prefix.push(b'-');
                        } else if flags.plus {
                            item.prefix.push(b'+');
                        } else if flags.space {
                            item.prefix.push(b' ');
                        }
                    }
                    b'o' if flags.alternate && !body.starts_with('0') => item.prefix.push(b'0'),
                    b'x' if flags.alternate => item.prefix.extend_from_slice(b"0x"),
                    b'X' if flags.alternate => item.prefix.extend_from_slice(b"0X"),
                    _ => {}
                }
                if let Some(precision) = precision {
                    while body.len() < precision {
                        body.insert(0, '0');
                    }
                }
                item.body = body.into_bytes();
            }
            b'f' | b'F' => {
                let number = number(ctx, value, arg)?;
                let body = fixed(number.abs(), precision.unwrap_or(6), conversion == b'F');
                sign(&mut item, number, flags);
                item.body = body.into_bytes();
            }
            b'e' | b'E' => {
                let number = number(ctx, value, arg)?;
                let body = exponent(number.abs(), precision.unwrap_or(6), conversion == b'E');
                sign(&mut item, number, flags);
                item.body = body.into_bytes();
            }
            b'g' | b'G' => {
                let number = number(ctx, value, arg)?;
                let body = general(
                    number.abs(),
                    precision.unwrap_or(6),
                    conversion == b'G',
                    flags.alternate,
                );
                sign(&mut item, number, flags);
                item.body = body.into_bytes();
            }
            b'a' | b'A' => {
                let number = number(ctx, value, arg)?;
                let body = hex_float(number.abs(), conversion == b'A', precision);
                sign(&mut item, number, flags);
                item.body = body.into_bytes();
            }
            b's' => {
                let mut body = string_body(ctx, value, arg)?;
                if let Some(precision) = precision {
                    body.truncate(precision);
                }
                if (width > 0 || precision.is_some()) && body.contains(&0) {
                    return Err(raised(
                        ctx,
                        format!("bad argument #{} to 'format' (string contains zeros)", arg + 1),
                    ));
                }
                item.body = body;
            }
            b'q' => {
                if width > 0 || precision.is_some() || flags.plus || flags.space || flags.alternate {
                    return Err(raised(
                        ctx,
                        "specifier '%q' cannot have modifiers".to_string(),
                    ));
                }
                item.body = quoted(ctx, value, arg)?;
            }
            b'p' => match value {
                Value::Nil => item.body = b"(null)".to_vec(),
                other => item.body = format!("<{}>", other.type_name()).into_bytes(),
            },
            other => {
                return Err(raised(
                    ctx,
                    format!("invalid conversion '%{}' to 'format'", other as char),
                ))
            }
        }
        let zero = flags.zero && precision.is_none() && !flags.left;
        pad(&mut out, &item, width, flags.left, zero);
    }
    Ok(out)
}

fn decimal(byte: u8) -> Option<usize> {
    byte.is_ascii_digit().then(|| usize::from(byte - b'0'))
}

/// `luaL_checkinteger`.
fn integer<'gc>(ctx: Context<'gc>, value: Value<'gc>, arg: usize) -> Result<i64, Error<'gc>> {
    match value {
        Value::Integer(number) => Ok(number),
        Value::Number(number) if number.fract() == 0.0 && number.is_finite() => Ok(number as i64),
        Value::Number(_) => Err(raised(
            ctx,
            format!(
                "bad argument #{} to 'format' (number has no integer representation)",
                arg + 2
            ),
        )),
        Value::String(text) => core::str::from_utf8(text.as_bytes())
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .ok_or_else(|| {
                raised(
                    ctx,
                    format!(
                        "bad argument #{} to 'format' (number expected, got string)",
                        arg + 2
                    ),
                )
            }),
        other => Err(raised(
            ctx,
            format!(
                "bad argument #{} to 'format' (number expected, got {})",
                arg + 2,
                other.type_name()
            ),
        )),
    }
}

/// `luaL_checknumber`.
fn number<'gc>(ctx: Context<'gc>, value: Value<'gc>, arg: usize) -> Result<f64, Error<'gc>> {
    match value {
        Value::Integer(number) => Ok(number as f64),
        Value::Number(number) => Ok(number),
        Value::String(text) => core::str::from_utf8(text.as_bytes())
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .ok_or_else(|| {
                raised(
                    ctx,
                    format!(
                        "bad argument #{} to 'format' (number expected, got string)",
                        arg + 2
                    ),
                )
            }),
        other => Err(raised(
            ctx,
            format!(
                "bad argument #{} to 'format' (number expected, got {})",
                arg + 2,
                other.type_name()
            ),
        )),
    }
}

/// What `%s` writes for a value.
fn string_body<'gc>(
    ctx: Context<'gc>,
    value: Value<'gc>,
    arg: usize,
) -> Result<Vec<u8>, Error<'gc>> {
    match value {
        Value::String(text) => Ok(text.as_bytes().to_vec()),
        Value::Integer(number) => Ok(number.to_string().into_bytes()),
        Value::Number(number) => Ok(number.to_string().into_bytes()),
        Value::Boolean(flag) => Ok(if flag { b"true".to_vec() } else { b"false".to_vec() }),
        Value::Nil => Ok(b"nil".to_vec()),
        other => Err(raised(
            ctx,
            format!(
                "bad argument #{} to 'format' (value has no literal form, a {})",
                arg + 2,
                other.type_name()
            ),
        )),
    }
}

/// The sign/space of a float conversion.
fn sign(item: &mut Item, number: f64, flags: Flags) {
    if number.is_sign_negative() {
        item.prefix.push(b'-');
    } else if flags.plus {
        item.prefix.push(b'+');
    } else if flags.space {
        item.prefix.push(b' ');
    }
}

/// What `%q` writes for a value: a literal Lua reads back.
fn quoted<'gc>(ctx: Context<'gc>, value: Value<'gc>, arg: usize) -> Result<Vec<u8>, Error<'gc>> {
    Ok(match value {
        Value::String(text) => quote_string(text.as_bytes()),
        Value::Integer(number) => {
            if number == i64::MIN {
                format!("0x{:x}", number).into_bytes()
            } else {
                number.to_string().into_bytes()
            }
        }
        Value::Number(number) => quote_number(number).into_bytes(),
        Value::Nil => b"nil".to_vec(),
        Value::Boolean(flag) => (if flag { "true" } else { "false" }).as_bytes().to_vec(),
        other => {
            return Err(raised(
                ctx,
                format!(
                    "bad argument #{} to 'format' (value has no literal form, a {})",
                    arg + 2,
                    other.type_name()
                ),
            ))
        }
    })
}

fn quote_string(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 2);
    out.push(b'"');
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'"' | b'\\' | b'\n' => {
                out.push(b'\\');
                out.push(byte);
            }
            0..=31 | 127 => {
                let next_is_digit = bytes.get(index + 1).is_some_and(u8::is_ascii_digit);
                let escape = if next_is_digit {
                    format!("\\{byte:03}")
                } else {
                    format!("\\{byte}")
                };
                out.extend_from_slice(escape.as_bytes());
            }
            _ => out.push(byte),
        }
    }
    out.push(b'"');
    out
}

/// A float as a literal: hexadecimal (exact), or the two names for `inf`.
fn quote_number(number: f64) -> String {
    if number.is_infinite() {
        return if number.is_sign_negative() {
            "-1e9999".to_string()
        } else {
            "1e9999".to_string()
        };
    }
    if number.is_nan() {
        return "(0/0)".to_string();
    }
    let mut out = String::new();
    if number.is_sign_negative() {
        out.push('-');
    }
    out.push_str(&hex_float(number.abs(), false, None));
    out
}

/// `%f`/`%F`: fixed digits after the point.
fn fixed(number: f64, precision: usize, upper: bool) -> String {
    if !number.is_finite() {
        return special(number, upper);
    }
    format!("{:.*}", precision, number)
}

/// `%e`/`%E`: a normalized mantissa and a signed, two-digit exponent.
fn exponent(number: f64, precision: usize, upper: bool) -> String {
    if !number.is_finite() {
        return special(number, upper);
    }
    let formatted = format!("{:.*e}", precision, number);
    let (mantissa, exponent) = formatted
        .split_once('e')
        .expect("Rust always writes an exponent");
    let exponent: i32 = exponent.parse().expect("an exponent is an integer");
    let sign = if exponent < 0 { '-' } else { '+' };
    let mut out = format!("{mantissa}e{sign}{:02}", exponent.abs());
    if upper {
        out.make_ascii_uppercase();
    }
    out
}

/// `%g`/`%G`: six significant digits unless told otherwise, zeros trimmed.
fn general(number: f64, precision: usize, upper: bool, alternate: bool) -> String {
    if !number.is_finite() {
        return special(number, upper);
    }
    let precision = precision.max(1);
    if number == 0.0 {
        return if alternate {
            format!("{:.1$}", 0.0, precision - 1)
        } else {
            "0".to_string()
        };
    }
    let probe = format!("{number:.*e}", precision - 1);
    let exponent: i32 = probe
        .split_once('e')
        .expect("Rust always writes an exponent")
        .1
        .parse()
        .expect("an exponent is an integer");
    if exponent < -4 || exponent >= precision as i32 {
        let out = exponent_like(number, precision - 1, upper);
        if alternate {
            out
        } else {
            trim_exponent_zeros(&out)
        }
    } else {
        let decimals = (precision as i32 - 1 - exponent).max(0) as usize;
        let out = format!("{:.*}", decimals, number);
        if alternate {
            out
        } else {
            trim_zeros(&out)
        }
    }
}

fn exponent_like(number: f64, precision: usize, upper: bool) -> String {
    exponent(number, precision, upper)
}

fn trim_zeros(text: &str) -> String {
    if !text.contains('.') {
        return text.to_string();
    }
    let trimmed = text.trim_end_matches('0');
    trimmed.trim_end_matches('.').to_string()
}

fn trim_exponent_zeros(text: &str) -> String {
    match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => {
            let separator = if text.contains('E') { 'E' } else { 'e' };
            format!("{}{separator}{exponent}", trim_zeros(mantissa))
        }
        None => trim_zeros(text),
    }
}

/// `%a`/`%A`: the exact hexadecimal form, a leading digit then a hex fraction.
fn hex_float(number: f64, upper: bool, precision: Option<usize>) -> String {
    if !number.is_finite() {
        return special(number, upper);
    }
    let mut out = String::new();
    if number == 0.0 {
        out.push_str("0x0");
        if let Some(precision) = precision.filter(|p| *p > 0) {
            out.push('.');
            out.extend(std::iter::repeat_n('0', precision));
        }
        out.push_str("p+0");
    } else {
        let (mut mantissa, mut exponent) = frexp(number);
        mantissa *= 2.0;
        let first = mantissa.floor();
        mantissa -= first;
        exponent -= 1;
        let mut fraction = String::new();
        while mantissa > 0.0 {
            mantissa *= 16.0;
            let digit = mantissa.floor();
            mantissa -= digit;
            fraction.push(hex_digit(digit as u32));
        }
        if let Some(precision) = precision {
            fraction.truncate(precision);
            while fraction.len() < precision {
                fraction.push('0');
            }
        }
        out.push_str("0x");
        out.push(hex_digit(first as u32));
        if !fraction.is_empty() {
            out.push('.');
            out.push_str(&fraction);
        }
        out.push('p');
        out.push(if exponent < 0 { '-' } else { '+' });
        out.push_str(&exponent.unsigned_abs().to_string());
    }
    if upper {
        out.make_ascii_uppercase();
    }
    out
}

fn hex_digit(digit: u32) -> char {
    char::from_digit(digit, 16).unwrap_or('?')
}

/// `frexp`: `x = m * 2^e` with `0.5 <= m < 1`.
fn frexp(number: f64) -> (f64, i32) {
    if number == 0.0 || !number.is_finite() {
        return (number, 0);
    }
    let bits = number.abs().to_bits();
    let raw = ((bits >> 52) & 0x7ff) as i32;
    if raw == 0 {
        let scaled = number * (1u64 << 54) as f64;
        let (mantissa, exponent) = frexp(scaled);
        return (mantissa, exponent - 54);
    }
    let exponent = raw - 1022;
    let mantissa = f64::from_bits((bits & !(0x7ffu64 << 52)) | (1022u64 << 52));
    (if number < 0.0 { -mantissa } else { mantissa }, exponent)
}

/// The names C's printf gives the two non-finite values.
fn special(number: f64, upper: bool) -> String {
    let name = if number.is_nan() { "nan" } else { "inf" };
    if upper {
        name.to_ascii_uppercase()
    } else {
        name.to_string()
    }
}

/// Append one item, padded to the width as the flags ask.
fn pad(out: &mut Vec<u8>, item: &Item, width: usize, left: bool, zero: bool) {
    let used = item.prefix.len() + item.body.len();
    let padding = width.saturating_sub(used);
    if left {
        out.extend_from_slice(&item.prefix);
        out.extend_from_slice(&item.body);
        out.resize(out.len() + padding, b' ');
    } else if zero {
        out.extend_from_slice(&item.prefix);
        out.resize(out.len() + padding, b'0');
        out.extend_from_slice(&item.body);
    } else {
        out.resize(out.len() + padding, b' ');
        out.extend_from_slice(&item.prefix);
        out.extend_from_slice(&item.body);
    }
}

