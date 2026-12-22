//! The host boundary for the LuaTeX libraries that live in this crate.
//!
//! `prelum-lua` owns the Lua interpreter and the pure-Rust parts of the
//! LuaTeX surface (`node`, `token`, tables, conversions).  Anything that
//! touches the engine's eqtb, input scanner, output list or PDF back end is
//! behind [`Host`].  With no host installed (the default for `Lua::new()`
//! and `Lua::with_roots()`) those operations fail with a deterministic
//! "requires a host hook" error instead of pretending to succeed and
//! silently dropping data.

use core::fmt;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// The host cell shared by the interpreter and the LuaTeX libraries.
pub(crate) type SharedHost = Rc<RefCell<Box<dyn Host>>>;

/// The deterministic error a missing host hook returns.
pub(crate) fn no_host(op: &str) -> String {
    format!("prelum-lua: {op} requires a host hook (none installed)")
}

/// Which TeX register array or table a `tex.*` accessor addresses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TexKind {
    Count,
    Dimen,
    Attribute,
    Skip,
    MuSkip,
    Glue,
    MuGlue,
    Toks,
    Box,
    Catcode,
    Lccode,
    Uccode,
    Sfcode,
    Mathcode,
    Delcode,
    List,
    Nest,
}

impl TexKind {
    /// The LuaTeX table name (`tex.count`, `tex.dimen`, ...).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Dimen => "dimen",
            Self::Attribute => "attribute",
            Self::Skip => "skip",
            Self::MuSkip => "muskip",
            Self::Glue => "glue",
            Self::MuGlue => "muglue",
            Self::Toks => "toks",
            Self::Box => "box",
            Self::Catcode => "catcode",
            Self::Lccode => "lccode",
            Self::Uccode => "uccode",
            Self::Sfcode => "sfcode",
            Self::Mathcode => "mathcode",
            Self::Delcode => "delcode",
            Self::List => "lists",
            Self::Nest => "nest",
        }
    }
}

/// A register key as LuaTeX accepts it: a number or a control-sequence name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TexRegister {
    Index(i64),
    Name(String),
}

impl fmt::Display for TexRegister {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Index(index) => write!(f, "{index}"),
            Self::Name(name) => f.write_str(name),
        }
    }
}

/// The four dimensions of a TeX glue specification, in scaled points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlueSpec {
    pub width: i64,
    pub stretch: i64,
    pub shrink: i64,
    pub stretch_order: i64,
    pub shrink_order: i64,
}

/// A value crossing the `tex.*` host boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TexValue {
    Int(i64),
    Glue(GlueSpec),
    String(String),
    List(Vec<TexValue>),
    Map(Vec<(String, TexValue)>),
    Nil,
}

/// One TeX token as exposed by `token.*`.
///
/// A token is plain data here; `csname` is present for control-sequence
/// tokens and `command` is a LuaTeX command id (see
/// [`crate::Lua::command_names`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenData {
    pub command: i32,
    pub index: i32,
    pub mode: i32,
    pub csname: Option<String>,
    pub active: bool,
    pub protected: bool,
}

/// A token scanner request from `token.scan_*`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenScanRequest {
    Next,
    Keyword {
        text: String,
        case_sensitive: bool,
    },
    Int,
    Float {
        exponent: bool,
    },
    Dimen {
        infinity: bool,
        mu: bool,
    },
    Glue {
        mu: bool,
    },
    Toks {
        macro_def: bool,
        expand: bool,
    },
    Code {
        allowed: u64,
    },
    String,
    Argument {
        expand: bool,
    },
    Word,
    CsName,
    Token,
    List,
}

impl TokenScanRequest {
    /// The operation name used in deterministic missing-hook errors.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Next => "token.get_next",
            Self::Keyword { .. } => "token.scan_keyword",
            Self::Int => "token.scan_int",
            Self::Float { .. } => "token.scan_float",
            Self::Dimen { .. } => "token.scan_dimen",
            Self::Glue { .. } => "token.scan_glue",
            Self::Toks { .. } => "token.scan_toks",
            Self::Code { .. } => "token.scan_code",
            Self::String => "token.scan_string",
            Self::Argument { .. } => "token.scan_argument",
            Self::Word => "token.scan_word",
            Self::CsName => "token.scan_csname",
            Self::Token => "token.scan_token",
            Self::List => "token.scan_list",
        }
    }
}

/// What a host's scanner hook returns.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenScanValue {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(Vec<u8>),
    Token(TokenData),
    Tokens(Vec<TokenData>),
    Glue(GlueSpec),
    Dimen { value: i64, order: i64 },
    List(Option<u32>),
}

/// A node field value in the pure-Rust node representation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeFieldValue {
    Int(i64),
    String(String),
    NodeList(u32),
}

/// A node snapshot handed to a host hook (for example `node.write`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeSnapshot {
    pub id: u32,
    pub node_type: i32,
    pub subtype: i32,
    pub fields: BTreeMap<String, NodeFieldValue>,
    pub attributes: Vec<(i64, i64)>,
}

/// Options for the engine-dependent `node.hpack` / `node.vpack` hooks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodePackSpec {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub depth: Option<i64>,
    pub direction: Option<i64>,
    pub attr: Option<u32>,
    pub subtype: Option<i64>,
    pub exact: bool,
}

/// A value crossing the `pdf.*` host boundary.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PdfValue {
    #[default]
    Nil,
    Bool(bool),
    Int(i64),
    Number(f64),
    String(Vec<u8>),
    List(Vec<PdfValue>),
    Map(Vec<(String, PdfValue)>),
}

/// A value crossing the registered-callback invocation boundary.
#[derive(Clone, Debug, PartialEq)]
pub enum CallbackValue {
    Nil,
    Bool(bool),
    Int(i64),
    Number(f64),
    String(Vec<u8>),
    Node(u32),
    Token(TokenData),
    List(Vec<CallbackValue>),
    Map(Vec<(String, CallbackValue)>),
}

/// How a Lua callback name is registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackState {
    /// A Lua function was installed.
    Function,
    /// A boolean was installed (LuaTeX supports `true`/`false` here).
    Boolean(bool),
}

/// Host hooks for engine-dependent LuaTeX library operations.
///
/// Every method has a deterministic error default.  A host (normally
/// `prelum-expand`/`prelum-cli`) overrides only what it can implement.
pub trait Host {
    fn tex_get(&mut self, kind: TexKind, register: &TexRegister) -> Result<TexValue, String> {
        Err(no_host(&format!("tex.{}({register})", kind.name())))
    }

    /// `tex.get(name)` for an eqtb name the register tables do not spell.
    fn tex_get_named(&mut self, name: &str) -> Result<TexValue, String> {
        Err(no_host(&format!("tex.get({name})")))
    }

    /// `tex.set(name, value)` for an eqtb name the register tables do not spell.
    fn tex_set_named(&mut self, name: &str, _value: TexValue) -> Result<(), String> {
        Err(no_host(&format!("tex.set({name})")))
    }

    /// A `tex.*` operation with no dedicated argument shape.
    fn tex_call(&mut self, name: &str, _args: &[TexValue]) -> Result<TexValue, String> {
        Err(no_host(&format!("tex.{name}")))
    }

    fn tex_set(
        &mut self,
        kind: TexKind,
        register: &TexRegister,
        _value: TexValue,
    ) -> Result<(), String> {
        Err(no_host(&format!("tex.{}[{}]=", kind.name(), register)))
    }

    fn tex_set_global(
        &mut self,
        kind: TexKind,
        register: &TexRegister,
        value: TexValue,
        _global: bool,
        _protected: bool,
    ) -> Result<(), String> {
        self.tex_set(kind, register, value)
    }

    fn tex_hashtokens(&mut self) -> Result<Vec<String>, String> {
        Err(no_host("tex.hashtokens"))
    }

    fn tex_primitives(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn tex_extraprimitives(&mut self, _groups: &[String]) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn tex_get_math(&mut self, param: &str, style: &str) -> Result<TexValue, String> {
        Err(no_host(&format!("tex.getmath({param},{style})")))
    }

    fn tex_set_math(&mut self, param: &str, style: &str, _value: i64) -> Result<(), String> {
        Err(no_host(&format!("tex.setmath({param},{style})")))
    }

    fn tex_forcehmode(&mut self, _leave_hmode: bool) -> Result<i64, String> {
        Err(no_host("tex.forcehmode"))
    }

    fn tex_show_context(&mut self) -> Result<(), String> {
        Err(no_host("tex.show_context"))
    }

    fn tex_get_local_level(&mut self) -> Result<i64, String> {
        Err(no_host("tex.getlocallevel"))
    }

    fn tex_get_page_state(&mut self) -> Result<i64, String> {
        Err(no_host("tex.getpagestate"))
    }

    fn tex_runtoks(
        &mut self,
        _register: &TexRegister,
        _grouped: bool,
    ) -> Result<(), String> {
        Err(no_host("tex.runtoks"))
    }

    fn tex_runtoks_begin(&mut self) -> Result<(), String> {
        Err(no_host("tex.runtoks"))
    }

    fn tex_runtoks_end(&mut self) -> Result<(), String> {
        Err(no_host("tex.runtoks"))
    }

    fn tex_quittoks(&mut self) -> Result<(), String> {
        Err(no_host("tex.quittoks"))
    }

    fn tex_synctex(&mut self, name: &str, _arg: Option<i64>) -> Result<i64, String> {
        Err(no_host(&format!("tex.{name}")))
    }

    fn token_lookup(&mut self, _name: &str) -> Result<Option<TokenData>, String> {
        Ok(None)
    }

    fn token_get_macro(&mut self, name: &str, _global: bool) -> Result<Option<String>, String> {
        Err(no_host(&format!("token.get_macro({name})")))
    }

    fn token_get_meaning(&mut self, name: &str) -> Result<Option<String>, String> {
        Err(no_host(&format!("token.get_meaning({name})")))
    }

    fn token_set_macro(
        &mut self,
        name: &str,
        _value: &str,
        _global: bool,
    ) -> Result<(), String> {
        Err(no_host(&format!("token.set_macro({name})")))
    }

    fn token_set_char(&mut self, name: &str, _value: i64, _global: bool) -> Result<(), String> {
        Err(no_host(&format!("token.set_char({name})")))
    }

    fn token_set_lua(
        &mut self,
        name: &str,
        _index: i64,
        _global: bool,
        _protected: bool,
    ) -> Result<(), String> {
        Err(no_host(&format!("token.set_lua({name})")))
    }

    fn token_is_defined(&mut self, name: &str, _global: bool) -> Result<bool, String> {
        Err(no_host(&format!("token.is_defined({name})")))
    }

    fn token_scan(&mut self, request: &TokenScanRequest) -> Result<TokenScanValue, String> {
        Err(no_host(request.name()))
    }

    fn token_get_next(&mut self) -> Result<Option<TokenData>, String> {
        Err(no_host("token.get_next"))
    }

    fn token_put_next(&mut self, _tokens: &[TokenData]) -> Result<(), String> {
        Err(no_host("token.put_next"))
    }

    fn token_expand(&mut self) -> Result<(), String> {
        Err(no_host("token.expand"))
    }

    fn node_write(&mut self, _nodes: &[NodeSnapshot]) -> Result<(), String> {
        Err(no_host("node.write"))
    }

    fn node_hpack(&mut self, _head: u32, _spec: &NodePackSpec) -> Result<u32, String> {
        Err(no_host("node.hpack"))
    }

    fn node_vpack(&mut self, _head: u32, _spec: &NodePackSpec) -> Result<u32, String> {
        Err(no_host("node.vpack"))
    }

    fn node_kerning(&mut self, _head: u32) -> Result<u32, String> {
        Err(no_host("node.kerning"))
    }

    fn node_ligaturing(&mut self, _head: u32) -> Result<u32, String> {
        Err(no_host("node.ligaturing"))
    }

    fn node_hyphenating(
        &mut self,
        _head: u32,
        _tail: Option<u32>,
    ) -> Result<(Option<u32>, Option<u32>), String> {
        Err(no_host("node.hyphenating"))
    }

    fn node_mlist_to_hlist(
        &mut self,
        _head: u32,
        _style: &str,
        _penalties: bool,
    ) -> Result<u32, String> {
        Err(no_host("node.mlist_to_hlist"))
    }

    fn node_current_attributes(&mut self) -> Result<Vec<(i64, i64)>, String> {
        Err(no_host("node.current_attr"))
    }

    fn pdf_call(&mut self, name: &str, _args: &[PdfValue]) -> Result<PdfValue, String> {
        Err(no_host(&format!("pdf.{name}")))
    }

    /// Called when `callback.register` changes a callback.
    fn callback_registered(&mut self, _name: &str, _state: Option<CallbackState>) {}
}

/// The host used when none was supplied: every engine-dependent operation
/// takes the default [`Host`] error path.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoHost;

impl Host for NoHost {}
