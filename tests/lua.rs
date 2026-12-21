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
        run(r#"tex.sprint(string.find("hello world", "wor"))"#),
        b"79"
    );
    // No specials means the plain path, and it still returns positions.
    assert_eq!(
        run(r#"tex.sprint(string.find("a.b", ".", 1, true))"#),
        b"22"
    );
    assert_eq!(run(r#"tex.sprint(string.find("hello", "l+"))"#), b"34");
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
fn lua_tex_surface_is_there() {
    // LuaTeX keeps the 5.1 `math.pow`, and the pgf spring layouts call it.
    assert_eq!(run(r#"tex.sprint(math.pow(2, 10))"#), b"1024");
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
    let lua = Lua::with_roots(&[root.clone()]);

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
    let lua = Lua::with_roots(&[root.clone()]);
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
    let lua = Lua::with_roots(&[root.clone()]);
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
    assert_eq!(
        transcript_of(r#"texio.write("none", "gone") texio.write("kept")"#),
        b"kept"
    );
    // A first argument that is not a target is part of the message.
    assert_eq!(transcript_of(r#"texio.write("plain", " text")"#), b"plain text");
}
#[cfg(feature = "lua")]
#[test]
fn rule_success_a_token_register_is_read_and_written() {
    use prelum_lua::Input;
    // The read side is a snapshot the engine hands over: a value inside the
    // chunk, because a read cannot be deferred.
    let mut lua = Lua::new();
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
    let mut lua = Lua::new();
    let output = lua
        .run(r#"local c = os.clock() tex.sprint(c >= 0)"#)
        .expect("the chunk runs");
    assert_eq!(text(&output), b"true");
    assert_eq!(output.reads.len(), 1, "one read, one record");
    assert_eq!(output.reads[0].0, "os.clock");
    assert!(output.reads[0].1.is_some(), "a clock read has a value");

    // A replay answers from the record instead of reading again.
    let mut replay = Lua::new();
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
fn a_recorded_getenv_is_replayed_by_name() {
    use prelum_lua::Input;
    std::env::set_var("PRELUML_RECORD_TEST", "live");
    let mut lua = Lua::new();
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

    let mut replay = Lua::new();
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