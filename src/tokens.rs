//! LuaTeX's `token` library.
//!
//! Token objects are plain values in this crate: they carry the command id,
//! character/register index, mode, optional control-sequence name and the
//! `active`/`protected` flags.  Everything that reads the engine's scanner,
//! hash table or macro table goes through [`crate::host::Host`].

use core::cell::{Cell, RefCell};
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Context, Error as LuaError, IntoValue, Table, UserData, Value,
};

use crate::host::{GlueSpec, SharedHost, TokenData, TokenScanRequest, TokenScanValue};
use crate::luatex_data::COMMAND_NAMES;
use crate::texlib::{MAX_COMMAND_CMD, BIGGEST_CHAR_VALUE};

#[derive(Clone, Debug)]
struct TokenValue {
    data: TokenData,
    tok: i64,
    id: i64,
}

fn lua_error<'gc>(ctx: Context<'gc>, message: impl Into<String>) -> LuaError<'gc> {
    let message: String = message.into();
    message.into_value(ctx).into()
}

fn args_of<'gc>(stack: &mut piccolo::Stack<'gc, '_>) -> Vec<Value<'gc>> {
    stack.drain(..).collect()
}

fn exact_integer(value: Value<'_>) -> Option<i64> {
    match value {
        Value::Integer(number) => Some(number),
        Value::Number(number)
            if number.is_finite()
                && number.fract() == 0.0
                && number >= i64::MIN as f64
                && number <= i64::MAX as f64 =>
        {
            Some(number as i64)
        }
        _ => None,
    }
}

fn to_lua_integer(value: Value<'_>) -> i64 {
    match value {
        Value::Integer(number) => number,
        Value::Number(_) => exact_integer(value).unwrap_or(0),
        Value::String(text) => {
            let text = String::from_utf8_lossy(text.as_bytes());
            let text = text.trim();
            if text.is_empty() {
                return 0;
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
                body.parse::<f64>().ok().and_then(|value| {
                    if value.is_finite() && value.fract() == 0.0 {
                        Some(value as i64)
                    } else {
                        None
                    }
                })
            };
            let parsed = parsed.unwrap_or(0);
            if negative {
                parsed.wrapping_neg()
            } else {
                parsed
            }
        }
        Value::Boolean(flag) => i64::from(flag),
        _ => 0,
    }
}

fn string_of(value: Value<'_>) -> Option<String> {
    match value {
        Value::String(text) => Some(String::from_utf8_lossy(text.as_bytes()).into_owned()),
        Value::Integer(number) => Some(number.to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn is_global_flag(value: Value<'_>) -> bool {
    match value {
        Value::Boolean(flag) => flag,
        Value::String(text) => text.as_bytes() == b"global",
        _ => false,
    }
}

fn is_protected_flag(value: Value<'_>) -> bool {
    match value {
        Value::Boolean(flag) => flag,
        Value::String(text) => text.as_bytes() == b"protected",
        _ => false,
    }
}

fn token_data_from_value(value: Value<'_>) -> Option<TokenData> {
    match value {
        Value::UserData(user) => user.downcast_static::<TokenValue>().ok().map(|token| token.data.clone()),
        _ => None,
    }
}

fn token_value_from_value(value: Value<'_>) -> Option<TokenValue> {
    match value {
        Value::UserData(user) => user.downcast_static::<TokenValue>().ok().cloned(),
        _ => None,
    }
}

fn command_name(command: i32) -> Option<&'static str> {
    usize::try_from(command)
        .ok()
        .and_then(|index| COMMAND_NAMES.get(index).copied())
}

fn token_text(data: &TokenData) -> Option<String> {
    if data.active {
        return data.csname.clone();
    }
    if let Some(name) = command_name(data.command) {
        match name {
            "left_brace" => return Some("{".to_string()),
            "right_brace" => return Some("}".to_string()),
            "math_shift" => return Some("$".to_string()),
            "tab_mark" => return Some("&".to_string()),
            "mac_param" => return Some("#".to_string()),
            "sup_mark" => return Some("^".to_string()),
            "sub_mark" => return Some("_".to_string()),
            "spacer" => return Some(" ".to_string()),
            "letter" | "other_char" | "char_given" | "math_given" | "xmath_given" => {
                return u32::try_from(data.index)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|character| character.to_string());
            }
            _ => {}
        }
    }
    if let Some(name) = &data.csname {
        return Some(format!("\\{name}"));
    }
    u32::try_from(data.index)
        .ok()
        .and_then(char::from_u32)
        .map(|character| character.to_string())
}

fn token_val(data: &TokenData) -> i64 {
    if let Some(name) = &data.csname {
        let mut hash: i64 = 0x811c9dc5;
        for byte in name.as_bytes() {
            hash ^= i64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        0x2000_0000_0000u64 as i64 | (hash & 0x7fff_ffff)
    } else {
        let chr = if data.index < 0 { 0 } else { i64::from(data.index) & 0x1f_ffff };
        (i64::from(data.command) << 21) | chr
    }
}

fn max_command_cmd() -> i32 {
    MAX_COMMAND_CMD
}

/// The state that lets a `token.scan_*` callback suspend the interpreter
/// and have the engine answer the scan while it is suspended.
pub(crate) struct ScanYield {
    pub(crate) enabled: Cell<bool>,
    pub(crate) pending: RefCell<Option<(TokenScanRequest, Option<i64>)>>,
}

pub(crate) struct TokenState {
    host: SharedHost,
    meta: RefCell<Option<piccolo::StashedTable>>,
    next_id: Cell<i64>,
    pub(crate) scan: Rc<ScanYield>,
}

impl TokenState {
    pub(crate) fn new(host: SharedHost) -> Rc<TokenState> {
        Rc::new(TokenState {
            host,
            meta: RefCell::new(None),
            next_id: Cell::new(1),
            scan: Rc::new(ScanYield {
                enabled: Cell::new(false),
                pending: RefCell::new(None),
            }),
        })
    }

    /// Convert a scanner answer into the values returned to the suspended
    /// Lua callback.
    pub(crate) fn scan_args<'gc>(
        &self,
        ctx: Context<'gc>,
        value: TokenScanValue,
        extra: Option<i64>,
    ) -> piccolo::Variadic<Vec<Value<'gc>>> {
        let mut values = Vec::new();
        if let TokenScanValue::Dimen { value, order } = value {
            values.push(Value::Integer(value));
            if extra.unwrap_or(0) != 0 {
                values.push(Value::Integer(order));
            }
            return piccolo::Variadic(values);
        }
        match value {
            TokenScanValue::Nil => values.push(Value::Nil),
            TokenScanValue::Bool(flag) => values.push(Value::Boolean(flag)),
            TokenScanValue::Int(number) => values.push(Value::Integer(number)),
            TokenScanValue::Float(number) => values.push(Value::Number(number)),
            TokenScanValue::String(bytes) => {
                values.push(ctx.intern(&bytes).into_value(ctx))
            }
            TokenScanValue::Token(token) => values.push(self.value(ctx, token)),
            TokenScanValue::Tokens(tokens) => {
                let table = Table::new(&ctx);
                for (index, token) in tokens.into_iter().enumerate() {
                    let value = self.value(ctx, token);
                    let _ = table.set_raw(&ctx, Value::Integer(index as i64 + 1), value);
                }
                values.push(table.into_value(ctx));
            }
            TokenScanValue::Glue(glue) => values.push(glue_value(ctx, glue)),
            TokenScanValue::Dimen { .. } => {}
            TokenScanValue::List(id) => match id {
                Some(id) => values.push(Value::Integer(i64::from(id))),
                None => values.push(Value::Nil),
            },
        }
        piccolo::Variadic(values)
    }

    fn alloc(&self) -> i64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    fn value<'gc>(&self, ctx: Context<'gc>, data: TokenData) -> Value<'gc> {
        let id = self.alloc();
        let tok = token_val(&data);
        let user = UserData::new_static(
            &ctx,
            TokenValue {
                data,
                tok,
                id,
            },
        );
        if let Some(meta) = self.meta.borrow().as_ref().map(|meta| ctx.fetch(meta)) {
            user.set_metatable(&ctx, Some(meta));
        }
        user.into_value(ctx)
    }
}

fn field_value<'gc>(ctx: Context<'gc>, token: &TokenValue, field: &str) -> Value<'gc> {
    match field {
        "command" => Value::Integer(i64::from(token.data.command)),
        "index" => {
            if token.data.index >= 0 {
                Value::Integer(i64::from(token.data.index))
            } else {
                Value::Nil
            }
        }
        "mode" => Value::Integer(i64::from(token.data.mode)),
        "cmdname" => match command_name(token.data.command) {
            Some(name) => ctx.intern(name.as_bytes()).into_value(ctx),
            None => Value::Nil,
        },
        "csname" => match &token.data.csname {
            Some(name) => ctx.intern(name.as_bytes()).into_value(ctx),
            None => Value::Nil,
        },
        "id" => Value::Integer(token.id),
        "tok" => Value::Integer(token.tok),
        "active" => Value::Boolean(token.data.active),
        "expandable" => Value::Boolean(token.data.command > max_command_cmd()),
        "protected" => Value::Boolean(token.data.protected),
        _ => Value::Nil,
    }
}

fn tokens_equal(left: &TokenValue, right: &TokenValue) -> bool {
    left.data == right.data
}

fn arg_token<'gc>(ctx: Context<'gc>, value: Option<Value<'gc>>) -> Result<TokenValue, LuaError<'gc>> {
    value
        .and_then(token_value_from_value)
        .ok_or_else(|| lua_error(ctx, "token expected"))
}

fn glue_value<'gc>(ctx: Context<'gc>, glue: GlueSpec) -> Value<'gc> {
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

fn push_scan_value<'gc>(
    ctx: Context<'gc>,
    state: &TokenState,
    stack: &mut piccolo::Stack<'gc, '_>,
    value: TokenScanValue,
) {
    match value {
        TokenScanValue::Nil => stack.push_back(Value::Nil),
        TokenScanValue::Bool(flag) => stack.push_back(Value::Boolean(flag)),
        TokenScanValue::Int(number) => stack.push_back(Value::Integer(number)),
        TokenScanValue::Float(number) => stack.push_back(Value::Number(number)),
        TokenScanValue::String(bytes) => stack.push_back(ctx.intern(&bytes).into_value(ctx)),
        TokenScanValue::Token(token) => stack.push_back(state.value(ctx, token)),
        TokenScanValue::Tokens(tokens) => {
            let table = Table::new(&ctx);
            for (index, token) in tokens.into_iter().enumerate() {
                let value = state.value(ctx, token);
                let _ = table.set_raw(&ctx, Value::Integer(index as i64 + 1), value);
            }
            stack.push_back(table.into_value(ctx));
        }
        TokenScanValue::Glue(glue) => stack.push_back(glue_value(ctx, glue)),
        TokenScanValue::Dimen { value, order } => {
            stack.push_back(Value::Integer(value));
            stack.push_back(Value::Integer(order));
        }
        TokenScanValue::List(id) => match id {
            Some(id) => stack.push_back(Value::Integer(i64::from(id))),
            None => stack.push_back(Value::Nil),
        },
    }
}

fn scan_request<'gc>(
    ctx: Context<'gc>,
    state: &TokenState,
    stack: &mut piccolo::Stack<'gc, '_>,
    request: TokenScanRequest,
    extra: Option<i64>,
) -> Result<CallbackReturn<'gc>, LuaError<'gc>> {
    if state.scan.enabled.get() {
        *state.scan.pending.borrow_mut() = Some((request, extra));
        return Ok(CallbackReturn::Yield {
            to_thread: None,
            then: None,
        });
    }
    let value = state
        .host
        .borrow_mut()
        .token_scan(&request)
        .map_err(|message| lua_error(ctx, message))?;
    if let TokenScanValue::Dimen { value, order } = value {
        stack.push_back(Value::Integer(value));
        if extra.unwrap_or(0) != 0 {
            stack.push_back(Value::Integer(order));
        }
        return Ok(CallbackReturn::Return);
    }
    push_scan_value(ctx, state, stack, value);
    Ok(CallbackReturn::Return)
}

#[derive(Clone, Copy)]
enum ScanKind {
    Keyword,
    KeywordCs,
    Int,
    Float,
    Real,
    Dimen,
    Glue,
    Toks,
    Code,
    String,
    Argument,
    Word,
    CsName,
    Token,
    List,
}

fn scanner_callback<'gc>(
    ctx: Context<'gc>,
    state: &Rc<TokenState>,
    kind: ScanKind,
) -> Callback<'gc> {
    let state = Rc::clone(state);
    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
        let args = args_of(&mut stack);
        let (request, extra) = match kind {
            ScanKind::Keyword => (
                TokenScanRequest::Keyword {
                    text: args.first().copied().and_then(string_of).unwrap_or_default(),
                    case_sensitive: false,
                },
                None,
            ),
            ScanKind::KeywordCs => (
                TokenScanRequest::Keyword {
                    text: args.first().copied().and_then(string_of).unwrap_or_default(),
                    case_sensitive: true,
                },
                None,
            ),
            ScanKind::Int => (TokenScanRequest::Int, None),
            ScanKind::Float => (TokenScanRequest::Float { exponent: true }, None),
            ScanKind::Real => (TokenScanRequest::Float { exponent: false }, None),
            ScanKind::Dimen => {
                let infinity = matches!(args.first().copied(), Some(Value::Boolean(true)));
                let mu = matches!(args.get(1).copied(), Some(Value::Boolean(true)));
                (
                    TokenScanRequest::Dimen { infinity, mu },
                    Some(i64::from(infinity)),
                )
            }
            ScanKind::Glue => {
                let mu = matches!(args.first().copied(), Some(Value::Boolean(true)));
                (TokenScanRequest::Glue { mu }, None)
            }
            ScanKind::Toks => {
                let macro_def = matches!(args.first().copied(), Some(Value::Boolean(true)));
                let expand = matches!(args.get(1).copied(), Some(Value::Boolean(true)));
                (TokenScanRequest::Toks { macro_def, expand }, None)
            }
            ScanKind::Code => {
                let allowed = args
                    .first()
                    .copied()
                    .map(to_lua_integer)
                    .map(|number| number.max(0) as u64)
                    .unwrap_or(0xFFFF);
                (TokenScanRequest::Code { allowed }, None)
            }
            ScanKind::String => (TokenScanRequest::String, None),
            ScanKind::Argument => {
                let expand = match args.first().copied() {
                    Some(Value::Boolean(flag)) => flag,
                    _ => true,
                };
                (TokenScanRequest::Argument { expand }, None)
            }
            ScanKind::Word => (TokenScanRequest::Word, None),
            ScanKind::CsName => (TokenScanRequest::CsName, None),
            ScanKind::Token => (TokenScanRequest::Token, None),
            ScanKind::List => (TokenScanRequest::List, None),
        };
        scan_request(ctx, &state, &mut stack, request, extra)
    })
}

fn default_catcode(chr: i64) -> i32 {
    match u8::try_from(chr).ok() {
        Some(b'\\') => 0,
        Some(b'{') => 1,
        Some(b'}') => 2,
        Some(b'$') => 3,
        Some(b'&') => 4,
        Some(b'\r') => 5,
        Some(b'#') => 6,
        Some(b'^') => 7,
        Some(b'_') => 8,
        Some(0) => 9,
        Some(b' ') => 10,
        Some(b'~') => 13,
        Some(b'%') => 14,
        Some(127) => 15,
        _ if (65..=90).contains(&chr) || (97..=122).contains(&chr) => 11,
        _ => 12,
    }
}

fn make_simple_token<'gc>(state: &TokenState, ctx: Context<'gc>, chr: i64, cmd: i64) -> Value<'gc> {
    state.value(
        ctx,
        TokenData {
            command: cmd as i32,
            index: chr as i32,
            mode: chr as i32,
            csname: None,
            active: false,
            protected: false,
        },
    )
}

pub(crate) fn install<'gc>(ctx: Context<'gc>, state: &Rc<TokenState>) {
    let meta = Table::new(&ctx);
    meta.set_field(
        ctx,
        "__index",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let Some(token) = args.first().copied().and_then(token_value_from_value) else {
                stack.push_back(Value::Nil);
                return Ok(CallbackReturn::Return);
            };
            let Some(field) = args.get(1).copied().and_then(string_of) else {
                stack.push_back(Value::Nil);
                return Ok(CallbackReturn::Return);
            };
            stack.push_back(field_value(ctx, &token, &field));
            Ok(CallbackReturn::Return)
        }),
    );
    meta.set_field(
        ctx,
        "__tostring",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let text = match args.first().copied().and_then(token_value_from_value) {
                Some(token) => format!("<lua token {}: {}>", token.id, token.tok),
                None => "token expected".to_string(),
            };
            stack.push_back(ctx.intern(text.as_bytes()).into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    meta.set_field(
        ctx,
        "__eq",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let left = args.first().copied().and_then(token_value_from_value);
            let right = args.get(1).copied().and_then(token_value_from_value);
            let equal = match (left, right) {
                (Some(left), Some(right)) => tokens_equal(&left, &right),
                _ => false,
            };
            stack.replace(ctx, equal);
            Ok(CallbackReturn::Return)
        }),
    );
    let stashed = ctx.stash(meta);
    *state.meta.borrow_mut() = Some(stashed);

    let token_table: Table<'gc> = match ctx.get_global_value("token") {
        Value::Table(table) => table,
        _ => {
            let table = Table::new(&ctx);
            ctx.set_global("token", table);
            table
        }
    };

    token_table.set_field(
        ctx,
        "type",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let _ = ctx;
            let args = args_of(&mut stack);
            let value = if args.first().copied().and_then(token_value_from_value).is_some() {
                ctx.intern(b"token").into_value(ctx)
            } else {
                Value::Nil
            };
            stack.push_back(value);
            Ok(CallbackReturn::Return)
        }),
    );
    token_table.set_field(
        ctx,
        "is_token",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let _ = ctx;
            let args = args_of(&mut stack);
            let yes = args.first().copied().and_then(token_value_from_value).is_some();
            stack.replace(ctx, yes);
            Ok(CallbackReturn::Return)
        }),
    );
    token_table.set_field(
        ctx,
        "new",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let chr = args.first().copied().map(to_lua_integer).unwrap_or(0);
                let cmd = args.get(1).copied().map(to_lua_integer).unwrap_or(0);
                stack.push_back(make_simple_token(&state, ctx, chr, cmd));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "create",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let first = args.first().copied().unwrap_or(Value::Nil);
                match first {
                    Value::Integer(_) | Value::Number(_) => {
                        let chr = to_lua_integer(first);
                        let cmd = args
                            .get(1)
                            .copied()
                            .map_or_else(|| i64::from(default_catcode(chr)), to_lua_integer);
                        let cmd = if matches!(cmd, 0 | 9 | 14 | 15) { 12 } else { cmd };
                        if cmd == 13 {
                            let name = u32::try_from(chr)
                                .ok()
                                .and_then(char::from_u32)
                                .map_or_else(String::new, |character| character.to_string());
                            stack.push_back(state.value(
                                ctx,
                                TokenData {
                                    command: 133,
                                    index: -1,
                                    mode: 0,
                                    csname: Some(name),
                                    active: true,
                                    protected: false,
                                },
                            ));
                        } else {
                            stack.push_back(make_simple_token(&state, ctx, chr, cmd));
                        }
                    }
                    Value::String(text) => {
                        let name = String::from_utf8_lossy(text.as_bytes()).into_owned();
                        let looked_up = state
                            .host
                            .borrow_mut()
                            .token_lookup(&name)
                            .map_err(|message| lua_error(ctx, message))?;
                        let data = looked_up.unwrap_or(TokenData {
                            command: 133, // undefined_cs
                            index: -1,
                            mode: 0,
                            csname: Some(name),
                            active: false,
                            protected: false,
                        });
                        stack.push_back(state.value(ctx, data));
                    }
                    _ => return Err(lua_error(ctx, "string or character code expected")),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "command_id",
        Callback::from_fn(&ctx, |_ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let id = match args.first().copied() {
                Some(Value::String(text)) => {
                    let name = String::from_utf8_lossy(text.as_bytes());
                    COMMAND_NAMES
                        .iter()
                        .position(|candidate| *candidate == name.as_ref())
                        .map(|index| index as i64)
                }
                _ => None,
            };
            stack.push_back(match id {
                Some(id) => Value::Integer(id),
                None => Value::Nil,
            });
            Ok(CallbackReturn::Return)
        }),
    );
    token_table.set_field(
        ctx,
        "commands",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let _ = args_of(&mut stack);
            let table = Table::new(&ctx);
            for (index, name) in COMMAND_NAMES.iter().enumerate() {
                let value = ctx.intern(name.as_bytes()).into_value(ctx);
                let _ = table.set_raw(&ctx, Value::Integer(index as i64), value);
            }
            stack.push_back(table.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    token_table.set_field(
        ctx,
        "biggest_char",
        Callback::from_fn(&ctx, |_ctx, _, mut stack| {
            let _ = args_of(&mut stack);
            stack.push_back(Value::Integer(BIGGEST_CHAR_VALUE));
            Ok(CallbackReturn::Return)
        }),
    );
    token_table.set_field(
        ctx,
        "_prelum_text",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let text = args
                .first()
                .copied()
                .and_then(token_value_from_value)
                .and_then(|token| token_text(&token.data));
            stack.push_back(match text {
                Some(text) => ctx.intern(text.as_bytes()).into_value(ctx),
                None => Value::Nil,
            });
            Ok(CallbackReturn::Return)
        }),
    );

    for (name, field) in [
        ("get_command", "command"),
        ("get_index", "index"),
        ("get_mode", "mode"),
        ("get_cmdname", "cmdname"),
        ("get_csname", "csname"),
        ("get_id", "id"),
        ("get_tok", "tok"),
        ("get_active", "active"),
        ("get_expandable", "expandable"),
        ("get_protected", "protected"),
    ] {
        token_table.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let token = arg_token(ctx, args.first().copied())?;
                stack.push_back(field_value(ctx, &token, field));
                Ok(CallbackReturn::Return)
            }),
        );
    }

    token_table.set_field(
        ctx,
        "get_next",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                let value = state
                    .host
                    .borrow_mut()
                    .token_get_next()
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(match value {
                    Some(token) => state.value(ctx, token),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "scan_keyword",
        scanner_callback(ctx, state, ScanKind::Keyword),
    );
    token_table.set_field(
        ctx,
        "scan_keyword_cs",
        scanner_callback(ctx, state, ScanKind::KeywordCs),
    );
    token_table.set_field(
        ctx,
        "scan_int",
        scanner_callback(ctx, state, ScanKind::Int),
    );
    token_table.set_field(
        ctx,
        "scan_float",
        scanner_callback(ctx, state, ScanKind::Float),
    );
    token_table.set_field(
        ctx,
        "scan_real",
        scanner_callback(ctx, state, ScanKind::Real),
    );
    token_table.set_field(
        ctx,
        "scan_dimen",
        scanner_callback(ctx, state, ScanKind::Dimen),
    );
    token_table.set_field(
        ctx,
        "scan_glue",
        scanner_callback(ctx, state, ScanKind::Glue),
    );
    token_table.set_field(
        ctx,
        "scan_toks",
        scanner_callback(ctx, state, ScanKind::Toks),
    );
    token_table.set_field(
        ctx,
        "scan_code",
        scanner_callback(ctx, state, ScanKind::Code),
    );
    token_table.set_field(
        ctx,
        "scan_string",
        scanner_callback(ctx, state, ScanKind::String),
    );
    token_table.set_field(
        ctx,
        "scan_argument",
        scanner_callback(ctx, state, ScanKind::Argument),
    );
    token_table.set_field(
        ctx,
        "scan_word",
        scanner_callback(ctx, state, ScanKind::Word),
    );
    token_table.set_field(
        ctx,
        "scan_csname",
        scanner_callback(ctx, state, ScanKind::CsName),
    );
    token_table.set_field(
        ctx,
        "scan_token",
        scanner_callback(ctx, state, ScanKind::Token),
    );
    token_table.set_field(
        ctx,
        "scan_list",
        scanner_callback(ctx, state, ScanKind::List),
    );
    token_table.set_field(
        ctx,
        "put_next",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if args.is_empty() {
                    return Ok(CallbackReturn::Return);
                }
                let mut tokens = Vec::new();
                if args.len() == 1 {
                    match args[0] {
                        Value::Table(table) => {
                            let mut index = 1i64;
                            loop {
                                let item = table.get_value(ctx, Value::Integer(index));
                                if matches!(item, Value::Nil) {
                                    break;
                                }
                                let token = token_data_from_value(item)
                                    .ok_or_else(|| lua_error(ctx, "lua <token> expected in put_next"))?;
                                tokens.push(token);
                                index += 1;
                            }
                        }
                        Value::Nil => {}
                        value => {
                            let token = token_data_from_value(value)
                                .ok_or_else(|| lua_error(ctx, "lua <token> expected in put_next"))?;
                            tokens.push(token);
                        }
                    }
                } else {
                    for value in args {
                        let token = token_data_from_value(value)
                            .ok_or_else(|| lua_error(ctx, "lua <token> expected in put_next"))?;
                        tokens.push(token);
                    }
                }
                state
                    .host
                    .borrow_mut()
                    .token_put_next(&tokens)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "unchecked_put_next",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if args.is_empty() {
                    return Ok(CallbackReturn::Return);
                }
                let mut tokens = Vec::new();
                if let Some(Value::Table(table)) = args.first().copied() {
                    let mut index = 1i64;
                    loop {
                        let item = table.get_value(ctx, Value::Integer(index));
                        let Some(token) = token_data_from_value(item) else {
                            break;
                        };
                        tokens.push(token);
                        index += 1;
                    }
                } else {
                    for value in args {
                        let token = token_data_from_value(value)
                            .ok_or_else(|| lua_error(ctx, "lua <token> expected in put_next"))?;
                        tokens.push(token);
                    }
                }
                state
                    .host
                    .borrow_mut()
                    .token_put_next(&tokens)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "expand",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                state
                    .host
                    .borrow_mut()
                    .token_expand()
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "get_macro",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let name = args
                    .first()
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for token.get_macro"))?;
                let global = matches!(args.get(1).copied(), Some(Value::Boolean(true)));
                let value = state
                    .host
                    .borrow_mut()
                    .token_get_macro(&name, global)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(match value {
                    Some(text) => ctx.intern(text.as_bytes()).into_value(ctx),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "get_meaning",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let name = args
                    .first()
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for token.get_meaning"))?;
                let value = state
                    .host
                    .borrow_mut()
                    .token_get_meaning(&name)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(match value {
                    Some(text) => ctx.intern(text.as_bytes()).into_value(ctx),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "set_macro",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let (table, name_index, value_index, flag_start) = match args.first().copied() {
                    Some(Value::Integer(number)) => (Some(number), 1usize, 2usize, 3usize),
                    Some(Value::Number(number)) => {
                        (exact_integer(Value::Number(number)), 1usize, 2usize, 3usize)
                    }
                    _ => (None, 0usize, 1usize, 2usize),
                };
                let name = args
                    .get(name_index)
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for token.set_macro"))?;
                let value = args
                    .get(value_index)
                    .copied()
                    .and_then(string_of)
                    .unwrap_or_default();
                let global = args[flag_start.min(args.len())..]
                    .iter()
                    .any(|value| is_global_flag(*value));
                state
                    .host
                    .borrow_mut()
                    .token_set_macro(table, &name, &value, global)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "set_char",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let name = args
                    .first()
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for token.set_char"))?;
                let value = args.get(1).copied().map(to_lua_integer).unwrap_or(0);
                let global = args[2.min(args.len())..]
                    .iter()
                    .any(|value| is_global_flag(*value));
                state
                    .host
                    .borrow_mut()
                    .token_set_char(&name, value, global)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "set_lua",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let name = args
                    .first()
                    .copied()
                    .and_then(string_of)
                    .ok_or_else(|| lua_error(ctx, "string expected for token.set_lua"))?;
                let index = args.get(1).copied().map(to_lua_integer).unwrap_or(0);
                let global = args[2.min(args.len())..]
                    .iter()
                    .any(|value| is_global_flag(*value));
                let protected = args[2.min(args.len())..]
                    .iter()
                    .any(|value| is_protected_flag(*value));
                state
                    .host
                    .borrow_mut()
                    .token_set_lua(&name, index, global, protected)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    token_table.set_field(
        ctx,
        "is_defined",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let Some(Value::String(text)) = args.first().copied() else {
                    stack.push_back(Value::Boolean(false));
                    return Ok(CallbackReturn::Return);
                };
                let name = String::from_utf8_lossy(text.as_bytes()).into_owned();
                let global = matches!(args.get(1).copied(), Some(Value::Boolean(true)));
                let defined = state
                    .host
                    .borrow_mut()
                    .token_is_defined(&name, global)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(Value::Boolean(defined));
                Ok(CallbackReturn::Return)
            }
        }),
    );
}
