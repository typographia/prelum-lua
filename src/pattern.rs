//! Lua patterns: Lua 5.4's matcher (`lstrlib.c`), ported to byte slices.
//!
//! `piccolo` ships `string.byte`/`char`/`len`/`lower`/`upper`/`sub` and no
//! pattern functions, and the first Lua a LuaTeX document runs that is not
//! TeX -- pgf's `graphdrawing` -- reads its own source with `string.match`.
//! This is the reference matcher: the same classes, the same `%b` balance
//! and `%f` frontier items, the same 32-capture limit, and the same 200-step
//! recursion budget, so a pathological pattern errors where Lua's does, not
//! where the Rust stack dies.
//!
//! `string.gsub` is written in Lua in `native.rs` on top of `string.find`:
//! a replacement can be a function or a table, and a callback cannot
//! re-enter the interpreter to call it.

use core::cell::RefCell;
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Context, Error, IntoValue, Stack, String as LuaString, Table, Value,
};

/// The escape byte of the pattern language.
const L_ESC: u8 = b'%';
/// Lua's `LUA_MAXCAPTURES`.
const MAX_CAPTURES: usize = 32;
const CAP_UNFINISHED: isize = -1;
const CAP_POSITION: isize = -2;
/// Lua's `MAXCCALLS`: the recursion budget of one match.
const MATCH_DEPTH: u32 = 200;
/// The characters Lua calls special, for the no-pattern fast path.
const SPECIALS: &[u8] = b"^$*+?.([%-";

/// One match in progress: the subject, the pattern, and the captures so far.
///
/// The C original holds pointers; positions here are byte offsets, which is
/// the same arithmetic with the borrow checker's blessing.
struct MatchState<'s> {
    src: &'s [u8],
    pat: &'s [u8],
    depth: u32,
    level: usize,
    /// `(start, len)`, where `len` is `CAP_UNFINISHED`/`CAP_POSITION` for an
    /// open capture and a position capture.
    capture: [(usize, isize); MAX_CAPTURES],
}

impl<'s> MatchState<'s> {
    fn new(src: &'s [u8], pat: &'s [u8]) -> MatchState<'s> {
        MatchState {
            src,
            pat,
            depth: MATCH_DEPTH,
            level: 0,
            capture: [(0, 0); MAX_CAPTURES],
        }
    }

    /// Lua's `reprepstate`: a fresh attempt from the same start.
    fn restart(&mut self) {
        self.level = 0;
        self.depth = MATCH_DEPTH;
    }
}

/// Register the pattern half of the `string` library.
pub(crate) fn register<'gc>(ctx: Context<'gc>, string: Table<'gc>) {
    string.set_field(
        ctx,
        "find",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            find_aux(ctx, &args, true, "find", &mut stack)
        }),
    );
    string.set_field(
        ctx,
        "match",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            find_aux(ctx, &args, false, "match", &mut stack)
        }),
    );
    string.set_field(
        ctx,
        "gmatch",
        Callback::from_fn(&ctx, |ctx, _, mut stack| gmatch(ctx, &mut stack)),
    );
    string.set_field(
        ctx,
        "rep",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args: Vec<Value> = stack.drain(..).collect();
            rep(ctx, &args, &mut stack)
        }),
    );
}

/// The error a pattern or an argument raises, as a Lua value.
fn raised<'gc>(ctx: Context<'gc>, message: String) -> Error<'gc> {
    message.into_value(ctx).into()
}

fn bad_argument<'gc>(
    ctx: Context<'gc>,
    index: usize,
    name: &str,
    expected: &str,
    got: &str,
) -> Error<'gc> {
    raised(
        ctx,
        format!(
            "bad argument #{} to '{}' ({} expected, got {})",
            index + 1,
            name,
            expected,
            got
        ),
    )
}

/// `luaL_checklstring`: a string, or a number, which Lua coerces.
fn check_string<'gc>(
    ctx: Context<'gc>,
    args: &[Value<'gc>],
    index: usize,
    name: &str,
) -> Result<LuaString<'gc>, Error<'gc>> {
    match args.get(index) {
        Some(Value::String(s)) => Ok(*s),
        Some(v @ (Value::Integer(_) | Value::Number(_))) => {
            Ok(ctx.intern(v.display().to_string().as_bytes()))
        }
        Some(v) => Err(bad_argument(ctx, index, name, "string", v.type_name())),
        None => Err(bad_argument(ctx, index, name, "string", "no value")),
    }
}

/// `luaL_checkinteger`: an integer, an integral float, or a numeral string.
fn check_integer<'gc>(
    ctx: Context<'gc>,
    args: &[Value<'gc>],
    index: usize,
    name: &str,
) -> Result<i64, Error<'gc>> {
    match args.get(index) {
        Some(Value::Integer(i)) => Ok(*i),
        Some(Value::Number(f)) if f.fract() == 0.0 && f.is_finite() => Ok(*f as i64),
        Some(Value::String(s)) => core::str::from_utf8(s.as_bytes())
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .map_or_else(
                || {
                    Err(raised(
                        ctx,
                        format!(
                            "bad argument #{} to '{}' (number expected, got string)",
                            index + 1,
                            name
                        ),
                    ))
                },
                Ok,
            ),
        Some(Value::Number(_)) => Err(raised(
            ctx,
            format!(
                "bad argument #{} to '{}' (number has no integer representation)",
                index + 1,
                name
            ),
        )),
        Some(v) => Err(bad_argument(ctx, index, name, "number", v.type_name())),
        None => Err(bad_argument(ctx, index, name, "number", "no value")),
    }
}

fn truthy(value: Option<&Value<'_>>) -> bool {
    !matches!(value, None | Some(Value::Nil) | Some(Value::Boolean(false)))
}

/// Lua's `posrelatI`: a 1-based position, negative from the end, clipped to 1.
fn pos_relative(pos: i64, len: usize) -> i64 {
    if pos >= 1 {
        pos
    } else if pos == 0 || pos < -(len as i64) {
        1
    } else {
        len as i64 + pos + 1
    }
}

/// `string.find` and `string.match`, which differ only in what they return.
fn find_aux<'gc>(
    ctx: Context<'gc>,
    args: &[Value<'gc>],
    find: bool,
    name: &str,
    stack: &mut Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let subject = check_string(ctx, args, 0, name)?;
    let pattern = check_string(ctx, args, 1, name)?;
    let s = subject.as_bytes();
    let p = pattern.as_bytes();
    let init = match args.get(2) {
        Some(Value::Nil) | None => 1,
        Some(_) => check_integer(ctx, args, 2, name)?,
    };
    let init = pos_relative(init, s.len()) - 1;
    if init > s.len() as i64 {
        stack.push_back(Value::Nil);
        return Ok(CallbackReturn::Return);
    }
    let init = init as usize;
    if find && (truthy(args.get(3)) || no_specials(p)) {
        if let Some(offset) = find_plain(&s[init..], p) {
            let start = init + offset;
            stack.push_back(Value::Integer(start as i64 + 1));
            stack.push_back(Value::Integer((start + p.len()) as i64));
            return Ok(CallbackReturn::Return);
        }
    } else {
        let anchor = p.first() == Some(&b'^');
        let pat = if anchor { &p[1..] } else { p };
        let mut ms = MatchState::new(s, pat);
        let mut at = init;
        loop {
            ms.restart();
            if let Some(end) = do_match(&mut ms, at, 0).map_err(|message| raised(ctx, message))? {
                if find {
                    stack.push_back(Value::Integer(at as i64 + 1));
                    stack.push_back(Value::Integer(end as i64));
                    push_captures(&ms, ctx, stack, at, end, false)?;
                } else {
                    push_captures(&ms, ctx, stack, at, end, true)?;
                }
                return Ok(CallbackReturn::Return);
            }
            at += 1;
            if at > s.len() || anchor {
                break;
            }
        }
    }
    stack.push_back(Value::Nil);
    Ok(CallbackReturn::Return)
}

/// Whether a pattern has no special characters, so `find` can skip the
/// matcher (`nospecials` in the reference).
fn no_specials(pattern: &[u8]) -> bool {
    !pattern.iter().any(|byte| SPECIALS.contains(byte))
}

/// A literal substring search, the way `lmemfind` does it.
fn find_plain(src: &[u8], pat: &[u8]) -> Option<usize> {
    if pat.is_empty() {
        Some(0)
    } else if pat.len() > src.len() {
        None
    } else {
        src.windows(pat.len()).position(|window| window == pat)
    }
}

/// The state behind a `string.gmatch` iterator.
struct GMatch {
    src: Vec<u8>,
    pat: Vec<u8>,
    pos: usize,
    last: Option<usize>,
}

fn gmatch<'gc>(
    ctx: Context<'gc>,
    stack: &mut Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let args: Vec<Value> = stack.drain(..).collect();
    let subject = check_string(ctx, &args, 0, "gmatch")?;
    let pattern = check_string(ctx, &args, 1, "gmatch")?;
    let src = subject.as_bytes().to_vec();
    let pat = pattern.as_bytes().to_vec();
    let init = match args.get(2) {
        Some(Value::Nil) | None => 1,
        Some(_) => check_integer(ctx, &args, 2, "gmatch")?,
    };
    let init = pos_relative(init, src.len()) - 1;
    let state = Rc::new(RefCell::new(GMatch {
        src,
        pat,
        pos: init as usize,
        last: None,
    }));
    let iter = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
        // The generic loop calls with `(state, control)`; none of it is a
        // result, so the stack starts empty.
        stack.drain(..).for_each(drop);
        let mut guard = state.borrow_mut();
        let GMatch {
            src,
            pat,
            pos,
            last,
        } = &mut *guard;
        let mut ms = MatchState::new(src, pat);
        let mut at = *pos;
        while at <= src.len() {
            ms.restart();
            if let Some(end) = do_match(&mut ms, at, 0).map_err(|message| raised(ctx, message))? {
                if Some(end) != *last {
                    *pos = end;
                    *last = Some(end);
                    push_captures(&ms, ctx, &mut stack, at, end, true)?;
                    return Ok(CallbackReturn::Return);
                }
            }
            at += 1;
        }
        *pos = at;
        Ok(CallbackReturn::Return)
    });
    stack.push_back(iter.into_value(ctx));
    Ok(CallbackReturn::Return)
}

/// `string.rep(s, n [, sep])`.
fn rep<'gc>(
    ctx: Context<'gc>,
    args: &[Value<'gc>],
    stack: &mut Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let subject = check_string(ctx, args, 0, "rep")?;
    let count = check_integer(ctx, args, 1, "rep")?;
    let separator = match args.get(2) {
        Some(Value::Nil) | None => None,
        Some(_) => Some(check_string(ctx, args, 2, "rep")?),
    };
    let s = subject.as_bytes();
    let sep = separator.map_or(&[][..], |string| string.as_bytes());
    if count <= 0 {
        stack.push_back(ctx.intern(b"").into_value(ctx));
        return Ok(CallbackReturn::Return);
    }
    let count = count as usize;
    let total = count
        .checked_mul(s.len())
        .and_then(|main| {
            (count - 1)
                .checked_mul(sep.len())
                .and_then(|between| main.checked_add(between))
        })
        .filter(|total| *total <= i32::MAX as usize);
    let Some(total) = total else {
        return Err(raised(ctx, "resulting string too large".to_string()));
    };
    let mut out = Vec::with_capacity(total);
    for copy in 0..count {
        if copy > 0 {
            out.extend_from_slice(sep);
        }
        out.extend_from_slice(s);
    }
    stack.push_back(ctx.intern(&out).into_value(ctx));
    Ok(CallbackReturn::Return)
}

/// Push the captures of a finished match, or the whole match when the
/// pattern had none and the caller wants it (`with_whole`).
fn push_captures<'gc>(
    ms: &MatchState<'_>,
    ctx: Context<'gc>,
    stack: &mut Stack<'gc, '_>,
    s: usize,
    e: usize,
    with_whole: bool,
) -> Result<(), Error<'gc>> {
    let levels = if ms.level == 0 && with_whole {
        1
    } else {
        ms.level
    };
    for index in 0..levels {
        if index >= ms.level {
            stack.push_back(ctx.intern(&ms.src[s..e]).into_value(ctx));
            continue;
        }
        let (init, len) = ms.capture[index];
        if len == CAP_UNFINISHED {
            return Err(raised(ctx, "unfinished capture".to_string()));
        } else if len == CAP_POSITION {
            stack.push_back(Value::Integer(init as i64 + 1));
        } else {
            stack.push_back(ctx.intern(&ms.src[init..init + len as usize]).into_value(ctx));
        }
    }
    Ok(())
}

/// The index one past a pattern item (`classend`).
fn class_end(ms: &MatchState<'_>, p: usize) -> Result<usize, String> {
    match ms.pat[p] {
        L_ESC => {
            if p + 1 >= ms.pat.len() {
                Err("malformed pattern (ends with '%')".to_string())
            } else {
                Ok(p + 2)
            }
        }
        b'[' => {
            let mut p = p + 1;
            if p < ms.pat.len() && ms.pat[p] == b'^' {
                p += 1;
            }
            loop {
                if p >= ms.pat.len() {
                    return Err("malformed pattern (missing ']')".to_string());
                }
                let byte = ms.pat[p];
                p += 1;
                if byte == L_ESC && p < ms.pat.len() {
                    p += 1;
                }
                if p < ms.pat.len() && ms.pat[p] == b']' {
                    return Ok(p + 1);
                }
                if p >= ms.pat.len() {
                    return Err("malformed pattern (missing ']')".to_string());
                }
            }
        }
        _ => Ok(p + 1),
    }
}

/// One character class against one byte (`match_class`).
fn match_class(c: u8, class: u8) -> bool {
    let ordinary = match class.to_ascii_lowercase() {
        b'a' => c.is_ascii_alphabetic(),
        b'c' => c.is_ascii_control(),
        b'd' => c.is_ascii_digit(),
        b'g' => c.is_ascii_graphic(),
        b'l' => c.is_ascii_lowercase(),
        b'p' => c.is_ascii_punctuation(),
        b's' => c == b' ' || (b'\t'..=b'\r').contains(&c),
        b'u' => c.is_ascii_uppercase(),
        b'w' => c.is_ascii_alphanumeric(),
        b'x' => c.is_ascii_hexdigit(),
        b'z' => c == 0,
        _ => return class == c,
    };
    if class.is_ascii_lowercase() {
        ordinary
    } else {
        !ordinary
    }
}

/// A bracket class `[...]` against one byte (`matchbracketclass`).
/// `open` points at `[`, `close` at `]`.
fn match_bracket_class(c: u8, pat: &[u8], open: usize, close: usize) -> bool {
    let mut p = open;
    let positive = if pat[p + 1] == b'^' {
        p += 1;
        false
    } else {
        true
    };
    loop {
        p += 1;
        if p >= close {
            break;
        }
        if pat[p] == L_ESC {
            p += 1;
            if p < pat.len() && match_class(c, pat[p]) {
                return positive;
            }
        } else if p + 2 < close && pat[p + 1] == b'-' {
            let (low, high) = (pat[p], pat[p + 2]);
            p += 2;
            if low <= c && c <= high {
                return positive;
            }
        } else if pat[p] == c {
            return positive;
        }
    }
    !positive
}

/// Whether the item at `p` matches the byte at `s` (`singlematch`).
fn single_match(ms: &MatchState<'_>, s: usize, p: usize, ep: usize) -> bool {
    if s >= ms.src.len() {
        return false;
    }
    let c = ms.src[s];
    match ms.pat[p] {
        b'.' => true,
        L_ESC => match_class(c, ms.pat[p + 1]),
        b'[' => match_bracket_class(c, ms.pat, p, ep - 1),
        _ => ms.pat[p] == c,
    }
}

/// `%bxy`: a balanced pair, from `s` past the closing byte.
fn match_balance(ms: &MatchState<'_>, s: usize, p: usize) -> Result<Option<usize>, String> {
    if p + 1 >= ms.pat.len() {
        return Err("malformed pattern (missing arguments to '%b')".to_string());
    }
    let first = if s < ms.src.len() { ms.src[s] } else { 0 };
    if first != ms.pat[p] {
        return Ok(None);
    }
    let (open, close) = (ms.pat[p], ms.pat[p + 1]);
    let mut depth = 1i32;
    let mut at = s + 1;
    while at < ms.src.len() {
        let byte = ms.src[at];
        if byte == close {
            depth -= 1;
            if depth == 0 {
                return Ok(Some(at + 1));
            }
        } else if byte == open {
            depth += 1;
        }
        at += 1;
    }
    Ok(None)
}

/// The `*` suffix: as many repetitions as match, then fewer.
fn max_expand(
    ms: &mut MatchState<'_>,
    s: usize,
    p: usize,
    ep: usize,
) -> Result<Option<usize>, String> {
    let mut count = 0;
    while single_match(ms, s + count, p, ep) {
        count += 1;
    }
    loop {
        if let Some(end) = do_match(ms, s + count, ep + 1)? {
            return Ok(Some(end));
        }
        if count == 0 {
            return Ok(None);
        }
        count -= 1;
    }
}

/// The `-` suffix: as few repetitions as match, then more.
fn min_expand(
    ms: &mut MatchState<'_>,
    mut s: usize,
    p: usize,
    ep: usize,
) -> Result<Option<usize>, String> {
    loop {
        if let Some(end) = do_match(ms, s, ep + 1)? {
            return Ok(Some(end));
        }
        if single_match(ms, s, p, ep) {
            s += 1;
        } else {
            return Ok(None);
        }
    }
}

fn check_capture(ms: &MatchState<'_>, digit: u8) -> Result<usize, String> {
    let index = i64::from(digit) - i64::from(b'1');
    if index < 0 || index as usize >= ms.level || ms.capture[index as usize].1 == CAP_UNFINISHED {
        return Err(format!("invalid capture index %{}", index + 1));
    }
    Ok(index as usize)
}

fn capture_to_close(ms: &MatchState<'_>) -> Result<usize, String> {
    let mut level = ms.level as i64 - 1;
    while level >= 0 {
        if ms.capture[level as usize].1 == CAP_UNFINISHED {
            return Ok(level as usize);
        }
        level -= 1;
    }
    Err("invalid pattern capture".to_string())
}

fn start_capture(
    ms: &mut MatchState<'_>,
    s: usize,
    p: usize,
    what: isize,
) -> Result<Option<usize>, String> {
    if ms.level >= MAX_CAPTURES {
        return Err("too many captures".to_string());
    }
    ms.capture[ms.level] = (s, what);
    ms.level += 1;
    let result = do_match(ms, s, p)?;
    if result.is_none() {
        ms.level -= 1;
    }
    Ok(result)
}

fn end_capture(ms: &mut MatchState<'_>, s: usize, p: usize) -> Result<Option<usize>, String> {
    let level = capture_to_close(ms)?;
    let init = ms.capture[level].0;
    ms.capture[level].1 = (s - init) as isize;
    let result = do_match(ms, s, p)?;
    if result.is_none() {
        ms.capture[level].1 = CAP_UNFINISHED;
    }
    Ok(result)
}

fn match_capture(ms: &mut MatchState<'_>, s: usize, digit: u8) -> Result<Option<usize>, String> {
    let level = check_capture(ms, digit)?;
    let (init, len) = ms.capture[level];
    let len = len as usize;
    if ms.src.len() - s >= len && ms.src[init..init + len] == ms.src[s..s + len] {
        Ok(Some(s + len))
    } else {
        Ok(None)
    }
}

/// What the default item (a class plus an optional suffix) asks next.
enum Step {
    /// Continue matching at `(s, p)`.
    At(usize, usize),
    /// The whole match ends here.
    Done(Option<usize>),
}

/// The default item: one class and its `?`/`+`/`*`/`-` suffix.
fn default_item(ms: &mut MatchState<'_>, s: usize, p: usize) -> Result<Step, String> {
    let ep = class_end(ms, p)?;
    if !single_match(ms, s, p, ep) {
        return Ok(match ms.pat.get(ep).copied() {
            Some(b'*' | b'?' | b'-') => Step::At(s, ep + 1),
            _ => Step::Done(None),
        });
    }
    Ok(match ms.pat.get(ep).copied() {
        Some(b'?') => match do_match(ms, s + 1, ep + 1)? {
            Some(end) => Step::Done(Some(end)),
            None => Step::At(s, ep + 1),
        },
        Some(b'+') => Step::Done(max_expand(ms, s + 1, p, ep)?),
        Some(b'*') => Step::Done(max_expand(ms, s, p, ep)?),
        Some(b'-') => Step::Done(min_expand(ms, s, p, ep)?),
        _ => Step::At(s + 1, ep),
    })
}

/// The matcher itself (`match`).  `s` and `p` are byte offsets; the result
/// is the offset one past the match, or `None` when the pattern fails here.
fn do_match(ms: &mut MatchState<'_>, s0: usize, p0: usize) -> Result<Option<usize>, String> {
    if ms.depth == 0 {
        return Err("pattern too complex".to_string());
    }
    ms.depth -= 1;
    let mut s = s0;
    let mut p = p0;
    let result = loop {
        if p >= ms.pat.len() {
            break Some(s);
        }
        match ms.pat[p] {
            b'(' => {
                let position = ms.pat.get(p + 1) == Some(&b')');
                let (next, what) = if position {
                    (p + 2, CAP_POSITION)
                } else {
                    (p + 1, CAP_UNFINISHED)
                };
                break start_capture(ms, s, next, what)?;
            }
            b')' => break end_capture(ms, s, p + 1)?,
            b'$' if p + 1 == ms.pat.len() => {
                break if s == ms.src.len() { Some(s) } else { None };
            }
            L_ESC => match ms.pat.get(p + 1).copied() {
                Some(b'b') => match match_balance(ms, s, p + 2)? {
                    Some(next) => {
                        s = next;
                        p += 4;
                        continue;
                    }
                    None => break None,
                },
                Some(b'f') => {
                    let open = p + 2;
                    if ms.pat.get(open) != Some(&b'[') {
                        return Err("missing '[' after '%f' in pattern".to_string());
                    }
                    let ep = class_end(ms, open)?;
                    let previous = if s == 0 { 0 } else { ms.src[s - 1] };
                    let current = if s < ms.src.len() { ms.src[s] } else { 0 };
                    if match_bracket_class(previous, ms.pat, open, ep - 1)
                        || !match_bracket_class(current, ms.pat, open, ep - 1)
                    {
                        break None;
                    }
                    p = ep;
                    continue;
                }
                Some(digit @ b'0'..=b'9') => match match_capture(ms, s, digit)? {
                    Some(next) => {
                        s = next;
                        p += 2;
                        continue;
                    }
                    None => break None,
                },
                _ => match default_item(ms, s, p)? {
                    Step::At(next_s, next_p) => {
                        s = next_s;
                        p = next_p;
                        continue;
                    }
                    Step::Done(end) => break end,
                },
            },
            _ => match default_item(ms, s, p)? {
                Step::At(next_s, next_p) => {
                    s = next_s;
                    p = next_p;
                    continue;
                }
                Step::Done(end) => break end,
            },
        }
    };
    ms.depth += 1;
    Ok(result)
}
