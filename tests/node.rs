//! The `node` / `node.direct` read-only mirror surface and its report seam.

#![cfg(feature = "lua")]

use std::cell::RefCell;
use std::rc::Rc;

use prelum_lua::{
    ChunkDestination, Host, Lua, NodeFieldValue, NodeOp, NodeSnapshot, Output,
};

fn text_of(output: &Output) -> String {
    let mut bytes = Vec::new();
    for chunk in &output.chunks {
        if chunk.destination == ChunkDestination::Input {
            bytes.extend_from_slice(&chunk.text);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn text(code: &str) -> String {
    let output = Lua::new().run(code).expect("the chunk runs");
    text_of(&output)
}

fn error(code: &str) -> String {
    Lua::new()
        .run(code)
        .expect_err("the chunk should fail")
        .to_string()
}

#[derive(Default)]
struct HostState {
    writes: Vec<Vec<NodeSnapshot>>,
}

#[derive(Clone, Default)]
struct TestHost(Rc<RefCell<HostState>>);

impl Host for TestHost {
    fn node_write(&mut self, nodes: &[NodeSnapshot]) -> Result<(), String> {
        self.0.borrow_mut().writes.push(nodes.to_vec());
        Ok(())
    }
}

#[test]
fn node_new_types_and_field_roundtrips() {
    assert_eq!(
        text(
            r#"
local g = node.new("glyph", "character")
g.char = 65
g.font = 7
g.lang = 3
g.expansion_factor = 1000
local r = node.new("rule")
r.width = 65536
r.height = 131072
r.depth = 32768
local gl = node.new("glue")
gl.width = 100
gl.stretch = 200
gl.shrink = 50
gl.stretch_order = 1
gl.shrink_order = 2
local k = node.new("kern")
k.kern = -65536
local d = node.new("disc")
d.penalty = 50
local w = node.new("whatsit", "pdf_literal")
w.data = "x"
local h = node.new("hlist")
local v = node.new("vlist")
local child = node.new("glyph", "character")
h.head = child
v.width = 10
tex.sprint(
  node.type(g), ",", g.id, ",", node.getsubtype(g), ",", g.char, ",", g.font, ",",
  node.getwidth(r), ",", node.getheight(r), ",", node.getdepth(r), ",",
  node.getfield(gl, "width"), ",", node.getfield(gl, "stretch"), ",",
  node.getfield(gl, "shrink"), ",", node.getfield(gl, "stretch_order"), ",",
  node.getfield(gl, "shrink_order"), ",",
  node.getkern(k), ",", node.getfield(d, "penalty"), ",",
  node.getfield(w, "data"), ",",
  node.type(h), ",", node.type(v), ",",
  node.getlist(h) == child, ",", tostring(node.getlist(v)), ",",
  node.has_field(g, "char"), ",", node.has_field(g, "bogus"), ",",
  tostring(node.getfield(g, "head"))
)
"#,
        ),
        "glyph,29,1,65,7,65536,131072,32768,100,200,50,1,2,-65536,50,x,hlist,vlist,true,nil,true,false,nil"
    );
}

#[test]
fn node_glue_helpers_roundtrip() {
    assert_eq!(
        text(
            r#"
local g = node.new("glue")
node.setglue(g, 11, 22, 33, 1, 2)
local w, st, sh, so, ho = node.getglue(g)
local d = node.direct.new("glue")
node.direct.setglue(d, 1, 2, 3, 4, 5)
local a, b, c, e, f = node.direct.getglue(d)
tex.sprint(";", w, ",", st, ",", sh, ",", so, ",", ho, ",", a, ",", b, ",", c, ",", e, ",", f)
"#,
        ),
        ";11,22,33,1,2,1,2,3,4,5"
    );
}

#[test]
fn node_direct_new_fields_and_list_links_roundtrip() {
    assert_eq!(
        text(
            r#"
local g = node.direct.new("glyph", "character")
node.direct.setchar(g, 66)
node.direct.setfont(g, 9)
node.direct.setwidth(g, 123)
local h = node.direct.new("hlist")
local child = node.direct.new(29, "character")
node.direct.setfield(h, "head", child)
local d = node.direct.new("disc")
local pre = node.direct.new(29, "character")
node.direct.setdisc(d, pre)
node.direct.setwhd(g, 1, 2, 3)
local width, height, depth = node.direct.getwhd(g)
tex.sprint(
  ";", node.direct.getid(g), ",", node.direct.getsubtype(g), ",",
  node.direct.getchar(g), ",", node.direct.getfont(g), ",",
  node.direct.getwidth(g), ",", width, ",", height, ",", depth, ",",
  node.direct.getlist(h) == child, ",", node.direct.getfield(h, "head") == child, ",",
  node.direct.getdisc(d) == pre, ",",
  node.direct.getnext(h)
)
"#,
        ),
        ";29,1,66,9,1,1,2,3,true,true,true,0"
    );
}

#[test]
fn node_new_rejects_malformed_arguments() {
    for code in [
        r#"node.new(99)"#,
        r#"node.new("bogus")"#,
        r#"node.new(8)"#,
        r#"node.new(8, "bogus")"#,
        r#"node.new(8, 999)"#,
        r#"node.direct.new(99)"#,
        r#"node.direct.new(8)"#,
        r#"node.direct.new(8, "bogus")"#,
    ] {
        let message = error(code);
        assert!(
            message.contains("invalid node id")
                || message.contains("requires the subtype number"),
            "{code}: {message}"
        );
    }
}

#[test]
fn node_field_errors_are_deterministic() {
    assert_eq!(
        text(
            r#"
local g = node.new(29)
local h = node.new("hlist")
tex.sprint(
  tostring(pcall(function() g.subtype = "x" end)), ",",
  tostring(pcall(function() node.setfield(g, "bogus", 1) end)), ",",
  tostring(pcall(function() node.setfield(g, nil, 1) end)), ",",
  tostring(pcall(function() node.setfield(h, "head", 123456) end)), ",",
  tostring((function() local r = node.setfield(nil, "char", 1) return r end)()), ",",
  tostring(g.char)
)
"#,
        ),
        "false,false,false,false,nil,0"
    );
    assert!(error(r#"node.setfield(node.new("hlist"), "head", 123456)"#)
        .contains("node expected"));
    assert!(error(r#"node.direct.setfield(node.direct.new("hlist"), "head", 123456)"#)
        .contains("invalid node reference"));
    assert_eq!(
        text(
            r#"
local g = node.new(29)
g.char = 65
g.subtype = 2
tex.sprint(";", g.char, ",", g.subtype, ",", node.has_field(g, "char"))
"#,
        ),
        ";65,2,true"
    );
}

#[test]
fn node_lists_copies_traversal_and_direct_helpers() {
    assert_eq!(
        text(
            r#"
local a, b, c = node.new(29), node.new(29), node.new(29)
a.char, b.char, c.char = 1, 2, 3
node.setnext(a, b)
node.setnext(b, c)
local full = node.copy_list(a)
local stop = node.copy_list(a, b)
local seen = {}
for n, t, s in node.traverse(a) do
  seen[#seen + 1] = n.char .. ":" .. t .. ":" .. s
end
local ids = {}
for n, s in node.traverse_id(29, a) do
  ids[#ids + 1] = n.char .. ":" .. s
end
local h = node.new("hlist")
local h2 = node.new("hlist")
local x = node.new(29)
node.setnext(h, x)
local removed_head, removed_next = node.remove(h, x)
local inserted_head, inserted = node.insert_before(h, nil, node.new(29))
tex.sprint(
  ";", node.length(a), ",", node.count(29, a), ",", node.tail(a).char, ",",
  node.slide(a) == c, ",",
  node.length(full), ",", node.length(stop), ",", tostring(node.copy_list(nil)), ",",
  table.concat(seen, "|"), ",", table.concat(ids, "|"), ",",
  node.getnext(a).char, ",", node.getprev(b).char, ",",
  removed_head == h, ",", removed_next == nil, ",",
  inserted_head == inserted, ",", node.length(h), ",",
  node.is_node(node.copy(a)), ",",
  tostring(node.copy(nil))
)
"#,
        ),
        ";3,3,3,true,3,1,nil,1:29:0|2:29:0|3:29:0,1:0|2:0|3:0,2,1,true,true,true,1,true,nil"
    );

    assert_eq!(
        text(
            r#"
local a, b, c = node.direct.new(29), node.direct.new(29), node.direct.new(29)
node.direct.setnext(a, b)
node.direct.setnext(b, c)
local full = node.direct.copy_list(a)
local stop = node.direct.copy_list(a, b)
local seen_count, first_id, first_t, first_s = 0, nil, nil, nil
for id, t, s in node.direct.traverse(a) do
  seen_count = seen_count + 1
  if seen_count == 1 then first_id, first_t, first_s = id, t, s end
end
local id_count, id_first, id_first_sub = 0, nil, nil
for id, s in node.direct.traverse_id(29, a) do
  id_count = id_count + 1
  if id_count == 1 then id_first, id_first_sub = id, s end
end
local h = node.direct.new("hlist")
local x = node.direct.new(29)
node.direct.setnext(h, x)
local removed_head, removed_next = node.direct.remove(h, x)
local inserted_head, inserted = node.direct.insert_before(h, nil, node.direct.new(29))
tex.sprint(
  ";", node.direct.length(a), ",", node.direct.count(29, a), ",",
  node.direct.tail(a) == c, ",", node.direct.slide(a) == c, ",",
  node.direct.length(full), ",", node.direct.length(stop), ",",
  node.direct.getnext(a) == b, ",", node.direct.getprev(b) == a, ",",
  seen_count, ",", first_id == a, ",", first_t, ",", first_s, ",",
  id_count, ",", id_first == a, ",", id_first_sub, ",",
  removed_head == h, ",", removed_next == 0, ",",
  inserted_head == inserted, ",", node.direct.length(inserted_head), ",",
  node.direct.is_node(a), ",",
  node.direct.copy(a) ~= a
)
"#,
        ),
        ";3,3,true,true,3,1,true,true,3,true,29,0,3,true,0,true,true,true,2,true,true"
    );
}

#[test]
fn node_write_requires_host_and_reports_ordered_node_ops() {
    let message = error(r#"node.write(node.new(29))"#);
    assert!(message.contains("requires a host hook"), "{message}");
    let direct_message = error(r#"local g = node.direct.new(29) node.direct.write(g)"#);
    assert!(direct_message.contains("requires a host hook"), "{direct_message}");

    let host = TestHost::default();
    let lua = Lua::with_host(Box::new(host.clone()));
    let output = lua
        .run(
            r#"
local g = node.new("glyph", "character")
g.char = 65
node.write(g)
local d = node.direct.new("glyph", "character")
node.direct.setchar(d, 66)
node.direct.write(d)
tex.sprint("ok")
"#,
        )
        .expect("host write runs");
    assert_eq!(text_of(&output), "ok");
    assert_eq!(output.node_ops.len(), 2);
    match &output.node_ops[0] {
        NodeOp::Write { nodes } => {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].node_type, 29);
            assert_eq!(nodes[0].subtype, 1);
            assert_eq!(nodes[0].fields.get("char"), Some(&NodeFieldValue::Int(65)));
        }
    }
    match &output.node_ops[1] {
        NodeOp::Write { nodes } => {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].fields.get("char"), Some(&NodeFieldValue::Int(66)));
        }
    }
    assert_eq!(host.0.borrow().writes.len(), 2);
    assert_eq!(host.0.borrow().writes[0], vec![match &output.node_ops[0] {
        NodeOp::Write { nodes } => nodes[0].clone(),
    }]);
    assert_eq!(host.0.borrow().writes[1], vec![match &output.node_ops[1] {
        NodeOp::Write { nodes } => nodes[0].clone(),
    }]);

    let first = Lua::with_host(Box::new(TestHost::default()))
        .run(r#"local g = node.new(29) g.char = 1 node.write(g)"#)
        .expect("first report");
    let second = Lua::with_host(Box::new(TestHost::default()))
        .run(r#"local g = node.new(29) g.char = 1 node.write(g)"#)
        .expect("second report");
    assert_eq!(first, second);
    assert!(Lua::new()
        .run(r#"local g = node.new(29) g.char = 1 node.write(g)"#)
        .is_err());
}

#[test]
fn node_write_malformed_arguments_and_no_host_hooks() {
    assert!(error(r#"node.write("x")"#).contains("node expected"));
    assert!(error(r#"local g = node.direct.new(29) node.direct.write("x")"#)
        .contains("node id expected"));
    assert_eq!(
        text(r#"node.write() node.direct.write() tex.sprint("ok")"#),
        "ok"
    );

    for code in [
        r#"node.hpack(node.new("hlist"))"#,
        r#"node.vpack(node.new("vlist"))"#,
        r#"node.kerning(node.new(29))"#,
        r#"node.ligaturing(node.new(29))"#,
        r#"node.hyphenating(node.new(29))"#,
        r#"node.mlist_to_hlist(node.new("hlist"), "text", false)"#,
        r#"node.current_attr()"#,
        r#"local g = node.direct.new(29) node.direct.hpack(g)"#,
        r#"local g = node.direct.new(29) node.direct.kerning(g)"#,
    ] {
        let first = error(code);
        let second = error(code);
        assert!(first.contains("requires a host hook"), "{code}: {first}");
        assert_eq!(first, second, "{code}");
    }
}

#[test]
fn node_boundary_report_keeps_chunks_boxes_and_nodes_in_order() {
    let host = TestHost::default();
    let lua = Lua::with_host(Box::new(host));
    let output = lua
        .run(
            r#"
tex.sprint("a")
local g = node.new(29)
g.char = 7
node.write(g)
local h = tex.box[1]
local c = node.copy_list(h)
tex.sprint(c)
"#,
        )
        .expect("chunk runs");
    assert_eq!(output.chunks.len(), 2);
    assert_eq!(output.boxes.len(), 2);
    assert_eq!(output.node_ops.len(), 1);
    assert_eq!(
        output.boxes,
        vec![
            prelum_lua::BoxMove::Read {
                register: 1,
                handle: 1
            },
            prelum_lua::BoxMove::Copy { from: 1, to: 2 },
        ]
    );

    let output = Lua::new()
        .run(
            r#"
local a, b = node.new(29), node.new(29)
a.char = 1
b.char = 2
node.setnext(a, b)
local h = tex.box[2]
node.copy_list(h)
tex.print("z")
"#,
        )
        .expect("chunk runs");
    assert!(output.node_ops.is_empty());
    assert_eq!(output.chunks.len(), 1);
    assert_eq!(output.boxes.len(), 2);
    assert_eq!(
        output.boxes[0],
        prelum_lua::BoxMove::Read {
            register: 2,
            handle: 1,
        }
    );
    assert_eq!(
        output.boxes[1],
        prelum_lua::BoxMove::Copy { from: 1, to: 2 }
    );
}
