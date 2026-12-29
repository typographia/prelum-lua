//! The interpreter itself: `piccolo`, a stackless Lua VM in pure Rust.

use core::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use piccolo::{
    Callback, CallbackReturn, Closure, Context, Executor, ExecutorMode, Fuel, IntoValue,
    Lua as State, RuntimeError, StashedClosure, StashedExecutor, String as LuaString, Value,
};

use crate::host::{Host, NoHost, SharedHost, TokenScanRequest, TokenScanValue};
use crate::roots::Roots;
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
local sink, enable, find, find_file, load_module, box_read, box_copy, box_write, box_clear, loadfile, read_file, toks_read, toks_write, font_current = ...
__prelum_sink = nil
-- Piccolo's `ipairs`/`pairs` return only two values.  Lua returns three
-- (iterator, state, initial control), and compiled code can keep a stale
-- register as the third result when it is missing; pgf's graph drawing
-- then passes that register to the next call.  Return all three explicitly.
do
  local base_ipairs = ipairs
  local base_pairs = pairs
  function ipairs(t)
    local iterator, state = base_ipairs(t)
    return iterator, state, 0
  end
  function pairs(t)
    local iterator, state, control = base_pairs(t)
    return iterator, state, control
  end
end
xpcall = xpcall or function(fn, handler, ...)
  local results = table.pack(pcall(fn, ...))
  if results[1] then
    return true, table.unpack(results, 2, results.n)
  end
  return false, handler(results[2])
end
tex = tex or {}
-- One chunk per call, so the order the chunk wrote in is the order TeX
-- reads.  `print` ends each argument with a line, `sprint` puts nothing
-- between them, and `write` writes other characters (`tex.write`).
local newline = string.char(10)
local function value_text(value)
  if type(value) == 'userdata' and token and token._prelum_text then
    local text = token._prelum_text(value)
    if text ~= nil then return text, true end
  end
  return tostring(value), false
end
local function printable(value)
  local kind = type(value)
  if kind == 'string' or kind == 'number' then return true end
  if kind == 'userdata' and token and token._prelum_text then
    return token._prelum_text(value) ~= nil
  end
  return false
end
local function has_tostring(value)
  if type(value) ~= 'table' then return false end
  if not getmetatable then return false end
  local meta = getmetatable(value)
  if type(meta) ~= 'table' then return false end
  if rawget and rawget(meta, '__tostring') ~= nil then return true end
  return meta.__tostring ~= nil
end
local function append_value(segments, value, with_newline)
  if type(value) == 'table' and not has_tostring(value) then
    local index = 1
    while true do
      local item = value[index]
      if not printable(item) then break end
      local text, is_token = value_text(item)
      segments[#segments + 1] = {text, is_token}
      if with_newline then segments[#segments + 1] = {newline, false} end
      index = index + 1
    end
  else
    local text, is_token = value_text(value)
    segments[#segments + 1] = {text, is_token}
    if with_newline then segments[#segments + 1] = {newline, false} end
  end
end
local function emit(text, other, to_transcript, selector, catcode)
  sink(
    text,
    other and true or false,
    to_transcript and true or false,
    selector,
    catcode
  )
end
local function emit_segments(segments, other, to_transcript, selector, catcode)
  local buffer = {}
  local buffer_token = nil
  local function flush()
    if #buffer > 0 then
      local flag = other
      local chunk_selector = selector
      local chunk_catcode = catcode
      if buffer_token then
        flag = false
        chunk_selector = nil
        chunk_catcode = nil
      end
      sink(
        table.concat(buffer),
        flag and true or false,
        to_transcript and true or false,
        chunk_selector,
        chunk_catcode
      )
      buffer = {}
      buffer_token = nil
    end
  end
  for i = 1, #segments do
    local segment = segments[i]
    local token_flag = segment[2] and true or false
    if #buffer > 0 and token_flag ~= buffer_token then flush() end
    buffer_token = token_flag
    buffer[#buffer + 1] = segment[1]
  end
  flush()
  if #segments == 0 then
    sink(
      "",
      other and true or false,
      to_transcript and true or false,
      selector,
      catcode
    )
  end
end
local function output_selector(...)
  local count = select('#', ...)
  local selector = nil
  local start = 1
  if count > 1 then
    local first = select(1, ...)
    if type(first) == 'number' then
      selector = first
      start = 2
    end
  end
  return selector, start, count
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
  local selector, start, count = output_selector(...)
  local segments = {}
  for i = start, count do
    append_value(segments, (select(i, ...)), true)
  end
  emit_segments(segments, false, false, selector, nil)
end
function tex.sprint(...)
  local selector, start, count = output_selector(...)
  local segments = {}
  for i = start, count do
    append_value(segments, (select(i, ...)), false)
  end
  emit_segments(segments, false, false, selector, nil)
end
function tex.write(...)
  local segments = {}
  for i = 1, select('#', ...) do
    append_value(segments, (select(i, ...)), false)
  end
  emit_segments(segments, true, false, nil, nil)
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
function tex.gettoks(register)
  return tex.toks[register]
end
function tex.settoks(register, value)
  tex.toks[register] = value
end
-- LuaTeX's `tex.cprint` selects a catcode for the printed characters.  The
-- chunk carries that catcode so the engine can build tokens with it.
function tex.cprint(catcode, ...)
  local cat = tonumber(catcode)
  local chosen = nil
  if cat ~= nil and cat >= 0 and cat <= 15 then
    chosen = cat
  end
  local segments = {}
  local count = select('#', ...)
  local first = select(1, ...)
  if type(first) == 'table' and not has_tostring(first) then
    append_value(segments, first, false)
  else
    for i = 1, count do
      append_value(segments, (select(i, ...)), false)
    end
  end
  emit_segments(segments, chosen == nil or chosen == 12, false, nil, chosen)
end
-- `tex.tprint` is repeated `tex.sprint(table_id, ...)` calls: the first
-- numeric slot of each table is the catcode table selector (-1 active, -2
-- detokenized, >= 0 user table id).
function tex.tprint(...)
  for i = 1, select('#', ...) do
    local value = select(i, ...)
    if type(value) ~= 'table' then
      error("no string to print", 2)
    end
    local start = 1
    local selector = nil
    if type(value[1]) == 'number' then
      selector = value[1]
      start = 2
    end
    local segments = {}
    local index = start
    while true do
      local item = value[index]
      if not printable(item) then break end
      local text, is_token = value_text(item)
      segments[#segments + 1] = {text, is_token}
      index = index + 1
    end
    emit_segments(segments, false, false, selector, nil)
  end
end
-- The one node operation pgf's binding needs: a handle for a copy.  A real
-- node list is not what this engine has, but a copy is a copy.  Node values
-- go through the interpreter's node arena; numeric handles are box-register
-- handles from `tex.box` and move through the box report.
node = node or {}
function node.copy_list(head, stop)
  if head == nil then return nil end
  if node._copy_list_node then
    local copy = node._copy_list_node(head, stop)
    if copy ~= nil then return copy end
  end
  if type(head) == 'number' then
    next_handle = next_handle + 1
    box_copy(head, next_handle)
    return next_handle
  end
  return nil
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
local function texio_emit(wants_newline, ...)
  local count = select('#', ...)
  if count == 0 then
    error("no string to print", 2)
  end
  local last = select(count, ...)
  local last_kind = type(last)
  if last_kind ~= 'string' and last_kind ~= 'number' then
    error("no string to print", 2)
  end
  local from = 1
  if count > 1 then
    local first = select(1, ...)
    local first_kind = type(first)
    if first_kind ~= 'string' and first_kind ~= 'number' then
      error("first argument is not 'term and log', 'term', 'log' or a number", 2)
    end
    from = 2
  end
  local parts = {}
  for i = from, count do
    local value = select(i, ...)
    local kind = type(value)
    if kind ~= 'string' and kind ~= 'number' then
      error("argument is not a string", 2)
    end
    parts[#parts + 1] = tostring(value)
  end
  if wants_newline then parts[#parts + 1] = newline end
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
-- A file a chunk opens is a *read* through the host's roots (the same roots
-- `require` searches), never the machine's filesystem: a name outside those
-- roots is not found.  `io.read` has no terminal to read, so it says so.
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
-- searcher below asks the host's roots of the TeX trees, which is how
-- `require "pgf.gd.layered"` works in a LuaTeX run at all.
package = {
  loaded = {},
  preload = {},
  searchers = {},
  -- The first line is the directory separator; pgf's `pgf_lookup_and_require`
  -- reads it to turn a module name into a path.  The rest is Lua's standard
  -- configuration string.
  config = "/\n;\n?\n!\n-\n",
}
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
  local chunk, err = load_module(path)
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
package.preload['luaotfload-main'] = function()
  luaotfload = luaotfload or {}
  function luaotfload.main() end
  luaotfload.aux = luaotfload.aux or {
    provides_script = function() return true end,
    provides_language = function() return true end,
    provides_feature = function() return true end,
    get_math_dimension = function() return nil end,
  }
  return luaotfload
end
font = font or {}
font.fonts = font.fonts or {}
function font.id(_) return 0 end
function font.current() return font_current() end
function font.max() return 0 end
function font.frozen(_) return nil end
function font.getfont(_) return nil end
function font.read_tfm(_, _, _) return nil end
lua = lua or {}
lua.name = lua.name or {}
lua.bytecode = lua.bytecode or {}
function lua.newtable(narr, nrec)
  return {}
end
local prelum_functions_table = {}
function lua.get_functions_table()
  return prelum_functions_table
end
-- LuaTeX's `sio` string I/O library: fixed-width integer readers from a
-- binary string.  Used by the Unicode data cache reader/writer.
sio = sio or {}
local function sio_read(size, signed, offset)
  local value = 0
  for i = 0, size - 1 do
    local byte = string.byte(offset, offset + i) or 0
    value = value * 256 + byte
  end
  if signed and value >= 2 ^ (8 * size - 1) then
    value = value - 2 ^ (8 * size)
  end
  return value
end
for size = 1, 4 do
  sio["readcardinal" .. size] = function(value, offset)
    return sio_read(size, false, offset or 1)
  end
  sio["readinteger" .. size] = function(value, offset)
    return sio_read(size, true, offset or 1)
  end
end
-- The Unicode tables l3kernel reads through `__kernel_codepoint_data:wn`.
-- The reference loads them through lpeg from the same Unicode data files;
-- this interpreter has no lpeg, so the three files are parsed with plain
-- string patterns here.  Ranges in UnicodeData.txt and the property files
-- are materialised lazily only where the files list entries.
package.preload['lua-uni-data'] = function()
  local tables = {
    category = setmetatable({}, { __index = function() return 'Cn' end }),
    ccc = setmetatable({}, { __index = function() return 0 end }),
    uppercase = setmetatable({}, { __index = function(_, cp) return cp end }),
    lowercase = setmetatable({}, { __index = function(_, cp) return cp end }),
    titlecase = setmetatable({}, { __index = function(_, cp) return cp end }),
    grapheme = setmetatable({}, { __index = function() return 'Other' end }),
    wordbreak = setmetatable({}, { __index = function() return 'Other' end }),
  }
  local decomposition = {}
  local function read_all(name)
    local file = io.open(name, 'r')
    if not file then return nil end
    local data = file:read('*a')
    file:close()
    return data
  end
  local function each_line(data, fn)
    local pos = 1
    local len = #data
    while pos <= len do
      local nl = string.find(data, '\n', pos, true)
      local line
      if nl then
        line = string.sub(data, pos, nl - 1)
        pos = nl + 1
      else
        line = string.sub(data, pos)
        pos = len + 1
      end
      if string.sub(line, -1) == '\r' then
        line = string.sub(line, 1, #line - 1)
      end
      if line ~= '' then fn(line) end
    end
  end
  local unicode = read_all('UnicodeData.txt')
  if unicode then
    local range_start, range_cat, range_ccc, range_upper, range_lower, range_title
    local function apply(cp, cat, ccc, upper, lower, title)
      tables.category[cp] = cat
      tables.ccc[cp] = ccc
      if upper then tables.uppercase[cp] = upper end
      if lower then tables.lowercase[cp] = lower end
      if title then tables.titlecase[cp] = title end
    end
    each_line(unicode, function(line)
      local fields = {}
      local pos = 1
      while true do
        local semi = string.find(line, ';', pos, true)
        if semi then
          fields[#fields + 1] = string.sub(line, pos, semi - 1)
          pos = semi + 1
        else
          fields[#fields + 1] = string.sub(line, pos)
          break
        end
      end
      local cp = tonumber(fields[1], 16)
      if cp then
        local name = fields[2] or ''
        local cat = fields[3] or 'Cn'
        local ccc = tonumber(fields[4]) or 0
        local upper = fields[13] ~= '' and tonumber(fields[13], 16) or nil
        local lower = fields[14] ~= '' and tonumber(fields[14], 16) or nil
        local title = fields[15] ~= '' and tonumber(fields[15], 16) or nil
        local decomp = fields[6]
        if decomp and decomp ~= '' and string.sub(decomp, 1, 1) ~= '<' then
          local list = {}
          for hex in string.gmatch(decomp, '%x+') do
            list[#list + 1] = tonumber(hex, 16)
          end
          decomposition[cp] = list
        end
        if string.sub(name, 1, 1) == '<'
          and string.find(name, 'First>', 1, true) then
          range_start = cp
          range_cat = cat
          range_ccc = ccc
          range_upper = upper
          range_lower = lower
          range_title = title
        elseif string.sub(name, 1, 1) == '<'
          and string.find(name, 'Last>', 1, true)
          and range_start then
          for x = range_start, cp do
            apply(x, range_cat, range_ccc, range_upper, range_lower, range_title)
          end
          range_start = nil
        else
          apply(cp, cat, ccc, upper, lower, title)
        end
      end
    end)
  end
  local function load_properties(name, target)
    local data = read_all(name)
    if not data then return end
    each_line(data, function(line)
      local first_hex, last_hex, prop =
        string.match(line, '^(%x+)%.%.(%x+)%s*;%s*([%w_]+)')
      if not first_hex then
        first_hex, prop = string.match(line, '^(%x+)%s*;%s*([%w_]+)')
        last_hex = first_hex
      end
      if first_hex then
        local first = tonumber(first_hex, 16)
        local last = tonumber(last_hex, 16)
        if first and last then
          for x = first, last do target[x] = prop end
        end
      end
    end)
  end
  load_properties('GraphemeBreakProperty.txt', tables.grapheme)
  load_properties('WordBreakProperty.txt', tables.wordbreak)
  return {
    tables = tables,
    misc = { decomposition_mapping = decomposition },
  }
end
status = status or {
  luatex_engine = "luatex",
  ini_version = false,
  shell_escape = 0,
}
lpeg = lpeg or {}
do
  local patterns = {}
  patterns.__index = patterns
  local function pattern(kind, a, b)
    return setmetatable({kind = kind, a = a, b = b}, patterns)
  end
  function patterns.__mul(a, b) return pattern("mul", a, b) end
  function patterns.__add(a, b) return pattern("add", a, b) end
  function patterns.__sub(a, b) return pattern("sub", a, b) end
  function patterns.__div(a, b) return pattern("div", a, b) end
  function patterns.__pow(a, b) return pattern("pow", a, b) end
  function patterns.__unm(a) return pattern("not", a, nil) end
  function patterns.__call(p, ...) return pattern("call", p, ...) end
  function patterns:match(subject, init)
    if type(subject) == "string" then return subject end
    return nil
  end
  local function lift(name)
    return function(...) return pattern(name, ...) end
  end
  for _, name in ipairs({
    "P", "R", "S", "C", "Cs", "Cc", "Cg", "Ct", "Cp", "Cf", "Cmt", "B", "V",
    "Carg", "Cb", "Cbr", "Cfg", "Cl", "Cq", "Cv", "C?",
  }) do
    lpeg[name] = lift(name)
  end
  lpeg.match = function(p, s, i)
    if type(s) == "string" then return s end
    return nil
  end
end
"#;

/// The most compiled chunks one interpreter keeps.
pub(crate) const CHUNK_CACHE_MAX_ENTRIES: usize = 64;
/// Source bytes the compiled-chunk cache may hold before evicting.
const CHUNK_CACHE_MAX_BYTES: usize = 1 << 20;

/// A bounded, per-interpreter cache of compiled top-level chunks.
///
/// Only the immutable compiled closure is cached; executing it still shares
/// the interpreter's globals and side effects, exactly as compiling it afresh
/// would.  Keys include the chunk name and its source bytes, so a changed
/// file or a different `load(..., name)` is a different entry.
pub(crate) struct ChunkCache {
    entries: Vec<CachedChunk>,
    bytes: usize,
}

struct CachedChunk {
    hash: u64,
    name: String,
    source: Vec<u8>,
    closure: StashedClosure,
}

impl ChunkCache {
    pub(crate) fn new() -> ChunkCache {
        ChunkCache {
            entries: Vec::new(),
            bytes: 0,
        }
    }

    fn find(&self, hash: u64, name: &str, source: &[u8]) -> Option<usize> {
        self.entries.iter().position(|entry| {
            entry.hash == hash && entry.name == name && entry.source.as_slice() == source
        })
    }

    pub(crate) fn get<'gc>(
        &mut self,
        ctx: piccolo::Context<'gc>,
        name: &str,
        source: &[u8],
    ) -> Option<Closure<'gc>> {
        let hash = chunk_hash(name, source);
        let position = self.find(hash, name, source)?;
        let entry = self.entries.remove(position);
        let closure = ctx.fetch(&entry.closure);
        self.entries.push(entry);
        Some(closure)
    }

    pub(crate) fn insert<'gc>(
        &mut self,
        ctx: piccolo::Context<'gc>,
        name: String,
        source: &[u8],
        closure: Closure<'gc>,
    ) {
        let size = name.len() + source.len();
        if size > CHUNK_CACHE_MAX_BYTES {
            return;
        }
        let hash = chunk_hash(&name, source);
        if let Some(position) = self.find(hash, &name, source) {
            let old = self.entries.remove(position);
            self.bytes -= old.name.len() + old.source.len();
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= CHUNK_CACHE_MAX_ENTRIES
                || self.bytes + size > CHUNK_CACHE_MAX_BYTES)
        {
            let old = self.entries.remove(0);
            self.bytes -= old.name.len() + old.source.len();
        }
        self.bytes += size;
        self.entries.push(CachedChunk {
            hash,
            name,
            source: source.to_vec(),
            closure: ctx.stash(closure),
        });
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

fn chunk_hash(name: &str, source: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in name.as_bytes() {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash = (hash ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3);
    for byte in source {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Compile `source` as a top-level chunk, reusing the cache when the same
/// name and bytes were compiled before.
pub(crate) fn load_cached<'gc>(
    ctx: piccolo::Context<'gc>,
    cache: &Rc<RefCell<ChunkCache>>,
    name: &str,
    source: &[u8],
) -> Result<Closure<'gc>, piccolo::CompilerError> {
    // A top-level closure owns its `_ENV` upvalue, and a chunk can assign
    // it; caching such a chunk would carry that mutable upvalue into the
    // next run.  Ordinary chunks never mention `_ENV` and are cached.
    let cacheable = !source
        .windows(b"_ENV".len())
        .any(|window| window == b"_ENV");
    if cacheable {
        let found = { cache.borrow_mut().get(ctx, name, source) };
        if let Some(closure) = found {
            return Ok(closure);
        }
    }
    let closure = Closure::load_with_env(ctx, Some(name), source, ctx.globals())?;
    if cacheable {
        cache
            .borrow_mut()
            .insert(ctx, name.to_string(), source, closure);
    }
    Ok(closure)
}

type Reads = Rc<RefCell<Vec<(String, Option<String>)>>>;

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
    /// The node state (arena and reported node operations) shared with the
    /// node library callbacks.
    node_state: Rc<crate::node::NodeState>,
    /// The token registers the chunk set, in order, as requests.
    toks_out: Rc<RefCell<Vec<(u16, String)>>>,
    /// The token registers the engine handed over, by number.
    toks_in: Rc<RefCell<Vec<(u16, String)>>>,
    /// The machine facts a previous run recorded, by name.
    reads_in: Reads,
    /// The machine facts this run read, in order.
    reads_out: Reads,
    /// Compiled top-level chunks, bounded per interpreter.
    cache: Rc<RefCell<ChunkCache>>,
    /// The engine hooks installed for the LuaTeX libraries.
    host: SharedHost,
    /// The token library state, shared so a scanner callback can suspend and
    /// be resumed with the engine's answer.
    token_state: Rc<crate::tokens::TokenState>,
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
    /// Names are resolved lazily, when a chunk asks for one: the first root
    /// holding the file wins, and `require "a.b"` probes `a/b.lua` then
    /// `a/b/init.lua`, including the `.../lua/<module>` tail layout of the
    /// TeX trees.  Nothing is walked at construction.
    ///
    /// # Panics
    ///
    /// Only when the `tex` library fails to load, which is a host failure
    /// and not a document's: nothing here reads the document.
    #[must_use]
    pub fn with_roots(roots: &[PathBuf]) -> Lua {
        Lua::with_roots_and_host(roots, Box::new(NoHost))
    }

    /// A fresh interpreter with engine hooks for the LuaTeX libraries.
    #[must_use]
    pub fn with_host(host: Box<dyn Host>) -> Lua {
        Lua::with_roots_and_host(&[], host)
    }

    /// A fresh interpreter with module roots and engine hooks.
    ///
    /// The host is shared with the `tex`, `node`, `token`, `pdf` and
    /// `callback` libraries; install a new one later with [`Lua::install_host`].
    #[must_use]
    pub fn with_roots_and_host(roots: &[PathBuf], host: Box<dyn Host>) -> Lua {
        let host: SharedHost = Rc::new(RefCell::new(host));
        let mut state = State::full();
        let start = std::time::Instant::now();
        let out: Rc<RefCell<Vec<Chunk>>> = Rc::new(RefCell::new(Vec::new()));
        let defined: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let moved: Rc<RefCell<Vec<BoxMove>>> = Rc::new(RefCell::new(Vec::new()));
        let toks_out: Rc<RefCell<Vec<(u16, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let toks_in: Rc<RefCell<Vec<(u16, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let reads_in: Reads = Rc::new(RefCell::new(Vec::new()));
        let reads_out: Reads = Rc::new(RefCell::new(Vec::new()));
        let roots = Rc::new(Roots::new(roots));
        let cache = Rc::new(RefCell::new(ChunkCache::new()));
        let tex_state = crate::texlib::TexState::new(Rc::clone(&host));

        let exec = state
            .try_enter(|ctx| {
                // The libraries `piccolo` does not ship: patterns, formatting,
                // `os`, `utf8`, `load` and LuaTeX's `math.pow`.
                crate::stdlib::install(
                    ctx,
                    start,
                    Rc::clone(&reads_in),
                    Rc::clone(&reads_out),
                    Rc::clone(&cache),
                    Rc::clone(&roots),
                );
                // The sink the `tex` library writes through: what a chunk
                // wrote, in the order it wrote it.  The bytes are Lua's own,
                // not UTF-8 in general, so they are taken as bytes.
                let sink = {
                    let out = Rc::clone(&out);
                    let selector_state = Rc::clone(&tex_state);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (bytes, base_other, to_transcript, selector_value, catcode_value): (
                            LuaString,
                            bool,
                            bool,
                            Value,
                            Value,
                        ) = stack.consume(ctx)?;
                        let selector = match selector_value {
                            Value::Integer(number) => Some(number),
                            Value::Number(number) => Some(
                                if number.is_finite() && number.fract() == 0.0 {
                                    number as i64
                                } else {
                                    0
                                },
                            ),
                            _ => None,
                        };
                        let catcode = match catcode_value {
                            Value::Integer(number) => u8::try_from(number).ok(),
                            Value::Number(number)
                                if number.is_finite()
                                    && number.fract() == 0.0
                                    && (0.0..=15.0).contains(&number) =>
                            {
                                Some(number as u8)
                            }
                            _ => None,
                        };
                        let (other, catcode_table) = selector_state
                            .normalize_output_selector(selector, base_other);
                        out.borrow_mut().push(Chunk {
                            text: bytes.as_bytes().to_vec(),
                            other,
                            catcode,
                            catcode_table,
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
                // under a root; the host hands back the path it found.
                let find = {
                    let roots = Rc::clone(&roots);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let name: String = stack.consume(ctx)?;
                        let stem = name.replace('.', "/");
                        let file = format!("{stem}.lua");
                        let init = format!("{stem}/init.lua");
                        let found = roots.resolve(&file).or_else(|| roots.resolve(&init));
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
                // same roots answer, with the extension the caller said.
                let find_file = {
                    let roots = Rc::clone(&roots);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let (name, kind): (String, Option<String>) = stack.consume(ctx)?;
                        let kind = kind.unwrap_or_else(|| "lua".to_string());
                        let with_kind = format!("{name}.{kind}");
                        let found = if roots.resolve(&name).is_some() {
                            Some(name)
                        } else if roots.resolve(&with_kind).is_some() {
                            Some(with_kind)
                        } else {
                            None
                        };
                        stack.push_back(match found {
                            Some(path) => path.into_value(ctx),
                            None => Value::Nil,
                        });
                        Ok(CallbackReturn::Return)
                    })
                };
                // The module searcher already resolved `path` through the
                // roots; this loads exactly that host-chosen file.
                let load_module = {
                    let cache = Rc::clone(&cache);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let path: LuaString = stack.consume(ctx)?;
                        let key = String::from_utf8_lossy(path.as_bytes()).into_owned();
                        let loaded = std::fs::read(&key)
                            .map_err(|err| err.to_string())
                            .and_then(|source| {
                                load_cached(ctx, &cache, &key, &source)
                                    .map_err(|err| err.to_string())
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
                    let roots = Rc::clone(&roots);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let name: LuaString = stack.consume(ctx)?;
                        let key = String::from_utf8_lossy(name.as_bytes()).into_owned();
                        match roots.resolve(&key).map(std::fs::read) {
                            Some(Ok(bytes)) => stack.push_back(ctx.intern(&bytes).into_value(ctx)),
                            _ => stack.push_back(Value::Nil),
                        }
                        Ok(CallbackReturn::Return)
                    })
                };
                let loadfile = {
                    let roots = Rc::clone(&roots);
                    let cache = Rc::clone(&cache);
                    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
                        let path: LuaString = stack.consume(ctx)?;
                        let key = String::from_utf8_lossy(path.as_bytes()).into_owned();
                        let loaded = match roots.resolve(&key) {
                            Some(resolved) => std::fs::read(resolved)
                                .map_err(|err| err.to_string())
                                .and_then(|source| {
                                    load_cached(ctx, &cache, &key, &source)
                                        .map_err(|err| err.to_string())
                                }),
                            None => Err(format!("{key}: No such file or directory")),
                        };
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
                let font_current = {
                    let host = Rc::clone(&host);
                    Callback::from_fn(&ctx, move |_ctx, _, mut stack| {
                        let id = host.borrow_mut().font_current();
                        stack.push_back(Value::Integer(id));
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
                        load_module,
                        box_read,
                        box_copy,
                        box_write,
                        box_clear,
                        loadfile,
                        read_file,
                        toks_read,
                        toks_write,
                        font_current,
                    ),
                );
                Ok(ctx.stash(exec))
            })
            .expect("the tex library is the one this crate writes");
        state
            .execute::<()>(&exec)
            .expect("the tex library is the one this crate writes");
        let callback_state = crate::callback::CallbackState::new(Rc::clone(&host));
        let token_state = crate::tokens::TokenState::new(Rc::clone(&host));
        let pdf_state = crate::pdf::PdfState::new(Rc::clone(&host));
        let node_state = crate::node::NodeState::new(Rc::clone(&host));
        state
            .try_enter(|ctx| {
                crate::callback::install(ctx, &callback_state);
                crate::texlib::install(ctx, &tex_state);
                crate::tokens::install(ctx, &token_state);
                crate::pdf::install(ctx, &pdf_state);
                crate::node::install_node_library(ctx, &node_state);
                Ok(())
            })
            .expect("the LuaTeX libraries install without engine state");
        Lua {
            state: RefCell::new(state),
            out,
            defined,
            moved,
            node_state,
            toks_out,
            toks_in,
            reads_out,
            reads_in,
            cache,
            host,
            token_state,
        }
    }

    /// Install new engine hooks for subsequent chunks.
    ///
    /// The libraries share this cell, so replacing the host takes effect for
    /// the next `tex.*` / `node.*` / `token.*` / `pdf.*` / `callback.*` call.
    pub fn install_host(&mut self, host: Box<dyn Host>) {
        *self.host.borrow_mut() = host;
    }

    /// Run a chunk and take back what it wrote.
    ///
    /// # Errors
    ///
    /// [`Error::Raised`] carries Lua's own message -- a syntax error, or a
    /// runtime one -- with the name `\directlua` and the line.
    /// Tell Lua whether this run is building a format (`status.ini_version`).
    /// `expl3.lua` adds its `\everyjob` reload only during an ini run, and
    /// the dumped format then reloads its Lua functions at job start.
    pub fn set_ini_version(&mut self, ini: bool) {
        let code = if ini {
            "status.ini_version = true"
        } else {
            "status.ini_version = false"
        };
        let _ = self.run(code);
    }

    pub fn run(&self, code: &str) -> Result<Output, Error> {
        self.out.borrow_mut().clear();
        self.defined.borrow_mut().clear();
        self.moved.borrow_mut().clear();
        self.node_state.clear_ops();
        self.toks_out.borrow_mut().clear();
        self.reads_out.borrow_mut().clear();
        let exec = self
            .state
            .borrow_mut()
            .try_enter(|ctx| {
                let closure = load_cached(ctx, &self.cache, "\\directlua", code.as_bytes())?;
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
            node_ops: self.node_state.take_ops(),
            toks: core::mem::take(&mut *self.toks_out.borrow_mut()),
            reads: core::mem::take(&mut *self.reads_out.borrow_mut()),
        })
    }

    /// Run a chunk, answering `token.scan_*` requests synchronously while
    /// the interpreter is suspended.
    ///
    /// # Errors
    ///
    /// [`Error::Raised`] carries Lua's own message, or the scanner's.
    pub fn run_with_scanner(
        &self,
        code: &str,
        scanner: &mut dyn FnMut(&TokenScanRequest) -> Result<TokenScanValue, String>,
    ) -> Result<Output, Error> {
        let was_enabled = self.token_state.scan.enabled.replace(true);
        let saved_pending = self.token_state.scan.pending.borrow_mut().take();
        let result = self.run_resumable(code, scanner);
        self.token_state.scan.enabled.set(was_enabled);
        *self.token_state.scan.pending.borrow_mut() = saved_pending;
        result
    }

    /// Call a registered function, answering `token.scan_*` requests while
    /// it is suspended.
    ///
    /// # Errors
    ///
    /// [`Error::Raised`] carries Lua's own message, or the scanner's.
    pub fn run_function_with_scanner(
        &self,
        id: i32,
        bytecode: bool,
        scanner: &mut dyn FnMut(&TokenScanRequest) -> Result<TokenScanValue, String>,
    ) -> Result<Output, Error> {
        let code = if bytecode {
            format!(
                "local f = lua.bytecode[{id}]; if type(f) == 'string' then f = load(f) end; if type(f) == 'function' then f({id}) end"
            )
        } else {
            format!(
                "local t = lua.get_functions_table(); local f = t[{id}]; if type(f) == 'function' then f({id}) end"
            )
        };
        self.run_with_scanner(&code, scanner)
    }

    fn run_resumable(
        &self,
        code: &str,
        scanner: &mut dyn FnMut(&TokenScanRequest) -> Result<TokenScanValue, String>,
    ) -> Result<Output, Error> {
        let saved_out = std::mem::take(&mut *self.out.borrow_mut());
        let saved_defined = std::mem::take(&mut *self.defined.borrow_mut());
        let saved_moved = std::mem::take(&mut *self.moved.borrow_mut());
        let saved_toks = std::mem::take(&mut *self.toks_out.borrow_mut());
        let saved_reads = std::mem::take(&mut *self.reads_out.borrow_mut());
        let saved_ops = self.node_state.take_ops();
        let result = self.run_resumable_inner(code, scanner);
        *self.out.borrow_mut() = saved_out;
        *self.defined.borrow_mut() = saved_defined;
        *self.moved.borrow_mut() = saved_moved;
        *self.toks_out.borrow_mut() = saved_toks;
        *self.reads_out.borrow_mut() = saved_reads;
        self.node_state.restore_ops(saved_ops);
        result
    }

    fn run_resumable_inner(
        &self,
        code: &str,
        scanner: &mut dyn FnMut(&TokenScanRequest) -> Result<TokenScanValue, String>,
    ) -> Result<Output, Error> {
        enum Step {
            Continue,
            Finished,
            Scan(TokenScanRequest, Option<i64>),
            Failed(String),
        }

        self.out.borrow_mut().clear();
        self.defined.borrow_mut().clear();
        self.moved.borrow_mut().clear();
        self.node_state.clear_ops();
        self.toks_out.borrow_mut().clear();
        self.reads_out.borrow_mut().clear();
        let exec: StashedExecutor = self
            .state
            .borrow_mut()
            .try_enter(|ctx| {
                let closure = load_cached(ctx, &self.cache, "\\directlua", code.as_bytes())?;
                let exec = Executor::start(ctx, closure.into(), ());
                Ok(ctx.stash(exec))
            })
            .map_err(|error| Error::Raised(error.to_string()))?;
        loop {
            let step = self
                .state
                .borrow_mut()
                .try_enter(|ctx| {
                    let executor = ctx.fetch(&exec);
                    let mut fuel = Fuel::with(4096);
                    let done = executor
                        .step(ctx, &mut fuel)
                        .map_err(RuntimeError::new)?;
                    if !done {
                        return Ok(Step::Continue);
                    }
                    match executor.mode() {
                        ExecutorMode::Result => {
                            let result = executor
                                .take_result::<()>(ctx)
                                .map_err(RuntimeError::new)?;
                            match result {
                                Ok(()) => {
                                    if let Some((request, extra)) = self
                                        .token_state
                                        .scan
                                        .pending
                                        .borrow_mut()
                                        .take()
                                    {
                                        Ok(Step::Scan(request, extra))
                                    } else {
                                        Ok(Step::Finished)
                                    }
                                }
                                Err(error) => Ok(Step::Failed(error.to_string())),
                            }
                        }
                        ExecutorMode::Suspended => {
                            if let Some((request, extra)) =
                                self.token_state.scan.pending.borrow_mut().take()
                            {
                                Ok(Step::Scan(request, extra))
                            } else {
                                Ok(Step::Finished)
                            }
                        }
                        ExecutorMode::Stopped => Ok(Step::Finished),
                        mode => Ok(Step::Failed(format!("bad executor mode: {mode:?}"))),
                    }
                })
                .map_err(|error| Error::Raised(error.to_string()))?;
            match step {
                Step::Continue => continue,
                Step::Finished => break,
                Step::Failed(message) => return Err(Error::Raised(message)),
                Step::Scan(request, extra) => {
                    let value = scanner(&request).map_err(Error::Raised)?;
                    self.state
                        .borrow_mut()
                        .try_enter(|ctx: Context<'_>| {
                            let executor = ctx.fetch(&exec);
                            let args = self.token_state.scan_args(ctx, value, extra);
                            executor
                                .resume(ctx, args)
                                .map_err(RuntimeError::new)?;
                            Ok(())
                        })
                        .map_err(|error| Error::Raised(error.to_string()))?;
                }
            }
        }
        Ok(Output {
            chunks: core::mem::take(&mut *self.out.borrow_mut()),
            primitives: core::mem::take(&mut *self.defined.borrow_mut()),
            boxes: core::mem::take(&mut *self.moved.borrow_mut()),
            node_ops: self.node_state.take_ops(),
            toks: core::mem::take(&mut *self.toks_out.borrow_mut()),
            reads: core::mem::take(&mut *self.reads_out.borrow_mut()),
        })
    }

    /// Hand the interpreter the state a chunk may read: the token registers,
    /// as `\the\toks<n>` prints them.  A read cannot be deferred -- the value
    /// is used inside the chunk -- so the engine snapshots before running.
    pub fn prime(&self, input: &Input) {
        self.toks_in.borrow_mut().clone_from(&input.toks);
        self.reads_in.borrow_mut().clone_from(&input.reads);
    }

    /// Hand the interpreter state by ownership, without cloning it.
    pub fn prime_owned(&self, input: Input) {
        let Input { toks, reads } = input;
        *self.toks_in.borrow_mut() = toks;
        *self.reads_in.borrow_mut() = reads;
    }

    /// The interpreter's arena memory use, as `piccolo` reports it.
    #[must_use]
    pub fn total_memory(&self) -> usize {
        self.state.borrow().total_memory()
    }

    /// How many compiled chunks the bounded cache currently holds.
    #[must_use]
    pub fn cached_chunks(&self) -> usize {
        self.cache.borrow().len()
    }
}
