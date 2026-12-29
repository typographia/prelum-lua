//! The same interface with no interpreter behind it: a build without the
//! `lua` feature still compiles and still links.

use crate::{Error, Output};

/// A Lua interpreter that is not there.
///
/// The type exists so that a host can hold one without a `cfg` of its own;
/// `run` reports [`Error::Unavailable`], and the engine reports the
/// `\directlua` chunk as unrun.
pub struct Lua;

impl Default for Lua {
    fn default() -> Lua {
        Lua::new()
    }
}

impl Lua {
    /// Nothing to build, so nothing can fail.
    #[must_use]
    pub const fn new() -> Lua {
        Lua
    }

    /// Always [`Error::Unavailable`].
    ///
    /// # Errors
    ///
    /// Always.
    pub fn run(&self, _code: &str) -> Result<Output, Error> {
        Err(Error::Unavailable)
    }

    /// Always [`Error::Unavailable`].
    ///
    /// # Errors
    ///
    /// Always.
    pub fn run_with_scanner(
        &self,
        _code: &str,
        _scanner: &mut dyn FnMut(
            &crate::host::TokenScanRequest,
        ) -> Result<crate::host::TokenScanValue, String>,
    ) -> Result<Output, Error> {
        Err(Error::Unavailable)
    }

    /// Always [`Error::Unavailable`].
    ///
    /// # Errors
    ///
    /// Always.
    pub fn run_function_with_scanner(
        &self,
        _id: i32,
        _bytecode: bool,
        _scanner: &mut dyn FnMut(
            &crate::host::TokenScanRequest,
        ) -> Result<crate::host::TokenScanValue, String>,
    ) -> Result<Output, Error> {
        Err(Error::Unavailable)
    }

    /// Hand the interpreter the state a chunk may read.  Without an
    /// interpreter there is nothing to hand it to, and nothing reads it.
    pub fn prime(&mut self, _input: &crate::Input) {}
}
