//! What a chunk can do, and what a build without the interpreter says.

use prelum_lua::{available, Error, Lua};
#[cfg(feature = "lua")]
use prelum_lua::Output;

/// Everything the chunk wrote, in order.
#[cfg(feature = "lua")]
fn text(output: &Output) -> Vec<u8> {
    output
        .chunks
        .iter()
        .flat_map(|chunk| chunk.text.iter().copied())
        .collect()
}

#[cfg(feature = "lua")]
fn run(code: &str) -> Vec<u8> {
    let output = Lua::new()
        .run(code)
        .unwrap_or_else(|error| panic!("{code} runs: {error}"));
    text(&output)
}

#[cfg(feature = "lua")]
#[test]
fn sprint_hands_its_arguments_back_without_a_separator() {
    assert_eq!(run(r#"tex.sprint("a", "b")"#), b"ab");
}

#[cfg(feature = "lua")]
#[test]
fn print_puts_each_argument_on_a_line_of_its_own() {
    assert_eq!(run(r#"tex.print("a", "b")"#), b"a\nb\n");
}

#[cfg(feature = "lua")]
#[test]
fn an_argument_is_printed_the_way_lua_prints_it() {
    // `tostring`, not a Rust conversion: a number is Lua's number, and a
    // table with a `__tostring` prints itself.
    assert_eq!(run("tex.sprint(1 + 1, 0.5)"), b"20.5");
    assert_eq!(
        run(r#"tex.sprint(setmetatable({}, {__tostring = function() return "T" end}))"#),
        b"T"
    );
}

#[cfg(feature = "lua")]
#[test]
fn the_state_survives_a_chunk() {
    let lua = Lua::new();
    lua.run("n = 41").expect("the assignment runs");
    assert_eq!(text(&lua.run("tex.sprint(n + 1)").expect("the read runs")), b"42");
}

#[cfg(feature = "lua")]
#[test]
fn a_raised_error_comes_back_with_its_message() {
    let error = Lua::new().run(r#"error("nope")"#).expect_err("it raises");
    assert!(
        error.to_string().contains("nope"),
        "the message says what went wrong: {error}"
    );
    assert!(matches!(error, Error::Raised(_)));
}

#[cfg(feature = "lua")]
#[test]
fn a_syntax_error_is_a_raised_error_and_not_a_panic() {
    assert!(matches!(Lua::new().run("x ="), Err(Error::Raised(_))));
}

#[cfg(feature = "lua")]
#[test]
fn enableprimitives_hands_the_names_back() {
    let output = Lua::new()
        .run(r#"tex.enableprimitives("pgfutil@", {"luaescapestring"})"#)
        .expect("the chunk runs");
    assert_eq!(
        output.primitives,
        vec![("pgfutil@".to_string(), "luaescapestring".to_string())]
    );
    assert_eq!(text(&output), b"");
}

#[cfg(not(feature = "lua"))]
#[test]
fn a_build_without_the_feature_has_no_interpreter() {
    assert!(!available());
    assert!(matches!(
        Lua::new().run("tex.sprint(1)"),
        Err(Error::Unavailable)
    ));
}

#[test]
fn available_agrees_with_the_feature() {
    assert_eq!(available(), cfg!(feature = "lua"));
}
