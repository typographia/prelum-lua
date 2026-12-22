//! LuaTeX's `pdf` library.
//!
//! The PDF backend is the engine's (and later the host's).  Every function in
//! the LuaTeX 1.22 `pdf` table is installed so a package can find it; calling
//! one becomes a [`Host::pdf_call`] with plain arguments.  With no host
//! installed the call fails with a deterministic "requires a host hook"
//! error rather than returning invented PDF values.

use core::cell::RefCell;
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Context, Error as LuaError, IntoValue, Table, Value,
};

use crate::host::{PdfValue, SharedHost};
use crate::luatex_data::PDF_FUNCTIONS;

fn lua_error<'gc>(ctx: Context<'gc>, message: impl Into<String>) -> LuaError<'gc> {
    let message: String = message.into();
    message.into_value(ctx).into()
}

fn args_of<'gc>(stack: &mut piccolo::Stack<'gc, '_>) -> Vec<Value<'gc>> {
    stack.drain(..).collect()
}

fn lua_to_pdf<'gc>(ctx: Context<'gc>, value: Value<'gc>) -> Result<PdfValue, LuaError<'gc>> {
    match value {
        Value::Nil => Ok(PdfValue::Nil),
        Value::Boolean(flag) => Ok(PdfValue::Bool(flag)),
        Value::Integer(number) => Ok(PdfValue::Int(number)),
        Value::Number(number) => Ok(PdfValue::Number(number)),
        Value::String(text) => Ok(PdfValue::String(text.as_bytes().to_vec())),
        Value::Table(table) => {
            let mut entries = Vec::new();
            let mut list = Vec::new();
            let mut is_list = true;
            for (index, (key, item)) in table.iter().enumerate() {
                if !matches!(key, Value::Integer(n) if n == index as i64 + 1) {
                    is_list = false;
                    break;
                }
                list.push(lua_to_pdf(ctx, item)?);
            }
            if is_list {
                return Ok(PdfValue::List(list));
            }
            for (key, item) in table.iter() {
                let key = match key {
                    Value::String(text) => String::from_utf8_lossy(text.as_bytes()).into_owned(),
                    Value::Integer(number) => number.to_string(),
                    Value::Number(number) => number.to_string(),
                    _ => continue,
                };
                entries.push((key, lua_to_pdf(ctx, item)?));
            }
            Ok(PdfValue::Map(entries))
        }
        Value::UserData(_) => Err(lua_error(ctx, "unsupported pdf argument type: userdata")),
        Value::Function(_) | Value::Thread(_) => {
            Err(lua_error(ctx, "unsupported pdf argument type"))
        }
    }
}

fn pdf_to_lua<'gc>(ctx: Context<'gc>, value: PdfValue) -> Value<'gc> {
    match value {
        PdfValue::Nil => Value::Nil,
        PdfValue::Bool(flag) => Value::Boolean(flag),
        PdfValue::Int(number) => Value::Integer(number),
        PdfValue::Number(number) => Value::Number(number),
        PdfValue::String(bytes) => ctx.intern(&bytes).into_value(ctx),
        PdfValue::List(items) => {
            let table = Table::new(&ctx);
            for (index, item) in items.into_iter().enumerate() {
                let value = pdf_to_lua(ctx, item);
                let _ = table.set_raw(&ctx, Value::Integer(index as i64 + 1), value);
            }
            table.into_value(ctx)
        }
        PdfValue::Map(entries) => {
            let table = Table::new(&ctx);
            for (key, item) in entries {
                let value = pdf_to_lua(ctx, item);
                let key = ctx.intern(key.as_bytes()).into_value(ctx);
                let _ = table.set_raw(&ctx, key, value);
            }
            table.into_value(ctx)
        }
    }
}

pub(crate) struct PdfState {
    host: SharedHost,
}

impl PdfState {
    pub(crate) fn new(host: SharedHost) -> Rc<PdfState> {
        Rc::new(PdfState { host })
    }
}

pub(crate) fn install<'gc>(ctx: Context<'gc>, state: &Rc<PdfState>) {
    let pdf: Table<'gc> = match ctx.get_global_value("pdf") {
        Value::Table(table) => table,
        _ => {
            let table = Table::new(&ctx);
            ctx.set_global("pdf", table);
            table
        }
    };
    for name in PDF_FUNCTIONS {
        let host = Rc::clone(&state.host);
        pdf.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let mut converted = Vec::with_capacity(args.len());
                for arg in args {
                    converted.push(lua_to_pdf(ctx, arg)?);
                }
                let value = host
                    .borrow_mut()
                    .pdf_call(name, &converted)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.push_back(pdf_to_lua(ctx, value));
                Ok(CallbackReturn::Return)
            }),
        );
    }
    let _ = RefCell::new(());
}
