//! LuaTeX's `callback` library.
//!
//! Registered Lua callback values are kept in a stashed Lua table so
//! `callback.find` and `callback.list` answer in constant time and keep the
//! values alive.  Registration also notifies the host through
//! [`Host::callback_registered`] so an engine can learn about new filters
//! without inspecting Lua memory.

use core::cell::RefCell;
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Context, IntoValue, StashedTable, Table, Value,
};

use crate::host::{CallbackState as HostCallbackState, SharedHost};
use crate::luatex_data::CALLBACK_NAMES;

fn args_of<'gc>(stack: &mut piccolo::Stack<'gc, '_>) -> Vec<Value<'gc>> {
    stack.drain(..).collect()
}

fn known_name(name: &str) -> Option<usize> {
    CALLBACK_NAMES.iter().position(|candidate| *candidate == name)
}

pub(crate) struct CallbackState {
    host: SharedHost,
    values: RefCell<Option<StashedTable>>,
}

impl CallbackState {
    pub(crate) fn new(host: SharedHost) -> Rc<CallbackState> {
        Rc::new(CallbackState {
            host,
            values: RefCell::new(None),
        })
    }
}

fn push_pair<'gc>(
    ctx: Context<'gc>,
    stack: &mut piccolo::Stack<'gc, '_>,
    value: Value<'gc>,
    message: &'static str,
) {
    stack.push_back(value);
    stack.push_back(ctx.intern(message.as_bytes()).into_value(ctx));
}

fn defined(value: Value<'_>) -> bool {
    matches!(value, Value::Function(_) | Value::Boolean(_))
}

pub(crate) fn install<'gc>(ctx: Context<'gc>, state: &Rc<CallbackState>) {
    let values = Table::new(&ctx);
    let stashed = ctx.stash(values);
    *state.values.borrow_mut() = Some(stashed);

    let callback_table: Table<'gc> = match ctx.get_global_value("callback") {
        Value::Table(table) => table,
        _ => {
            let table = Table::new(&ctx);
            ctx.set_global("callback", table);
            table
        }
    };

    callback_table.set_field(
        ctx,
        "register",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let name = match args.first().copied() {
                    Some(Value::String(text)) => {
                        String::from_utf8_lossy(text.as_bytes()).into_owned()
                    }
                    _ => {
                        push_pair(
                            ctx,
                            &mut stack,
                            Value::Nil,
                            "Invalid arguments to callback.register, first argument must be string.",
                        );
                        return Ok(CallbackReturn::Return);
                    }
                };
                let Some(index) = known_name(&name) else {
                    push_pair(ctx, &mut stack, Value::Nil, "No such callback exists.");
                    return Ok(CallbackReturn::Return);
                };
                let value = args.get(1).copied().unwrap_or(Value::Nil);
                let host_state = match value {
                    Value::Function(_) => Some(HostCallbackState::Function),
                    Value::Boolean(flag) => Some(HostCallbackState::Boolean(flag)),
                    _ => None,
                };
                {
                    let stashed = state.values.borrow().clone().expect("callback table stashed");
                    let table = ctx.fetch(&stashed);
                    let key = ctx.intern(name.as_bytes()).into_value(ctx);
                    if matches!(value, Value::Nil) {
                        let _ = table.set_raw(&ctx, key, Value::Nil);
                    } else {
                        let _ = table.set_raw(&ctx, key, value);
                    }
                }
                state
                    .host
                    .borrow_mut()
                    .callback_registered(&name, host_state);
                stack.push_back(Value::Integer(index as i64 + 1));
                Ok(CallbackReturn::Return)
            }
        }),
    );

    callback_table.set_field(
        ctx,
        "find",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let name = match args.first().copied() {
                    Some(Value::String(text)) => {
                        String::from_utf8_lossy(text.as_bytes()).into_owned()
                    }
                    _ => {
                        push_pair(
                            ctx,
                            &mut stack,
                            Value::Nil,
                            "Invalid arguments to callback.find.",
                        );
                        return Ok(CallbackReturn::Return);
                    }
                };
                if known_name(&name).is_none() {
                    push_pair(ctx, &mut stack, Value::Nil, "No such callback exists.");
                    return Ok(CallbackReturn::Return);
                }
                let stashed = state.values.borrow().clone().expect("callback table stashed");
                let table = ctx.fetch(&stashed);
                let key = ctx.intern(name.as_bytes()).into_value(ctx);
                stack.push_back(table.get_value(ctx, key));
                Ok(CallbackReturn::Return)
            }
        }),
    );

    callback_table.set_field(
        ctx,
        "list",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let _ = args_of(&mut stack);
                let result = Table::new(&ctx);
                let stashed = state.values.borrow().clone().expect("callback table stashed");
                let values = ctx.fetch(&stashed);
                for name in CALLBACK_NAMES {
                    let key = ctx.intern(name.as_bytes()).into_value(ctx);
                    let stored = values.get_value(ctx, key);
                    let key = ctx.intern(name.as_bytes()).into_value(ctx);
                    let _ = result.set_raw(&ctx, key, Value::Boolean(defined(stored)));
                }
                stack.push_back(result.into_value(ctx));
                Ok(CallbackReturn::Return)
            }
        }),
    );

    callback_table.set_field(
        ctx,
        "listidx",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let _ = args_of(&mut stack);
            let result = Table::new(&ctx);
            for (index, name) in CALLBACK_NAMES.iter().enumerate() {
                let value = ctx.intern(name.as_bytes()).into_value(ctx);
                let _ = result.set_raw(&ctx, Value::Integer(index as i64 + 1), value);
            }
            stack.push_back(result.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );

}
