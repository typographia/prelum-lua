//! The LuaTeX library surface: pure metadata, conversions, node/token
//! objects, host hooks and callbacks.

#![cfg(feature = "lua")]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use prelum_lua::{
    CallbackState, ChunkDestination, Host, Lua, NodeSnapshot, PdfValue, TexKind, TexRegister,
    TexValue, TokenData, TokenScanRequest, TokenScanValue,
};

fn text(code: &str) -> String {
    let output = Lua::new()
        .run(code)
        .unwrap_or_else(|error| panic!("{code} runs: {error}"));
    let mut bytes = Vec::new();
    for chunk in output.chunks {
        if chunk.destination == ChunkDestination::Input {
            bytes.extend(chunk.text);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn error(code: &str) -> String {
    Lua::new()
        .run(code)
        .expect_err("the chunk should fail")
        .to_string()
}

fn input_text(output: prelum_lua::Output) -> String {
    let mut bytes = Vec::new();
    for chunk in output.chunks {
        if chunk.destination == ChunkDestination::Input {
            bytes.extend(chunk.text);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn pure_tex_conversions_match_the_reference() {
    assert_eq!(text(r#"tex.sprint(tex.sp("1pt"))"#), "65536");
    assert_eq!(text(r#"tex.sprint(tex.sp("2.5pt"))"#), "163840");
    assert_eq!(text(r#"tex.sprint(tostring(tex.sp("1pc")), " ", tostring(tex.sp("1in")))"#), "786432 4736286");
    assert_eq!(text(r#"tex.sprint(tostring(tex.sp("1bp")), " ", tostring(tex.sp("1cm")))"#), "65781 1864679");
    assert_eq!(text(r#"tex.sprint(tostring(tex.sp("1mm")), " ", tostring(tex.sp("1dd")), " ", tostring(tex.sp("1cc")))"#), "186467 70124 841489");
    assert_eq!(text(r#"tex.sprint(tex.sp("-1pt"))"#), "-65536");
    assert_eq!(text(r#"tex.sprint(tex.sp(1))"#), "1");
    assert!(error(r#"tex.sp("1")"#).contains("Illegal unit of measure"));
    assert!(error(r#"tex.sp("abc")"#).contains("Missing number"));

    assert_eq!(text(r#"tex.sprint(tostring(tex.round(1.4)), ",", tex.round(1.5), ",", tex.round(-1.4), ",", tex.round(-1.5), ",", tex.round(2.5))"#), "1,2,-1,-1,3");
    assert_eq!(text(r#"tex.sprint(type(tex.number(12)), ":", tex.number(12), ",", tex.number(1.9), ",", tex.number("0x10"), ",", tex.number(" 12 "))"#), "string:12,0,16,12");
    assert_eq!(text(r#"tex.sprint(tex.romannumeral(0), "|", tex.romannumeral(4), "|", tex.romannumeral(1994), "|", tex.romannumeral(3999))"#), "|iv|mcmxciv|mmmcmxcix");
    assert_eq!(text(r#"tex.sprint(tostring(tex.badness(0,0)), ",", tex.badness(1,0), ",", tex.badness(100,100), ",", tex.badness(1,1000))"#), "0,10000,100,0");
    assert_eq!(text(r#"tex.sprint(tostring(tex.scale(100, 0.5)), ",", tex.scale(100, 2))"#), "50,200");
    assert_eq!(text(r#"local t = {tex.sp("1sp"), tex.sp("2pt")} tex.sprint(tex.sp("1in"))"#), "4736286");
}

#[test]
fn tex_random_matches_tex_web() {
    assert_eq!(
        text(r#"tex.init_rand(42) tex.sprint(tostring(tex.uniform_rand(100)), ",", tex.uniform_rand(100), ",", tex.normal_rand())"#),
        "79,36,-63802"
    );
    // Seeding resets the sequence.
    assert_eq!(
        text(r#"tex.init_rand(42) local a = tex.uniform_rand(100) tex.init_rand(42) tex.sprint(tex.uniform_rand(100) == a, ",", tex.lua_math_random(1, 10))"#),
        "true,4"
    );
    // LuaTeX exposes both spellings of the uniform generator.
    assert_eq!(
        text(r#"tex.init_rand(42) tex.sprint(tex.uniformdeviate(100))"#),
        "79"
    );
}

#[test]
fn tex_mode_values_and_versions() {
    assert_eq!(text(r#"local m = tex.getmodevalues() tex.sprint(m[0], ",", m[1], ",", m[134], ",", m[267])"#), "unset,vertical,horizontal,math");
    assert_eq!(text(r#"tex.sprint(tostring(tex.luatexversion), ":", tex.luatexrevision)"#), "122:0");
}

#[test]
fn tex_register_tables_call_the_host_and_fail_without_one() {
    let message = error(r#"tex.sprint(tex.count[0])"#);
    assert!(message.contains("requires a host hook"), "{message}");
    let message = error(r#"tex.dimen[0] = "1pt""#);
    assert!(message.contains("requires a host hook"), "{message}");
    let message = error(r#"tex.getmath("quad", "text")"#);
    assert!(message.contains("requires a host hook"), "{message}");
    let message = error(r#"tex.hashtokens()"#);
    assert!(message.contains("requires a host hook"), "{message}");
}

#[test]
fn node_metadata_and_pure_objects() {
    assert_eq!(text(r#"local t = node.types() tex.sprint(t[0], ",", t[29], ",", t[49])"#), "hlist,glyph,shape");
    assert_eq!(text(r#"local t = node.fields("glyph") tex.sprint(t[4], ",", t[5])"#), "char,font");
    assert_eq!(text(r#"local t = node.subtypes("glyph") tex.sprint(t[1], ",", t[8])"#), "character,left");
    assert_eq!(text(r#"local t = node.values("dir") tex.sprint(t[0], ",", t[3])"#), "TLT,RTT");
    assert_eq!(text(r#"local t = node.types() tex.sprint(type(t))"#), "table");

    assert_eq!(text(r#"local g = node.new(29) g.char = 65 g.font = 7 tex.sprint(node.type(g), ",", g.id, ",", g.subtype, ",", g.char, ",", g.font)"#), "glyph,29,0,65,7");
    assert_eq!(text(r#"local g = node.new("glyph") g.char = 66 local c = node.copy(g) tex.sprint(g == c, ",", c.char)"#), "false,66");
    assert_eq!(text(r#"local g = node.new(29) tex.sprint(tostring(node.getfield(g, "char")), ",", node.has_field(g, "char"), ",", node.has_field(g, "bogus"))"#), "0,true,false");
    assert_eq!(text(r#"local g = node.new(29) tex.sprint((pcall(function() g.subtype = "x" end)))"#), "false");
    assert_eq!(text(r#"local g = node.new(29) tex.sprint((pcall(function() node.setfield(g, "bogus", 1) end)))"#), "false");
}

#[test]
fn node_lists_links_and_traversal() {
    assert_eq!(text(r#"local a, b, c = node.new(29), node.new(29), node.new(29) a.char = 1 b.char = 2 c.char = 3 node.setnext(a, b) node.setnext(b, c) tex.sprint(tostring(node.length(a)), ",", node.tail(a).char, ",", node.getnext(a).char)"#), "3,3,2");
    assert_eq!(text(r#"local a, b = node.new(29), node.new(29) node.setnext(a, b) local h, n = node.remove(a, a) tex.sprint(h == b, ",", n == b, ",", node.length(b))"#), "true,true,1");
    assert_eq!(text(r#"local a, b, c = node.new(29), node.new(29), node.new(29) a.char = 1 b.char = 2 c.char = 3 node.setnext(a, b) node.setnext(b, c) local out = {} for n, _t, _s in node.traverse(a) do out[#out+1] = tostring(n.char) end tex.sprint(table.concat(out, ","))"#), "1,2,3");
    assert_eq!(text(r#"local a, b = node.new("hlist"), node.new(29) a.head = b tex.sprint(node.copy_list(a).head.char)"#), "0");
    assert_eq!(text(r#"tex.sprint((pcall(node.direct.new, 99)))"#), "false");
}

#[test]
fn node_write_requires_a_host_and_carries_snapshots() {
    let message = error(r#"node.write(node.new(29))"#);
    assert!(message.contains("requires a host hook"), "{message}");
    let host = TestHost::new();
    let lua = Lua::with_host(Box::new(host.clone()));
    lua.run(r#"local g = node.new(29) g.char = 77 node.write(g)"#).expect("write runs");
    assert_eq!(host.0.borrow().nodes.len(), 1);
    assert_eq!(host.0.borrow().nodes[0].node_type, 29);
    assert_eq!(host.0.borrow().nodes[0].fields.get("char"), Some(&prelum_lua::NodeFieldValue::Int(77)));
}

#[test]
fn token_metadata_new_create_and_fields() {
    assert_eq!(text(r#"tex.sprint(tostring(token.command_id("relax")), ",", token.command_id("letter"), ",", token.command_id("data"), ",", tostring(token.command_id("bogus")))"#), "0,11,156,nil");
    assert_eq!(text(r#"local c = token.commands() tex.sprint(c[0], ",", c[11], ",", c[156])"#), "relax,letter,data");
    assert_eq!(text(r#"tex.sprint(token.biggest_char())"#), "1114111");

    assert_eq!(text(r#"local t = token.new(97, 12) tex.sprint(tostring(t.command), ",", t.index, ",", t.mode, ",", t.cmdname, ",", tostring(t.csname), ",", t.active, ",", t.expandable, ",", t.protected)"#), "12,97,97,other_char,nil,false,false,false");
    assert_eq!(text(r#"local t = token.create(65) tex.sprint(tostring(t.command), ",", t.index, ",", t.cmdname)"#), "11,65,letter");
    assert_eq!(text(r#"local t = token.create(49) tex.sprint(tostring(t.command), ",", t.index, ",", t.cmdname)"#), "12,49,other_char");
    assert_eq!(text(r#"local t = token.create(32) tex.sprint(tostring(t.command), ",", t.index, ",", t.cmdname)"#), "10,32,spacer");
    assert_eq!(text(r#"local a, b = token.new(97, 12), token.new(97, 12) local c = token.new(98, 12) tex.sprint(a == b, ",", a == c)"#), "true,false");
    assert_eq!(text(r#"local t = token.new(97, 12) tex.sprint(type(t), ",", token.is_token(t), ",", tostring(token.type(t)), ",", tostring(token.type(1)))"#), "userdata,true,token,nil");
    assert_eq!(text(r#"local t = token.new(97, 12) tex.sprint(tostring(token.get_command(t)), ",", token.get_index(t), ",", token.get_mode(t), ",", token.get_cmdname(t))"#), "12,97,97,other_char");
    assert_eq!(text(r#"local t = token.create("foo") tex.sprint(t.csname, ",", tostring(t.command), ",", tostring(t.index))"#), "foo,133,nil");
}

#[test]
fn token_scanners_route_through_the_host() {
    let message = error(r#"token.scan_int()"#);
    assert!(message.contains("requires a host hook"), "{message}");
    let host = TestHost::new();
    host.0.borrow_mut().scan_int = 42;
    host.0.borrow_mut().next_token = Some(TokenData {
        command: 11,
        index: 65,
        mode: 65,
        csname: None,
        active: false,
        protected: false,
    });
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua.run(r#"tex.sprint(tostring(token.scan_int()), ",", token.get_next().index)"#).expect("scan runs");
    let mut text = String::new();
    for chunk in output.chunks {
        if chunk.destination == ChunkDestination::Input {
            text.push_str(&String::from_utf8_lossy(&chunk.text));
        }
    }
    assert_eq!(text, "42,65");
    assert!(lua.run(r#"token.scan_dimen(true)"#).is_ok());
}

#[test]
fn pdf_calls_are_host_backed() {
    let message = error(r#"pdf.obj("hello")"#);
    assert!(message.contains("pdf.obj requires a host hook"), "{message}");
    let host = TestHost::new();
    host.0.borrow_mut().pdf_result = PdfValue::List(vec![
        PdfValue::Int(7),
        PdfValue::String(b"ok".to_vec()),
    ]);
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua.run(r#"local r = pdf.obj("x") tex.sprint(tostring(r[1]), ",", r[2])"#).expect("pdf call runs");
    let text: String = output.chunks.into_iter().filter_map(|chunk| {
        (chunk.destination == ChunkDestination::Input)
            .then(|| String::from_utf8_lossy(&chunk.text).into_owned())
    }).collect();
    assert_eq!(text, "7,ok");
    assert_eq!(host.0.borrow().pdf_calls, vec![("obj".to_string(), vec![PdfValue::String(b"x".to_vec())])]);
}

#[test]
fn callback_register_find_list_and_host_notification() {
    let host = TestHost::new();
    let lua = Lua::with_host(Box::new(host.clone()));
    lua.run(
        r#"local i = callback.register("hpack_filter", function() end)
           tex.sprint(type(i), ",", type(callback.find("hpack_filter")), ",", callback.list().hpack_filter)"#,
    )
    .expect("callback runs");
    assert_eq!(
        host.0.borrow().callbacks.last(),
        Some(&("hpack_filter".to_string(), Some(CallbackState::Function)))
    );
    let output = lua.run(
        r#"local a, b = callback.register("bogus", function() end)
           local c, d = callback.register(1, function() end)
           callback.register("hpack_filter", nil)
           tex.sprint(tostring(a), "|", tostring(b), "|", tostring(c), "|", tostring(d), "|", tostring(callback.find("hpack_filter")), "|", tostring(callback.list().hpack_filter))"#,
    )
    .expect("callback errors return values");
    let text: String = output.chunks.into_iter().filter_map(|chunk| {
        (chunk.destination == ChunkDestination::Input)
            .then(|| String::from_utf8_lossy(&chunk.text).into_owned())
    }).collect();
    assert_eq!(text, "nil|No such callback exists.|nil|Invalid arguments to callback.register, first argument must be string.|nil|false");
}

#[test]
fn token_create_catcodes_active_and_text_emission() {
    assert_eq!(
        text(r#"local t = token.create(string.byte('{')) tex.sprint(tostring(t.command), ",", t.index, ",", t.cmdname)"#),
        "1,123,left_brace"
    );
    assert_eq!(
        text(r#"local t = token.create(string.byte('}')) tex.sprint(tostring(t.command), ",", t.cmdname)"#),
        "2,right_brace"
    );
    assert_eq!(
        text(r#"local t = token.create(string.byte('$')) tex.sprint(tostring(t.command), ",", t.cmdname)"#),
        "3,math_shift"
    );
    assert_eq!(
        text(r#"local t = token.create(string.byte('%')) tex.sprint(tostring(t.command), ",", t.cmdname)"#),
        "12,other_char"
    );
    assert_eq!(
        text(r#"local t = token.create(string.byte('~')) tex.sprint(tostring(t.command), ",", t.cmdname, ",", t.active, ",", t.csname)"#),
        "133,undefined_cs,true,~"
    );
    assert_eq!(
        text(r#"tex.sprint(-2, token.create(string.byte('{')), token.create(string.byte('~')), token.create(string.byte('}')))"#),
        "{~}"
    );
    assert_eq!(
        text(r#"local t = token.create(1, token.command_id("char_given")) tex.sprint(tostring(t.command), ",", t.index)"#),
        "82,1"
    );
}

#[test]
fn tex_dynamic_fields_are_host_backed() {
    assert_eq!(
        text(r#"tex.sprint(tostring(tex.outputmode), ",", tostring(tex.inputlineno))"#),
        "nil,nil"
    );
    let host = TestHost::new();
    host.0
        .borrow_mut()
        .named
        .insert("outputmode".to_string(), TexValue::Int(0));
    let lua = Lua::with_host(Box::new(host));
    let output = lua
        .run(r#"tex.sprint(tostring(tex.outputmode), ",", tostring(tex.missing))"#)
        .expect("dynamic tex fields run");
    let mut text = String::new();
    for chunk in output.chunks {
        if chunk.destination == ChunkDestination::Input {
            text.push_str(&String::from_utf8_lossy(&chunk.text));
        }
    }
    assert_eq!(text, "0,nil");
}

#[test]
fn tex_register_round_trip_with_host() {
    let host = TestHost::new();
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua
        .run(
            r#"tex.sprint(tostring(tex.count[0]), ",", tex.dimen[1])
               tex.count[0] = 9
               tex.dimen[1] = "2pt"
               tex.toks[2] = "ab"
               tex.sprint("|", tex.count[0], ",", tex.dimen[1])"#,
        )
        .expect("register chunk runs");
    let text: String = output.chunks.into_iter().filter_map(|chunk| {
        (chunk.destination == ChunkDestination::Input)
            .then(|| String::from_utf8_lossy(&chunk.text).into_owned())
    }).collect();
    assert_eq!(text, "0,0|9,131072");
    assert_eq!(output.toks, vec![(2u16, "ab".to_string())]);
    let state = host.0.borrow();
    assert_eq!(state.counts.get(&0), Some(&9));
    assert_eq!(state.dimens.get(&1), Some(&131072));
}

#[test]
fn generic_tex_get_set_and_metadata_hooks() {
    let host = TestHost::new();
    host.0.borrow_mut().hashtokens = vec!["alpha".to_string(), "beta".to_string()];
    host.0.borrow_mut().primitives = vec!["hbox".to_string()];
    host.0.borrow_mut().extra = vec!["myprim".to_string()];
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua
        .run(
            r#"tex.set("count3", 11)
               tex.sprint(tostring(tex.get("count3")), ",", tex.get("luatexversion"), ",", tex.get("luatexrevision"), ",", tex.hashtokens()[1], ",", tex.primitives()[1], ",", tex.extraprimitives("tex")[1])"#,
        )
        .expect("generic hooks run");
    let text: String = output.chunks.into_iter().filter_map(|chunk| {
        (chunk.destination == ChunkDestination::Input)
            .then(|| String::from_utf8_lossy(&chunk.text).into_owned())
    }).collect();
    assert_eq!(text, "11,122,0,alpha,hbox,myprim");
}


#[test]
fn tex_toks_wrappers_keep_the_snapshot_protocol() {
    let output = Lua::new()
        .run(r#"tex.settoks(0, "ab") tex.sprint(tex.gettoks(0))"#)
        .expect("toks chunk runs");
    assert_eq!(output.toks, vec![(0u16, "ab".to_string())]);
    let text: String = output.chunks.into_iter().filter_map(|chunk| {
        (chunk.destination == ChunkDestination::Input)
            .then(|| String::from_utf8_lossy(&chunk.text).into_owned())
    }).collect();
    assert_eq!(text, "");
}

#[test]
fn node_copy_list_dispatches_handles_and_node_lists() {
    use prelum_lua::BoxMove;
    let output = Lua::new()
        .run(r#"local g = node.new(29) local h = tex.box[1] local c = node.copy_list(h) tex.sprint(c)"#)
        .expect("box copy runs");
    assert_eq!(
        output.boxes,
        vec![
            BoxMove::Read { register: 1, handle: 1 },
            BoxMove::Copy { from: 1, to: 2 },
        ]
    );
    let text: String = output.chunks.into_iter().filter_map(|chunk| {
        (chunk.destination == ChunkDestination::Input)
            .then(|| String::from_utf8_lossy(&chunk.text).into_owned())
    }).collect();
    assert_eq!(text, "2");

    assert_eq!(
        text_of(r#"local a, b = node.new("hlist"), node.new(29) b.char = 7 a.head = b local c = node.copy_list(a) tex.sprint(tostring(c.head.char), ",", c ~= a)"#),
        "7,true"
    );
}

fn text_of(code: &str) -> String {
    let output = Lua::new().run(code).expect("chunk runs");
    let mut bytes = Vec::new();
    for chunk in output.chunks {
        if chunk.destination == ChunkDestination::Input {
            bytes.extend(chunk.text);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn callback_listidx_is_one_based_metadata() {
    assert_eq!(
        text(r#"local t = callback.listidx() tex.sprint(type(t[1]), ",", tostring(t[0]))"#),
        "string,nil"
    );
}

#[test]
fn catcode_tables_positive_ids_host_hooks_and_local_store() {
    let host = TestHost::new();
    host.0
        .borrow_mut()
        .named
        .insert("catcodetable".to_string(), TexValue::Int(1));
    host.0.borrow_mut().catcodes.insert(65, 11);
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua
        .run(
            r#"
tex.sprint(tostring(tex.getcatcode(65)), "|")
tex.sprint(tostring(tex.getcatcode(1, 65)), "|")
tex.setcatcode(65, 12)
tex.sprint(tostring(tex.getcatcode(1, 65)), "|")
tex.setcatcode("global", 1, 65, 10)
tex.sprint(tostring(tex.getcatcode(65)), "|")
tex.sprint(1, "host")
"#,
        )
        .expect("catcode table chunk runs");
    let chunks = output.chunks.clone();
    assert_eq!(input_text(output), "11|11|12|10|host");
    assert_eq!(host.0.borrow().catcodes.get(&65), Some(&10));
    assert_eq!(chunks.last().and_then(|chunk| chunk.catcode_table), Some(1));
    assert!(!chunks.last().expect("a chunk").other);

    host.0.borrow_mut().table_valid.insert(3);
    host.0.borrow_mut().table_codes.insert((3, 65), 10);
    let output = lua
        .run(
            r#"
tex.sprint(tostring(tex.getcatcode(3, 65)), "|", tostring(tex.getcatcode(3, 66)), "|")
tex.setcatcode("global", "protected", 3, 65, 11)
tex.sprint(tostring(tex.getcatcode(3, 65)), "|")
tex.sprint(3, "hooked")
"#,
        )
        .expect("host catcode table chunk runs");
    let chunks = output.chunks.clone();
    assert_eq!(input_text(output), "10|12|11|hooked");
    assert_eq!(
        host.0.borrow().table_sets,
        vec![(3, 65, 11, true, true)]
    );
    assert_eq!(chunks.last().and_then(|chunk| chunk.catcode_table), Some(3));

    let output = lua
        .run(
            r#"
tex.setcatcode(2, 65, 12)
tex.sprint(tostring(tex.getcatcode(2, 65)), "|", tostring(tex.getcatcode(2, 97)), "|")
tex.sprint(2, "local")
"#,
        )
        .expect("local catcode table chunk runs");
    let chunks = output.chunks.clone();
    assert_eq!(input_text(output), "12|11|local");
    assert_eq!(chunks.last().and_then(|chunk| chunk.catcode_table), Some(2));

    let message = error(r#"tex.getcatcode(65)"#);
    assert!(message.contains("requires a host hook"), "{message}");
}

#[test]
fn inputlineno_is_host_backed_with_named_fallback() {
    let host = TestHost::new();
    host.0
        .borrow_mut()
        .named
        .insert("inputlineno".to_string(), TexValue::Int(42));
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua
        .run(
            r#"tex.sprint(tostring(tex.inputlineno), ",", tostring(tex.get("inputlineno")))"#,
        )
        .expect("inputlineno fallback runs");
    assert_eq!(input_text(output), "42,42");

    host.0
        .borrow_mut()
        .named
        .insert("inputlineno".to_string(), TexValue::Int(57));
    let output = lua
        .run(r#"tex.set("inputlineno", 999) tex.sprint(tostring(tex.inputlineno))"#)
        .expect("inputlineno is updated and read-only");
    assert_eq!(input_text(output), "57");

    let lua = Lua::with_host(Box::new(LineHost(77)));
    let output = lua
        .run(
            r#"tex.sprint(tostring(tex.inputlineno), ",", tostring(tex.get("inputlineno")))"#,
        )
        .expect("dedicated input line hook runs");
    assert_eq!(input_text(output), "77,77");
}

#[test]
fn catcodetable_field_and_global_set_are_host_backed() {
    let host = TestHost::new();
    host.0
        .borrow_mut()
        .named
        .insert("catcodetable".to_string(), TexValue::Int(0));
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua
        .run(
            r#"
tex.sprint(tostring(tex.catcodetable), "|")
tex.catcodetable = 1
tex.sprint(tostring(tex.catcodetable), "|")
tex.set("catcodetable", 2)
tex.sprint(tostring(tex.catcodetable), "|")
tex.set("global", "catcodetable", 3)
tex.sprint(tostring(tex.catcodetable))
"#,
        )
        .expect("catcodetable assignment chunk runs");
    assert_eq!(input_text(output), "0|1|2|3");
    assert_eq!(
        host.0.borrow().named.get("catcodetable"),
        Some(&TexValue::Int(3))
    );
    assert_eq!(
        host.0.borrow().named_sets.last(),
        Some(&("catcodetable".to_string(), TexValue::Int(3), true))
    );
    assert!(Lua::new().run("tex.catcodetable = 1").is_err());
}

#[derive(Clone, Default)]
struct HostState {
    counts: BTreeMap<i64, i64>,
    dimens: BTreeMap<i64, i64>,
    strings: BTreeMap<String, String>,
    nodes: Vec<NodeSnapshot>,
    pdf_calls: Vec<(String, Vec<PdfValue>)>,
    pdf_result: PdfValue,
    callbacks: Vec<(String, Option<CallbackState>)>,
    hashtokens: Vec<String>,
    primitives: Vec<String>,
    extra: Vec<String>,
    scan_int: i64,
    next_token: Option<TokenData>,
    named: BTreeMap<String, TexValue>,
    named_sets: Vec<(String, TexValue, bool)>,
    catcodes: BTreeMap<i64, i64>,
    table_valid: std::collections::BTreeSet<i64>,
    table_codes: BTreeMap<(i64, i64), i64>,
    table_sets: Vec<(i64, i64, i64, bool, bool)>,
}

#[derive(Clone, Default)]
struct TestHost(Rc<RefCell<HostState>>);

impl TestHost {
    fn new() -> TestHost {
        TestHost(Rc::new(RefCell::new(HostState::default())))
    }
}

impl Host for TestHost {
    fn tex_get(&mut self, kind: TexKind, register: &TexRegister) -> Result<TexValue, String> {
        match (kind, register) {
            (TexKind::Count, TexRegister::Index(index)) => {
                Ok(TexValue::Int(*self.0.borrow().counts.get(index).unwrap_or(&0)))
            }
            (TexKind::Dimen, TexRegister::Index(index)) => {
                Ok(TexValue::Int(*self.0.borrow().dimens.get(index).unwrap_or(&0)))
            }
            (TexKind::Toks, TexRegister::Index(index)) => {
                let key = format!("toks{index}");
                Ok(TexValue::String(self.0.borrow().strings.get(&key).cloned().unwrap_or_default()))
            }
            (TexKind::Attribute, TexRegister::Index(_)) => Ok(TexValue::Int(-2147483647)),
            (TexKind::Catcode, TexRegister::Index(index)) => Ok(TexValue::Int(
                self.0.borrow().catcodes.get(index).copied().unwrap_or(12),
            )),
            _ => Ok(TexValue::Nil),
        }
    }

    fn tex_set(
        &mut self,
        kind: TexKind,
        register: &TexRegister,
        value: TexValue,
    ) -> Result<(), String> {
        match (kind, register, value) {
            (TexKind::Count, TexRegister::Index(index), TexValue::Int(value)) => {
                self.0.borrow_mut().counts.insert(*index, value);
            }
            (TexKind::Dimen, TexRegister::Index(index), TexValue::Int(value)) => {
                self.0.borrow_mut().dimens.insert(*index, value);
            }
            (TexKind::Toks, TexRegister::Index(index), TexValue::String(value)) => {
                self.0.borrow_mut().strings.insert(format!("toks{index}"), value);
            }
            (TexKind::Catcode, TexRegister::Index(index), TexValue::Int(value)) => {
                self.0.borrow_mut().catcodes.insert(*index, value);
            }
            _ => return Err("unsupported register in TestHost".to_string()),
        }
        Ok(())
    }

    fn tex_hashtokens(&mut self) -> Result<Vec<String>, String> {
        Ok(self.0.borrow().hashtokens.clone())
    }

    fn tex_primitives(&mut self) -> Result<Vec<String>, String> {
        Ok(self.0.borrow().primitives.clone())
    }

    fn tex_extraprimitives(&mut self, _groups: &[String]) -> Result<Vec<String>, String> {
        Ok(self.0.borrow().extra.clone())
    }

    fn node_write(&mut self, nodes: &[NodeSnapshot]) -> Result<(), String> {
        self.0.borrow_mut().nodes.extend_from_slice(nodes);
        Ok(())
    }

    fn pdf_call(&mut self, name: &str, args: &[PdfValue]) -> Result<PdfValue, String> {
        self.0.borrow_mut().pdf_calls.push((name.to_string(), args.to_vec()));
        Ok(self.0.borrow().pdf_result.clone())
    }

    fn callback_registered(&mut self, name: &str, state: Option<CallbackState>) {
        self.0.borrow_mut().callbacks.push((name.to_string(), state));
    }

    fn token_scan(&mut self, request: &TokenScanRequest) -> Result<TokenScanValue, String> {
        match request {
            TokenScanRequest::Int => Ok(TokenScanValue::Int(self.0.borrow().scan_int)),
            TokenScanRequest::Dimen { infinity, .. } => Ok(TokenScanValue::Dimen {
                value: 65536,
                order: if *infinity { 1 } else { 0 },
            }),
            _ => Ok(TokenScanValue::Nil),
        }
    }

    fn token_get_next(&mut self) -> Result<Option<TokenData>, String> {
        Ok(self.0.borrow().next_token.clone())
    }

    fn token_put_next(&mut self, _tokens: &[TokenData]) -> Result<(), String> {
        Ok(())
    }

    fn token_expand(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn tex_get_named(&mut self, name: &str) -> Result<TexValue, String> {
        self.0
            .borrow()
            .named
            .get(name)
            .cloned()
            .ok_or_else(|| format!("prelum-lua: unknown eqtb name '{name}'"))
    }

    fn tex_set_named(&mut self, name: &str, value: TexValue) -> Result<(), String> {
        self.0
            .borrow_mut()
            .named
            .insert(name.to_string(), value);
        Ok(())
    }

    fn tex_set_named_global(
        &mut self,
        name: &str,
        value: TexValue,
        global: bool,
    ) -> Result<(), String> {
        self.0
            .borrow_mut()
            .named_sets
            .push((name.to_string(), value.clone(), global));
        self.tex_set_named(name, value)
    }

    fn tex_catcode_table_valid(&mut self, table: i64) -> bool {
        if self.0.borrow().table_valid.contains(&table) {
            return true;
        }
        if table == 0 {
            return true;
        }
        matches!(
            self.0.borrow().named.get("catcodetable"),
            Some(TexValue::Int(active)) if *active == table
        )
    }

    fn tex_get_catcode_in_table(&mut self, table: i64, ch: i64) -> Result<i64, String> {
        if let Some(&value) = self.0.borrow().table_codes.get(&(table, ch)) {
            return Ok(value);
        }
        if self.0.borrow().table_valid.contains(&table) {
            return Ok(12);
        }
        let active = self.0.borrow().named.get("catcodetable").cloned();
        match active {
            Some(TexValue::Int(active)) if active == table => {
                let value = self.tex_get(TexKind::Catcode, &TexRegister::Index(ch))?;
                Ok(match value {
                    TexValue::Int(code) => code,
                    _ => 12,
                })
            }
            Some(_) => Ok(12),
            None => Err(format!(
                "prelum-lua: tex.getcatcode({table},{ch}) requires a host hook (none installed)"
            )),
        }
    }

    fn tex_set_catcode_in_table(
        &mut self,
        table: i64,
        ch: i64,
        value: i64,
        global: bool,
        protected: bool,
    ) -> Result<bool, String> {
        if self.0.borrow().table_valid.contains(&table) {
            let mut state = self.0.borrow_mut();
            state.table_codes.insert((table, ch), value);
            state
                .table_sets
                .push((table, ch, value, global, protected));
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

#[derive(Clone)]
struct LineHost(i64);

impl Host for LineHost {
    fn tex_input_line_no(&mut self) -> Result<i64, String> {
        Ok(self.0)
    }
}
