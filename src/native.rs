//! The interpreter itself: `mlua`, with Lua 5.4 compiled in.

use core::cell::RefCell;
use std::rc::Rc;

use mlua::{Lua as State, LuaString};

use crate::Error;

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
local sink = ...
__prelum_sink = nil
tex = tex or {}
local function emit(value)
  sink(tostring(value))
end
function tex.print(...)
  for i = 1, select('#', ...) do
    emit((select(i, ...)))
    sink("\n")
  end
end
function tex.sprint(...)
  for i = 1, select('#', ...) do
    emit((select(i, ...)))
  end
end
tex.write = tex.sprint
"#;

/// A Lua interpreter, holding the `tex` library.
pub struct Lua {
    state: State,
    /// What the chunk wrote, in the order it wrote it.  Shared with the
    /// `sink` closure the library calls.
    out: Rc<RefCell<Vec<u8>>>,
}

impl Default for Lua {
    fn default() -> Lua {
        Lua::new()
    }
}

impl Lua {
    /// A fresh interpreter, with `tex` bound.
    ///
    /// # Panics
    ///
    /// Only when Lua cannot allocate its own state, which is a host failure
    /// and not a document's: nothing here reads the document.
    #[must_use]
    pub fn new() -> Lua {
        let state = State::new();
        let out = Rc::new(RefCell::new(Vec::new()));
        let sink = {
            let out = Rc::clone(&out);
            state
                .create_function(move |_, bytes: LuaString| {
                    out.borrow_mut().extend_from_slice(&bytes.as_bytes());
                    Ok(())
                })
                .expect("a closure taking one string is a valid function")
        };
        state
            .load(TEX_LIBRARY)
            .set_name("=tex")
            .call::<()>(sink)
            .expect("the tex library is the one this crate writes");
        Lua { state, out }
    }

    /// Run a chunk and take back what it wrote.
    ///
    /// # Errors
    ///
    /// [`Error::Raised`] carries Lua's own message -- a syntax error, or a
    /// runtime one -- with the name `\directlua` and the line.
    pub fn run(&self, code: &str) -> Result<Vec<u8>, Error> {
        self.out.borrow_mut().clear();
        self.state
            .load(code)
            .set_name("\\directlua")
            .exec()
            .map_err(|error| Error::Raised(error.to_string()))?;
        Ok(core::mem::take(&mut *self.out.borrow_mut()))
    }
}
