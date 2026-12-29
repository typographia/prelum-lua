//! What a chunk can do, and what a build without the interpreter says.

use prelum_lua::{available, Error, Lua};
#[cfg(feature = "lua")]
use prelum_lua::{ChunkDestination, Output};

/// Everything the chunk wrote for the input, in order: what TeX reads back.
#[cfg(feature = "lua")]
fn text(output: &Output) -> Vec<u8> {
    output
        .chunks
        .iter()
        .filter(|chunk| chunk.destination == ChunkDestination::Input)
        .flat_map(|chunk| chunk.text.iter().copied())
        .collect()
}

/// Everything the chunk wrote for the transcript, in order: what the log and
/// the terminal see.
#[cfg(feature = "lua")]
fn transcript(output: &Output) -> Vec<u8> {
    output
        .chunks
        .iter()
        .filter(|chunk| chunk.destination == ChunkDestination::Transcript)
        .flat_map(|chunk| chunk.text.iter().copied())
        .collect()
}

/// The transcript of a chunk, run from source.
#[cfg(feature = "lua")]
fn transcript_of(code: &str) -> Vec<u8> {
    let output = Lua::new()
        .run(code)
        .unwrap_or_else(|error| panic!("{code} runs: {error}"));
    transcript(&output)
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
    assert_eq!(run("tex.sprint(1 + 1) tex.sprint(0.5)"), b"20.5");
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
    assert_eq!(
        text(&lua.run("tex.sprint(n + 1)").expect("the read runs")),
        b"42"
    );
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

#[cfg(feature = "lua")]
#[test]
fn find_searches_plain_and_pattern_strings() {
    assert_eq!(
        run(r#"local a, b = string.find("hello world", "wor") tex.sprint(tostring(a), tostring(b))"#),
        b"79"
    );
    // No specials means the plain path, and it still returns positions.
    assert_eq!(
        run(r#"local a, b = string.find("a.b", ".", 1, true) tex.sprint(tostring(a), tostring(b))"#),
        b"22"
    );
    assert_eq!(
        run(r#"local a, b = string.find("hello", "l+") tex.sprint(tostring(a), tostring(b))"#),
        b"34"
    );
    assert_eq!(
        run(r#"tex.sprint(string.find("abc", "x") == nil)"#),
        b"true"
    );
}

#[cfg(feature = "lua")]
#[test]
fn match_returns_the_captures() {
    assert_eq!(
        run(r#"tex.sprint(string.match("key=val", "(%w+)=(%w+)"))"#),
        b"keyval"
    );
    assert_eq!(
        run(r#"tex.sprint(string.match("(x (y) z)", "%b()"))"#),
        b"(x (y) z)"
    );
    // A frontier item: a word starting at the beginning of a word.
    assert_eq!(
        run(r#"tex.sprint(string.match("THE (quick) fox", "%f[%a]%a+"))"#),
        b"THE"
    );
    assert_eq!(
        run(r#"tex.sprint(string.match("  trimmed  ", "^%s*(.-)%s*$"))"#),
        b"trimmed"
    );
}

#[cfg(feature = "lua")]
#[test]
fn gmatch_iterates_the_matches() {
    assert_eq!(
        run(r#"local parts = {} for w in string.gmatch("a b c", "%a+") do parts[#parts+1] = w end tex.sprint(table.concat(parts, ","))"#),
        b"a,b,c"
    );
    assert_eq!(
        run(r#"local n = 0 for _ in string.gmatch("aaa", "a") do n = n + 1 end tex.sprint(n)"#),
        b"3"
    );
}

#[cfg(feature = "lua")]
#[test]
fn gsub_replaces_with_a_string_a_function_and_a_table() {
    assert_eq!(
        run(r#"tex.sprint(string.gsub("hello world", "(%w+)", "<%1>"))"#),
        b"<hello> <world>2"
    );
    assert_eq!(run(r#"tex.sprint(string.gsub("abc", "", "-"))"#), b"-a-b-c-4");
    assert_eq!(
        run(r#"tex.sprint(string.gsub("abc", "%a", function(c) return c:upper() end))"#),
        b"ABC3"
    );
    assert_eq!(
        run(r#"tex.sprint((string.gsub("$name is $age", "%$(%w+)", {name = "Bob", age = 42})))"#),
        b"Bob is 42"
    );
    // A nil from the function keeps the match; it still counts as a match.
    assert_eq!(
        run(r#"tex.sprint(string.gsub("ab", "%a", function() return nil end))"#),
        b"ab2"
    );
    assert_eq!(
        run(r#"tex.sprint(string.gsub("abc", "%a", "%0%0", 2))"#),
        b"aabbc2"
    );
}

#[cfg(feature = "lua")]
#[test]
fn rep_repeats_with_a_separator() {
    assert_eq!(run(r#"tex.sprint(string.rep("ab", 3, "-"))"#), b"ab-ab-ab");
    assert_eq!(run(r#"tex.sprint(string.rep("x", 0))"#), b"");
}

#[cfg(feature = "lua")]
#[test]
fn a_malformed_pattern_is_an_error() {
    let error = Lua::new()
        .run(r#"string.find("a", "%")"#)
        .expect_err("it raises");
    assert!(error.to_string().contains("malformed pattern"), "{error}");
}

#[cfg(feature = "lua")]
#[test]
fn format_writes_the_printf_conversions() {
    assert_eq!(
        run(r#"tex.sprint(string.format("%d/%s/%.2f", 42, "x", 3.14159))"#),
        b"42/x/3.14"
    );
    assert_eq!(
        run(r#"tex.sprint(string.format("%.12fpt", 1.5))"#),
        b"1.500000000000pt"
    );
    assert_eq!(
        run(r#"tex.sprint(string.format("[%5.2f]", 3.14159))"#),
        b"[ 3.14]"
    );
    assert_eq!(run(r#"tex.sprint(string.format("%-5d|", 42))"#), b"42   |");
    assert_eq!(run(r#"tex.sprint(string.format("%+03d", 7))"#), b"+07");
    assert_eq!(
        run(r#"tex.sprint(string.format("%x %X %o", 255, 255, 8))"#),
        b"ff FF 10"
    );
    assert_eq!(
        run(r#"tex.sprint(string.format("%e", 12345.678))"#),
        b"1.234568e+04"
    );
    assert_eq!(run(r#"tex.sprint(string.format("%g", 0.0001))"#), b"0.0001");
    assert_eq!(run(r#"tex.sprint(string.format("%g", 0.00001))"#), b"1e-05");
    assert_eq!(
        run(r#"tex.sprint(string.format("%5.1s|", "abcdef"))"#),
        b"    a|"
    );
    assert_eq!(
        run(r#"tex.sprint(string.format("%q", "a\"b"))"#),
        b"\"a\\\"b\""
    );
    assert_eq!(run(r#"tex.sprint(string.format("%q", 2))"#), b"2");
    assert_eq!(run(r#"tex.sprint(string.format("%a", 1))"#), b"0x1p+0");
    assert_eq!(run(r#"tex.sprint(string.format("%%"))"#), b"%");
}

#[cfg(feature = "lua")]
#[test]
fn os_answers_with_the_utc_calendar() {
    assert_eq!(
        run(r#"tex.sprint(os.time({year = 2000, month = 1, day = 1, hour = 0}))"#),
        b"946684800"
    );
    assert_eq!(run(r#"tex.sprint(os.date("%Y-%m-%d", 0))"#), b"1970-01-01");
    assert_eq!(run(r#"tex.sprint(os.date("%A", 0))"#), b"Thursday");
    assert_eq!(run(r#"tex.sprint(os.date("*t", 86400).day)"#), b"2");
    assert_eq!(run(r#"tex.sprint(os.difftime(100, 58))"#), b"42");
    assert_eq!(run(r#"tex.sprint(type(os.clock()))"#), b"number");
    assert_eq!(
        run(r#"tex.sprint(os.getenv("PRELUML_TEST_SURELY_UNSET_VARIABLE") == nil)"#),
        b"true"
    );
}

#[cfg(feature = "lua")]
#[test]
fn utf8_counts_and_builds_code_points() {
    assert_eq!(run(r#"tex.sprint(utf8.len("h\u{e9}llo"))"#), b"5");
    assert_eq!(run(r#"tex.sprint(utf8.char(72, 233))"#), "H\u{e9}".as_bytes());
    assert_eq!(run(r#"tex.sprint(utf8.codepoint("\u{e9}"))"#), b"233");
    assert_eq!(run(r#"tex.sprint(utf8.offset("h\u{e9}llo", 2))"#), b"2");
    assert_eq!(
        run(r#"local out = {} for p, c in utf8.codes("h\u{e9}") do out[#out+1] = p .. ":" .. c end tex.sprint(table.concat(out, " "))"#),
        b"1:104 2:233"
    );
}

#[cfg(feature = "lua")]
#[test]
fn load_compiles_a_string_chunk() {
    assert_eq!(run(r#"tex.sprint(load("return 1 + 1")())"#), b"2");
    // A 5.1 name LuaTeX answers to as well.
    assert_eq!(run(r#"tex.sprint(loadstring("return 6 * 7")())"#), b"42");
    assert_eq!(
        run(r#"local chunk, message = load("this is not lua") tex.sprint(chunk == nil, type(message))"#),
        b"truestring"
    );
}

#[cfg(feature = "lua")]
#[test]
fn package_config_and_lua_iterators_keep_their_lua_contracts() {
    assert_eq!(run(r#"tex.sprint(package.config:sub(1, 1))"#), b"/");
    let output = run(
        r#"
local name = "pgf.gd.trees"
local sep = package.config:sub(1, 1)
tex.sprint((name:gsub("%.", sep)))
"#,
    );
    assert_eq!(output, b"pgf/gd/trees");

    let output = run(
        r##"
local it, state, control = ipairs({10})
local pit, pstate, pcontrol = pairs({a = 1})
tex.sprint(
  tostring(select("#", ipairs({}))), "|", type(it), "|", type(state), "|", control, "|",
  tostring(select("#", pairs({}))), "|", type(pit), "|", type(pstate), "|", tostring(pcontrol)
)
"##,
    );
    assert_eq!(
        output,
        b"3|function|table|0|3|function|table|nil"
    );
}

#[cfg(feature = "lua")]
#[test]
fn lua_tex_surface_is_there() {
    // LuaTeX keeps the 5.1 `math.pow`, and the pgf spring layouts call it.
    assert_eq!(run(r#"tex.sprint(math.pow(2, 10))"#), b"1024");
    // It also keeps `math.atan2(y, x)`, which pgf's graph drawing calls.
    assert_eq!(
        run(r#"tex.sprint(math.atan2(1, 1) == math.pi / 4, "|", math.atan2(0, -1) == math.pi)"#),
        b"true|true"
    );
}

#[cfg(feature = "lua")]
#[test]
fn luatex_string_extensions_follow_the_reference() {
    assert_eq!(
        run(r#"local out = {} for b in string.bytes("AB") do out[#out + 1] = tostring(b) end tex.sprint(table.concat(out, ","))"#),
        b"65,66"
    );
    assert_eq!(
        run(r#"local out = {} for a, b in string.bytepairs("ABC") do out[#out + 1] = a .. ":" .. tostring(b) end tex.sprint(table.concat(out, ","))"#),
        b"65:66,67:nil"
    );
    assert_eq!(
        run(r#"local out = {} for c in string.characters("a" .. string.char(0xC3, 0xA9)) do out[#out + 1] = c end tex.sprint(tostring(#out), ",", out[1], ",", string.byte(out[2]), ",", string.byte(out[3]))"#),
        b"3,a,195,169"
    );
    assert_eq!(
        run(r#"local out = {} for a, b in string.characterpairs("ABC") do out[#out + 1] = a .. ":" .. b end tex.sprint(table.concat(out, ","))"#),
        b"A:B,C:"
    );
    assert_eq!(
        run(r#"local out = {} for c in string.utfcharacters("h" .. string.char(0xC3, 0xA9) .. string.char(255) .. "b") do out[#out + 1] = c end tex.sprint(tostring(#out), "|", out[2], "|", out[3] == string.char(0xEF, 0xBF, 0xBD), "|", out[4])"#),
        "4|\u{e9}|true|b".as_bytes()
    );
    assert_eq!(
        run(r#"local out = {} for v in string.utfvalues("h" .. string.char(0xC3, 0xA9)) do out[#out + 1] = tostring(v) end tex.sprint(table.concat(out, ","))"#),
        b"104,233"
    );
    assert_eq!(
        run(r#"local out = {} for v in string.utfvalues(string.char(255)) do out[#out + 1] = tostring(v) end tex.sprint(table.concat(out, ","))"#),
        b"65533"
    );
    assert_eq!(
        run(r#"tex.sprint(string.utfcharacter(72, 233))"#),
        "H\u{e9}".as_bytes()
    );
    assert_eq!(
        run(r#"tex.sprint(string.utfcharacter(0x110000, 65))"#),
        b"A"
    );
    assert_eq!(
        run(r#"local a, b = string.utfvalue("h" .. string.char(0xC3, 0xA9)) tex.sprint(tostring(a), ",", tostring(b))"#),
        b"104,233"
    );
    assert_eq!(
        run(r#"tex.sprint(string.utfvalue(string.char(0xF0, 0x9F, 0xA6, 0x80)))"#),
        b"129408"
    );
    assert_eq!(
        run(r#"tex.sprint(string.utflength("h" .. string.char(0xC3, 0xA9)))"#),
        b"2"
    );
    assert_eq!(
        run(r#"local t = string.bytetable("AB") tex.sprint(tostring(#t), ",", t[1], ",", t[2])"#),
        b"2,65,66"
    );
    assert_eq!(
        run(r#"tex.sprint(table.concat(string.explode("  a  b "), "|"))"#),
        b"a|b"
    );
    assert_eq!(
        run(r#"tex.sprint(table.concat(string.explode("  a  b ", " +"), "|"))"#),
        b"a|b"
    );
    assert_eq!(
        run(r#"tex.sprint(table.concat(string.explode("a:b:", ":"), "|"))"#),
        b"a|b|"
    );
    assert_eq!(
        run(r#"tex.sprint(table.concat(string.explode("ab", ""), "|"))"#),
        b"a|b"
    );
    assert_eq!(
        run(r#"local t = string.explode("") tex.sprint(tostring(#t), ",", t[1] == "")"#),
        b"1,true"
    );
}

#[cfg(feature = "lua")]
#[test]
fn tex_output_catcode_tables_and_token_text() {
    let output = Lua::new()
        .run(r#"tex.sprint(-2, "a b")"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"a b");
    assert!(output.chunks[0].other);

    let output = Lua::new()
        .run(r#"tex.sprint(-1, "x")"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"x");
    assert!(!output.chunks[0].other);

    let output = Lua::new()
        .run(r#"tex.print(-2, "a", "b")"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"a\nb\n");
    assert!(output.chunks.iter().all(|chunk| chunk.other));

    assert_eq!(run(r#"tex.sprint(-2)"#), b"-2");

    let output = Lua::new()
        .run(r#"tex.cprint(12, "a b")"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"a b");
    assert!(output.chunks[0].other);
    assert_eq!(run(r#"tex.cprint(12, {"a", 1})"#), b"a1");

    let output = Lua::new()
        .run(r#"tex.tprint({-2, "a b"}, {-1, "c"})"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"a bc");
    assert_eq!(output.chunks.len(), 2);
    assert!(output.chunks[0].other);
    assert!(!output.chunks[1].other);

    let output = Lua::new()
        .run(r#"tex.sprint(-2, token.create(string.byte('{')), "x", token.create(string.byte('}')))"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"{x}");
    assert_eq!(output.chunks.len(), 3);
    assert!(!output.chunks[0].other);
    assert!(output.chunks[1].other);
    assert!(!output.chunks[2].other);
    assert_eq!(run(r#"tex.sprint(token.create("foo"))"#), b"\\foo");
}

#[cfg(feature = "lua")]
#[test]
fn texio_combined_target_and_single_argument_text() {
    assert_eq!(
        transcript_of(r#"texio.write_nl("term and log", "msg")"#),
        b"msg\n"
    );
    assert_eq!(transcript_of(r#"texio.write_nl("log")"#), b"log\n");
    assert_eq!(transcript_of(r#"texio.write("none")"#), b"none");
}

#[cfg(feature = "lua")]
#[test]
fn print_selectors_cover_positive_tables_and_invalid_fallback() {
    let lua = Lua::new();
    // An invalid positive table id is consumed as a selector and falls back
    // to the active table.
    let output = lua.run(r#"tex.sprint(9, "x")"#).expect("selector runs");
    assert_eq!(text(&output), b"x");
    assert_eq!(output.chunks[0].catcode_table, None);
    assert!(!output.chunks[0].other);

    let output = lua
        .run(r#"tex.print(9, "x", "y")"#)
        .expect("print selector runs");
    assert_eq!(text(&output), b"x\ny\n");
    assert_eq!(output.chunks.len(), 1);
    assert_eq!(output.chunks[0].catcode_table, None);

    // A single numeric argument is a value, not a selector.
    assert_eq!(run(r#"tex.print(5)"#), b"5\n");

    let output = lua
        .run(r#"tex.sprint(-2, "a b")"#)
        .expect("detokenized selector runs");
    assert!(output.chunks[0].other);
    assert_eq!(output.chunks[0].catcode_table, None);
    let output = lua
        .run(r#"tex.sprint(-1, "a")"#)
        .expect("active selector runs");
    assert!(!output.chunks[0].other);
    assert_eq!(output.chunks[0].catcode_table, None);
    let output = lua
        .run(r#"tex.sprint(-3, "a")"#)
        .expect("invalid selector falls back");
    assert_eq!(text(&output), b"a");
    assert!(!output.chunks[0].other);
    assert_eq!(output.chunks[0].catcode_table, None);

    // Once a table is materialised, the selector carries its id.
    let output = lua
        .run(r#"tex.setcatcode(1, 65, 12) tex.sprint(1, "abc")"#)
        .expect("positive table selector runs");
    assert_eq!(text(&output), b"abc");
    let last = output.chunks.last().expect("a chunk");
    assert_eq!(last.catcode_table, Some(1));
    assert!(!last.other);

    let output = lua
        .run(r#"tex.tprint({1, "x"}, {-2, "y"}, {9, "z"})"#)
        .expect("tprint selectors run");
    assert_eq!(text(&output), b"xyz");
    assert_eq!(output.chunks[0].catcode_table, Some(1));
    assert!(output.chunks[1].other);
    assert_eq!(output.chunks[2].catcode_table, None);

    // `tex.cprint` selects a catcode, not a catcode table.
    let output = lua
        .run(r#"tex.cprint(12, "a") tex.cprint(10, "b")"#)
        .expect("cprint runs");
    assert!(output.chunks[0].other);
    assert!(!output.chunks[1].other);
}

#[cfg(feature = "lua")]
#[test]
fn print_and_write_accept_table_arrays_and_stop_at_non_printable() {
    assert_eq!(run(r#"tex.sprint({"a", "b", 3})"#), b"ab3");
    assert_eq!(run(r#"tex.sprint({"a", true, "b"})"#), b"a");
    assert_eq!(run(r#"tex.print({"a", "b"})"#), b"a\nb\n");
    let output = Lua::new()
        .run(r#"tex.write({"a", 2, "b"})"#)
        .expect("write table array runs");
    assert_eq!(text(&output), b"a2b");
    assert!(output.chunks.iter().all(|chunk| chunk.other));
}

#[cfg(feature = "lua")]
#[test]
fn catcode_table_arguments_validate_and_stay_bounded() {
    let lua = Lua::new();
    let output = lua
        .run(
            r#"
tex.setcatcode(1, 65, 12)
tex.setcatcode("global", 1, 0xFEFF, 11)
tex.sprint(
  tostring(tex.getcatcode(1, 65)), ",",
  tostring(tex.getcatcode(1, 97)), ",",
  tostring(tex.getcatcode(1, 0xFEFF))
)
"#,
        )
        .expect("catcode table get/set runs");
    assert_eq!(text(&output), b"12,11,11");

    let message = Lua::new()
        .run(r#"tex.getcatcode(65)"#)
        .expect_err("the active table still needs the host")
        .to_string();
    assert!(message.contains("requires a host hook"), "{message}");

    let cases = [
        (r#"tex.setcatcode(1, 65, 16)"#, "incorrect character value 16"),
        (r#"tex.setcatcode(1, -1, 12)"#, "incorrect character value -1"),
        (r#"tex.setcatcode(-1, 65, 12)"#, "incorrect catcode table value -1"),
        (r#"tex.setcatcode(32768, 65, 12)"#, "incorrect catcode table value 32768"),
        (r#"tex.setcatcode(1, 65)"#, "incorrect character value 65"),
        (r#"tex.setcatcode(1, 65, 12, 13)"#, "wrong number of arguments"),
        (r#"tex.setcatcode()"#, "wrong number of arguments"),
        (r#"tex.getcatcode(1, 1114112)"#, "incorrect character value 1114112"),
        (r#"tex.getcatcode(-1, 65)"#, "incorrect catcode table value -1"),
        (r#"tex.getcatcode()"#, "wrong number of arguments"),
        (r#"tex.getcatcode(1, 65, 1)"#, "wrong number of arguments"),
    ];
    for (code, expected) in cases {
        let message = Lua::new()
            .run(code)
            .expect_err("the malformed call raises")
            .to_string();
        assert!(message.contains(expected), "{code}: {message}");
    }

    let output = lua
        .run(
            r#"
local ok, failed = 0, 0
for i = 1, 300 do
  local good = pcall(function() tex.setcatcode(i, 65, 12) end)
  if good then ok = ok + 1 else failed = failed + 1 end
end
tex.sprint(tostring(ok), ",", tostring(failed))
"#,
        )
        .expect("the bounded store loop runs");
    assert_eq!(text(&output), b"256,44");
}

#[cfg(feature = "lua")]
#[test]
fn texio_targets_are_strict_and_unknown_strings_are_consumed() {
    assert_eq!(transcript_of(r#"texio.write("unknown", "X")"#), b"X");
    assert_eq!(transcript_of(r#"texio.write(1, "N")"#), b"N");
    assert_eq!(transcript_of(r#"texio.write("log", 42, "x")"#), b"42x");
    assert_eq!(transcript_of(r#"texio.write(42)"#), b"42");
    assert_eq!(transcript_of(r#"texio.write("none", "gone")"#), b"gone");

    let cases = [
        (r#"texio.write()"#, "no string to print"),
        (r#"texio.write(nil)"#, "no string to print"),
        (r#"texio.write({})"#, "no string to print"),
        (r#"texio.write(true, "B")"#, "first argument is not"),
        (r#"texio.write({}, "T")"#, "first argument is not"),
        (r#"texio.write("log", true)"#, "no string to print"),
        (r#"texio.write("log", true, "b")"#, "argument is not a string"),
        (r#"texio.write("log", "a", true, "b")"#, "argument is not a string"),
    ];
    for (code, expected) in cases {
        let message = Lua::new()
            .run(code)
            .expect_err("the malformed texio call raises")
            .to_string();
        assert!(message.contains(expected), "{code}: {message}");
    }
}

// ---------------------------------------------------------------------------
// The obligations of `spec/lua.allium`, named as
// `tools/check-obligations.py spec/lua.allium crates/prelum-lua/tests` asks.
// ---------------------------------------------------------------------------

#[cfg(feature = "lua")]
#[test]
fn entity_fields_chunk() {
    let output = Lua::new()
        .run(r#"tex.sprint("a") tex.write("b") texio.write("c")"#)
        .expect("the chunk runs");
    assert_eq!(output.chunks.len(), 3);
    assert_eq!(output.chunks[0].text, b"a");
    assert!(!output.chunks[0].other, "sprint writes input characters");
    assert_eq!(output.chunks[0].destination, ChunkDestination::Input);
    assert_eq!(output.chunks[1].text, b"b");
    assert!(output.chunks[1].other, "tex.write writes other characters");
    assert_eq!(output.chunks[1].destination, ChunkDestination::Input);
    assert_eq!(output.chunks[2].text, b"c");
    assert_eq!(output.chunks[2].destination, ChunkDestination::Transcript);
}

#[cfg(feature = "lua")]
#[test]
fn entity_fields_box_move() {
    use prelum_lua::BoxMove;
    let output = Lua::new()
        .run(r#"local h = tex.box[3] tex.box[4] = h tex.box[5] = nil"#)
        .expect("the chunk runs");
    assert_eq!(output.boxes[0], BoxMove::Read { register: 3, handle: 1 });
    assert_eq!(
        output.boxes[1],
        BoxMove::Write {
            register: 4,
            handle: 1
        }
    );
    assert_eq!(output.boxes[2], BoxMove::Clear { register: 5 });
}

#[cfg(feature = "lua")]
#[test]
fn entity_fields_chunk_report() {
    let output = Lua::new()
        .run(r#"tex.sprint("x") local h = tex.box[1] tex.enableprimitives("p@", {"n"})"#)
        .expect("the chunk runs");
    assert_eq!(output.chunks.len(), 1);
    assert_eq!(output.boxes.len(), 1);
    assert_eq!(output.primitives.len(), 1);
}

#[cfg(feature = "lua")]
#[test]
fn entity_fields_primitive_request() {
    let output = Lua::new()
        .run(r#"tex.enableprimitives("pgf@", {"a", "b"})"#)
        .expect("the chunk runs");
    assert_eq!(
        output.primitives,
        vec![
            ("pgf@".to_string(), "a".to_string()),
            ("pgf@".to_string(), "b".to_string())
        ]
    );
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_chunk_is_run_once() {
    let lua = Lua::new();
    lua.run("n = 0").expect("the first chunk runs");
    lua.run("n = n + 1").expect("the second chunk runs");
    assert_eq!(text(&lua.run("tex.sprint(n)").expect("the read runs")), b"1");
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_chunk_goes_where_it_was_written() {
    // A chunk written for the transcript is never read back as input.
    let output = Lua::new()
        .run(r#"texio.write("note")"#)
        .expect("the chunk runs");
    assert_eq!(output.chunks.len(), 1);
    assert_eq!(output.chunks[0].destination, ChunkDestination::Transcript);
    assert_eq!(output.chunks[0].text, b"note");
    assert_eq!(text(&output), b"");
    assert_eq!(transcript(&output), b"note");

    // `tex.sprint` writes the input.
    let output = Lua::new()
        .run(r#"tex.sprint("x")"#)
        .expect("the chunk runs");
    assert_eq!(output.chunks.len(), 1);
    assert_eq!(output.chunks[0].destination, ChunkDestination::Input);
    assert_eq!(text(&output), b"x");
    assert_eq!(transcript(&output), b"");

    // A chunk that writes both keeps the written order within each
    // destination.
    let output = Lua::new()
        .run(r#"tex.sprint("a") texio.write("b") tex.sprint("c")"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"ac");
    assert_eq!(transcript(&output), b"b");
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_chunks_writes_keep_their_order() {
    assert_eq!(
        run(r#"tex.sprint("a") tex.sprint("b") tex.print("c")"#),
        b"abc\n"
    );
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_box_read_hands_out_a_handle() {
    // A chunk sees an opaque handle, never a node list.
    assert_eq!(run(r#"local h = tex.box[0] tex.sprint(type(h))"#), b"number");
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_box_write_replaces_the_register() {
    use prelum_lua::BoxMove;
    let output = Lua::new()
        .run(r#"tex.box[2] = tex.box[1]"#)
        .expect("the chunk runs");
    assert!(matches!(output.boxes[0], BoxMove::Read { register: 1, .. }));
    assert!(matches!(
        output.boxes[1],
        BoxMove::Write { register: 2, .. }
    ));
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_an_enable_primitives_becomes_a_definition() {
    let output = Lua::new()
        .run(r#"tex.enableprimitives("luatex@", {"directlua"})"#)
        .expect("the chunk runs");
    assert_eq!(
        output.primitives,
        vec![("luatex@".to_string(), "directlua".to_string())]
    );
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_chunk_cannot_reach_the_eqtb() {
    // Every effect a chunk can have is in the report; a plain assignment
    // leaves the report empty, so the eqtb is untouched.
    let output = Lua::new().run("X = 1").expect("the chunk runs");
    assert!(output.chunks.is_empty());
    assert!(output.boxes.is_empty());
    assert!(output.primitives.is_empty());
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_raised_chunk_is_a_diagnostic() {
    let lua = Lua::new();
    let error = lua.run(r#"error("bad")"#).expect_err("it raises");
    assert!(matches!(error, Error::Raised(_)));
    // The run continues: the interpreter is still usable after the error.
    assert_eq!(
        text(&lua.run(r#"tex.sprint("still")"#).expect("the next chunk runs")),
        b"still"
    );
}

#[cfg(feature = "lua")]
#[test]
fn invariant_the_report_is_deterministic() {
    let code = r#"tex.sprint("same") local h = tex.box[7] tex.enableprimitives("p@", {"n"})"#;
    let first = Lua::new().run(code).expect("the first run");
    let second = Lua::new().run(code).expect("the second run");
    assert_eq!(first, second);
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_set_box_takes_a_handle() {
    use prelum_lua::BoxMove;
    // `tex.setbox(n, h)` is `tex.box[n] = h`.
    let output = Lua::new()
        .run(r#"local h = tex.getbox(1) tex.setbox(2, h)"#)
        .expect("the chunk runs");
    assert!(matches!(output.boxes[0], BoxMove::Read { register: 1, .. }));
    assert!(matches!(
        output.boxes[1],
        BoxMove::Write { register: 2, .. }
    ));
    // `tex.setbox(n, nil)` clears, like `tex.box[n] = nil`.
    let output = Lua::new()
        .run(r#"tex.setbox(3, nil)"#)
        .expect("the chunk runs");
    assert_eq!(output.boxes, vec![BoxMove::Clear { register: 3 }]);
}

#[cfg(feature = "lua")]
#[test]
fn rule_success_a_get_box_returns_a_handle() {
    // `tex.getbox(n)` is `tex.box[n]`: a handle, and a reported read.
    let output = Lua::new()
        .run(r#"local h = tex.getbox(4) tex.sprint(type(h))"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"number");
    assert!(matches!(
        output.boxes[0],
        prelum_lua::BoxMove::Read { register: 4, .. }
    ));
}
#[cfg(feature = "lua")]
#[test]
fn rule_success_a_file_read_goes_through_the_hosts_roots() {
    // `io.open` and `loadfile` resolve through the roots a run was given, so
    // a chunk can only see the files it was handed (ARCH-TODO 4).
    let root = std::env::temp_dir().join("prelum-lua-io-test");
    std::fs::create_dir_all(&root).expect("the test directory is creatable");
    std::fs::write(root.join("data.txt"), b"first\nsecond\n").expect("the fixture is writable");
    let lua = Lua::with_roots(std::slice::from_ref(&root));

    // A line at a time, then everything that is left.
    let output = lua
        .run(
            r#"local f = assert(io.open("data.txt", "r")) tex.sprint(f:read("*l"), "|", f:read("*a"))"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&output), b"first|second\n");

    // `io.lines` is the same file as an iterator.
    let output = lua
        .run(
            r#"local n = 0 for line in io.lines("data.txt") do n = n + 1 end tex.sprint(n)"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&output), b"2");

    // A name the run was not given is not found, and a write is refused:
    // the sandbox is the roots, not the machine.
    let output = lua
        .run(
            r#"local f = io.open("../../secrets", "r") tex.sprint(f == nil) local w, why = io.open("data.txt", "w") tex.sprint(w == nil, " ", why ~= nil)"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&output), b"truetrue true");

    // `dofile` is `loadfile` and a call; `load` refuses a reader function and
    // a bytecode-only mode instead of pretending.
    std::fs::write(root.join("side.lua"), b"SIDE_EFFECT = 7\n").expect("the fixture is writable");
    let lua = Lua::with_roots(std::slice::from_ref(&root));
    let output = lua
        .run(r#"dofile("side.lua") tex.sprint(SIDE_EFFECT)"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"7");
    let reader = lua.run(r#"load(function() return nil end)"#);
    assert!(reader.is_err(), "a reader function is refused");
    let bytecode = lua.run(r#"load("return 1", "c", "b")"#);
    assert!(bytecode.is_err(), "bytecode mode is refused");
    assert!(lua.run(r#"load("return 1", "c", "t")"#).is_ok(), "text mode loads");

    // `loadfile` obeys the same rule: a chunk inside the roots compiles, a
    // name outside them is not found at all.
    std::fs::write(root.join("probe.lua"), b"return 1\n").expect("the fixture is writable");
    let lua = Lua::with_roots(std::slice::from_ref(&root));
    let output = lua
        .run(r#"tex.sprint(loadfile("probe.lua") ~= nil)"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"true");
    let output = lua
        .run(r#"tex.sprint((select(2, loadfile("../../secrets"))):find("No such file") ~= nil)"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"true");

    std::fs::remove_dir_all(&root).ok();
}
#[cfg(feature = "lua")]
#[test]
fn a_texio_target_is_read() {
    // `texio.write([target,] ...)`: `log` and `term` are the same transcript
    // in this engine, and `none` writes nothing at all.
    assert_eq!(
        transcript_of(r#"texio.write("log", "a") texio.write("term", "b")"#),
        b"ab"
    );
    // LuaTeX reads any string or number first argument as the target when
    // there are other arguments; an unknown string falls back to
    // "term and log", so it is consumed rather than printed.
    assert_eq!(
        transcript_of(r#"texio.write("none", "gone") texio.write("kept")"#),
        b"gonekept"
    );
    assert_eq!(transcript_of(r#"texio.write("plain", " text")"#), b" text");
    assert_eq!(transcript_of(r#"texio.write(1, "num")"#), b"num");
}
#[cfg(feature = "lua")]
#[test]
fn rule_success_a_token_register_is_read_and_written() {
    use prelum_lua::Input;
    // The read side is a snapshot the engine hands over: a value inside the
    // chunk, because a read cannot be deferred.
    let lua = Lua::new();
    lua.prime(&Input {
        toks: vec![(0, "from TeX".to_string())],
        reads: Vec::new(),
    });
    assert_eq!(run_with(&lua, r#"tex.sprint(tex.toks[0])"#), b"from TeX");
    // A register the engine did not hand over reads as the empty string, the
    // way an unassigned `\toks` prints as nothing.
    assert_eq!(run_with(&lua, r#"tex.sprint("[" .. tex.toks[9] .. "]")"#), b"[]");

    // The write side is a request, applied by the engine afterwards.
    let output = lua
        .run(r#"tex.toks[1] = "by Lua" tex.toks[0] = "again""#)
        .expect("the chunk runs");
    assert_eq!(
        output.toks,
        vec![
            (1u16, "by Lua".to_string()),
            (0u16, "again".to_string())
        ]
    );
}

/// Run a chunk in an interpreter that was primed first.
#[cfg(feature = "lua")]
fn run_with(lua: &Lua, code: &str) -> Vec<u8> {
    let output = lua
        .run(code)
        .unwrap_or_else(|error| panic!("{code} runs: {error}"));
    text(&output)
}
#[cfg(feature = "lua")]
#[test]
fn rule_success_a_machine_read_is_recorded_and_replayed() {
    use prelum_lua::Input;
    // A fresh run reads the machine and says what it read.
    let lua = Lua::new();
    let output = lua
        .run(r#"local c = os.clock() tex.sprint(c >= 0)"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"true");
    assert_eq!(output.reads.len(), 1, "one read, one record");
    assert_eq!(output.reads[0].0, "os.clock");
    assert!(output.reads[0].1.is_some(), "a clock read has a value");

    // A replay answers from the record instead of reading again.
    let replay = Lua::new();
    replay.prime(&Input {
        toks: Vec::new(),
        reads: vec![
            ("os.clock".to_string(), Some("123.5".to_string())),
            ("os.getenv:RECORDED_UNSET".to_string(), None),
        ],
    });
    let output = replay
        .run(r#"tex.sprint(os.clock())"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"123.5");
    // A replayed read is recorded too, so a replay's transcript is the
    // record's transcript: that is what makes "record, replay, compare" a
    // check rather than two different logs.
    assert_eq!(
        output.reads,
        vec![("os.clock".to_string(), Some("123.5".to_string()))]
    );

    // A recorded absence replays as an absence.
    let output = replay
        .run(r#"tex.sprint(os.getenv("RECORDED_UNSET") == nil)"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"true");
}

#[cfg(feature = "lua")]
#[test]
fn repeated_machine_reads_replay_in_order() {
    use prelum_lua::Input;
    let replay = Lua::new();
    replay.prime(&Input {
        toks: Vec::new(),
        reads: vec![
            ("os.clock".to_string(), Some("0.5".to_string())),
            ("os.clock".to_string(), Some("1.5".to_string())),
        ],
    });
    let output = replay
        .run(r#"tex.sprint(tostring(os.clock()), " ", tostring(os.clock()))"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"0.5 1.5");
    assert_eq!(output.reads.len(), 2);
    assert_eq!(output.reads[0].1.as_deref(), Some("0.5"));
    assert_eq!(output.reads[1].1.as_deref(), Some("1.5"));

    let replay = Lua::new();
    replay.prime(&Input {
        toks: Vec::new(),
        reads: vec![
            ("os.time".to_string(), Some("100".to_string())),
            ("os.time".to_string(), Some("200".to_string())),
        ],
    });
    let output = replay
        .run(r#"tex.sprint(tostring(os.time()), " ", tostring(os.time()))"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"100 200");
}

#[cfg(feature = "lua")]
#[test]
fn os_date_without_timestamp_is_recorded_and_replayed() {
    use prelum_lua::Input;
    let lua = Lua::new();
    let explicit = lua
        .run(r#"tex.sprint(os.date("!%Y", 0))"#)
        .expect("explicit date runs");
    assert_eq!(text(&explicit), b"1970");
    assert!(explicit.reads.is_empty(), "an explicit timestamp reads nothing");

    let fresh = lua
        .run(r#"tex.sprint(os.date("!%Y"))"#)
        .expect("default date runs");
    assert_eq!(fresh.reads.len(), 1);
    assert_eq!(fresh.reads[0].0, "os.date");
    assert!(fresh.reads[0].1.is_some());
    assert_eq!(text(&fresh).len(), 4, "a four-digit year");

    let replay = Lua::new();
    replay.prime(&Input {
        toks: Vec::new(),
        reads: vec![("os.date".to_string(), Some("0".to_string()))],
    });
    let replayed = replay
        .run(r#"tex.sprint(os.date("!%Y"))"#)
        .expect("replayed date runs");
    assert_eq!(text(&replayed), b"1970");
}

#[cfg(feature = "lua")]
#[test]
fn a_recorded_getenv_is_replayed_by_name() {
    use prelum_lua::Input;
    std::env::set_var("PRELUML_RECORD_TEST", "live");
    let lua = Lua::new();
    let output = lua
        .run(r#"tex.sprint(os.getenv("PRELUML_RECORD_TEST"))"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"live");
    assert_eq!(
        output.reads,
        vec![(
            "os.getenv:PRELUML_RECORD_TEST".to_string(),
            Some("live".to_string())
        )]
    );

    let replay = Lua::new();
    replay.prime(&Input {
        toks: Vec::new(),
        reads: vec![(
            "os.getenv:PRELUML_RECORD_TEST".to_string(),
            Some("recorded".to_string()),
        )],
    });
    let output = replay
        .run(r#"tex.sprint(os.getenv("PRELUML_RECORD_TEST"))"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"recorded");
    std::env::remove_var("PRELUML_RECORD_TEST");
}
// ---------------------------------------------------------------------------
// PERF-11: lazy roots and the bounded chunk cache.
// ---------------------------------------------------------------------------

#[cfg(feature = "lua")]
struct Scratch {
    dir: std::path::PathBuf,
}

#[cfg(feature = "lua")]
impl Scratch {
    fn new(name: &str) -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "prelum-lua-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("the test directory is creatable");
        Scratch { dir }
    }

    fn path(&self) -> &std::path::Path {
        &self.dir
    }

    fn join(&self, name: &str) -> std::path::PathBuf {
        self.dir.join(name)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        let path = self.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the fixture directory is creatable");
        }
        std::fs::write(path, bytes).expect("the fixture is writable");
    }
}

#[cfg(feature = "lua")]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(feature = "lua")]
#[test]
fn lazy_lookup_prefers_earlier_roots_and_exact_paths() {
    let first = Scratch::new("lazy-first");
    let second = Scratch::new("lazy-second");
    first.write("same.txt", b"first");
    second.write("same.txt", b"second");
    second.write("only.txt", b"only");
    first.write("lua/mod.lua", b"return 'alias-first'");
    second.write("mod.lua", b"return 'exact-second'");
    first.write("pick.lua", b"return 'exact'");
    first.write("lua/pick.lua", b"return 'alias'");

    let lua = Lua::with_roots(&[first.path().to_path_buf(), second.path().to_path_buf()]);
    let output = lua
        .run(
            r#"
local a, b, c = io.open("same.txt", "r"), io.open("only.txt", "r"), io.open("missing.txt", "r")
tex.sprint(a:read("*a"), "|", b:read("*a"), "|", tostring(c == nil))
a:close()
b:close()
"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&output), b"first|only|true");

    let output = lua
        .run(r#"tex.sprint(require("mod"), "|", require("pick"))"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"alias-first|exact");
}

#[cfg(feature = "lua")]
#[test]
fn require_resolves_submodules_aliases_and_reports_missing() {
    let root = Scratch::new("require");
    root.write(
        "a/b.lua",
        b"COUNT = (COUNT or 0) + 1 return 'dot-' .. COUNT",
    );
    root.write("c/d/init.lua", b"return 'init'");
    root.write(
        "graphdrawing/lua/pgf/gd/demo.lua",
        b"return 'tail'",
    );
    let lua = Lua::with_roots(&[root.path().to_path_buf()]);

    let output = lua
        .run(
            r#"
local first = require("a.b")
local again = require("a.b")
tex.sprint(first, "|", again, "|", require("c.d"), "|", require("pgf.gd.demo"))
"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&output), b"dot-1|dot-1|init|tail");

    let output = lua
        .run(
            r#"local p = kpse.find_file("a/b") local m = kpse.find_file("pgf/gd/demo") tex.sprint(tostring(p ~= nil), "|", tostring(p:find("a/b.lua", 1, true) ~= nil), "|", tostring(m ~= nil), "|", tostring(m:find("pgf/gd/demo.lua", 1, true) ~= nil), "|", tostring(kpse.find_file("no/such") == nil), "|", loadfile("pgf/gd/demo.lua")())"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&output), b"true|true|true|true|true|tail");

    let error = lua
        .run(r#"require("no.such.module")"#)
        .expect_err("a missing module raises")
        .to_string();
    assert!(error.contains("module 'no.such.module' not found:"), "{error}");
    assert!(
        error.contains("no field package.preload['no.such.module']"),
        "{error}"
    );
    assert!(
        error.contains("no module 'no.such.module' in the TeX trees"),
        "{error}"
    );
}

#[cfg(feature = "lua")]
#[test]
fn lfs_attributes_resolves_relative_kpse_find_file_paths() {
    let root = Scratch::new("lfs-kpse");
    root.write("article.cls", b"12345");
    let lua = Lua::with_roots(&[root.path().to_path_buf()]);
    let output = lua
        .run(
            r#"
local p = kpse.find_file("article.cls", "tex")
tex.sprint(tostring(p), "|", tostring(lfs.attributes(p, "size")))
"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&output), b"article.cls|5");
}

#[cfg(feature = "lua")]
#[test]
fn sandbox_rejects_parent_absolute_dot_and_backslash_names() {
    let root = Scratch::new("sandbox-root");
    root.write("ok.txt", b"ok");
    root.write("mod.lua", b"return 1");
    let outside = Scratch::new("sandbox-outside");
    outside.write("secret.txt", b"secret");
    outside.write("secret.lua", b"return 'secret'");

    let outside_txt = outside.join("secret.txt");
    let outside_lua = outside.join("secret.lua");
    let root_txt = root.join("ok.txt");
    let lua = Lua::with_roots(&[root.path().to_path_buf()]);
    let script = format!(
        r#"
tex.sprint(tostring(io.open("../secret.txt") == nil), "|")
tex.sprint(tostring(io.open("a\\b.txt") == nil), "|")
tex.sprint(tostring(io.open({outside_txt:?}) == nil), "|")
tex.sprint(tostring(io.open({root_txt:?}) == nil), "|")
tex.sprint(tostring(io.open("./ok.txt") == nil), "|")
local f, why = loadfile("../secret.lua")
tex.sprint(tostring(f == nil), ":", tostring(why:find("No such file") ~= nil), "|")
local g, why2 = loadfile({outside_lua:?})
tex.sprint(tostring(g == nil), ":", tostring(why2:find("No such file") ~= nil), "|")
tex.sprint(tostring(kpse.find_file("../mod") == nil), "|")
tex.sprint(tostring(kpse.find_file({outside_lua:?}) == nil), "|")
tex.sprint(tostring(pcall(require, "../secret")), "|")
tex.sprint(tostring(pcall(require, {outside_lua:?})), "|")
tex.sprint(tostring(pcall(dofile, "../secret.lua")))
"#,
        outside_txt = outside_txt.to_string_lossy(),
        outside_lua = outside_lua.to_string_lossy(),
        root_txt = root_txt.to_string_lossy(),
    );
    let output = lua.run(&script).expect("the chunk runs");
    assert_eq!(
        text(&output),
        b"true|true|true|true|true|true:true|true:true|true|true|false|false|false"
    );
}

#[cfg(feature = "lua")]
#[test]
fn chunk_cache_reuses_runs_and_respects_changes_and_limits() {
    let lua = Lua::new();
    let code = "n = (n or 0) + 1 tex.sprint(n)";
    assert_eq!(text(&lua.run(code).expect("the chunk runs")), b"1");
    assert_eq!(text(&lua.run(code).expect("the chunk runs")), b"2");
    assert_eq!(lua.cached_chunks(), 1);

    let root = Scratch::new("chunk-file");
    root.write("mod.lua", b"return 'one'\n");
    let file_lua = Lua::with_roots(&[root.path().to_path_buf()]);
    let load = r#"tex.sprint(loadfile("mod.lua")())"#;
    assert_eq!(
        text(&file_lua.run(load).expect("the chunk runs")),
        b"one"
    );
    assert_eq!(
        text(&file_lua.run(load).expect("the chunk runs")),
        b"one"
    );
    root.write("mod.lua", b"return 'two'\n");
    assert_eq!(
        text(&file_lua.run(load).expect("the chunk runs")),
        b"two"
    );

    // `load` with an explicit environment must not reuse a closure bound to
    // another environment; default-environment loads still see globals.
    let env = lua
        .run(
            r#"
local a = load("return value", "=chunk", "t", { value = 5 })
local b = load("return value", "=chunk", "t", { value = 9 })
tex.sprint(tostring(a()), ",", tostring(b()))
"#,
        )
        .expect("the chunk runs");
    assert_eq!(text(&env), b"5,9");
    let shared = r#"g = (g or 0) + 1 local c = load("return g - (g - g)", "=shared", "t") tex.sprint(c())"#;
    assert_eq!(
        text(&lua.run(shared).expect("the chunk runs")),
        b"1"
    );
    let shared_bump = r#"g = g + 1 local c = load("return g", "=shared", "t") tex.sprint(c())"#;
    assert_eq!(
        text(&lua.run(shared_bump).expect("the chunk runs")),
        b"2"
    );

    for index in 0..200 {
        let chunk = format!("value = {index} tex.sprint(value)");
        let output = lua.run(&chunk).expect("the chunk runs");
        assert_eq!(text(&output), index.to_string().as_bytes());
    }
    assert!(
        lua.cached_chunks() <= 64,
        "the chunk cache stays bounded: {}",
        lua.cached_chunks()
    );
    assert!(
        lua.total_memory() > 0,
        "the interpreter reports its arena memory"
    );
    let after = lua.run("tex.sprint(value)").expect("the chunk runs");
    assert_eq!(text(&after), b"199");

    // A chunk that mutates `_ENV` is not reused from the cache with the
    // mutated upvalue; a fresh compiled closure sees the real globals.
    let env = r#"local t = tex _ENV = {} t.sprint("ok")"#;
    assert_eq!(text(&lua.run(env).expect("the chunk runs")), b"ok");
    assert_eq!(text(&lua.run(env).expect("the chunk runs")), b"ok");
}
