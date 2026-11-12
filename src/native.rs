//! The interpreter itself: `mlua`, with Lua 5.4 compiled in.

use core::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use mlua::{Lua as State, LuaString};

use crate::{BoxMove, Chunk, Error, Output};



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
local sink, enable, find, find_file, box_read, box_copy, box_write, box_clear = ...
__prelum_sink = nil
tex = tex or {}
-- One chunk per call, so the order the chunk wrote in is the order TeX
-- reads.  `print` ends each argument with a line, `sprint` puts nothing
-- between them, and `write` writes other characters (`tex.write`).
local function emit(value, other)
  sink(tostring(value), other and true or false)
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
  emit(table.concat(parts), false)
end
function tex.sprint(...)
  local parts = {}
  for i = 1, select('#', ...) do
    parts[#parts + 1] = tostring((select(i, ...)))
  end
  emit(table.concat(parts), false)
end
function tex.write(...)
  local parts = {}
  for i = 1, select('#', ...) do
    parts[#parts + 1] = tostring((select(i, ...)))
  end
  emit(table.concat(parts), true)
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
-- LuaTeX's log and terminal writer.  Nothing it writes is part of the
-- page, so the calls are accepted and dropped: a package that logs must not
-- fail for the want of a log.
texio = {
  write = function() end,
  write_nl = function() end,
  setescape = function() end,
}
-- LuaTeX finds a module the way it finds any file: through the TeX trees.
-- The searcher below asks the host, which indexed them once, and loads what
-- it found with `loadfile`; without it `require "pgf.gd.layered"` only looks
-- at the current directory.
table.insert(package.searchers, 2, function(name)
  local path = find(name)
  if not path then
    return "\n\tno module '" .. name .. "' in the TeX trees"
  end
  local chunk, err = loadfile(path)
  if not chunk then
    error(err, 0)
  end
  return chunk, path
end)
"#;

/// A Lua interpreter, holding the `tex` library.
/// Every `.lua` file under `roots`, by its path inside the root.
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
                if path.extension().is_none_or(|extension| extension != "lua") {
                    continue;
                }
                if let Ok(name) = path.strip_prefix(root) {
                    let name = name.to_string_lossy().replace('\\', "/");
                    // TeX Live keeps a tree's Lua modules under a `lua/`
                    // directory, and LuaTeX finds them by module name alone:
                    // `pgf/gd/interface.lua` is
                    // `graphdrawing/lua/pgf/gd/interface.lua` in the tree.
                    if let Some((_, tail)) = name.rsplit_once("lua/") {
                        modules
                            .entry(tail.to_string())
                            .or_insert_with(|| path.clone());
                    }
                    modules.entry(name).or_insert(path);
                }
            }
        }
    }
    modules
}

pub struct Lua {
    state: State,
    /// What the chunk wrote, in the order it wrote it.  Shared with the
    /// `sink` closure the library calls.
    out: Rc<RefCell<Vec<Chunk>>>,
    /// The primitives `tex.enableprimitives` asked for.
    defined: Rc<RefCell<Vec<(String, String)>>>,
    /// The box moves the chunk asked for, in order.
    moved: Rc<RefCell<Vec<BoxMove>>>,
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
    /// Only when Lua cannot allocate its own state, which is a host failure
    /// and not a document's: nothing here reads the document.
    #[must_use]
    pub fn with_roots(roots: &[PathBuf]) -> Lua {
        let state = State::new();
        let out: Rc<RefCell<Vec<Chunk>>> = Rc::new(RefCell::new(Vec::new()));
        let defined = Rc::new(RefCell::new(Vec::new()));
        let moved: Rc<RefCell<Vec<BoxMove>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = {
            let out = Rc::clone(&out);
            state
                .create_function(move |_, (bytes, other): (LuaString, bool)| {
                    out.borrow_mut().push(Chunk {
                        text: bytes.as_bytes().to_vec(),
                        other,
                    });
                    Ok(())
                })
                .expect("a closure taking one string is a valid function")
        };
        let enable = {
            let defined = Rc::clone(&defined);
            state
                .create_function(move |_, (prefix, name): (LuaString, LuaString)| {
                    let prefix = prefix.to_str()?;
                    let name = name.to_str()?;
                    defined
                        .borrow_mut()
                        .push((prefix.to_string(), name.to_string()));
                    Ok(())
                })
                .expect("a closure taking two strings is a valid function")
        };
        let modules = Rc::new(index(roots));
        let find = {
            let modules = Rc::clone(&modules);
            state
            .create_function(move |_, name: LuaString| {
                let Ok(name) = name.to_str() else {
                    return Ok(None);
                };
                let stem = name.replace('.', "/");
                let found = modules
                    .get(&format!("{stem}.lua"))
                    .or_else(|| modules.get(&format!("{stem}/init.lua")));
                Ok(found.map(|path| path.to_string_lossy().into_owned()))
            })
            .expect("a closure taking one string is a valid function")
        };
        // `kpse.find_file` is how pgf's Lua half asks the trees for a
        // module by path -- `pgf/gd/trees` with kind `lua` -- so the same
        // index answers, with the extension the caller said.
        let find_file = {
            let modules = modules.clone();
            state
                .create_function(move |_, (name, kind): (LuaString, Option<LuaString>)| {
                    let Ok(name) = name.to_str() else {
                        return Ok(None);
                    };
                    let kind = kind
                        .and_then(|k| k.to_str().map(|k| k.to_string()).ok())
                        .unwrap_or_else(|| "lua".to_string());
                    let found = modules
                        .get(name.as_ref() as &str)
                        .or_else(|| modules.get(&format!("{name}.{kind}")));
                    Ok(found.map(|path| path.to_string_lossy().into_owned()))
                })
                .expect("a closure taking two strings is a valid function")
        };
        let mut boxes = Vec::with_capacity(4);
        for kind in 0..4u8 {
            let moved = Rc::clone(&moved);
            let function = state
                .create_function(move |_, (a, b): (u32, Option<u32>)| {
                    let handle = b.unwrap_or(0);
                    let register = u16::try_from(a).unwrap_or(0);
                    moved.borrow_mut().push(match kind {
                        0 => BoxMove::Read { register, handle },
                        1 => BoxMove::Copy { from: a, to: handle },
                        2 => BoxMove::Write { register, handle },
                        _ => BoxMove::Clear { register },
                    });
                    Ok(())
                })
                .expect("a closure taking two numbers is a valid function");
            boxes.push(function);
        }
        state
            .load(TEX_LIBRARY)
            .set_name("=tex")
            .call::<()>((
                sink,
                enable,
                find,
                find_file,
                boxes[0].clone(),
                boxes[1].clone(),
                boxes[2].clone(),
                boxes[3].clone(),
            ))
            .expect("the tex library is the one this crate writes");
        Lua {
            state,
            out,
            defined,
            moved,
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
        self.state
            .load(code)
            .set_name("\\directlua")
            .exec()
            .map_err(|error| Error::Raised(error.to_string()))?;
        Ok(Output {
            chunks: core::mem::take(&mut *self.out.borrow_mut()),
            primitives: core::mem::take(&mut *self.defined.borrow_mut()),
            boxes: core::mem::take(&mut *self.moved.borrow_mut()),
        })
    }
}
