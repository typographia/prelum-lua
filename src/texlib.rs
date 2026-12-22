//! LuaTeX's `tex` library, split into the pure conversions and the host
//! boundary for the eqtb.
//!
//! The pure half -- dimension parsing, `tex.round`, `tex.number`,
//! `tex.romannumeral`, `tex.badness`, `tex.scale`, the TeX random generator
//! and `tex.getmodevalues` -- runs without any engine.  The register tables
//! and engine commands go through [`crate::host::Host`]: with no host
//! installed they fail with a deterministic "requires a host hook" error.

use core::cell::RefCell;
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Context, Error as LuaError, IntoValue, Table, Value,
};

use crate::cattables::{
    CatcodeTables, CATCODE_TABLE_MAX, MAX_CATCODE, MAX_CHARACTER,
};
use crate::host::{GlueSpec, SharedHost, TexKind, TexRegister, TexValue};
use crate::luatex_data::TEX_FUNCTIONS;

const LUATEX_VERSION: i64 = 122;
const LUATEX_REVISION: &str = "0";
const MAX_COMMAND: i32 = 132;
const BIGGEST_CHAR: i64 = 0x10FFFF;

// ---------------------------------------------------------------------------
// Small Lua value helpers
// ---------------------------------------------------------------------------

fn lua_error<'gc>(ctx: Context<'gc>, message: impl Into<String>) -> LuaError<'gc> {
    let message: String = message.into();
    message.into_value(ctx).into()
}

fn args_of<'gc>(stack: &mut piccolo::Stack<'gc, '_>) -> Vec<Value<'gc>> {
    stack.drain(..).collect()
}

fn string_of(value: Value<'_>) -> Option<String> {
    match value {
        Value::String(text) => Some(String::from_utf8_lossy(text.as_bytes()).into_owned()),
        Value::Integer(number) => Some(number.to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The integer conversion Lua 5.3/5.4 `lua_tointeger` performs: integers and
/// exact integral floats convert, a fractional float is not an integer and
/// yields zero, and strings parse as a Lua integer (decimal or `0x` hex) or
/// as an exact integral float.
fn to_lua_integer(value: Value<'_>) -> i64 {
    match value {
        Value::Integer(number) => number,
        Value::Number(number) => exact_float_integer(number).unwrap_or(0),
        Value::String(text) => parse_lua_integer(&String::from_utf8_lossy(text.as_bytes())).unwrap_or(0),
        _ => 0,
    }
}

fn exact_float_integer(number: f64) -> Option<i64> {
    if number.is_finite() && number.fract() == 0.0 && number >= i64::MIN as f64 && number <= i64::MAX as f64 {
        Some(number as i64)
    } else {
        None
    }
}

fn parse_lua_integer(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (negative, body) = match text.as_bytes()[0] {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let parsed = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()
    } else if body.bytes().all(|byte| byte.is_ascii_digit()) {
        body.parse::<i64>().ok()
    } else {
        // Lua accepts `"2.0"` as an integral float, but not `"1.5"`.
        body.parse::<f64>().ok().and_then(exact_float_integer)
    }?;
    Some(if negative { parsed.wrapping_neg() } else { parsed })
}

fn to_f64(value: Value<'_>) -> Option<f64> {
    match value {
        Value::Integer(number) => Some(number as f64),
        Value::Number(number) => Some(number),
        Value::String(text) => String::from_utf8_lossy(text.as_bytes()).trim().parse().ok(),
        _ => None,
    }
}

fn round_half_up(number: f64) -> i64 {
    if number.is_finite() {
        let shifted = number + 0.5;
        if shifted > 1073741823.0 {
            1073741823
        } else if shifted < -1073741823.0 {
            -1073741823
        } else {
            shifted.floor() as i64
        }
    } else if number.is_sign_negative() {
        -1073741823
    } else {
        1073741823
    }
}

fn lua_round(value: Value<'_>) -> Option<i64> {
    to_f64(value).map(round_half_up)
}

// ---------------------------------------------------------------------------
// Dimensions (TeX scaled points)
// ---------------------------------------------------------------------------

fn round_decimals(digits: &[u8]) -> i64 {
    let mut a: i64 = 0;
    for digit in digits.iter().rev() {
        a = (a + i64::from(*digit) * 131072) / 10;
    }
    (a + 1) / 2
}

/// Parse a TeX dimension string to scaled points, matching the integer
/// algorithm of `scan_dimen_part` in the LuaTeX reference.
pub(crate) fn parse_dimension_result(text: &str) -> Result<i64, &'static str> {
    let bytes = text.as_bytes();
    let mut at = 0usize;
    while at < bytes.len() && bytes[at] == b' ' {
        at += 1;
    }
    let mut negative = false;
    loop {
        if at < bytes.len() && bytes[at] == b'-' {
            negative = !negative;
            at += 1;
        } else if at < bytes.len() && bytes[at] == b'+' {
            at += 1;
        } else {
            break;
        }
        while at < bytes.len() && bytes[at] == b' ' {
            at += 1;
        }
    }
    if at >= bytes.len() {
        return Err("Missing number, treated as zero");
    }
    let mut c = bytes[at];
    if c == b',' {
        c = b'.';
    }
    let mut integer_part: i64 = 0;
    let mut fraction_digits = Vec::new();
    if c == b'.' {
        at += 1;
    } else if c.is_ascii_digit() {
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            integer_part = integer_part
                .checked_mul(10)
                .and_then(|value| value.checked_add(i64::from(bytes[at] - b'0')))
                .ok_or("Dimension too large")?;
            at += 1;
        }
        if at < bytes.len() && (bytes[at] == b'.' || bytes[at] == b',') {
            at += 1;
        }
    } else {
        return Err("Missing number, treated as zero");
    }
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        if fraction_digits.len() < 17 {
            fraction_digits.push(bytes[at] - b'0');
        }
        at += 1;
    }
    let mut f = round_decimals(&fraction_digits);
    while at < bytes.len() && bytes[at] == b' ' {
        at += 1;
    }
    if at >= bytes.len() {
        return Err("Illegal unit of measure (pt inserted)");
    }
    let rest = &bytes[at..];
    let (num, denom, unit_len, sp_only) = if rest.starts_with(b"pt") {
        (1i64, 1i64, 2usize, false)
    } else if rest.starts_with(b"mm") {
        (7227, 2540, 2, false)
    } else if rest.starts_with(b"cm") {
        (7227, 254, 2, false)
    } else if rest.starts_with(b"sp") {
        (1, 1, 2, true)
    } else if rest.starts_with(b"bp") {
        (7227, 7200, 2, false)
    } else if rest.starts_with(b"in") {
        (7227, 100, 2, false)
    } else if rest.starts_with(b"dd") {
        (1238, 1157, 2, false)
    } else if rest.starts_with(b"cc") {
        (14856, 1157, 2, false)
    } else if rest.starts_with(b"pc") {
        (12, 1, 2, false)
    } else if rest.starts_with(b"nd") {
        (685, 642, 2, false)
    } else if rest.starts_with(b"nc") {
        (1370, 107, 2, false)
    } else if rest.starts_with(b"em") || rest.starts_with(b"ex") {
        return Err("em/ex dimensions require a font context");
    } else if rest.starts_with(b"mu") {
        return Err("mu units require a math context");
    } else {
        return Err("Illegal unit of measure (pt inserted)");
    };
    let mut cur_val = integer_part;
    if sp_only {
        // `sp` bypasses the fraction attachment in the reference scanner.
        if at + unit_len < bytes.len()
            && !bytes[at + unit_len..].iter().all(|byte| *byte == b' ')
        {
            return Err("conversion failed (trailing junk?)");
        }
        let value = if negative { -cur_val } else { cur_val };
        if value.unsigned_abs() >= 0o1000000000 {
            return Err("Dimension too large");
        }
        return Ok(value);
    }
    if unit_len == 2 && !(num == 1 && denom == 1) {
        let product = cur_val
            .checked_mul(num)
            .ok_or("Dimension too large")?;
        cur_val = product / denom;
        let remainder = product % denom;
        let f_scaled = (num * f + 65536 * remainder) / denom;
        cur_val += f_scaled / 65536;
        f = f_scaled % 65536;
    }
    if cur_val >= 0o40000 {
        return Err("Dimension too large");
    }
    cur_val = cur_val * 65536 + f;
    let mut end = at + unit_len;
    while end < bytes.len() && bytes[end] == b' ' {
        end += 1;
    }
    if end != bytes.len() {
        return Err("conversion failed (trailing junk?)");
    }
    let value = if negative { -cur_val } else { cur_val };
    if value.unsigned_abs() >= 0o1000000000 {
        return Err("Dimension too large");
    }
    Ok(value)
}

pub(crate) fn parse_dimension(text: &str) -> Option<i64> {
    parse_dimension_result(text).ok()
}

// ---------------------------------------------------------------------------
// The TeX arithmetic / RNG helpers
// ---------------------------------------------------------------------------

const FRACTION_HALF: i64 = 1 << 27;
const FRACTION_ONE: i64 = 1 << 28;
const FRACTION_FOUR: i64 = 1 << 30;
const EL_GORDO: i64 = i32::MAX as i64;

fn halfp(x: i64) -> i64 {
    x >> 1
}

fn spec_log(k: usize) -> i64 {
    const SPEC: [i64; 29] = [
        0, 93032640, 38612034, 17922280, 8662214, 4261238, 2113709, 1052693, 525315, 262400,
        131136, 65552, 32772, 16385, 8192, 4096, 2048, 1024, 512, 256, 128, 64, 32, 16, 8, 4, 2, 1,
        1,
    ];
    if k < SPEC.len() {
        SPEC[k]
    } else {
        0
    }
}

fn make_frac(p_in: i64, q_in: i64) -> i64 {
    let mut p = p_in;
    let mut q = q_in;
    let mut negative = false;
    if p < 0 {
        p = -p;
        negative = true;
    }
    if q <= 0 {
        q = -q;
        negative = !negative;
    }
    if q == 0 {
        return if negative { -EL_GORDO } else { EL_GORDO };
    }
    let n = p / q;
    p %= q;
    if n >= 8 {
        return if negative { -EL_GORDO } else { EL_GORDO };
    }
    let mut n = (n - 1) * FRACTION_ONE;
    let mut f = 1i64;
    loop {
        let be_careful = p - q;
        p += be_careful;
        if p >= 0 {
            f = f + f + 1;
        } else {
            f += f;
            p += q;
        }
        if f >= FRACTION_ONE {
            break;
        }
    }
    let be_careful = p - q;
    if be_careful + p >= 0 {
        f += 1;
    }
    n += f;
    if negative {
        -n
    } else {
        n
    }
}

fn take_frac(q_in: i64, f_in: i64) -> i64 {
    let mut q = q_in;
    let mut f = f_in;
    let mut negative = false;
    if f < 0 {
        f = -f;
        negative = true;
    }
    if q < 0 {
        q = -q;
        negative = !negative;
    }
    let mut n = if f < FRACTION_ONE {
        0
    } else {
        let n = f / FRACTION_ONE;
        f %= FRACTION_ONE;
        if q == 0 {
            return 0;
        }
        if n <= EL_GORDO / q {
            n * q
        } else {
            EL_GORDO
        }
    };
    f += FRACTION_ONE;
    let mut p = FRACTION_HALF;
    if q < FRACTION_FOUR {
        loop {
            if f & 1 != 0 {
                p = halfp(p + q);
            } else {
                p = halfp(p);
            }
            f = halfp(f);
            if f == 1 {
                break;
            }
        }
    } else {
        loop {
            if f & 1 != 0 {
                p += halfp(q - p);
            } else {
                p = halfp(p);
            }
            f = halfp(f);
            if f == 1 {
                break;
            }
        }
    }
    let be_careful = n - EL_GORDO;
    if be_careful + p > 0 {
        n = EL_GORDO - p;
    }
    let result = n + p;
    if negative {
        -result
    } else {
        result
    }
}

fn m_log(mut x: i64) -> i64 {
    if x <= 0 {
        return 0;
    }
    const TWO_TO_THE: [i64; 31] = [
        1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
        131072, 262144, 524288, 1048576, 2097152, 4194304, 8388608, 16777216, 33554432, 67108864,
        134217728, 268435456, 536870912, 1073741824,
    ];
    let mut y = 1302456956 + 4 - 100;
    let mut z = 27595 + 6553600;
    while x < FRACTION_FOUR {
        x += x;
        y -= 93032639;
        z -= 48782;
    }
    y += z / 65536;
    let mut k = 2usize;
    while x > FRACTION_FOUR + 4 {
        z = ((x - 1) / TWO_TO_THE[k]) + 1;
        while x < FRACTION_FOUR + z {
            z = halfp(z + 1);
            k += 1;
            if k > 29 {
                break;
            }
        }
        if k <= 28 {
            y += spec_log(k);
        }
        x -= z;
    }
    y / 8
}

fn ab_vs_cd(mut a: i64, mut b: i64, mut c: i64, mut d: i64) -> i64 {
    if a < 0 {
        a = -a;
        b = -b;
    }
    if c < 0 {
        c = -c;
        d = -d;
    }
    if d <= 0 {
        if b >= 0 {
            return if (a == 0 || b == 0) && (c == 0 || d == 0) { 0 } else { 1 };
        }
        if d == 0 {
            return if a == 0 { 0 } else { -1 };
        }
        std::mem::swap(&mut a, &mut c);
        b = -b;
        d = -d;
    } else if b <= 0 {
        if b < 0 && a > 0 {
            return -1;
        }
        return if c == 0 { 0 } else { -1 };
    }
    loop {
        let q = a / d;
        let r = c / b;
        if q != r {
            return if q > r { 1 } else { -1 };
        }
        let q = a % d;
        let r = c % b;
        if r == 0 {
            return if q == 0 { 0 } else { 1 };
        }
        if q == 0 {
            return -1;
        }
        a = b;
        b = q;
        c = d;
        d = r;
    }
}

#[derive(Clone)]
pub(crate) struct TexRandom {
    randoms: [i64; 55],
    j_random: usize,
}

impl Default for TexRandom {
    fn default() -> Self {
        let mut random = TexRandom {
            randoms: [0; 55],
            j_random: 0,
        };
        random.init(0);
        random
    }
}

impl TexRandom {
    fn new_randoms(&mut self) {
        for k in 0..24 {
            let mut x = self.randoms[k] - self.randoms[k + 31];
            if x < 0 {
                x += FRACTION_ONE;
            }
            self.randoms[k] = x;
        }
        for k in 24..55 {
            let mut x = self.randoms[k] - self.randoms[k - 24];
            if x < 0 {
                x += FRACTION_ONE;
            }
            self.randoms[k] = x;
        }
        self.j_random = 54;
    }

    fn init(&mut self, seed: i64) {
        let mut j = seed.abs().min(i64::from(i32::MAX));
        while j >= FRACTION_ONE {
            j = halfp(j);
        }
        let mut k = 1i64;
        for i in 0..=54usize {
            let jj = k;
            k = j - k;
            j = jj;
            if k < 0 {
                k += FRACTION_ONE;
            }
            self.randoms[(i * 21) % 55] = j;
        }
        self.new_randoms();
        self.new_randoms();
        self.new_randoms();
    }

    fn next_random(&mut self) {
        if self.j_random == 0 {
            self.new_randoms();
        } else {
            self.j_random -= 1;
        }
    }

    fn unif_rand_value(&mut self, x: i64) -> i64 {
        if x == 0 {
            return 0;
        }
        self.next_random();
        let y = take_frac(x.abs(), self.randoms[self.j_random]);
        if y == x.abs() {
            0
        } else if x > 0 {
            y
        } else {
            -y
        }
    }

    fn norm_rand_value(&mut self) -> i64 {
        loop {
            let (mut x, mut u);
            loop {
                self.next_random();
                x = take_frac(112429, self.randoms[self.j_random] - FRACTION_HALF);
                self.next_random();
                u = self.randoms[self.j_random];
                if x.abs() < u {
                    break;
                }
            }
            x = make_frac(x, u);
            let l = 139548960 - m_log(u);
            if ab_vs_cd(1024, l, x, x) >= 0 {
                return x;
            }
        }
    }

    fn lua_random(&mut self, args: &[Value<'_>]) -> Result<f64, String> {
        const RAND_MAX: f64 = 2147483647.0;
        let r = self.unif_rand_value(RAND_MAX as i64) as f64;
        let r = r.abs() / RAND_MAX;
        match args.len() {
            0 => Ok(r),
            1 => {
                let upper = to_f64(args[0]).ok_or_else(|| "bad argument #1 to 'random' (number expected)".to_string())?;
                if upper < 1.0 {
                    return Err("bad argument #1 to 'random' (interval is empty)".to_string());
                }
                Ok((r * upper).floor() + 1.0)
            }
            2 => {
                let lower = to_f64(args[0]).ok_or_else(|| "bad argument #1 to 'random' (number expected)".to_string())?;
                let upper = to_f64(args[1]).ok_or_else(|| "bad argument #2 to 'random' (number expected)".to_string())?;
                if lower > upper {
                    return Err("bad argument #2 to 'random' (interval is empty)".to_string());
                }
                Ok((r * (upper - lower + 1.0)).floor() + lower)
            }
            _ => Err("wrong number of arguments".to_string()),
        }
    }
}

// ---------------------------------------------------------------------------
// The `tex` library state and installation
// ---------------------------------------------------------------------------

pub(crate) struct TexState {
    host: SharedHost,
    rng: RefCell<TexRandom>,
    catcode_tables: RefCell<CatcodeTables>,
}

impl TexState {
    pub(crate) fn new(host: SharedHost) -> Rc<TexState> {
        Rc::new(TexState {
            host,
            rng: RefCell::new(TexRandom::default()),
            catcode_tables: RefCell::new(CatcodeTables::new()),
        })
    }

    /// Whether a positive catcode-table id names an initialised table.
    fn catcode_table_valid(&self, table: i64) -> bool {
        if !(0..=CATCODE_TABLE_MAX).contains(&table) {
            return false;
        }
        if self.catcode_tables.borrow().is_valid(table) {
            return true;
        }
        self.host.borrow_mut().tex_catcode_table_valid(table)
    }

    /// Normalise the optional catcode selector shared by `tex.print`,
    /// `tex.sprint` and `tex.tprint`.
    ///
    /// `-1` is the active table, `-2` is the detokenized `\the\toks` regime
    /// (`other`), a valid `>= 0` id selects that user table, and anything
    /// else falls back to the active table, matching `do_luacprint` in
    /// `ltexlib.c`.
    pub(crate) fn normalize_output_selector(
        &self,
        selector: Option<i64>,
        base_other: bool,
    ) -> (bool, Option<u16>) {
        match selector {
            Some(-2) => (true, None),
            Some(table) if (0..=CATCODE_TABLE_MAX).contains(&table) => {
                if self.catcode_table_valid(table) {
                    (false, u16::try_from(table).ok())
                } else {
                    (base_other, None)
                }
            }
            _ => (base_other, None),
        }
    }
}

fn register_from_value(value: Value<'_>) -> Result<TexRegister, String> {
    match value {
        Value::Integer(number) => Ok(TexRegister::Index(number)),
        Value::Number(number) => {
            let number = exact_float_integer(number)
                .ok_or_else(|| "incorrect register index".to_string())?;
            Ok(TexRegister::Index(number))
        }
        Value::String(text) => Ok(TexRegister::Name(
            String::from_utf8_lossy(text.as_bytes()).into_owned(),
        )),
        _ => Err("argument of register table must be a string or a number".to_string()),
    }
}

fn tex_value_to_lua<'gc>(ctx: Context<'gc>, value: TexValue) -> Value<'gc> {
    match value {
        TexValue::Nil => Value::Nil,
        TexValue::Int(number) => Value::Integer(number),
        TexValue::String(text) => ctx.intern(text.as_bytes()).into_value(ctx),
        TexValue::Glue(glue) => glue_to_table(ctx, glue),
        TexValue::List(items) => {
            let table = Table::new(&ctx);
            for (index, item) in items.into_iter().enumerate() {
                let value = tex_value_to_lua(ctx, item);
                let _ = table.set_raw(&ctx, Value::Integer(index as i64 + 1), value);
            }
            table.into_value(ctx)
        }
        TexValue::Map(entries) => {
            let table = Table::new(&ctx);
            for (key, item) in entries {
                let value = tex_value_to_lua(ctx, item);
                let key = ctx.intern(key.as_bytes());
                let _ = table.set_raw(&ctx, key.into_value(ctx), value);
            }
            table.into_value(ctx)
        }
    }
}

fn glue_to_table<'gc>(ctx: Context<'gc>, glue: GlueSpec) -> Value<'gc> {
    let table = Table::new(&ctx);
    for (name, value) in [
        ("width", glue.width),
        ("stretch", glue.stretch),
        ("shrink", glue.shrink),
        ("stretch_order", glue.stretch_order),
        ("shrink_order", glue.shrink_order),
    ] {
        table.set_field(ctx, name, Value::Integer(value));
    }
    table.into_value(ctx)
}

fn value_to_glue<'gc>(
    ctx: Context<'gc>,
    value: Value<'gc>,
    error: &str,
) -> Result<GlueSpec, LuaError<'gc>> {
    match value {
        Value::Nil => Ok(GlueSpec::default()),
        Value::Integer(number) => Ok(GlueSpec {
            width: number,
            ..GlueSpec::default()
        }),
        Value::Number(number) => Ok(GlueSpec {
            width: round_half_up(number),
            ..GlueSpec::default()
        }),
        Value::String(text) => {
            let text = String::from_utf8_lossy(text.as_bytes());
            let width = parse_dimension_result(text.trim())
                .map_err(|message| lua_error(ctx, message))?;
            Ok(GlueSpec {
                width,
                ..GlueSpec::default()
            })
        }
        Value::Table(table) => {
            let get = |key: &str| -> Value<'gc> {
                let interned = ctx.intern(key.as_bytes());
                table.get_value(ctx, interned)
            };
            let component = |key: &str| -> Result<i64, LuaError<'gc>> {
                let value = get(key);
                match value {
                    Value::Nil => Ok(0),
                    Value::Integer(number) => Ok(number),
                    Value::Number(number) => Ok(round_half_up(number)),
                    Value::String(_) => {
                        let text = string_of(value).unwrap_or_default();
                        parse_dimension_result(text.trim()).map_err(|message| lua_error(ctx, message))
                    }
                    _ => Err(lua_error(ctx, "number expected in glue specification")),
                }
            };
            Ok(GlueSpec {
                width: component("width")?,
                stretch: component("stretch")?,
                shrink: component("shrink")?,
                stretch_order: component("stretch_order")?,
                shrink_order: component("shrink_order")?,
            })
        }
        _ => Err(lua_error(ctx, error)),
    }
}

fn value_to_tex_value<'gc>(
    ctx: Context<'gc>,
    kind: TexKind,
    value: Value<'gc>,
) -> Result<TexValue, LuaError<'gc>> {
    match kind {
        TexKind::Count
        | TexKind::Attribute
        | TexKind::Catcode
        | TexKind::Lccode
        | TexKind::Uccode
        | TexKind::Sfcode
        | TexKind::Mathcode
        | TexKind::Delcode => match value {
            Value::Integer(number) => Ok(TexValue::Int(number)),
            Value::Number(number) => Ok(TexValue::Int(round_half_up(number))),
            Value::String(text) => {
                let text = String::from_utf8_lossy(text.as_bytes());
                Ok(TexValue::Int(
                    parse_lua_integer(&text)
                        .or_else(|| text.trim().parse::<f64>().ok().map(round_half_up))
                        .unwrap_or(0),
                ))
            }
            _ => Err(lua_error(ctx, format!("unsupported {} value type", kind.name()))),
        },
        TexKind::Dimen => match value {
            Value::Integer(number) => Ok(TexValue::Int(number)),
            Value::Number(number) => Ok(TexValue::Int(round_half_up(number))),
            Value::String(text) => {
                let text = String::from_utf8_lossy(text.as_bytes());
                let dimension = parse_dimension_result(text.trim())
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(TexValue::Int(dimension))
            }
            _ => Err(lua_error(ctx, "unsupported dimen value type")),
        },
        TexKind::Skip
        | TexKind::MuSkip
        | TexKind::Glue
        | TexKind::MuGlue => Ok(TexValue::Glue(value_to_glue(ctx, value, "glue_spec expected")?)),
        TexKind::Toks => match value {
            Value::Nil => Ok(TexValue::Nil),
            Value::String(text) => Ok(TexValue::String(
                String::from_utf8_lossy(text.as_bytes()).into_owned(),
            )),
            Value::Integer(number) => Ok(TexValue::String(number.to_string())),
            Value::Number(number) => Ok(TexValue::String(number.to_string())),
            _ => Err(lua_error(ctx, "unsupported toks value type")),
        },
        TexKind::Box => Err(lua_error(
            ctx,
            "tex.box is handled by the interpreter's handle boundary",
        )),
        TexKind::List => match value {
            Value::Nil => Ok(TexValue::Nil),
            Value::Table(table) => {
                let mut entries = Vec::new();
                for (key, item) in table.iter() {
                    let key = match key {
                        Value::String(text) => String::from_utf8_lossy(text.as_bytes()).into_owned(),
                        Value::Integer(number) => number.to_string(),
                        _ => continue,
                    };
                    let item = match item {
                        Value::Integer(number) => TexValue::Int(number),
                        Value::Number(number) => TexValue::Int(round_half_up(number)),
                        Value::String(text) => {
                            TexValue::String(String::from_utf8_lossy(text.as_bytes()).into_owned())
                        }
                        Value::Boolean(flag) => TexValue::Int(i64::from(flag)),
                        _ => TexValue::Nil,
                    };
                    entries.push((key, item));
                }
                Ok(TexValue::Map(entries))
            }
            _ => Err(lua_error(ctx, "table expected")),
        },
        TexKind::Nest => match value {
            Value::Nil => Ok(TexValue::Nil),
            Value::Table(table) => {
                let mut entries = Vec::new();
                for (key, item) in table.iter() {
                    let key = match key {
                        Value::String(text) => String::from_utf8_lossy(text.as_bytes()).into_owned(),
                        Value::Integer(number) => number.to_string(),
                        _ => continue,
                    };
                    let item = match item {
                        Value::Integer(number) => TexValue::Int(number),
                        Value::Number(number) => TexValue::Int(round_half_up(number)),
                        Value::String(text) => {
                            TexValue::String(String::from_utf8_lossy(text.as_bytes()).into_owned())
                        }
                        Value::Boolean(flag) => TexValue::Int(i64::from(flag)),
                        _ => TexValue::Nil,
                    };
                    entries.push((key, item));
                }
                Ok(TexValue::Map(entries))
            }
            _ => Err(lua_error(ctx, "table expected")),
        },
    }
}

fn get_register<'gc>(
    ctx: Context<'gc>,
    state: &TexState,
    kind: TexKind,
    register: &TexRegister,
) -> Result<Value<'gc>, LuaError<'gc>> {
    let value = state
        .host
        .borrow_mut()
        .tex_get(kind, register)
        .map_err(|message| lua_error(ctx, message))?;
    Ok(tex_value_to_lua(ctx, value))
}

fn convert_register_key<'gc>(
    ctx: Context<'gc>,
    value: Value<'gc>,
) -> Result<TexRegister, LuaError<'gc>> {
    register_from_value(value).map_err(|message| lua_error(ctx, message))
}

fn set_register<'gc>(
    ctx: Context<'gc>,
    state: &TexState,
    kind: TexKind,
    register: &TexRegister,
    value: Value<'gc>,
) -> Result<(), LuaError<'gc>> {
    let converted = value_to_tex_value(ctx, kind, value)?;
    state
        .host
        .borrow_mut()
        .tex_set(kind, register, converted)
        .map_err(|message| lua_error(ctx, message))
}

fn install_register_table<'gc>(
    ctx: Context<'gc>,
    tex: Table<'gc>,
    name: &'static str,
    kind: TexKind,
    state: &Rc<TexState>,
) {
    let table = Table::new(&ctx);
    let meta = Table::new(&ctx);
    meta.set_field(
        ctx,
        "__index",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let Some(key) = args.get(1).copied() else {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                };
                let register = convert_register_key(ctx, key)?;
                let value = get_register(ctx, &state, kind, &register)?;
                stack.push_back(value);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    meta.set_field(
        ctx,
        "__newindex",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let Some(key) = args.get(1).copied() else {
                    return Err(lua_error(ctx, "register index expected"));
                };
                let value = args.get(2).copied().unwrap_or(Value::Nil);
                let register = convert_register_key(ctx, key)?;
                set_register(ctx, &state, kind, &register, value)?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    table.set_metatable(&ctx, Some(meta));
    tex.set_field(ctx, name, table);
}

fn roman_numeral(mut number: i64) -> String {
    if number <= 0 {
        return String::new();
    }
    const TABLE: [(i64, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    while number >= 1000 {
        out.push('m');
        number -= 1000;
        if out.len() > 1_000_000 {
            break;
        }
    }
    for (value, text) in TABLE.into_iter().skip(1) {
        while number >= value {
            out.push_str(text);
            number -= value;
        }
    }
    out
}

fn tex_badness(t: i64, s: i64) -> i64 {
    if t == 0 {
        return 0;
    }
    if s <= 0 {
        return 10000;
    }
    let t = i128::from(t);
    let s = i128::from(s);
    let r = if t <= 7_230_584 {
        (t * 297) / s
    } else if s >= 1_663_497 {
        t / (s / 297)
    } else {
        t
    };
    if r > 1290 {
        10000
    } else {
        let value = (r * r * r + 131_072) / 262_144;
        value.clamp(0, 10000) as i64
    }
}

fn table_of_strings<'gc>(ctx: Context<'gc>, names: &[String]) -> Table<'gc> {
    let table = Table::new(&ctx);
    for (index, name) in names.iter().enumerate() {
        let value = ctx.intern(name.as_bytes()).into_value(ctx);
        let _ = table.set_raw(&ctx, Value::Integer(index as i64 + 1), value);
    }
    table
}

fn get_kind_callback<'gc>(ctx: Context<'gc>, state: &Rc<TexState>, kind: TexKind) -> Callback<'gc> {
    let state = Rc::clone(state);
    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
        let args = args_of(&mut stack);
        let Some(key) = args.first().copied() else {
            return Err(lua_error(
                ctx,
                format!("argument of 'get{}' must be a string or a number", kind.name()),
            ));
        };
        let register = convert_register_key(ctx, key)?;
        let value = get_register(ctx, &state, kind, &register)?;
        stack.push_back(value);
        Ok(CallbackReturn::Return)
    })
}

fn set_kind_callback<'gc>(ctx: Context<'gc>, state: &Rc<TexState>, kind: TexKind) -> Callback<'gc> {
    let state = Rc::clone(state);
    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
        let args = args_of(&mut stack);
        let (global, protected, key, value) = match args.as_slice() {
            [Value::String(flag), key, value] if flag.as_bytes() == b"global" => {
                (true, false, *key, *value)
            }
            [Value::String(flag), key, value] if flag.as_bytes() == b"protected" => {
                (false, true, *key, *value)
            }
            [key, value] => (false, false, *key, *value),
            _ => {
                return Err(lua_error(
                    ctx,
                    format!("argument of 'set{}' must be a string or a number", kind.name()),
                ));
            }
        };
        let register = convert_register_key(ctx, key)?;
        let converted = value_to_tex_value(ctx, kind, value)?;
        state
            .host
            .borrow_mut()
            .tex_set_global(kind, &register, converted, global, protected)
            .map_err(|message| lua_error(ctx, message))?;
        Ok(CallbackReturn::Return)
    })
}

fn parse_register_name(name: &str) -> Option<(TexKind, TexRegister)> {
    const PREFIXES: [(&str, TexKind); 15] = [
        ("muskip", TexKind::MuSkip),
        ("muglue", TexKind::MuGlue),
        ("attribute", TexKind::Attribute),
        ("mathcode", TexKind::Mathcode),
        ("delcode", TexKind::Delcode),
        ("catcode", TexKind::Catcode),
        ("lccode", TexKind::Lccode),
        ("uccode", TexKind::Uccode),
        ("sfcode", TexKind::Sfcode),
        ("count", TexKind::Count),
        ("dimen", TexKind::Dimen),
        ("skip", TexKind::Skip),
        ("glue", TexKind::Glue),
        ("toks", TexKind::Toks),
        ("box", TexKind::Box),
    ];
    for (prefix, kind) in PREFIXES {
        if let Some(rest) = name.strip_prefix(prefix) {
            if let Ok(index) = rest.parse::<i64>() {
                return Some((kind, TexRegister::Index(index)));
            }
        }
    }
    None
}

fn value_to_generic_tex<'gc>(
    ctx: Context<'gc>,
    value: Value<'gc>,
) -> Result<TexValue, LuaError<'gc>> {
    match value {
        Value::Nil => Ok(TexValue::Nil),
        Value::Integer(number) => Ok(TexValue::Int(number)),
        Value::Number(number) => Ok(TexValue::Int(round_half_up(number))),
        Value::Boolean(flag) => Ok(TexValue::Int(i64::from(flag))),
        Value::String(text) => Ok(TexValue::String(
            String::from_utf8_lossy(text.as_bytes()).into_owned(),
        )),
        Value::Table(table) => {
            let mut entries = Vec::new();
            let mut is_list = true;
            for (index, (key, item)) in table.iter().enumerate() {
                if !matches!(key, Value::Integer(n) if n == index as i64 + 1) {
                    is_list = false;
                    break;
                }
                entries.push(value_to_generic_tex(ctx, item)?);
            }
            if is_list {
                Ok(TexValue::List(entries))
            } else {
                let mut map = Vec::new();
                for (key, item) in table.iter() {
                    let key = match key {
                        Value::String(text) => String::from_utf8_lossy(text.as_bytes()).into_owned(),
                        Value::Integer(number) => number.to_string(),
                        _ => continue,
                    };
                    map.push((key, value_to_generic_tex(ctx, item)?));
                }
                Ok(TexValue::Map(map))
            }
        }
        _ => Err(lua_error(ctx, "unsupported tex value type")),
    }
}

fn lua_value_to_named_tex<'gc>(
    ctx: Context<'gc>,
    value: Value<'gc>,
) -> Result<TexValue, LuaError<'gc>> {
    match value {
        Value::Integer(number) => Ok(TexValue::Int(number)),
        Value::Number(number) => Ok(TexValue::Int(round_half_up(number))),
        Value::Boolean(flag) => Ok(TexValue::Int(i64::from(flag))),
        Value::String(text) => {
            let text = String::from_utf8_lossy(text.as_bytes());
            if let Some(integer) = parse_lua_integer(&text) {
                Ok(TexValue::Int(integer))
            } else if let Ok(dimension) = parse_dimension_result(text.trim()) {
                Ok(TexValue::Int(dimension))
            } else {
                Ok(TexValue::String(text.into_owned()))
            }
        }
        Value::Table(table) => {
            let is_glue = ["width", "stretch", "shrink", "stretch_order", "shrink_order"]
                .iter()
                .any(|key| {
                    let key = ctx.intern(key.as_bytes());
                    !matches!(table.get_value(ctx, key), Value::Nil)
                });
            if is_glue {
                Ok(TexValue::Glue(value_to_glue(
                    ctx,
                    value,
                    "glue_spec expected",
                )?))
            } else {
                value_to_generic_tex(ctx, value)
            }
        }
        Value::Nil => Ok(TexValue::Nil),
        other => value_to_generic_tex(ctx, other),
    }
}

fn require_number<'gc>(ctx: Context<'gc>, value: Option<Value<'gc>>, what: &str) -> Result<i64, LuaError<'gc>> {
    match value {
        Some(value @ (Value::Integer(_) | Value::Number(_))) => {
            Ok(lua_round(value).unwrap_or(0))
        }
        _ => Err(lua_error(ctx, format!("argument must be a number for {what}"))),
    }
}

fn strict_integer_arg<'gc>(
    ctx: Context<'gc>,
    value: Value<'gc>,
    what: &str,
) -> Result<i64, LuaError<'gc>> {
    match value {
        Value::Integer(number) => Ok(number),
        Value::Number(number) => exact_float_integer(number).ok_or_else(|| {
            lua_error(
                ctx,
                format!("number has no integer representation for tex.{what}"),
            )
        }),
        Value::String(text) => {
            let text = String::from_utf8_lossy(text.as_bytes());
            parse_lua_integer(&text).ok_or_else(|| {
                lua_error(ctx, format!("number expected for tex.{what}"))
            })
        }
        other => Err(lua_error(
            ctx,
            format!("number expected for tex.{what}, got {}", other.type_name()),
        )),
    }
}

fn checked_character<'gc>(
    ctx: Context<'gc>,
    value: Value<'gc>,
    max: i64,
    what: &str,
) -> Result<i64, LuaError<'gc>> {
    let number = strict_integer_arg(ctx, value, what)?;
    if !(0..=max).contains(&number) {
        return Err(lua_error(
            ctx,
            format!("incorrect character value {number} for tex.{what}()"),
        ));
    }
    Ok(number)
}

fn install_catcode_callbacks<'gc>(
    ctx: Context<'gc>,
    tex: Table<'gc>,
    state: &Rc<TexState>,
) {
    tex.set_field(
        ctx,
        "getcatcode",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let (table, ch_value) = match args.as_slice() {
                    [ch] => (None, *ch),
                    [first, ch] => {
                        let table = match first {
                            Value::Integer(_) | Value::Number(_) => {
                                Some(strict_integer_arg(ctx, *first, "getcatcode")?)
                            }
                            _ => None,
                        };
                        (table, *ch)
                    }
                    _ => {
                        return Err(lua_error(
                            ctx,
                            "wrong number of arguments to tex.getcatcode",
                        ));
                    }
                };
                let ch = checked_character(ctx, ch_value, MAX_CHARACTER, "getcatcode")?;
                let value = match table {
                    None => {
                        let raw = state
                            .host
                            .borrow_mut()
                            .tex_get(TexKind::Catcode, &TexRegister::Index(ch))
                            .map_err(|message| lua_error(ctx, message))?;
                        tex_value_to_lua(ctx, raw)
                    }
                    Some(table) => {
                        if !(0..=CATCODE_TABLE_MAX).contains(&table) {
                            return Err(lua_error(
                                ctx,
                                format!(
                                    "incorrect catcode table value {table} for tex.getcatcode()"
                                ),
                            ));
                        }
                        if let Some(code) = u16::try_from(table)
                            .ok()
                            .and_then(|table| state.catcode_tables.borrow().get(table, ch))
                        {
                            Value::Integer(i64::from(code))
                        } else {
                            let code = state
                                .host
                                .borrow_mut()
                                .tex_get_catcode_in_table(table, ch)
                                .map_err(|message| lua_error(ctx, message))?;
                            Value::Integer(code)
                        }
                    }
                };
                stack.push_back(value);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "setcatcode",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let mut global = false;
                let mut protected = false;
                let mut index = 0usize;
                while let Some(value) = args.get(index).copied() {
                    let Value::String(flag) = value else {
                        break;
                    };
                    if flag.as_bytes() == b"global" {
                        global = true;
                    } else if flag.as_bytes() == b"protected" {
                        protected = true;
                    } else {
                        break;
                    }
                    index += 1;
                }
                let rest = &args[index.min(args.len())..];
                let (table, ch_value, value) = match rest {
                    [ch, value] => (None, *ch, *value),
                    [table, ch, value] => {
                        let table = strict_integer_arg(ctx, *table, "setcatcode")?;
                        (Some(table), *ch, *value)
                    }
                    _ => {
                        return Err(lua_error(
                            ctx,
                            "wrong number of arguments to tex.setcatcode",
                        ));
                    }
                };
                let ch = checked_character(ctx, ch_value, MAX_CHARACTER, "setcatcode")?;
                let code = checked_character(ctx, value, MAX_CATCODE, "setcatcode")?;
                match table {
                    None => {
                        state
                            .host
                            .borrow_mut()
                            .tex_set_global(
                                TexKind::Catcode,
                                &TexRegister::Index(ch),
                                TexValue::Int(code),
                                global,
                                protected,
                            )
                            .map_err(|message| lua_error(ctx, message))?;
                    }
                    Some(table) => {
                        if !(0..=CATCODE_TABLE_MAX).contains(&table) {
                            return Err(lua_error(
                                ctx,
                                format!(
                                    "incorrect catcode table value {table} for tex.setcatcode()"
                                ),
                            ));
                        }
                        let active = match state.host.borrow_mut().tex_get_named("catcodetable") {
                            Ok(TexValue::Int(active)) => Some(active),
                            _ => None,
                        };
                        if active == Some(table) {
                            state
                                .host
                                .borrow_mut()
                                .tex_set_global(
                                    TexKind::Catcode,
                                    &TexRegister::Index(ch),
                                    TexValue::Int(code),
                                    global,
                                    protected,
                                )
                                .map_err(|message| lua_error(ctx, message))?;
                        } else {
                            let handled = state
                                .host
                                .borrow_mut()
                                .tex_set_catcode_in_table(table, ch, code, global, protected)
                                .map_err(|message| lua_error(ctx, message))?;
                            if !handled {
                                let table = u16::try_from(table).map_err(|_| {
                                    lua_error(ctx, "invalid catcode table id")
                                })?;
                                state
                                    .catcode_tables
                                    .borrow_mut()
                                    .set(table, ch, code as u8)
                                    .map_err(|message| lua_error(ctx, message))?;
                                state.catcode_tables.borrow_mut().mark_valid(table);
                            }
                        }
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
}

fn install_helpers<'gc>(ctx: Context<'gc>, tex: Table<'gc>, state: &Rc<TexState>) {
    // Pure conversions.
    tex.set_field(
        ctx,
        "round",
        Callback::from_fn(&ctx, |_ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let value = args
                .first()
                .copied()
                .and_then(to_f64)
                .unwrap_or(0.0);
            stack.push_back(Value::Integer(round_half_up(value)));
            Ok(CallbackReturn::Return)
        }),
    );
    tex.set_field(
        ctx,
        "sp",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let value = args.first().copied().unwrap_or(Value::Nil);
            let result = match value {
                Value::Integer(number) => number,
                Value::Number(number) => round_half_up(number),
                Value::String(text) => {
                    let text = String::from_utf8_lossy(text.as_bytes());
                    parse_dimension_result(text.trim()).map_err(|message| lua_error(ctx, message))?
                }
                _ => return Err(lua_error(ctx, "argument must be a string or a number")),
            };
            stack.push_back(Value::Integer(result));
            Ok(CallbackReturn::Return)
        }),
    );
    tex.set_field(
        ctx,
        "number",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let value = to_lua_integer(args.first().copied().unwrap_or(Value::Nil));
            let text = value.to_string();
            stack.push_back(ctx.intern(text.as_bytes()).into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    tex.set_field(
        ctx,
        "romannumeral",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let value = to_lua_integer(args.first().copied().unwrap_or(Value::Nil));
            let text = roman_numeral(value);
            stack.push_back(ctx.intern(text.as_bytes()).into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    tex.set_field(
        ctx,
        "badness",
        Callback::from_fn(&ctx, |_ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let t = to_lua_integer(args.first().copied().unwrap_or(Value::Nil));
            let s = to_lua_integer(args.get(1).copied().unwrap_or(Value::Nil));
            stack.push_back(Value::Integer(tex_badness(t, s)));
            Ok(CallbackReturn::Return)
        }),
    );
    tex.set_field(
        ctx,
        "scale",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let first = args.first().copied().unwrap_or(Value::Nil);
            let delta = args
                .get(1)
                .copied()
                .and_then(to_f64)
                .ok_or_else(|| lua_error(ctx, "number expected for scale"))?;
            let scale_one = |value: Value<'gc>| -> Value<'gc> {
                match value {
                    Value::Integer(number) => {
                        let shifted = number as f64 * delta + 0.5;
                        if shifted.abs() > 1073741823.0 {
                            Value::Integer(if shifted.is_sign_negative() {
                                -1073741823
                            } else {
                                1073741823
                            })
                        } else {
                            Value::Integer(shifted.floor() as i64)
                        }
                    }
                    Value::Number(number) => {
                        let shifted = number * delta + 0.5;
                        if shifted.abs() > 1073741823.0 {
                            Value::Integer(if shifted.is_sign_negative() {
                                -1073741823
                            } else {
                                1073741823
                            })
                        } else {
                            Value::Integer(shifted.floor() as i64)
                        }
                    }
                    other => other,
                }
            };
            match first {
                Value::Table(table) => {
                    let result = Table::new(&ctx);
                    for (key, value) in table.iter() {
                        let value = scale_one(value);
                        let _ = result.set_raw(&ctx, key, value);
                    }
                    stack.push_back(result.into_value(ctx));
                }
                value => stack.push_back(scale_one(value)),
            }
            Ok(CallbackReturn::Return)
        }),
    );
    tex.set_field(
        ctx,
        "getmodevalues",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let table = Table::new(&ctx);
            for (number, name) in [
                (0i64, "unset"),
                (1, "vertical"),
                (134, "horizontal"),
                (267, "math"),
            ] {
                let value = ctx.intern(name.as_bytes()).into_value(ctx);
                let _ = table.set_raw(&ctx, Value::Integer(number), value);
            }
            stack.push_back(table.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    tex.set_field(ctx, "luatexversion", Value::Integer(LUATEX_VERSION));
    tex.set_field(
        ctx,
        "luatexrevision",
        ctx.intern(LUATEX_REVISION.as_bytes()).into_value(ctx),
    );

    // The TeX random generator (identical state and arithmetic to tex.web).
    let init_rand = {
        let state = Rc::clone(state);
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let seed = require_number(ctx, args.first().copied(), "init_rand")?;
            state.rng.borrow_mut().init(seed);
            Ok(CallbackReturn::Return)
        })
    };
    tex.set_field(ctx, "init_rand", init_rand);
    tex.set_field(ctx, "lua_math_randomseed", init_rand);
    let uniform_rand = {
        let state = Rc::clone(state);
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let bound = require_number(ctx, args.first().copied(), "uniform_rand")?;
            let value = state.rng.borrow_mut().unif_rand_value(bound);
            stack.push_back(Value::Integer(value));
            Ok(CallbackReturn::Return)
        })
    };
    tex.set_field(ctx, "uniform_rand", uniform_rand);
    tex.set_field(ctx, "uniformdeviate", uniform_rand);
    tex.set_field(
        ctx,
        "normal_rand",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |_ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                let value = state.rng.borrow_mut().norm_rand_value();
                stack.push_back(Value::Integer(value));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "lua_math_random",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let value = state
                    .rng
                    .borrow_mut()
                    .lua_random(&args)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(Value::Number(value));
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Register tables that have no interpreter-owned handle boundary.
    for (name, kind) in [
        ("count", TexKind::Count),
        ("dimen", TexKind::Dimen),
        ("attribute", TexKind::Attribute),
        ("skip", TexKind::Skip),
        ("muskip", TexKind::MuSkip),
        ("glue", TexKind::Glue),
        ("muglue", TexKind::MuGlue),
        ("catcode", TexKind::Catcode),
        ("lccode", TexKind::Lccode),
        ("uccode", TexKind::Uccode),
        ("sfcode", TexKind::Sfcode),
        ("mathcode", TexKind::Mathcode),
        ("delcode", TexKind::Delcode),
    ] {
        install_register_table(ctx, tex, name, kind, state);
    }
    // `tex.box` and `tex.toks` keep the handle/snapshot protocol TEX_LIBRARY
    // installed; the get/set wrappers for the other registers are added here.
    for (kind, get_name, set_name) in [
        (TexKind::Count, "getcount", "setcount"),
        (TexKind::Dimen, "getdimen", "setdimen"),
        (TexKind::Attribute, "getattribute", "setattribute"),
        (TexKind::Skip, "getskip", "setskip"),
        (TexKind::MuSkip, "getmuskip", "setmuskip"),
        (TexKind::Glue, "getglue", "setglue"),
        (TexKind::MuGlue, "getmuglue", "setmuglue"),
        (TexKind::Catcode, "getcatcode", "setcatcode"),
        (TexKind::Lccode, "getlccode", "setlccode"),
        (TexKind::Uccode, "getuccode", "setuccode"),
        (TexKind::Sfcode, "getsfcode", "setsfcode"),
        (TexKind::Mathcode, "getmathcode", "setmathcode"),
        (TexKind::Delcode, "getdelcode", "setdelcode"),
    ] {
        if kind == TexKind::Catcode {
            continue;
        }
        tex.set_field(ctx, get_name, get_kind_callback(ctx, state, kind));
        tex.set_field(ctx, set_name, set_kind_callback(ctx, state, kind));
    }
    install_catcode_callbacks(ctx, tex, state);

    // `tex.lists` is a keyed table; `tex.nest` is an array of nest levels.
    let lists = Table::new(&ctx);
    let lists_meta = Table::new(&ctx);
    lists_meta.set_field(
        ctx,
        "__index",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let key = args
                    .get(1)
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string key expected for tex.lists"))?;
                let value = get_register(ctx, &state, TexKind::List, &TexRegister::Name(key))?;
                stack.push_back(value);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    lists_meta.set_field(
        ctx,
        "__newindex",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let key = args
                    .get(1)
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string key expected for tex.lists"))?;
                let raw = args.get(2).copied().unwrap_or(Value::Nil);
                let converted = value_to_generic_tex(ctx, raw)?;
                state
                    .host
                    .borrow_mut()
                    .tex_set(TexKind::List, &TexRegister::Name(key), converted)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    lists.set_metatable(&ctx, Some(lists_meta));
    tex.set_field(ctx, "lists", lists);

    let nest = Table::new(&ctx);
    let nest_meta = Table::new(&ctx);
    nest_meta.set_field(
        ctx,
        "__index",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let key = args.get(1).copied().unwrap_or(Value::Nil);
                let register = convert_register_key(ctx, key)?;
                let value = get_register(ctx, &state, TexKind::Nest, &register)?;
                stack.push_back(value);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    nest_meta.set_field(
        ctx,
        "__newindex",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let key = args.get(1).copied().unwrap_or(Value::Nil);
                let register = convert_register_key(ctx, key)?;
                let raw = args.get(2).copied().unwrap_or(Value::Nil);
                let converted = value_to_generic_tex(ctx, raw)?;
                state
                    .host
                    .borrow_mut()
                    .tex_set(TexKind::Nest, &register, converted)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    nest.set_metatable(&ctx, Some(nest_meta));
    tex.set_field(ctx, "nest", nest);

    for (get_name, set_name, kind) in [
        ("getlist", "setlist", TexKind::List),
        ("getnest", "setnest", TexKind::Nest),
    ] {
        tex.set_field(
            ctx,
            get_name,
            Callback::from_fn(&ctx, {
                let state = Rc::clone(state);
                move |ctx, _, mut stack| {
                    let _ = args_of(&mut stack);
                    let value =
                        get_register(ctx, &state, kind, &TexRegister::Index(0))?;
                    stack.push_back(value);
                    Ok(CallbackReturn::Return)
                }
            }),
        );
        tex.set_field(
            ctx,
            set_name,
            Callback::from_fn(&ctx, {
                let state = Rc::clone(state);
                move |ctx, _, mut stack| {
                    let args = args_of(&mut stack);
                    let raw = args.first().copied().unwrap_or(Value::Nil);
                    let converted = value_to_generic_tex(ctx, raw)?;
                    state
                        .host
                        .borrow_mut()
                        .tex_set(kind, &TexRegister::Index(0), converted)
                        .map_err(|message| lua_error(ctx, message))?;
                    Ok(CallbackReturn::Return)
                }
            }),
        );
    }

    // Generic `tex.get`/`tex.set`.
    tex.set_field(
        ctx,
        "get",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let name = args
                    .first()
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for tex.get"))?;
                let value = match name.as_str() {
                    "luatexversion" => TexValue::Int(LUATEX_VERSION),
                    "luatexrevision" => TexValue::String(LUATEX_REVISION.to_string()),
                    "inputlineno" => {
                        let line = state
                            .host
                            .borrow_mut()
                            .tex_input_line_no()
                            .map_err(|message| lua_error(ctx, message))?;
                        TexValue::Int(line)
                    }
                    _ => {
                        if let Some((kind, register)) = parse_register_name(&name) {
                            state
                                .host
                                .borrow_mut()
                                .tex_get(kind, &register)
                                .map_err(|message| lua_error(ctx, message))?
                        } else {
                            state
                                .host
                                .borrow_mut()
                                .tex_get_named(&name)
                                .map_err(|message| lua_error(ctx, message))?
                        }
                    }
                };
                stack.push_back(tex_value_to_lua(ctx, value));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "set",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let mut global = false;
                let mut name_index = 0usize;
                if let Some(Value::String(flag)) = args.first().copied() {
                    if flag.as_bytes() == b"global" && args.len() >= 3 {
                        global = true;
                        name_index = 1;
                    }
                }
                let name = args
                    .get(name_index)
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for tex.set"))?;
                let raw = args
                    .get(name_index + 1)
                    .copied()
                    .unwrap_or(Value::Nil);
                if name == "inputlineno" {
                    // A read-only last item: LuaTeX accepts the assignment
                    // and leaves the value alone.
                    return Ok(CallbackReturn::Return);
                }
                if let Some((kind, register)) = parse_register_name(&name) {
                    let converted = value_to_tex_value(ctx, kind, raw)?;
                    state
                        .host
                        .borrow_mut()
                        .tex_set_global(kind, &register, converted, global, false)
                        .map_err(|message| lua_error(ctx, message))?;
                } else {
                    let converted = lua_value_to_named_tex(ctx, raw)?;
                    state
                        .host
                        .borrow_mut()
                        .tex_set_named_global(&name, converted, global)
                        .map_err(|message| lua_error(ctx, message))?;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Engine commands and metadata queries routed through the host.
    tex.set_field(
        ctx,
        "hashtokens",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                let names = state
                    .host
                    .borrow_mut()
                    .tex_hashtokens()
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(table_of_strings(ctx, &names).into_value(ctx));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "primitives",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                let names = state
                    .host
                    .borrow_mut()
                    .tex_primitives()
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(table_of_strings(ctx, &names).into_value(ctx));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "extraprimitives",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let groups: Vec<String> = args.iter().filter_map(|value| string_of(*value)).collect();
                let names = state
                    .host
                    .borrow_mut()
                    .tex_extraprimitives(&groups)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(table_of_strings(ctx, &names).into_value(ctx));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "getlocallevel",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                let level = state
                    .host
                    .borrow_mut()
                    .tex_get_local_level()
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(Value::Integer(level));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "getpagestate",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                let level = state
                    .host
                    .borrow_mut()
                    .tex_get_page_state()
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(Value::Integer(level));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "show_context",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                state
                    .host
                    .borrow_mut()
                    .tex_show_context()
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "forcehmode",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let leave = match args.first().copied() {
                    Some(Value::Boolean(flag)) => flag,
                    _ => true,
                };
                state
                    .host
                    .borrow_mut()
                    .tex_forcehmode(leave)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "runtoks",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let first = args.first().copied().unwrap_or(Value::Nil);
                if let Value::Function(function) = first {
                    return Ok(CallbackReturn::Call {
                        function,
                        then: None,
                    });
                }
                let register = convert_register_key(ctx, first)?;
                let grouped = matches!(args.get(2).copied(), Some(Value::Boolean(true)));
                state
                    .host
                    .borrow_mut()
                    .tex_runtoks(&register, grouped)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "quittoks",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                state
                    .host
                    .borrow_mut()
                    .tex_quittoks()
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "error",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let message = args
                .first()
                .copied()
                .and_then(string_of)
                .unwrap_or_else(|| "tex.error".to_string());
            let mut full = message;
            if let Some(Value::Table(table)) = args.get(1).copied() {
                let mut index = 1i64;
                loop {
                    let value = table.get_value(ctx, Value::Integer(index));
                    let Value::String(text) = value else {
                        break;
                    };
                    full.push('\n');
                    full.push_str(&String::from_utf8_lossy(text.as_bytes()));
                    index += 1;
                }
            }
            Err(lua_error(ctx, full))
        }),
    );

    // Math parameter hooks.
    tex.set_field(
        ctx,
        "getmath",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let param = args
                    .first()
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for tex.getmath"))?;
                let style = args
                    .get(1)
                    .copied()
                    .and_then(string_of)
                    .unwrap_or_else(|| "text".to_string());
                let value = state
                    .host
                    .borrow_mut()
                    .tex_get_math(&param, &style)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(tex_value_to_lua(ctx, value));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_field(
        ctx,
        "setmath",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let param = args
                    .first()
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for tex.setmath"))?;
                let (style, value) = if args.len() >= 3 {
                    (
                        args.get(1).copied().and_then(string_of).unwrap_or_else(|| "text".to_string()),
                        to_lua_integer(args.get(2).copied().unwrap_or(Value::Nil)),
                    )
                } else {
                    (
                        "text".to_string(),
                        to_lua_integer(args.get(1).copied().unwrap_or(Value::Nil)),
                    )
                };
                state
                    .host
                    .borrow_mut()
                    .tex_set_math(&param, &style, value)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Synctex hooks.
    for (name, setter) in [
        ("get_synctex_mode", false),
        ("set_synctex_mode", true),
        ("get_synctex_tag", false),
        ("set_synctex_tag", true),
        ("force_synctex_tag", true),
        ("force_synctex_line", true),
        ("set_synctex_line", true),
        ("get_synctex_line", false),
        ("set_synctex_no_files", true),
    ] {
        let state = Rc::clone(state);
        tex.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let arg = if setter {
                    Some(to_lua_integer(args.first().copied().unwrap_or(Value::Nil)))
                } else {
                    None
                };
                let result = state
                    .host
                    .borrow_mut()
                    .tex_synctex(name, arg)
                    .map_err(|message| lua_error(ctx, message))?;
                if !setter {
                    stack.push_back(Value::Integer(result));
                }
                Ok(CallbackReturn::Return)
            }),
        );
    }

    // Engine commands without a dedicated host method.
    for name in [
        "shipout",
        "definefont",
        "linebreak",
        "resetparagraph",
        "triggerbuildpage",
        "saveboxresource",
        "useboxresource",
        "getboxresourcebox",
        "getboxresourcedimensions",
        "fontidentifier",
        "fontname",
        "getdelcodes",
        "getmathcodes",
        "getmark",
        "scantoks",
        "splitbox",
        "run",
        "finish",
    ] {
        let state = Rc::clone(state);
        tex.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let mut converted = Vec::new();
                for arg in args {
                    converted.push(value_to_generic_tex(ctx, arg)?);
                }
                let result = state
                    .host
                    .borrow_mut()
                    .tex_call(name, &converted)
                    .map_err(|message| lua_error(ctx, message))?;
                let value = tex_value_to_lua(ctx, result);
                if !matches!(value, Value::Nil) {
                    stack.push_back(value);
                }
                Ok(CallbackReturn::Return)
            }),
        );
    }

    // Register-domain predicates.
    for name in [
        "iscount", "isdimen", "isskip", "ismuskip", "istoks", "isglue",
        "ismuglue", "isattribute", "isbox",
    ] {
        tex.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, move |_ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let value = args.first().copied().unwrap_or(Value::Nil);
                let key = match value {
                    Value::Integer(number) if (0..=65535).contains(&number) => Some(number),
                    Value::Number(number) if number.fract() == 0.0 && (0.0..=65535.0).contains(&number) => {
                        Some(number as i64)
                    }
                    _ => None,
                };
                if matches!(name, "isbox") {
                    stack.push_back(Value::Boolean(key.is_some()));
                } else if let Some(key) = key {
                    stack.push_back(Value::Integer(key));
                } else {
                    stack.push_back(Value::Boolean(false));
                }
                Ok(CallbackReturn::Return)
            }),
        );
    }
    // Every name in the reference `tex` table is present.  Names not
    // installed explicitly above exist as host calls, so a package can find
    // them and a missing engine hook is still a clear error.
    for name in TEX_FUNCTIONS {
        if matches!(tex.get_value(ctx, *name), Value::Nil) {
            let state = Rc::clone(state);
            let name: &'static str = name;
            tex.set_field(
                ctx,
                name,
                Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                    let args = args_of(&mut stack);
                    let mut converted = Vec::new();
                    for arg in args {
                        converted.push(value_to_generic_tex(ctx, arg)?);
                    }
                    let result = state
                        .host
                        .borrow_mut()
                        .tex_call(name, &converted)
                        .map_err(|message| lua_error(ctx, message))?;
                    let value = tex_value_to_lua(ctx, result);
                    if !matches!(value, Value::Nil) {
                        stack.push_back(value);
                    }
                    Ok(CallbackReturn::Return)
                }),
            );
        }
    }
    let meta = Table::new(&ctx);
    meta.set_field(
        ctx,
        "__index",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let key = args.get(1).copied().and_then(string_of);
                let value = match key {
                    Some(key) if key == "inputlineno" => state
                        .host
                        .borrow_mut()
                        .tex_input_line_no()
                        .map_or(Value::Nil, Value::Integer),
                    Some(key) => state
                        .host
                        .borrow_mut()
                        .tex_get_named(&key)
                        .map_or(Value::Nil, |value| tex_value_to_lua(ctx, value)),
                    None => Value::Nil,
                };
                stack.push_back(value);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    meta.set_field(
        ctx,
        "__newindex",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let key_value = args.get(1).copied().unwrap_or(Value::Nil);
                let raw = args.get(2).copied().unwrap_or(Value::Nil);
                let Some(key) = string_of(key_value) else {
                    if let Some(Value::Table(table)) = args.first().copied() {
                            let _ = table.set_raw(&ctx, key_value, raw);
                    }
                    return Ok(CallbackReturn::Return);
                };
                let converted = if key == "catcodetable" {
                    value_to_tex_value(ctx, TexKind::Count, raw)?
                } else {
                    lua_value_to_named_tex(ctx, raw)?
                };
                let result = state
                    .host
                    .borrow_mut()
                    .tex_set_named(&key, converted);
                if let Err(message) = result {
                    let fallback = key != "catcodetable"
                        && (message.contains("unknown eqtb name")
                            || message.contains("not host-settable")
                            || message.contains("requires a host hook"));
                    if fallback {
                        if let Some(Value::Table(table)) = args.first().copied() {
                        let _ = table.set_raw(&ctx, key_value, raw);
                        }
                    } else {
                        return Err(lua_error(ctx, message));
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    tex.set_metatable(&ctx, Some(meta));
}

/// Install the LuaTeX `tex` extensions over the table `TEX_LIBRARY` built.
pub(crate) fn install<'gc>(ctx: Context<'gc>, state: &Rc<TexState>) {
    let tex: Table<'gc> = match ctx.get_global_value("tex") {
        Value::Table(table) => table,
        _ => {
            let table = Table::new(&ctx);
            ctx.set_global("tex", table);
            table
        }
    };
    install_helpers(ctx, tex, state);
}

/// Maximum TeX command id in LuaTeX 1.22. Kept here for the token library.
pub(crate) const MAX_COMMAND_CMD: i32 = MAX_COMMAND;
pub(crate) const BIGGEST_CHAR_VALUE: i64 = BIGGEST_CHAR;
