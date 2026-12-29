//! Lua for the LuaTeX personality.
//!
//! `\directlua{...}` hands a chunk of Lua to an interpreter and reads back
//! whatever `tex.print` wrote, as if it had been typed in the document.  It
//! is the one part of a TeX run that is not TeX: pgf's `graphdrawing`
//! library is Lua, and no amount of engine work replaces it.
//!
//! The interpreter is an external crate (`piccolo`, a stackless Lua VM in
//! pure Rust) behind the `lua` feature.  It links no C library, so the
//! feature builds on every target, `wasm32` included.
//!
//! What the engine gets is deliberately small.  `tex.print`, `tex.sprint` and
//! `tex.write` are bound, because they are how a chunk puts tokens back; the
//! `node`, `token` and `pdf` libraries are not, because nothing this engine
//! draws with needs them yet.

use core::fmt;

/// Why a chunk did not run.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Error {
    /// Built without the `lua` feature: there is no interpreter to run the
    /// chunk in.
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
    /// The node operations the chunk requested, in the order it asked for
    /// them.  A node write is a copy of the chunk's own node lists, never a
    /// pointer into the interpreter's arena; the engine applies the reported
    /// snapshots after the chunk like any other boundary report.
    pub node_ops: Vec<NodeOp>,
    /// The token registers the chunk set, as `(register, text)`.  The engine
    /// reads each text as `\toks<n>={text}` would read it, with the catcodes
    /// in force, which is why the assignment happens after the chunk.
    pub toks: Vec<(u16, String)>,
    /// The machine facts the chunk read, as `(name, value)`, in the order it
    /// read them.  `None` is an absence (an unset variable).  The engine
    /// writes one line per read into the transcript.
    pub reads: Vec<(String, Option<String>)>,
}

/// What the engine hands the interpreter before a chunk runs: the state a
/// chunk may read but not change.
///
/// This is the read side of the same boundary `Output` is the write side of.
/// A read cannot be deferred -- `tex.toks[0]` is a value inside the chunk --
/// so the engine takes a snapshot first; a write is a request, and is
/// applied afterwards.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Input {
    /// Token registers, as `\the\toks<n>` would print them, by number.
    pub toks: Vec<(u16, String)>,
    /// Machine facts a previous run recorded, by name (`os.clock`,
    /// `os.time`, `os.getenv:NAME`).  `None` is a recorded absence.  A
    /// primed interpreter answers from here instead of reading the machine,
    /// which is how a run is replayed.
    pub reads: Vec<(String, Option<String>)>,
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

/// One engine-facing node operation a chunk asked for.
///
/// The interpreter owns its own scratch node arena; a write is reported as a
/// copy (snapshots) so the engine can apply it after the chunk without the
/// chunk ever holding a pointer into engine state (ARCH-TODO §1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum NodeOp {
    /// `node.write(...)` / `node.direct.write(...)` asked to write these node
    /// chains, in the order the arguments were given.
    Write { nodes: Vec<NodeSnapshot> },
}

/// Where the bytes a chunk wrote go.
///
/// `tex.print`, `tex.sprint` and `tex.write` write the input, which TeX reads
/// back next.  `texio.write`, `texio.write_nl`, `io.write` and Lua's `print`
/// write the transcript, the log and the terminal -- logging is a report, not
/// source.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChunkDestination {
    /// The bytes are read back by TeX.
    Input,
    /// The bytes go to the log and the terminal.
    Transcript,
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
    /// The catcode `tex.cprint` asked for each character, when it named one.
    pub catcode: Option<u8>,
    /// The positive catcode table `tex.print(table, ...)` selected, when it
    /// named an initialised table.  `None` is the active table (or the
    /// detokenized `-2` selector, which `other` records).
    pub catcode_table: Option<u16>,
    /// Where the bytes go: the input or the transcript.
    pub destination: ChunkDestination,
}

/// Whether an interpreter is compiled in.
#[must_use]
pub const fn available() -> bool {
    cfg!(feature = "lua")
}

#[cfg(feature = "lua")]
mod callback;

#[cfg(feature = "lua")]
mod cattables;

#[cfg(feature = "lua")]
mod format;

pub mod host;

#[cfg(feature = "lua")]
mod luatex_data;

#[cfg(feature = "lua")]
mod node;

#[cfg(feature = "lua")]
mod pdf;

#[cfg(feature = "lua")]
mod texlib;

#[cfg(feature = "lua")]
mod tokens;

#[cfg(feature = "lua")]
mod native;

#[cfg(feature = "lua")]
mod pattern;

#[cfg(feature = "lua")]
mod roots;

#[cfg(feature = "lua")]
mod stdlib;

#[cfg(not(feature = "lua"))]
mod stub;

/// The numeric LuaTeX command id for a command name, if it exists.
///
/// `token.command_id` in Lua walks the same table; hosts that build
/// [`TokenData`] for `token.create` need the same mapping.
#[cfg(feature = "lua")]
#[must_use]
pub fn token_command_id(name: &str) -> Option<i32> {
    crate::luatex_data::COMMAND_NAMES
        .iter()
        .position(|candidate| *candidate == name)
        .map(|index| index as i32)
}

pub use host::{
    CallbackState, CallbackValue, GlueSpec, Host, NodeFieldValue, NodePackSpec, NodeSnapshot,
    NoHost, PdfValue, TexKind, TexRegister, TexValue, TokenData, TokenScanRequest,
    TokenScanValue,
};

#[cfg(feature = "lua")]
pub use native::Lua;

#[cfg(not(feature = "lua"))]
pub use stub::Lua;
