//! LuaTeX's `node` library over a pure-Rust node list.
//!
//! The interpreter owns the list structures, field tables and copies so that
//! scripts can build and inspect node lists deterministically.  Operations
//! that need the engine's boxes, fonts, paragraph builder or output list go
//! through [`crate::Host`]; with no host installed they fail with a clear
//! "requires a host hook" error instead of silently dropping data.

#![allow(unused_variables)]

use core::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Context, Error as LuaError, IntoValue, Table, UserData, Value,
};

use crate::host::{
    no_host, Host, NodeFieldValue, NodePackSpec, NodeSnapshot,
};
use crate::NodeOp;
use crate::luatex_data::{
    NODE_FIELDS, NODE_TYPES, SUBTYPE_GROUPS, VALUE_GROUPS, WHATSIT_FIELDS, WHATSIT_TYPES,
};

#[derive(Clone, Copy, Debug)]
struct NodeRef(u32);

struct NodeData {
    node_type: i32,
    subtype: i32,
    protected_glyph: bool,
    next: u32,
    prev: u32,
    fields: BTreeMap<String, NodeFieldValue>,
    attributes: BTreeMap<i64, i64>,
}

impl Clone for NodeData {
    fn clone(&self) -> Self {
        NodeData {
            node_type: self.node_type,
            subtype: self.subtype,
            protected_glyph: self.protected_glyph,
            next: self.next,
            prev: self.prev,
            fields: self.fields.clone(),
            attributes: self.attributes.clone(),
        }
    }
}

/// A hard bound on the interpreter-owned scratch arena.  Real runs build a
/// few thousand nodes at most; the bound keeps a runaway chunk from growing
/// process memory without end and fails deterministically when exhausted.
const NODE_ARENA_MAX: usize = 1_000_000;

#[derive(Default)]
struct NodeArena {
    next_id: u32,
    nodes: BTreeMap<u32, NodeData>,
}

impl NodeArena {
    fn alloc_id(&mut self) -> Option<u32> {
        let next = self.next_id.checked_add(1)?;
        if next == 0 {
            return None;
        }
        self.next_id = next;
        Some(next)
    }

    fn create(&mut self, node_type: i32, subtype: i32) -> Result<u32, String> {
        if self.nodes.len() >= NODE_ARENA_MAX {
            return Err("node arena limit reached".to_string());
        }
        let id = self
            .alloc_id()
            .ok_or_else(|| "node arena exhausted".to_string())?;
        self.nodes.insert(
            id,
            NodeData {
                node_type,
                subtype,
                protected_glyph: false,
                next: 0,
                prev: 0,
                fields: BTreeMap::new(),
                attributes: BTreeMap::new(),
            },
        );
        Ok(id)
    }

    fn get(&self, id: u32) -> Option<&NodeData> {
        self.nodes.get(&id)
    }

    fn get_mut(&mut self, id: u32) -> Option<&mut NodeData> {
        self.nodes.get_mut(&id)
    }

    fn contains(&self, id: u32) -> bool {
        self.nodes.contains_key(&id)
    }

    fn unlink(&mut self, id: u32) {
        let (prev, next) = match self.nodes.get(&id) {
            Some(node) => (node.prev, node.next),
            None => return,
        };
        if prev != 0 {
            if let Some(node) = self.nodes.get_mut(&prev) {
                if node.next == id {
                    node.next = next;
                }
            }
        }
        if next != 0 {
            if let Some(node) = self.nodes.get_mut(&next) {
                if node.prev == prev {
                    node.prev = prev;
                }
            }
        }
        if let Some(node) = self.nodes.get_mut(&id) {
            node.prev = 0;
            node.next = 0;
        }
    }

    fn remove(&mut self, id: u32) -> Option<NodeData> {
        self.unlink(id);
        self.nodes.remove(&id)
    }

    fn tail(&self, head: u32) -> Option<u32> {
        let mut current = head;
        if current == 0 || !self.contains(current) {
            return None;
        }
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(current) {
                return Some(current);
            }
            let next = self.nodes.get(&current).map_or(0, |node| node.next);
            if next == 0 || !self.contains(next) {
                return Some(current);
            }
            current = next;
        }
    }

    fn snapshot_node(&self, id: u32) -> Option<NodeSnapshot> {
        let node = self.nodes.get(&id)?;
        Some(NodeSnapshot {
            id,
            node_type: node.node_type,
            subtype: node.subtype,
            fields: node.fields.clone(),
            attributes: node
                .attributes
                .iter()
                .map(|(key, value)| (*key, *value))
                .collect(),
        })
    }

    fn snapshots(&self, head: u32) -> Vec<NodeSnapshot> {
        let mut snapshots = Vec::new();
        let mut seen = BTreeSet::new();
        let mut current = head;
        while current != 0 && seen.insert(current) {
            if let Some(snapshot) = self.snapshot_node(current) {
                snapshots.push(snapshot);
                current = self.nodes.get(&current).map_or(0, |node| node.next);
            } else {
                break;
            }
        }
        snapshots
    }

    fn clone_single(
        &mut self,
        id: u32,
        memo: &mut BTreeMap<u32, u32>,
    ) -> Option<u32> {
        if let Some(new_id) = memo.get(&id) {
            return Some(*new_id);
        }
        if self.nodes.len() >= NODE_ARENA_MAX {
            return None;
        }
        let source = self.nodes.get(&id)?.clone();
        let new_id = self.alloc_id()?;
        memo.insert(id, new_id);
        self.nodes.insert(
            new_id,
            NodeData {
                node_type: source.node_type,
                subtype: source.subtype,
                protected_glyph: source.protected_glyph,
                next: 0,
                prev: 0,
                fields: BTreeMap::new(),
                attributes: source.attributes.clone(),
            },
        );
        for (key, value) in source.fields {
            let mapped = match value {
                NodeFieldValue::NodeList(head) => {
                    if head == 0 {
                        NodeFieldValue::NodeList(0)
                    } else {
                        NodeFieldValue::NodeList(
                            self.clone_chain(head, 0, memo).unwrap_or(0),
                        )
                    }
                }
                other => other,
            };
            if let Some(node) = self.nodes.get_mut(&new_id) {
                node.fields.insert(key, mapped);
            }
        }
        Some(new_id)
    }

    fn clone_chain(
        &mut self,
        head: u32,
        stop: u32,
        memo: &mut BTreeMap<u32, u32>,
    ) -> Option<u32> {
        if head == 0 || !self.contains(head) {
            return None;
        }
        let mut first = 0;
        let mut previous = 0;
        let mut current = head;
        let mut seen = BTreeSet::new();
        while current != 0 && current != stop && seen.insert(current) {
            let next = self.nodes.get(&current).map_or(0, |node| node.next);
            let copy = self.clone_single(current, memo)?;
            if first == 0 {
                first = copy;
            } else if let Some(prev) = self.nodes.get_mut(&previous) {
                prev.next = copy;
            }
            if let Some(node) = self.nodes.get_mut(&copy) {
                node.prev = previous;
            }
            previous = copy;
            if next != 0 && !self.contains(next) {
                break;
            }
            current = next;
        }
        if first != 0 {
            if let Some(node) = self.nodes.get_mut(&first) {
                node.prev = 0;
            }
            if let Some(node) = self.nodes.get_mut(&previous) {
                node.next = 0;
            }
        }
        Some(first)
    }

    fn free_chain(&mut self, head: u32) {
        let mut current = head;
        let mut seen = BTreeSet::new();
        while current != 0 && seen.insert(current) {
            let next = self.nodes.get(&current).map_or(0, |node| node.next);
            if let Some(node) = self.nodes.remove(&current) {
                self.release_fields(node.fields);
            }
            current = next;
        }
    }

    fn release_fields(&mut self, fields: BTreeMap<String, NodeFieldValue>) {
        for value in fields.values() {
            if let NodeFieldValue::NodeList(head) = value {
                if *head != 0 && self.contains(*head) {
                    self.free_chain(*head);
                }
            }
        }
    }
}

pub(crate) struct NodeState {
    arena: RefCell<NodeArena>,
    meta: RefCell<Option<piccolo::StashedTable>>,
    host: Rc<RefCell<Box<dyn Host>>>,
    ops: RefCell<Vec<NodeOp>>,
}

impl NodeState {
    pub(crate) fn new(host: Rc<RefCell<Box<dyn Host>>>) -> Rc<NodeState> {
        Rc::new(NodeState {
            arena: RefCell::new(NodeArena::default()),
            meta: RefCell::new(None),
            host,
            ops: RefCell::new(Vec::new()),
        })
    }

    pub(crate) fn clear_ops(&self) {
        self.ops.borrow_mut().clear();
    }

    pub(crate) fn take_ops(&self) -> Vec<NodeOp> {
        core::mem::take(&mut *self.ops.borrow_mut())
    }

    pub(crate) fn restore_ops(&self, ops: Vec<NodeOp>) {
        *self.ops.borrow_mut() = ops;
    }
}

fn lua_error<'gc>(ctx: Context<'gc>, message: impl Into<String>) -> LuaError<'gc> {
    let message: String = message.into();
    message.into_value(ctx).into()
}

fn args_of<'gc>(stack: &mut piccolo::Stack<'gc, '_>) -> Vec<Value<'gc>> {
    stack.drain(..).collect()
}

fn value_to_i64(value: Value<'_>) -> Option<i64> {
    match value {
        Value::Integer(number) => Some(number),
        Value::Number(number) => Some((number + 0.5).floor() as i64),
        Value::Boolean(flag) => Some(i64::from(flag)),
        _ => None,
    }
}

fn value_to_string(value: Value<'_>) -> Option<String> {
    match value {
        Value::String(text) => Some(String::from_utf8_lossy(text.as_bytes()).into_owned()),
        Value::Integer(number) => Some(number.to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn node_ref_of(value: Value<'_>) -> Option<u32> {
    match value {
        Value::UserData(user) => user
            .downcast_static::<NodeRef>()
            .ok()
            .map(|node| node.0),
        _ => None,
    }
}

fn node_id_arg(arena: &NodeArena, value: Value<'_>) -> Option<u32> {
    match value {
        Value::UserData(user) => user
            .downcast_static::<NodeRef>()
            .ok()
            .map(|node| node.0)
            .filter(|id| arena.contains(*id)),
        Value::Integer(id) if id > 0 && id <= u32::MAX as i64 => {
            let id = id as u32;
            arena.contains(id).then_some(id)
        }
        _ => None,
    }
}

fn node_value<'gc>(ctx: Context<'gc>, state: &NodeState, id: u32) -> Value<'gc> {
    let valid = state.arena.borrow().contains(id);
    if id == 0 || !valid {
        return Value::Nil;
    }
    let user = UserData::new_static(&ctx, NodeRef(id));
    let meta = state
        .meta
        .borrow()
        .as_ref()
        .map(|meta| ctx.fetch(meta));
    if let Some(meta) = meta {
        user.set_metatable(&ctx, Some(meta));
    }
    user.into_value(ctx)
}

fn type_id(name: &str) -> Option<i32> {
    NODE_TYPES
        .iter()
        .find(|(_, candidate)| *candidate == name)
        .map(|(id, _)| *id)
}

fn type_name(id: i32) -> Option<&'static str> {
    NODE_TYPES
        .iter()
        .find(|(candidate, _)| *candidate == id)
        .map(|(_, name)| *name)
}

fn whatsit_id(name: &str) -> Option<i32> {
    WHATSIT_TYPES
        .iter()
        .find(|(_, candidate)| *candidate == name)
        .map(|(id, _)| *id)
}

fn whatsit_name(id: i32) -> Option<&'static str> {
    WHATSIT_TYPES
        .iter()
        .find(|(candidate, _)| *candidate == id)
        .map(|(_, name)| *name)
}

fn subtype_group_for_name(name: &str) -> Option<&'static [(i32, &'static str)]> {
    let canonical = match name {
        "hlist" | "vlist" => "list",
        "direction" => "dir",
        "pdf_window" => "pdf_window",
        other => other,
    };
    SUBTYPE_GROUPS
        .iter()
        .find(|(group, _)| *group == canonical)
        .map(|(_, entries)| *entries)
}

fn subtype_group_for_type(node_type: i32) -> Option<&'static [(i32, &'static str)]> {
    let name = match node_type {
        0 | 1 => "list",
        2 => "rule",
        5 => "adjust",
        6 => "boundary",
        7 => "disc",
        10 => "dir",
        11 => "math",
        12 => "glue",
        13 => "kern",
        14 => "penalty",
        18 => "noad",
        19 => "radical",
        20 => "accent",
        21 => "accent",
        22 => "fence",
        29 => "glyph",
        28 => "marginkern",
        39 => "fill",
        _ => return None,
    };
    subtype_group_for_name(name)
}

fn fields_for(node_type: i32, subtype: i32) -> Option<&'static [(i32, &'static str)]> {
    if node_type == 8 {
        return WHATSIT_FIELDS
            .iter()
            .find(|(id, _)| *id == subtype)
            .map(|(_, fields)| *fields);
    }
    let name = if node_type == 0 { "vlist" } else { type_name(node_type)? };
    NODE_FIELDS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, fields)| *fields)
}

fn field_supported(node_type: i32, subtype: i32, field: &str) -> bool {
    fields_for(node_type, subtype)
        .is_some_and(|fields| fields.iter().any(|(_, name)| *name == field))
}

fn is_list_field(field: &str) -> bool {
    matches!(
        field,
        "head"
            | "pre"
            | "post"
            | "replace"
            | "leader"
            | "sub"
            | "sup"
            | "nucleus"
            | "degree"
            | "components"
            | "spec"
            | "mark"
            | "display"
            | "text"
            | "script"
            | "scriptscript"
            | "accent"
            | "bot_accent"
            | "top_accent"
            | "overlay_accent"
            | "fraction"
    )
}

fn is_string_field(field: &str) -> bool {
    matches!(
        field,
        "name" | "string" | "file" | "named_id" | "link_attr" | "thread_attr"
    )
}

fn is_dynamic_field(field: &str) -> bool {
    matches!(field, "data" | "value" | "type")
}

fn is_dimension_field(field: &str) -> bool {
    matches!(
        field,
        "width"
            | "height"
            | "depth"
            | "shift"
            | "xoffset"
            | "yoffset"
            | "kern"
            | "stretch"
            | "shrink"
            | "glue_set"
            | "box_left_width"
            | "box_right_width"
            | "penalty"
            | "cost"
    )
}

fn parse_dimension(text: &str) -> Option<i64> {
    crate::texlib::parse_dimension(text)
}

fn read_field<'gc>(
    ctx: Context<'gc>,
    state: &NodeState,
    id: u32,
    field: &str,
    direct: bool,
) -> Value<'gc> {
    let arena = state.arena.borrow();
    let Some(node) = arena.get(id) else {
        return Value::Nil;
    };
    match field {
        "next" => {
            if direct {
                Value::Integer(node.next as i64)
            } else {
                drop(arena);
                node_value(ctx, state, node_next(&state.arena.borrow(), id))
            }
        }
        "prev" => {
            if direct {
                Value::Integer(node.prev as i64)
            } else {
                drop(arena);
                node_value(ctx, state, node_prev(&state.arena.borrow(), id))
            }
        }
        "id" => Value::Integer(i64::from(node.node_type)),
        "subtype" => Value::Integer(i64::from(node.subtype)),
        "attr" => Value::Nil,
        _ => {
            if !field_supported(node.node_type, node.subtype, field) {
                return Value::Nil;
            }
            if let Some(value) = node.fields.get(field) {
                match value {
                    NodeFieldValue::Int(number) => Value::Integer(*number),
                    NodeFieldValue::String(text) => ctx.intern(text.as_bytes()).into_value(ctx),
                    NodeFieldValue::NodeList(head) => {
                        let head = *head;
                        if direct {
                            Value::Integer(i64::from(head))
                        } else {
                            drop(arena);
                            node_value(ctx, state, head)
                        }
                    }
                }
            } else if is_list_field(field) || is_string_field(field) || is_dynamic_field(field) {
                Value::Nil
            } else {
                Value::Integer(0)
            }
        }
    }
}

fn node_next(arena: &NodeArena, id: u32) -> u32 {
    arena.get(id).map_or(0, |node| node.next)
}

fn node_prev(arena: &NodeArena, id: u32) -> u32 {
    arena.get(id).map_or(0, |node| node.prev)
}

fn write_field_mode(
    arena: &mut NodeArena,
    id: u32,
    field: &str,
    value: Value<'_>,
    direct: bool,
) -> Result<(), String> {
    let (node_type, subtype) = {
        let Some(node) = arena.get(id) else {
            return Err("invalid node reference".to_string());
        };
        (node.node_type, node.subtype)
    };
    if field == "next" || field == "prev" {
        let target = match value {
            Value::Nil => 0,
            Value::Integer(0) => 0,
            Value::Integer(number) if number > 0 && number <= u32::MAX as i64 => {
                let target = number as u32;
                if !arena.contains(target) {
                    return Err("invalid node reference".to_string());
                }
                target
            }
            Value::Integer(_) => return Err("invalid node reference".to_string()),
            _ => match node_ref_of(value) {
                Some(target) if arena.contains(target) => target,
                Some(_) => return Err("invalid node reference".to_string()),
                None => return Err("node expected".to_string()),
            },
        };
        if field == "next" {
            let old_next = arena.get(id).map_or(0, |node| node.next);
            if old_next != 0 {
                if let Some(next) = arena.get_mut(old_next) {
                    if next.prev == id {
                        next.prev = 0;
                    }
                }
            }
            if let Some(node) = arena.get_mut(id) {
                node.next = target;
            }
            if target != 0 {
                if let Some(next) = arena.get_mut(target) {
                    next.prev = id;
                }
            }
        } else {
            let old_prev = arena.get(id).map_or(0, |node| node.prev);
            if old_prev != 0 {
                if let Some(prev) = arena.get_mut(old_prev) {
                    if prev.next == id {
                        prev.next = 0;
                    }
                }
            }
            if let Some(node) = arena.get_mut(id) {
                node.prev = target;
            }
            if target != 0 {
                if let Some(prev) = arena.get_mut(target) {
                    prev.next = id;
                }
            }
        }
        return Ok(());
    }
    if field == "id" {
        return Err("cannot set node id".to_string());
    }
    if !field_supported(node_type, subtype, field) {
        return Err(format!(
            "You cannot set field {field} in a node of type {}",
            type_name(node_type).unwrap_or("unknown")
        ));
    }
    if field == "subtype" {
        let number = value_to_i64(value).ok_or_else(|| "number expected".to_string())?;
        let number = i32::try_from(number).map_err(|_| "subtype out of range".to_string())?;
        if let Some(node) = arena.get_mut(id) {
            node.subtype = number;
        }
        return Ok(());
    }
    if field == "attr" {
        if matches!(value, Value::Nil) {
            if let Some(node) = arena.get_mut(id) {
                node.attributes.clear();
                node.fields.remove("attr");
            }
            return Ok(());
        }
        return Err("setting node attr directly is not supported".to_string());
    }
    if is_list_field(field) {
        let target = match value {
            Value::Nil => 0,
            Value::Integer(number) => {
                if !direct {
                    return Err("node expected".to_string());
                }
                if number == 0 {
                    0
                } else if number > 0 && number <= u32::MAX as i64 {
                    let target = number as u32;
                    if !arena.contains(target) {
                        return Err("invalid node reference".to_string());
                    }
                    target
                } else {
                    return Err("invalid node reference".to_string());
                }
            }
            _ => match node_ref_of(value) {
                Some(0) => 0,
                Some(target) if arena.contains(target) => target,
                Some(_) => return Err("invalid node reference".to_string()),
                None => return Err("node expected".to_string()),
            },
        };
        if let Some(node) = arena.get_mut(id) {
            if target == 0 {
                node.fields.remove(field);
            } else {
                node.fields
                    .insert(field.to_string(), NodeFieldValue::NodeList(target));
            }
        }
        return Ok(());
    }
    let converted = match value {
        Value::Nil => None,
        Value::Integer(number) => Some(NodeFieldValue::Int(number)),
        Value::Number(number) => Some(NodeFieldValue::Int((number + 0.5).floor() as i64)),
        Value::Boolean(flag) => Some(NodeFieldValue::Int(i64::from(flag))),
        Value::UserData(_) => return Err("number expected".to_string()),
        Value::String(text) => {
            let text = String::from_utf8_lossy(text.as_bytes()).into_owned();
            if is_string_field(field) || is_dynamic_field(field) {
                Some(NodeFieldValue::String(text))
            } else if is_dimension_field(field) {
                let dimension =
                    parse_dimension(&text).ok_or_else(|| format!("bad dimension '{text}'"))?;
                Some(NodeFieldValue::Int(dimension))
            } else {
                return Err("number expected".to_string());
            }
        }
        Value::Table(_) => return Err("unsupported node field value type".to_string()),
        Value::Function(_) | Value::Thread(_) => {
            return Err("unsupported node field value type".to_string())
        }
    };
    if let Some(node) = arena.get_mut(id) {
        match converted {
            Some(value) => {
                node.fields.insert(field.to_string(), value);
            }
            None => {
                node.fields.remove(field);
            }
        }
    }
    Ok(())
}

fn write_field(
    arena: &mut NodeArena,
    id: u32,
    field: &str,
    value: Value<'_>,
) -> Result<(), String> {
    write_field_mode(arena, id, field, value, false)
}

fn node_type_arg(name_or_id: Value<'_>) -> Option<i32> {
    match name_or_id {
        Value::String(text) => {
            let name = std::str::from_utf8(text.as_bytes()).ok()?;
            type_id(name)
        }
        Value::Integer(id) => i32::try_from(id).ok().filter(|id| type_name(*id).is_some()),
        _ => None,
    }
}

fn new_node_args(args: &[Value<'_>]) -> Result<(i32, i32), String> {
    let node_type = args
        .first()
        .copied()
        .and_then(node_type_arg)
        .ok_or_else(|| "invalid node id for creating new node".to_string())?;
    let subtype = if node_type == 8 {
        let value = args
            .get(1)
            .copied()
            .filter(|value| !matches!(value, Value::Nil))
            .ok_or_else(|| {
                "creating a whatsit requires the subtype number as a second argument".to_string()
            })?;
        let subtype = if let Some(number) = value_to_i64(value) {
            i32::try_from(number).ok()
        } else {
            value_to_string(value).and_then(|name| whatsit_id(&name))
        };
        subtype
            .filter(|id| whatsit_name(*id).is_some())
            .ok_or_else(|| {
                "creating a whatsit requires the subtype number as a second argument".to_string()
            })?
    } else {
        match args.get(1).copied() {
            None | Some(Value::Nil) => 0,
            Some(value) => {
                if let Some(number) = value_to_i64(value) {
                    i32::try_from(number).map_err(|_| "subtype out of range".to_string())?
                } else if let Some(name) = value_to_string(value) {
                    subtype_group_for_type(node_type)
                        .and_then(|entries| {
                            entries
                                .iter()
                                .find(|(_, candidate)| *candidate == name)
                                .map(|(id, _)| *id)
                        })
                        .unwrap_or(0)
                } else {
                    0
                }
            }
        }
    };
    Ok((node_type, subtype))
}

fn install_field_table<'gc>(
    ctx: Context<'gc>,
    table: Table<'gc>,
    fields: &[(i32, &'static str)],
) {
    for (index, name) in fields {
        let _ = table.set(ctx, *index, *name);
    }
}

fn install_getter<'gc>(
    ctx: Context<'gc>,
    table: Table<'gc>,
    name: &'static str,
    state: &Rc<NodeState>,
    field: &'static str,
    direct: bool,
) {
    table.set_field(
        ctx,
        name,
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let value = id
                    .map(|id| read_field(ctx, &state, id, field, direct))
                    .unwrap_or(Value::Nil);
                stack.push_back(value);
                Ok(CallbackReturn::Return)
            }
        }),
    );
}

fn install_setter<'gc>(
    ctx: Context<'gc>,
    table: Table<'gc>,
    name: &'static str,
    state: &Rc<NodeState>,
    field: &'static str,
    direct: bool,
) {
    table.set_field(
        ctx,
        name,
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    let value = args.get(1).copied().unwrap_or(Value::Nil);
                    write_field_mode(&mut state.arena.borrow_mut(), id, field, value, direct)
                        .map_err(|message| lua_error(ctx, message))?;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
}

fn install_convenience_accessors<'gc>(
    ctx: Context<'gc>,
    table: Table<'gc>,
    state: &Rc<NodeState>,
    direct: bool,
) {
    for (name, field) in [
        ("getid", "id"),
        ("getsubtype", "subtype"),
        ("getchar", "char"),
        ("getfont", "font"),
        ("getlist", "head"),
        ("getleader", "leader"),
        ("getdisc", "pre"),
        ("getdata", "data"),
        ("getwidth", "width"),
        ("getheight", "height"),
        ("getdepth", "depth"),
        ("getshift", "shift"),
        ("getkern", "kern"),
        ("getpenalty", "penalty"),
        ("getdir", "dir"),
        ("getdirection", "dir"),
        ("getlang", "lang"),
        ("getexpansion", "expansion_factor"),
        ("getfam", "fam"),
    ] {
        install_getter(ctx, table, name, state, field, direct);
    }
    for (name, field) in [
        ("setchar", "char"),
        ("setfont", "font"),
        ("setlist", "head"),
        ("setleader", "leader"),
        ("setdisc", "pre"),
        ("setdata", "data"),
        ("setwidth", "width"),
        ("setheight", "height"),
        ("setdepth", "depth"),
        ("setshift", "shift"),
        ("setkern", "kern"),
        ("setpenalty", "penalty"),
        ("setdir", "dir"),
        ("setdirection", "dir"),
        ("setlang", "lang"),
        ("setexpansion", "expansion_factor"),
        ("setfam", "fam"),
    ] {
        install_setter(ctx, table, name, state, field, direct);
    }
}

fn install_whd<'gc>(
    ctx: Context<'gc>,
    table: Table<'gc>,
    state: &Rc<NodeState>,
    direct: bool,
) {
    table.set_field(
        ctx,
        "getwhd",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    let arena = state.arena.borrow();
                    if let Some(node) = arena.get(id) {
                        let width = node.fields.get("width").and_then(|value| match value {
                            NodeFieldValue::Int(value) => Some(*value),
                            _ => None,
                        });
                        let height = node.fields.get("height").and_then(|value| match value {
                            NodeFieldValue::Int(value) => Some(*value),
                            _ => None,
                        });
                        let depth = node.fields.get("depth").and_then(|value| match value {
                            NodeFieldValue::Int(value) => Some(*value),
                            _ => None,
                        });
                        if matches!(node.node_type, 0 | 1 | 2 | 15 | 29 | 12) {
                            stack.push_back(Value::Integer(width.unwrap_or(0)));
                            stack.push_back(Value::Integer(height.unwrap_or(0)));
                            stack.push_back(Value::Integer(depth.unwrap_or(0)));
                        }
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    table.set_field(
        ctx,
        "setwhd",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    for (index, field) in ["width", "height", "depth"].iter().enumerate() {
                        if let Some(value) = args.get(index + 1).copied() {
                            if !matches!(value, Value::Nil) {
                                write_field_mode(
                                    &mut state.arena.borrow_mut(),
                                    id,
                                    field,
                                    value,
                                    direct,
                                )
                                .map_err(|message| lua_error(ctx, message))?;
                            }
                        }
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
}

fn install_glue_apis<'gc>(
    ctx: Context<'gc>,
    table: Table<'gc>,
    state: &Rc<NodeState>,
    direct: bool,
) {
    table.set_field(
        ctx,
        "getglue",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let values = id.and_then(|id| {
                    let arena = state.arena.borrow();
                    let node = arena.get(id)?;
                    Some(
                        ["width", "stretch", "shrink", "stretch_order", "shrink_order"]
                            .iter()
                            .map(|field| match node.fields.get(*field) {
                                Some(NodeFieldValue::Int(value)) => *value,
                                _ => 0,
                            })
                            .collect::<Vec<_>>(),
                    )
                });
                if let Some(values) = values {
                    for value in values {
                        stack.push_back(Value::Integer(value));
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    table.set_field(
        ctx,
        "setglue",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    for (index, field) in [
                        "width",
                        "stretch",
                        "shrink",
                        "stretch_order",
                        "shrink_order",
                    ]
                    .iter()
                    .enumerate()
                    {
                        if let Some(value) = args.get(index + 1).copied() {
                            if !matches!(value, Value::Nil) {
                                write_field_mode(
                                    &mut state.arena.borrow_mut(),
                                    id,
                                    field,
                                    value,
                                    direct,
                                )
                                .map_err(|message| lua_error(ctx, message))?;
                            }
                        }
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
}

pub(crate) fn install_node_library<'gc>(
    ctx: Context<'gc>,
    state: &Rc<NodeState>,
) {
    let meta = Table::new(&ctx);
    meta.set_field(
        ctx,
        "__index",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let Some(id) = args.first().and_then(|value| node_ref_of(*value)) else {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                };
                let field = args.get(1).and_then(|value| value_to_string(*value));
                let Some(field) = field else {
                    stack.push_back(Value::Nil);
                    return Ok(CallbackReturn::Return);
                };
                if field == "next" {
                    let next = node_next(&state.arena.borrow(), id);
                    stack.push_back(node_value(ctx, &state, next));
                } else if field == "prev" {
                    let prev = node_prev(&state.arena.borrow(), id);
                    stack.push_back(node_value(ctx, &state, prev));
                } else {
                    stack.push_back(read_field(ctx, &state, id, &field, false));
                }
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
                let Some(id) = args.first().and_then(|value| node_ref_of(*value)) else {
                    return Err(lua_error(ctx, "node expected"));
                };
                let Some(field) = args.get(1).and_then(|value| value_to_string(*value)) else {
                    return Err(lua_error(ctx, "field name expected"));
                };
                let value = args.get(2).copied().unwrap_or(Value::Nil);
                write_field(&mut state.arena.borrow_mut(), id, &field, value)
                    .map_err(|message| lua_error(ctx, message))?;
                Ok(CallbackReturn::Return)
            }
        }),
    );
    meta.set_field(
        ctx,
        "__tostring",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let text = if let Some(id) = args.first().and_then(|value| node_ref_of(*value)) {
                let arena = state.arena.borrow();
                if let Some(node) = arena.get(id) {
                    let type_label = type_name(node.node_type).unwrap_or("unknown");
                    format!("<node {id}: {type_label} {}>", node.subtype)
                } else {
                    "<node (freed)>".to_string()
                }
            } else {
                "<node>".to_string()
            };
            stack.push_back(ctx.intern(text.as_bytes()).into_value(ctx));
            Ok(CallbackReturn::Return)
            }
        }),
    );
    meta.set_field(
        ctx,
        "__eq",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let left = args.first().and_then(|value| node_ref_of(*value));
            let right = args.get(1).and_then(|value| node_ref_of(*value));
            stack.replace(ctx, left.is_some() && left == right);
            Ok(CallbackReturn::Return)
        }),
    );

    let meta_ref = ctx.stash(meta);
    *state.meta.borrow_mut() = Some(meta_ref);
    let meta = ctx.fetch(state.meta.borrow().as_ref().expect("just stashed"));

    let node_table: Table<'gc> = {
        let value = ctx.get_global_value("node");
        match value {
            Value::Table(table) => table,
            _ => {
                let table = Table::new(&ctx);
                ctx.set_global("node", table);
                table
            }
        }
    };

    // Basic metadata.
    node_table.set_field(
        ctx,
        "id",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let value = args
                .first()
                .and_then(|value| match value {
                    Value::String(text) => std::str::from_utf8(text.as_bytes()).ok(),
                    _ => None,
                })
                .and_then(type_id);
            stack.push_back(match value {
                Some(id) => Value::Integer(i64::from(id)),
                None => Value::Nil,
            });
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "id",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let value = args.first().copied().and_then(|value| match value {
                Value::String(text) => std::str::from_utf8(text.as_bytes())
                    .ok()
                    .and_then(type_id),
                Value::Integer(id) => Some(i32::try_from(id).unwrap_or(-1)),
                _ => None,
            });
            stack.push_back(match value {
                Some(id) => Value::Integer(i64::from(id)),
                None => Value::Nil,
            });
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "subtype",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let value = args
                .first()
                .and_then(|value| match value {
                    Value::String(text) => std::str::from_utf8(text.as_bytes()).ok(),
                    _ => None,
                })
                .and_then(|name| whatsit_id(name).or_else(|| type_id(name)));
            stack.push_back(match value {
                Some(id) => Value::Integer(i64::from(id)),
                None => Value::Nil,
            });
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "types",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let table = Table::new(&ctx);
            for (id, name) in NODE_TYPES {
                let _ = table.set(ctx, *id, *name);
            }
            stack.push_back(table.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "whatsits",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let table = Table::new(&ctx);
            for (id, name) in WHATSIT_TYPES {
                let _ = table.set(ctx, *id, *name);
            }
            stack.push_back(table.into_value(ctx));
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "subtypes",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let entries = match args.first().copied() {
                Some(Value::String(text)) => std::str::from_utf8(text.as_bytes())
                    .ok()
                    .and_then(subtype_group_for_name),
                Some(Value::Integer(id)) => i32::try_from(id)
                    .ok()
                    .and_then(subtype_group_for_type),
                _ => None,
            };
            match entries {
                Some(entries) => {
                    let table = Table::new(&ctx);
                    for (id, name) in entries {
                        let _ = table.set(ctx, *id, *name);
                    }
                    stack.push_back(table.into_value(ctx));
                }
                None => stack.push_back(Value::Nil),
            }
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "values",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let name = match args.first().copied() {
                Some(Value::String(text)) => std::str::from_utf8(text.as_bytes()).ok(),
                _ => None,
            };
            let name = match name {
                Some("direction") => Some("dir"),
                Some("fill") => Some("glue"),
                Some(other) => VALUE_GROUPS
                    .iter()
                    .find(|(group, _)| *group == other)
                    .map(|(group, _)| *group),
                None => None,
            };
            match name.and_then(|name| {
                VALUE_GROUPS
                    .iter()
                    .find(|(group, _)| *group == name)
                    .map(|(_, entries)| *entries)
            }) {
                Some(entries) => {
                    let table = Table::new(&ctx);
                    for (id, value) in entries {
                        let _ = table.set(ctx, *id, *value);
                    }
                    stack.push_back(table.into_value(ctx));
                }
                None => stack.push_back(Value::Nil),
            }
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "fields",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let node_type = args.first().copied().and_then(node_type_arg);
            let subtype = args.get(1).copied().and_then(|value| {
                if let Some(number) = value_to_i64(value) {
                    i32::try_from(number).ok()
                } else {
                    value_to_string(value).and_then(|name| whatsit_id(&name))
                }
            });
            let Some(node_type) = node_type else {
                stack.push_back(Value::Nil);
                return Ok(CallbackReturn::Return);
            };
            let fields = if node_type == 8 {
                subtype.and_then(|subtype| {
                    WHATSIT_FIELDS
                        .iter()
                        .find(|(id, _)| *id == subtype)
                        .map(|(_, fields)| *fields)
                })
            } else {
                let name = if node_type == 0 { Some("vlist") } else { type_name(node_type) };
                name.and_then(|name| {
                    NODE_FIELDS
                        .iter()
                        .find(|(candidate, _)| *candidate == name)
                        .map(|(_, fields)| *fields)
                })
            };
            match fields {
                Some(fields) => {
                    let table = Table::new(&ctx);
                    install_field_table(ctx, table, fields);
                    stack.push_back(table.into_value(ctx));
                }
                None => stack.push_back(Value::Nil),
            }
            Ok(CallbackReturn::Return)
        }),
    );
    node_table.set_field(
        ctx,
        "type",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let value = args.first().copied().unwrap_or(Value::Nil);
                let text = match value {
                    Value::Integer(id) => i32::try_from(id).ok().and_then(type_name),
                    Value::UserData(_) => node_ref_of(value).and_then(|id| {
                        let arena = state.arena.borrow();
                        arena.get(id).and_then(|node| type_name(node.node_type))
                    }),
                    _ => None,
                };
                stack.push_back(match text {
                    Some(text) => ctx.intern(text.as_bytes()).into_value(ctx),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "is_node",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let yes = args.first().copied().is_some_and(|value| {
                    node_ref_of(value).is_some_and(|id| state.arena.borrow().contains(id))
                });
                stack.replace(ctx, yes);
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Constructors and copies.
    let new_callback = Callback::from_fn(&ctx, {
        let state = Rc::clone(state);
        move |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let (node_type, subtype) =
                new_node_args(&args).map_err(|message| lua_error(ctx, message))?;
            let id = state
                .arena
                .borrow_mut()
                .create(node_type, subtype)
                .map_err(|message| lua_error(ctx, message))?;
            stack.push_back(node_value(ctx, &state, id));
            Ok(CallbackReturn::Return)
        }
    });
    node_table.set_field(ctx, "new", new_callback);
    node_table.set_field(
        ctx,
        "copy",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                match id {
                    Some(id) => {
                        let mut memo = BTreeMap::new();
                        let copy = state.arena.borrow_mut().clone_single(id, &mut memo);
                        match copy {
                            Some(copy) => stack.push_back(node_value(ctx, &state, copy)),
                            None => stack.push_back(Value::Nil),
                        }
                    }
                    None => stack.push_back(Value::Nil),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    // `node.copy_list` itself is installed by TEX_LIBRARY for box handles; it
    // dispatches node values to `node_copy_list`, installed below.

    node_table.set_field(
        ctx,
        "flush_node",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if let Some(id) = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                {
                    state.arena.borrow_mut().remove(id);
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "flush_list",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if let Some(id) = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                {
                    state.arena.borrow_mut().free_chain(id);
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "free",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let next = id.and_then(|id| {
                    let mut arena = state.arena.borrow_mut();
                    let next = arena.get(id).map_or(0, |node| node.next);
                    arena.remove(id);
                    (next != 0).then_some(next)
                });
                stack.push_back(match next {
                    Some(next) => Value::Integer(i64::from(next)),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // List links and traversal.
    node_table.set_field(
        ctx,
        "getnext",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let next = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .map_or(0, |id| node_next(&state.arena.borrow(), id));
                stack.push_back(node_value(ctx, &state, next));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "getprev",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let prev = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .map_or(0, |id| node_prev(&state.arena.borrow(), id));
                stack.push_back(node_value(ctx, &state, prev));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "getboth",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let (prev, next) = id.map_or((0, 0), |id| {
                    let arena = state.arena.borrow();
                    (node_prev(&arena, id), node_next(&arena, id))
                });
                stack.push_back(node_value(ctx, &state, prev));
                stack.push_back(node_value(ctx, &state, next));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "setnext",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    let target = args.get(1).copied().unwrap_or(Value::Nil);
                    write_field(&mut state.arena.borrow_mut(), id, "next", target)
                        .map_err(|message| lua_error(ctx, message))?;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "setprev",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    let target = args.get(1).copied().unwrap_or(Value::Nil);
                    write_field(&mut state.arena.borrow_mut(), id, "prev", target)
                        .map_err(|message| lua_error(ctx, message))?;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "setboth",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    let prev = args.get(1).copied().unwrap_or(Value::Nil);
                    let next = args.get(2).copied().unwrap_or(Value::Nil);
                    write_field(&mut state.arena.borrow_mut(), id, "prev", prev)
                        .map_err(|message| lua_error(ctx, message))?;
                    write_field(&mut state.arena.borrow_mut(), id, "next", next)
                        .map_err(|message| lua_error(ctx, message))?;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Field accessors.
    let getfield = |direct: bool| {
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let field = args.get(1).and_then(|value| value_to_string(*value));
                let value = match (id, field) {
                    (Some(id), Some(field)) => read_field(ctx, &state, id, &field, direct),
                    _ => Value::Nil,
                };
                stack.push_back(value);
                Ok(CallbackReturn::Return)
            }
        })
    };
    let setfield = |direct: bool| {
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let value = args.get(2).copied().unwrap_or(Value::Nil);
                if let Some(id) = id {
                    let field = args
                        .get(1)
                        .and_then(|value| value_to_string(*value))
                        .ok_or_else(|| lua_error(ctx, "field name expected"))?;
                    write_field_mode(
                        &mut state.arena.borrow_mut(),
                        id,
                        &field,
                        value,
                        direct,
                    )
                    .map_err(|message| lua_error(ctx, message))?;
                }
                Ok(CallbackReturn::Return)
            }
        })
    };
    let has_field = Callback::from_fn(&ctx, {
        let state = Rc::clone(state);
        move |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let id = args
                .first()
                .copied()
                .and_then(|value| node_id_arg(&state.arena.borrow(), value));
            let field = args.get(1).and_then(|value| value_to_string(*value));
            let found = match (id, field) {
                (Some(id), Some(field)) => state.arena.borrow().get(id).is_some_and(|node| {
                    field_supported(node.node_type, node.subtype, &field)
                }),
                _ => false,
            };
            stack.replace(ctx, found);
            Ok(CallbackReturn::Return)
        }
    });
    node_table.set_field(ctx, "getfield", getfield(false));
    node_table.set_field(ctx, "setfield", setfield(false));
    node_table.set_field(ctx, "has_field", has_field);

    install_convenience_accessors(ctx, node_table, state, false);
    install_whd(ctx, node_table, state, false);
    install_glue_apis(ctx, node_table, state, false);

    // Length/count/list helpers.
    node_table.set_field(
        ctx,
        "length",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let stop = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let count = count_list(&state.arena.borrow(), head, stop, None);
                stack.replace(ctx, count);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "count",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let filter = args.first().copied().and_then(value_to_i64);
                let head = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let stop = args
                    .get(2)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let filter = filter.and_then(|number| i32::try_from(number).ok());
                let count = count_list(&state.arena.borrow(), head, stop, filter);
                stack.replace(ctx, count);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "tail",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let tail = state.arena.borrow().tail(head).unwrap_or(0);
                stack.push_back(node_value(ctx, &state, tail));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "slide",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let tail = head.and_then(|head| state.arena.borrow().tail(head));
                stack.push_back(match tail {
                    Some(id) => node_value(ctx, &state, id),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "last_node",
        Callback::from_fn(&ctx, {
            let host = Rc::clone(&state.host);
            move |ctx, _, _| {
                Err(lua_error(
                    ctx,
                    no_host("node.last_node"),
                ))
            }
        }),
    );
    node_table.set_field(
        ctx,
        "remove",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let current = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let (new_head, next) = remove_from_list(&mut state.arena.borrow_mut(), head, current);
                stack.push_back(node_value(ctx, &state, new_head));
                stack.push_back(node_value(ctx, &state, next));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "insert_before",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let current = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let new_node = args
                    .get(2)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let (returned_head, inserted) = insert_before(
                    &mut state.arena.borrow_mut(),
                    head,
                    current,
                    new_node,
                );
                stack.push_back(node_value(ctx, &state, returned_head));
                stack.push_back(node_value(ctx, &state, inserted));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "insert_after",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let current = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let new_node = args
                    .get(2)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let (returned_head, inserted) =
                    insert_after(&mut state.arena.borrow_mut(), head, current, new_node);
                stack.push_back(node_value(ctx, &state, returned_head));
                stack.push_back(node_value(ctx, &state, inserted));
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Traversal iterators.
    install_traverse_apis(ctx, node_table, state, false);
    node_table.set_field(
        ctx,
        "first_glyph",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let found = find_next(&state.arena.borrow(), head, TraverseKind::Char)
                    .unwrap_or(0);
                stack.push_back(node_value(ctx, &state, found));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "has_glyph",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let found = find_next(&state.arena.borrow(), head, TraverseKind::Glyph);
                stack.push_back(node_value(ctx, &state, found.unwrap_or(0)));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "uses_font",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let font = args.get(1).copied().and_then(value_to_i64).unwrap_or(0);
                let mut current = head;
                let mut seen = BTreeSet::new();
                let mut found = false;
                let arena = state.arena.borrow();
                while current != 0 && seen.insert(current) {
                    if let Some(node) = arena.get(current) {
                        if node.node_type == 29
                            && matches!(
                                node.fields.get("font"),
                                Some(NodeFieldValue::Int(value)) if *value == font
                            )
                        {
                            found = true;
                            break;
                        }
                        current = node.next;
                    } else {
                        break;
                    }
                }
                stack.replace(ctx, found);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "is_char",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let font_filter = args.get(1).copied().and_then(value_to_i64);
                let arena = state.arena.borrow();
                match id.and_then(|id| arena.get(id)) {
                    Some(node) if node.node_type == 29 => {
                        if node.protected_glyph {
                            stack.push_back(Value::Boolean(false));
                        } else {
                            let char = node
                                .fields
                                .get("char")
                                .and_then(|value| match value {
                                    NodeFieldValue::Int(value) => Some(*value),
                                    _ => None,
                                })
                                .unwrap_or(0);
                            let font = node
                                .fields
                                .get("font")
                                .and_then(|value| match value {
                                    NodeFieldValue::Int(value) => Some(*value),
                                    _ => None,
                                })
                                .unwrap_or(0);
                            if font_filter.is_some_and(|font_filter| font_filter != font) {
                                stack.push_back(Value::Boolean(false));
                            } else {
                                stack.push_back(Value::Integer(char));
                            }
                        }
                    }
                    Some(node) => {
                        stack.push_back(Value::Nil);
                        stack.push_back(Value::Integer(i64::from(node.node_type)));
                    }
                    None => {
                        stack.push_back(Value::Nil);
                        stack.push_back(Value::Nil);
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "is_glyph",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let arena = state.arena.borrow();
                match id.and_then(|id| arena.get(id)) {
                    Some(node) if node.node_type == 29 => {
                        let char = node
                            .fields
                            .get("char")
                            .and_then(|value| match value {
                                NodeFieldValue::Int(value) => Some(*value),
                                _ => None,
                            })
                            .unwrap_or(0);
                        let font = node
                            .fields
                            .get("font")
                            .and_then(|value| match value {
                                NodeFieldValue::Int(value) => Some(*value),
                                _ => None,
                            })
                            .unwrap_or(0);
                        stack.push_back(Value::Integer(char));
                        stack.push_back(Value::Integer(font));
                    }
                    Some(node) => {
                        stack.push_back(Value::Boolean(false));
                        stack.push_back(Value::Integer(i64::from(node.node_type)));
                    }
                    None => stack.push_back(Value::Boolean(false)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Attributes.
    node_table.set_field(
        ctx,
        "set_attribute",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let key = args.get(1).copied().and_then(value_to_i64);
                let value = args.get(2).copied().and_then(value_to_i64);
                let (Some(id), Some(key), Some(value)) = (id, key, value) else {
                    return Err(lua_error(ctx, "incorrect number of arguments"));
                };
                if let Some(node) = state.arena.borrow_mut().get_mut(id) {
                    if value == -0x7fff_ffff {
                        node.attributes.remove(&key);
                    } else {
                        node.attributes.insert(key, value);
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "unset_attribute",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let key = args.get(1).copied().and_then(value_to_i64);
                let old = match (id, key) {
                    (Some(id), Some(key)) => state
                        .arena
                        .borrow_mut()
                        .get_mut(id)
                        .and_then(|node| node.attributes.remove(&key)),
                    _ => None,
                };
                stack.push_back(match old {
                    Some(value) => Value::Integer(value),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "get_attribute",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let key = args.get(1).copied().and_then(value_to_i64).unwrap_or(0);
                let value = id.and_then(|id| {
                    state
                        .arena
                        .borrow()
                        .get(id)
                        .and_then(|node| node.attributes.get(&key).copied())
                });
                stack.push_back(match value {
                    Some(value) => Value::Integer(value),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "has_attribute",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let key = args.get(1).copied().and_then(value_to_i64).unwrap_or(0);
                let wanted = args.get(2).copied().and_then(value_to_i64);
                let value = id.and_then(|id| {
                    state
                        .arena
                        .borrow()
                        .get(id)
                        .and_then(|node| node.attributes.get(&key).copied())
                });
                let value = match (value, wanted) {
                    (Some(value), Some(wanted)) if value != wanted => None,
                    (value, _) => value,
                };
                stack.push_back(match value {
                    Some(value) => Value::Integer(value),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "find_attribute",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let key = args.get(1).copied().and_then(value_to_i64).unwrap_or(0);
                let arena = state.arena.borrow();
                let mut current = head;
                let mut seen = BTreeSet::new();
                while current != 0 && seen.insert(current) {
                    let Some(node) = arena.get(current) else {
                        break;
                    };
                    if let Some(value) = node.attributes.get(&key).copied() {
                        stack.push_back(Value::Integer(value));
                        drop(arena);
                        stack.push_back(node_value(ctx, &state, current));
                        return Ok(CallbackReturn::Return);
                    }
                    current = node.next;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "current_attr",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let attributes = {
                    let mut host = state.host.borrow_mut();
                    host.node_current_attributes()
                        .map_err(|message| lua_error(ctx, message))?
                };
                if attributes.is_empty() {
                    stack.push_back(Value::Nil);
                } else {
                    let id = state
                        .arena
                        .borrow_mut()
                        .create(40, 0)
                        .map_err(|message| lua_error(ctx, message))?;
                    if let Some(node) = state.arena.borrow_mut().get_mut(id) {
                        for (key, value) in attributes {
                            node.attributes.insert(key, value);
                        }
                    }
                    stack.push_back(node_value(ctx, &state, id));
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Glyph protection and glue helpers.
    node_table.set_field(
        ctx,
        "protect_glyph",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if let Some(id) = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                {
                    if let Some(node) = state.arena.borrow_mut().get_mut(id) {
                        node.protected_glyph = true;
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "unprotect_glyph",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if let Some(id) = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                {
                    if let Some(node) = state.arena.borrow_mut().get_mut(id) {
                        node.protected_glyph = false;
                    }
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "protect_glyphs",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let mut arena = state.arena.borrow_mut();
                let mut current = head;
                let mut seen = BTreeSet::new();
                while current != 0 && seen.insert(current) {
                    let next = {
                        let Some(node) = arena.get_mut(current) else {
                            break;
                        };
                        if node.node_type == 29 {
                            node.protected_glyph = true;
                        }
                        node.next
                    };
                    current = next;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "unprotect_glyphs",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let mut arena = state.arena.borrow_mut();
                let mut current = head;
                let mut seen = BTreeSet::new();
                while current != 0 && seen.insert(current) {
                    let next = {
                        let Some(node) = arena.get_mut(current) else {
                            break;
                        };
                        if node.node_type == 29 {
                            node.protected_glyph = false;
                        }
                        node.next
                    };
                    current = next;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "is_zero_glue",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let arena = state.arena.borrow();
                let zero = id.and_then(|id| arena.get(id)).is_some_and(|node| {
                    ["width", "stretch", "shrink"].iter().all(|field| {
                        matches!(node.fields.get(*field), None | Some(NodeFieldValue::Int(0)))
                    })
                });
                stack.replace(ctx, zero);
                Ok(CallbackReturn::Return)
            }
        }),
    );

    // Node operations that need the TeX engine.
    node_table.set_field(
        ctx,
        "write",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                write_nodes(ctx, &state, &args, false)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "hpack",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                pack_callback(ctx, &state, &mut stack, false, false)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "vpack",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                pack_callback(ctx, &state, &mut stack, true, false)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "kerning",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let result = state.host.borrow_mut().node_kerning(head);
                match result {
                    Ok(head) => stack.push_back(node_value(ctx, &state, head)),
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "ligaturing",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let result = state.host.borrow_mut().node_ligaturing(head);
                match result {
                    Ok(head) => stack.push_back(node_value(ctx, &state, head)),
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "hyphenating",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let tail = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let result = state.host.borrow_mut().node_hyphenating(head, tail);
                match result {
                    Ok((head, tail)) => {
                        stack.push_back(node_value(ctx, &state, head.unwrap_or(0)));
                        stack.push_back(node_value(ctx, &state, tail.unwrap_or(0)));
                    }
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "mlist_to_hlist",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let style = args
                    .get(1)
                    .copied()
                    .and_then(value_to_string)
                    .unwrap_or_else(|| "text".to_string());
                let penalties = matches!(args.get(2).copied(), Some(Value::Boolean(true)));
                let result = state
                    .host
                    .borrow_mut()
                    .node_mlist_to_hlist(head, &style, penalties);
                match result {
                    Ok(head) => stack.push_back(node_value(ctx, &state, head)),
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    node_table.set_field(
        ctx,
        "dimensions",
        Callback::from_fn(&ctx, {
            let host = Rc::clone(&state.host);
            move |ctx, _, _| {
                Err(lua_error(
                    ctx,
                    no_host("node.dimensions"),
                ))
            }
        }),
    );

    // Everything in the reference `nodelib_f` table exists; the less common
    // engine-dependent entries fail with a clear hook error.
    for name in [
        "count",
        "rangedimensions",
        "end_of_math",
        "family_font",
        "flush_list",
        "flush_node",
        "find_attribute",
        "get_attribute",
        "has_attribute",
        "has_glyph",
        "has_field",
        "insert_after",
        "insert_before",
        "is_char",
        "is_glyph",
        "is_node",
        "kerning",
        "last_node",
        "length",
        "ligaturing",
        "mlist_to_hlist",
        "next",
        "prev",
        "protect_glyphs",
        "protect_glyph",
        "protrusion_skippable",
        "remove",
        "set_attribute",
        "setbox",
        "slide",
        "subtype",
        "tail",
        "traverse",
        "traverse_id",
        "traverse_char",
        "traverse_glyph",
        "traverse_list",
        "type",
        "types",
        "unprotect_glyphs",
        "unprotect_glyph",
        "unset_attribute",
        "setglue",
        "getglue",
        "is_zero_glue",
        "usedlist",
        "vpack",
        "whatsits",
        "write",
        "set_properties_mode",
        "flush_properties_table",
        "get_properties_table",
        "getproperty",
        "setproperty",
        "effective_glue",
        "check_discretionary",
        "check_discretionaries",
        "flatten_discretionaries",
        "prepend_prevdepth",
        "make_extensible",
        "fix_node_lists",
        "new",
        "copy",
        "copy_list",
        "free",
        "getnext",
        "getprev",
        "getboth",
        "getdisc",
        "getwhd",
        "getlist",
        "getleader",
        "getid",
        "getsubtype",
        "getfont",
        "getchar",
        "getfield",
        "setfield",
        "uses_font",
        "hpack",
        "hyphenating",
        "id",
        "is_char",
        "fonts",
        "first_glyph",
        "kerning",
        "ligaturing",
        "mlist_to_hlist",
        "new",
        "next",
        "prev",
        "tostring",
        "slide",
        "subtype",
        "tail",
        "traverse",
        "traverse_id",
        "traverse_char",
        "traverse_glyph",
        "traverse_list",
        "type",
        "types",
        "write",
        "fields",
        "subtypes",
        "values",
    ] {
        if matches!(node_table.get_value(ctx, name), Value::Nil) {
            let static_name: &'static str = match name {
                "rangedimensions" => "node.rangedimensions",
                "end_of_math" => "node.end_of_math",
                "family_font" => "node.family_font",
                "tostring" => "node.tostring",
                "slide" => "node.slide",
                "protrusion_skippable" => "node.protrusion_skippable",
                "setbox" => "node.setbox",
                "setglue" => "node.setglue",
                "getglue" => "node.getglue",
                "usedlist" => "node.usedlist",
                "set_properties_mode" => "node.set_properties_mode",
                "flush_properties_table" => "node.flush_properties_table",
                "get_properties_table" => "node.get_properties_table",
                "getproperty" => "node.getproperty",
                "setproperty" => "node.setproperty",
                "effective_glue" => "node.effective_glue",
                "check_discretionary" => "node.check_discretionary",
                "check_discretionaries" => "node.check_discretionaries",
                "flatten_discretionaries" => "node.flatten_discretionaries",
                "prepend_prevdepth" => "node.prepend_prevdepth",
                "make_extensible" => "node.make_extensible",
                "fix_node_lists" => "node.fix_node_lists",
                "fonts" => "node.fonts",
                "next" => "node.next",
                "prev" => "node.prev",
                _ => "node.operation",
            };
            node_table.set_field(
                ctx,
                name,
                Callback::from_fn(&ctx, move |ctx, _, _| {
                    Err(lua_error(
                        ctx,
                        format!("prelum-lua: {static_name} requires a host hook (none installed)"),
                    ))
                }),
            );
        }
    }

    // The `node.direct` library shares the same arena and returns integer ids.
    let direct = Table::new(&ctx);
    let direct_getter = |direct: bool| getfield(direct);
    direct.set_field(ctx, "getfield", direct_getter(true));
    direct.set_field(ctx, "setfield", setfield(true));
    direct.set_field(ctx, "has_field", has_field);
    add_direct_apis(ctx, &direct, state, &node_table);
    node_table.set_field(ctx, "direct", direct);

    // TEX_LIBRARY's `node.copy_list` tries this first for node userdata and
    // falls back to its box-handle path for integer handles.
    node_table.set_field(ctx, "_copy_list_node", copy_list_callback(ctx, state));
    let _ = meta;
}

fn count_list(arena: &NodeArena, head: u32, stop: u32, filter: Option<i32>) -> i64 {
    let mut count = 0i64;
    let mut current = head;
    let mut seen = BTreeSet::new();
    while current != 0 && current != stop && seen.insert(current) {
        let Some(node) = arena.get(current) else {
            break;
        };
        if filter.is_none_or(|filter| node.node_type == filter) {
            count += 1;
        }
        current = node.next;
    }
    count
}

fn remove_from_list(arena: &mut NodeArena, head: u32, current: Option<u32>) -> (u32, u32) {
    let Some(current) = current else {
        return (head, 0);
    };
    let Some(node) = arena.get(current).cloned() else {
        return (head, 0);
    };
    let next = node.next;
    let prev = node.prev;
    if prev != 0 {
        if let Some(previous) = arena.get_mut(prev) {
            previous.next = next;
        }
    }
    if next != 0 {
        if let Some(following) = arena.get_mut(next) {
            following.prev = prev;
        }
    }
    let new_head = if head == current { next } else { head };
    if let Some(node) = arena.get_mut(current) {
        node.next = 0;
        node.prev = 0;
    }
    (new_head, next)
}

fn insert_before(
    arena: &mut NodeArena,
    head: Option<u32>,
    current: Option<u32>,
    new_node: Option<u32>,
) -> (u32, u32) {
    let Some(new_node) = new_node else {
        return (head.unwrap_or(0), 0);
    };
    let Some(head) = head else {
        if let Some(node) = arena.get_mut(new_node) {
            node.prev = 0;
            node.next = 0;
        }
        return (new_node, new_node);
    };
    let current = current.or_else(|| arena.tail(head)).unwrap_or(head);
    let prev = arena.get(current).map_or(0, |node| node.prev);
    if let Some(node) = arena.get_mut(new_node) {
        node.prev = prev;
        node.next = current;
    }
    if prev != 0 {
        if let Some(previous) = arena.get_mut(prev) {
            previous.next = new_node;
        }
    }
    if let Some(node) = arena.get_mut(current) {
        node.prev = new_node;
    }
    if head == current {
        (new_node, new_node)
    } else {
        (head, new_node)
    }
}

fn insert_after(
    arena: &mut NodeArena,
    head: Option<u32>,
    current: Option<u32>,
    new_node: Option<u32>,
) -> (u32, u32) {
    let Some(new_node) = new_node else {
        return (head.unwrap_or(0), 0);
    };
    let Some(head) = head else {
        if let Some(node) = arena.get_mut(new_node) {
            node.prev = 0;
            node.next = 0;
        }
        return (new_node, new_node);
    };
    let current = current.or_else(|| arena.tail(head)).unwrap_or(head);
    let next = arena.get(current).map_or(0, |node| node.next);
    if let Some(node) = arena.get_mut(new_node) {
        node.prev = current;
        node.next = next;
    }
    if let Some(previous) = arena.get_mut(current) {
        previous.next = new_node;
    }
    if next != 0 {
        if let Some(following) = arena.get_mut(next) {
            following.prev = new_node;
        }
    }
    (head, new_node)
}

#[derive(Clone, Copy)]
enum TraverseKind {
    All,
    Type(i32),
    Char,
    Glyph,
    List,
}

fn find_next(arena: &NodeArena, start: u32, kind: TraverseKind) -> Option<u32> {
    let mut current = start;
    let mut seen = BTreeSet::new();
    while current != 0 && seen.insert(current) {
        let node = arena.get(current)?;
        let matches = match kind {
            TraverseKind::All => true,
            TraverseKind::Type(filter) => node.node_type == filter,
            TraverseKind::Char => {
                node.node_type == 29
                    && !node.protected_glyph
                    && matches!(
                        node.subtype,
                        1
                    )
            }
            TraverseKind::Glyph => node.node_type == 29 || node.node_type == 7,
            TraverseKind::List => matches!(node.node_type, 0 | 1),
        };
        if matches {
            return Some(current);
        }
        current = node.next;
    }
    None
}

fn node_out<'gc>(ctx: Context<'gc>, state: &Rc<NodeState>, id: u32, direct: bool) -> Value<'gc> {
    if direct {
        Value::Integer(i64::from(id))
    } else {
        node_value(ctx, state, id)
    }
}

fn make_traverse_callback<'gc>(
    ctx: Context<'gc>,
    state: &Rc<NodeState>,
    kind: TraverseKind,
    direct: bool,
) -> Callback<'gc> {
    Callback::from_fn(&ctx, {
        let state = Rc::clone(state);
        move |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let head = args
                .first()
                .copied()
                .and_then(|value| node_id_arg(&state.arena.borrow(), value));
            let iterator_state = Rc::clone(&state);
            let iterator = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                let iter_args = args_of(&mut stack);
                let state_value = iter_args.first().copied().unwrap_or(Value::Nil);
                let control = iter_args.get(1).copied().unwrap_or(Value::Nil);
                let start = node_id_arg(&iterator_state.arena.borrow(), state_value);
                let current = if matches!(control, Value::Nil) {
                    start.unwrap_or(0)
                } else {
                    node_id_arg(&iterator_state.arena.borrow(), control)
                        .map_or(0, |id| node_next(&iterator_state.arena.borrow(), id))
                };
                let found = find_next(&iterator_state.arena.borrow(), current, kind);
                match found {
                    Some(id) => {
                        stack.push_back(node_out(ctx, &iterator_state, id, direct));
                        let arena = iterator_state.arena.borrow();
                        let data = arena.get(id).expect("found node exists");
                        match kind {
                            TraverseKind::All => {
                                stack.push_back(Value::Integer(i64::from(data.node_type)));
                                stack.push_back(Value::Integer(i64::from(data.subtype)));
                            }
                            TraverseKind::Type(_) => {
                                stack.push_back(Value::Integer(i64::from(data.subtype)));
                            }
                            TraverseKind::Char | TraverseKind::Glyph => {
                                let char = data
                                    .fields
                                    .get("char")
                                    .and_then(|value| match value {
                                        NodeFieldValue::Int(value) => Some(*value),
                                        _ => None,
                                    })
                                    .unwrap_or(0);
                                let font = data
                                    .fields
                                    .get("font")
                                    .and_then(|value| match value {
                                        NodeFieldValue::Int(value) => Some(*value),
                                        _ => None,
                                    })
                                    .unwrap_or(0);
                                stack.push_back(Value::Integer(char));
                                stack.push_back(Value::Integer(font));
                            }
                            TraverseKind::List => {
                                stack.push_back(Value::Integer(i64::from(data.node_type)));
                                stack.push_back(Value::Integer(i64::from(data.subtype)));
                                let list_head = data
                                    .fields
                                    .get("head")
                                    .and_then(|value| match value {
                                        NodeFieldValue::NodeList(head) => Some(*head),
                                        _ => None,
                                    })
                                    .unwrap_or(0);
                                stack.push_back(node_out(
                                    ctx,
                                    &iterator_state,
                                    list_head,
                                    direct,
                                ));
                            }
                        }
                    }
                    None => {
                        stack.push_back(Value::Nil);
                    }
                }
                Ok(CallbackReturn::Return)
            });
            if let Some(head) = head {
                stack.push_back(iterator.into_value(ctx));
                stack.push_back(node_out(ctx, &state, head, direct));
                stack.push_back(Value::Nil);
            } else {
                stack.push_back(iterator.into_value(ctx));
            }
            Ok(CallbackReturn::Return)
        }
    })
}

fn traverse_begin<'gc>(
    ctx: Context<'gc>,
    state: &Rc<NodeState>,
    stack: &mut piccolo::Stack<'gc, '_>,
    head: Option<u32>,
    kind: TraverseKind,
    direct: bool,
) {
    let iterator_state = Rc::clone(state);
    let iterator = Callback::from_fn(&ctx, move |ctx, _, mut stack| {
        let iter_args = args_of(&mut stack);
        let state_value = iter_args.first().copied().unwrap_or(Value::Nil);
        let control = iter_args.get(1).copied().unwrap_or(Value::Nil);
        let start = node_id_arg(&iterator_state.arena.borrow(), state_value);
        let current = if matches!(control, Value::Nil) {
            start.unwrap_or(0)
        } else {
            node_id_arg(&iterator_state.arena.borrow(), control)
                .map_or(0, |id| node_next(&iterator_state.arena.borrow(), id))
        };
        let found = find_next(&iterator_state.arena.borrow(), current, kind);
        if let Some(id) = found {
            stack.push_back(node_out(ctx, &iterator_state, id, direct));
            let arena = iterator_state.arena.borrow();
            let data = arena.get(id).expect("found node exists");
            match kind {
                TraverseKind::All => {
                    stack.push_back(Value::Integer(i64::from(data.node_type)));
                    stack.push_back(Value::Integer(i64::from(data.subtype)));
                }
                TraverseKind::Type(_) => {
                    stack.push_back(Value::Integer(i64::from(data.subtype)));
                }
                TraverseKind::Char | TraverseKind::Glyph => {
                    let char = data
                        .fields
                        .get("char")
                        .and_then(|value| match value {
                            NodeFieldValue::Int(value) => Some(*value),
                            _ => None,
                        })
                        .unwrap_or(0);
                    let font = data
                        .fields
                        .get("font")
                        .and_then(|value| match value {
                            NodeFieldValue::Int(value) => Some(*value),
                            _ => None,
                        })
                        .unwrap_or(0);
                    stack.push_back(Value::Integer(char));
                    stack.push_back(Value::Integer(font));
                }
                TraverseKind::List => {
                    stack.push_back(Value::Integer(i64::from(data.node_type)));
                    stack.push_back(Value::Integer(i64::from(data.subtype)));
                    let list_head = data
                        .fields
                        .get("head")
                        .and_then(|value| match value {
                            NodeFieldValue::NodeList(head) => Some(*head),
                            _ => None,
                        })
                        .unwrap_or(0);
                    stack.push_back(node_out(ctx, &iterator_state, list_head, direct));
                }
            }
        } else {
            stack.push_back(Value::Nil);
        }
        Ok(CallbackReturn::Return)
    });
    if let Some(head) = head {
        stack.push_back(iterator.into_value(ctx));
        stack.push_back(node_out(ctx, state, head, direct));
        stack.push_back(Value::Nil);
    } else {
        stack.push_back(iterator.into_value(ctx));
    }
}

fn install_traverse_apis<'gc>(
    ctx: Context<'gc>,
    table: Table<'gc>,
    state: &Rc<NodeState>,
    direct: bool,
) {
    table.set_field(
        ctx,
        "traverse",
        make_traverse_callback(ctx, state, TraverseKind::All, direct),
    );
    table.set_field(
        ctx,
        "traverse_id",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let filter = args.first().copied().and_then(value_to_i64);
                let head = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let kind = TraverseKind::Type(
                    filter
                        .and_then(|value| i32::try_from(value).ok())
                        .unwrap_or(-1),
                );
                traverse_begin(ctx, &state, &mut stack, head, kind, direct);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    for (name, kind) in [
        ("traverse_char", TraverseKind::Char),
        ("traverse_glyph", TraverseKind::Glyph),
        ("traverse_list", TraverseKind::List),
    ] {
        table.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, {
                let state = Rc::clone(state);
                move |ctx, _, mut stack| {
                    let args = args_of(&mut stack);
                    let head = args
                        .first()
                        .copied()
                        .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                    traverse_begin(ctx, &state, &mut stack, head, kind, direct);
                    Ok(CallbackReturn::Return)
                }
            }),
        );
    }
}

fn collect_node_snapshots(
    arena: &NodeArena,
    args: &[Value<'_>],
    direct: bool,
) -> Result<Vec<NodeSnapshot>, String> {
    let mut snapshots = Vec::new();
    for value in args {
        if matches!(value, Value::Nil) {
            continue;
        }
        match node_id_arg(arena, *value) {
            Some(id) => snapshots.extend(arena.snapshots(id)),
            None if direct => return Err("node id expected".to_string()),
            None => return Err("node expected".to_string()),
        }
    }
    Ok(snapshots)
}

fn write_nodes<'gc>(
    ctx: Context<'gc>,
    state: &Rc<NodeState>,
    args: &[Value<'gc>],
    direct: bool,
) -> Result<CallbackReturn<'gc>, LuaError<'gc>> {
    let snapshots = {
        let arena = state.arena.borrow();
        collect_node_snapshots(&arena, args, direct).map_err(|message| lua_error(ctx, message))?
    };
    if snapshots.is_empty() {
        return Ok(CallbackReturn::Return);
    }
    state
        .host
        .borrow_mut()
        .node_write(&snapshots)
        .map_err(|message| lua_error(ctx, message))?;
    state
        .ops
        .borrow_mut()
        .push(NodeOp::Write { nodes: snapshots });
    Ok(CallbackReturn::Return)
}

fn pack_callback<'gc>(
    ctx: Context<'gc>,
    state: &Rc<NodeState>,
    stack: &mut piccolo::Stack<'gc, '_>,
    vertical: bool,
    direct: bool,
) -> Result<CallbackReturn<'gc>, LuaError<'gc>> {
    let args = args_of(stack);
    let head = args
        .first()
        .copied()
        .and_then(|value| node_id_arg(&state.arena.borrow(), value))
        .unwrap_or(0);
    let spec = NodePackSpec {
        width: args.get(1).copied().and_then(value_to_i64),
        height: args.get(2).copied().and_then(value_to_i64),
        depth: args.get(3).copied().and_then(value_to_i64),
        direction: args.get(4).copied().and_then(value_to_i64),
        attr: args
            .get(5)
            .copied()
            .and_then(value_to_i64)
            .and_then(|number| u32::try_from(number).ok()),
        subtype: args.get(6).copied().and_then(value_to_i64),
        exact: matches!(args.get(7).copied(), Some(Value::Boolean(true))),
    };
    let result = if vertical {
        state.host.borrow_mut().node_vpack(head, &spec)
    } else {
        state.host.borrow_mut().node_hpack(head, &spec)
    };
    match result {
        Ok(head) => stack.push_back(node_out(ctx, state, head, direct)),
        Err(message) => return Err(lua_error(ctx, message)),
    }
    Ok(CallbackReturn::Return)
}

fn add_direct_apis<'gc>(
    ctx: Context<'gc>,
    direct: &Table<'gc>,
    state: &Rc<NodeState>,
    node_table: &Table<'gc>,
) {
    direct.set_field(
        ctx,
        "new",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let (node_type, subtype) =
                    new_node_args(&args).map_err(|message| lua_error(ctx, message))?;
                let id = state
                    .arena
                    .borrow_mut()
                    .create(node_type, subtype)
                    .map_err(|message| lua_error(ctx, message))?;
                stack.replace(ctx, i64::from(id));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    for name in ["type", "types", "fields", "subtypes", "values"] {
        let value = node_table.get_value(ctx, name);
        if !matches!(value, Value::Nil) {
            direct.set_field(ctx, name, value);
        }
    }
    install_convenience_accessors(ctx, *direct, state, true);
    install_whd(ctx, *direct, state, true);
    install_glue_apis(ctx, *direct, state, true);

    direct.set_field(
        ctx,
        "getid",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let value = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .and_then(|id| {
                        state
                            .arena
                            .borrow()
                            .get(id)
                            .map(|node| i64::from(node.node_type))
                    });
                stack.push_back(match value {
                    Some(value) => Value::Integer(value),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "getsubtype",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let value = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .and_then(|id| {
                        state
                            .arena
                            .borrow()
                            .get(id)
                            .map(|node| i64::from(node.subtype))
                    });
                stack.push_back(match value {
                    Some(value) => Value::Integer(value),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "is_node",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let yes = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .is_some();
                stack.replace(ctx, yes);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "getnext",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let next = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .map_or(0, |id| node_next(&state.arena.borrow(), id));
                stack.replace(ctx, i64::from(next));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "getprev",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let prev = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .map_or(0, |id| node_prev(&state.arena.borrow(), id));
                stack.replace(ctx, i64::from(prev));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "getboth",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let (prev, next) = id.map_or((0, 0), |id| {
                    let arena = state.arena.borrow();
                    (node_prev(&arena, id), node_next(&arena, id))
                });
                stack.replace(ctx, i64::from(prev));
                stack.push_back(Value::Integer(i64::from(next)));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    for (name, field) in [("setnext", "next"), ("setprev", "prev")] {
        direct.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, {
                let state = Rc::clone(state);
                move |ctx, _, mut stack| {
                    let args = args_of(&mut stack);
                    let id = args
                        .first()
                        .copied()
                        .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                    if let Some(id) = id {
                        let target = args.get(1).copied().unwrap_or(Value::Nil);
                        write_field_mode(
                            &mut state.arena.borrow_mut(),
                            id,
                            field,
                            target,
                            true,
                        )
                        .map_err(|message| lua_error(ctx, message))?;
                    }
                    Ok(CallbackReturn::Return)
                }
            }),
        );
    }
    direct.set_field(
        ctx,
        "setboth",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                if let Some(id) = id {
                    let prev = args.get(1).copied().unwrap_or(Value::Nil);
                    let next = args.get(2).copied().unwrap_or(Value::Nil);
                    write_field_mode(
                        &mut state.arena.borrow_mut(),
                        id,
                        "prev",
                        prev,
                        true,
                    )
                    .map_err(|message| lua_error(ctx, message))?;
                    write_field_mode(
                        &mut state.arena.borrow_mut(),
                        id,
                        "next",
                        next,
                        true,
                    )
                    .map_err(|message| lua_error(ctx, message))?;
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "free",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let next = id.and_then(|id| {
                    let mut arena = state.arena.borrow_mut();
                    let next = arena.get(id).map_or(0, |node| node.next);
                    arena.remove(id);
                    (next != 0).then_some(next)
                });
                stack.push_back(match next {
                    Some(next) => Value::Integer(i64::from(next)),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "copy",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let copy = id.and_then(|id| {
                    let mut memo = BTreeMap::new();
                    state.arena.borrow_mut().clone_single(id, &mut memo)
                });
                stack.push_back(match copy {
                    Some(id) => Value::Integer(i64::from(id)),
                    None => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "copy_list",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let stop = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let copy = head.and_then(|head| {
                    let mut memo = BTreeMap::new();
                    state
                        .arena
                        .borrow_mut()
                        .clone_chain(head, stop, &mut memo)
                });
                stack.push_back(match copy {
                    Some(id) if id != 0 => Value::Integer(i64::from(id)),
                    _ => Value::Nil,
                });
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "flush_node",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if let Some(id) = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                {
                    state.arena.borrow_mut().remove(id);
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "flush_list",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                if let Some(id) = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                {
                    state.arena.borrow_mut().free_chain(id);
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "tail",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let tail = head
                    .and_then(|head| state.arena.borrow().tail(head))
                    .unwrap_or(0);
                stack.replace(ctx, i64::from(tail));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "slide",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let tail = head
                    .and_then(|head| state.arena.borrow().tail(head))
                    .unwrap_or(0);
                stack.replace(ctx, i64::from(tail));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "length",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let stop = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let count = count_list(&state.arena.borrow(), head, stop, None);
                stack.replace(ctx, count);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "count",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let filter = args.first().copied().and_then(value_to_i64);
                let head = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let stop = args
                    .get(2)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let filter = filter.and_then(|number| i32::try_from(number).ok());
                let count = count_list(&state.arena.borrow(), head, stop, filter);
                stack.replace(ctx, count);
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "tostring",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let text = args
                .first()
                .copied()
                .and_then(value_to_i64)
                .map_or("<node nil>".to_string(), |id| format!("<node {id}>"));
            stack.replace(ctx, text);
            Ok(CallbackReturn::Return)
        }),
    );
    direct.set_field(
        ctx,
        "tonode",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let id = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                stack.replace(ctx, node_value(ctx, &state, id));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "todirect",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            let id = args
                .first()
                .copied()
                .and_then(node_ref_of)
                .unwrap_or(0);
            stack.replace(ctx, i64::from(id));
            Ok(CallbackReturn::Return)
        }),
    );
    install_traverse_apis(ctx, *direct, state, true);
    for (name, kind) in [
        ("first_glyph", TraverseKind::Char),
        ("has_glyph", TraverseKind::Glyph),
    ] {
        direct.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, {
                let state = Rc::clone(state);
                move |ctx, _, mut stack| {
                    let args = args_of(&mut stack);
                    let head = args
                        .first()
                        .copied()
                        .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                        .unwrap_or(0);
                    let found =
                        find_next(&state.arena.borrow(), head, kind).unwrap_or(0);
                    stack.push_back(node_out(ctx, &state, found, true));
                    Ok(CallbackReturn::Return)
                }
            }),
        );
    }
    for name in [
        "get_attribute",
        "set_attribute",
        "unset_attribute",
        "has_attribute",
        "find_attribute",
        "protect_glyph",
        "protect_glyphs",
        "unprotect_glyph",
        "unprotect_glyphs",
        "is_zero_glue",
        "uses_font",
        "is_char",
        "is_glyph",
    ] {
        let value = node_table.get_value(ctx, name);
        if !matches!(value, Value::Nil) {
            direct.set_field(ctx, name, value);
        }
    }
    direct.set_field(
        ctx,
        "remove",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let current = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let (new_head, next) =
                    remove_from_list(&mut state.arena.borrow_mut(), head, current);
                stack.push_back(Value::Integer(i64::from(new_head)));
                stack.push_back(Value::Integer(i64::from(next)));
                Ok(CallbackReturn::Return)
            }
        }),
    );
    for (name, before) in [("insert_before", true), ("insert_after", false)] {
        direct.set_field(
            ctx,
            name,
            Callback::from_fn(&ctx, {
                let state = Rc::clone(state);
                move |ctx, _, mut stack| {
                    let args = args_of(&mut stack);
                    let head = args
                        .first()
                        .copied()
                        .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                    let current = args
                        .get(1)
                        .copied()
                        .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                    let new_node = args
                        .get(2)
                        .copied()
                        .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                    let (returned_head, inserted) = if before {
                        insert_before(
                            &mut state.arena.borrow_mut(),
                            head,
                            current,
                            new_node,
                        )
                    } else {
                        insert_after(
                            &mut state.arena.borrow_mut(),
                            head,
                            current,
                            new_node,
                        )
                    };
                    stack.push_back(Value::Integer(i64::from(returned_head)));
                    stack.push_back(Value::Integer(i64::from(inserted)));
                    Ok(CallbackReturn::Return)
                }
            }),
        );
    }
    direct.set_field(
        ctx,
        "write",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                write_nodes(ctx, &state, &args, true)
            }
        }),
    );
    direct.set_field(
        ctx,
        "hpack",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| pack_callback(ctx, &state, &mut stack, false, true)
        }),
    );
    direct.set_field(
        ctx,
        "vpack",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| pack_callback(ctx, &state, &mut stack, true, true)
        }),
    );
    direct.set_field(
        ctx,
        "kerning",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let result = state.host.borrow_mut().node_kerning(head);
                match result {
                    Ok(head) => stack.push_back(node_out(ctx, &state, head, true)),
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "ligaturing",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let result = state.host.borrow_mut().node_ligaturing(head);
                match result {
                    Ok(head) => stack.push_back(node_out(ctx, &state, head, true)),
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "hyphenating",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let tail = args
                    .get(1)
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value));
                let result = state.host.borrow_mut().node_hyphenating(head, tail);
                match result {
                    Ok((head, tail)) => {
                        stack.push_back(node_out(ctx, &state, head.unwrap_or(0), true));
                        stack.push_back(node_out(ctx, &state, tail.unwrap_or(0), true));
                    }
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "mlist_to_hlist",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let args = args_of(&mut stack);
                let head = args
                    .first()
                    .copied()
                    .and_then(|value| node_id_arg(&state.arena.borrow(), value))
                    .unwrap_or(0);
                let style = args
                    .get(1)
                    .copied()
                    .and_then(value_to_string)
                    .unwrap_or_else(|| "text".to_string());
                let penalties = matches!(args.get(2).copied(), Some(Value::Boolean(true)));
                let result = state
                    .host
                    .borrow_mut()
                    .node_mlist_to_hlist(head, &style, penalties);
                match result {
                    Ok(head) => stack.push_back(node_out(ctx, &state, head, true)),
                    Err(message) => return Err(lua_error(ctx, message)),
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );
    direct.set_field(
        ctx,
        "current_attr",
        Callback::from_fn(&ctx, {
            let state = Rc::clone(state);
            move |ctx, _, mut stack| {
                let attributes = {
                    let mut host = state.host.borrow_mut();
                    host.node_current_attributes()
                        .map_err(|message| lua_error(ctx, message))?
                };
                if attributes.is_empty() {
                    stack.push_back(Value::Nil);
                } else {
                    let id = state
                        .arena
                        .borrow_mut()
                        .create(40, 0)
                        .map_err(|message| lua_error(ctx, message))?;
                    if let Some(node) = state.arena.borrow_mut().get_mut(id) {
                        for (key, value) in attributes {
                            node.attributes.insert(key, value);
                        }
                    }
                    stack.push_back(node_out(ctx, &state, id, true));
                }
                Ok(CallbackReturn::Return)
            }
        }),
    );

    for name in [
        "dimensions",
        "rangedimensions",
        "last_node",
        "end_of_math",
        "family_font",
        "is_zero_glue",
        "effective_glue",
        "setglue",
        "getglue",
        "getproperty",
        "setproperty",
        "set_properties_mode",
        "flush_properties_table",
        "get_properties_table",
        "check_discretionary",
        "check_discretionaries",
        "flatten_discretionaries",
        "prepend_prevdepth",
        "make_extensible",
        "fix_node_lists",
    ] {
        if matches!(direct.get_value(ctx, name), Value::Nil) {
            direct.set_field(
                ctx,
                name,
                Callback::from_fn(&ctx, move |ctx, _, _| {
                    Err(lua_error(
                        ctx,
                        format!(
                            "prelum-lua: node.direct.{name} requires a host hook (none installed)"
                        ),
                    ))
                }),
            );
        }
    }
}

/// Expose the pure `node.copy_list` callback used by the TEX_LIBRARY wrapper.
pub(crate) fn copy_list_callback<'gc>(
    ctx: Context<'gc>,
    state: &Rc<NodeState>,
) -> Callback<'gc> {
    Callback::from_fn(&ctx, {
        let state = Rc::clone(state);
        move |ctx, _, mut stack| {
            let args = args_of(&mut stack);
            // This is the userdata-only path behind `node.copy_list`; integer
            // handles are the interpreter's box-handle path and must fall
            // through to TEX_LIBRARY's box_copy.
            let head = args.first().copied().and_then(node_ref_of);
            let stop = args.get(1).copied().and_then(node_ref_of).unwrap_or(0);
            let copy = head.and_then(|head| {
                let mut memo = BTreeMap::new();
                state.arena.borrow_mut().clone_chain(head, stop, &mut memo)
            });
            stack.push_back(match copy {
                Some(id) => node_value(ctx, &state, id),
                None => Value::Nil,
            });
            Ok(CallbackReturn::Return)
        }
    })
}
