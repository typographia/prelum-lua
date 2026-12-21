//! The interpreter itself: `piccolo`, a stackless Lua VM in pure Rust.

use core::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Closure, Executor, IntoValue, Lua as State, String as LuaString,
    Value,
};

use crate::{BoxMove, Chunk, ChunkDestination, Error, Input, Output};

/// The functions a chunk expects to find in `tex`.
///
/// They are written in Lua rather than built one by one in Rust so that the
/// arguments go through `tostring`, which is what LuaTeX does: a table with a
/// `__tostring` prints itself, and a number prints the way Lua prints it.
///
/// `tex.print` puts a newline after each argument and `tex.sprint` puts
/// nothing between them, which is the one difference between them in a
/// document (`tex.write` is `sprint` without expansion, and this engine
/// reads the bytes the same way either way).
const TEX_LIBRARY: &str = r#"
local sink, enable, find, find_file, box_read, box_copy, box_write, box_clear, loadfile, read_file, toks_read, toks_write = ...
__prelum_sink = nil
tex = tex or {}
-- One chunk per call, so the order the chunk wrote in is the order TeX
-- reads.  `print` ends each argument with a line, `sprint` puts nothing
-- between them, and `write` writes other characters (`tex.write`).
local function emit(value, other, to_transcript)
  sink(tostring(value), other and true or false, to_transcript and true or false)
end
-- `tex.enableprimitives(prefix, list)` defines \<prefix><primitive>; the
-- names go back to the engine, which owns the eqtb.
function tex.enableprimitives(prefix, names)
  if type(names) == 'string' then
    enable(prefix, names)
  else
    for i = 1, #names do
      enable(prefix, names[i])
    end
  end
end
function tex.print(...)
  local parts = {}
  for i = 1, select('#', ...) do
    parts[#parts + 1] = tostring((select(i, ...)))
    parts[#parts + 1] = "\n"
  end
  emit(table.concat(parts), false, false)
end
function tex.sprint(...)
  local parts = {}
  for i = 1, select('#', ...) do
    parts[#parts + 1] = tostring((select(i, ...)))
  end
  emit(table.concat(parts), false, false)
end
function tex.write(...)
  local parts = {}
  for i = 1, select('#', ...) do
    parts[#parts + 1] = tostring((select(i, ...)))
  end
  emit(table.concat(parts), true, false)
end
-- `tex.box[n]` is a box register.  The eqtb is the engine's, so a chunk is
-- handed an opaque handle and the move is reported: pgf's graph drawing
-- copies a node's box out, keeps it in a Lua table, and puts it back later.
local next_handle = 0
tex.box = setmetatable({}, {
  __index = function(_, register)
    next_handle = next_handle + 1
    box_read(register, next_handle)
    return next_handle
  end,
  __newindex = function(_, register, handle)
    if handle == nil then
      box_clear(register)
    else
      box_write(register, handle)
    end
  end,
})
-- `tex.toks[n]` reads a token register as text and writes one as a request:
-- the read is a snapshot the engine took before the chunk, the write an
-- assignment the engine makes after it, with the catcodes in force.
tex.toks = setmetatable({}, {
  __index = function(_, register) return toks_read(register) end,
  __newindex = function(_, register, text) toks_write(register, tostring(text)) end,
})
-- `tex.getbox`/`tex.setbox` are the same register protocol by another name:
-- luatexbase and pgf call them on top of `tex.box[n]`.
function tex.getbox(register)
  return tex.box[register]
end
function tex.setbox(register, handle)
  tex.box[register] = handle
end
-- The one node operation pgf's binding needs: a handle for a copy.  A real
-- node list is not what this engine has, but a copy is a copy.
node = node or {}
function node.copy_list(handle)
  if handle == nil then return nil end
  next_handle = next_handle + 1
  box_copy(handle, next_handle)
  return next_handle
end
-- pgf's Lua half asks the trees for a module by path, the way
-- `kpse.find_file` does.
kpse = {
  find_file = function(name, kind) return find_file(name, kind) end,
  lookup = function(name, kind) return find_file(name, kind) end,
}
-- `tex.init_rand` seeds LuaTeX's random generator; pgf.gd calls it before
-- a layout so that a graph comes out the same way twice, and draws from
-- `tex.uniform_rand` rather than Lua's generator so that a graph comes out
-- the same way on every platform.
function tex.init_rand(seed)
  math.randomseed(seed or 0)
end
function tex.uniform_rand(n)
  if not n or n <= 0 then return 0 end
  return math.random(0, math.floor(n) - 1)
end
-- `tex.extraprimitives` is how luatexbase learns which names to alias.
-- Nothing here needs an alias -- the primitives a format uses are defined
-- by name -- so the list is empty and honest.
function tex.extraprimitives(...)
  return {}
end
-- LuaTeX's log and terminal writer.  What it writes is not part of the
-- page, so it goes to the transcript: the log and the terminal, never the
-- input.  `setescape` stays a no-op.
local function transcript(parts)
  emit(table.concat(parts), false, true)
end
-- `texio.write([target,] ...)`: LuaTeX takes an optional first argument,
-- `"log"`, `"term"` or `"none"`.  This engine writes one transcript that is
-- both the log and the terminal, so `log` and `term` are the same stream and
-- `none` writes nothing; the argument is read rather than ignored, because a
-- chunk that says `none` must not appear in the log.
local function texio_emit(newline, ...)
  local first = select(1, ...)
  local target = nil
  local from = 1
  if first == "log" or first == "term" or first == "none" then
    target = first
    from = 2
  end
  if target == "none" then return end
  local parts = {}
  for i = from, select('#', ...) do
    parts[#parts + 1] = tostring((select(i, ...)))
  end
  if newline then parts[#parts + 1] = "\n" end
  transcript(parts)
end
texio = {
  write = function(...) texio_emit(false, ...) end,
  write_nl = function(...) texio_emit(true, ...) end,
  setescape = function() end,
}
-- Lua's `print`: the arguments separated by a tab, ended by a line.  It
-- writes the transcript, the way it does in a LuaTeX run.
print = function(...)
  local parts = {}
  for i = 1, select('#', ...) do
    parts[#parts + 1] = tostring((select(i, ...)))
  end
  emit(table.concat(parts, "\t") .. "\n", false, true)
end
-- `io.write` and `io.write_nl` are the transcript too.
io = {
  write = function(...)
    local parts = {}
    for i = 1, select('#', ...) do
      parts[#parts + 1] = tostring((select(i, ...)))
    end
    transcript(parts)
  end,
  write_nl = function(...)
    local parts = {}
    for i = 1, select('#', ...) do
      parts[#parts + 1] = tostring((select(i, ...)))
    end
    parts[#parts + 1] = "\n"
    transcript(parts)
  end,
}
-- A file a chunk opens is a *read* through the host's index of the trees
-- (the same roots `require` searches), never the machine's filesystem: a
-- name outside those roots is not found.  `io.read` has no terminal to read,
-- so it says so.
local function file_from(name, data)
  local position = 1
  local file = {}
  local function take(count)
    if position > #data then return nil end
    local chunk = data:sub(position, position + count - 1)
    position = position + #chunk
    return chunk
  end
  local function next_line()
    if position > #data then return nil end
    local at = data:find("\n", position, true)
    if at == nil then
      local text = data:sub(position)
      position = #data + 1
      return text
    end
    local text = data:sub(position, at - 1)
    position = at + 1
    return text
  end
  function file.read(self, what)
    if what == nil or what == "*l" or what == "l" then return next_line() end
    if what == "*a" or what == "a" then
      local rest = data:sub(position)
      position = #data + 1
      return rest
    end
    if type(what) == "number" then return take(what) end
    error("io.read: unsupported format '" .. tostring(what) .. "'", 2)
  end
  function file.lines(self)
    return function() return next_line() end
  end
  function file.close(self) return true end
  function file.seek(self) return position end
  file.name = name
  return file
end
io.open = function(name, mode)
  if mode ~= nil and mode ~= "r" and mode ~= "rb" then
    return nil, tostring(name) .. ": this engine opens files read-only"
  end
  local data = read_file(tostring(name))
  if data == nil then
    return nil, tostring(name) .. ": No such file or directory"
  end
  return file_from(tostring(name), data)
end
io.lines = function(name)
  local file, message = io.open(name, "r")
  if file == nil then error(message, 2) end
  return file:lines()
end
io.read = function()
  error("io.read reads the terminal, which a TeX run does not have", 2)
end
-- `piccolo` ships no `string.gsub`, and its replacement may be a function or
-- a table, which a callback cannot call (it would have to re-enter the
-- interpreter).  Built on `string.find` here, with the reference semantics:
-- `%0` is the whole match, `%n` a capture, a nil or false replacement keeps
-- the match, and the return is `(string, count)`.
local sfind, ssub, sconcat, spack, sunpack = string.find, string.sub, table.concat, table.pack, table.unpack
local function expand(news, s, a, b, found)
  return (string.gsub(news, '%%(.)', function(escape)
    if escape == '%' then return '%' end
    if escape == '0' then return ssub(s, a, b) end
    local index = tonumber(escape)
    if index == nil or index < 1 or index > found.n - 2 then
      error("invalid use of '%' in replacement string", 0)
    end
    return found[index + 2]
  end))
end
function string.gsub(s, p, repl, n)
  if type(s) ~= 'string' then s = tostring(s) end
  if type(p) ~= 'string' then p = tostring(p) end
  local kind = type(repl)
  if kind ~= 'string' and kind ~= 'number' and kind ~= 'function' and kind ~= 'table' then
    error("bad argument #3 to 'gsub' (string/function/table expected, got " .. tostring(repl) .. ")", 0)
  end
  n = n or math.huge
  local anchored = ssub(p, 1, 1) == '^'
  if anchored then p = ssub(p, 2) end
  local out, count, pos, last = {}, 0, 1, nil
  local changed = false
  while count < n do
    local found = spack(sfind(s, p, pos))
    local a, b = found[1], found[2]
    local after = a and b + 1
    if a and after ~= last then
      count = count + 1
      changed = true
      local value
      if kind == 'function' then
        if found.n == 2 then
          value = repl(ssub(s, a, b))
        else
          value = repl(sunpack(found, 3, found.n))
        end
      elseif kind == 'table' then
        local key = found[3]
        if key == nil then key = ssub(s, a, b) end
        value = repl[key]
      else
        value = expand(tostring(repl), s, a, b, found)
      end
      if value == nil or value == false then
        value = ssub(s, a, b)
      elseif type(value) == 'number' then
        value = tostring(value)
      elseif type(value) ~= 'string' then
        error("invalid replacement value (a " .. type(value) .. ")", 0)
      end
      if a > pos then out[#out + 1] = ssub(s, pos, a - 1) end
      out[#out + 1] = value
      pos, last = after, after
    else
      if pos > #s then break end
      out[#out + 1] = ssub(s, pos, pos)
      pos = pos + 1
    end
    if anchored then break end
  end
  if not changed then return s, count end
  out[#out + 1] = ssub(s, pos)
  return sconcat(out), count
end
-- `loadfile` is a host callback (reading and compiling are the host's),
-- and is a global the way LuaTeX's own is.  `dofile` is `loadfile` then a
-- call, which is all it is in Lua.
_ENV.loadfile = loadfile
function dofile(name)
  local chunk, message = loadfile(name)
  if chunk == nil then error(message, 2) end
  return chunk()
end
-- `piccolo` ships no `package` library, so the module system is here:
-- `require` is the standard search over `package.searchers`, and the
-- searcher below asks the host's index of the TeX trees, which is how
-- `require "pgf.gd.layered"` works in a LuaTeX run at all.
package = { loaded = {}, preload = {}, searchers = {} }
local searchers = package.searchers
searchers[1] = function(name)
  local loader = package.preload[name]
  if loader == nil then
    return "\n\tno field package.preload['" .. name .. "']"
  end
  return loader
end
searchers[2] = function(name)
  local path = find(name)
  if not path then
    return "\n\tno module '" .. name .. "' in the TeX trees"
  end
  local chunk, err = loadfile(path)
  if not chunk then
    return "\n\t" .. err
  end
  return chunk, path
end
function require(name)
  local loaded = package.loaded[name]
  if loaded ~= nil then
    return loaded
  end
  local messages = {}
  for i = 1, #searchers do
    local loader, extra = searchers[i](name)
    if type(loader) == "function" then
      local result = loader(name, extra)
      if result == nil then
        result = true
      end
      package.loaded[name] = result
      return result
    end
    messages[#messages + 1] = tostring(loader)
  end
  error("module '" .. name .. "' not found:" .. table.concat(messages), 0)
end
"#;

/// Every file under `roots`, by its path inside the root.
///
/// The map is what `require` searches for modules and what `io.open`/`\input`
/// style reads resolve against: a chunk can only see the files a run was
/// given, which is the sandbox rule of ARCH-TODO §4.
fn index(roots: &[PathBuf]) -> HashMap<String, PathBuf> {
    let mut modules = HashMap::new();
    for root in roots {
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if let Ok(name) = path.strip_prefix(root) {
                    let name = name.to_string_lossy().replace('\\', "/");
                    if path.extension().is_some_and(|extension| extension == "lua") {
                        // TeX Live keeps a tree's Lua modules under a `lua/`
                        // directory, and LuaTeX finds them by module name
                        // alone: `pgf/gd/interface.lua` is
                        // `graphdrawing/lua/pgf/gd/interface.lua` in the tree.
                        if let Some((_, tail)) = name.rsplit_once("lua/") {
                            modules.entry(tail.to_string()).or_insert_with(|| path.clone());
                        }
                    }
                    modules.entry(name).or_insert(path);
                }
            }
        }
    }
    modules
}

pub struct Lua {
    /// The interpreter.  `piccolo` needs `&mut` to run a chunk and `run`
    /// takes `&self`, so the state is borrowed out.
    state: RefCell<State>,
    /// What the chunk wrote, in the order it wrote it.  Shared with the
    /// `sink` callback the library calls.
    out: Rc<RefCell<Vec<Chunk>>>,
    /// The primitives `tex.enableprimitives` asked for.
    defined: Rc<RefCell<Vec<(String, String)>>>,
    /// The box moves the chunk asked for, in order.
    moved: Rc<RefCell<Vec<BoxMove>>>,
    /// The token registers the chunk set, in order, as requests.
    toks_out: Rc<RefCell<Vec<(u16, String)>>>,
    /// The token registers the engine handed over, by number.
    toks_in: Rc<RefCell<Vec<(u16, String)>>>,
    /// The machine facts a previous run recorded, by name.
    reads_in: Rc<RefCell<Vec<(String, Option<String>)>>>,
    /// The machine facts this run read, in order.
    reads_out: Rc<RefCell<Vec<(String, Option<String>)>>>,
}

impl Default for Lua {
    fn default() -> Lua {
        Lua::new()
    }
}

impl Lua {
    /// A fresh interpreter, with `tex` bound and no module roots.
    #[must_use]
    pub fn new() -> Lua {
        Lua::with_roots(&[])
    }

    /// A fresh interpreter that can `require` a module from `roots`.
    ///
    /// The roots are walked once, and every `.lua` under them is indexed by
    /// its path inside the root; `require "a.b"` then finds `a/b.lua` or
    /// `a/b/init.lua` wherever it sits.  That is the search a LuaTeX run
    /// makes through the TeX trees, which is why `require "pgf.gd.layered"`
    /// works there at all.
    ///
    /// # Panics
    ///
    /// Only when the `tex` library fails to load, which is a host failure
    /// and not a document's: nothing here reads the document.
    #[must_use]
    pub fn with_roots(roots: &[PathBuf]) -> Lua {
        let mut state = State::full();
        let start = std::time::Instant::now();
        let out: Rc<RefCell<Vec<Chunk>>> = Rc::new(RefCell::new(Vec::new()));
        let defined: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let moved: Rc<RefCell<Vec<BoxMove>>> = Rc::new(RefCell::new(Vec::new()));
        let toks_out: Rc<RefCell<Vec<(u16, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let toks_in: Rc<RefCell<Vec<(u16, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let reads_in: Rc<RefCell<Vec<(String, Option<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let reads_out: Rc<RefCell<Vec<(String, Option<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let modules = Rc::new(index(roots));

        let exec = state
            .try_enter(|ctx| {
                // The libraries `piccolo` does not ship: patterns, formatting,
                // `os`, `utf8`, `load` and LuaTeX's `math.pow`.
                crate::stdlib::install(ctx, start, Rc::clone(&reads_in), Rc::clone(&reads_out));
                // The sink the `tex` library writes through: what a chunk
                // wrote, in the order it wrote it.  The bytes are Lua's own,
                // not UTF-8 in general, so they are taken as bytes.
                let sink = {
                    let out = Rc::clone(&out);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (bytes, other, to_transcript): (LuaString, bool, bool) =
                            stack.consume(ctx)?;
                        out.borrow_mut().push(Chunk {
                            text: bytes.as_bytes().to_vec(),
                            other,
                            destination: if to_transcript {
                                ChunkDestination::Transcript
                            } else {
                                ChunkDestination::Input
                            },
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                // `tex.enableprimitives` reports `(prefix, name)` pairs to
                // the engine, which owns the eqtb.
                let enable = {
                    let defined = Rc::clone(&defined);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (prefix, name): (LuaString, LuaString) = stack.consume(ctx)?;
                        let (prefix, name) = match (prefix.to_str(), name.to_str()) {
                            (Ok(prefix), Ok(name)) => (prefix.to_string(), name.to_string()),
                            _ => {
                                return Err(
                                    "tex.enableprimitives: a name is not valid UTF-8"
                                        .into_value(ctx)
                                        .into(),
                                )
                            }
                        };
                        defined.borrow_mut().push((prefix, name));
                        Ok(CallbackReturn::Return)
                    })
                };
                // `require "a.b"` asks this for `a/b.lua` or `a/b/init.lua`
                // wherever it sits under a root.
                let find = {
                    let modules = Rc::clone(&modules);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let name: String = stack.consume(ctx)?;
                        let stem = name.replace('.', "/");
                        let file = format!("{stem}.lua");
                        let init = format!("{stem}/init.lua");
                        let found = modules
                            .get(&file)
                            .or_else(|| modules.get(&init))
                            .cloned();
                        stack.push_back(match found {
                            Some(path) => {
                                path.to_string_lossy().into_owned().into_value(ctx)
                            }
                            None => Value::Nil,
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                // `kpse.find_file` is how pgf's Lua half asks the trees for a
                // module by path -- `pgf/gd/trees` with kind `lua` -- so the
                // same index answers, with the extension the caller said.
                let find_file = {
                    let modules = Rc::clone(&modules);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (name, kind): (String, Option<String>) = stack.consume(ctx)?;
                        let kind = kind.unwrap_or_else(|| "lua".to_string());
                        let with_kind = format!("{name}.{kind}");
                        let found = modules.get(&name).or_else(|| modules.get(&with_kind)).cloned();
                        stack.push_back(match found {
                            Some(path) => {
                                path.to_string_lossy().into_owned().into_value(ctx)
                            }
                            None => Value::Nil,
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                // The box moves, one callback each: a chunk is handed opaque
                // handles and the move is reported to the engine.
                let box_read = {
                    let moved = Rc::clone(&moved);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (register, handle): (i64, Option<i64>) = stack.consume(ctx)?;
                        moved.borrow_mut().push(BoxMove::Read {
                            register: u16::try_from(register).unwrap_or(0),
                            handle: u32::try_from(handle.unwrap_or(0)).unwrap_or(0),
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                let box_copy = {
                    let moved = Rc::clone(&moved);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (from, to): (i64, Option<i64>) = stack.consume(ctx)?;
                        moved.borrow_mut().push(BoxMove::Copy {
                            from: u32::try_from(from).unwrap_or(0),
                            to: u32::try_from(to.unwrap_or(0)).unwrap_or(0),
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                let box_write = {
                    let moved = Rc::clone(&moved);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (register, handle): (i64, Option<i64>) = stack.consume(ctx)?;
                        moved.borrow_mut().push(BoxMove::Write {
                            register: u16::try_from(register).unwrap_or(0),
                            handle: u32::try_from(handle.unwrap_or(0)).unwrap_or(0),
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                let box_clear = {
                    let moved = Rc::clone(&moved);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let register: i64 = stack.consume(ctx)?;
                        moved.borrow_mut().push(BoxMove::Clear {
                            register: u16::try_from(register).unwrap_or(0),
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                // `loadfile(path)` reads and compiles a file, the way
                // LuaTeX's own does: the chunk, or `nil` plus a message.
                // `read_file` is the one way a chunk sees the two trees: the
                // host index resolves the name, so a path outside the roots
                // is simply not found.  `loadfile` and `io.open` both use it.
                // `tex.toks[n]`: a read comes from the snapshot the engine
                // took, so it is a value inside the chunk; a write becomes a
                // request the engine applies as `\toks<n>={text}` would.
                let toks_read = {
                    let toks_in = Rc::clone(&toks_in);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let register: i64 = stack.consume(ctx)?;
                        let register = u16::try_from(register).ok();
                        let value = register.and_then(|register| {
                            toks_in
                                .borrow()
                                .iter()
                                .find(|(n, _)| *n == register)
                                .map(|(_, text)| text.clone())
                        });
                        match value {
                            Some(text) => stack.push_back(ctx.intern(text.as_bytes()).into_value(ctx)),
                            None => stack.push_back(ctx.intern(b"").into_value(ctx)),
                        }
                        Ok(CallbackReturn::Return)
                    })
                };
                let toks_write = {
                    let toks_out = Rc::clone(&toks_out);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (register, text): (i64, LuaString) = stack.consume(ctx)?;
                        if let Ok(register) = u16::try_from(register) {
                            toks_out.borrow_mut().push((
                                register,
                                String::from_utf8_lossy(text.as_bytes()).into_owned(),
                            ));
                        }
                        Ok(CallbackReturn::Return)
                    })
                };
                let read_file = {
                    let modules = Rc::clone(&modules);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let name: LuaString = stack.consume(ctx)?;
                        let key = String::from_utf8_lossy(name.as_bytes()).into_owned();
                        match modules.get(&key) {
                            Some(path) => match std::fs::read(path) {
                                Ok(bytes) => stack.push_back(ctx.intern(&bytes).into_value(ctx)),
                                Err(_) => stack.push_back(Value::Nil),
                            },
                            None => stack.push_back(Value::Nil),
                        }
                        Ok(CallbackReturn::Return)
                    })
                };
                let loadfile = {
                    let modules = Rc::clone(&modules);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let path: LuaString = stack.consume(ctx)?;
                        let key = String::from_utf8_lossy(path.as_bytes()).into_owned();
                        let loaded = modules
                            .get(&key)
                            .ok_or_else(|| format!("{key}: No such file or directory"))
                            .and_then(|resolved| {
                                std::fs::read(resolved)
                                    .map_err(|err| err.to_string())
                                    .and_then(|source| {
                                        Closure::load(ctx, Some(key.as_str()), &source)
                                            .map_err(|err| err.to_string())
                                    })
                            });
                    match loaded {
                        Ok(closure) => {
                            stack.push_back(closure.into_value(ctx));
                        }
                        Err(message) => {
                            stack.push_back(Value::Nil);
                            stack.push_back(message.into_value(ctx));
                        }
                    }
                    Ok(CallbackReturn::Return)
                    })
                };
                let env = ctx.globals();
                let closure = Closure::load_with_env(ctx, Some("=tex"), TEX_LIBRARY.as_bytes(), env)?;
                let exec = Executor::start(
                    ctx,
                    closure.into(),
                    (
                        sink,
                        enable,
                        find,
                        find_file,
                        box_read,
                        box_copy,
                        box_write,
                        box_clear,
                        loadfile,
                        read_file,
                        toks_read,
                        toks_write,
                    ),
                );
                Ok(ctx.stash(exec))
            })
            .expect("the tex library is the one this crate writes");
        state
            .execute::<()>(&exec)
            .expect("the tex library is the one this crate writes");
        Lua {
            state: RefCell::new(state),
            out,
            defined,
            moved,
            toks_out,
            toks_in,
            reads_out,
            reads_in,
        }
    }

    /// Run a chunk and take back what it wrote.
    ///
    /// # Errors
    ///
    /// [`Error::Raised`] carries Lua's own message -- a syntax error, or a
    /// runtime one -- with the name `\directlua` and the line.
    pub fn run(&self, code: &str) -> Result<Output, Error> {
        self.out.borrow_mut().clear();
        self.defined.borrow_mut().clear();
        self.moved.borrow_mut().clear();
        self.toks_out.borrow_mut().clear();
        self.reads_out.borrow_mut().clear();
        let exec = self
            .state
            .borrow_mut()
            .try_enter(|ctx| {
                let env = ctx.globals();
                let closure =
                    Closure::load_with_env(ctx, Some("\\directlua"), code.as_bytes(), env)?;
                let exec = Executor::start(ctx, closure.into(), ());
                Ok(ctx.stash(exec))
            })
            .map_err(|error| Error::Raised(error.to_string()))?;
        self.state
            .borrow_mut()
            .execute::<()>(&exec)
            .map_err(|error| Error::Raised(error.to_string()))?;
        Ok(Output {
            chunks: core::mem::take(&mut *self.out.borrow_mut()),
            primitives: core::mem::take(&mut *self.defined.borrow_mut()),
            boxes: core::mem::take(&mut *self.moved.borrow_mut()),
            toks: core::mem::take(&mut *self.toks_out.borrow_mut()),
            reads: core::mem::take(&mut *self.reads_out.borrow_mut()),
        })
    }

    /// Hand the interpreter the state a chunk may read: the token registers,
    /// as `\the\toks<n>` prints them.  A read cannot be deferred -- the value
    /// is used inside the chunk -- so the engine snapshots before running.
    pub fn prime(&mut self, input: &Input) {
        *self.toks_in.borrow_mut() = input.toks.clone();
        *self.reads_in.borrow_mut() = input.reads.clone();
    }
}
