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

use core::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use piccolo::{
    Callback, CallbackReturn, Closure, Context, Error, FromValue, IntoValue, String as LuaString,
    Table, Value,
};

use crate::native::{load_cached, ChunkCache};
use crate::roots::Roots;

type Reads = Rc<RefCell<Vec<(String, Option<String>)>>>;

/// A machine fact a previous run recorded, when this run is a replay.
fn recorded(reads: &Reads, name: &str) -> Option<Option<String>> {
    let mut reads = reads.borrow_mut();
    let at = reads.iter().position(|(key, _)| key == name)?;
    Some(reads.remove(at).1)
}

/// Note a machine fact this run read, so the run says what it depended on.
fn record(reads: &Reads, name: String, value: Option<String>) {
    reads.borrow_mut().push((name, value));
}

/// The interpreter's start, for `os.clock`.
pub(crate) fn install<'gc>(
    ctx: Context<'gc>,
    start: Instant,
    reads_in: Reads,
    reads_out: Reads,
    cache: Rc<RefCell<ChunkCache>>,
    roots: Rc<Roots>,
) {
    let string: Table = ctx
        .globals()
        .get(ctx, "string")
        .expect("piccolo defines the string library");
    crate::pattern::register(ctx, string);
    crate::format::register(ctx, string);
    install_string_extensions(ctx, string);

    let utf8 = utf8_library(ctx);
    ctx.set_global("utf8", utf8);

    let os = os_library(ctx, start, reads_in, reads_out);
    ctx.set_global("os", os);

    let lfs = Table::new(&ctx);
    lfs.set_field(
        ctx,
        "attributes",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let name = args.first().copied().and_then(|value| match value {
                Value::String(text) => Some(
                    String::from_utf8_lossy(text.as_bytes()).into_owned(),
                ),
                _ => None,
            });
            let field = args.get(1).copied().and_then(|value| match value {
                Value::String(text) => {
                    Some(String::from_utf8_lossy(text.as_bytes()).into_owned())
                }
                _ => None,
            });
            let metadata = name
                .as_deref()
                .and_then(|key| {
                    let path = Path::new(key);
                    if path.is_absolute() {
                        Some(path.to_path_buf())
                    } else {
                        roots.resolve(key)
                    }
                })
                .filter(|path| roots.contains(path))
                .and_then(|path| std::fs::metadata(path).ok());
            let Some(metadata) = metadata else {
                stack.push_back(Value::Nil);
                return Ok(CallbackReturn::Return);
            };
            let size = metadata.len() as i64;
            let modification = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |elapsed| elapsed.as_secs() as i64);
            let mode = if metadata.is_dir() { "directory" } else { "file" };
            match field.as_deref() {
                Some("size") => stack.push_back(Value::Integer(size)),
                Some("modification") => stack.push_back(Value::Integer(modification)),
                Some("mode") => stack.push_back(ctx.intern(mode.as_bytes()).into_value(ctx)),
                Some(_) => stack.push_back(Value::Nil),
                None => {
                    let table = Table::new(&ctx);
                    table.set_field(ctx, "size", size);
                    table.set_field(ctx, "modification", modification);
                    table.set_field(ctx, "mode", mode);
                    stack.push_back(table.into_value(ctx));
                }
            }
            Ok(CallbackReturn::Return)
        }),
    );
    ctx.set_global("lfs", lfs);

    let md5 = Table::new(&ctx);
    md5.set_field(
        ctx,
        "sum",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let Value::String(text) = args.first().copied().unwrap_or(Value::Nil) else {
                return Err("bad argument #1 to 'sum' (string expected)"
                    .into_value(ctx)
                    .into());
            };
            let digest = md5_bytes(text.as_bytes());
            stack.push_back(ctx.intern(&digest).into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    md5.set_field(
        ctx,
        "HEX",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let Value::String(text) = args.first().copied().unwrap_or(Value::Nil) else {
                return Err("bad argument #1 to 'HEX' (string expected)"
                    .into_value(ctx)
                    .into());
            };
            let digest = md5_bytes(text.as_bytes());
            let mut hex = String::with_capacity(32);
            for byte in digest {
                hex.push_str(&format!("{byte:02X}"));
            }
            stack.push_back(ctx.intern(hex.as_bytes()).into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    ctx.set_global("md5", md5);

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
    // LuaTeX also keeps the 5.1 `math.atan2(y, x)`, which pgf's graph
    // drawing calls when it pads a node path and orients edge labels.
    math.set_field(
        ctx,
        "atan2",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (y, x) = stack.consume::<(f64, f64)>(ctx)?;
            stack.replace(ctx, y.atan2(x));
            Ok(CallbackReturn::Return)
        }),
    );

    let load = {
        let cache = Rc::clone(&cache);
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            load_chunk(ctx, &mut stack, &cache)
        })
    };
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
    cache: &Rc<RefCell<ChunkCache>>,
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
    let compiled = match env {
        Some(env) => Closure::load_with_env(ctx, Some(name.as_str()), &chunk, env),
        None => load_cached(ctx, cache, &name, &chunk),
    };
    match compiled {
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
        {
            let date_in = Rc::clone(&reads_in);
            let date_out = Rc::clone(&reads_out);
            Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                date(ctx, &mut stack, &date_in, &date_out)
            })
        },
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
    let gettimeofday_in = Rc::clone(&reads_in);
    let gettimeofday_out = Rc::clone(&reads_out);
    os.set_field(
        ctx,
        "gettimeofday",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let _: Vec<Value> = stack.drain(..).collect();
            let seconds = match recorded(&gettimeofday_in, "os.gettimeofday") {
                Some(value) => value.and_then(|text| text.parse().ok()).unwrap_or(0.0),
                None => start.elapsed().as_secs_f64(),
            };
            record(
                &gettimeofday_out,
                "os.gettimeofday".to_string(),
                Some(seconds.to_string()),
            );
            stack.replace(ctx, seconds);
            Ok(CallbackReturn::Return)
        }),
    );
    os.set_field(
        ctx,
        "execute",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            if args.is_empty() {
                stack.push_back(Value::Boolean(false));
            } else {
                stack.push_back(Value::Nil);
                stack.push_back(
                    ctx.intern(b"shell escape is disabled")
                        .into_value(ctx),
                );
            }
            Ok(CallbackReturn::Return)
        }),
    );
    let os_type = if cfg!(windows) { "windows" } else { "unix" };
    os.set_field(ctx, "type", os_type);
    os
}

fn md5_bytes(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let mut message = input.to_vec();
    let bit_length = (input.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_le_bytes());
    let mut a0 = 0x6745_2301u32;
    let mut b0 = 0xefcd_ab89u32;
    let mut c0 = 0x98ba_dcfeu32;
    let mut d0 = 0x1032_5476u32;
    for chunk in message.chunks(64) {
        let mut words = [0u32; 16];
        for (index, word) in words.iter_mut().enumerate() {
            let at = index * 4;
            *word = u32::from_le_bytes([
                chunk[at],
                chunk[at + 1],
                chunk[at + 2],
                chunk[at + 3],
            ]);
        }
        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;
        for (i, &shift) in S.iter().enumerate() {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let k = ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32;
            let next = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(k)
                    .wrapping_add(words[g])
                    .rotate_left(shift),
            );
            a = d;
            d = c;
            c = b;
            b = next;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (index, word) in [a0, b0, c0, d0].into_iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn field<'gc>(table: &Table<'gc>, ctx: Context<'gc>, name: &'static str) -> Option<i64> {
    i64::from_value(ctx, table.get_value(ctx, name)).ok()
}

/// `os.date([format[, time]])`.  The zone is UTC; `!` is accepted and
/// redundant.
fn date<'gc>(
    ctx: Context<'gc>,
    stack: &mut piccolo::Stack<'gc, '_>,
    reads_in: &Reads,
    reads_out: &Reads,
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
        Some(Value::Nil) | None => {
            // No explicit timestamp reads the machine clock: record it like
            // `os.time` so a replay produces the same date.
            let seconds = match recorded(reads_in, "os.date") {
                Some(value) => value.and_then(|text| text.parse().ok()).unwrap_or(0),
                None => SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs() as i64),
            };
            record(reads_out, "os.date".to_string(), Some(seconds.to_string()));
            seconds
        }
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
            b'z' => "+0000".to_string(),
            b'Z' => "UTC".to_string(),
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


fn checked_string<'gc>(
    ctx: Context<'gc>,
    args: &[Value<'gc>],
    index: usize,
    name: &str,
) -> Result<Vec<u8>, Error<'gc>> {
    match args.get(index) {
        Some(Value::String(text)) => Ok(text.as_bytes().to_vec()),
        Some(Value::Integer(number)) => Ok(number.to_string().into_bytes()),
        Some(Value::Number(number)) => Ok(number.to_string().into_bytes()),
        _ => Err(format!(
            "bad argument #{} to '{}' (string expected)",
            index + 1,
            name
        )
        .into_value(ctx)
        .into()),
    }
}

fn value_to_integer(value: Value<'_>) -> i64 {
    match value {
        Value::Integer(number) => number,
        Value::Number(number) => number as i64,
        Value::String(text) => String::from_utf8_lossy(text.as_bytes())
            .trim()
            .parse()
            .unwrap_or(0),
        Value::Boolean(flag) => i64::from(flag),
        _ => 0,
    }
}

fn utf_character_at(bytes: &[u8], at: usize) -> (usize, Vec<u8>) {
    const MASKS: [u8; 4] = [0x80, 0xE0, 0xF0, 0xF8];
    const EQUALS: [u8; 4] = [0x00, 0xC0, 0xE0, 0xF0];
    const REPLACEMENT: [u8; 3] = [0xEF, 0xBF, 0xBD];
    let first = bytes[at];
    for (width, (&mask, &equal)) in MASKS.iter().zip(EQUALS.iter()).enumerate() {
        if first & mask == equal {
            let len = width + 1;
            if at + len > bytes.len() {
                return (bytes.len(), REPLACEMENT.to_vec());
            }
            for offset in 1..len {
                if bytes[at + offset] & 0xC0 != 0x80 {
                    return (at + offset, REPLACEMENT.to_vec());
                }
            }
            return (at + len, bytes[at..at + len].to_vec());
        }
    }
    (at + 1, REPLACEMENT.to_vec())
}

fn utf_value_step(bytes: &[u8], at: usize) -> (usize, u32) {
    let first = u32::from(bytes[at]);
    if first < 0x80 {
        return (at + 1, first);
    }
    if first >= 0xF0 {
        if at + 3 < bytes.len()
            && bytes[at + 1] >= 0x80
            && bytes[at + 2] >= 0x80
            && bytes[at + 3] >= 0x80
        {
            let j = u32::from(bytes[at + 1]) - 128;
            let k = u32::from(bytes[at + 2]) - 128;
            let l = u32::from(bytes[at + 3]) - 128;
            return (
                at + 4,
                (((first - 0xF0) * 64 + j) * 64 + k) * 64 + l,
            );
        }
        return (at + 1, 0xFFFD);
    }
    if first >= 0xE0 {
        if at + 2 < bytes.len() && bytes[at + 1] >= 0x80 && bytes[at + 2] >= 0x80 {
            let j = u32::from(bytes[at + 1]) - 128;
            let k = u32::from(bytes[at + 2]) - 128;
            return (at + 3, (first - 0xE0) * 64 * 64 + j * 64 + k);
        }
        return (at + 1, 0xFFFD);
    }
    if first >= 0xC0 {
        if at + 1 < bytes.len() && bytes[at + 1] >= 0x80 {
            let j = u32::from(bytes[at + 1]) - 128;
            return (at + 2, (first - 0xC0) * 64 + j);
        }
        return (at + 1, 0xFFFD);
    }
    (at + 1, 0xFFFD)
}

fn install_string_extensions<'gc>(ctx: Context<'gc>, string: Table<'gc>) {
    string.set_field(
        ctx,
        "bytes",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "bytes")?;
            let position = Rc::new(Cell::new(0usize));
            let iterator = Callback::from_fn(&ctx, move |_, _, mut stack| {
                let _: Vec<Value> = stack.drain(..).collect();
                let at = position.get();
                if at >= bytes.len() {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                }
                position.set(at + 1);
                stack.push_back(Value::Integer(i64::from(bytes[at])));
                Ok(CallbackReturn::Return)
            });
            stack.push_back(iterator.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "bytepairs",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "bytepairs")?;
            let position = Rc::new(Cell::new(0usize));
            let iterator = Callback::from_fn(&ctx, move |_, _, mut stack| {
                let _: Vec<Value> = stack.drain(..).collect();
                let at = position.get();
                if at >= bytes.len() {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                }
                stack.push_back(Value::Integer(i64::from(bytes[at])));
                if at + 1 < bytes.len() {
                    stack.push_back(Value::Integer(i64::from(bytes[at + 1])));
                    position.set(at + 2);
                } else {
                    stack.push_back(Value::Nil);
                    position.set(at + 1);
                }
                Ok(CallbackReturn::Return)
            });
            stack.push_back(iterator.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "characters",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "characters")?;
            let position = Rc::new(Cell::new(0usize));
            let iterator = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let _: Vec<Value> = stack.drain(..).collect();
                let at = position.get();
                if at >= bytes.len() {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                }
                position.set(at + 1);
                stack.push_back(ctx.intern(&bytes[at..at + 1]).into_value(ctx));
                Ok(CallbackReturn::Return)
            });
            stack.push_back(iterator.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "characterpairs",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "characterpairs")?;
            let position = Rc::new(Cell::new(0usize));
            let iterator = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let _: Vec<Value> = stack.drain(..).collect();
                let at = position.get();
                if at >= bytes.len() {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                }
                stack.push_back(ctx.intern(&bytes[at..at + 1]).into_value(ctx));
                if at + 1 < bytes.len() {
                    stack.push_back(ctx.intern(&bytes[at + 1..at + 2]).into_value(ctx));
                    position.set(at + 2);
                } else {
                    stack.push_back(ctx.intern(b"").into_value(ctx));
                    position.set(at + 1);
                }
                Ok(CallbackReturn::Return)
            });
            stack.push_back(iterator.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "utfcharacters",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "utfcharacters")?;
            let position = Rc::new(Cell::new(0usize));
            let iterator = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let _: Vec<Value> = stack.drain(..).collect();
                let at = position.get();
                if at >= bytes.len() {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                }
                let (next, text) = utf_character_at(&bytes, at);
                position.set(next);
                stack.push_back(ctx.intern(&text).into_value(ctx));
                Ok(CallbackReturn::Return)
            });
            stack.push_back(iterator.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "utfvalues",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "utfvalues")?;
            let position = Rc::new(Cell::new(0usize));
            let iterator = Callback::from_fn(&ctx, move |_, _, mut stack| {
                let _: Vec<Value> = stack.drain(..).collect();
                let at = position.get();
                if at >= bytes.len() {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                }
                let (next, value) = utf_value_step(&bytes, at);
                position.set(next);
                stack.push_back(Value::Integer(i64::from(value)));
                Ok(CallbackReturn::Return)
            });
            stack.push_back(iterator.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "utfcharacter",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let mut out = Vec::new();
            for value in args {
                let code = value_to_integer(value);
                let Some(code) = u32::try_from(code)
                    .ok()
                    .filter(|code| *code <= MAX_UNICODE)
                else {
                    continue;
                };
                encode(code, &mut out);
            }
            stack.push_back(ctx.intern(&out).into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "utfvalue",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "utfvalue")?;
            let mut at = 0usize;
            while at < bytes.len() {
                let first = bytes[at];
                if first < 0x80 {
                    stack.push_back(Value::Integer(i64::from(first)));
                    at += 1;
                } else if first >= 0xF0 {
                    if at + 3 < bytes.len()
                        && bytes[at + 1] >= 0x80
                        && bytes[at + 2] >= 0x80
                        && bytes[at + 3] >= 0x80
                    {
                        let j = u32::from(bytes[at + 1]) - 128;
                        let k = u32::from(bytes[at + 2]) - 128;
                        let l = u32::from(bytes[at + 3]) - 128;
                        let value = (((u32::from(first) - 0xF0) * 64 + j) * 64 + k) * 64 + l;
                        stack.push_back(Value::Integer(i64::from(value)));
                    }
                    at += 4;
                } else if first >= 0xE0 {
                    if at + 2 < bytes.len()
                        && bytes[at + 1] >= 0x80
                        && bytes[at + 2] >= 0x80
                    {
                        let j = u32::from(bytes[at + 1]) - 128;
                        let k = u32::from(bytes[at + 2]) - 128;
                        let value = (u32::from(first) - 0xE0) * 64 * 64 + j * 64 + k;
                        stack.push_back(Value::Integer(i64::from(value)));
                    }
                    at += 3;
                } else if first >= 0xC0 {
                    if at + 1 < bytes.len() && bytes[at + 1] >= 0x80 {
                        let j = u32::from(bytes[at + 1]) - 128;
                        let value = (u32::from(first) - 0xC0) * 64 + j;
                        stack.push_back(Value::Integer(i64::from(value)));
                    }
                    at += 2;
                } else {
                    at += 1;
                }
            }
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "utflength",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "utflength")?;
            let mut at = 0usize;
            let mut count = 0i64;
            while at < bytes.len() {
                let first = bytes[at];
                if first < 0x80 {
                    at += 1;
                } else if first >= 0xF0 {
                    at += 4;
                } else if first >= 0xE0 {
                    at += 3;
                } else if first >= 0xC0 {
                    at += 2;
                } else {
                    at += 1;
                }
                count += 1;
            }
            stack.push_back(Value::Integer(count));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "bytetable",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "bytetable")?;
            let table = Table::new(&ctx);
            for (index, byte) in bytes.iter().enumerate() {
                let _ = table.set_raw(
                    &ctx,
                    Value::Integer(index as i64 + 1),
                    Value::Integer(i64::from(*byte)),
                );
            }
            stack.push_back(table.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    string.set_field(
        ctx,
        "explode",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            let bytes = checked_string(ctx, &args, 0, "explode")?;
            let joiner = match args.get(1) {
                None | Some(Value::Nil) => b" +".to_vec(),
                Some(_) => checked_string(ctx, &args, 1, "explode")?,
            };
            let mut parts: Vec<Vec<u8>> = Vec::new();
            if bytes.is_empty() {
                parts.push(Vec::new());
            } else if joiner.is_empty() {
                for byte in &bytes {
                    parts.push(vec![*byte]);
                }
            } else {
                let separator = joiner[0];
                let multiple = joiner.get(1) == Some(&b'+');
                let mut start = 0usize;
                if multiple {
                    while start < bytes.len() && bytes[start] == separator {
                        start += 1;
                    }
                }
                let mut part_start = start;
                let mut at = start;
                while at < bytes.len() {
                    if bytes[at] == separator {
                        parts.push(bytes[part_start..at].to_vec());
                        if multiple {
                            while at + 1 < bytes.len() && bytes[at + 1] == separator {
                                at += 1;
                            }
                        }
                        part_start = at + 1;
                    }
                    at += 1;
                }
                if !(multiple && part_start == bytes.len()) {
                    parts.push(bytes[part_start..].to_vec());
                }
            }
            let table = Table::new(&ctx);
            for (index, part) in parts.iter().enumerate() {
                let _ = table.set_raw(
                    &ctx,
                    Value::Integer(index as i64 + 1),
                    ctx.intern(part).into_value(ctx),
                );
            }
            stack.push_back(table.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
}
