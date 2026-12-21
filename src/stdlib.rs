//! The standard-library pieces `piccolo` does not ship.
//!
//! Three libraries are missing from the reference VM at the pin this crate
//! uses, and a LuaTeX document expects all of them: `os` (`os.clock` times
//! pgf's layouts), `utf8` (Lua 5.3's, which LuaTeX has), and the base
//! `load`.  The pattern and format halves of `string` live in
//! `pattern.rs`/`format.rs`; this is everything else, installed once into
//! the globals.
//!
//! The scope is LuaTeX's, not a shell's: `os` has no `exit`, `remove`,
//! `rename` or `tmpname`, and times are UTC so that `os.date` does not read
//! the machine's zone.  A document that asks for a file is asking the host,
//! and the host's answer is `kpse`/`loadfile`.

use core::cell::RefCell;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use piccolo::{
    Callback, CallbackReturn, Closure, Context, Error, FromValue, IntoValue, String as LuaString,
    Table, Value,
};

type Reads = Rc<RefCell<Vec<(String, Option<String>)>>>;

/// A machine fact a previous run recorded, when this run is a replay.
fn recorded(reads: &Reads, name: &str) -> Option<Option<String>> {
    reads
        .borrow()
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

/// Note a machine fact this run read, so the run says what it depended on.
fn record(reads: &Reads, name: String, value: Option<String>) {
    reads.borrow_mut().push((name, value));
}

/// The interpreter's start, for `os.clock`.
pub(crate) fn install<'gc>(ctx: Context<'gc>, start: Instant, reads_in: Reads, reads_out: Reads) {
    let string: Table = ctx
        .globals()
        .get(ctx, "string")
        .expect("piccolo defines the string library");
    crate::pattern::register(ctx, string);
    crate::format::register(ctx, string);

    let utf8 = utf8_library(ctx);
    ctx.set_global("utf8", utf8);

    let os = os_library(ctx, start, reads_in, reads_out);
    ctx.set_global("os", os);

    let math: Table = ctx
        .globals()
        .get(ctx, "math")
        .expect("piccolo defines the math library");
    // Lua 5.3 dropped `math.pow` and LuaTeX kept it, and pgf's spring
    // layouts call it.
    math.set_field(
        ctx,
        "pow",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (base, power) = stack.consume::<(f64, f64)>(ctx)?;
            stack.replace(ctx, base.powf(power));
            Ok(CallbackReturn::Return)
        }),
    );

    let load = Callback::from_fn(&ctx, |ctx, _, mut stack| load_chunk(ctx, &mut stack));
    ctx.set_global("load", load);
    // LuaTeX answers to the 5.1 name as well.
    ctx.set_global("loadstring", load);
}

/// `load(chunk [, chunkname [, mode [, env]]])` for a string chunk.
///
/// Only text chunks exist -- there is no precompiled bytecode -- so `mode`
/// is read and checked (`b` is refused) rather than acted on, and a reader
/// *function* is refused with a message instead of being silently ignored:
/// calling it would mean re-entering the interpreter from a callback.
fn load_chunk<'gc>(
    ctx: Context<'gc>,
    stack: &mut piccolo::Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let args: Vec<Value> = stack.drain(..).collect();
    let (source, name, mode, env) = (
        args.first().copied().unwrap_or(Value::Nil),
        args.get(1).and_then(|value| match value {
            Value::String(text) => Some(text.as_bytes().to_vec()),
            _ => None,
        }),
        args.get(2).and_then(|value| match value {
            Value::String(text) => Some(text.as_bytes().to_vec()),
            _ => None,
        }),
        match args.get(3) {
            Some(Value::Table(table)) => Some(*table),
            _ => None,
        },
    );
    if let Some(mode) = &mode {
        if !mode.contains(&b't') {
            return Err("bad argument #3 to 'load' (mode 'b' is not supported: this engine has no bytecode)"
                .into_value(ctx)
                .into());
        }
    }
    let chunk = match source {
        Value::String(text) => text.as_bytes().to_vec(),
        Value::Function(_) => {
            return Err("bad argument #1 to 'load' (a reader function is not supported: pass the chunk as a string)"
                .into_value(ctx)
                .into())
        }
        other => {
            return Err(format!(
                "bad argument #1 to 'load' (string expected, got {})",
                other.type_name()
            )
            .into_value(ctx)
            .into())
        }
    };
    let name = name.unwrap_or_else(|| b"=(load)".to_vec());
    let name = core::str::from_utf8(&name).unwrap_or("=(load)").to_string();
    let env = env.unwrap_or_else(|| ctx.globals());
    match Closure::load_with_env(ctx, Some(name.as_str()), &chunk, env) {
        Ok(closure) => {
            stack.push_back(closure.into_value(ctx));
        }
        Err(error) => {
            stack.push_back(Value::Nil);
            stack.push_back(error.to_string().into_value(ctx));
        }
    }
    Ok(CallbackReturn::Return)
}

/*
** The `os` library.
*/

fn os_library<'gc>(ctx: Context<'gc>, start: Instant, reads_in: Reads, reads_out: Reads) -> Table<'gc> {
    let os = Table::new(&ctx);
    let clock_in = Rc::clone(&reads_in);
    let clock_out = Rc::clone(&reads_out);
    os.set_field(
        ctx,
        "clock",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            // A replayed read is recorded too: the replay's transcript is
            // then the record's transcript, which is what makes "record,
            // replay, compare" a check rather than two different logs.
            let seconds = match recorded(&clock_in, "os.clock") {
                Some(value) => value.and_then(|text| text.parse().ok()).unwrap_or(0.0),
                None => start.elapsed().as_secs_f64(),
            };
            record(&clock_out, "os.clock".to_string(), Some(seconds.to_string()));
            stack.replace(ctx, seconds);
            Ok(CallbackReturn::Return)
        }),
    );
    os.set_field(
        ctx,
        "time",
        {
        let time_in = Rc::clone(&reads_in);
        let time_out = Rc::clone(&reads_out);
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let fields: Option<Table> = stack.consume(ctx)?;
            let seconds = match fields {
                Some(fields) => {
                    let year = field(&fields, ctx, "year").unwrap_or(1970);
                    let month = field(&fields, ctx, "month").unwrap_or(1).max(1) as u32;
                    let day = field(&fields, ctx, "day").unwrap_or(1).max(1) as u32;
                    let hour = field(&fields, ctx, "hour").unwrap_or(12);
                    let minute = field(&fields, ctx, "min").unwrap_or(0);
                    let second = field(&fields, ctx, "sec").unwrap_or(0);
                    days_from_civil(year, month, day) * 86_400
                        + hour * 3_600
                        + minute * 60
                        + second
                }
                // A replay answers from the record; a fresh run reads the
                // machine.  Either way the value is recorded, so the replay's
                // transcript matches the record's.
                None => match recorded(&time_in, "os.time") {
                    Some(value) => value.and_then(|text| text.parse().ok()).unwrap_or(0),
                    None => SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |elapsed| elapsed.as_secs() as i64),
                },
            };
            if fields.is_none() {
                record(&time_out, "os.time".to_string(), Some(seconds.to_string()));
            }
            stack.replace(ctx, seconds);
            Ok(CallbackReturn::Return)
        })
        },
    );
    os.set_field(
        ctx,
        "difftime",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (later, earlier) = stack.consume::<(i64, i64)>(ctx)?;
            stack.replace(ctx, (later - earlier) as f64);
            Ok(CallbackReturn::Return)
        }),
    );
    os.set_field(
        ctx,
        "date",
        Callback::from_fn(&ctx, |ctx, _, mut stack| date(ctx, &mut stack)),
    );
    os.set_field(
        ctx,
        "getenv",
        {
            let env_in = Rc::clone(&reads_in);
            let env_out = Rc::clone(&reads_out);
            Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let name = stack.consume::<LuaString>(ctx)?;
                let name = String::from_utf8_lossy(name.as_bytes()).into_owned();
                let key = format!("os.getenv:{name}");
                let value = match recorded(&env_in, &key) {
                    Some(value) => value,
                    None => std::env::var_os(&name).map(|v| v.to_string_lossy().into_owned()),
                };
                record(&env_out, key, value.clone());
                match value {
                    Some(value) => stack.replace(ctx, value),
                    None => stack.replace(ctx, Value::Nil),
                }
                Ok(CallbackReturn::Return)
            })
        },
    );
    os
}

fn field<'gc>(table: &Table<'gc>, ctx: Context<'gc>, name: &'static str) -> Option<i64> {
    i64::from_value(ctx, table.get_value(ctx, name)).ok()
}

/// `os.date([format[, time]])`.  The zone is UTC; `!` is accepted and
/// redundant.
fn date<'gc>(
    ctx: Context<'gc>,
    stack: &mut piccolo::Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let args: Vec<Value> = stack.drain(..).collect();
    let format: Vec<u8> = match args.first() {
        Some(Value::String(text)) => text.as_bytes().to_vec(),
        Some(Value::Nil) | None => b"%c".to_vec(),
        Some(_) => {
            return Err("bad argument #1 to 'date' (string expected)"
                .into_value(ctx)
                .into())
        }
    };
    let format = if format.first() == Some(&b'!') {
        &format[1..]
    } else {
        &format[..]
    };
    let seconds = match args.get(1) {
        Some(Value::Integer(seconds)) => *seconds,
        Some(Value::Number(number)) => *number as i64,
        Some(Value::Nil) | None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64),
        Some(_) => {
            return Err("bad argument #2 to 'date' (number expected)"
                .into_value(ctx)
                .into())
        }
    };
    if format == b"*t" {
        stack.push_back(date_table(ctx, seconds).into_value(ctx));
        return Ok(CallbackReturn::Return);
    }
    let parts = date_parts(seconds);
    let text = format_date(format, &parts)
        .map_err(|message| Error::from(message.into_value(ctx)))?;
    stack.push_back(ctx.intern(&text).into_value(ctx));
    Ok(CallbackReturn::Return)
}

fn date_table<'gc>(ctx: Context<'gc>, seconds: i64) -> Table<'gc> {
    let parts = date_parts(seconds);
    let table = Table::new(&ctx);
    table.set_field(ctx, "year", parts.year);
    table.set_field(ctx, "month", i64::from(parts.month));
    table.set_field(ctx, "day", i64::from(parts.day));
    table.set_field(ctx, "hour", i64::from(parts.hour));
    table.set_field(ctx, "min", i64::from(parts.minute));
    table.set_field(ctx, "sec", i64::from(parts.second));
    table.set_field(ctx, "wday", i64::from(parts.weekday) + 1);
    table.set_field(ctx, "yday", i64::from(parts.day_of_year));
    table.set_field(ctx, "isdst", false);
    table
}

struct DateParts {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    weekday: u32,
    day_of_year: u32,
}

fn date_parts(seconds: i64) -> DateParts {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    DateParts {
        year,
        month,
        day,
        hour: (rest / 3_600) as u32,
        minute: (rest % 3_600 / 60) as u32,
        second: (rest % 60) as u32,
        weekday: (days + 4).rem_euclid(7) as u32,
        day_of_year: (days - days_from_civil(year, 1, 1)) as u32 + 1,
    }
}

/// Howard Hinnant's `civil_from_days`: the date `days` after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_part + 2) / 5 + 1) as u32;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// The inverse of `civil_from_days`.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_part = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month_part + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The `strftime` conversions a TeX run has any use for.
fn format_date(format: &[u8], parts: &DateParts) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(format.len() + 16);
    let mut at = 0;
    while at < format.len() {
        let byte = format[at];
        at += 1;
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let Some(spec) = format.get(at).copied() else {
            return Err("invalid conversion specifier '%'".to_string());
        };
        at += 1;
        let text = match spec {
            b'%' => "%".to_string(),
            b'Y' => format!("{:04}", parts.year),
            b'y' => format!("{:02}", parts.year.rem_euclid(100)),
            b'm' => format!("{:02}", parts.month),
            b'd' => format!("{:02}", parts.day),
            b'e' => format!("{:2}", parts.day),
            b'H' => format!("{:02}", parts.hour),
            b'I' => format!("{:02}", match parts.hour % 12 { 0 => 12, hour => hour }),
            b'M' => format!("{:02}", parts.minute),
            b'S' => format!("{:02}", parts.second),
            b'p' => (if parts.hour < 12 { "AM" } else { "PM" }).to_string(),
            b'j' => format!("{:03}", parts.day_of_year),
            b'w' => format!("{}", parts.weekday),
            b'a' => WEEKDAYS[parts.weekday as usize][..3].to_string(),
            b'A' => WEEKDAYS[parts.weekday as usize].to_string(),
            b'b' | b'h' => MONTHS[parts.month as usize - 1][..3].to_string(),
            b'B' => MONTHS[parts.month as usize - 1].to_string(),
            b'c' => format!(
                "{} {} {:2} {:02}:{:02}:{:02} {:04}",
                &WEEKDAYS[parts.weekday as usize][..3],
                &MONTHS[parts.month as usize - 1][..3],
                parts.day,
                parts.hour,
                parts.minute,
                parts.second,
                parts.year
            ),
            b'x' => format!("{:02}/{:02}/{:02}", parts.month, parts.day, parts.year.rem_euclid(100)),
            b'X' => format!("{:02}:{:02}:{:02}", parts.hour, parts.minute, parts.second),
            other => {
                return Err(format!(
                    "invalid conversion specifier '%{}' to 'date'",
                    other as char
                ))
            }
        };
        out.extend_from_slice(text.as_bytes());
    }
    Ok(out)
}

/*
** The `utf8` library, ported from Lua 5.4's `lutf8lib.c`.
*/

const MAX_UNICODE: u32 = 0x10ffff;
const MAX_UTF: u32 = 0x7fff_ffff;

fn utf8_library<'gc>(ctx: Context<'gc>) -> Table<'gc> {
    let utf8 = Table::new(&ctx);
    utf8.set_field(
        ctx,
        "charpattern",
        ctx.intern(b"[\x00-\x7F\xC2-\xFD][\x80-\xBF]*"),
    );
    utf8.set_field(
        ctx,
        "len",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = string_arg(ctx, &args, 0, "len")?;
            let len = bytes.len();
            let start = byte_position(ctx, &args, 1, 1, len, "len")?;
            let end = byte_position(ctx, &args, 2, -1, len, "len")?;
            let lax = truthy(args.get(3));
            if start < 1 || start > len as i64 + 1 {
                return Err("bad argument #2 to 'len' (initial position out of bounds)"
                    .into_value(ctx)
                    .into());
            }
            if end > len as i64 {
                return Err("bad argument #3 to 'len' (final position out of bounds)"
                    .into_value(ctx)
                    .into());
            }
            let mut at = (start - 1) as usize;
            let mut count = 0i64;
            while (at as i64) < end {
                match decode(&bytes, at, !lax) {
                    Some((_, width)) => {
                        at += width;
                        count += 1;
                    }
                    None => {
                        stack.push_back(Value::Nil);
                        stack.push_back(Value::Integer(at as i64 + 1));
                        return Ok(CallbackReturn::Return);
                    }
                }
            }
            stack.push_back(Value::Integer(count));
            Ok(CallbackReturn::Return)
        }),
    );
    utf8.set_field(
        ctx,
        "codepoint",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = string_arg(ctx, &args, 0, "codepoint")?;
            let len = bytes.len();
            let start = byte_position(ctx, &args, 1, 1, len, "codepoint")?;
            let end = match args.get(2) {
                Some(Value::Nil) | None => start,
                Some(_) => byte_position(ctx, &args, 2, start, len, "codepoint")?,
            };
            let lax = truthy(args.get(3));
            if start < 1 || start > len as i64 {
                return Err("bad argument #2 to 'codepoint' (out of bounds)"
                    .into_value(ctx)
                    .into());
            }
            if end > len as i64 {
                return Err("bad argument #3 to 'codepoint' (out of bounds)"
                    .into_value(ctx)
                    .into());
            }
            let mut at = (start - 1) as usize;
            let stop = end as usize;
            while at < stop {
                match decode(&bytes, at, !lax) {
                    Some((code, width)) => {
                        stack.push_back(Value::Integer(i64::from(code)));
                        at += width;
                    }
                    None => {
                        return Err("invalid UTF-8 code".into_value(ctx).into());
                    }
                }
            }
            Ok(CallbackReturn::Return)
        }),
    );
    utf8.set_field(
        ctx,
        "char",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let mut out = Vec::new();
            for value in stack.into_iter() {
                let code = i64::from_value(ctx, value).map_err(|_| {
                    Error::from("bad argument to 'char' (number expected)".into_value(ctx))
                })?;
                let code = u32::try_from(code).ok().filter(|code| *code <= MAX_UTF);
                let Some(code) = code else {
                    return Err("bad argument to 'char' (value out of range)"
                        .into_value(ctx)
                        .into());
                };
                encode(code, &mut out);
            }
            stack.replace(ctx, ctx.intern(&out));
            Ok(CallbackReturn::Return)
        }),
    );
    utf8.set_field(
        ctx,
        "offset",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = string_arg(ctx, &args, 0, "offset")?;
            let len = bytes.len();
            let count = match args.get(1) {
                Some(Value::Integer(number)) => *number,
                Some(Value::Number(number)) if number.fract() == 0.0 => *number as i64,
                _ => {
                    return Err("bad argument #2 to 'offset' (number expected)"
                        .into_value(ctx)
                        .into())
                }
            };
            let default = if count >= 0 { 1 } else { len as i64 + 1 };
            let start = byte_position(ctx, &args, 2, default, len, "offset")?;
            if start < 1 || start > len as i64 + 1 {
                return Err("bad argument #3 to 'offset' (position out of bounds)"
                    .into_value(ctx)
                    .into());
            }
            let mut at = start - 1;
            let mut count = count;
            if count == 0 {
                while at > 0 && is_continuation(&bytes, at as usize) {
                    at -= 1;
                }
            } else {
                if at < len as i64 && is_continuation(&bytes, at as usize) {
                    return Err("initial position is a continuation byte"
                        .into_value(ctx)
                        .into());
                }
                if count < 0 {
                    while count < 0 && at > 0 {
                        loop {
                            at -= 1;
                            if !(at > 0 && is_continuation(&bytes, at as usize)) {
                                break;
                            }
                        }
                        count += 1;
                    }
                } else {
                    count -= 1;
                    while count > 0 && at < len as i64 {
                        loop {
                            at += 1;
                            if !is_continuation(&bytes, at as usize) {
                                break;
                            }
                        }
                        count -= 1;
                    }
                }
            }
            if count == 0 {
                stack.push_back(Value::Integer(at + 1));
            } else {
                stack.push_back(Value::Nil);
            }
            Ok(CallbackReturn::Return)
        }),
    );
    utf8.set_field(
        ctx,
        "codes",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = string_arg(ctx, &args, 0, "codes")?.to_vec();
            let lax = truthy(args.get(1));
            if bytes.first().is_some_and(|byte| byte & 0xC0 == 0x80) {
                return Err("bad argument #1 to 'codes' (invalid UTF-8 code)"
                    .into_value(ctx)
                    .into());
            }
            let iter = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                // The generic loop calls the iterator with (string, control).
                let mut at = i64::from_value(ctx, stack.get(1)).unwrap_or(0);
                let len = bytes.len() as i64;
                if at < len {
                    while at < len && is_continuation(&bytes, at as usize) {
                        at += 1;
                    }
                }
                if at < 0 || at >= len {
                    stack.replace(ctx, Value::Nil);
                    return Ok(CallbackReturn::Return);
                }
                match decode(&bytes, at as usize, !lax) {
                    Some((code, width)) => {
                        if is_continuation(&bytes, (at as usize + width).min(bytes.len())) {
                            return Err("invalid UTF-8 code".into_value(ctx).into());
                        }
                        stack.replace(ctx, Value::Integer(at + 1));
                        stack.push_back(Value::Integer(i64::from(code)));
                        Ok(CallbackReturn::Return)
                    }
                    None => Err("invalid UTF-8 code".into_value(ctx).into()),
                }
            });
            stack.replace(ctx, iter);
            Ok(CallbackReturn::Return)
        }),
    );
    utf8
}

fn truthy(value: Option<&Value<'_>>) -> bool {
    !matches!(value, None | Some(Value::Nil) | Some(Value::Boolean(false)))
}

fn string_arg<'gc>(
    ctx: Context<'gc>,
    args: &[Value<'gc>],
    index: usize,
    name: &str,
) -> Result<Vec<u8>, Error<'gc>> {
    match args.get(index) {
        Some(Value::String(text)) => Ok(text.as_bytes().to_vec()),
        Some(_) | None => Err(format!(
            "bad argument #{} to '{}' (string expected)",
            index + 1,
            name
        )
        .into_value(ctx)
        .into()),
    }
}

/// `u_posrelat`, clipped to the string.
fn relative(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else if pos.unsigned_abs() > len as u64 {
        0
    } else {
        len as i64 + pos + 1
    }
}

fn byte_position<'gc>(
    ctx: Context<'gc>,
    args: &[Value<'gc>],
    index: usize,
    default: i64,
    len: usize,
    name: &str,
) -> Result<i64, Error<'gc>> {
    let position = match args.get(index) {
        Some(Value::Integer(number)) => *number,
        Some(Value::Number(number)) => *number as i64,
        Some(Value::Nil) | None => default,
        Some(_) => {
            return Err(format!(
                "bad argument #{} to '{}' (number expected)",
                index + 1,
                name
            )
            .into_value(ctx)
            .into())
        }
    };
    Ok(relative(position, len))
}

fn is_continuation(bytes: &[u8], at: usize) -> bool {
    bytes.get(at).is_some_and(|byte| byte & 0xC0 == 0x80)
}

/// One UTF-8 sequence, with Lua's overlong and surrogate checks.
fn decode(bytes: &[u8], start: usize, strict: bool) -> Option<(u32, usize)> {
    const LIMITS: [u32; 6] = [u32::MAX, 0x80, 0x800, 0x10000, 0x200000, 0x4000000];
    let first = *bytes.get(start)?;
    if first < 0x80 {
        return Some((u32::from(first), 1));
    }
    let mut byte = u32::from(first);
    let mut count = 0usize;
    let mut result = 0u32;
    while byte & 0x40 != 0 {
        count += 1;
        let continuation = *bytes.get(start + count)?;
        if continuation & 0xC0 != 0x80 {
            return None;
        }
        result = (result << 6) | u32::from(continuation & 0x3F);
        byte <<= 1;
    }
    result |= (byte & 0x7F) << (count * 5);
    if count > 5 || result > MAX_UTF || result < LIMITS[count] {
        return None;
    }
    if strict && (result > MAX_UNICODE || (0xD800..=0xDFFF).contains(&result)) {
        return None;
    }
    Some((result, count + 1))
}

/// Append the UTF-8 encoding of a code point (`luaO_utf8esc`).
fn encode(code: u32, out: &mut Vec<u8>) {
    if code < 0x80 {
        out.push(code as u8);
        return;
    }
    let mut buffer = [0u8; 8];
    let mut count = 1;
    let mut value = code;
    let mut mask = 0x3fu32;
    loop {
        buffer[8 - count] = 0x80 | (value & 0x3f) as u8;
        count += 1;
        value >>= 6;
        mask >>= 1;
        if value <= mask {
            break;
        }
    }
    buffer[8 - count] = ((!mask << 1) | value) as u8;
    out.extend_from_slice(&buffer[8 - count..]);
}
