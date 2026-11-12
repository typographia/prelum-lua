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

/// What a chunk wrote, and what it asked the engine to do.
///
/// The engine applies the requests itself: a chunk cannot reach the eqtb,
/// and LuaTeX's `tex.enableprimitives` is a definition like any other.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Output {
    /// What the chunk wrote, in the order it wrote it.
    pub chunks: Vec<Chunk>,
    /// What `tex.enableprimitives` asked for, as `(prefix, name)`.
    pub primitives: Vec<(String, String)>,
    /// The box registers the chunk moved, in the order it moved them.
    pub boxes: Vec<BoxMove>,
}

/// One move of a box register a chunk asked for.
///
/// The interpreter owns the boxes, so a chunk is given an opaque handle and
/// the move is made once the chunk is done.  pgf's graph drawing needs
/// exactly two moves -- copy a node's box out, put it back later -- and this
/// is what carries them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoxMove {
    /// `tex.box[n]` was read into `handle`.
    Read { register: u16, handle: u32 },
    /// `node.copy_list(from)` is `to`.
    Copy { from: u32, to: u32 },
    /// `tex.box[n] = handle`.
    Write { register: u16, handle: u32 },
    /// `tex.box[n] = nil`.
    Clear { register: u16 },
}

/// One thing a chunk wrote, and how LuaTeX reads it back.
///
/// `tex.print` and `tex.sprint` write into the input as a line of TeX:
/// a backslash starts a control sequence and a letter is a letter.  `tex.write`
/// writes characters, which LuaTeX turns into other characters -- that is
/// why `\edef\y{\directlua{tex.write("a")}}` holds a catcode-12 `a` and
/// `\pdftexcmds` compares its version with `\ltx@onelevel@sanitize`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Chunk {
    /// The bytes written.
    pub text: Vec<u8>,
    /// Whether they are other characters, as `tex.write` writes them.
    pub other: bool,
}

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
