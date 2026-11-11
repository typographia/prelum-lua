//! Lua for the LuaTeX personality.
//!
//! `\directlua{...}` hands a chunk of Lua to an interpreter and reads back
//! whatever `tex.print` wrote, as if it had been typed in the document.  It
//! is the one part of a TeX run that is not TeX: pgf's `graphdrawing`
//! library is Lua, and no amount of engine work replaces it.
//!
//! The interpreter is an external crate (`mlua`, with Lua 5.4 compiled in)
//! behind the `lua` feature.  It links a C library, so the feature is
//! native-only: a `wasm32` build compiles this crate with the same API and
//! [`Error::Unavailable`] from `run`, which is what keeps the rest of the
//! workspace building for the browser.
//!
//! What the engine gets is deliberately small.  `tex.print`, `tex.sprint` and
//! `tex.write` are bound, because they are how a chunk puts tokens back; the
//! `node`, `token` and `pdf` libraries are not, because nothing this engine
//! draws with needs them yet.

use core::fmt;

/// Why a chunk did not run.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Error {
    /// Built without the `lua` feature, or for `wasm32`: there is no
    /// interpreter to run the chunk in.
    Unavailable,
    /// The chunk raised.  The message is Lua's own, with the chunk name and
    /// the line it failed on.
    Raised(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("this build has no Lua"),
            Self::Raised(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

/// Whether an interpreter is compiled in.
#[must_use]
pub const fn available() -> bool {
    cfg!(all(feature = "lua", not(target_arch = "wasm32")))
}

#[cfg(all(feature = "lua", not(target_arch = "wasm32")))]
mod native;

#[cfg(not(all(feature = "lua", not(target_arch = "wasm32"))))]
mod stub;

#[cfg(all(feature = "lua", not(target_arch = "wasm32")))]
pub use native::Lua;

#[cfg(not(all(feature = "lua", not(target_arch = "wasm32"))))]
pub use stub::Lua;
