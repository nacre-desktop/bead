// SPDX-License-Identifier: MIT
use super::*;
use crate::tests::Fixture;
fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("ui/components")).unwrap();
    fs::write(f.0.join("ui/behavior.luau"),r#"return {
 stores={ query="", scroll=0, selected="b", rows={{id="a",name="Alpha"},{id="b",name="Beta"},{id="c",name="Gamma"}} },
 actions={select=function(s,id) s.selected=id end}, computed={}
}"#).unwrap();
    fs::write(f.0.join("ui/components/card.luau"),r#"local ui=require("bead.ui")
return function(p) return ui.Button {id="tile",text=p.item.name,on_activate=ui.action("select",p.item.id)} end"#).unwrap();
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui")
local Card=require("./components/card")
return ui.Panel {id="panel",width=400,height=240,padding=12,
 ui.Column {gap=8,
  ui.TextInput{id="search",text=ui.bind("query")},
  ui.Row {grow=1,gap=12,
   ui.Column {width="25%",ui.Button{id="nav",text="Home",on_activate=ui.action("select","a")}},
   ui.Scroll{id="scroll",grow=1,scroll=ui.bind("scroll"),
    ui.Grid{columns=2,gap=8,row_height=48,
     ui.Repeat{id="items",model=ui.bind("rows"),key="id",render=function(item)return Card{item=item}end}
    }
   }
  }
 }
}"#).unwrap();
    f
}

fn write_palette(f: &Fixture) {
    fs::write(
        f.0.join("palette.json"),
        r#"{"formatVersion":1,"mode":"dark","colours":{"surface":"202020","surfaceContainer":"282828","surfaceContainerHigh":"303030","surfaceContainerHighest":"383838","onSurface":"eeeeee","onSurfaceVariant":"b0b0b0","primary":"90c0f0","secondary":"a0d0b0","primaryContainer":"405060","onPrimaryContainer":"eeeeee","outline":"707070","outlineVariant":"606060","shadow":"000000"}}"#,
    )
    .unwrap();
}

fn transfer_fixture() -> (Fixture, Session) {
    let f = fixture();
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui")
return ui.Box{id="root",width=160,height=80,
 ui.Button{id="source",position="absolute",left=0,top=0,width=20,height=30,text="Move",drag_payload="widget-7",on_drag=ui.action("select","move")},
 ui.Box{id="zone",position="absolute",left=24,top=0,width=100,height=60,on_drop=ui.action("select","drop-zone")}}"#).unwrap();
    let s = session(&f);
    (f, s)
}

fn clipped_transfer_fixture() -> (Fixture, Session) {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Box{id="root",width=80,height=60,
 ui.Box{id="clip",position="absolute",left=0,top=0,width=10,height=10,clip_children=true,
  ui.Button{id="source",position="absolute",left=0,top=0,width=30,height=30,text="Move",drag_payload="widget-clip",on_drag=ui.action("select","move")}}}"#,
    )
    .unwrap();
    let s = session(&f);
    (f, s)
}

fn activation_transfer_fixture(kind: &str) -> (Fixture, Session) {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {
 stores={count=0,last="",text="initial"},
 actions={activate=function(s,value) s.count=s.count+1;s.last=value end},computed={}
}"#,
    )
    .unwrap();
    let button_flags = if kind == "Button" {
        ",activate_on_release=true,focus_on_pointer=false"
    } else {
        ""
    };
    let text = if kind == "TextInput" {
        "ui.bind(\"text\")"
    } else {
        "\"Move\""
    };
    fs::write(f.0.join("ui/main.luau"),format!(r#"local ui=require("bead.ui")
return ui.Box{{id="root",width=160,height=80,
 ui.{kind}{{id="source",width=80,height=50,text={text},drag_payload="source",on_drag=ui.action("activate","drag"),on_activate=ui.action("activate","click"){button_flags}}}
}}"#)).unwrap();
    let s = session(&f);
    (f, s)
}

#[test]
fn a_buttons_one_line_label_sits_in_the_middle_of_its_height() {
    let row = |props: &str| {
        let f = markup_fixture(&format!(
            r#"ui.Panel{{id="view",width=200,height=100,ui.Button{{id="b",position="absolute",left=0,top=0,text="Join",width=90,font_size=10,{props}}}}}"#
        ));
        let mut s = session(&f);
        let scene = s.reload().unwrap();
        let label = scene.primitives.iter().find_map(|p| match p {
            Primitive::Text { rect, text, .. } if text == "Join" => Some(*rect),
            _ => None,
        });
        label.unwrap()
    };
    // Even padding: centred, taller or shorter than the line. Uneven padding and more lines: from the top.
    for (props, y, h) in [
        ("height=32,padding=4", 9., 14.),
        ("height=20,padding=4", 3., 14.),
        ("height=32,padding=0,padding_top=5", 5., 27.),
        ("height=60,padding=4", 4., 52.),
    ] {
        let rect = row(props);
        assert_eq!((rect.y, rect.h), (y, h), "{props}");
    }
}
#[test]
fn transfer_capture_is_focus_independent_thresholded_and_carries_drop_payload() {
    let (_f, mut s) = transfer_fixture();
    let (x, y) = node_center(&s, "source");
    let focused = s.stores.get("bead.focused").cloned();
    s.capture_pointer(x, y);
    assert_eq!(s.stores.get("bead.focused").cloned(), focused);
    let candidate = s.transfer_candidate().unwrap();
    assert_eq!(candidate.payload, Value::Text("widget-7".into()));
    assert_eq!(candidate.origin, (x, y));
    assert!(candidate.source_rect.2 > 0. && candidate.source_rect.3 > 0.);
    assert!(s.transfer_action(x + 3.99, y, "move").is_none());
    assert!(s.transfer_candidate().is_some());
    assert!(s.transfer_source().is_none());
    let (_, _, move_event) = s.transfer_action(x + 4., y, "move").unwrap();
    assert!(s.transfer_candidate().is_none());
    let Value::List(move_items) = move_event else {
        panic!("move transfer event must be a list")
    };
    assert_eq!(move_items[0]["phase"], serde_json::json!("move"));
    assert!(s.transfer_source().is_some());
    let (target_x, target_y) = node_center(&s, "zone");
    let (source, action, event) = s.transfer_action(target_x, target_y, "drop").unwrap();
    assert_eq!(source, "root.source");
    assert_eq!(action, "select");
    let Value::List(items) = event else {
        panic!("transfer event must be a list")
    };
    assert_eq!(items[0]["source"], serde_json::json!("widget-7"));
    assert_eq!(items[0]["target"], serde_json::json!("drop-zone"));
    assert_eq!(items[0]["target_action"], serde_json::json!("select"));
    assert_eq!(items[0]["phase"], serde_json::json!("drop"));
    assert_eq!(items[0]["start_x"], serde_json::json!(x));
    assert_eq!(items[0]["start_y"], serde_json::json!(y));
    assert_eq!(
        s.drop_targets()
            .iter()
            .map(|node| node.id.as_str())
            .collect::<Vec<_>>(),
        vec!["root.zone"]
    );
    s.finish_transfer();
    assert!(s.transfer_source().is_none());
}

#[test]
fn hover_transfer_candidate_is_readonly_and_respects_clips() {
    let (_f, s) = clipped_transfer_fixture();
    let source = s
        .current_nodes
        .iter()
        .find(|node| node.id.ends_with("source"))
        .expect("clipped transfer source is materialized");
    let source_rect = bead_render::tree::rect(&source.draw);
    let clip = source.clip.expect("source inherits its parent's clip");
    let before_focus = s.stores.get("bead.focused").cloned();
    let before_pressed = s.stores.get("bead.pressed").cloned();

    let inside = (clip.x + clip.w / 2., clip.y + clip.h / 2.);
    let candidate = s
        .transfer_candidate_at(inside.0, inside.1)
        .expect("hover inside the clipped source finds the transfer payload");
    assert_eq!(candidate.payload, Value::Text("widget-clip".into()));
    assert_eq!(candidate.origin, inside);
    assert_eq!(
        candidate.source_rect,
        (source_rect.x, source_rect.y, source_rect.w, source_rect.h)
    );
    assert!(
        s.transfer_candidate().is_none(),
        "hover does not capture a press"
    );
    assert!(s.transfer_source().is_none());

    let outside_clip = (
        source_rect.x + source_rect.w / 2.,
        source_rect.y + source_rect.h / 2.,
    );
    assert!(
        outside_clip.0 >= source_rect.x
            && outside_clip.0 <= source_rect.x + source_rect.w
            && outside_clip.1 >= source_rect.y
            && outside_clip.1 <= source_rect.y + source_rect.h
    );
    assert!(
        s.transfer_candidate_at(outside_clip.0, outside_clip.1)
            .is_none(),
        "a source's visible clip constrains passive transfer eligibility"
    );
    assert_eq!(s.stores.get("bead.focused").cloned(), before_focus);
    assert_eq!(s.stores.get("bead.pressed").cloned(), before_pressed);
}

#[test]
fn transfer_drop_without_target_keeps_pointer_origin_for_source_handlers() {
    let (_f, mut s) = transfer_fixture();
    let (x, y) = node_center(&s, "source");
    s.capture_pointer(x, y);
    assert!(s.transfer_action(x + 4., y, "move").is_some());
    let (source, action, event) = s.transfer_action(x + 250., y + 250., "drop").unwrap();
    assert_eq!(source, "root.source");
    assert_eq!(action, "select");
    let Value::List(items) = event else {
        panic!("targetless transfer event must be a list")
    };
    assert_eq!(items[0]["target"], serde_json::Value::Null);
    assert_eq!(items[0]["target_action"], serde_json::Value::Null);
    assert_eq!(items[0]["start_x"], serde_json::json!(x));
    assert_eq!(items[0]["start_y"], serde_json::json!(y));
    s.finish_transfer();
}

#[test]
fn transfer_capture_follows_unique_semantic_source_and_freezes_initial_geometry() {
    let f = fixture();
    let markup = |parent: &str, left: u32, width: u32, payload: &str| {
        format!(
            r#"local ui=require("bead.ui")
return ui.Box{{id="root",width=240,height=120,
 ui.Box{{id="{parent}",width=220,height=100,
  ui.Button{{id="source",position="absolute",left={left},top=10,width={width},height=30,text="Move",
   drag_payload="{payload}",on_drag=ui.action("select","move")}}}}
}}"#
        )
    };
    fs::write(f.0.join("ui/main.luau"), markup("before", 8, 20, "opaque")).unwrap();
    let mut s = session(&f);
    let (x, y) = node_center(&s, "source");
    s.capture_pointer(x, y);
    let (_, _, move_event) = s.transfer_action(x + 4., y, "move").unwrap();
    let Value::List(records) = move_event else {
        panic!("move event list")
    };
    assert_eq!(records[0]["width"], serde_json::json!(20.));
    assert_eq!(records[0]["height"], serde_json::json!(30.));
    assert_eq!(records[0]["grab_x"], serde_json::json!(10.));
    assert_eq!(records[0]["grab_y"], serde_json::json!(15.));

    fs::write(f.0.join("ui/main.luau"), markup("after", 80, 80, "opaque")).unwrap();
    let scene = s.reload().unwrap();
    s.commit(scene);
    let (source, action, event) = s.transfer_action(x + 10., y + 10., "drop").unwrap();
    assert_eq!(
        source, "root.after.source",
        "semantic fallback follows a unique source whose parent changed"
    );
    assert_eq!(action, "select");
    let Value::List(records) = event else {
        panic!("drop event list")
    };
    assert_eq!(
        records[0]["width"],
        serde_json::json!(20.),
        "source extent remains frozen at pointer capture"
    );
    assert_eq!(records[0]["height"], serde_json::json!(30.));
    assert_eq!(records[0]["grab_x"], serde_json::json!(10.));
    assert_eq!(records[0]["grab_y"], serde_json::json!(15.));
}

#[test]
fn transfer_capture_rejects_changed_or_ambiguous_semantic_sources() {
    let source = |id: &str, payload: &str| {
        format!(
            r#"local ui=require("bead.ui")
return ui.Box{{id="root",width=240,height=120,
 ui.Box{{id="{id}",width=220,height=100,
  ui.Button{{id="first",position="absolute",left=8,top=10,width=20,height=30,text="Move",
   drag_payload="{payload}",on_drag=ui.action("select","move")}}}}
}}"#
        )
    };
    let make = || {
        let f = fixture();
        fs::write(f.0.join("ui/main.luau"), source("before", "opaque")).unwrap();
        let s = session(&f);
        (f, s)
    };
    let (f, mut changed) = make();
    let (x, y) = node_center(&changed, "first");
    changed.capture_pointer(x, y);
    assert!(changed.transfer_action(x + 4., y, "move").is_some());
    fs::write(f.0.join("ui/main.luau"), source("after", "changed")).unwrap();
    let scene = changed.reload().unwrap();
    changed.commit(scene);
    assert!(
        changed.transfer_action(x + 8., y, "drop").is_none(),
        "payload replacement cancels capture"
    );

    let (f, mut ambiguous) = make();
    let (x, y) = node_center(&ambiguous, "first");
    ambiguous.capture_pointer(x, y);
    assert!(ambiguous.transfer_action(x + 4., y, "move").is_some());
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui")
return ui.Box{id="root",width=240,height=120,
 ui.Box{id="after",width=220,height=100,
  ui.Button{id="one",position="absolute",left=8,top=10,width=20,height=30,text="One",drag_payload="opaque",on_drag=ui.action("select","move")},
  ui.Button{id="two",position="absolute",left=48,top=10,width=20,height=30,text="Two",drag_payload="opaque",on_drag=ui.action("select","move")}}}
"#).unwrap();
    let scene = ambiguous.reload().unwrap();
    ambiguous.commit(scene);
    assert!(
        ambiguous.transfer_action(x + 8., y, "drop").is_none(),
        "ambiguous semantic fallback cancels capture"
    );
}

#[test]
fn draggable_box_click_below_threshold_activates_once_on_release() {
    let (_f, mut s) = activation_transfer_fixture("Box");
    let (x, y) = node_center(&s, "source");
    let focus = s.stores.get("bead.focused").cloned();
    assert!(
        s.press_action_at(x, y).is_none(),
        "host routing defers a draggable action until release"
    );
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.focused").cloned(),
        focus,
        "draggable controls do not take keyboard focus"
    );
    assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));
    assert!(s.transfer_action(x + 3.99, y, "move").is_none());
    let scene = s.release().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(1.)));
    assert_eq!(s.stores.get("last"), Some(&Value::Text("click".into())));
}

#[test]
fn draggable_row_click_below_threshold_activates_once_on_release() {
    let (_f, mut s) = activation_transfer_fixture("Row");
    let (x, y) = node_center(&s, "source");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));
    let scene = s.release().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(1.)));
    assert_eq!(s.stores.get("last"), Some(&Value::Text("click".into())));
}

#[test]
fn host_owned_release_clears_press_without_replaying_deferred_action() {
    let (_f, mut s) = activation_transfer_fixture("Box");
    let (x, y) = node_center(&s, "source");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));
    let _scene = s
        .update(BTreeMap::from([(
            "last".into(),
            Value::Text("host-side-effect".into()),
        )]))
        .unwrap()
        .unwrap();
    let scene = s.release_without_activation().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));
    assert_eq!(
        s.stores.get("last"),
        Some(&Value::Text("host-side-effect".into()))
    );
    assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(false)));
}

#[test]
fn draggable_text_field_keeps_its_normal_pointer_focus() {
    let (_f, mut s) = activation_transfer_fixture("TextInput");
    let (x, y) = node_center(&s, "source");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.focused"),
        Some(&Value::Text("root.source".into()))
    );
}

#[test]
fn draggable_box_threshold_cancels_click_activation() {
    let (_f, mut s) = activation_transfer_fixture("Box");
    let (x, y) = node_center(&s, "source");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert!(s.transfer_action(x + 4., y, "move").is_some());
    assert!(s.transfer_action(x + 8., y, "drop").is_some());
    // B0583: the canceled release shows nothing new, so it stages no frame.
    assert!(s.release().unwrap().is_none());
    assert_eq!(
        s.stores.get("count"),
        Some(&Value::Number(0.)),
        "dragging the Box must not run its click action"
    );
}

#[test]
fn draggable_button_threshold_cancels_its_deferred_click() {
    let (_f, mut s) = activation_transfer_fixture("Button");
    let (x, y) = node_center(&s, "source");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert!(s.transfer_action(x + 4., y, "move").is_some());
    assert!(s.transfer_action(x + 8., y, "drop").is_some());
    // B0583: the canceled release shows nothing new, so it stages no frame.
    assert!(s.release().unwrap().is_none());
    assert_eq!(
        s.stores.get("count"),
        Some(&Value::Number(0.)),
        "transfer cancels deferred Button activation"
    );
}

#[test]
fn source_disappearing_after_threshold_cannot_fall_back_to_click() {
    let (f, mut s) = activation_transfer_fixture("Box");
    let (x, y) = node_center(&s, "source");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui")
return ui.Box{id="root",width=160,height=80,
 ui.Box{id="source",width=80,height=50,text="Move",drag_payload="changed",on_drag=ui.action("activate","drag"),on_activate=ui.action("activate","click")}}
"#).unwrap();
    let scene = s.reload().unwrap();
    s.commit(scene);
    assert!(s.transfer_action(x + 4., y, "move").is_none());
    if let Some(scene) = s.release().unwrap() {
        s.commit(scene);
    }
    assert_eq!(
        s.stores.get("count"),
        Some(&Value::Number(0.)),
        "crossing the threshold permanently suppresses the press action even if source validation fails"
    );
    assert_eq!(
        s.stores.get("bead.pressed"),
        Some(&Value::Bool(false)),
        "reload may already have settled the invalidated press"
    );
}

#[test]
fn rejected_view_update_keeps_transfer_snapshot_on_committed_nodes() {
    let (f, mut s) = transfer_fixture();
    let (x, y) = node_center(&s, "source");
    s.capture_pointer(x, y);
    assert!(s.transfer_action(x + 4., y, "move").is_some());
    fs::write(
        f.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nreturn ui.Box{id='bad',bogus=true}",
    )
    .unwrap();
    assert!(s.reload().is_err());
    let (target_x, target_y) = node_center(&s, "zone");
    assert!(
        s.transfer_action(target_x, target_y, "drop").is_some(),
        "rejected view reload retains the committed source and drop metadata"
    );
}

#[test]
fn polyline_parser_rejects_out_of_range_and_oversized_points() {
    let invalid = [
        "{{-0.1,0.5},{1,1}}".to_string(),
        format!(
            "{{{}}}",
            (0..257).map(|_| "{0.5,0.5}").collect::<Vec<_>>().join(",")
        ),
    ];
    for points in invalid {
        let f = fixture();
        fs::write(f.0.join("ui/main.luau"), format!("local ui=require('bead.ui')\nreturn ui.Polyline{{id='chart',width=100,height=40,points={points}}}" )).unwrap();
        let mut session = f.session();
        session.entry = "ui/main.luau".into();
        assert!(session.reload().is_err());
    }
    for points in ["{}", "{{0.5,0.5}}"] {
        let f = fixture();
        fs::write(f.0.join("ui/main.luau"), format!("local ui=require('bead.ui')\nreturn ui.Polyline{{id='chart',width=100,height=40,points={points}}}")).unwrap();
        let mut session = f.session();
        session.entry = "ui/main.luau".into();
        assert!(session.reload().is_ok());
    }
}
fn session(f: &Fixture) -> Session {
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    let scene = session.reload().unwrap();
    session.check_sources().unwrap();
    session.commit(scene);
    session
}

#[test]
fn host_theme_reaches_default_text_and_embedded_kit_icons() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
local kit=require("bead.kit")
local measure=require("bead.widgets.measure")
return ui.Column{id="root",width=200,height=100,
 ui.Text{id="gradient-policy",text=kit.tokens.gradients and "gradients" or "flat",height=20},
 ui.Text{id="default-family",text=measure.ellipsize("host-sans",100),width=kit.tokens.spacing.md,height=24},
 kit.IconButton{id="icon",text="host-icon"}}"#,
    )
    .unwrap();
    let mut tokens = crate::theme::defaults();
    tokens["spacing"]["md"] = 73.into();
    tokens["fonts"]["sans"] = "Alternate Host Sans".into();
    tokens["fonts"]["icon"] = "Alternate Host Icons".into();
    tokens["gradients"] = false.into();
    crate::theme::with_test_tokens(tokens, || {
        let session = session(&f);
        let text = session
            .current
            .primitives
            .iter()
            .find_map(|primitive| match primitive {
                Primitive::Text {
                    rect, text, family, ..
                } if text == "host-sans" => Some((*rect, family.as_str())),
                _ => None,
            })
            .expect("default text node");
        assert_eq!(text.0.w, 73.);
        assert_eq!(text.1, "Alternate Host Sans");
        assert!(session.current.primitives.iter().any(|primitive| matches!(
            primitive, Primitive::Text { text, .. } if text == "flat"
        )));
        assert!(session.current.primitives.iter().any(|primitive| matches!(
            primitive,
            Primitive::Text { text, family, .. }
                if text == "host-icon" && family == "Alternate Host Icons"
        )));
    });
}

#[test]
fn collection_switcher_is_absent_for_single_group_and_lists_host_actions() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={name="",current="two",last="",opened=false,scroll=0},actions={toggle=function(s) s.opened=not s.opened end,switch=function(s,id) s.current=id end,create=function(s) s.last="create" end,rename=function(s,id) s.last=id end,commit=function(s) s.last="commit:"..s.name end,cancel=function(s) s.last="cancel" end,host=function(s) s.last="wallpaper" end},computed={}}"#,
    ).unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui") local kit=require("bead.kit")
return ui.Column{id="root",width=600,height=800,gap=8,
 kit.CollectionSwitcher{id="plain",groups={{id="one",label="One"}},current="one"},
 kit.CollectionSwitcher{id="desks",groups={{id="one",label="One"},{id="two"}},current=ui.bind("current"),
  height=28,on_toggle="toggle"},
 kit.CollectionSwitcherMenu{id="menu",groups={{id="one",label="One"},{id="two"}},current=ui.bind("current"),height=320,scroll=ui.bind("scroll"),
  on_switch="switch",on_create="create",on_rename="rename",create_label="Create desk",
  editing={value="name",label="Desk name"},on_commit="commit",on_cancel="cancel",
  actions={{id="wallpaper",label="Set current wallpaper",action="host"}}}}
"#,
    ).unwrap();
    let mut s = f.session();
    s.entry = "ui/main.luau".into();
    let scene = s.reload().unwrap();
    s.commit(scene);
    let texts: Vec<_> = s
        .current
        .primitives
        .iter()
        .filter_map(|p| match p {
            Primitive::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let plain_nodes: Vec<_> = s
        .current_nodes
        .iter()
        .filter(|node| node.id.ends_with("plain"))
        .collect();
    assert!(plain_nodes.iter().all(|node| node.action.is_none()));
    assert!(plain_nodes.iter().all(|node| {
        let bounds = rect(&node.draw);
        bounds.w == 0. || bounds.h == 0.
    }));
    assert!(texts.contains(&"2"));
    let badge = s
        .current_nodes
        .iter()
        .find(|node| node.id.ends_with("desks"))
        .expect("collection badge node");
    let badge_bounds = rect(&badge.draw);
    assert_eq!(badge_bounds.h, 28.);
    assert!(
        s.current.primitives.iter().any(|primitive| matches!(
            primitive,
            Primitive::Text { text, rect, .. }
                if *text == "2"
                    && rect.x >= badge_bounds.x
                    && rect.y >= badge_bounds.y
                    && rect.x + rect.w <= badge_bounds.x + badge_bounds.w
                    && rect.y + rect.h <= badge_bounds.y + badge_bounds.h
        )),
        "the badge label must fit vertically inside its 28px target: {badge_bounds:?}"
    );
    assert!(texts.contains(&"Rename"));
    assert!(texts.contains(&"Save"));
    assert!(texts.contains(&"Cancel"));
    assert!(texts.contains(&"Desk name"));
    assert!(texts.contains(&"Set current wallpaper"));
    // B0366: every menu row is the kit's 40 px control height, so a body-size label is not clipped.
    for (id, label) in [
        ("save-name", "Save"),
        ("cancel-name", "Cancel"),
        ("rename-two", "Rename"),
        ("host-wallpaper", "Set current wallpaper"),
    ] {
        let node = s
            .current_nodes
            .iter()
            .find(|node| node.id.ends_with(id))
            .unwrap_or_else(|| panic!("missing {id} menu row"));
        let bounds = rect(&node.draw);
        assert!(
            bounds.w >= 88. && bounds.h == 40.,
            "{id} target is not a 40 px row: {bounds:?}"
        );
        assert!(
            s.current.primitives.iter().any(|primitive| matches!(
                primitive,
                Primitive::Text { text, rect, .. }
                    if *text == label
                        && rect.x >= bounds.x
                        && rect.y >= bounds.y
                        && rect.x + rect.w <= bounds.x + bounds.w
                        && rect.y + rect.h <= bounds.y + bounds.h
            )),
            "{label} label must fit inside its button target: {bounds:?}"
        );
    }

    let (x, y) = collection_node_center(&s, "desks");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("opened"), Some(&Value::Bool(true)));
    let (x, y) = collection_node_center(&s, "rename-two");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("last"), Some(&Value::Text("two".into())));
    let (x, y) = collection_node_center(&s, "group-name");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    let scene = s.key("Focus", false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("name"), Some(&Value::Text("Focus".into())));
    let (x, y) = collection_node_center(&s, "save-name");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("last"),
        Some(&Value::Text("commit:Focus".into()))
    );
    let (x, y) = collection_node_center(&s, "group-one");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("current"), Some(&Value::Text("one".into())));
}

fn collection_node_center(session: &Session, suffix: &str) -> (f32, f32) {
    let node = session
        .current_nodes
        .iter()
        .find(|node| node.id.ends_with(suffix))
        .unwrap();
    let bounds = rect(&node.draw);
    (bounds.x + bounds.w / 2., bounds.y + bounds.h / 2.)
}

#[test]
fn collection_switcher_menu_exposes_host_create_action() {
    let f = fixture();
    write_palette(&f);
    fs::write(f.0.join("ui/behavior.luau"),
        r#"return {stores={created=false},actions={create=function(s) s.created=true end},computed={}}"#).unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui") local kit=require("bead.kit")
return ui.Box{id="root",width=400,height=300,
 kit.CollectionSwitcherMenu{id="menu",groups={},on_create="create",create_label="Create desk"}}
"#,
    )
    .unwrap();
    let mut s = f.session();
    s.entry = "ui/main.luau".into();
    let scene = s.reload().unwrap();
    s.commit(scene);
    assert!(
        s.current
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Text{text,..} if text=="Create desk"))
    );
    let (x, y) = collection_node_center(&s, "create");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("created"), Some(&Value::Bool(true)));
}

/// B0366: the height helper matches the menu's laid-out natural height for the same props.
#[test]
fn collection_switcher_menu_height_matches_its_natural_layout() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={name=""},actions={a=function() end},computed={}}"#,
    )
    .unwrap();
    for editing in ["nil", r#"{value="name",label="Desk name"}"#] {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                r#"local ui=require("bead.ui") local kit=require("bead.kit")
local p={{id="menu",groups={{{{id="one",label="One"}},{{id="two"}}}},on_switch="a",on_rename="a",on_create="a",
  on_commit="a",on_cancel="a",editing={editing},actions={{{{id="x",label="Set",action="a"}}}}}}
return ui.Row{{id="root",width=600,height=800,align="start",
 kit.CollectionSwitcherMenu(p),
 kit.Button{{id="probe",width=10,text="p",on_activate=ui.action("a"),height=kit.CollectionSwitcherMenuHeight(p)}}}}
"#
            ),
        )
        .unwrap();
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        let scene = s.reload().unwrap();
        s.commit(scene);
        let bounds = |suffix: &str| {
            rect(
                &s.current_nodes
                    .iter()
                    .find(|node| node.id.ends_with(suffix))
                    .unwrap_or_else(|| panic!("missing {suffix}"))
                    .draw,
            )
        };
        // The menu spans its first row's top to its last row's bottom.
        let (first, last) = (bounds("group-one"), bounds("host-x"));
        assert!(bounds("probe").h > 0.);
        assert_eq!(
            bounds("probe").h,
            last.y + last.h - first.y,
            "editing={editing}"
        );
    }
}

fn nested_scroll_session(inner_content: &str) -> (Fixture, Session) {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={query="",scroll=0,inner=0,inner_extent=180,selected=""},actions={select=function()end},computed={}}"#,
    ).unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        format!(
            r#"local ui=require("bead.ui")
return ui.Panel{{id="panel",width=220,height=150,
 ui.Scroll{{id="outer",width=200,height=90,scroll=ui.bind("scroll"),
 ui.Column{{id="outer-content",width=200,gap=4,shrink=0,
   ui.Scroll{{id="inner",width=180,height=40,scroll=ui.bind("inner"),{inner_content}}},
   ui.Box{{id="tail",width=180,height=150,shrink=0}}
  }}
 }}
}}"#
        ),
    )
    .unwrap();
    let s = session(&f);
    (f, s)
}

fn scroll_center(s: &Session, suffix: &str) -> (f32, f32) {
    let node = s
        .current_nodes
        .iter()
        .find(|node| node.id.ends_with(suffix))
        .unwrap();
    let bounds = rect(&node.draw);
    (bounds.x + bounds.w / 2., bounds.y + bounds.h / 2.)
}

/// A fixture whose view is `main` (the markup after `return`).
fn markup_fixture(main: &str) -> Fixture {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={query="ab",scroll=0,inner=0,selected=""},actions={select=function()end},computed={}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        format!("local ui=require(\"bead.ui\")\nreturn {main}"),
    )
    .unwrap();
    f
}

/// The `outer` and `inner` scroll limits of `main`.
fn scroll_limits(main: &str) -> (Option<f64>, Option<f64>) {
    let f = markup_fixture(main);
    let s = session(&f);
    let limit = |suffix: &str| {
        s.current_nodes
            .iter()
            .find(|n| n.id.ends_with(suffix))
            .and_then(|n| n.scroll_limit)
    };
    (limit("outer"), limit("inner"))
}

/// The `scroll` and `inner` stores.
fn offsets(s: &Session) -> [Option<&Value>; 2] {
    [s.stores.get("scroll"), s.stores.get("inner")]
}

const STAGE: &str = r#"ui.Panel{id="view",width=220,height=150,
 ui.Scroll{id="stage",scoped=false,width=200,height=90,scroll=ui.bind("scroll"),
  ui.Column{width=200,shrink=0,
   ui.Box{id="pad",width=180,height=200,shrink=0},
   ui.TextInput{id="search",text=ui.bind("query"),width=180,height=40,shrink=0}}}"#;

#[test]
fn unscoped_scroll_keeps_its_childrens_ids_and_a_host_focus_shows_its_target() {
    // B0526: `scoped=false` adds no `stage` segment, so a host's full id still names the input.
    let f = markup_fixture(&format!("{STAGE}}}"));
    let mut s = session(&f);
    let ids: Vec<_> = s.current_nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&"view.search") && ids.contains(&"view.stage"));
    let focus = BTreeMap::from([("bead.focused".into(), Value::Text("view.search".into()))]);
    let scene = s.update_model(focus).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.focused"),
        Some(&Value::Text("view.search".into()))
    );
    // The input sits at 200..240 of a 90 px viewport: the host's focus scrolls it in by 150, eased (B0572).
    ease_for(&mut s, 1.);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(150.)));
    for (main, message) in [
        (
            format!(r#"{STAGE},ui.Box{{id="search",width=10,height=10}}}}"#),
            "duplicate or too long view id view.search",
        ),
        (
            r#"ui.Panel{id="view",ui.Box{id="box",scoped=false}}"#.to_owned(),
            "scoped needs a Scroll",
        ),
    ] {
        let f = markup_fixture(&main);
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        let Err(error) = s.reload() else {
            panic!("no error: {message}");
        };
        assert!(error.file.ends_with("ui/main.luau") && error.line >= 2);
        assert!(error.message.contains(message), "{}", error.message);
    }
}

#[test]
fn tab_scrolls_every_ancestor_scroll_the_least_that_shows_the_focus() {
    // B0526. Outer viewport 0..90 over a 190 px page; inner viewport 30..130 over 330 px rows.
    let f = markup_fixture(
        r#"ui.Panel{id="view",width=220,height=150,
 ui.Scroll{id="outer",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Column{id="page",width=200,shrink=0,
   ui.Button{id="top",text="t",width=100,height=30,shrink=0,on_activate=ui.action("select","a")},
   ui.Scroll{id="inner",width=180,height=100,shrink=0,scroll=ui.bind("inner"),
    ui.Column{id="rows",width=180,shrink=0,
     ui.Box{id="pad",width=180,height=200,shrink=0},
     ui.Button{id="deep",text="d",width=100,height=30,shrink=0,on_activate=ui.action("select","b")},
     ui.Box{id="more",width=180,height=100,shrink=0}}},
   ui.Box{id="tail",width=180,height=60,shrink=0}}}}"#,
    );
    let mut s = session(&f);
    let (zero, n) = (Value::Number(0.), Value::Number);
    for expected in [
        // `top` is visible: no scroll.
        [zero.clone(), zero.clone()],
        // `deep` (200..230 of the rows) ends at the inner viewport's end, then at the outer's.
        [n(40.), n(130.)],
        // Back to `top`: only the outer Scroll has to move.
        [zero.clone(), n(130.)],
    ] {
        let scene = s.focus_next(false).unwrap().unwrap();
        s.commit(scene);
        assert_eq!(offsets(&s), [Some(&expected[0]), Some(&expected[1])]);
    }
}

/// B0568: a host model write of `bead.reveal`.
fn reveal(id: &str) -> BTreeMap<String, Value> {
    BTreeMap::from([("bead.reveal".into(), Value::Text(id.into()))])
}

/// Stage the reveal eases `seconds` after they started.
fn ease_for(s: &mut Session, seconds: f64) {
    for m in &mut s.keyboard_scroll {
        m.started = std::time::Instant::now() - std::time::Duration::from_secs_f64(seconds);
    }
    if let Some(scene) = s.update(BTreeMap::new()).unwrap() {
        s.commit(scene);
    }
}

#[test]
fn a_host_reveal_eases_the_scroll_the_least_that_shows_the_node() {
    // B0568. A 90 px viewport with a 0.4 s linear `motion` over `top` 0..30 and `row` 230..260.
    let f = markup_fixture(
        r#"ui.Panel{id="view",width=220,height=150,
 ui.Scroll{id="list",width=200,height=90,scroll=ui.bind("scroll"),motion={duration=0.4,curve="linear"},
  ui.Column{width=200,shrink=0,
   ui.Box{id="top",width=180,height=30,shrink=0},
   ui.Box{id="pad",width=180,height=200,shrink=0},
   ui.Box{id="row",width=180,height=30,shrink=0},
   ui.Box{id="tail",width=180,height=100,shrink=0}}}}"#,
    );
    let mut s = session(&f);
    let scroll = |s: &Session| match s.stores.get("scroll") {
        Some(Value::Number(n)) => *n,
        other => panic!("{other:?}"),
    };
    let cleared = Some(Value::Text(String::new()));
    // A node in view and an unknown id: one frame, nothing moves, no frame is asked for.
    let due = s.preview_deadline();
    for id in ["view.list.top", "view.list.nowhere"] {
        generation::reset_materialize_calls();
        if let Some(scene) = s.update_model(reveal(id)).unwrap() {
            s.commit(scene);
        }
        assert_eq!(generation::materialize_calls(), 1, "{id}");
        assert_eq!(scroll(&s), 0., "{id}");
        assert!(
            s.keyboard_scroll.is_empty() && s.preview_deadline() == due,
            "{id}"
        );
        assert_eq!(s.stores.get("bead.reveal").cloned(), cleared, "{id}");
    }
    // The end is B0526's least move: `row` ends at the viewport's end.
    let least = Session::reveal(&s.current_nodes, &s.current, &s.stores, "view.list.row");
    assert_eq!(
        least,
        BTreeMap::from([("scroll".into(), Value::Number(170.))])
    );
    let scene = s.update_model(reveal("view.list.row")).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("bead.reveal").cloned(), cleared);
    assert_eq!(scroll(&s), 0., "the write's own frame starts the ease");
    assert!(s.preview_deadline().is_some(), "the ease asks for frames");
    ease_for(&mut s, 0.2);
    assert!((scroll(&s) - 85.).abs() < 5., "half way: {}", scroll(&s));
    ease_for(&mut s, 0.4);
    assert_eq!(scroll(&s), 170.);
    assert!(s.keyboard_scroll.is_empty());
}

#[test]
fn a_host_reveal_with_a_page_switch_shows_the_row_of_the_new_page() {
    // B0568: `row_b` exists only in the frame the write itself builds; it lands at 200..230.
    let f = markup_fixture(
        r#"ui.Panel{id="view",width=220,height=150,
 ui.Scroll{id="list",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Column{width=200,shrink=0,
   ui.Box{id="pad",width=180,height=200,shrink=0},
   ui.resolve_for_check(ui.bind("selected"))=="b" and ui.Box{id="row_b",width=180,height=30,shrink=0} or nil,
   ui.Box{id="tail",width=180,height=100,shrink=0}}}}"#,
    );
    let mut s = session(&f);
    let row = |s: &Session| s.current.layers.iter().any(|l| l.id == "view.list.row_b");
    assert!(!row(&s));
    let mut write = reveal("view.list.row_b");
    write.insert("selected".into(), Value::Text("b".into()));
    let scene = s.update_model(write).unwrap().unwrap();
    s.commit(scene);
    assert!(row(&s));
    ease_for(&mut s, 1.);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(140.)));
    assert_eq!(
        s.stores.get("bead.reveal"),
        Some(&Value::Text(String::new()))
    );
}

#[test]
fn a_host_reveal_moves_every_nested_scroll() {
    // B0568, in the B0526 Tab layout: outer viewport 0..90, inner 30..130 over `deep` at 200..230.
    let f = markup_fixture(
        r#"ui.Panel{id="view",width=220,height=150,
 ui.Scroll{id="outer",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Column{width=200,shrink=0,
   ui.Box{id="top",width=180,height=30,shrink=0},
   ui.Scroll{id="inner",width=180,height=100,shrink=0,scroll=ui.bind("inner"),
    ui.Column{width=180,shrink=0,
     ui.Box{id="pad",width=180,height=200,shrink=0},
     ui.Box{id="deep",width=180,height=30,shrink=0},
     ui.Box{id="more",width=180,height=100,shrink=0}}},
   ui.Box{id="tail",width=180,height=60,shrink=0}}}}"#,
    );
    let mut s = session(&f);
    let scene = s
        .update_model(reveal("view.outer.inner.deep"))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(s.keyboard_scroll.len(), 2, "both Scrolls ease");
    ease_for(&mut s, 1.);
    let (outer, inner) = (Value::Number(40.), Value::Number(130.));
    assert_eq!(offsets(&s), [Some(&outer), Some(&inner)]);
    assert!(s.keyboard_scroll.is_empty());
}

#[test]
fn a_horizontal_scroll_takes_x_wheel_deltas_and_arrow_keys_but_inputs_keep_theirs() {
    let f = markup_fixture(
        r#"ui.Panel{id="view",width=220,height=150,
 ui.Scroll{id="strip",axis="x",width=200,height=60,scroll=ui.bind("scroll"),
  ui.Row{width=600,height=60,shrink=0,
   ui.Button{id="go",text="g",width=100,height=30,shrink=0,on_activate=ui.action("select","a")},
   ui.TextInput{id="field",text=ui.bind("query"),width=100,height=30,shrink=0}}}}"#,
    );
    let mut s = session(&f);
    // What a shift+wheel (or a tilt wheel) delivers: an x delta.
    let scene = s.scroll(150., 20., 30., true).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(30.)));
    let line = f64::from(s.scrollbar_config.line_step.max(1.));
    // `go` starts 30 px before the viewport: focusing it scrolls back along x.
    let scene = s.focus_id("view.strip.go").unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(0.)));
    for (command, expected) in [("right", line), ("left", 0.)] {
        let scene = s.scroll_key(command, false, None).unwrap().unwrap();
        s.commit(scene);
        s.keyboard_scroll[0].started =
            std::time::Instant::now() - std::time::Duration::from_secs(1);
        let scene = s.update(BTreeMap::new()).unwrap().unwrap();
        s.commit(scene);
        assert_eq!(s.stores.get("scroll"), Some(&Value::Number(expected)));
    }
    let scene = s.focus_id("view.strip.field").unwrap().unwrap();
    s.commit(scene);
    let scene = s.scroll_key("left", false, None).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(0.)));
    assert_eq!(s.editors["view.strip.field"].cursor, 1);
}

#[test]
fn nested_scroll_content_stays_out_of_the_outer_limit() {
    // B0525: the view overflows the outer Scroll by 48 px; the inner content is 6000 px.
    assert_eq!(
        scroll_limits(
            r#"ui.Panel{id="panel",width=220,height=150,
 ui.Scroll{id="outer",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Column{id="view",width=200,height=138,shrink=0,
   ui.Scroll{id="inner",width=180,height=100,scroll=ui.bind("inner"),
    ui.Box{id="tall",width=180,height=6000,shrink=0}}}}}"#
        ),
        (Some(48.), Some(5900.))
    );
    assert_eq!(
        scroll_limits(
            r#"ui.Panel{id="panel",width=220,height=150,
 ui.Scroll{id="outer",axis="x",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Row{id="view",width=248,height=60,shrink=0,
   ui.Scroll{id="inner",axis="x",width=100,height=40,scroll=ui.bind("inner"),
    ui.Box{id="wide",width=6000,height=20,shrink=0}}}}}"#
        ),
        (Some(48.), Some(5900.))
    );
}

#[test]
fn plain_overflow_inside_a_scroll_still_extends_its_limit() {
    assert_eq!(
        scroll_limits(
            r#"ui.Panel{id="panel",width=220,height=150,
 ui.Scroll{id="outer",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Box{id="view",width=200,height=40,shrink=0,
   ui.Box{id="tall",width=180,height=300,shrink=0}}}}"#
        )
        .0,
        Some(210.)
    );
}

#[test]
fn empty_nested_scroll_falls_through_to_outer_scroll() {
    let (_f, mut s) =
        nested_scroll_session(r#"ui.Box{id="inner-content",width=180,height=24,shrink=0}"#);
    assert_eq!(
        s.current_nodes
            .iter()
            .find(|n| n.id.ends_with("inner"))
            .unwrap()
            .scroll_limit,
        Some(0.)
    );
    assert!(
        s.current_nodes
            .iter()
            .find(|n| n.id.ends_with("outer"))
            .unwrap()
            .scroll_limit
            .unwrap()
            > 0.
    );
    let (x, y) = scroll_center(&s, "inner");
    let scene = s.scroll(x, y, 10., false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("inner"), Some(&Value::Number(0.)));
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(10.)));
}

#[test]
fn nested_scroll_at_edge_bubbles_and_reverse_input_returns_to_inner() {
    let (_f, mut s) = nested_scroll_session(
        r#"ui.Column{id="inner-content",width=180,height=180,shrink=0,
      ui.Box{id="row-a",width=180,height=30,shrink=0},ui.Box{id="row-b",width=180,height=30,shrink=0},
      ui.Box{id="row-c",width=180,height=30,shrink=0},ui.Box{id="row-d",width=180,height=30,shrink=0},
      ui.Box{id="row-e",width=180,height=30,shrink=0},ui.Box{id="row-f",width=180,height=30,shrink=0}}"#,
    );
    let limit = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("inner"))
        .unwrap()
        .scroll_limit
        .unwrap();
    assert!(limit > 0.);
    let scene = s
        .update(BTreeMap::from([("inner".into(), Value::Number(limit))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    let (x, y) = scroll_center(&s, "inner");
    let scene = s.scroll(x, y, 10., false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("inner"), Some(&Value::Number(limit)));
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(10.)));
    let scene = s.scroll(x, y, -10., false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("inner"), Some(&Value::Number(limit - 10.)));
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(10.)));
}

#[test]
fn stale_inner_offset_uses_clamped_visible_pose_for_reversal() {
    let (_f, mut s) = nested_scroll_session(
        r#"ui.Box{id="inner-content",width=180,height=ui.bind("inner_extent"),shrink=0}"#,
    );
    let scene = s
        .update(BTreeMap::from([
            ("inner_extent".into(), Value::Number(60.)),
            ("inner".into(), Value::Number(120.)),
        ]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(
        s.current_nodes
            .iter()
            .find(|n| n.id.ends_with("inner"))
            .unwrap()
            .scroll_limit,
        Some(20.)
    );
    let (x, y) = scroll_center(&s, "inner");
    let scene = s.scroll(x, y, -5., false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("inner"), Some(&Value::Number(15.)));
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(0.)));
}

#[test]
fn empty_front_scroll_does_not_bubble_through_overlapping_sibling() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={query="",back=0,front=0,selected=""},actions={},computed={}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=220,height=150,
 ui.Scroll{id="back",position="absolute",left=0,top=0,width=180,height=80,scroll=ui.bind("back"),
  ui.Box{id="back-content",width=180,height=160,shrink=0}},
 ui.Scroll{id="front",position="absolute",left=0,top=0,width=180,height=80,scroll=ui.bind("front"),
  ui.Box{id="front-content",width=180,height=24,shrink=0}}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    assert!(
        s.current_nodes
            .iter()
            .find(|n| n.id.ends_with("back"))
            .unwrap()
            .scroll_limit
            .unwrap()
            > 0.
    );
    assert_eq!(
        s.current_nodes
            .iter()
            .find(|n| n.id.ends_with("front"))
            .unwrap()
            .scroll_limit,
        Some(0.)
    );
    let (x, y) = scroll_center(&s, "front");
    assert!(s.scroll(x, y, 10., false).unwrap().is_none());
    assert_eq!(s.stores.get("front"), Some(&Value::Number(0.)));
    assert_eq!(s.stores.get("back"), Some(&Value::Number(0.)));
}

#[test]
fn nested_scroll_offset_cache_matches_full_layout_and_preserves_viewport_clips() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={query="",scroll=0,inner=0,selected=""},actions={select=function()end},computed={}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=240,height=200,
 ui.Box{id="outside-clip",position="absolute",left=5,top=5,width=40,height=32,clip_children=true,
  ui.Button{id="outside-overflow",position="absolute",left=0,top=0,width=70,height=60,text="Outside",on_activate=ui.action("select","outside")}},
 ui.Scroll{id="outer",scrollbar=false,width=220,height=80,scroll=ui.bind("scroll"),
  ui.Box{id="outer-clip",width=220,height=280,shrink=0,clip_children=true,
   ui.Column{id="outer-content",gap=4,
   ui.Button{id="before",height=30,text="Before"},
   ui.Scroll{id="inner",scrollbar=false,width=180,height=60,scroll=ui.bind("inner"),
    ui.Column{id="inner-content",gap=3,clip_children=true,
     ui.Button{id="a",height=28,text="A",on_activate=ui.action("select","a")},
     ui.Button{id="b",height=28,text="B",on_activate=ui.action("select","b")},
     ui.Button{id="c",height=28,text="C",on_activate=ui.action("select","c")},
     ui.Button{id="d",height=28,text="D",on_activate=ui.action("select","d")},
     ui.Button{id="e",height=28,text="E",on_activate=ui.action("select","e")}}},
    ui.Button{id="after",height=30,text="After"}}}}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    assert!(
        s.current_nodes
            .iter()
            .find(|node| node.id.ends_with("outside-overflow"))
            .unwrap()
            .clip
            .is_some()
    );
    assert!(
        s.current_nodes
            .iter()
            .find(|node| node.id.ends_with("a"))
            .unwrap()
            .clip
            .is_some()
    );
    assert!(
        s.current_nodes
            .iter()
            .find(|node| node.id.ends_with("outer"))
            .unwrap()
            .scroll_limit
            .unwrap()
            > 0.
    );
    assert!(
        s.current_nodes
            .iter()
            .find(|node| node.id.ends_with("inner"))
            .unwrap()
            .scroll_limit
            .unwrap()
            > 0.
    );
    for (outer, inner) in [(23., 0.), (23., 31.), (47.125, 14.375), (0., 48.)] {
        #[cfg(feature = "test-counters")]
        let passes = layout::layout_passes();
        let cached = s
            .update(BTreeMap::from([
                ("scroll".into(), Value::Number(outer)),
                ("inner".into(), Value::Number(inner)),
            ]))
            .unwrap()
            .unwrap();
        #[cfg(feature = "test-counters")]
        assert_eq!(
            layout::layout_passes(),
            passes,
            "scroll offset should reuse layout"
        );
        s.commit(cached.clone());
        let cached_nodes = s.current_nodes.clone();
        let full = s.reload().unwrap();
        s.commit(full.clone());
        assert_eq!(
            serde_json::to_value(&cached.primitives).unwrap(),
            serde_json::to_value(&full.primitives).unwrap(),
            "primitive positions differ at outer={outer}, inner={inner}"
        );
        assert_eq!(
            cached.clips, full.clips,
            "clips differ at outer={outer}, inner={inner}"
        );
        assert_eq!(cached.layers.len(), full.layers.len());
        for (cached, full) in cached.layers.iter().zip(&full.layers) {
            assert_eq!(cached.id, full.id);
            assert_eq!(cached.parent, full.parent);
            assert_eq!(cached.own, full.own);
            assert_eq!(cached.subtree_end, full.subtree_end);
            assert_eq!(cached.bounds, full.bounds);
        }
        assert_eq!(cached_nodes.len(), s.current_nodes.len());
        for (cached, full) in cached_nodes.iter().zip(&s.current_nodes) {
            assert_eq!(cached.id, full.id);
            assert_eq!(
                serde_json::to_value(&cached.draw).unwrap(),
                serde_json::to_value(&full.draw).unwrap()
            );
            assert_eq!(cached.clip, full.clip, "hit clip differs for {}", cached.id);
        }
    }
}

#[test]
fn panel_shadow_can_be_disabled_without_changing_the_default() {
    let f = fixture();
    let path = f.0.join("ui/main.luau");
    fs::write(
        &path,
        "local ui=require('bead.ui')\nreturn ui.Panel{id='panel',width=160,height=80}",
    )
    .unwrap();
    let default_scene = session(&f).current;
    assert!(
        default_scene
            .primitives
            .iter()
            .any(|primitive| matches!(primitive, Primitive::Shadow { .. }))
    );

    fs::write(
        &path,
        "local ui=require('bead.ui')\nreturn ui.Panel{id='panel',width=160,height=80,shadow=false}",
    )
    .unwrap();
    let disabled_scene = session(&f).current;
    assert!(
        !disabled_scene
            .primitives
            .iter()
            .any(|primitive| matches!(primitive, Primitive::Shadow { .. }))
    );
}

fn shadow_scene(shadow: &str) -> Result<Vec<Primitive>, Diagnostic> {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        format!(
            "local ui=require('bead.ui')\nreturn ui.Box{{id='b',width=160,height=80,radius=12,shadow={shadow}}}"
        ),
    )
    .unwrap();
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    session.reload().map(|scene| scene.primitives)
}

#[test]
fn shadow_table_defaults_extent_and_errors() {
    let shadow = |p: &[Primitive]| {
        p.iter()
            .find_map(|p| match p {
                Primitive::Shadow {
                    rect,
                    radius,
                    blur,
                    spread,
                    dy,
                    alpha,
                } => Some((*rect, *radius, *blur, *spread, *dy, *alpha)),
                _ => None,
            })
            .unwrap()
    };
    // `true` and an empty table are today's shadow: 30 px (3 sigma of blur 10), no spread, no offset.
    let today = shadow(&shadow_scene("true").unwrap());
    assert_eq!(today.0.w - 160., 60.);
    assert_eq!(
        (today.1, today.2, today.3, today.4, today.5),
        (12., 10., 0., 0., 1.)
    );
    assert_eq!(shadow(&shadow_scene("{}").unwrap()), today);
    // The raster is the box grown by 3 * blur + spread, moved down by dy.
    let (rect, radius, blur, spread, dy, alpha) =
        shadow(&shadow_scene("{blur=4,spread=2,dy=3,alpha=.5}").unwrap());
    assert_eq!(rect.w, 160. + 2. * (12. + 2.));
    assert_eq!(rect.h, 80. + 2. * (12. + 2.));
    assert_eq!((radius, blur, spread, dy, alpha), (14., 4., 2., 3., 0.5));
    let plain = shadow(&shadow_scene("{blur=4}").unwrap());
    assert_eq!(rect.y - plain.0.y, -2. + 3.);
    for (bad, message) in [
        ("'soft'", "shadow must be boolean or a table"),
        ("{blur='x'}", "shadow.blur must be a number"),
        ("{alpha=2}", "shadow.alpha must be a number"),
        ("{dy=100}", "shadow.dy must be a number"),
        ("{glow=1}", "unknown shadow field glow"),
        ("{blur=1,spread=-4}", "shadow.spread must not be below"),
    ] {
        let error = shadow_scene(bad).err().unwrap();
        assert!(error.message.contains(message), "{bad}: {}", error.message);
        assert_eq!(error.line, 2);
    }
}

fn radial_scene(radial: &str) -> Result<Vec<Primitive>, Diagnostic> {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        format!(
            "local ui=require('bead.ui')\nreturn ui.Box{{id='b',width=48,height=48,radius=24,fill='surface',radial={radial}}}"
        ),
    )
    .unwrap();
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    session.reload().map(|scene| scene.primitives)
}

fn track_scene(body: &str) -> Result<Vec<Primitive>, Diagnostic> {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        format!(
            "local ui=require('bead.ui')\nlocal function fails(f,msg) local ok,e=pcall(f) assert(not ok and string.find(e,msg,1,true),msg..' / '..tostring(e)) end\n{body}\nreturn ui.Box{{id='b',width=48,height=48,fill='surface'}}"
        ),
    )
    .unwrap();
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    session.reload().map(|scene| scene.primitives)
}

#[test]
fn tracks_carry_the_driver_marker_plus_keys_and_values_and_bad_input_is_an_error() {
    let ok = r#"
local d = ui.animated('k', 10, 0.2, 'linear', 2)
local before = {d.__animate.from, d.__animate.to, d.__animate.start, d.__animate.duration, d.__animate.curve, d.__animate.loop}
local t = ui.track(d, {2, 6, 10}, {0, 5, -1})
local a, b = t.__animate, d.__animate
for _, f in {'from', 'to', 'start', 'duration', 'curve', 'loop'} do assert(a[f] == b[f], f) end
assert(a.track ~= nil and a.keys == nil and a.values == nil)
assert(b.track == nil and before[1] == b.from and before[3] == b.start)
local from, to = ui.range(d)
assert(from == 2 and to == 10)
local plain_from, plain_to = ui.range(ui.animated('j', 7, 0.2, 'linear'))
assert(plain_from == 7 and plain_to == 7)
local lo, hi = ui.range(ui.pulse('p', 1, 0.25, 0.75))
assert(lo == 0.25 and hi == 0.75 and ui.pulse('p2', 1, 0, 1).__animate.loop == true)
local _ = ui.range(t)
local pulsed = ui.track(ui.pulse('p3', 1, 0, 1), {0, 1}, {0, 9})
assert(pulsed.__animate.loop == true and pulsed.__animate.track ~= nil)
"#;
    track_scene(ok).unwrap_or_else(|e| panic!("{}", e.message));
    let wide = |n: usize| {
        let list: Vec<_> = (1..=n).map(|i| i.to_string()).collect();
        format!("{{{}}}", list.join(","))
    };
    let bad = format!(
        r#"
local d = ui.animated('k', 10, 0.2, 'linear')
fails(function() ui.track(5, {{0, 1}}, {{0, 1}}) end, 'needs a ui.animated or ui.pulse marker')
fails(function() ui.track({{}}, {{0, 1}}, {{0, 1}}) end, 'needs a ui.animated or ui.pulse marker')
fails(function() ui.range('x') end, 'needs a ui.animated or ui.pulse marker')
fails(function() ui.track(ui.track(d, {{0, 1}}, {{0, 1}}), {{0, 1}}, {{0, 1}}) end, 'not already a track')
fails(function() ui.track(d, {{0, 1}}, {{0, 1, 2}}) end, 'same length')
fails(function() ui.track(d, {{0}}, {{0}}) end, 'track keys must be an array of 2 to 128')
fails(function() ui.track(d, {keys129}, {keys129}) end, 'track keys must be an array of 2 to 128')
assert(ui.track(d, {keys128}, {keys128}).__animate.track ~= nil)
fails(function() ui.track(d, {{2, 1}}, {{0, 1}}) end, 'strictly increasing')
fails(function() ui.track(d, {{0, 0/0}}, {{0, 1}}) end, 'track keys must be finite')
fails(function() ui.track(d, {{0, 1}}, {{0, math.huge}}) end, 'track values must be finite')
fails(function() ui.track(d, {{0, 1}}, {{0, 'x'}}) end, 'track values must be finite')
"#,
        keys129 = wide(129),
        keys128 = wide(128),
    );
    track_scene(&bad).unwrap_or_else(|e| panic!("{}", e.message));
}

#[test]
fn track_points_past_the_view_cap_are_an_error() {
    track_scene(
        "local d=ui.animated('k',10,0.2,'linear') local k={} for i=1,128 do k[i]=i end\nfor _=1,256 do ui.track(d,k,k) end\nfails(function() ui.track(d,k,k) end,'carry more than 32768 points')",
    )
    .unwrap_or_else(|e| panic!("{}", e.message));
}

#[test]
fn radial_layers_parse_into_the_box_and_every_bad_value_is_a_markup_error() {
    let layers = |p: &[Primitive]| {
        p.iter()
            .find_map(|p| match p {
                Primitive::Rounded { radial, .. } => radial.clone(),
                _ => None,
            })
            .expect("a box with layers")
    };
    let stops = "{{0,'surface'},{0.6,{10,20,30,128}},{1,ui.alpha('surface',0.5)}}";
    let one = |extra: &str, stops: &str| format!("{{{extra}stops={stops}}}");
    let geometry = "cx=.5,cy=.5,rx=.5,ry=.5,";
    let recipe = format!(
        "{{{},{},{},{}}}",
        one(geometry, stops),
        one("cx=.3,cy=-1,rx=4,ry=.2,", stops),
        one("cx=2,cy=1.1,rx=.1,ry=.1,", stops),
        one(geometry, "{{0,'surface'},{1,'transparent'}}")
    );
    let parsed = layers(&radial_scene(&recipe).unwrap());
    assert_eq!(parsed.len(), 4);
    assert_eq!((parsed[1].cy, parsed[1].rx), (-1., 4.));
    assert_eq!(parsed[0].stops.len(), 3);
    assert_eq!(parsed[0].stops[1], (0.6, [10, 20, 30, 128]));
    assert_eq!(parsed[3].stops[1].1, [0, 0, 0, 0]);
    // Colours resolve like `fill`: the role and its alpha form agree.
    assert_eq!(
        parsed[0].stops[2].1[3],
        (f64::from(parsed[0].stops[0].1[3]) * 0.5).round() as u8
    );
    // B0541: an empty table is no layers, not an error.
    radial_scene("{}").unwrap();
    // Absent is today's box: no layers, one plain fill.
    let plain = fixture();
    fs::write(
        plain.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nreturn ui.Box{id='b',width=48,height=48,radius=24,fill='surface'}",
    )
    .unwrap();
    let mut session = plain.session();
    session.entry = "ui/main.luau".into();
    let scene = session.reload().unwrap().primitives;
    assert!(scene.iter().all(|p| !matches!(
        p,
        Primitive::Rounded {
            radial: Some(_),
            ..
        }
    )));
    let layer = |extra: &str, stops: &str| format!("{{{}}}", one(extra, stops));
    let ok = "{{0,'surface'},{1,'surface'}}";
    let seven = format!("{{{}}}", vec![one(geometry, ok); 7].join(","));
    let nine = format!("{{{{0,'surface'}},{}}}", ["{1,'surface'}"; 8].join(","));
    for (bad, message) in [
        ("'x'".to_string(), "radial must be a list"),
        (seven, "radial must be a list"),
        ("{5}".into(), "radial[1] must be a table"),
        (
            layer("cx=.5,cy=.5,rx=.5,ry=.5,", "{{0,'surface'}}"),
            "2..8 entries",
        ),
        (layer("cx=.5,cy=.5,rx=.5,ry=.5,", &nine), "2..8 entries"),
        (
            layer(
                "cx=.5,cy=.5,rx=.5,ry=.5,",
                "{{.5,'surface'},{.5,'surface'}}",
            ),
            "increasing offsets",
        ),
        (
            layer(
                "cx=.5,cy=.5,rx=.5,ry=.5,",
                "{{.8,'surface'},{.2,'surface'}}",
            ),
            "increasing offsets",
        ),
        (
            layer(
                "cx=.5,cy=.5,rx=.5,ry=.5,",
                "{{-.1,'surface'},{1,'surface'}}",
            ),
            "increasing offsets",
        ),
        (
            layer(
                "cx=.5,cy=.5,rx=.5,ry=.5,",
                "{{0,'surface'},{1.5,'surface'}}",
            ),
            "increasing offsets",
        ),
        (
            layer("cx=3,cy=.5,rx=.5,ry=.5,", ok),
            "radial[1].cx must be a number",
        ),
        (
            layer("cx=.5,cy=-1.5,rx=.5,ry=.5,", ok),
            "radial[1].cy must be a number",
        ),
        (
            layer("cx=.5,cy=.5,rx=0,ry=.5,", ok),
            "radial[1].rx must be a number",
        ),
        (
            layer("cx=.5,cy=.5,rx=.5,ry=5,", ok),
            "radial[1].ry must be a number",
        ),
        (
            layer("cx=.5,cy=.5,rx=.5,", ok),
            "radial[1].ry must be a number",
        ),
        (
            layer("cx=.5,cy=.5,rx=.5,ry=.5,glow=1,", ok),
            "unknown radial[1] field glow",
        ),
        (
            layer(
                "cx=.5,cy=.5,rx=.5,ry=.5,",
                "{{0,'nosuchrole'},{1,'surface'}}",
            ),
            "missing palette role nosuchrole",
        ),
    ] {
        let error = radial_scene(&bad)
            .err()
            .unwrap_or_else(|| panic!("{bad} parsed"));
        assert!(error.message.contains(message), "{bad}: {}", error.message);
        assert_eq!(error.line, 2);
    }
}

#[test]
fn host_policy_resolves_staged_computed_values_and_reject_keeps_previous_state() {
    let f = fixture();
    let path = f.0.join("ui/behavior.luau");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace(
            "computed={}",
            "computed={host_policy=function(s) return s.query end}",
        ),
    )
    .unwrap();
    let mut s = session(&f);
    assert_eq!(
        s.resolve("host_policy").unwrap(),
        Value::Text(String::new())
    );
    s.update(BTreeMap::from([(
        "query".into(),
        Value::Text("next".into()),
    )]))
    .unwrap();
    assert_eq!(s.stores.get("query"), Some(&Value::Text(String::new())));
    assert_eq!(
        s.resolve("host_policy").unwrap(),
        Value::Text("next".into())
    );
    s.reject("test rejection".into());
    assert_eq!(
        s.resolve("host_policy").unwrap(),
        Value::Text(String::new())
    );
}

#[test]
fn normalized_clip_polygon_masks_image_and_button_hit_region() {
    let f = fixture();
    fs::create_dir_all(f.0.join("ui/assets")).unwrap();
    fs::write(f.0.join("ui/assets/hex.svg"), r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect width="20" height="20" fill="#fff"/></svg>"##).unwrap();
    fs::write(f.0.join("ui/main.luau"), r#"local ui=require("bead.ui")
local hex={{0.25,0},{0.75,0},{1,0.5},{0.75,1},{0.25,1},{0,0.5}}
return ui.Panel{id="panel",width=120,height=120,ui.Button{id="hex",width=100,height=100,clip_polygon=hex,on_activate=ui.action("select","hex"),
 ui.Image{id="image",path="ui/assets/hex.svg",width=100,height=100,image_fit="cover",clip_polygon=hex}}}"#).unwrap();
    let s = session(&f);
    let node = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("hex"))
        .unwrap();
    assert!(node.contains(50., 50.));
    assert!(!node.contains(1., 1.));
    assert!(s.current.primitives.iter().any(|p| matches!(p,Primitive::Image{fit:bead_render::ImageFit::Cover,clip_polygon:Some(points),..} if points.len()==6)));
}

#[test]
fn image_bake_size_parses_and_rejects_out_of_range() {
    let image = |props: &str| {
        let f = fixture();
        fs::write(f.0.join("ui/main.luau"), format!("local ui=require('bead.ui')\nreturn ui.Image{{id='i',icon='bell',width=10,height=10{props}}}")).unwrap();
        let mut session = f.session();
        session.entry = "ui/main.luau".into();
        session.reload()
    };
    let scene = image(",bake_size={w=64,h=32}").unwrap();
    assert!(scene.primitives.iter().any(
        |p| matches!(p, Primitive::Image { bake_size: Some((w, h)), .. } if (*w, *h) == (64., 32.))
    ));
    assert!(image("").unwrap().primitives.iter().any(|p| matches!(
        p,
        Primitive::Image {
            bake_size: None,
            ..
        }
    )));
    for bad in ["{w=0,h=8}", "{w=8,h=4097}", "{w=8}", "8"] {
        assert!(image(&format!(",bake_size={bad}")).is_err(), "{bad}");
    }
}

fn deferred_fixture() -> (Fixture, Session) {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("ui")).unwrap();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {
 stores={count=0,last=""},
 actions={select=function(s,id) s.count=s.count+1;s.last=id end}, computed={}
}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"), r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=240,height=120,
 ui.Button{id="deferred",width=120,height=40,text="Deferred",on_activate=ui.action("select","deferred"),activate_on_release=true,
  ui.Box{id="switch-visual",width=100,height=24,ui.Box{id="switch-track",width=28,height=16},ui.Text{id="switch-label",text="DND"}}},
 ui.Button{id="normal",width=120,height=40,text="Normal",on_activate=ui.action("select","normal")}}
"#).unwrap();
    let s = session(&f);
    (f, s)
}
fn node_center(s: &Session, id: &str) -> (f32, f32) {
    let node = s
        .current_nodes
        .iter()
        .find(|node| node.id.ends_with(id))
        .unwrap();
    let Primitive::Rounded { rect, .. } = &node.draw else {
        panic!("button node geometry")
    };
    (rect.x + rect.w / 2., rect.y + rect.h / 2.)
}

#[test]
fn measured_labels_center_the_shaped_advance_and_react_to_text_changes() {
    let f = fixture();
    fs::write(f.0.join("ui/main.luau"), r#"local ui=require("bead.ui")
local text=ui.resolve_for_check(ui.bind("query"))
return ui.Row{id="row",width=400,height=40,justify="center",
 ui.Text{id="label",text=text,width=ui.text_width(text,"DejaVu Sans",16),height=24,font_size=16,family="DejaVu Sans"}}"#).unwrap();
    let mut s = session(&f);
    let mut widths = Vec::new();
    for text in ["WWW", "iii", "Café 世界"] {
        let scene = s
            .update(BTreeMap::from([("query".into(), Value::Text(text.into()))]))
            .unwrap()
            .unwrap();
        let rect = scene
            .primitives
            .iter()
            .find_map(|p| match p {
                Primitive::Text {
                    rect, text: drawn, ..
                } if drawn == text => Some(*rect),
                _ => None,
            })
            .unwrap();
        // Whole-pixel label widths centre within half a pixel on the pixel grid.
        assert!((rect.x + rect.w / 2. - 200.).abs() <= 0.5);
        assert!(rect.w > 0.);
        widths.push(rect.w);
        s.commit(scene);
    }
    assert!(
        widths[0] > widths[1] * 2.,
        "equal byte counts have different advances"
    );
}

#[test]
fn text_measurement_uses_each_sessions_own_font_picker() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let make_session = |calls: Arc<AtomicUsize>| {
        let f = fixture();
        fs::write(
            f.0.join("ui/main.luau"),
            "local ui=require('bead.ui')\nreturn ui.Panel{id='root',width=ui.text_width('A','Example Sans',16),height=40}",
        )
        .unwrap();
        let mut session = f.session();
        session.entry = "ui/main.luau".into();
        session.set_font_picker_if_missing(Arc::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }));
        let scene = session.reload().unwrap();
        session.commit(scene);
        (f, session)
    };

    let first_calls = Arc::new(AtomicUsize::new(0));
    let second_calls = Arc::new(AtomicUsize::new(0));
    let (_first_fixture, mut first) = make_session(first_calls.clone());
    let (_second_fixture, _second) = make_session(second_calls.clone());
    assert_eq!(first_calls.load(Ordering::SeqCst), 1);
    assert_eq!(second_calls.load(Ordering::SeqCst), 1);

    let replacement_calls = Arc::new(AtomicUsize::new(0));
    let replacement_counter = replacement_calls.clone();
    first.set_font_picker_if_missing(Arc::new(move |_| {
        replacement_counter.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    }));
    let reloaded = first.reload().unwrap();
    first.commit(reloaded);
    assert_eq!(first_calls.load(Ordering::SeqCst), 2);
    assert_eq!(second_calls.load(Ordering::SeqCst), 1);
    assert_eq!(replacement_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn content_text_never_wraps_when_layout_rounds_its_box() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        "local ui=require('bead.ui'); return ui.Row{id='row',width=600,height=40,padding_left=0.6,gap=3,ui.Text{id='a',text='Tutorial',width='content',height=24},ui.Text{id='b',text='10:22',width='content',height=24},ui.Text{id='c',text='Audio unavailable',width='content',font_size=14,height=24},ui.Text{id='d',text='Nothing playing',width='content',font_size=14,height=24},ui.Text{id='e',text='Mute',width='content',font_size=13,height=24}}",
    )
    .unwrap();
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts");
    let font_files = vec![
        fonts.join("IBMPlexSans.ttf"),
        fonts.join("FixtureSymbols.ttf"),
    ];
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    let picked = font_files.clone();
    session.set_font_picker_if_missing(std::sync::Arc::new(move |_| picked.clone()));
    let mut scene = session.reload().unwrap();
    // Paint with the same files the measurement picked.
    scene.font_files = font_files;
    let texts: Vec<_> = scene
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            Primitive::Text {
                text,
                rect,
                family,
                size,
                ..
            } => Some((text.clone(), *rect, family.clone(), *size)),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 5);
    for (text, rect, family, size) in texts {
        let lines = bead_render::text_lines(&scene, &text, &family, size, rect.w).unwrap();
        assert_eq!(lines, 1, "{text:?} wraps in its content box {rect:?}");
    }
}

#[test]
fn content_text_width_measures_text_and_keeps_padding() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        "local ui=require('bead.ui'); return ui.Row{id='row',width=200,height=40,ui.Text{id='label',text='Hello',family='Example Sans',font_size=16,width='content',padding=3,height=24},ui.Text{id='measured',text='Hello',family='Example Sans',font_size=16,width=ui.text_width('Hello','Example Sans',16)+6,padding=3,height=24}}",
    )
    .unwrap();
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    let scene = session.reload().unwrap();
    let widths: Vec<_> = scene
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            Primitive::Text { text, rect, .. } if text == "Hello" => Some(rect.w),
            _ => None,
        })
        .collect();
    assert_eq!(widths.len(), 2);
    assert!(
        widths[0] >= widths[1] && widths[0] - widths[1] < 1.01,
        "content width should equal the measured text plus padding, rounded by layout: content={:?}, measured={:?}",
        widths[0],
        widths[1]
    );
    fs::write(
        f.0.join("ui/main.luau"),
        "local ui=require('bead.ui'); return ui.Row{id='row',width=200,height=40,ui.Text{id='label',text='Hello',height=24}}",
    )
    .unwrap();
    let scene = session.reload().unwrap();
    let default_width = scene
        .primitives
        .iter()
        .find_map(|primitive| match primitive {
            Primitive::Text { text, rect, .. } if text == "Hello" => Some(rect.w),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        default_width, 200.,
        "omitted Text width still fills the row"
    );
}

#[test]
fn navigation_loads_the_new_schema_atomically_and_keeps_the_last_good_entry() {
    let f = fixture();
    fs::create_dir_all(f.0.join("other")).unwrap();
    fs::write(
        f.0.join("other/behavior.luau"),
        "return {stores={query='',counter=7},actions={},computed={}}",
    )
    .unwrap();
    fs::write(f.0.join("other/main.luau"), r#"local ui=require("bead.ui")
return ui.Box{id="other",width=400,height=100,
 ui.Text{id="label",text=ui.bind("query"),width=200,height=24},
 ui.Text{id="counter",text=tostring(ui.resolve_for_check(ui.bind("counter"))),width=100,height=24}}"#).unwrap();
    let mut s = session(&f);
    s.enable_recovery(f.0.join("recovery/current.json"));
    let before = s.stores.get("query").cloned();
    let next = s
        .navigate(
            "other/main.luau".into(),
            BTreeMap::from([("query".into(), Value::Text("kept".into()))]),
        )
        .unwrap();
    assert_eq!(s.entry, Path::new("ui/main.luau"));
    assert_eq!(s.stores.get("query").cloned(), before);
    s.check_sources().unwrap();
    s.commit(next);
    assert_eq!(s.entry, Path::new("other/main.luau"));
    assert_eq!(s.stores.get("query"), Some(&Value::Text("kept".into())));
    assert_eq!(s.stores.get("counter"), Some(&Value::Number(7.)));
    fs::write(f.0.join("other/bad.luau"), "invalid syntax !").unwrap();
    assert!(
        s.navigate("other/bad.luau".into(), BTreeMap::new())
            .is_err()
    );
    assert_eq!(s.entry, Path::new("other/main.luau"));
    assert_eq!(s.stores.get("query"), Some(&Value::Text("kept".into())));
    let scene = s
        .update(BTreeMap::from([(
            "query".into(),
            Value::Text("still live".into()),
        )]))
        .unwrap()
        .unwrap();
    assert!(scene.primitives.iter().any(|p| matches!(p,
        Primitive::Text { text, .. } if text == "still live")));
    s.commit(scene);
}

/// B0614: a page that sizes a label by its measured width and line count, as kit widgets do.
fn measuring_page(f: &Fixture, page: &str, label: &str) {
    fs::write(
        f.0.join(format!("ui/{page}.luau")),
        format!(
            r#"local ui=require("bead.ui")
local label="{label}"
return ui.Column{{id="{page}",width=400,height=80,
 ui.Text{{id="w",text=label,width=ui.text_width(label,ui.default_font_family,16),height=24,font_size=16}},
 ui.Text{{id="n",text=label,width=60,height=20*ui.text_lines(label,ui.default_font_family,14,60),font_size=14}}}}"#
        ),
    )
    .unwrap();
}

fn measuring_session(f: &Fixture, font: &Path, entry: &str) -> Session {
    let mut session = f.session();
    session.entry = entry.into();
    let font = font.to_path_buf();
    session.set_font_picker_if_missing(std::sync::Arc::new(move |_| vec![font.clone()]));
    let scene = session.reload().unwrap();
    session.commit(scene);
    session
}

fn primitives(scene: &Scene) -> serde_json::Value {
    serde_json::to_value(&scene.primitives).unwrap()
}

/// What a fresh session shows for `entry` when it measures every run again.
fn measured_reference(f: &Fixture, font: &Path, entry: &str) -> serde_json::Value {
    crate::transcript::UNCACHED.set(true);
    let session = measuring_session(f, font, entry);
    crate::transcript::UNCACHED.set(false);
    primitives(&session.current)
}

fn test_font(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../bead-test/fonts")
        .join(name)
}

#[test]
fn b0614_navigates_between_unchanged_pages_shape_no_label_again() {
    let f = fixture();
    measuring_page(&f, "a", "Alpha label");
    measuring_page(&f, "b", "Beta, a longer label");
    let mut s = measuring_session(&f, &test_font("IBMPlexSans.ttf"), "ui/a.luau");
    let scene = s.navigate("ui/b.luau".into(), BTreeMap::new()).unwrap();
    s.commit(scene);
    let shaped = crate::transcript::SHAPED.get();
    let mut shown = serde_json::Value::Null;
    for entry in ["ui/a.luau", "ui/b.luau"].repeat(3) {
        let scene = s.navigate(entry.into(), BTreeMap::new()).unwrap();
        shown = primitives(&scene);
        s.commit(scene);
    }
    assert_eq!(
        crate::transcript::SHAPED.get() - shaped,
        0,
        "six switches between measured pages shape no label again"
    );
    let reference = measured_reference(&f, &test_font("IBMPlexSans.ttf"), "ui/b.luau");
    assert_eq!(shown, reference);
}

#[test]
fn b0614_a_navigate_after_a_label_edit_measures_and_shows_the_new_label() {
    let f = fixture();
    measuring_page(&f, "a", "Alpha label");
    measuring_page(&f, "b", "Beta label");
    let mut s = measuring_session(&f, &test_font("IBMPlexSans.ttf"), "ui/a.luau");
    let scene = s.navigate("ui/b.luau".into(), BTreeMap::new()).unwrap();
    s.commit(scene);
    measuring_page(&f, "a", "Alpha, now a much longer label");
    let shaped = crate::transcript::SHAPED.get();
    let scene = s.navigate("ui/a.luau".into(), BTreeMap::new()).unwrap();
    assert!(crate::transcript::SHAPED.get() > shaped);
    let reference = measured_reference(&f, &test_font("IBMPlexSans.ttf"), "ui/a.luau");
    assert_eq!(
        primitives(&scene),
        reference,
        "the edited label at its own width"
    );
}

#[test]
fn b0614_a_navigate_after_a_font_file_is_replaced_measures_again() {
    let f = fixture();
    let font = f.0.join("measure.ttf");
    fs::copy(test_font("IBMPlexSans.ttf"), &font).unwrap();
    measuring_page(&f, "a", "Alpha label");
    measuring_page(&f, "b", "Beta label");
    let mut s = measuring_session(&f, &font, "ui/a.luau");
    let before = primitives(&s.current);
    let scene = s.navigate("ui/b.luau".into(), BTreeMap::new()).unwrap();
    s.commit(scene);
    fs::copy(test_font("FixtureSymbols.ttf"), &font).unwrap();
    let scene = s.navigate("ui/a.luau".into(), BTreeMap::new()).unwrap();
    let reference = measured_reference(&f, &font, "ui/a.luau");
    assert_ne!(
        reference, before,
        "the other font measures the label differently"
    );
    assert_eq!(
        primitives(&scene),
        reference,
        "widths from the replaced font"
    );
}

#[test]
fn steady_presentations_do_not_serialize_recovery_bundle_again() {
    let f = fixture();
    fs::create_dir_all(f.0.join("other")).unwrap();
    fs::write(
        f.0.join("other/behavior.luau"),
        "return {stores={query='',counter=7},actions={},computed={}}",
    )
    .unwrap();
    fs::write(
        f.0.join("other/main.luau"),
        r#"local ui=require("bead.ui") return ui.Box{id="other",width=400,height=100}"#,
    )
    .unwrap();
    let mut s = session(&f);
    s.enable_recovery(f.0.join("recovery/current.json"));
    let scene = s
        .navigate("other/main.luau".into(), BTreeMap::new())
        .unwrap();
    let revision = scene.resource_revision;
    s.commit(scene);
    let before =
        super::session::RECOVERY_SERIALIZE_COUNT.load(std::sync::atomic::Ordering::Relaxed);
    s.presented(revision).unwrap();
    let after_save =
        super::session::RECOVERY_SERIALIZE_COUNT.load(std::sync::atomic::Ordering::Relaxed);
    s.presented(revision).unwrap();
    let after_steady =
        super::session::RECOVERY_SERIALIZE_COUNT.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(after_save, before + 1);
    assert_eq!(after_steady, after_save);
}

#[test]
fn clickable_region_can_opt_into_edge_hover() {
    let f = fixture();
    fs::write(f.0.join("ui/main.luau"), r#"local ui=require("bead.ui")
return ui.Button{id="target",text="Target",width=100,height=40,edge_hover=true,on_activate=ui.action("select","a")}"#).unwrap();
    let s = session(&f);
    assert_eq!(s.pointer_cursor(20., 20.), "pointer");
    assert!(s.allows_edge_hover(20., 20.));
    assert!(
        s.action_at(20., 20.).is_some(),
        "click and wheel target remains available"
    );
}

#[test]
fn an_update_in_the_same_event_keeps_the_staged_hover() {
    let (_f, mut s) = deferred_fixture();
    let (x, y) = node_center(&s, "deferred");
    // Hover is staged but not yet committed when a service value arrives in the same event.
    assert!(s.hover(x, y).unwrap().is_some());
    let scene = s
        .update(BTreeMap::from([("count".into(), Value::Number(7.))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.hovered"),
        Some(&Value::Text("panel.deferred".into()))
    );
    assert_eq!(s.stores.get("count"), Some(&Value::Number(7.)));
    // An unchanged value adds nothing to paint: the staged hover scene stands.
    assert!(s.hover(x, y).unwrap().is_none());
}

/// B0579: pointer motion that changes no hover target allocates nothing (before: the target id,
/// the store key and a change map, per event). Entering a button still restyles; a leave clears.
#[test]
fn an_unchanged_hover_target_allocates_nothing() {
    let (_f, mut s) = deferred_fixture();
    let (x, y) = node_center(&s, "deferred");
    let scene = s.hover(x, y).unwrap().expect("entering restyles");
    s.commit(scene);
    let hovered = |s: &Session| s.stores.get("bead.hovered").cloned();
    assert_eq!(hovered(&s), Some(Value::Text("panel.deferred".into())));
    let (scene, made) = crate::tests::allocations(|| s.hover(x + 1., y).unwrap());
    assert_eq!((scene.is_none(), made), (true, 0), "inside the button");
    let scene = s.hover(-1., -1.).unwrap().expect("leaving clears it");
    s.commit(scene);
    assert_eq!(hovered(&s), Some(Value::Text(String::new())));
    let (scene, made) = crate::tests::allocations(|| s.hover(-1., -1.).unwrap());
    assert_eq!((scene.is_none(), made), (true, 0), "over nothing");
}

/// B0579: the worker reads the step regions on every packet; nodes without `scroll_steps` copy
/// no id (before: every node's id, then dropped).
#[test]
fn scroll_step_regions_copy_no_id_of_a_node_without_steps() {
    let (_f, s) = deferred_fixture();
    assert!(!s.current_nodes.is_empty());
    let (regions, made) = crate::tests::allocations(|| s.scroll_step_regions());
    assert_eq!((regions.len(), made), (0, 0));
}

/// B0579: the worker reads the focused input on every packet (IME context, masking); the read
/// copies only the text it returns (before: 7 copies, and 3 for the masked check).
#[test]
fn reading_the_focused_input_copies_only_its_text() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=200,padding=0,
 ui.TextInput{id="box",text=ui.bind("query"),width=280,height=40}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let scene = s.focus_id("panel.box").unwrap().unwrap();
    s.commit(scene);
    let scene = s.key("hello", false).unwrap().unwrap();
    s.commit(scene);
    let (masked, made) = crate::tests::allocations(|| s.focused_masked());
    assert_eq!((masked, made), (false, 0));
    let (text, made) = crate::tests::allocations(|| s.surrounding_text());
    assert_eq!((text.map(|t| t.0), made), (Some("hello".into()), 1));
}

#[test]
fn release_activated_button_defers_luau_focus_and_host_action_until_exactly_once() {
    let (_f, mut s) = deferred_fixture();
    if let Some(scene) = s.focus_id("panel.normal").unwrap() {
        s.commit(scene);
    }
    let focused = s.stores.get("bead.focused").cloned();
    let (x, y) = node_center(&s, "deferred");
    assert_eq!(s.press_action_at(x, y), None);
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.hovered"),
        Some(&Value::Text("panel.deferred".into())),
        "a deferred press records its hover target even without a prior hover commit"
    );
    assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));
    assert_eq!(s.stores.get("bead.focused"), focused.as_ref());
    assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(true)));
    assert_eq!(
        s.release_action(),
        Some((
            "panel.deferred".into(),
            "select".into(),
            Value::Text("deferred".into())
        ))
    );
    if let Some(scene) = s.release().unwrap() {
        s.commit(scene);
    }
    assert_eq!(s.stores.get("count"), Some(&Value::Number(1.)));
    assert_eq!(s.stores.get("last"), Some(&Value::Text("deferred".into())));
    assert_eq!(
        s.stores.get("bead.focused"),
        Some(&Value::Text("panel.deferred".into()))
    );
    assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(false)));
    assert_eq!(s.release_action(), None);
    assert!(s.release().unwrap().is_none());
    assert_eq!(s.stores.get("count"), Some(&Value::Number(1.)));
}

#[test]
fn release_activation_cancels_when_pointer_leaves_or_model_removes_target() {
    let (_f, mut s) = deferred_fixture();
    let (x, y) = node_center(&s, "deferred");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    let scene = s.drag(230., 110.).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.release_action(), None);
    assert_eq!(
        s.stores.get("bead.hovered"),
        Some(&Value::Text(String::new()))
    );
    let (normal_x, normal_y) = node_center(&s, "normal");
    let scene = s.drag(normal_x, normal_y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.hovered"),
        Some(&Value::Text("panel.normal".into()))
    );
    assert_eq!(
        s.release_action(),
        None,
        "re-entering another button does not revive activation"
    );
    let scene = s.hover(-1., -1.).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.hovered"),
        Some(&Value::Text(String::new()))
    );
    assert!(
        s.release().unwrap().is_none(),
        "the canceled gesture has nothing to release"
    );
    assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));

    let (_f, mut s) = deferred_fixture();
    let (x, y) = node_center(&s, "deferred");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    let scene = s.hover(-1., -1.).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.release_action(), None, "leave outside cancels the press");
    assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(false)));

    let (_f, mut s) = deferred_fixture();
    let (x, y) = node_center(&s, "deferred");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    let scene = s.reload().unwrap();
    s.commit(scene);
    assert_eq!(
        s.release_action(),
        None,
        "reload cancels the old generation's pending action"
    );

    let (_f, mut s) = deferred_fixture();
    let (x, y) = node_center(&s, "deferred");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    let scene = s
        .update(BTreeMap::from([(
            "bead.pressed".into(),
            Value::Bool(false),
        )]))
        .unwrap();
    // B0583: the release shows nothing new, so it stages no frame.
    assert!(scene.is_none());
    assert_eq!(
        s.release_action(),
        None,
        "a pending action requires a live pressed state"
    );
}

#[test]
fn model_argument_change_or_disable_cancels_pending_release() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("ui")).unwrap();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {
 stores={count=0,rows={{id="one",enabled=true,arg="first"}}},
 actions={select=function(s,id) s.count=s.count+1;s.selected=id end}, computed={}
}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"), r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=240,height=120,ui.Repeat{id="items",model=ui.bind("rows"),key="id",render=function(item)
 return ui.Button{id="tile",width=120,height=40,text="Tile",on_activate=item.enabled and ui.action("select",item.arg) or nil,activate_on_release=true}
end}}
"#).unwrap();
    let mut s = session(&f);
    let (x, y) = node_center(&s, "tile");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    let scene = s
        .update_model(BTreeMap::from([(
            "rows".into(),
            Value::list(vec![
                serde_json::json!({"id":"one","enabled":true,"arg":"second"}),
            ]),
        )]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(
        s.release_action(),
        None,
        "changed action arguments cancel the original press"
    );
    let (x, y) = node_center(&s, "tile");
    // B0583: the hovered tile has no press style and keeps the focus: the press stages no frame.
    assert!(s.click(x, y).unwrap().is_none());
    let scene = s
        .update_model(BTreeMap::from([(
            "rows".into(),
            Value::list(vec![
                serde_json::json!({"id":"one","enabled":false,"arg":"second"}),
            ]),
        )]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(
        s.release_action(),
        None,
        "disabled model row cancels the pending press"
    );
    assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));
}

#[test]
fn default_button_press_and_keyboard_enter_remain_immediate() {
    let (_f, mut s) = deferred_fixture();
    let (x, y) = node_center(&s, "normal");
    assert_eq!(
        s.press_action_at(x, y),
        Some((
            "panel.normal".into(),
            "select".into(),
            Value::Text("normal".into())
        ))
    );
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(1.)));
    assert_eq!(s.stores.get("last"), Some(&Value::Text("normal".into())));

    let (_f, mut s) = deferred_fixture();
    if let Some(scene) = s.focus_id("panel.deferred").unwrap() {
        s.commit(scene);
    }
    let scene = s.activate_focused().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(1.)));
    assert_eq!(s.stores.get("last"), Some(&Value::Text("deferred".into())));
}

#[test]
fn focus_on_pointer_false_preserves_focus_but_keeps_keyboard_activation() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("ui")).unwrap();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {
 stores={count=0,last=""},
 actions={select=function(s,id) s.count=s.count+1;s.last=id end}, computed={}
}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"), r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=240,height=120,
 ui.Button{id="previous",width=120,height=40,text="Previous",on_activate=ui.action("select","previous")},
 ui.Button{id="quiet-focus",width=120,height=40,text="Quick",on_activate=ui.action("select","quick"),activate_on_release=true,focus_on_pointer=false}}
"#).unwrap();
    let mut s = session(&f);
    if let Some(scene) = s.focus_id("panel.previous").unwrap() {
        s.commit(scene);
    }
    let (x, y) = node_center(&s, "quiet-focus");
    assert_eq!(s.press_action_at(x, y), None);
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.focused"),
        Some(&Value::Text("panel.previous".into()))
    );
    let scene = s.release().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(1.)));
    assert_eq!(
        s.stores.get("bead.focused"),
        Some(&Value::Text("panel.previous".into()))
    );

    if let Some(scene) = s.focus_id("panel.quiet-focus").unwrap() {
        s.commit(scene);
    }
    let scene = s.activate_focused().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("count"), Some(&Value::Number(2.)));
    assert_eq!(s.stores.get("last"), Some(&Value::Text("quick".into())));
}

#[test]
fn text_input_focus_ring_defaults_on_and_can_be_suppressed() {
    for (property, expected) in [("", true), (",focus_ring=false", false)] {
        let f = fixture();
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require(\"bead.ui\"); return ui.TextInput{{id=\"search\",text=ui.bind(\"query\"){property}}}"
            ),
        )
        .unwrap();
        let mut s = session(&f);
        let node = s
            .current_nodes
            .iter()
            .find(|node| node.id == "search")
            .unwrap();
        let rect = rect(&node.draw);
        let scene = s.focus_id("search").unwrap().unwrap();
        s.commit(scene);
        let scene = s.key("x", false).unwrap().unwrap();
        let primary = s.palette.get("primary").unwrap_or([200, 200, 200, 255]);
        let has_focus_ring = scene.primitives.iter().any(|primitive| {
            matches!(
                primitive,
                Primitive::Rounded {
                    rect: ring_rect,
                    border: Some((color, width)),
                    ..
                } if *ring_rect == rect && *color == primary && *width == 1.
            )
        });
        assert_eq!(has_focus_ring, expected, "focus_ring property: {property}");
    }
}

#[test]
fn panel_transition_selects_cubic_in_out_without_changing_legacy_curves() {
    use bead_core::animation::Curve;
    for (transition, curve, spring) in [
        ("ease-in-out", Some(Curve::EaseInOut), false),
        ("ease", None, false),
        ("spring", None, true),
    ] {
        let f = fixture();
        fs::write(f.0.join("ui/main.luau"), format!(
            "local ui=require(\"bead.ui\"); return ui.Panel{{id=\"preview\",width=200,height=100,open=true,duration=0.5,transition={transition:?}}}"
        )).unwrap();
        let s = session(&f);
        let motion = s.current.motion.as_ref().unwrap();
        assert_eq!(motion.curve, curve);
        assert_eq!(motion.spring, spring);
        assert_eq!(motion.duration, 0.5);
        assert_eq!(motion.return_duration, None);
    }
}

#[test]
fn the_luau_panel_profile_mirrors_the_rust_token_and_defaults_the_durations() {
    use bead_core::animation::PANEL;
    let f = fixture();
    let panel = |props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(r#"local ui=require("bead.ui"); local p=ui.motion.panel; return ui.Panel{{id="preview",open=true,{props}}}"#),
        )
        .unwrap();
        session(&f)
    };
    // Each token read from Luau lands in a prop the scene reports back.
    let s = panel(
        "width=p.leave_ms,height=60,duration=p.open_min,return_duration=p.close,slide_distance=p.speed/4",
    );
    let m = s.current.motion.as_ref().unwrap();
    assert_eq!(s.current.width, PANEL.leave_ms as f32);
    // Authored numbers pass through f32.
    assert!((m.duration - PANEL.open_min).abs() < 1e-6);
    assert!((m.return_duration.unwrap() - PANEL.close).abs() < 1e-6);
    assert_eq!(f64::from(m.slide_distance.unwrap()), PANEL.speed / 4.);
    let m = panel("width=10,height=60,duration=p.open_max")
        .current
        .motion
        .clone()
        .unwrap();
    assert!((m.duration - PANEL.open_max).abs() < 1e-6);
    // Unauthored: the travel sets the open duration and the close is the profile's.
    let m = panel("edge='left',width=400,height=900")
        .current
        .motion
        .clone()
        .unwrap();
    assert_eq!((m.duration, m.close_duration()), (0.25, PANEL.close));
    let m = panel("edge='top',width=400,height=900")
        .current
        .motion
        .clone()
        .unwrap();
    assert_eq!(m.duration, PANEL.open_max);
    let m = panel("edge='left',width=400,height=900,slide_distance=100")
        .current
        .motion
        .clone()
        .unwrap();
    assert_eq!(m.duration, PANEL.open_min);
    let m = panel("edge='left',width=400,height=900,duration=.5,return_duration=.1")
        .current
        .motion
        .clone()
        .unwrap();
    assert!((m.duration - 0.5).abs() < 1e-6 && (m.close_duration() - 0.1).abs() < 1e-6);
}

#[test]
fn panel_return_duration_is_optional_and_bounded() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui"); return ui.Panel{id="preview",width=200,height=100,open=true}"#,
    )
    .unwrap();
    let mut s = session(&f);
    assert_eq!(s.current.motion.as_ref().unwrap().return_duration, None);

    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui"); return ui.Panel{id="preview",width=200,height=100,open=true,return_duration=.18,transition="ease-in-out",return_transition="ease"}"#,
    )
    .unwrap();
    let scene = s.reload().unwrap();
    assert!((scene.motion.as_ref().unwrap().return_duration.unwrap() - 0.18).abs() < 1e-6);
    assert_eq!(
        scene.motion.as_ref().unwrap().return_curve,
        Some(bead_core::animation::Curve::EaseOut)
    );
    assert_eq!(
        scene.motion.as_ref().unwrap().curve,
        Some(bead_core::animation::Curve::EaseInOut)
    );

    for invalid in ["-0.01", "60.01"] {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require(\"bead.ui\"); return ui.Panel{{id=\"preview\",width=200,height=100,open=true,return_duration={invalid}}}"
            ),
        )
        .unwrap();
        assert!(
            s.reload()
                .err()
                .unwrap()
                .message
                .contains("return_duration needs 0..60 seconds")
        );
    }
}

/// B0541: a negative open `duration` is a markup error, not a presenter panic on a reverse.
#[test]
fn panel_duration_is_bounded_like_return_duration() {
    let f = fixture();
    let mut s = session(&f);
    for (duration, ok) in [("-0.5", false), ("60.01", false), ("0", true), ("60", true)] {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require(\"bead.ui\"); return ui.Panel{{id=\"preview\",width=200,height=100,open=true,duration={duration}}}"
            ),
        )
        .unwrap();
        match s.reload() {
            Ok(_) => assert!(ok, "duration={duration} must fail"),
            Err(e) => assert!(
                !ok && e.message.contains("duration needs 0..60 seconds"),
                "duration={duration}: {}",
                e.message
            ),
        }
    }
}

#[test]
fn panel_scale_from_is_optional_bounded_and_not_a_reveal() {
    let f = fixture();
    let mut s = session(&f);
    let mut load = |props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require(\"bead.ui\"); return ui.Panel{{id=\"preview\",width=200,height=100,open=true{props}}}"
            ),
        )
        .unwrap();
        s.reload().map(|scene| scene.motion.unwrap().scale_from)
    };
    assert_eq!(load("").unwrap(), None);
    assert_eq!(load(",scale_from=.97").unwrap(), Some(0.97));
    assert_eq!(load(",scale_from=.5").unwrap(), Some(0.5));
    assert_eq!(load(",scale_from=1").unwrap(), Some(1.));
    for bad in ["0.49", "1.01"] {
        let err = load(&format!(",scale_from={bad}")).err().unwrap();
        assert!(err.message.contains("scale_from needs 0.5..1"));
    }
    let err = load(",scale_from=.9,reveal=true").err().unwrap();
    assert!(err.message.contains("cannot combine with reveal"));
}

#[test]
fn panel_reveal_from_trigger_marks_an_origin_and_needs_a_reveal() {
    let f = fixture();
    let mut s = session(&f);
    let mut load = |props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require(\"bead.ui\")\nreturn ui.Panel{{id=\"preview\",width=200,height=100,open=true{props}}}"
            ),
        )
        .unwrap();
        s.reload().map(|scene| scene.motion.unwrap().origin)
    };
    assert_eq!(load(",reveal=true").unwrap(), None);
    assert_eq!(load(",reveal=true,reveal_from='edge'").unwrap(), None);
    let marked = Some((bead_render::Rect::new(0., 0., 0., 0.), 0.));
    assert_eq!(load(",reveal=true,reveal_from='trigger'").unwrap(), marked);
    for bad in [",reveal_from='trigger'", ",reveal=true,reveal_from='pill'"] {
        let err = load(bad).err().unwrap();
        assert!(
            err.message
                .contains("reveal_from needs edge, or trigger with reveal"),
            "{bad}"
        );
        assert_eq!(err.line, 2, "{bad}: the error has its location");
    }
}

#[test]
fn scalar_animation_wakeup_moves_painted_and_hit_node_geometry_together() {
    use std::{thread, time::Duration};

    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={position=20},actions={select=function(_) end},computed={}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=80,
 ui.Button{id="moving",text="Move",position="absolute",left=ui.animate("moving-x",ui.resolve_for_check(ui.bind("position")),.3,"out-cubic"),top=0,width=30,height=30,text="Moving",on_activate=ui.action("select","moving")}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let node_x = |s: &Session| {
        let node = s
            .current_nodes
            .iter()
            .find(|node| node.id.ends_with("moving"))
            .unwrap();
        let Primitive::Rounded { rect, .. } = &node.draw else {
            panic!("button node geometry")
        };
        rect.x
    };
    let start = node_x(&s);
    let target = s
        .update(BTreeMap::from([("position".into(), Value::Number(180.))]))
        .unwrap()
        .unwrap();
    s.commit(target);
    assert!(s.preview_deadline().is_some());

    thread::sleep(Duration::from_millis(50));
    let frame = s.update_model(BTreeMap::new()).unwrap().unwrap();
    s.commit(frame);
    let midpoint = node_x(&s);
    assert!(
        midpoint > start + 5.,
        "animation did not advance: {start} -> {midpoint}"
    );
    assert!(
        midpoint < start + 160.,
        "animation jumped to its target: {start} -> {midpoint}"
    );
    let node = s
        .current_nodes
        .iter()
        .find(|node| node.id.ends_with("moving"))
        .unwrap();
    let Primitive::Rounded { rect, .. } = &node.draw else {
        panic!("button node geometry")
    };
    assert!(node.contains(rect.x + rect.w / 2., rect.y + rect.h / 2.));

    // A renderer rejection must not leave a cached pose without its animation.
    thread::sleep(Duration::from_millis(350));
    let settled = s.update_model(BTreeMap::new()).unwrap().unwrap();
    s.commit(settled);
    assert!(s.preview_deadline().is_none());
    assert_eq!(
        node_x(&s),
        start + 160.,
        "scalar layout animation reaches its target"
    );
    s.update(BTreeMap::from([("position".into(), Value::Number(260.))]))
        .unwrap()
        .unwrap();
    s.reject("fixture renderer failure".into());
    let retry = s
        .update(BTreeMap::from([("position".into(), Value::Number(260.))]))
        .unwrap()
        .unwrap();
    s.commit(retry);
    assert!(s.preview_deadline().is_some());
}

#[test]
fn sdk_brush_helpers_preserve_values_coercion_and_reject_bad_arguments() {
    use crate::frontend::{FrontEnd, LuauFrontEnd, Sources};
    let entry = Path::new("ui/main.luau");
    let build = |expression: &str| {
        let sources = Sources::from([(
            entry.to_path_buf(),
            format!(
                "local ui=require(\"bead.ui\")\nreturn ui.Box{{id=\"test\",fill={expression}}}"
            )
            .into_bytes(),
        )]);
        LuauFrontEnd::new(entry, &sources)
            .unwrap()
            .build(entry, &|_| {
                Err(Diagnostic::new(entry, 1, 1, "unexpected binding"))
            })
    };
    for (expression, expected) in [
        (
            "ui.alpha(\"surface\", .5)",
            serde_json::json!({"role":"surface","alpha":0.5}),
        ),
        (
            "ui.alpha(42, \".5\")",
            serde_json::json!({"role":"42","alpha":0.5}),
        ),
        (
            "ui.tint(\"surface\", 5, \".25\")",
            serde_json::json!({"base":"surface","over":"5","alpha":0.25}),
        ),
        (
            "ui.ink_on(ui.tint(\"surface\", \"primary\", .5), \"ink\", \"paper\")",
            serde_json::json!({"ink_on":{"base":"surface","over":"primary","alpha":0.5},"dark":"ink","light":"paper"}),
        ),
    ] {
        assert_eq!(build(expression).unwrap().props["fill"], expected);
    }
    for expression in [
        "ui.alpha({}, .5)",
        "ui.alpha(\"surface\", {})",
        "ui.tint(\"surface\", false, .5)",
        "ui.tint(\"surface\", \"primary\", false)",
        "ui.ink_on(\"surface\", false, \"paper\")",
    ] {
        let error = build(expression).unwrap_err();
        assert!(error.file.ends_with("ui/main.luau"));
        assert_eq!(
            error.line, 2,
            "brush errors must identify their caller: {error}"
        );
    }
}
#[test]
fn sdk_bind_action_helpers_keep_markers_shared_arguments_and_nil_false_distinct() {
    use crate::frontend::{FrontEnd, LuauFrontEnd, Sources};
    let entry = Path::new("ui/main.luau");
    let build = |body: &str| {
        let sources = Sources::from([(
            entry.to_path_buf(),
            format!("local ui=require(\"bead.ui\")\n{body}").into_bytes(),
        )]);
        LuauFrontEnd::new(entry, &sources)
            .unwrap()
            .build(entry, &|_| {
                Err(Diagnostic::new(entry, 1, 1, "unexpected binding"))
            })
    };
    let raw=build("local argument={flag=false,values={1,'two',true}};local action=ui.action(17,argument);argument.flag=true;return ui.Box{id='test',text=ui.bind(42),on_activate=action}").unwrap();
    assert_eq!(raw.props["text"], serde_json::json!({"__bind":"42"}));
    assert_eq!(
        raw.props["on_activate"],
        serde_json::json!({"name":"17","argument":{"flag":true,"values":[1,"two",true]}})
    );
    for (expression, expected) in [
        ("ui.action('toggle')", serde_json::json!({"name":"toggle"})),
        (
            "ui.action('toggle',false)",
            serde_json::json!({"name":"toggle","argument":false}),
        ),
    ] {
        assert_eq!(
            build(&format!(
                "return ui.Box{{id='test',on_activate={expression}}}"
            ))
            .unwrap()
            .props["on_activate"],
            expected
        );
    }
    for (field, expression) in [("text", "ui.bind({})"), ("on_activate", "ui.action(false)")] {
        let error = build(&format!("return ui.Box{{id='test',{field}={expression}}}")).unwrap_err();
        assert!(error.file.ends_with("ui/main.luau"));
        assert_eq!(error.line, 2);
    }
}
#[test]
fn luau_components_imports_taffy_and_relative_sizes() {
    let f = fixture();
    let session = session(&f);
    assert_eq!(session.current.width, 400.);
    let nav = session
        .view_nodes()
        .iter()
        .find(|n| n.id.ends_with(".nav"))
        .unwrap();
    assert!(
        (rect(&nav.draw).w - 94.).abs() <= 1.,
        "sidebar is25% of376 content pixels"
    );
    let cards: Vec<_> = session
        .view_nodes()
        .iter()
        .filter(|n| n.id.ends_with(".tile"))
        .collect();
    assert_eq!(cards.len(), 3);
    assert_eq!(rect(&cards[0].draw).y, rect(&cards[1].draw).y);
    assert!(rect(&cards[2].draw).y > rect(&cards[0].draw).y);
    assert!(!session.current.clips.is_empty());
}
#[test]
fn keyed_models_reject_duplicates_atomically_and_deliver_action_arguments() {
    let f = fixture();
    let mut session = session(&f);
    let card = session
        .view_nodes()
        .iter()
        .find(|n| n.id.contains("k61.tile"))
        .unwrap();
    let r = rect(&card.draw);
    let scene = session.click(r.x + 2., r.y + 2.).unwrap().unwrap();
    session.commit(scene);
    assert_eq!(
        session.stores.get("selected"),
        Some(&Value::Text("a".into()))
    );
    let initial = session.state_summary();
    let changes = BTreeMap::from([(
        "rows".into(),
        Value::list(vec![
            serde_json::json!({"id":"a","name":"A"}),
            serde_json::json!({"id":"a","name":"Again"}),
        ]),
    )]);
    assert!(
        session
            .update(changes)
            .err()
            .unwrap()
            .message
            .contains("duplicate key")
    );
    assert_eq!(session.state_summary(), initial);
}
#[test]
fn imported_error_has_real_file_line_and_old_generation_survives() {
    let f = fixture();
    let mut session = session(&f);
    let initial = session.state_summary();
    fs::write(f.0.join("ui/components/card.luau"),"local ui=require('bead.ui')\nreturn function(p) return ui.Button{id='tile', text=p.item.name, widht=1} end").unwrap();
    let error = session.reload().err().unwrap();
    assert!(error.message.contains("widht"));
    assert!(error.file.contains("card.luau"), "{error}");
    assert_eq!(error.line, 2);
    assert_eq!(session.state_summary(), initial);
    let scene = session.key("still works", false).unwrap();
    assert!(scene.is_none());
}
#[test]
fn import_cycles_and_deleted_modules_keep_previous_ui() {
    let f = fixture();
    let mut session = session(&f);
    fs::write(
        f.0.join("ui/components/card.luau"),
        "return require('./card')",
    )
    .unwrap();
    assert!(session.reload().err().unwrap().message.contains("cycle"));
    fs::remove_file(f.0.join("ui/components/card.luau")).unwrap();
    assert!(session.reload().err().unwrap().message.contains("tracked"));
}

#[test]
fn keyed_reorder_insert_delete_keep_focus_selection_scroll_and_input() {
    let f = fixture();
    let mut session = session(&f);
    let rows: Vec<_> = (0..20)
        .map(|i| serde_json::json!({"id":format!("{i}"),"name":format!("Item{i}")}))
        .collect();
    let scene = session
        .update(BTreeMap::from([("rows".into(), Value::list(rows.clone()))]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    let card = session
        .view_nodes()
        .iter()
        .find(|node| node.id.contains("k30.tile"))
        .unwrap();
    let r = rect(&card.draw);
    let scene = session.click(r.x + 2., r.y + 2.).unwrap().unwrap();
    session.commit(scene);
    let focused = session.stores.get("bead.focused").cloned();
    let scene = session
        .update(BTreeMap::from([
            ("query".into(), Value::Text("saved😀".into())),
            ("scroll".into(), Value::Number(18.)),
        ]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    let mut moved = rows;
    moved.swap(0, 3);
    moved.insert(1, serde_json::json!({"id":"new","name":"New"}));
    moved.retain(|row| row["id"] != "5");
    let scene = session
        .update(BTreeMap::from([("rows".into(), Value::list(moved))]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    assert_eq!(session.stores.get("bead.focused"), focused.as_ref());
    assert_eq!(
        session.stores.get("selected"),
        Some(&Value::Text("0".into()))
    );
    assert_eq!(session.stores.get("scroll"), Some(&Value::Number(18.)));
    assert_eq!(
        session.stores.get("query"),
        Some(&Value::Text("saved😀".into()))
    );
    assert!(
        session
            .view_nodes()
            .iter()
            .any(|node| Some(&Value::Text(node.id.clone())) == focused.as_ref())
    );
    let scene = session.reload().unwrap();
    session.commit(scene);
    assert_eq!(session.stores.get("bead.focused"), focused.as_ref());
}
#[test]
fn runtime_component_properties_reject_unknown_and_wrong_types() {
    let f = fixture();
    let mut session = session(&f);
    fs::write(f.0.join("ui/components/card.luau"),r#"local ui=require('bead.ui')
local Card=ui.component('Card',{item={id='string',name='string'}},function(p)return ui.Button{id='tile',text=p.item.name,on_activate=ui.action('select',p.item.id)}end)
return function(p)return Card{item=p.item,typo=true}end"#).unwrap();
    assert!(
        session
            .reload()
            .err()
            .unwrap()
            .message
            .contains("unknown property typo")
    );
    fs::write(f.0.join("ui/components/card.luau"),r#"local ui=require('bead.ui')
local Card=ui.component('Card',{item={id='string',name='string'}},function(p)return ui.Button{id='tile',text=p.item.name,on_activate=ui.action('select',p.item.id)}end)
return function(p)return Card{item={id=p.item.id,name=42}}end"#).unwrap();
    assert!(
        session
            .reload()
            .err()
            .unwrap()
            .message
            .contains("Card.item.name must be string")
    );
    fs::write(f.0.join("ui/components/card.luau"),r#"local ui=require('bead.ui')
local Card=ui.component('Card',{item={id='string',name='string'}},function(p)return ui.Button{id='tile',text=p.item.name,on_activate=ui.action('select',p.item.id)}end)
return function(p)return Card{item={id=p.item.id,name=ui.bind('query')}}end"#).unwrap();
    let scene = session.reload().unwrap();
    session.commit(scene);
    fs::write(f.0.join("ui/components/card.luau"),r#"local ui=require('bead.ui')
local Card=ui.component('Card',{item={id='string',name='string'}},function(p)return ui.Button{id='tile',text=p.item.name,on_activate=ui.action('select',p.item.id)}end)
return function(p)return Card{item={id=p.item.id,name=ui.bind('scroll')}}end"#).unwrap();
    assert!(
        session
            .reload()
            .err()
            .unwrap()
            .message
            .contains("Card.item.name must be string")
    );
}
#[test]
fn keyboard_selection_preedit_commits_and_accessibility_survive_reload() {
    let f = fixture();
    let mut session = session(&f);
    let search = session
        .view_nodes()
        .iter()
        .find(|n| n.input.is_some())
        .unwrap()
        .id
        .clone();
    let scene = session.focus_id(&search).unwrap().unwrap();
    session.commit(scene);
    let scene = session.key("A👩‍🚀é", false).unwrap().unwrap();
    session.commit(scene);
    let scene = session
        .edit_key(input::EditKey::Left, false)
        .unwrap()
        .unwrap();
    session.commit(scene);
    let scene = session.key("", true).unwrap().unwrap();
    session.commit(scene);
    assert_eq!(session.stores.get("query"), Some(&Value::Text("Aé".into())));
    let scene = session.ime("に".into(), None, 0, 0).unwrap().unwrap();
    session.commit(scene);
    let scene = session.reload().unwrap();
    session.commit(scene);
    assert_eq!(session.editors[&search].preedit, "に");
    let scene = session
        .ime("".into(), Some("日本語".into()), 0, 0)
        .unwrap()
        .unwrap();
    session.commit(scene);
    assert_eq!(
        session.stores.get("query"),
        Some(&Value::Text("A日本語é".into()))
    );
    let scene = session
        .edit_key(input::EditKey::SelectAll, false)
        .unwrap()
        .unwrap();
    session.commit(scene);
    let scene = session.key("replaced", false).unwrap().unwrap();
    session.commit(scene);
    assert_eq!(
        session.stores.get("query"),
        Some(&Value::Text("replaced".into()))
    );
    let tree = session.accessibility_tree();
    assert_eq!(tree.focus, accessibility::id(&search));
    let editable = tree
        .nodes
        .iter()
        .find(|(id, _)| *id == accessibility::id(&search))
        .unwrap();
    assert_eq!(editable.1.role(), accesskit::Role::TextInput);
    assert_eq!(editable.1.value(), Some("replaced"));
    let scene = session
        .accessibility_action(
            accessibility::id(&search).0,
            "set-value",
            Some("screen reader".into()),
        )
        .unwrap()
        .unwrap();
    session.commit(scene);
    assert_eq!(
        session.stores.get("query"),
        Some(&Value::Text("screen reader".into()))
    );
}
#[test]
fn an_empty_key_cuts_the_selection() {
    let f = fixture();
    let mut session = session(&f);
    let search = session
        .view_nodes()
        .iter()
        .find(|n| n.input.is_some())
        .unwrap()
        .id
        .clone();
    let scene = session.focus_id(&search).unwrap().unwrap();
    session.commit(scene);
    let scene = session.key("keep", false).unwrap().unwrap();
    session.commit(scene);
    let scene = session
        .edit_key(input::EditKey::SelectAll, false)
        .unwrap()
        .unwrap();
    session.commit(scene);
    // A host's clipboard-cut deletes the selection this way; the Wayland senders send no key
    // without text, so Shift or Ctrl never does (B0539).
    let scene = session.key("", false).unwrap().unwrap();
    session.commit(scene);
    assert_eq!(session.stores.get("query"), Some(&Value::Text("".into())));
    assert_eq!(session.selected_text(), None);
}
#[test]
fn removing_focused_key_picks_a_visible_fallback_without_changing_search_scroll() {
    let f = fixture();
    let mut session = session(&f);
    let node = session
        .view_nodes()
        .iter()
        .find(|n| n.id.contains("k61.tile"))
        .unwrap()
        .id
        .clone();
    let scene = session.focus_id(&node).unwrap().unwrap();
    session.commit(scene);
    let scene = session
        .update(BTreeMap::from([(
            "rows".into(),
            Value::list(vec![serde_json::json!({"id":"b","name":"B"})]),
        )]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    let Some(Value::Text(focus)) = session.stores.get("bead.focused") else {
        panic!("no focus");
    };
    assert_ne!(focus, &node);
    assert!(session.view_nodes().iter().any(|n| &n.id == focus));
}

#[test]
fn overflowing_scroll_grid_keeps_rows_visible_beyond_its_assigned_container_box() {
    let f = fixture();
    let mut session = session(&f);
    let rows = (0..60)
        .map(|i| serde_json::json!({"id":format!("row-{i}"),"name":format!("Item {i}")}))
        .collect();
    let scene = session
        .update(BTreeMap::from([("rows".into(), Value::list(rows))]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    let scroll = session
        .view_nodes()
        .iter()
        .find(|n| n.id.ends_with(".scroll"))
        .unwrap();
    let r = rect(&scroll.draw);
    let scene = session
        .scroll(r.x + r.w / 2., r.y + r.h / 2., 350., false)
        .unwrap()
        .unwrap();
    assert!(
        scene
            .primitives
            .iter()
            .any(|p| matches!(p,Primitive::Text{text,..} if text.starts_with("Item ")))
    );
}

#[test]
fn framework_kit_shared_scale_edges_and_independent_tile_actions() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("kit")).unwrap();
    write_palette(&f);
    // Neutral one-pixel image fixture; no product artwork or font is involved.
    fs::write(
        f.0.join("sample.png"),
        include_bytes!("../assets/test-fixture.png"),
    )
    .unwrap();
    fs::write(
        f.0.join("kit/behavior.luau"),
        r#"return {stores={open=true,enabled=false,volume=25,choice="quiet",scroll=0,details=0},actions={toggle=function(s) s.enabled=not s.enabled end,detail=function(s) s.details=s.details+1 end,set_volume=function(s,n) s.volume=n end,select=function(s,id) s.choice=id end},computed={}}"#,
    )
    .unwrap();
    let source = r#"local ui=require("bead.ui")
local kit=require("bead.kit")
return kit.Panel{edge="left",id="kit",width=420,height=680,open=ui.bind("open"),padding=16,
 kit.Card{id="controls",gap=8,
  kit.Tile{id="tile",text="Toggle and details",on_toggle=ui.action("toggle"),on_detail=ui.action("detail")},
  kit.Slider{id="slider",value=ui.bind("volume"),step=5,on_change="set_volume",width=320},
  kit.SegmentedControl{id="segments",value=ui.bind("choice"),on_change="select",items={{id="quiet",label="Quiet"},{id="normal",label="Normal"}}},
  kit.BlurredArtwork{id="artwork",path="sample.png",width=96,height=64,blur=6},
 },
}"#;
    for edge in ["left", "right"] {
        fs::write(
            f.0.join("kit/main.luau"),
            source.replace("edge=\"left\"", &format!("edge=\"{edge}\"")),
        )
        .unwrap();
        let mut session = f.session();
        session.entry = "kit/main.luau".into();
        let candidate = session.reload().unwrap();
        assert_eq!(
            candidate.motion.as_ref().unwrap().edge,
            if edge == "left" {
                bead_core::Edge::Left
            } else {
                bead_core::Edge::Right
            }
        );
        session.commit(candidate);
        for (suffix, store, expected) in [
            ("tile.toggle", "enabled", Value::Bool(true)),
            ("tile.detail", "details", Value::Number(1.)),
            ("slider.hits.value-10", "volume", Value::Number(50.)),
            ("segments.normal", "choice", Value::Text("normal".into())),
        ] {
            let node = session
                .view_nodes()
                .iter()
                .find(|n| n.id.ends_with(suffix))
                .unwrap();
            let r = rect(&node.draw);
            let scene = session
                .click(r.x + r.w / 2., r.y + r.h / 2.)
                .unwrap()
                .unwrap();
            session.commit(scene);
            assert_eq!(session.stores.get(store), Some(&expected));
        }
        let r = rect(
            &session
                .view_nodes()
                .iter()
                .find(|n| n.id.ends_with("slider.hits.value-10"))
                .unwrap()
                .draw,
        );
        let scene = session
            .click(r.x + r.w / 2., r.y + r.h / 2.)
            .unwrap()
            .unwrap();
        session.commit(scene);
        let r = rect(
            &session
                .view_nodes()
                .iter()
                .find(|n| n.id.ends_with("slider.hits.value-15"))
                .unwrap()
                .draw,
        );
        let scene = session
            .drag(r.x + r.w / 2., r.y + r.h / 2.)
            .unwrap()
            .unwrap();
        session.commit(scene);
        assert_eq!(
            session.stores.get("volume"),
            Some(&Value::Number(75.5)),
            "the hit-cell centre maps to an exact pointer value, not its 75% keyboard step"
        );
        assert_eq!(session.range_action(true).unwrap().2, Value::Number(70.));
        assert_eq!(
            session
                .drag_action(r.x + r.w / 2., r.y + r.h / 2.)
                .unwrap()
                .2,
            Value::Number(75.)
        );
        assert_eq!(
            session.drag_action(-1., -1.).unwrap().2,
            Value::Number(0.),
            "a held range clamps outside its row"
        );
        let scene = session.step_range(true).unwrap().unwrap();
        session.commit(scene);
        assert_eq!(session.stores.get("volume"), Some(&Value::Number(70.)));
        assert!(
            session
                .current
                .primitives
                .iter()
                .any(|p| matches!(p,Primitive::Image{blur,..} if *blur == 6.))
        );
    }
    let scale: serde_json::Value = serde_json::from_str(bead_kit::DEFAULT_SCALE).unwrap();
    assert_eq!(scale["spacing"]["md"], 12);
    assert_eq!(scale["radii"]["medium"], 16);
}

#[test]
fn kit_icon_button_variants_center_rendered_symbol_ink() {
    use bead_render::Renderer;

    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/behavior.luau"),
        "return {stores={},actions={activate=function()end},computed={}}",
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui");local kit=require("bead.kit")
return ui.Row{id="buttons",width=400,height=40,gap=4,
 kit.IconButton{id="default",text="check",aria_label="Check",on_activate=ui.action("activate")},
 kit.IconButton{id="compact",text="wifi",aria_label="Wi-Fi",width=32,height=32,on_activate=ui.action("activate")},
 kit.IconButton{id="selected",text="play_arrow",aria_label="Play",width=30,height=30,selected=true,on_activate=ui.action("activate")},
 kit.IconButton{id="disabled",text="close",aria_label="Close"},
 kit.IconButton{id="transparent",text="settings",aria_label="Settings",fill="transparent",hover_fill="transparent",on_activate=ui.action("activate")},
 kit.PillButton{id="pill-icon",glyph="volume_up",label="",on_activate=ui.action("activate")},
 kit.StatusIcon{id="status",text="bluetooth",family="Material Symbols Rounded",font_size=20,width=28,height=32,padding=0,text_align="center",aria_label="Bluetooth",on_activate=ui.action("activate")}}
"#,
    )
    .unwrap();
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    let scene = session.reload().unwrap();
    session.check_sources().unwrap();
    session.commit(scene.clone());
    for (id, glyph) in [
        ("default", "check"),
        ("compact", "wifi"),
        ("selected", "play_arrow"),
        ("disabled", "close"),
        ("transparent", "settings"),
        ("pill-icon", "volume_up"),
        ("status", "bluetooth"),
    ] {
        let layer = scene
            .layers
            .iter()
            .find(|layer| layer.id.ends_with(id))
            .unwrap_or_else(|| panic!("missing {id} kit button layer"));
        let button = layer.bounds;
        let mut icons = scene
            .layers
            .iter()
            .filter(|child| child.id == layer.id || child.id.starts_with(&format!("{}.", layer.id)))
            .flat_map(|child| scene.primitives[child.own.clone()].iter())
            .filter_map(|primitive| match primitive {
                Primitive::Text { text, .. } if text == glyph => Some((*primitive).clone()),
                _ => None,
            });
        let mut icon = icons
            .next()
            .unwrap_or_else(|| panic!("missing {glyph} text for {id}"));
        assert!(
            icons.next().is_none(),
            "{id} produced duplicate {glyph} text"
        );
        let Primitive::Text {
            family,
            color,
            shadow,
            ..
        } = &mut icon
        else {
            unreachable!()
        };
        family.clear();
        family.push_str("Bead Test Symbols");
        *color = [255; 4];
        *shadow = None;
        let mut isolated = scene.clone();
        isolated.primitives = vec![icon];
        isolated.layers.clear();
        isolated.clips.clear();
        isolated.prepared.clear();
        isolated.motion = None;
        isolated.slide = None;
        isolated.offset = (0., 0.);
        isolated.opacity = 1.;
        isolated.font_files = vec![
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts/FixtureSymbols.ttf"),
        ];
        for scale in [1., 1.5] {
            let width = ((isolated.bounds.x + isolated.bounds.w) * scale).ceil() as u32;
            let height = ((isolated.bounds.y + isolated.bounds.h) * scale).ceil() as u32;
            let mut pixels = vec![0; (width * height * 4) as usize];
            let mut renderer = bead_render::CpuRenderer::default();
            renderer.prepare(&isolated, scale).unwrap();
            renderer
                .render(
                    &isolated,
                    bead_render::ShmTarget {
                        bytes: &mut pixels,
                        width,
                        height,
                        scale,
                        format: bead_render::PixelFormat::Rgba,
                    },
                    bead_render::Damage::full(width, height),
                )
                .unwrap();
            let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
            for y in 0..height {
                for x in 0..width {
                    if pixels[((y * width + x) * 4 + 3) as usize] != 0 {
                        left = left.min(x);
                        top = top.min(y);
                        right = right.max(x);
                        bottom = bottom.max(y);
                    }
                }
            }
            assert!(left <= right && top <= bottom, "{id}: missing icon ink");
            let x = (left + right + 1) as f32 / (2. * scale);
            let y = (top + bottom + 1) as f32 / (2. * scale);
            let expected_x = button.x + button.w / 2.;
            let expected_y = button.y + button.h / 2.;
            let icon_box = match &isolated.primitives[0] {
                Primitive::Text { rect, .. } => *rect,
                _ => unreachable!(),
            };
            assert!(
                (x - expected_x).abs() <= 0.5 && (y - expected_y).abs() <= 0.5,
                "{id}: ink centre ({x:.3}, {y:.3}) differs from shape centre ({expected_x:.3}, {expected_y:.3}) by more than 0.5 logical px at scale {scale}; shape={button:?}, icon_box={icon_box:?}"
            );
        }
    }
}
#[test]
fn edge_motion_opens_inward_and_top_bar_stays_horizontal() {
    assert!(bead_core::Edge::Left.closed_offset(100., 200., 0.).0 < 0.);
    assert!(bead_core::Edge::Right.closed_offset(100., 200., 0.).0 > 0.);
    assert_eq!(
        bead_core::Edge::Left.closed_offset(100., 200., 1.),
        (0., 0.)
    );
    let f = fixture();
    write_palette(&f);
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui"); local kit=require("bead.kit")
return kit.Bar{id="bar",edge="top",width=400,height=50,kit.Button{id="a",text="A",on_activate=ui.action("select","a")},kit.Button{id="b",text="B",on_activate=ui.action("select","b")}}"#).unwrap();
    let session = session(&f);
    let nodes = session.view_nodes();
    let a = rect(&nodes.iter().find(|n| n.id.ends_with(".a")).unwrap().draw);
    let b = rect(&nodes.iter().find(|n| n.id.ends_with(".b")).unwrap().draw);
    assert!(b.x > a.x);
    assert_eq!(a.y, b.y);
}

#[test]
fn render_attributes_session_luau_and_layout_cpu_within_the_thread_cpu_spent() {
    let f = fixture();
    bead_core::profile::take_phases();
    let start = bead_core::profile::thread_cpu_ns();
    let _session = session(&f);
    let spent = bead_core::profile::thread_cpu_ns() - start;
    let [load, luau, layout, mirror] = bead_core::profile::take_phases();
    assert!(load > 0 && luau > 0 && layout > 0, "{load} {luau} {layout}");
    assert_eq!(mirror, 0);
    assert!(
        load + luau + layout <= spent,
        "{load} {luau} {layout} > {spent}"
    );
}

#[test]
fn restored_panel_state_is_staged_and_commits_only_after_validation() {
    let f = fixture();
    let fallback = f.session().current.clone();
    let mut session = Session::new(
        f.0.clone(),
        "ui/main.luau".into(),
        f.0.join("palette.json"),
        Palette::read(&f.0.join("palette.json")).unwrap(),
        fallback,
    );
    session.restore_on_start(BTreeMap::from([
        ("selected".into(), Value::Text("c".into())),
        ("obsolete.open".into(), Value::Bool(false)),
    ]));
    let scene = session.reload().unwrap();
    assert!(session.stores.get("selected").is_none());
    session.check_sources().unwrap();
    session.commit(scene);
    assert_eq!(
        session.stores.get("selected"),
        Some(&Value::Text("c".into()))
    );
    assert!(session.stores.get("obsolete.open").is_none());
}

#[test]
fn compiled_markup_keeps_evaluations_fresh_and_replaces_changed_imports() {
    let f = fixture();
    let path = f.0.join("ui/components/card.luau");
    let source = r#"local ui=require("bead.ui")
local count=0
return function(p) count+=1; return ui.Button{id="tile",text=p.item.name..count} end"#;
    fs::write(&path, source).unwrap();
    let mut session = session(&f);
    let labels = |s: &Session| {
        s.current
            .primitives
            .iter()
            .filter_map(|p| {
                if let Primitive::Text { text, .. } = p {
                    Some(text.clone())
                } else {
                    None
                }
            })
            .filter(|s| s.starts_with("Alpha") || s.starts_with("Beta") || s.starts_with("Gamma"))
            .collect::<Vec<_>>()
    };
    let before = labels(&session);
    assert!(before.iter().any(|s| s == "Alpha1"));
    let scene = session
        .update(BTreeMap::from([(
            "query".into(),
            Value::Text("typed".into()),
        )]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    assert_eq!(
        labels(&session),
        before,
        "no Lua module state may survive an evaluation"
    );
    fs::write(
        &path,
        source.replace("p.item.name..count", "p.item.name..'-new'..count"),
    )
    .unwrap();
    let scene = session.reload().unwrap();
    session.check_sources().unwrap();
    session.commit(scene);
    assert!(labels(&session).iter().any(|s| s == "Alpha-new1"));
    assert_eq!(
        session.stores.get("query"),
        Some(&Value::Text("typed".into()))
    );
}

#[test]
fn arc_constructor_builds_thematic_signed_stroke_and_rejects_out_of_range_angles() {
    let f = fixture();
    fs::write(
        f.0.join("palette.json"),
        r#"{"formatVersion":1,"colours":{"surface":"101010","secondary":"4499cc"}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Box{id="root",width=120,height=120,
 ui.Arc{id="track",position="absolute",left=4,top=4,width=112,height=112,
   start_angle=-90,sweep_angle=-180,stroke_width=5,color="secondary",round_caps=true}}"#,
    )
    .unwrap();
    let mut session = session(&f);
    let arc = session
        .current
        .primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Arc {
                rect,
                start_angle,
                sweep_angle,
                stroke_width,
                color,
                round_caps,
            } => Some((
                *rect,
                *start_angle,
                *sweep_angle,
                *stroke_width,
                *color,
                *round_caps,
            )),
            _ => None,
        })
        .expect("Arc constructor emits a render primitive");
    assert_eq!(arc.0, Rect::new(4., 4., 112., 112.));
    assert_eq!((arc.1, arc.2, arc.3), (-90., -180., 5.));
    assert_eq!(
        arc.4,
        Palette::read(&f.0.join("palette.json"))
            .unwrap()
            .get("secondary")
            .unwrap()
    );
    assert!(arc.5);

    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Arc{id="invalid",width=20,height=20,sweep_angle=361}"#,
    )
    .unwrap();
    assert!(
        session
            .reload()
            .err()
            .expect("out of range Arc angles are rejected")
            .message
            .contains("Arc angles")
    );
}

#[test]
fn closed_error_overlay_replaces_retained_body_without_stale_layer_ranges() {
    for prepared in [false, true] {
        let f = fixture();
        let mut session = session(&f);
        assert!(!session.current.layers.is_empty());
        session.current.motion = Some(bead_render::Motion {
            id: "panel".into(),
            open: false,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Right,
            slide_distance: None,
            scale_from: None,
            fade: true,
            reveal: false,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        let mut cache = bead_render::tree::TreeCache::default();
        if prepared {
            cache.prepare(&session.current, 1.).unwrap();
            session
                .current
                .prepared
                .insert(1_f32.to_bits(), cache.frame.clone().unwrap());
        }
        let count = session.current.primitives.len();
        let state = session.state_summary();
        let overlay = session.reject("reload deadline".into());
        cache.prepare(&overlay, 1.).unwrap();
        assert_eq!(
            cache.frame.as_ref().unwrap().items.len(),
            2,
            "only error background and text remain"
        );
        assert_eq!(
            session.current.primitives.len(),
            count,
            "last good body is retained separately"
        );
        assert_eq!(session.state_summary(), state);
    }
}

#[test]
fn unread_host_model_stays_current_and_becomes_live_when_a_view_binds_it() {
    let f = fixture();
    let behavior = f.0.join("ui/behavior.luau");
    fs::write(
        &behavior,
        fs::read_to_string(&behavior)
            .unwrap()
            .replace("stores={ query=", "stores={ background=\"old\", query="),
    )
    .unwrap();
    let mut session = session(&f);
    assert!(
        session
            .update_model(BTreeMap::from([(
                "background".into(),
                Value::Text("latest".into())
            )]))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        session.stores.get("background"),
        Some(&Value::Text("latest".into()))
    );
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=400,height=240,ui.Text{id="host",text=ui.bind("background")}}"#,
    )
    .unwrap();
    let scene = session.reload().unwrap();
    session.check_sources().unwrap();
    session.commit(scene);
    assert!(
        session
            .current
            .primitives
            .iter()
            .any(|p| matches!(p,Primitive::Text{text,..} if text=="latest"))
    );
    let scene = session
        .update_model(BTreeMap::from([(
            "background".into(),
            Value::Text("newer".into()),
        )]))
        .unwrap()
        .unwrap();
    assert_eq!(
        session.stores.get("background"),
        Some(&Value::Text("latest".into())),
        "visible model change must wait for commit"
    );
    session.commit(scene);
    assert!(
        session
            .current
            .primitives
            .iter()
            .any(|p| matches!(p,Primitive::Text{text,..} if text=="newer"))
    );
}
#[test]
fn indirect_model_reads_survive_rejected_visibility_branches() {
    let f = fixture();
    let behavior = f.0.join("ui/behavior.luau");
    let source=fs::read_to_string(&behavior).unwrap().replace("stores={ query=", "stores={ background=\"old\", query=").replace("computed={}",r#"computed={shown=function(s) if s.query=="" then return s.background end return "hidden" end}"#);
    fs::write(&behavior, source).unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=400,height=240,ui.Text{id="host",text=ui.bind("shown")}}"#,
    )
    .unwrap();
    let mut session = session(&f);
    let scene = session
        .update_model(BTreeMap::from([(
            "background".into(),
            Value::Text("new".into()),
        )]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    session
        .update(BTreeMap::from([(
            "query".into(),
            Value::Text("hide".into()),
        )]))
        .unwrap()
        .unwrap();
    session.reject("candidate rejected".into());
    let scene = session
        .update_model(BTreeMap::from([(
            "background".into(),
            Value::Text("last".into()),
        )]))
        .unwrap()
        .unwrap();
    assert!(
        scene
            .primitives
            .iter()
            .any(|p| matches!(p,Primitive::Text{text,..} if text=="last")),
        "committed dependency must survive rejected candidate"
    );
}

#[test]
fn model_count_tracks_empty_growing_and_replaced_store_models() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=400,height=240,
    ui.Text{id="count",text=tostring(ui.model_count(ui.bind("rows")))}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    for count in [320, 1, 0, 3] {
        let rows = (0..count)
            .map(|i| serde_json::json!({"id":i.to_string(),"name":"Fixture"}))
            .collect();
        let next = s
            .update(BTreeMap::from([("rows".into(), Value::list(rows))]))
            .unwrap()
            .expect("a count-only binding must track its model dependency");
        assert!(next.primitives.iter().any(|p| matches!(p,
            bead_render::Primitive::Text{text,..} if text == &count.to_string())));
        s.commit(next);
    }
    let before = s.state_summary();
    assert!(
        s.update(BTreeMap::from([(
            "rows".into(),
            Value::Text("not a model".into())
        )]))
        .is_err()
    );
    assert_eq!(
        s.state_summary(),
        before,
        "a failed count projection must keep the committed view"
    );
}

#[test]
fn windowed_repeat_keeps_stable_ids_extent_and_validates_offscreen_keys() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"local rows={};for i=1,320 do rows[i]={id=tostring(i),name="Application "..i} end
return {stores={scroll=0,rows=rows},actions={select=function()end},computed={}}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui");local kit=require("bead.kit")
return ui.Panel{id="panel",width=400,height=240,kit.VirtualGrid{id="grid",width=400,height=240,min_cell_width=100,gap_x=0,gap_y=0,row_height=48,scroll=ui.bind("scroll"),model=ui.bind("rows"),key="id",render=function(item)return ui.Button{id="tile",text=item.name,on_activate=ui.action("select",item.id)}end}}"#).unwrap();
    let mut s = session(&f);
    assert!(s.view_nodes().len() < 80);
    let first = s
        .view_nodes()
        .iter()
        .find(|n| n.id.ends_with(".tile"))
        .unwrap()
        .id
        .clone();
    #[cfg(feature = "test-counters")]
    let passes = layout::layout_passes();
    let within_window = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(3.))]))
        .unwrap()
        .unwrap();
    #[cfg(feature = "test-counters")]
    assert_eq!(
        layout::layout_passes(),
        passes,
        "same virtual window should reuse layout"
    );
    s.commit(within_window);
    assert!(s.view_nodes().iter().any(|n| n.id == first));
    #[cfg(feature = "test-counters")]
    let passes = layout::layout_passes();
    let next = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(1000.))]))
        .unwrap()
        .unwrap();
    #[cfg(feature = "test-counters")]
    assert!(
        layout::layout_passes() > passes,
        "a virtual window change must relayout"
    );
    s.commit(next);
    assert!(s.view_nodes().len() < 80);
    assert!(!s.view_nodes().iter().any(|n| n.id == first));
    // Invalid keys outside the viewport still reject the candidate.
    let mut rows = if let Some(Value::List(rows)) = s.stores.get("rows") {
        rows.as_ref().clone()
    } else {
        panic!()
    };
    rows[319]["id"] = rows[318]["id"].clone();
    assert!(
        s.update(BTreeMap::from([("rows".into(), Value::list(rows))]))
            .is_err()
    );
}

#[test]
fn grid_list_flip_builds_only_the_window_and_returns_the_same_tiles() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"local rows={};for i=1,320 do rows[i]={id=tostring(i),name="Application "..i} end
return {stores={mode="grid",scroll=0,rows=rows},actions={select=function()end},computed={}}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui");local kit=require("bead.kit")
local grid=ui.resolve_for_check(ui.bind("mode"))=="grid"
return ui.Panel{id="panel",width=400,height=240,kit.VirtualGrid{id="grid",width=400,height=100,min_cell_width=grid and 100 or 400,gap_x=0,gap_y=0,row_height=40,scroll=ui.bind("scroll"),model=ui.bind("rows"),key="id",render=function(item)return ui.Button{id="tile",text=item.name,on_activate=ui.action("select",item.id)}end}}"#).unwrap();
    let mut s = session(&f);
    let tiles = |s: &Session| {
        s.view_nodes()
            .iter()
            .filter(|n| n.id.ends_with(".tile"))
            .map(|n| n.id.clone())
            .collect::<Vec<_>>()
    };
    let set = |s: &mut Session, name: &str, value: Value| {
        let next = s
            .update(BTreeMap::from([(name.into(), value)]))
            .unwrap()
            .unwrap();
        s.commit(next);
    };
    // The grid claims a 100 px viewport inside a 240 px scroll area, so every built row is
    // on screen and countable. Top of the model: 4 columns x 7 rows (2.5 visible + bands of overscan).
    let grid = tiles(&s);
    assert_eq!(grid.len(), 4 * 7);
    set(&mut s, "mode", Value::Text("list".into()));
    let list = tiles(&s);
    assert_eq!(list.len(), 7);
    set(&mut s, "mode", Value::Text("grid".into()));
    assert_eq!(
        tiles(&s),
        grid,
        "grid -> list -> grid returns the same tiles"
    );
    // Mid-scroll: the window moves and never exceeds viewport + 2 rows.
    set(&mut s, "scroll", Value::Number(1000.));
    let mid = tiles(&s);
    assert!(!mid.is_empty() && mid.len() <= 4 * 8);
    assert!(mid.iter().all(|id| !grid.contains(id)));
}
#[test]
fn text_patch_updates_pixels_label_and_structural_bindings_still_relayout() {
    let f = fixture();
    let mut s = session(&f);
    let next = s
        .update(BTreeMap::from([(
            "query".into(),
            Value::Text("changed".into()),
        )]))
        .unwrap()
        .unwrap();
    s.commit(next);
    assert!(
        s.current
            .primitives
            .iter()
            .any(|p| matches!(p,Primitive::Text{text,..}if text=="changed"))
    );
    assert!(
        s.view_nodes()
            .iter()
            .any(|n| n.input.as_deref() == Some("query") && n.label == "changed")
    );
    let next = s
        .update(BTreeMap::from([("query".into(), Value::Text("".into()))]))
        .unwrap()
        .unwrap();
    s.commit(next);
    assert!(
        !s.current
            .primitives
            .iter()
            .any(|p| matches!(p,Primitive::Text{text,..}if text=="changed"))
    );
    let next = s
        .update(BTreeMap::from([(
            "selected".into(),
            Value::Text("a".into()),
        )]))
        .unwrap()
        .unwrap();
    s.commit(next);
    // A structural text/size binding cannot take the text-only shortcut.
    let source = fs::read_to_string(f.0.join("ui/main.luau")).unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        source.replace("width=400", "width=ui.bind(\"scroll\")"),
    )
    .unwrap();
    let next = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(400.))]))
        .unwrap()
        .unwrap();
    s.commit(next);
    let next = s.reload().unwrap();
    s.commit(next);
    let next = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(500.))]))
        .unwrap()
        .unwrap();
    assert_eq!(next.width, 500.);
}

#[test]
fn fixed_box_text_binding_patches_paint_and_accessible_label_without_moving_node() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        "return {stores={title='◐ …'},actions={select=function(_) end},computed={}}",
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=80,ui.Group{ui.Group{},ui.Group{ui.Text{id="title",text=ui.bind("title"),width=220,height=32,on_activate=ui.action("select","a")}}}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let before_primitives = s.current.primitives.clone();
    let before_rect = s
        .current
        .primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Text { text, rect, .. } if text == "◐ …" => Some(*rect),
            _ => None,
        })
        .unwrap();
    let before_node_rect = crate::rect(
        &s.view_nodes()
            .iter()
            .find(|n| n.id == "panel.title")
            .unwrap()
            .draw,
    );
    let next = s
        .update(BTreeMap::from([(
            "title".into(),
            Value::Text("◑ …".into()),
        )]))
        .unwrap()
        .unwrap();
    s.commit(next);
    let after_rect = s
        .current
        .primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Text { text, rect, .. } if text == "◑ …" => Some(*rect),
            _ => None,
        })
        .unwrap();
    assert_eq!(after_rect, before_rect);
    let after_node_rect = crate::rect(
        &s.view_nodes()
            .iter()
            .find(|n| n.id == "panel.title")
            .unwrap()
            .draw,
    );
    assert_eq!(after_node_rect, before_node_rect);
    let mut expected_primitives = before_primitives;
    for primitive in &mut expected_primitives {
        if let Primitive::Text { text, .. } = primitive {
            *text = "◑ …".into();
        }
    }
    assert_eq!(
        serde_json::to_value(&s.current.primitives).unwrap(),
        serde_json::to_value(&expected_primitives).unwrap()
    );
    let title = s
        .view_nodes()
        .iter()
        .find(|n| n.id == "panel.title")
        .unwrap();
    assert_eq!(title.label, "◑ …");
}

#[test]
fn frontend_reuses_raw_node_for_equal_width_bound_title_markup() {
    use crate::frontend::{FrontEnd, LuauFrontEnd};
    use std::cell::RefCell;
    let entry = PathBuf::from("ui/main.luau");
    let sources = BTreeMap::from([(
        entry.clone(),
        br#"local ui=require("bead.ui")
local width=math.ceil(ui.text_width(ui.bind("title"),"Example Sans",16))
return ui.Panel{id="panel",width=300,height=80,
 ui.Text{id="title",text=ui.bind("title"),width=width,height=32}}"#
            .to_vec(),
    )]);
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts");
    let font_files = vec![
        fonts.join("IBMPlexSans.ttf"),
        fonts.join("FixtureSymbols.ttf"),
    ];
    let picker: crate::transcript::Picker = std::sync::Arc::new(move |_| font_files.clone());
    let frontend = LuauFrontEnd::new_with_picker(&entry, &sources, Some(picker), None).unwrap();
    let title = RefCell::new("◐ …".to_string());
    let resolve = |name: &str| {
        if name == "title" {
            Ok(Value::Text(title.borrow().clone()))
        } else {
            Err(Diagnostic::new(&entry, 1, 1, name))
        }
    };
    let before = frontend.build(&entry, &resolve).unwrap();
    title.replace("◑ …".into());
    let after = frontend.build(&entry, &resolve).unwrap();
    assert!(std::rc::Rc::ptr_eq(&before, &after));
    title.replace("a much longer title".into());
    let wider = frontend.build(&entry, &resolve).unwrap();
    assert!(!std::rc::Rc::ptr_eq(&after, &wider));
    let width = |raw: &crate::layout::RawNode| raw.children[0].props["width"].as_f64().unwrap();
    assert!(width(&wider) > width(&after));
}

#[test]
fn frontends_share_only_compiled_prelude_and_keep_sources_and_values_independent() {
    use crate::frontend::{FrontEnd, LuauFrontEnd};
    let first_entry = PathBuf::from("launcher/main.luau");
    let second_entry = PathBuf::from("bar/main.luau");
    let source = |id: &str| {
        BTreeMap::from([(
            PathBuf::from(if id == "launcher" {
                "launcher/main.luau"
            } else {
                "bar/main.luau"
            }),
            format!(
                "local ui=require('bead.ui')\nreturn ui.Text{{id='{id}',text=ui.resolve_for_check(ui.bind('title'))}}"
            )
            .into_bytes(),
        )])
    };
    let first = LuauFrontEnd::new(&first_entry, &source("launcher")).unwrap();
    let second = LuauFrontEnd::new(&second_entry, &source("bar")).unwrap();
    assert!(first.shares_compiled_prelude_with(&second));

    let first_raw = first
        .build(&first_entry, &|name| {
            assert_eq!(name, "title");
            Ok(Value::Text("Launcher title".into()))
        })
        .unwrap();
    let second_raw = second
        .build(&second_entry, &|name| {
            assert_eq!(name, "title");
            Ok(Value::Text("Bar title".into()))
        })
        .unwrap();
    assert_eq!(first_raw.props["id"], "launcher");
    assert_eq!(first_raw.props["text"], "Launcher title");
    assert_eq!(second_raw.props["id"], "bar");
    assert_eq!(second_raw.props["text"], "Bar title");
}

#[test]
fn memo_invalidates_bound_text_measurement_when_another_store_rebuilds_outer_markup() {
    use crate::frontend::{FrontEnd, LuauFrontEnd};
    use std::cell::RefCell;
    let entry = PathBuf::from("ui/main.luau");
    let sources = BTreeMap::from([(
        entry.clone(),
        br#"local ui=require("bead.ui")
local title=ui.memo("title",{},function()
 local width=math.ceil(ui.text_width(ui.bind("title"),"Example Sans",16))
 return ui.Text{id="title",text=ui.bind("title"),width=width,height=32}
end)
local height=40+ui.resolve_for_check(ui.bind("tick"))
return ui.Panel{id="panel",width=300,height=height,title}"#
            .to_vec(),
    )]);
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts");
    let font_files = vec![
        fonts.join("IBMPlexSans.ttf"),
        fonts.join("FixtureSymbols.ttf"),
    ];
    let picker: crate::transcript::Picker = std::sync::Arc::new(move |_| font_files.clone());
    let frontend = LuauFrontEnd::new_with_picker(&entry, &sources, Some(picker), None).unwrap();
    let stores: RefCell<BTreeMap<String, Value>> = RefCell::new(BTreeMap::from([
        ("title".into(), Value::Text("short".into())),
        ("tick".into(), Value::Number(0.)),
    ]));
    let resolve = |name: &str| {
        stores
            .borrow()
            .get(name)
            .cloned()
            .ok_or_else(|| Diagnostic::new(&entry, 1, 1, name))
    };
    let before = frontend.build(&entry, &resolve).unwrap();
    let before_width = before.children[0].props["width"].as_f64().unwrap();
    stores.borrow_mut().insert("tick".into(), Value::Number(1.));
    let reused = frontend.build(&entry, &resolve).unwrap();
    assert_eq!(
        reused.children[0].props["width"].as_f64().unwrap(),
        before_width
    );
    stores
        .borrow_mut()
        .insert("title".into(), Value::Text("a much longer title".into()));
    let after = frontend.build(&entry, &resolve).unwrap();
    let after_width = after.children[0].props["width"].as_f64().unwrap();
    assert!(after_width > before_width);
}

#[test]
fn widget_constructors_preserve_empty_children_and_callsite_diagnostics() {
    use crate::frontend::{FrontEnd, LuauFrontEnd};
    let entry = PathBuf::from("ui/main.luau");
    let sources = BTreeMap::from([(
        entry.clone(),
        br#"local ui=require('bead.ui')
return ui.Panel{id='root',width=120,height=80,
 ui.Text{id='label',text='Hello'},
 ui.Box{id='empty'}
}"#
        .to_vec(),
    )]);
    let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
    let resolve = |name: &str| Err(Diagnostic::new(&entry, 1, 1, name));
    let raw = frontend.build(&entry, &resolve).unwrap();
    assert_eq!(raw.source.file, "ui/main.luau");
    assert!((2..=5).contains(&raw.source.line));
    assert_eq!(raw.children.len(), 2);
    assert_eq!(raw.children[0].source.line, 3);
    assert_eq!(raw.children[1].source.line, 4);
    assert!(raw.children.iter().all(|node| node.children.is_empty()));
    for (body, message, line) in [
        (
            "local ui=require('bead.ui')\nreturn ui.Box{id='bad',typo=3}",
            "unknown Box property typo",
            2,
        ),
        (
            "local ui=require('bead.ui')\nreturn ui.Box{[false]='bad'}",
            "node properties need names or ordered children",
            2,
        ),
    ] {
        let sources = BTreeMap::from([(entry.clone(), body.as_bytes().to_vec())]);
        let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
        let error = frontend.build(&entry, &resolve).unwrap_err();
        assert!(error.message.contains(message), "{}", error.message);
        assert_eq!(error.file, entry.display().to_string());
        assert_eq!(error.line, line);
    }
}

#[test]
fn constructors_snapshot_plain_frozen_and_protected_properties_with_sparse_children() {
    use crate::frontend::{FrontEnd, LuauFrontEnd};
    let entry = PathBuf::from("ui/main.luau");
    let sources = BTreeMap::from([(
        entry.clone(),
        br#"local ui=require('bead.ui')
local p={id='first',text='Before'}
local first=ui.Text(p)
p.id='second';p.text='After'
local second=ui.Text(p)
local frozen=table.freeze({id='frozen',text='Frozen'})
local protected=setmetatable({id='protected'},{__metatable=false,__index={text='Ghost',[1]=first}})
return ui.Panel{id='root',width=200,height=120,
 first,second,ui.Text(frozen),ui.Text(protected),
 ui.Box{id='sparse',[1]=ui.Text{id='kept',text='Kept'},[3]=ui.Text{id='later',text='Later'}}}
"#
        .to_vec(),
    )]);
    let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
    let raw = frontend
        .build(&entry, &|name| Err(Diagnostic::new(&entry, 1, 1, name)))
        .unwrap();
    assert_eq!(raw.children[0].props["id"], "first");
    assert_eq!(raw.children[0].props["text"], "Before");
    assert_eq!(raw.children[1].props["text"], "After");
    assert_eq!(raw.children[2].props["text"], "Frozen");
    assert!(!raw.children[3].props.contains_key("text"));
    assert!(raw.children[3].children.is_empty());
    // B0541: a hole is skipped; the child after it stays.
    assert_eq!(raw.children[4].children.len(), 2);
    assert_eq!(raw.children[4].children[0].props["id"], "kept");
    assert_eq!(raw.children[4].children[1].props["id"], "later");
}

static CATALOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn texts(session: &Session) -> Vec<String> {
    session
        .current
        .primitives
        .iter()
        .filter_map(|p| match p {
            Primitive::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}
#[test]
fn tr_reaches_markup_and_behaviour_and_a_catalog_change_redraws_on_reload() {
    use crate::i18n::{self, Entries, Message};
    let _lock = CATALOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    i18n::set_builtin(
        r#"{"test.hello":"Hello {name}","test.items":{"one":"{count} item","other":"{count} items"},"test.only-english":"English only"}"#,
    );
    i18n::clear();
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={}, actions={}, computed={["label"]=function(_) return tr("test.items",{count=2}) end}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=400,height=240,padding=12,ui.Column{gap=8,
 ui.Text{id="a",text=ui.tr("test.hello",{name="Ada"}),height=20},
 ui.Text{id="b",text=ui.tr("test.items",{count=1}),height=20},
 ui.Text{id="c",text=ui.bind("label"),height=20},
 ui.Text{id="d",text=ui.tr("test.only-english"),height=20},
 ui.Text{id="e",text=ui.tr("test.missing"),height=20}}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    assert_eq!(
        texts(&s),
        [
            "Hello Ada",
            "1 item",
            "2 items",
            "English only",
            "test.missing"
        ]
    );
    // Language switch en -> pseudo: new text for two ids; the third falls back to English.
    let pseudo = Entries::from([
        (
            "test.hello".into(),
            Message::Text("[!! Hello {name} !!]".into()),
        ),
        (
            "test.items".into(),
            Message::Plural {
                one: "[!! {count} item !!]".into(),
                other: "[!! {count} items !!]".into(),
            },
        ),
    ]);
    let changed = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let seen = changed.clone();
    let _subscription = i18n::on_change(move || {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    i18n::install(2, pseudo.clone());
    i18n::install(2, pseudo);
    assert_eq!(changed.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(i18n::revision(), 2);
    let scene = s.reload().unwrap();
    s.commit(scene);
    assert_eq!(
        texts(&s),
        [
            "[!! Hello Ada !!]",
            "[!! 1 item !!]",
            "[!! 2 items !!]",
            "English only",
            "test.missing"
        ]
    );
    i18n::clear();
    assert_eq!(i18n::resident_bytes(), 0);
    let scene = s.reload().unwrap();
    s.commit(scene);
    assert_eq!(texts(&s)[0], "Hello Ada");
}
#[test]
fn multiline_input_breaks_lines_moves_vertically_and_draws_a_wrapped_caret() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=200,padding=0,
 ui.TextInput{id="box",multiline=true,text=ui.bind("query"),width=280,height=120}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let scene = s.focus_id("panel.box").unwrap().unwrap();
    s.commit(scene);
    // A single-line input ignores the line-break request; this one honours it.
    assert!(s.focused_multiline());
    let scene = s.key("ab", false).unwrap().unwrap();
    s.commit(scene);
    let scene = s.input_newline().unwrap().unwrap();
    s.commit(scene);
    let scene = s.key("cd", false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("query"), Some(&Value::Text("ab\ncd".into())));
    // Up moves to the first line: typing there lands before the break.
    let scene = s.input_vertical(true, false).unwrap().unwrap();
    s.commit(scene);
    let scene = s.key("X", false).unwrap().unwrap();
    s.commit(scene);
    let Some(Value::Text(text)) = s.stores.get("query") else {
        panic!()
    };
    assert!(
        text.starts_with("ab") && text.contains('X') && text.ends_with("\ncd"),
        "{text:?}"
    );
    // The caret is drawn below the first line for text on the second.
    let mut scene = s.current.clone();
    s.decorate_inputs(&mut scene).unwrap();
    let carets = scene
        .primitives
        .iter()
        .filter(|p| matches!(p, Primitive::Rounded { rect, .. } if rect.w == 1.))
        .count();
    assert_eq!(carets, 1);
}

#[test]
fn prefixed_single_line_input_caret_stays_inside_its_bounds() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=400,height=160,padding=12,
 -- A sibling text draw overlaps the lower edge of the input.
 ui.Box{id="overlay",position="absolute",left=12,top=45,width=360,height=20,
  ui.Text{id="unrelated",text="Unrelated",width=360,height=20,font_size=16}},
 ui.TextInput{id="search",text=ui.bind("query"),width=360,height=49}}"#,
    )
    .unwrap();
    for value in [">", "> app search"] {
        let mut s = session(&f);
        let input = s
            .current_nodes
            .iter()
            .find(|node| node.id == "panel.search")
            .unwrap();
        let bounds = rect(&input.draw);
        let scene = s
            .click(bounds.x + 30., bounds.y + bounds.h / 2.)
            .unwrap()
            .unwrap();
        s.commit(scene);
        let scene = s.key(value, false).unwrap().unwrap();
        let mut scene = scene;
        s.decorate_inputs(&mut scene).unwrap();
        let caret = scene
            .primitives
            .iter()
            .rev()
            .find_map(|primitive| match primitive {
                Primitive::Rounded { rect, .. } if rect.w == 1. => Some(*rect),
                _ => None,
            })
            .unwrap();
        assert!(
            caret.x >= bounds.x
                && caret.x + caret.w <= bounds.x + bounds.w
                && caret.y >= bounds.y
                && caret.y + caret.h <= bounds.y + bounds.h,
            "value {value:?}: caret {caret:?} outside input {bounds:?}"
        );
    }
}

#[test]
fn masked_input_draws_bullets_and_never_exposes_its_value() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=200,padding=0,
 ui.TextInput{id="box",masked=true,text=ui.bind("query"),placeholder="Password",width=280,height=40}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let scene = s.focus_id("panel.box").unwrap().unwrap();
    s.commit(scene);
    let scene = s.key("pässw0rd", false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("query"), Some(&Value::Text("pässw0rd".into())));
    assert!(s.focused_masked());
    // Drawn as one bullet per character, never the characters.
    assert!(texts(&s).iter().any(|t| t == "••••••••"), "{:?}", texts(&s));
    assert!(texts(&s).iter().all(|t| !t.contains("ssw0rd")));
    // Out of copy, IME context, accessibility, traces.
    assert_eq!(s.selected_text(), None);
    assert_eq!(s.surrounding_text(), Some((String::new(), 0, 0)));
    let tree = format!("{:?}", s.accessibility_tree());
    assert!(!tree.contains("ssw0rd"), "{tree}");
    // The caret sits after the last bullet, not at the end of the real text.
    let mut scene = s.current.clone();
    s.decorate_inputs(&mut scene).unwrap();
    assert!(
        scene
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Rounded { rect, .. } if rect.w == 1.))
    );
}

#[test]
fn memo_tracks_store_reads_inputs_and_repeat_identity() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"
local ui=require("bead.ui")
return ui.Panel{id="panel",width=400,height=240,
 ui.Repeat{id="items",model=ui.bind("rows"),key="id",render=function(item)
  return ui.memo("row",item,function(p)
   return ui.memo("inner",p,function(q)
    return ui.Button{id="tile",text=ui.resolve_for_check(ui.bind("query"))..q.name,
      on_activate=ui.action("select",q.id),width=100,height=30}
   end)
  end)
 end}}
"#,
    )
    .unwrap();
    let mut s = session(&f);
    let ids = s
        .view_nodes()
        .iter()
        .filter(|n| n.action.is_some())
        .map(|n| n.id.clone())
        .collect::<Vec<_>>();
    for query in ["first ", "second "] {
        let scene = s
            .update(BTreeMap::from([(
                "query".into(),
                Value::Text(query.into()),
            )]))
            .unwrap()
            .unwrap();
        assert!(
            scene
                .primitives
                .iter()
                .any(|p| matches!(p,Primitive::Text{text,..}if text==&format!("{query}Alpha")))
        );
        s.commit(scene);
        assert_eq!(
            s.view_nodes()
                .iter()
                .filter(|n| n.action.is_some())
                .map(|n| n.id.clone())
                .collect::<Vec<_>>(),
            ids
        );
    }
    let scene = s
        .update(BTreeMap::from([(
            "rows".into(),
            Value::list(vec![serde_json::json!({"id":"a","name":"Replaced"})]),
        )]))
        .unwrap()
        .unwrap();
    assert!(
        scene
            .primitives
            .iter()
            .any(|p| matches!(p,Primitive::Text{text,..}if text=="second Replaced"))
    );
    s.commit(scene);
    assert_eq!(
        s.view_nodes().iter().filter(|n| n.action.is_some()).count(),
        1
    );
}

#[test]
fn memo_expansion_is_bounded_and_a_rejected_reload_keeps_the_view() {
    let f = fixture();
    let mut s = session(&f);
    let before = s.state_summary();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"
local ui=require("bead.ui")
local function large()
 local nodes={}
 for i=1,64 do nodes[i]=ui.Text{id="text"..i,text=string.rep("x",1024),height=1} end
 return ui.Column{id="chunk",table.unpack(nodes)}
end
local nodes={}
for i=1,200 do nodes[i]=ui.memo("large",{},large) end
error("memo loop escaped early admission")
return ui.Panel{id="panel",width=400,height=240,table.unpack(nodes)}
"#,
    )
    .unwrap();
    let error = s.reload().err().expect("oversized memo must fail");
    assert!(error.message.contains("exceeds 8 MiB"), "{error:?}");
    assert_eq!(s.state_summary(), before);
}

#[test]
fn pointer_preview_precedes_service_echo_and_keyboard_focus_restores_ring() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
local shown=ui.preview_value("volume",ui.resolve_for_check(ui.bind("scroll")))
return ui.Row{id="row",width=200,height=40,
 ui.Button{id="target",width=100,text=tostring(shown),preview_key="volume",preview_value=75,
  on_activate=ui.action("select","a")}}
"#,
    )
    .unwrap();
    let mut s = session(&f);
    let candidate = s
        .pointer_focus_id("row.target", true, None)
        .unwrap()
        .unwrap();
    s.commit(candidate);
    assert_eq!(
        s.stores.get("bead.focus_visible"),
        Some(&Value::Bool(false))
    );
    assert!(
        s.current
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Text { text, .. } if text == "75"))
    );
    // An older topic echo cannot pull the knob back before the latest request settles.
    let candidate = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(30.))]))
        .unwrap()
        .unwrap();
    s.commit(candidate);
    assert!(
        s.current
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Text { text, .. } if text == "75"))
    );
    let _ = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(42.))]))
        .unwrap();
    let candidate = s.release().unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(42.)));
    s.preview_deadline = Some(std::time::Instant::now());
    let candidate = s.update_model(BTreeMap::new()).unwrap().unwrap();
    s.commit(candidate);
    assert!(
        s.current
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Text { text, .. } if text == "42"))
    );
    let candidate = s.focus_id("row.target").unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(s.stores.get("bead.focus_visible"), Some(&Value::Bool(true)));
    let pointer = s.pointer_input();
    let candidate = s.focus_id("row.target").unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(
        s.stores.get("bead.focus_visible"),
        Some(&Value::Bool(false))
    );
    drop(pointer);
    let candidate = s.focus_id("row.target").unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(s.stores.get("bead.focus_visible"), Some(&Value::Bool(true)));
}

#[test]
fn stationary_hover_does_not_reproject_services() {
    let f = fixture();
    let mut s = session(&f);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = calls.clone();
    s.set_projector(Box::new(move |_| {
        count.set(count.get() + 1);
        Ok(BTreeMap::new())
    }));
    // B0583: hovering an input whose hover changes no colour may stage no frame.
    if let Some(scene) = s.hover(20., 20.).unwrap() {
        s.commit(scene);
    }
    calls.set(0);
    assert!(s.hover(21., 20.).unwrap().is_none());
    assert_eq!(calls.get(), 0);
}

#[test]
fn local_feedback_skips_projector_until_the_next_model_wakeup() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        "return {stores={external=\"\"},actions={noop=function(s) end},computed={}}",
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Column{id="root",width=200,height=100,
 ui.Button{id="target",width=100,height=40,text="Target",on_activate=ui.action("noop")},
 ui.Text{id="external",text=ui.bind("external")}}
"#,
    )
    .unwrap();
    let mut s = session(&f);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = calls.clone();
    s.set_projector(Box::new(move |_| {
        count.set(count.get() + 1);
        Ok(BTreeMap::from([(
            "external".into(),
            Value::Text("fresh model".into()),
        )]))
    }));

    let scene = s
        .with_local_feedback(|s| {
            if let Some(scene) = s.hover(20., 20.)? {
                s.commit(scene);
            }
            s.pointer_focus_id("root.target", true, None)
        })
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(calls.get(), 0);
    assert_eq!(
        s.stores.get("bead.hovered"),
        Some(&Value::Text("root.target".into()))
    );
    assert_eq!(
        s.stores.get("bead.focused"),
        Some(&Value::Text("root.target".into()))
    );

    let scene = s.update_model(BTreeMap::new()).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(calls.get(), 1);
    assert!(
        s.current
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Text { text, .. } if text == "fresh model"))
    );
}

#[test]
fn local_feedback_restores_projector_after_invalid_focus() {
    let f = fixture();
    let mut s = session(&f);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = calls.clone();
    s.set_projector(Box::new(move |_| {
        count.set(count.get() + 1);
        Ok(BTreeMap::new())
    }));

    let result = s
        .with_local_feedback(|s| s.focus_id("missing"))
        .err()
        .expect("invalid focus must fail");
    assert!(result.message.contains("focus"));
    assert_eq!(calls.get(), 0);
    assert!(s.update_model(BTreeMap::new()).unwrap().is_none());
    assert_eq!(calls.get(), 1);
}

#[test]
fn kit_slider_feedback_is_continuous_and_scoped_to_its_instance() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
local kit=require("bead.kit")
return ui.Column{id="ranges",width=400,height=80,
 ui.Row{id="row",width=400,height=40,
  kit.Slider{id="a",value=0,width=200,on_change="select"},
  kit.Slider{id="b",value=0,width=200,on_change="select"}},
 ui.Button{id="deferred",width=100,height=40,text="Hold",focus_on_pointer=false,activate_on_release=true,on_activate=ui.action("select","hold")}}
"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/behavior.luau"),
        "return {stores={},actions={select=function(_)end},computed={}}",
    )
    .unwrap();
    let mut s = session(&f);
    let node = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("a.hits.value-5"))
        .unwrap();
    let id = node.id.clone();
    let r = rect(&node.draw);
    let x = r.x + r.w / 2.;
    let candidate = s.pointer_focus_id(&id, true, Some(x)).unwrap().unwrap();
    s.commit(candidate);
    let thumb = |suffix: &str| {
        let layer = s
            .current
            .layers
            .iter()
            .find(|layer| layer.id.ends_with(suffix))
            .unwrap();
        rect(&s.current.primitives[layer.own.start]).x + 4.
    };
    assert!(
        (thumb("a.thumb") - x).abs() <= 0.501,
        "thumb={} pointer={x} preview={:?}; layout rounds to whole logical pixels",
        thumb("a.thumb"),
        s.stores.get("bead.preview.value")
    );
    assert!(
        (thumb("b.thumb") - 210.).abs() < 0.001,
        "a peer with the same action must keep its own value"
    );
    assert!(
        s.drag_action(1000., -100.)
            .unwrap()
            .0
            .ends_with("a.hits.value-20")
    );
    let candidate = s.drag(1000., -100.).unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(
        s.stores.get("bead.preview.value"),
        Some(&Value::Number(100.))
    );
    let candidate = s.drag(-1000., -100.).unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(s.stores.get("bead.preview.value"), Some(&Value::Number(0.)));
    let candidate = s.drag(x, -100.).unwrap().unwrap();
    s.commit(candidate);
    let released = s.stores.get("bead.preview.value").cloned();
    let candidate = s.release().unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(
        s.stores.get("bead.preview.value"),
        released.as_ref(),
        "release keeps the exact pointer target"
    );
    assert!(
        s.drag_action(x, 15.).is_none(),
        "a released range has no grab"
    );
    let first = s
        .current_nodes
        .iter()
        .find(|node| node.id.ends_with("a.hits.value-0"))
        .unwrap()
        .id
        .clone();
    let candidate = s.focus_id(&first).unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(
        s.stores.get("bead.preview.value"),
        released.as_ref(),
        "Tab focus alone must not change a level"
    );
    let next = s.range_action(false).unwrap().0;
    let candidate = s.range_step_id(&next).unwrap().unwrap();
    s.commit(candidate);
    assert_eq!(
        s.stores.get("bead.preview.value"),
        Some(&Value::Number(5.)),
        "keyboard activation gets immediate discrete feedback"
    );
    assert_eq!(s.stores.get("bead.focus_visible"), Some(&Value::Bool(true)));
    let candidate = s.click(50., 60.).unwrap().unwrap();
    s.commit(candidate);
    assert!(
        s.drag_action(x, 15.).is_none(),
        "a deferred button press must not inherit a slider's old focus"
    );
}

#[test]
fn kit_slider_exact_pointer_arguments_and_source_acknowledgement() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
local kit=require("bead.kit")
return kit.Slider{id="slider",width=200,value=ui.bind("scroll"),step=5,
 on_change="select",change_arg=function(n) return string.format("level:%.5f",n) end}
"#,
    )
    .unwrap();
    let mut s = session(&f);
    // Start off-centre within a stepped hit cell, then jump faster than a
    // display frame across several cells in both directions and outside the row.
    let scene = s.click(43.25, 15.).unwrap().unwrap();
    s.commit(scene);
    for x in [123.75, 48.25, 187.5, 102.75] {
        let scene = s.drag(x, -50.).unwrap().unwrap();
        s.commit(scene);
        let Some(Value::Number(value)) = s.stores.get("bead.preview.value") else {
            panic!("numeric preview")
        };
        assert!((value - (f64::from(x) - 10.) / 180. * 100.).abs() < 0.00001);
        let Some(Value::Text(argument)) = s.stores.get("selected") else {
            panic!("mapped argument")
        };
        let sent: f64 = argument.strip_prefix("level:").unwrap().parse().unwrap();
        assert!(
            (sent - value).abs() < 0.00001,
            "argument must use this motion, not the preceding frame or cell"
        );
        let layer = s
            .current
            .layers
            .iter()
            .find(|layer| layer.id.ends_with("thumb"))
            .unwrap();
        let thumb = rect(&s.current.primitives[layer.own.start]);
        assert!(
            (thumb.x + thumb.w / 2. - x).abs() <= 0.501,
            "absolute pointer tracking, including vertical escape"
        );
    }
    let target = s.stores.get("bead.preview.value").cloned().unwrap();
    let scene = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(20.))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("bead.preview.value"), Some(&target));
    let scene = s.release().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("bead.preview.value"), Some(&target));
    assert!(
        s.preview_deadline().is_none(),
        "no timeout may restore an old topic value"
    );
    let scene = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(35.))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert!(!matches!(s.stores.get("bead.preview.key"),Some(Value::Text(key)) if key.is_empty()));
    let Value::Number(target) = target else {
        unreachable!()
    };
    let scene = s
        .update(BTreeMap::from([(
            "scroll".into(),
            Value::Number(target.round()),
        )]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.preview.key"),
        Some(&Value::Text(String::new())),
        "only convergence retires feedback"
    );
    let scene = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(80.))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    let next = s.range_action(false).unwrap().0;
    let scene = s.range_step_id(&next).unwrap().unwrap();
    let Some(Value::Text(argument)) = s.pointer_argument(&next) else {
        panic!("keyboard preview")
    };
    assert_eq!(
        argument, "level:55.00000",
        "keyboard still advances by the declared five-unit step"
    );
    s.commit(scene);
}

#[test]
fn kit_slider_release_before_frame_acceptance_and_quantized_readback() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
local kit=require("bead.kit")
return kit.Slider{id="slider",width=200,value=ui.bind("scroll"),step=5,on_change="select",
 change_arg=function(n) return tostring(n) end,
 echo_value=function(n) return math.floor(n/100*3+.5)/3*100 end}
"#,
    )
    .unwrap();
    let mut s = session(&f);
    let scene = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(33.))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    let id = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("hits.value-10"))
        .unwrap()
        .id
        .clone();
    assert!(s.pointer_focus_id(&id, true, Some(100.)).unwrap().is_some());
    assert_eq!(
        s.stores.get("bead.pressed"),
        Some(&Value::Bool(false)),
        "the renderer has not accepted the press yet"
    );
    let release = s
        .release()
        .unwrap()
        .expect("release must consume the staged gesture");
    s.commit(release);
    assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(false)));
    assert_eq!(
        s.stores.get("bead.preview.value"),
        Some(&Value::Number(50.))
    );
    assert!(
        !matches!(s.stores.get("bead.preview.key"),Some(Value::Text(key)) if key.is_empty()),
        "the old 33% cannot acknowledge a target that rounds to 67%"
    );
    let scene = s
        .update(BTreeMap::from([("scroll".into(), Value::Number(67.))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(
        s.stores.get("bead.preview.key"),
        Some(&Value::Text(String::new())),
        "a coarse device acknowledges its real quantized readback"
    );
}

#[test]
fn scroll_notches_clamp_at_both_content_edges() {
    let f = fixture();
    let mut session = session(&f);
    let rows = (0..60)
        .map(|i| serde_json::json!({"id":format!("row-{i}"),"name":format!("Item {i}")}))
        .collect();
    let scene = session
        .update(BTreeMap::from([("rows".into(), Value::list(rows))]))
        .unwrap()
        .unwrap();
    session.commit(scene);
    let scroll = session
        .view_nodes()
        .iter()
        .find(|n| n.id.ends_with(".scroll"))
        .unwrap();
    let r = rect(&scroll.draw);
    let key = scroll.scroll_store.clone().unwrap();
    let limit = scroll.scroll_limit.unwrap();
    assert!(limit > 0.);
    for (delta, expected) in [(100_000., limit), (-100_000., 0.)] {
        let scene = session
            .scroll(r.x + r.w / 2., r.y + r.h / 2., delta, false)
            .unwrap()
            .unwrap();
        session.commit(scene);
        assert_eq!(session.stores.get(&key), Some(&Value::Number(expected)));
    }
}

#[test]
fn strip_host_regions_spans_and_compact_variants_scale_with_width() {
    for width in [600, 960, 1920] {
        let f = fixture();
        fs::write(f.0.join("ui/main.luau"),format!(r#"
local ui=require("bead.ui")
local normal={{min_span=3,max_span=6,preferred_span=3,render=function() return ui.Button{{id="tile",text="normal",on_activate=ui.action("select","a"),width="100%",height=30}} end}}
local compact={{min_span=1,max_span=2,preferred_span=1,render=function() return ui.Button{{id="tile",text="compact",on_activate=ui.action("select","a"),width="100%",height=30}} end}}
return ui.Host{{id="host",shape="strip-h",width={width},height=50,
 grid={{tiles=12,regions={{left={{start=0,span=4}},centre={{start=4,span=4}},right={{start=8,span=4}}}}}},
 catalogue={{sample={{variants={{bar=normal,compact=compact}}}}}},
 layout={{{{iid="a",widget="sample",slot={{region="left",start=1,span=2}}}},{{iid="b",widget="sample",slot={{region="centre",start=0,span=3}}}},{{iid="c",widget="sample",slot={{region="right",start=0,span=2}}}}}},
 render=function(item,variant) return variant.render() end}}
"#)).unwrap();
        let s = session(&f);
        let unit = width as f32 / 12.;
        for (iid, x, span, label) in [
            ("a", unit, 2., "compact"),
            ("b", 4. * unit, 3., "normal"),
            ("c", 10. * unit, 2., "compact"),
        ] {
            let node = s
                .view_nodes()
                .iter()
                .find(|n| n.id.ends_with(&format!(".{iid}.tile")))
                .unwrap();
            let r = rect(&node.draw);
            assert!((r.x - x).abs() < 1., "{iid}: {r:?}, expected x={x}");
            assert!((r.w - span * unit).abs() < 1., "{iid}: {r:?}");
            assert_eq!(node.label, label);
        }
    }
}

#[test]
fn strip_host_rejects_invalid_shape_overlap_and_region_overflow() {
    for (shape, second) in [("canvas", 3), ("strip-h", 1), ("strip-h", 11)] {
        let f = fixture();
        fs::write(f.0.join("ui/main.luau"),format!(r#"
local ui=require("bead.ui")
return ui.Host{{shape="{shape}",grid={{tiles=12}},catalogue={{sample={{variants={{bar={{min_span=1,max_span=4,preferred_span=2}}}}}}}},
layout={{{{iid="a",widget="sample",slot={{region="left",start=0,span=2}}}},{{iid="b",widget="sample",slot={{region="left",start={second},span=2}}}}}},render=function() return ui.Box{{width=20,height=20}} end}}
"#)).unwrap();
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        assert!(s.reload().is_err());
    }
}

#[test]
fn strip_host_layout_binding_reacts_to_model_slot_edits() {
    let f = fixture();
    fs::write(f.0.join("ui/behavior.luau"),r#"return {stores={placements={{iid="a",widget="sample",slot={region="left",start=0,span=1}}}},actions={select=function(_) end},computed={}}"#).unwrap();
    fs::write(f.0.join("ui/main.luau"),r#"
local ui=require("bead.ui")
return ui.Host{id="host",shape="strip-h",width=600,height=50,grid={tiles=12,regions={left={start=0,span=12}}},layout=ui.bind("placements"),
 catalogue={sample={variants={bar={min_span=1,max_span=3,preferred_span=1}}}},
 render=function() return ui.Button{id="tile",text="bound",width="100%",height=30,on_activate=ui.action("select")} end}
"#).unwrap();
    let mut s = session(&f);
    assert_eq!(rect(&s.view_nodes()[0].draw).x, 0.);
    let scene=s.update_model(BTreeMap::from([("placements".into(),Value::list(vec![serde_json::json!({"iid":"a","widget":"sample","slot":{"region":"left","start":3,"span":2}})]))])).unwrap().expect("layout binding must invalidate the view");
    s.commit(scene);
    let r = rect(&s.view_nodes()[0].draw);
    assert!((r.x - 150.).abs() < 1. && (r.w - 100.).abs() < 1., "{r:?}");
}

#[test]
fn clipped_preview_descendants_paint_and_hit_only_inside_the_parent() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Box{id="root",width=120,height=120,
 ui.Box{id="preview",position="absolute",left=20,top=20,width=40,height=40,clip_children=true,
  ui.Button{id="oversized",position="absolute",left=0,top=0,width=100,height=100,
   fill="surface",text="Preview",on_activate=ui.action("select","preview")}}}"#,
    )
    .unwrap();
    let s = session(&f);
    let node = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("oversized"))
        .unwrap();
    assert!(node.contains(30., 30.));
    assert!(!node.contains(80., 80.));
    assert!(
        s.current
            .clips
            .values()
            .any(|clip| *clip == Rect::new(20., 20., 40., 40.))
    );
}

#[test]
fn translation_moves_descendant_paint_and_hit_regions_without_moving_siblings() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Row{id="root",width=200,height=100,
 ui.Box{id="moving",width=40,height=40,translate_x=20,translate_y=10,
  ui.Button{id="child",width=30,height=30,text="Moving",on_activate=ui.action("select","moving")}},
 ui.Button{id="fixed",width=30,height=30,text="Fixed",on_activate=ui.action("select","fixed")}}"#,
    )
    .unwrap();
    let s = session(&f);
    let child = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("child"))
        .unwrap();
    assert!(child.contains(25., 15.));
    assert!(!child.contains(5., 5.));
    let fixed = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("fixed"))
        .unwrap();
    assert_eq!(rect(&fixed.draw).x, 40.);
}

/// B0191: one VM per generation. Modules whose load reads no build input load once;
/// input-reading modules (and their importers) and the entry re-run per build.
fn persistent_build(
    sources: &[(&str, &str)],
) -> (
    crate::frontend::LuauFrontEnd,
    impl Fn(&crate::frontend::LuauFrontEnd, i64) -> Result<Vec<String>, Diagnostic>,
) {
    use crate::frontend::{FrontEnd, LuauFrontEnd};
    let entry = PathBuf::from("ui/main.luau");
    let sources: BTreeMap<PathBuf, Vec<u8>> = sources
        .iter()
        .map(|(path, body)| (PathBuf::from(path), body.as_bytes().to_vec()))
        .collect();
    let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
    let build = move |frontend: &LuauFrontEnd, tick: i64| {
        let resolve = |name: &str| match name {
            "tick" => Ok(Value::Number(tick as f64)),
            "title" => Ok(Value::Text(format!("title {tick}"))),
            _ => Err(Diagnostic::new(&entry, 1, 1, name)),
        };
        let raw = frontend.build(&entry, &resolve)?;
        Ok(raw
            .children
            .iter()
            .map(|child| child.props["text"].as_str().unwrap_or("").to_owned())
            .collect())
    };
    (frontend, build)
}

#[test]
fn persistent_vm_reuses_pure_modules_and_reruns_input_readers() {
    let (frontend, build) = persistent_build(&[
        ("ui/pure.luau", "return {}"),
        (
            "ui/input.luau",
            "local ui=require('bead.ui')\nreturn ui.resolve_for_check(ui.bind('title'))",
        ),
        ("ui/importer.luau", "return {title=require('./input')}"),
        ("ui/late.luau", "return {title=require('./input')}"),
        (
            "ui/main.luau",
            r#"local ui=require('bead.ui')
local pure=require('./pure')
pure.loads=(pure.loads or 0)+1
local importer=require('./importer')
local late=require('./late')
return ui.Column{id='root',ui.Text{id='a',text=tostring(pure.loads)},ui.Text{id='b',text=importer.title},
 ui.Text{id='c',text=late.title},ui.Text{id='d',text=tostring(ui.resolve_for_check(ui.bind('tick')))}}"#,
        ),
    ]);
    assert_eq!(
        build(&frontend, 1).unwrap(),
        ["1", "title 1", "title 1", "1"]
    );
    // The pure module's table survives; both importers of the input reader re-run.
    assert_eq!(
        build(&frontend, 2).unwrap(),
        ["2", "title 2", "title 2", "2"]
    );
    assert_eq!(
        build(&frontend, 3).unwrap(),
        ["3", "title 3", "title 3", "3"]
    );
    // A host input every view reads (catalog, text style) starts a new VM.
    {
        let _lock = CATALOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::refresh();
    }
    assert_eq!(
        build(&frontend, 4).unwrap(),
        ["1", "title 4", "title 4", "4"]
    );
    assert_eq!(
        build(&frontend, 5).unwrap(),
        ["2", "title 5", "title 5", "5"]
    );
    // A closed view releases its VM; the next build starts fresh.
    frontend.release_vm();
    assert_eq!(
        build(&frontend, 6).unwrap(),
        ["1", "title 6", "title 6", "6"]
    );
}

#[test]
fn global_writes_and_failed_builds_keep_per_build_isolation() {
    let (frontend, build) = persistent_build(&[
        ("ui/pure.luau", "return {}"),
        (
            "ui/main.luau",
            r#"local ui=require('bead.ui')
local tick=ui.resolve_for_check(ui.bind('tick'))
local pure=require('./pure')
pure.loads=(pure.loads or 0)+1
counter=(counter or 0)+1
if tick==3 then error('broken view') end
return ui.Column{id='root',ui.Text{id='a',text=tostring(counter)},ui.Text{id='b',text=tostring(pure.loads)}}"#,
        ),
    ]);
    // A script that writes globals gets a fresh VM every build, as before.
    assert_eq!(build(&frontend, 1).unwrap(), ["1", "1"]);
    assert_eq!(build(&frontend, 2).unwrap(), ["1", "1"]);
    let error = build(&frontend, 3).unwrap_err();
    assert!(error.message.contains("broken view"), "{}", error.message);
    assert_eq!(build(&frontend, 4).unwrap(), ["1", "1"]);

    let (frontend, build) = persistent_build(&[
        ("ui/pure.luau", "return {}"),
        (
            "ui/main.luau",
            r#"local ui=require('bead.ui')
local tick=ui.resolve_for_check(ui.bind('tick'))
local pure=require('./pure')
pure.loads=(pure.loads or 0)+1
if tick==3 then error('broken view') end
return ui.Column{id='root',ui.Text{id='b',text=tostring(pure.loads)}}"#,
        ),
    ]);
    assert_eq!(build(&frontend, 1).unwrap(), ["1"]);
    assert_eq!(build(&frontend, 2).unwrap(), ["2"]);
    assert!(build(&frontend, 3).is_err());
    // A failed build may have left module state half-written: the next starts fresh.
    assert_eq!(build(&frontend, 4).unwrap(), ["1"]);
}

#[test]
fn reloading_a_bundle_reuses_cached_bytecode() {
    // B0202: a reopened panel builds a new generation; it must not compile its sources again.
    let f = fixture();
    let unique = format!("-- b0202 {:?}\n", f.0);
    for file in [
        "ui/main.luau",
        "ui/behavior.luau",
        "ui/components/card.luau",
    ] {
        let path = f.0.join(file);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("{unique}{text}")).unwrap();
    }
    let load = || {
        let before = crate::frontend::compiles();
        let (generation, stores) =
            Generation::load(&f.0, Path::new("ui/main.luau"), &Stores::default(), 1).unwrap();
        generation
            .materialize(
                &stores,
                &Palette::read(&f.0.join("palette.json")).unwrap(),
                (400., 240.),
            )
            .unwrap();
        crate::frontend::compiles() - before
    };
    assert_eq!(load(), 3, "first load compiles each source once");
    assert_eq!(load(), 0, "a second generation reuses the bytecode");
}

/// B0276: `EmptyState` centres its stack in `width` x `height`; `NoticeRow` is the 72 px row.
#[test]
fn empty_state_and_notice_row_have_the_review_geometry() {
    let f = fixture();
    fs::write(
        f.0.join("palette.json"),
        r#"{"formatVersion":1,"mode":"dark","colours":{"surface":"202020","onSurface":"eeeeee","onSurfaceVariant":"aaaaaa","primary":"90c0f0","onPrimary":"102030","primaryContainer":"304050","onPrimaryContainer":"d0e0f0","surfaceContainer":"282828","surfaceContainerHigh":"303030","surfaceContainerHighest":"383838","secondary":"a0d0b0","outline":"778899"}}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui");local kit=require("bead.kit")
return ui.Column{id="page",width=400,height=420,gap=6,
 kit.EmptyState{id="empty",width=300,height=200,glyph="inbox",title="All clear",detail="Nothing here",chip="Open",chip_glyph="folder",on_chip=ui.action("select","a")},
 kit.NoticeRow{id="n1",width=380,caption="Mail",title="Hello",body="Body",on_dismiss=ui.action("select","a")}}"#).unwrap();
    let session = session(&f);
    let node = |id: &str| {
        rect(
            &session
                .view_nodes()
                .iter()
                .find(|n| n.id.ends_with(id))
                .unwrap_or_else(|| panic!("node {id}"))
                .draw,
        )
    };
    let chip = node(".chip");
    let glyph = session
        .current
        .primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Text { rect, text, .. } if text == "inbox" => Some(*rect),
            _ => None,
        })
        .expect("hero glyph");
    assert_eq!(chip.h, 36.);
    // The empty state is the first child of the page column, so it spans y 0..200.
    let (top, bottom) = (glyph.y, 200. - (chip.y + chip.h));
    assert!((top - bottom).abs() <= 1., "stack is vertically centred");
    assert!(
        session.current.primitives.iter().any(
            |p| matches!(p, Primitive::Rounded { rect, radius, .. } if (rect.w, rect.h, *radius) == (380., 72., 16.))
        ),
        "72 px notice row"
    );
    assert_eq!(node(".dismiss").w, 28.);
}
/// B0264: `tint` carries the resolved palette colour into the Image primitive, and `kit.Badge`
/// is a 15 px pill anchored at the parent's top-right corner (top -5, right -7), at least 15 wide,
/// hidden for an empty or "0" count, with the surface colour as ink for a host role without an on-colour.
#[test]
fn image_tint_resolves_palette_roles_and_kit_badge_anchors_a_count_pill() {
    let f = fixture();
    fs::write(
        f.0.join("palette.json"),
        r#"{"formatVersion":1,"mode":"dark","colours":{"surface":"202020","onSurface":"eeeeee","primary":"90c0f0","onPrimary":"102030","secondary":"a0d0b0","warn":"e8b36f"}}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui");local kit=require("bead.kit")
local function slot(id,text,tone) return ui.Box{id=id,width=20,height=20,metadata=id,kit.Badge{id="count",text=text,tone=tone}} end
return ui.Row{id="bar",width=400,height=50,gap=10,
 ui.Image{id="plain",icon="bell",width=16,height=16},
 ui.Image{id="tinted",icon="bell",width=16,height=16,tint="secondary"},
 ui.Image{id="faded",icon="bell",width=16,height=16,tint=ui.alpha("secondary",.5)},
 slot("one","9","primary"),slot("two","56","warn"),slot("zero","0","primary"),slot("none","","primary")}"#).unwrap();
    let session = session(&f);
    let primitives = &session.current.primitives;
    let tints: Vec<_> = primitives
        .iter()
        .filter_map(|p| match p {
            Primitive::Image { tint, path, .. } if path == Path::new("@icon:bell") => Some(*tint),
            _ => None,
        })
        .collect();
    assert_eq!(
        tints,
        [
            None,
            Some([0xa0, 0xd0, 0xb0, 255]),
            Some([0xa0, 0xd0, 0xb0, 128])
        ]
    );
    let slot = |id: &str| {
        rect(
            &session
                .view_nodes()
                .iter()
                .find(|n| n.id.ends_with(id))
                .unwrap()
                .draw,
        )
    };
    let label = |text: &str| {
        primitives
            .iter()
            .find_map(|p| match p {
                Primitive::Text {
                    text: t,
                    rect,
                    color,
                    size,
                    weight,
                    ..
                } if t == text => Some((*rect, *color, *size, *weight)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("badge {text:?} is drawn"))
    };
    for (id, text, ink) in [
        (".one", "9", [0x10, 0x20, 0x30, 255]),
        (".two", "56", [0x20, 0x20, 0x20, 255]),
    ] {
        let parent = slot(id);
        let (r, color, size, weight) = label(text);
        assert_eq!((r.h, r.y), (15., parent.y - 5.), "{id} badge height/top");
        assert!(r.w >= 15., "{id} badge width {}", r.w);
        assert_eq!(r.x + r.w, parent.x + parent.w + 7., "{id} badge right edge");
        assert_eq!(
            (color, size, weight),
            (ink, 10., 600),
            "{id} badge text style"
        );
        // The pill fill has the badge's geometry and the tone colour.
        assert!(primitives.iter().any(
            |p| matches!(p, Primitive::Rounded { rect, fill, .. } if *rect == r && fill[3] == 255)
        ));
    }
    assert!(label("56").0.w > label("9").0.w);
    for hidden in ["0", ""] {
        assert!(
            !primitives
                .iter()
                .any(|p| matches!(p, Primitive::Text { text, .. } if text == hidden)),
            "badge {hidden:?} must be hidden"
        );
    }
}

/// B0274: the kit batch (`Segment`, `LinkRow`, `Chip`, `Tag`, `SliderTile`'s end slot) lays out to the
/// review's metrics: 36 px chip pills of radius 18 (`on` = primaryContainer), a 34 px segment track
/// with a primary selected option, a 56 px link row with a chevron, an 11 px mono tag with an
/// outline border, tiles of radius 18, and a 28 px end button.
#[test]
fn kit_batch_components_use_the_review_metrics() {
    let f = fixture();
    fs::write(
        f.0.join("palette.json"),
        r#"{"formatVersion":1,"mode":"dark","colours":{"surface":"202020","onSurface":"eeeeee","onSurfaceVariant":"aaaaaa","primary":"90c0f0","onPrimary":"102030","primaryContainer":"304050","onPrimaryContainer":"d0e0f0","surfaceContainer":"282828","surfaceContainerHigh":"303030","surfaceContainerHighest":"383838","secondary":"a0d0b0","outline":"778899"}}"#,
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"),r#"local ui=require("bead.ui");local kit=require("bead.kit")
return ui.Column{id="gallery",width=420,height=520,gap=6,
 kit.Segment{id="seg",value="b",on_change="select",options={{id="a",label="One"},{id="b",label="Two"}}},
 kit.Chip{id="chip-on",text="Wi-Fi",icon="wifi",on=true,on_activate=ui.action("select","a")},
 kit.Chip{id="chip-off",text="Quiet",on=false,on_activate=ui.action("select","b")},
 kit.Tag{id="tag",text="codex"},
 kit.LinkRow{id="link",title="Open sidebar",subtitle="Edge and width",on_activate=ui.action("select","a")},
 kit.SliderTile{id="tile",width=380,height=56,label="Volume",icon="volume_up",detail="60%",value=60,on_change="select",on_toggle=ui.action("select","a"),end_icon="mic",on_end=ui.action("select","b")}}"#).unwrap();
    let session = session(&f);
    let primitives = &session.current.primitives;
    let node = |id: &str| {
        rect(
            &session
                .view_nodes()
                .iter()
                .find(|n| n.id.ends_with(id))
                .unwrap_or_else(|| panic!("node {id}"))
                .draw,
        )
    };
    let rounded = |r: Rect| {
        primitives.iter().find_map(|p| match p {
            Primitive::Rounded {
                rect,
                radius,
                fill,
                border,
                ..
            } if *rect == r => Some((*radius, *fill, *border)),
            _ => None,
        })
    };
    let (on, off) = (node(".chip-on"), node(".chip-off"));
    assert_eq!((on.h, off.h), (36., 36.));
    let (radius, fill, _) = rounded(on).expect("chip-on pill");
    // Rule C: an ON chip paints primaryVivid, which falls back to `primary` in this palette.
    assert_eq!((radius, fill), (18., [0x90, 0xc0, 0xf0, 255]));
    assert_eq!(
        rounded(off).expect("chip-off pill").1,
        [0x30, 0x30, 0x30, 255]
    );
    assert!(on.w > off.w, "the icon widens the chip");
    // Plain rows are not view nodes: find the tag box and the segment track by their paint.
    let (tag, radius, border) = primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Rounded {
                rect,
                radius,
                border: Some(b),
                ..
            } if *radius == 6. => Some((*rect, *radius, b.0)),
            _ => None,
        })
        .expect("tag box");
    assert_eq!((tag.h, radius, border), (20., 6., [0x77, 0x88, 0x99, 255]));
    assert!(primitives.iter().any(
        |p| matches!(p, Primitive::Text { text, size, .. } if text == "codex" && *size == 11.)
    ));
    let track = primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Rounded { rect, fill, .. }
                if rect.h == 34. && *fill == [0x30, 0x30, 0x30, 255] =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .expect("segment track");
    assert!(track.w < 200., "the track hugs its options: {}", track.w);
    let chosen = node(".option-2");
    assert_eq!(
        rounded(chosen).expect("selected option").1,
        [0x90, 0xc0, 0xf0, 255]
    );
    assert!(
        rounded(node(".option-1")).is_none(),
        "an unselected option draws no fill"
    );
    assert_eq!(node(".link").h, 56.);
    assert!(
        primitives
            .iter()
            .any(|p| matches!(p, Primitive::Text { text, .. } if text == "chevron_right"))
    );
    let tile = primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Rounded { rect, radius, .. } if (rect.w, rect.h) == (380., 56.) => {
                Some((*rect, *radius))
            }
            _ => None,
        })
        .expect("slider tile");
    assert_eq!(tile.1, 18.);
    let tile = tile.0;
    let end = node(".end");
    assert_eq!((end.w, end.h), (28., 28.));
    assert_eq!(
        end.x + end.w,
        tile.x + tile.w - 8.,
        "end slot sits 8 px from the tile edge"
    );
}

/// B0285: a view built from a package reads no file, so the installed UI can change under it.
#[test]
fn package_views_ignore_later_changes_to_the_directory() {
    let f = fixture();
    let package =
        crate::UiPackage::load(&f.0, Path::new("ui/main.luau"), Path::new("palette.json")).unwrap();
    let build = || {
        let mut session = Session::from_package(package.clone(), Scene::empty(100., 100.)).unwrap();
        let scene = session.reload().unwrap();
        session.check_sources().unwrap();
        session.commit(scene);
        assert!(session.sources_current());
        assert!(session.watch(Box::new(|_| {})).is_ok());
        session
    };
    let original = texts(&build());
    assert!(original.contains(&"Home".to_string()));
    fs::write(f.0.join("ui/main.luau"), "this is not luau").unwrap();
    assert_eq!(texts(&build()), original, "edited files are not re-read");
    fs::remove_dir_all(&f.0).unwrap();
    assert_eq!(texts(&build()), original, "deleted files are not re-read");
}

#[test]
fn package_load_rejects_what_a_directory_load_rejects() {
    let f = fixture();
    fs::write(f.0.join("ui/main.luau"), "return 1 +").unwrap();
    assert!(
        crate::UiPackage::load(&f.0, Path::new("ui/main.luau"), Path::new("palette.json")).is_err()
    );
    assert!(
        crate::UiPackage::load(&f.0, Path::new("main.json"), Path::new("palette.json")).is_err()
    );
}

#[test]
fn package_view_require_of_a_missing_module_errors_like_a_directory_view() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nlocal Missing=require('./nowhere')\nreturn ui.Panel{id='p',width=10,height=10}",
    )
    .unwrap();
    let mut dir = f.session();
    dir.entry = "ui/main.luau".into();
    let from_dir = dir.reload().err().unwrap().message;
    // The package either fails while capturing or when its view is built: same message.
    let from_package =
        match crate::UiPackage::load(&f.0, Path::new("ui/main.luau"), Path::new("palette.json")) {
            Err(e) => e.message,
            Ok(package) => {
                Session::from_package(package, Scene::empty(100., 100.))
                    .unwrap()
                    .reload()
                    .err()
                    .unwrap()
                    .message
            }
        };
    assert_eq!(from_package, from_dir);
}
/// B0321: `input = "children"` lists the root's interactive or painted direct children, whole.
#[test]
fn children_input_lists_islands_not_leaves() {
    let f = fixture();
    let scene = |root_props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                r#"local ui=require("bead.ui")
return ui.Row{{id="bar",width=400,height=40,gap=20,{root_props}
 ui.Row{{id="pill",padding=8,gap=12,fill="surface",
  ui.Button{{id="a",width=30,height=24,text="A",on_activate=ui.action("select","a")}},
  ui.Button{{id="b",width=30,height=24,text="B",on_activate=ui.action("select","b")}}}},
 ui.Box{{id="spacer",width=30,height=40}},
 ui.Text{{id="label",width=40,height=40,text="hi"}},
 ui.Row{{id="bare",padding=4,ui.Button{{id="c",width=30,height=24,text="C",on_activate=ui.action("select","c")}}}},
 ui.Box{{id="empty",width=10,height=40,ui.Box{{id="deeper",width=5,height=5}}}}}}"#
            ),
        )
        .unwrap();
        session(&f).current
    };
    assert!(scene("").input_islands.is_none(), "no prop, no region");
    let scene = scene(r#"input="children","#);
    let bounds = |id: &str| {
        scene
            .layers
            .iter()
            .find(|l| l.id.ends_with(id))
            .unwrap()
            .bounds
    };
    // The pill is one rect with its padding, the nested buttons do not split it, a painted
    // label and a transparent row around a button count, and empty boxes do not.
    assert_eq!(
        scene.input_islands.unwrap(),
        [bounds("pill"), bounds("label"), bounds("bare")]
    );
}
#[test]
fn children_input_is_root_only_and_needs_children() {
    let f = fixture();
    for (props, child) in [(r#"input="all","#, ""), ("", r#"input="children""#)] {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require('bead.ui')\nreturn ui.Box{{id='r',width=50,height=20,{props} ui.Box{{id='k',{child}}}}}"
            ),
        )
        .unwrap();
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        assert!(s.reload().is_err(), "{props}{child}");
    }
}
/// B0323: `opacity` on an Image defaults to 1 and is range checked.
#[test]
fn image_opacity_prop_parses_and_validates() {
    let f = fixture();
    let load = |props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!("local ui=require('bead.ui')\nreturn ui.Box{{id='r',width=50,height=20,ui.Image{{id='i',icon='bell',width=8,height=8,{props}}}}}"),
        )
        .unwrap();
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        s.reload().map(|scene| {
            scene
                .primitives
                .iter()
                .find_map(|p| match p {
                    Primitive::Image { opacity, .. } => Some(*opacity),
                    _ => None,
                })
                .unwrap()
        })
    };
    assert_eq!(load("").unwrap(), 1.);
    assert_eq!(load("opacity=0.5").unwrap(), 0.5);
    assert_eq!(load("opacity=0").unwrap(), 0.);
    for bad in ["opacity=1.5", "opacity=-0.1", "opacity='half'"] {
        assert!(load(bad).is_err(), "{bad}");
    }
}
/// B0322: `key_repeat` defaults, ranges and where it is allowed.
#[test]
fn key_repeat_prop_parses_and_validates() {
    let f = fixture();
    let load = |root: &str, props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require('bead.ui')\nreturn ui.{root}{{id='r',width=50,height=20,{props} ui.Box{{id='k',width=5,height=5}}}}"
            ),
        )
        .unwrap();
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        s.reload().map(|scene| scene.key_repeat)
    };
    assert_eq!(load("Panel", "").unwrap(), None);
    assert!(load("Panel", "key_repeat={},").is_ok());
    assert_eq!(
        load(
            "Panel",
            "key_repeat={delay=260,interval=95,min_interval=62,ramp_ms=600},"
        )
        .unwrap(),
        Some(bead_render::KeyRepeat {
            delay: Some(260),
            interval: Some(95),
            min_interval: Some(62),
            ramp_ms: 600,
        })
    );
    for bad in [
        "key_repeat={delay=2001}",
        "key_repeat={interval=15}",
        "key_repeat={interval=1001}",
        "key_repeat={min_interval=15}",
        "key_repeat={interval=60,min_interval=61}",
        "key_repeat={ramp_ms=5001}",
        "key_repeat={delay=-1}",
        "key_repeat={delay=1.5}",
        "key_repeat={speed=1}",
        "key_repeat=true",
    ] {
        assert!(load("Panel", &format!("{bad},")).is_err(), "{bad}");
    }
    assert!(
        load("Box", "key_repeat={delay=1},").is_err(),
        "root Panel only"
    );
}

/// B0333: `palette_tween` is a root-Panel-only bool; absent keeps every step.
#[test]
fn palette_tween_prop_is_root_panel_and_bool_only() {
    let f = fixture();
    let load = |root: &str, props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require('bead.ui')\nreturn ui.{root}{{id='r',width=50,height=20,{props} ui.Box{{id='k',width=5,height=5}}}}"
            ),
        )
        .unwrap();
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        s.reload().map(|scene| scene.palette_at_rest)
    };
    assert!(!load("Panel", "").unwrap());
    assert!(!load("Panel", "palette_tween=true,").unwrap());
    assert!(load("Panel", "palette_tween=false,").unwrap());
    for bad in ["palette_tween=0", "palette_tween='no'", "palette_tween={}"] {
        assert!(load("Panel", &format!("{bad},")).is_err(), "{bad}");
    }
    assert!(
        load("Box", "palette_tween=false,").is_err(),
        "root Panel only"
    );
}

/// B0329: `scroll_steps` defaults, ranges, the binding error, and the action seeing the step.
#[test]
fn scroll_steps_prop_parses_validates_and_reaches_the_action() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        "return {stores={seen=0},actions={bump=function(s,d) s.seen=d end},computed={}}",
    )
    .unwrap();
    let load = |props: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require('bead.ui')\nreturn ui.Panel{{id='r',width=50,height=50,ui.Box{{id='st',width=50,height=50,{props}}}}}"
            ),
        )
        .unwrap();
        let mut s = f.session();
        s.entry = "ui/main.luau".into();
        s.reload().map(|scene| {
            s.commit(scene);
            s
        })
    };
    let steps = |props: &str| {
        let s = load(props).unwrap();
        s.scroll_step_regions().first().map(|r| r.2)
    };
    assert_eq!(steps("scroll=ui.action('bump')"), None);
    assert_eq!(
        steps("scroll=ui.action('bump'),scroll_steps={}"),
        Some(bead_render::ScrollSteps::default())
    );
    assert_eq!(
        steps("scroll=ui.action('bump'),scroll_steps={min_interval_ms=60,threshold=25}"),
        Some(bead_render::ScrollSteps {
            min_interval_ms: 60,
            threshold: 25.
        })
    );
    for bad in [
        "scroll_steps={min_interval_ms=2001}",
        "scroll_steps={min_interval_ms=-1}",
        "scroll_steps={threshold=0}",
        "scroll_steps={threshold=1001}",
        "scroll_steps={speed=1}",
        "scroll_steps=true",
    ] {
        let props = format!("scroll=ui.action('bump'),{bad}");
        assert!(load(&props).is_err(), "{bad}");
    }
    assert!(load("scroll=ui.bind('seen'),scroll_steps={}").is_err());
    assert!(load("scroll_steps={}").is_err());
    let mut s = load("scroll=ui.action('bump'),scroll_steps={}").unwrap();
    let scene = s.scroll(25., 25., 1., false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(s.stores.get("seen"), Some(&Value::Number(1.)));
}

#[test]
fn font_features_parse_validate_and_reach_text_and_measurement() {
    use crate::layout::font_features;
    assert_eq!(font_features("").unwrap(), vec![]);
    assert_eq!(font_features("tnum").unwrap(), vec![(*b"tnum", 1)]);
    assert_eq!(
        font_features("tnum ss01,liga=0").unwrap(),
        vec![(*b"tnum", 1), (*b"ss01", 1), (*b"liga", 0)]
    );
    for bad in ["tnu", "tnums", "tn\u{e9}m", "tnum=", "tnum=65536", "tnum=x"] {
        assert!(font_features(bad).is_err(), "{bad}");
    }
    let many = (0..17)
        .map(|i| format!("ss{i:02}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(font_features(&many).is_err());
    let f = fixture();
    let build = |props: &str, call: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                "local ui=require('bead.ui'); return ui.Row{{id='row',width=300,height=40,ui.Text{{id='t',text='Hamburgefons 1234',family='IBM Plex Sans',font_size=16,width={call},height=24{props}}}}}"
            ),
        )
        .unwrap();
        let mut session = f.session();
        session.entry = "ui/main.luau".into();
        let fonts =
            vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts/IBMPlexSans.ttf")];
        session.set_font_picker_if_missing(std::sync::Arc::new(move |_| fonts.clone()));
        session.reload()
    };
    let text = |scene: &bead_render::Scene| {
        scene
            .primitives
            .iter()
            .find_map(|primitive| match primitive {
                Primitive::Text { features, rect, .. } => Some((features.clone(), rect.w)),
                _ => None,
            })
    };
    assert_eq!(text(&build("", "100").unwrap()).unwrap().0, vec![]);
    let (features, _) = text(&build(",font_features='sups'", "100").unwrap()).unwrap();
    assert_eq!(features, vec![(*b"sups", 1)]);
    assert!(build(",font_features='bad'", "100").is_err());
    assert!(build(",font_features=3", "100").is_err());
    // Content width and ui.text_width agree at the node's own weight and features.
    let content = |extra: &str| text(&build(extra, "'content'").unwrap()).unwrap().1;
    let measured = |args: &str| {
        text(
            &build(
                "",
                &format!("ui.text_width('Hamburgefons 1234','IBM Plex Sans',16{args})"),
            )
            .unwrap(),
        )
        .unwrap()
        .1
    };
    assert_eq!(content(",font_weight=700"), measured(",700"));
    assert_ne!(measured(",700"), measured(""));
    assert_eq!(content(",font_features='sups'"), measured(",400,'sups'"));
    assert_ne!(measured(",400,'sups'"), measured(",400"));
    assert_eq!(measured(",nil,nil"), measured(""));
}

fn frame_gated_session(
    f: &Fixture,
    view: &str,
    on: bool,
) -> (Session, std::rc::Rc<std::cell::Cell<u32>>) {
    fs::write(
        f.0.join("ui/behavior.luau"),
        "return {stores={target=0,external=0},actions={},computed={}}",
    )
    .unwrap();
    fs::write(f.0.join("ui/main.luau"), view).unwrap();
    write_palette(f);
    let mut s = session(f);
    s.set_frame_interval(std::time::Duration::from_millis(1));
    s.set_projector_frames(on);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = calls.clone();
    s.set_projector(Box::new(move |_| {
        count.set(count.get() + 1);
        Ok(BTreeMap::new())
    }));
    (s, calls)
}

const PULSE: &str = r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=100,height=60,
 ui.Box{id="dot",width=20,height=20,fill=ui.alpha("primary",ui.pulse("p",1,0.2,1))}}"#;

fn empty_updates(s: &mut Session, n: u32) {
    for _ in 0..n {
        std::thread::sleep(std::time::Duration::from_millis(2));
        if let Some(scene) = s.update_model(BTreeMap::new()).unwrap() {
            s.commit(scene);
        }
    }
}

#[test]
fn pulse_stagings_skip_the_projector_when_frames_are_off() {
    let f = fixture();
    let (mut s, calls) = frame_gated_session(&f, PULSE, false);
    empty_updates(&mut s, 5);
    assert_eq!(calls.get(), 1);
    // A model change always projects.
    s.update_model(BTreeMap::from([("external".into(), Value::Number(1.))]))
        .unwrap();
    assert_eq!(calls.get(), 2);
}

#[test]
fn pulse_stagings_project_every_frame_by_default() {
    let f = fixture();
    let (mut s, calls) = frame_gated_session(&f, PULSE, true);
    empty_updates(&mut s, 5);
    assert_eq!(calls.get(), 5);
}

#[test]
fn a_finished_animation_projects_on_its_last_frame() {
    let f = fixture();
    let view = r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=60,
 ui.Box{id="bar",width=ui.animated("w",ui.resolve_for_check(ui.bind("target")),0.05,"linear"),height=20,fill="primary"}}"#;
    let (mut s, calls) = frame_gated_session(&f, view, false);
    let scene = s
        .update(BTreeMap::from([("target".into(), Value::Number(200.))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    let mid = calls.get();
    empty_updates(&mut s, 3);
    assert_eq!(calls.get(), mid, "frames inside the animation skip");
    std::thread::sleep(std::time::Duration::from_millis(60));
    empty_updates(&mut s, 1);
    assert_eq!(calls.get(), mid + 1);
}

fn store(s: &Session, name: &str) -> Value {
    s.stores.get(name).cloned().unwrap()
}

#[test]
fn escape_in_a_text_input_runs_its_on_cancel_and_only_there() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=200,padding=0,
 ui.TextInput{id="edit",text=ui.bind("query"),on_cancel=ui.action("select","cancelled"),width=280,height=40},
 ui.TextInput{id="plain",text=ui.bind("query"),width=280,height=40},
 ui.Button{id="nav",text="Home",on_activate=ui.action("select","a")}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let scene = s.focus_id("panel.edit").unwrap().unwrap();
    s.commit(scene);
    assert_eq!(
        s.cancel_action(),
        Some((
            "panel.edit".into(),
            "select".into(),
            Value::Text("cancelled".into())
        ))
    );
    let scene = s.cancel_focused().unwrap().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "selected"), Value::Text("cancelled".into()));
    // Another input or a button has no on_cancel: Escape goes on to the host.
    for id in ["panel.plain", "panel.nav"] {
        let scene = s.focus_id(id).unwrap().unwrap();
        s.commit(scene);
        assert!(s.cancel_action().is_none(), "{id}");
        assert!(s.cancel_focused().unwrap().is_none(), "{id}");
    }
    // The property belongs to text inputs.
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
return ui.Panel{id="panel",width=300,height=200,
 ui.Button{id="nav",text="Home",on_cancel=ui.action("select","a")}}"#,
    )
    .unwrap();
    let error = s.reload().err().unwrap().message;
    assert!(error.contains("on_cancel needs a TextInput"), "{error}");
}

#[test]
fn autofocus_takes_the_focus_when_an_input_mounts_never_from_a_focused_input() {
    let f = fixture();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={open=false,a="",b=""},actions={toggle=function(s) s.open=not s.open end},computed={}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui")
local open=ui.resolve_for_check(ui.bind("open"))
return ui.Panel{id="panel",width=300,height=200,padding=0,
 ui.Button{id="open",text="Open",width=80,height=40,on_activate=ui.action("toggle")},
 ui.TextInput{id="other",text=ui.bind("b"),width=280,height=40},
 open and ui.TextInput{id="field",text=ui.bind("a"),autofocus=true,width=280,height=40} or nil}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let (x, y) = node_center(&s, "panel.open");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "bead.focused"), Value::Text("panel.field".into()));
    // Mount only: a later rebuild leaves the focus where the user put it.
    let scene = s.focus_id("panel.open").unwrap().unwrap();
    s.commit(scene);
    let scene = s
        .update(BTreeMap::from([("a".into(), Value::Text("x".into()))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "bead.focused"), Value::Text("panel.open".into()));
    // Unmount, then mount it while another input has the focus: that input keeps it.
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert!(!s.current_nodes.iter().any(|n| n.id == "panel.field"));
    let scene = s.focus_id("panel.other").unwrap().unwrap();
    s.commit(scene);
    let scene = s
        .update(BTreeMap::from([("open".into(), Value::Bool(true))]))
        .unwrap()
        .unwrap();
    s.commit(scene);
    assert!(s.current_nodes.iter().any(|n| n.id == "panel.field"));
    assert_eq!(store(&s, "bead.focused"), Value::Text("panel.other".into()));
}

/// D2 (B0488): a click on a masked kit.PasswordField in a kit.SecretRow focused it and ran its Enter
/// action (Join); a host that routes that action never focused the field, so typing went nowhere.
#[test]
fn secret_row_field_takes_focus_on_click_and_typed_text_without_joining() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={["form.secret"]="",shown=false,joined=0,last=""},
 actions={join=function(s) s.joined=s.joined+1 end,cancel=function(s) s.last="cancel" end,reveal=function(s) s.shown=not s.shown end},computed={}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui") local kit=require("bead.kit")
return ui.Column{id="root",width=720,height=200,
 kit.SecretRow{id="secret",label="Password",field=ui.bind("form.secret"),revealed=ui.bind("shown"),on_toggle=ui.action("reveal"),
  on_join=ui.action("join"),on_cancel=ui.action("cancel"),join_label="Join",cancel_label="Cancel",hint="At least 8 characters"}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let field = "root.secret.row.password.field";
    assert_eq!(
        store(&s, "bead.focused"),
        Value::Text(field.into()),
        "focused on mount"
    );
    let scene = s.focus_id("root.secret.row.join").unwrap().unwrap();
    s.commit(scene);
    let (x, y) = node_center(&s, field);
    assert!(s.press_action_at(x, y).is_none(), "a press is no Join");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    if let Some(scene) = s.release().unwrap() {
        s.commit(scene);
    }
    assert_eq!(store(&s, "bead.focused"), Value::Text(field.into()));
    assert_eq!(store(&s, "joined"), Value::Number(0.));
    let scene = s.key("hunter22", false).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "form.secret"), Value::Text("hunter22".into()));
    assert!(texts(&s).iter().any(|t| t == "••••••••"));
    assert!(texts(&s).iter().any(|t| t == "At least 8 characters"));
    // Focused, the outlined field draws its own border 2 px in primary.
    let bounds = rect(&s.current_nodes.iter().find(|n| n.id == field).unwrap().draw);
    let mut scene = s.current.clone();
    s.decorate_inputs(&mut scene).unwrap();
    assert!(scene.primitives.iter().any(|p| matches!(p,
        Primitive::Rounded { rect, border: Some((color, width)), .. }
            if *rect == bounds && *width == 2. && *color == [0x90, 0xc0, 0xf0, 255])));
    // Enter joins; Escape cancels.
    let scene = s.activate_focused().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "joined"), Value::Number(1.));
    let scene = s.cancel_focused().unwrap().unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "last"), Value::Text("cancel".into()));
}

/// B0490: kit.TableEditor lays out 40 px rows of index, short and long fields, sends "<row>:<column>",
/// edits one cell in place and goes quiet when disabled.
#[test]
fn table_editor_rows_click_edit_in_place_and_disabled() {
    let f = fixture();
    write_palette(&f);
    let write = |editing: &str, enabled: &str| {
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                r#"local ui=require("bead.ui") local kit=require("bead.kit")
return ui.Column{{id="root",width=400,height=200,
 kit.TableEditor{{id="table",label="Workspace",field=ui.bind("query"),editing={editing},enabled={enabled},
  rows={{{{index="1",short="home",long="Home"}},{{index="2",short="",long=""}}}},
  on_edit="select",on_save=ui.action("select","saved"),on_cancel=ui.action("select","cancelled")}}}}"#
            ),
        )
        .unwrap();
    };
    let geometry = |s: &Session, id: &str| {
        let node = s.current_nodes.iter().find(|n| n.id.ends_with(id)).unwrap();
        rect(&node.draw)
    };
    write("nil", "true");
    let mut s = session(&f);
    let (short1, long1, short2) = (
        geometry(&s, "row-1.short"),
        geometry(&s, "row-1.long"),
        geometry(&s, "row-2.short"),
    );
    assert_eq!((short1.w, short1.h, long1.h), (64., 34., 34.));
    assert_eq!(short2.y - short1.y, 40., "rows are 40 px apart");
    assert_eq!(long1.x - short1.x, 64. + 10., "10 px between cells");
    assert!(long1.w > 64.);
    assert!(texts(&s).iter().any(|t| t == "—") && texts(&s).iter().any(|t| t == "Name"));
    let (x, y) = node_center(&s, "row-2.short");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "selected"), Value::Text("2:short".into()));
    let (x, y) = node_center(&s, "row-1.long");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "selected"), Value::Text("1:long".into()));
    // The edited cell is an autofocused input with Escape, in the same box; the others stay buttons.
    write(r#"{row=2,column="long"}"#, "true");
    let scene = s.reload().unwrap();
    s.commit(scene);
    let edited = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("row-2.long"))
        .unwrap();
    assert!(edited.input.is_some() && edited.autofocus && edited.on_cancel.is_some());
    assert_eq!(rect(&edited.draw).h, 34.);
    let short = s
        .current_nodes
        .iter()
        .find(|n| n.id.ends_with("row-2.short"))
        .unwrap();
    assert!(short.input.is_none());
    // Disabled: no cell is an interactive node.
    write("nil", "false");
    let scene = s.reload().unwrap();
    s.commit(scene);
    for id in ["row-1.short", "row-1.long", "row-2.short", "row-2.long"] {
        assert!(!s.current_nodes.iter().any(|n| n.id.ends_with(id)), "{id}");
    }
}

fn fillet_scene(props: &str) -> Result<bead_render::Scene, Diagnostic> {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        format!(
            "local ui=require('bead.ui')\nreturn ui.Box{{id='root',width=200,height=140,ui.Box{{id='bar',position='absolute',left=0,top=0,width=200,height=40,fill='surface'}},ui.Box{{id='j',position='absolute',left=50,top=40,width=100,height=60,radius=8,fill='surface',{props}}}}}"
        ),
    )
    .unwrap();
    let mut session = f.session();
    session.entry = "ui/main.luau".into();
    session.reload()
}

#[test]
fn a_joined_box_emits_two_concave_fillets_outside_its_corners_on_every_edge() {
    // The box is (50,40,100,60); each fillet is a 12 px square against the joined edge, starting at the box's corner.
    for (edge, expected) in [
        ("top", [(38., 40.), (150., 40.)]),
        ("bottom", [(38., 88.), (150., 88.)]),
        ("left", [(50., 28.), (50., 100.)]),
        ("right", [(138., 28.), (138., 100.)]),
    ] {
        let scene = fillet_scene(&format!("join_edge='{edge}',fillet=12")).unwrap();
        let fill = scene
            .primitives
            .iter()
            .find_map(|p| match p {
                Primitive::Rounded { rect, fill, .. } if (100. ..=112.).contains(&rect.w) => {
                    Some(*fill)
                }
                _ => None,
            })
            .unwrap();
        let fillets: Vec<_> = scene
            .primitives
            .iter()
            .filter_map(|p| match p {
                Primitive::Polyline {
                    rect,
                    points,
                    closed: true,
                    fill: Some(f),
                    ..
                } => Some((*rect, points, *f)),
                _ => None,
            })
            .collect();
        assert_eq!(fillets.len(), 2, "{edge}");
        for ((rect, points, f), (x, y)) in fillets.iter().zip(expected) {
            assert_eq!((rect.x, rect.y, rect.w, rect.h), (x, y, 12., 12.), "{edge}");
            assert_eq!(*f, fill, "{edge}: the box's own fill");
            // The shape starts at the box's corner; its arc runs between the square's two free corners.
            let corner = [(50., 40.), (150., 40.), (50., 100.), (150., 100.)];
            let at = |p: &[f32; 2]| (rect.x + p[0] * 12., rect.y + p[1] * 12.);
            assert!(
                corner.contains(&at(&points[0])),
                "{edge}: {:?}",
                at(&points[0])
            );
            let (first, last) = (at(&points[1]), at(points.last().unwrap()));
            assert!(
                (first.0 - last.0).abs() + (first.1 - last.1).abs() > 11.9,
                "{edge}: the arc spans the square"
            );
        }
        // The fillets cast no shadow.
        assert!(
            !scene
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Shadow { .. })),
            "{edge}"
        );
    }
}

#[test]
fn fillet_needs_a_join_edge_and_a_sane_radius() {
    for (props, message) in [
        ("fillet=12", "fillet needs 0..256 and a join_edge"),
        (
            "join_edge='top',fillet=-1",
            "fillet needs 0..256 and a join_edge",
        ),
        (
            "join_edge='top',fillet=300",
            "fillet needs 0..256 and a join_edge",
        ),
    ] {
        let error = fillet_scene(props).err().unwrap();
        assert!(
            error.message.contains(message),
            "{props}: {}",
            error.message
        );
        assert_eq!(error.line, 2, "{props}");
    }
    assert!(fillet_scene("join_edge='top',fillet=0").is_ok());
}

#[test]
fn a_bar_and_a_joined_filleted_box_paint_one_continuous_shape() {
    use bead_render::Renderer;
    let mut scene = fillet_scene("join_edge='top',fillet=12").unwrap();
    scene.offset = (0., 0.); // not the presenter's shadow margin
    let fill = scene
        .primitives
        .iter()
        .find_map(|p| match p {
            Primitive::Rounded { fill, .. } => Some(*fill),
            _ => None,
        })
        .unwrap();
    for scale in [1., 1.5] {
        let (width, height) = ((200. * scale) as u32, (140. * scale) as u32);
        let mut pixels = vec![0; (width * height * 4) as usize];
        let mut renderer = bead_render::CpuRenderer::default();
        renderer.prepare(&scene, scale).unwrap();
        renderer
            .render(
                &scene,
                bead_render::ShmTarget {
                    bytes: &mut pixels,
                    width,
                    height,
                    scale,
                    format: bead_render::PixelFormat::Rgba,
                },
                bead_render::Damage::full(width, height),
            )
            .unwrap();
        let px = |x: f32, y: f32| {
            let i = (((y * scale) as u32 * width + (x * scale) as u32) * 4) as usize;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };
        // Across the bar's bottom edge and over both fillets and the box (clear of the arcs), and down the seams
        // between a fillet and the box: every pixel inside the shape is the one fill, none translucent or dark.
        for y in [38.5, 39.5, 40.5] {
            for x in (45..155).map(|x| x as f32 + 0.5) {
                assert_eq!(px(x, y), fill, "scale {scale}: ({x}, {y})");
            }
        }
        for y in [41.5, 43.5, 45.5] {
            assert_eq!(px(49.5, y), fill, "scale {scale}: left seam at y {y}");
            assert_eq!(px(150.5, y), fill, "scale {scale}: right seam at y {y}");
        }
        // The concave corner is open: just outside the arc, below the bar, nothing is drawn.
        assert_eq!(px(38.5, 51.5)[3], 0, "scale {scale}");
    }
}

/// B0541: a child table with holes costs its children, not its largest key (`[1e9]` used to loop
/// to it, past the markup budget), and keeps them in key order.
#[test]
fn a_sparse_child_table_keeps_key_order_at_any_key() {
    let f = fixture();
    fs::write(
        f.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nreturn ui.Column{id='page',width=100,height=100,[1e9]=ui.Text{id='z',text='ZZ',height=20},[5]=ui.Text{id='y',text='YY',height=20},[2]=ui.Text{id='x',text='XX',height=20}}",
    )
    .unwrap();
    assert_eq!(texts(&session(&f)), ["XX", "YY", "ZZ"]);
}

/// B0541: a nil in a child list skips that child, not the rest: `{A, nil, C}` draws C, as do
/// `kit.ConfirmButton` without a glyph (its first child is nil) and `kit.FormRow` past a nil.
#[test]
fn a_nil_child_is_skipped_and_later_children_stay() {
    let f = fixture();
    write_palette(&f);
    fs::write(f.0.join("ui/main.luau"), r#"local ui=require("bead.ui");local kit=require("bead.kit")
return ui.Column{id="page",width=400,height=300,
 ui.Text{id="a",text="A",height=20},nil,ui.Text{id="c",text="CCC",height=20},
 kit.ConfirmButton{id="confirm",width=150,height=36,label="Clear",on_activate=ui.action("select","a"),on_confirm=ui.action("select","b")},
 kit.FormRow{id="row",label="Row",nil,ui.Text{id="tail",text="TAIL",width=40,height=20}}}"#).unwrap();
    let s = session(&f);
    let drawn = texts(&s);
    for text in ["A", "CCC", "Clear", "TAIL"] {
        assert!(
            drawn.iter().any(|t| t == text),
            "{text} missing from {drawn:?}"
        );
    }
}

/// B0541: `kit.DeviceRow`'s disabled meter counts from `min`, and is empty (not NaN) when `max == min`.
#[test]
fn device_row_meter_counts_from_min() {
    let f = fixture();
    write_palette(&f);
    for (value, min, max, width) in [(60, 50, 100, 64.), (50, 50, 50, 0.)] {
        fs::write(f.0.join("ui/main.luau"), format!(r#"local ui=require("bead.ui");local kit=require("bead.kit")
return ui.Column{{id="page",width=500,height=200,
 kit.DeviceRow{{id="d",title="Speaker",slider={{value={value},min={min},max={max},text="",enabled=false}}}}}}"#)).unwrap();
        let s = session(&f);
        // The meter's 320 px track and its level are the 8 px high boxes.
        let bars: Vec<f32> = s
            .current
            .primitives
            .iter()
            .filter_map(|p| match p {
                Primitive::Rounded { rect, .. } if (rect.h - 8.).abs() < 0.01 => Some(rect.w),
                _ => None,
            })
            .collect();
        let level = |w: &f32| (w - width).abs() < 0.5;
        assert!(
            bars.contains(&320.)
                && bars.iter().all(|w| *w == 320. || level(w))
                && (width == 0. || bars.iter().any(level)),
            "{value} in {min}..{max}: {bars:?}"
        );
    }
}

/// B0541: a content-sized Text adds `padding_left`/`padding_right` in place of `padding` on that
/// side, as layout does; a failed `pcall(require, m)` reports its own error again, not a cycle.
#[test]
fn content_width_side_padding_and_a_failed_require_retry() {
    let f = fixture();
    fs::write(f.0.join("ui/bad.luau"), "error('boom')").unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nlocal function bad() local m=require('./bad') return m end\npcall(bad)\nlocal again=tostring(select(2,pcall(bad)))\nassert(string.find(again,'boom') and not string.find(again,'cycle'),again)\nreturn ui.Row{id='row',width=400,height=40,ui.Text{id='a',text='Hi',width='content',padding=3,padding_left=10,height=24},ui.Text{id='b',text='Hi',width=ui.text_width('Hi',ui.default_font_family,16)+13,padding=3,padding_left=10,height=24}}",
    )
    .unwrap();
    let s = session(&f);
    let widths: Vec<f32> = s
        .current
        .primitives
        .iter()
        .filter_map(|p| match p {
            Primitive::Text { text, rect, .. } if text == "Hi" => Some(rect.w),
            _ => None,
        })
        .collect();
    assert!(
        widths.len() == 2 && (widths[0] - widths[1]).abs() < 1.01,
        "content vs measured: {widths:?}"
    );
}

/// B0541: `kit.Panel` without an `edge` opens from the top, like `ui.Panel` and its own check.
#[test]
fn kit_panel_defaults_to_the_top_edge() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local kit=require("bead.kit") return kit.Panel{id="p",width=200,height=100}"#,
    )
    .unwrap();
    let s = session(&f);
    assert_eq!(
        s.current.motion.as_ref().unwrap().edge,
        bead_core::Edge::Top
    );
}

#[test]
fn a_view_cannot_declare_the_reserved_reveal_store() {
    // B0572: `bead.reveal` is Bead's own, like `bead.focused`.
    let f = markup_fixture(r#"ui.Panel{id="view"}"#);
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={["bead.reveal"]=""},actions={},computed={}}"#,
    )
    .unwrap();
    let mut s = f.session();
    s.entry = "ui/main.luau".into();
    let Err(error) = s.reload() else {
        panic!("a view declared bead.reveal");
    };
    assert!(
        error.message.contains("bead.reveal is reserved"),
        "{}",
        error.message
    );
}

#[test]
fn an_action_may_write_bead_reveal_and_it_scrolls_like_a_host_write() {
    // B0572: `row` sits at 230..260 of a 90 px viewport; the button is outside the Scroll.
    let f = markup_fixture(
        r#"ui.Panel{id="view",width=220,height=150,
 ui.Button{id="go",text="g",width=100,height=30,shrink=0,on_activate=ui.action("select","a")},
 ui.Scroll{id="list",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Column{width=200,shrink=0,
   ui.Box{id="pad",width=180,height=230,shrink=0},
   ui.Box{id="row",width=180,height=30,shrink=0},
   ui.Box{id="tail",width=180,height=100,shrink=0}}}}"#,
    );
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={query="ab",scroll=0,inner=0,selected=""},actions={select=function(s) s["bead.reveal"]="view.list.row" end},computed={}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    let scene = s.focus_id("view.go").unwrap().unwrap();
    s.commit(scene);
    let scene = s.activate_focused().unwrap().unwrap();
    s.commit(scene);
    ease_for(&mut s, 1.);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(170.)));
    assert_eq!(
        s.stores.get("bead.reveal"),
        Some(&Value::Text(String::new()))
    );
}

#[test]
fn a_host_focus_with_a_page_switch_shows_the_input_of_the_new_page() {
    // B0572: `field` exists only in the frame the write itself builds; it lands at 200..240.
    let f = markup_fixture(
        r#"ui.Panel{id="view",width=220,height=150,
 ui.Scroll{id="list",width=200,height=90,scroll=ui.bind("scroll"),
  ui.Column{width=200,shrink=0,
   ui.Box{id="pad",width=180,height=200,shrink=0},
   ui.resolve_for_check(ui.bind("selected"))=="b" and ui.TextInput{id="field",text=ui.bind("query"),width=180,height=40,shrink=0} or nil,
   ui.Box{id="tail",width=180,height=100,shrink=0}}}}"#,
    );
    let mut s = session(&f);
    let write = BTreeMap::from([
        ("selected".into(), Value::Text("b".into())),
        ("bead.focused".into(), Value::Text("view.list.field".into())),
    ]);
    let scene = s.update_model(write).unwrap().unwrap();
    s.commit(scene);
    ease_for(&mut s, 1.);
    assert_eq!(s.stores.get("scroll"), Some(&Value::Number(150.)));
}

/// B0591: with a numeric `width`, `kit.FormRow` wraps a long description at what its control leaves and
/// grows by the extra lines; a short one keeps the 56 px row.
#[test]
fn form_row_wraps_a_long_description_and_grows() {
    let f = fixture();
    write_palette(&f);
    let long =
        "A long help text that needs several lines to be read in full by whoever opens this page.";
    fs::write(f.0.join("ui/main.luau"), format!(r#"local ui=require("bead.ui");local kit=require("bead.kit")
return ui.Column{{id="page",width=400,height=400,gap=0,
 kit.FormRow{{id="short",width=400,label="Short",description="Brief",ui.Box{{id="c1",width=60,height=24}}}},
 ui.Text{{id="s",text="S",width=40,height=20}},
 kit.FormRow{{id="long",width=400,label="Long",description="{long}",ui.Box{{id="c2",width=60,height=24}}}},
 ui.Text{{id="l",text="L",width=40,height=20}}}}"#)).unwrap();
    let s = session(&f);
    let rect = |name: &str| {
        s.current
            .primitives
            .iter()
            .find_map(|p| match p {
                Primitive::Text { text, rect, .. } if text == name => Some(*rect),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{name} not drawn"))
    };
    let (short, long_description) = (rect("S").y, rect(long));
    let long_row = rect("L").y - short - 20.;
    assert!((short - 56.).abs() < 0.01, "short row {short}");
    assert!(
        long_description.h >= 32.,
        "description {long_description:?}"
    );
    assert!(long_row > 56.5, "long row {long_row}");
}

/// B0591b: lays out `rows` (kit rows and marker Texts) with a calibrated two-word description `d`, each word
/// 170 px wide at the caption size, 40/3 px (about 345 px with the space; the pitch assumes a 10 px caption token); returns a text's `(x, y, w, h)` by its first letters.
fn form_rects(rows: &str) -> impl Fn(&str) -> (f32, f32, f32, f32) {
    let texts = form_texts(rows);
    move |name: &str| texts(name).1
}

/// `form_rects`, with the drawn text too: `(text, (x, y, w, h))`.
fn form_texts(rows: &str) -> impl Fn(&str) -> (String, (f32, f32, f32, f32)) + use<> {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        format!(
            r#"local ui=require("bead.ui");local kit=require("bead.kit")
local w="m";while ui.text_width(w,ui.default_font_family,kit.tokens.text.caption*4/3)<170 do w..="m" end
local d=w.." "..w
return ui.Column{{id="page",width=400,height=600,gap=0,{rows}}}"#
        ),
    )
    .unwrap();
    let s = session(&f);
    move |name: &str| {
        let _keep = &f;
        s.current
            .primitives
            .iter()
            .find_map(|p| match p {
                Primitive::Text { text, rect, .. } if text.starts_with(name) => {
                    Some((text.clone(), (rect.x, rect.y, rect.w, rect.h)))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{name} not drawn"))
    }
}

/// B0591b G1: the control's width (a node's `props.width`) comes off the room, so the 343 px description wraps
/// beside a 60 px control in 400 px, and the row grows by the extra line.
#[test]
fn form_row_room_subtracts_the_control_width() {
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Long",description=d,ui.Box{id="c",width=60,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20}"#,
    );
    let description = rect("mmm");
    assert!(description.2 <= 400. - 16. - 12. - 60., "{description:?}");
    assert!(description.3 >= 32., "two lines in {description:?}");
    assert!(rect("MARK").1 > 56. + 15., "row grew to {}", rect("MARK").1);
}

/// B0591e: the labels column is the row's inner width less each control and its gap (400-16-120-12 = 252), so a
/// description within 0.98 of that column but over 0.98 of the old, 12 px short room stays one line.
#[test]
fn form_row_room_is_the_labels_column() {
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Lbl",description=(function()
 local fs=kit.tokens.text.caption*4/3;local s=""
 while ui.text_width(s.."m",ui.default_font_family,fs)<=246 do s..="m" end
 while ui.text_width(s.."i",ui.default_font_family,fs)<=246 do s..="i" end
 assert(ui.text_width(s,ui.default_font_family,fs)>0.98*240+0.5,"window")
 return s end)(),ui.Box{id="c",width=120,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20}"#,
    );
    let label = rect("Lbl");
    assert!((label.2 - 252.).abs() < 0.01, "labels column {label:?}");
    let description = rect("mmm");
    assert!(
        (description.3 - 16.).abs() < 0.01,
        "one line {description:?}"
    );
    let row = rect("MARK").1;
    assert!((row - 56.).abs() < 0.01, "row {row}");
}

/// B0591b G2: a wrapped description is `lines * size * 1.4` tall, as the renderer lays the lines, and the row
/// and a HelpText grow by it; a one-line description keeps 16 px.
#[test]
fn wrapped_description_height_follows_the_line_pitch() {
    let pitch = 40. / 3. * 1.4;
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Long",description=d,ui.Box{id="c",width=60,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20},
 kit.HelpText{id="h",width=300,text=d},
 ui.Text{id="n",text="NEXT",width=40,height=20}"#,
    );
    let description = rect("mmm");
    assert!(2. * pitch <= description.3 + 0.5, "{description:?}");
    let row = rect("MARK").1;
    assert!((row - (56. + 2. * pitch - 16.)).abs() < 1., "row {row}");
    let help = rect("NEXT").1 - row - 20.;
    assert!((help - (2. * pitch + 4.)).abs() < 1., "help {help}");
}

/// B0591f: two wrapped lines are 37.33 px; layout rounds a box to the nearest pixel (37), so the kit rounds UP itself:
/// the description box is 38 and the row 56 + 38 - 16.
#[test]
fn wrapped_description_height_rounds_up() {
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Long",description=d,ui.Box{id="c",width=60,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20}"#,
    );
    let description = rect("mmm");
    assert!((description.3 - 38.).abs() < 0.01, "box {description:?}");
    let row = rect("MARK").1;
    assert!((row - (56. + 38. - 16.)).abs() < 0.01, "row {row}");
}

/// B0591b G3: ChoiceRow forwards `width`, and its Row of buttons counts as its children's widths plus gaps.
#[test]
fn choice_row_forwards_width_and_counts_its_buttons() {
    let rect = form_rects(
        r#"kit.ChoiceRow{id="r",width=400,label="Pick",description=d,on_change="x",options={id="a",label="Aaa"},{id="b",label="Bbb"}},
 ui.Text{id="m",text="MARK",width=40,height=20}"#,
    );
    assert!(rect("MARK").1 > 56. + 15., "row {}", rect("MARK").1);
    assert!(rect("mmm").3 >= 32., "{:?}", rect("mmm"));
}

/// B0591b G4: under 128 px of room the description goes under the controls at the row's inner width and the
/// row grows by its lines; without `width` the row stays one line of 56.
#[test]
fn form_row_stacks_a_description_when_the_room_is_narrow() {
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Long",description=d,ui.Box{id="c",width=300,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20},
 kit.FormRow{id="p",label="Plain",description=d,ui.Box{id="c2",width=60,height=24}},
 ui.Text{id="n",text="NEXT",width=40,height=20}"#,
    );
    let description = rect("mmm");
    assert!(description.1 >= 56., "under the controls: {description:?}");
    assert!(description.2 >= 340., "at the inner width: {description:?}");
    let row = rect("MARK").1;
    assert!((row - 72.).abs() < 0.01, "row {row}");
    assert!(
        (rect("NEXT").1 - row - 20. - 56.).abs() < 0.01,
        "no width stays 56"
    );
}

/// B0591c G6: a SelectRow's `width` is the field's, so a 256 px field leaves its label room; `row_width` is the row's.
#[test]
fn select_row_width_is_the_field_and_row_width_is_the_row() {
    let select = |extra: &str| {
        format!(
            r#"kit.SelectRow{{id="r",label="Pick",description=d,text="One",on_toggle=ui.action("select","r"),on_change="select",options={{{{id="a",label="One"}}}},{extra}}},
 ui.Text{{id="m",text="MARK",width=40,height=20}}"#
        )
    };
    let field = |rect: &dyn Fn(&str) -> (f32, f32, f32, f32)| {
        let (value, indicator) = (rect("One"), rect("expand_more"));
        (indicator.0 + indicator.2 + 8.) - (value.0 - 12.)
    };
    let source = select("width=256");
    let rect = form_rects(&source);
    assert!((field(&rect) - 256.).abs() < 1., "field {}", field(&rect));
    assert!(rect("Pick").2 >= 100., "label {:?}", rect("Pick"));
    assert!(
        (rect("MARK").1 - 56.).abs() < 1.,
        "no stack: {}",
        rect("MARK").1
    );
    let source = select("width=160,row_width=400");
    let rect = form_rects(&source);
    assert!((field(&rect) - 160.).abs() < 1., "field {}", field(&rect));
    assert!(rect("Pick").2 >= 200., "label {:?}", rect("Pick"));
    assert!(
        rect("MARK").1 > 56. + 15.,
        "wrapped beside: {}",
        rect("MARK").1
    );
}

/// B0591c G8: a narrow row without a description keeps its 56 px; no blank band under it.
#[test]
fn narrow_form_row_without_a_description_stays_56() {
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Long",description="",ui.Box{id="c",width=300,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20}"#,
    );
    assert!((rect("MARK").1 - 56.).abs() < 1., "row {}", rect("MARK").1);
}

/// B0591c G7: stacked, the controls row keeps its 56 px and the description sits directly under it.
#[test]
fn stacked_form_row_keeps_its_controls_row_56_tall() {
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Long",description=d,ui.Box{id="c",width=300,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20}"#,
    );
    assert!(
        (rect("mmm").1 - 56.).abs() < 1.,
        "description {:?}",
        rect("mmm")
    );
    assert!(
        (rect("Long").1 - 18.).abs() < 1.,
        "label {:?}",
        rect("Long")
    );
}

/// B0591d T1: a single word wider than the room is one line to a greedy count but spreads over lines as
/// painted; the description's height follows the painter's count and the row grows to hold it.
#[test]
fn form_row_counts_an_overlong_word_as_painted() {
    let pitch = 40. / 3. * 1.4;
    let rect = form_rects(
        r#"kit.FormRow{id="r",width=400,label="Long",description=w..w..w,ui.Box{id="c",width=60,height=24}},
 ui.Text{id="m",text="MARK",width=40,height=20}"#,
    );
    let description = rect("mmm");
    // The word is about 510 px in a room of at most 312: one greedy line (16 px high) but two as painted.
    assert!(description.2 <= 312., "room {description:?}");
    assert!(description.3 >= 2. * pitch - 0.5, "height {description:?}");
    let row = rect("MARK").1;
    assert!(row >= 56. + 2. * pitch - 16. - 0.5, "row {row}");
}

/// B0591d T2: `ui.text_lines` counts one line for short text in a wide room and rejects a bad size; a FormRow of width 10 still builds.
#[test]
fn text_lines_counts_lines_and_validates() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui");local kit=require("bead.kit")
local n=ui.text_lines("Hi",ui.default_font_family,16,400)
assert(n==1,n)
local ok,e=pcall(ui.text_lines,"Hi",ui.default_font_family,0,400)
assert(not ok and string.find(tostring(e),"invalid text measurement"),tostring(e))
return ui.Column{id="root",width=40,height=100,kit.FormRow{id="tiny",width=10,label="L",description="Some words",ui.Box{id="c",width=60,height=24}}}"#,
    )
    .unwrap();
    session(&f);
}

/// B0617: a label wider than the labels column (400-16-222-12 = 150 px) ends in "…" on one line, the row keeps
/// its 56 px (the marker below it sits at 56), and the shortened text fits the 0.98 margin.
#[test]
fn form_row_label_ends_in_an_ellipsis_when_it_does_not_fit() {
    let text = form_texts(
        r#"(function()
 local fs=kit.tokens.text.body*4/3;local l="Chrome, Brave & Chromium Browser"
 assert(ui.text_width(l,ui.default_font_family,fs)>150,"wide")
 local r=kit.FormRow{id="r",width=400,label=l,ui.Box{id="c",width=222,height=24}}
 local t=r.children[1].children[1].props.text
 return r,ui.Text{id="m",text="fit:"..tostring(ui.text_width(t,ui.default_font_family,fs)<=0.98*150),width=60,height=20} end)()"#,
    );
    let (label, rect) = text("Chrome");
    assert!(label.ends_with('…'), "label {label:?}");
    assert!((rect.3 - 20.).abs() < 0.01, "one line {rect:?}");
    let (fit, mark) = text("fit:");
    assert_eq!(fit, "fit:true");
    assert!((mark.1 - 56.).abs() < 0.01, "row {}", mark.1);
}

/// B0617: a label that fits is untouched, and a row with no `width` leaves even a long one as it is.
#[test]
fn form_row_label_is_unchanged_when_it_fits_or_the_room_is_unknown() {
    let long = "Chrome, Brave & Chromium Browser";
    let text = form_texts(&format!(
        r#"kit.FormRow{{id="a",width=400,label="Chrome",ui.Box{{id="c",width=222,height=24}}}},
 kit.FormRow{{id="b",label="{long}",ui.Box{{id="c2",width=222,height=24}}}}"#
    ));
    assert_eq!(text("Chrome").0, "Chrome");
    assert_eq!(text("Chrome, ").0, long);
}

/// B0627, B0627b: a FormRow with no label and no description has no labels column, and its controls stay at the end,
/// where the column put them: a 40 px control at 400-8-40 = 352, a SelectRow's 256 px field at 136 (its value 12 px
/// in). A control as wide as the inner row (384) starts at the inner left (8), not one gap (12) after it. With a label
/// the row lays out as before (label at 8, its control at 352, the next row at 56).
#[test]
fn bare_form_row_keeps_its_controls_at_the_end_and_a_full_width_one_at_the_inner_left() {
    let rect = form_rects(
        r#"kit.FormRow{id="a",width=400,label="",ui.Text{id="c",text="CTRLA",width=40,height=20}},
 kit.FormRow{id="b",width=400,label="Name",ui.Text{id="c",text="CTRLB",width=40,height=20}},
 kit.FormRow{id="f",width=400,label="",ui.Text{id="c",text="CTRLF",width=384,height=20}},
 kit.SelectRow{id="s",row_width=400,label="",text="One",on_toggle=ui.action("select","s"),on_change="select",options={{id="a",label="One"}}}"#,
    );
    let mut wrong = Vec::new();
    let expected = [
        ("CTRLA", 352.),
        ("CTRLF", 8.),
        ("One", 148.),
        ("Name", 8.),
        ("CTRLB", 352.),
    ];
    for (name, x) in expected {
        if (rect(name).0 - x).abs() > 0.01 {
            wrong.push(format!("{name} at {}, not {x}", rect(name).0));
        }
    }
    if (rect("CTRLB").1 - rect("CTRLA").1 - 56.).abs() > 0.01 {
        wrong.push(format!("row {}", rect("CTRLB").1 - rect("CTRLA").1));
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// B0627b: a ChoiceRow with no label or description puts its buttons where one labelled "X" does, right-aligned at
/// the inner right edge (400 - 8 = 392), as before B0627.
#[test]
fn bare_choice_row_puts_its_buttons_where_a_labelled_one_does() {
    let f = fixture();
    write_palette(&f);
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui");local kit=require("bead.kit")
local options={{id="a",label="Undo"},{id="b",label="Redo"}}
return ui.Column{id="page",width=400,height=200,gap=0,
 kit.ChoiceRow{id="bare",width=400,label="",description="",on_change="select",options=options},
 kit.ChoiceRow{id="named",width=400,label="X",description="",on_change="select",options=options}}"#,
    )
    .unwrap();
    let s = session(&f);
    let rect = |id: &str| {
        let node = s.current_nodes.iter().find(|node| node.id.ends_with(id));
        match node.map(|node| &node.draw) {
            Some(Primitive::Rounded { rect, .. }) => *rect,
            _ => panic!("no button {id}"),
        }
    };
    let mut wrong = Vec::new();
    for button in ["option-1", "option-2"] {
        let bare = rect(&format!("bare.options.{button}")).x;
        let named = rect(&format!("named.options.{button}")).x;
        if (bare - named).abs() > 0.01 {
            wrong.push(format!("bare {button} at {bare}, labelled at {named}"));
        }
    }
    let last = rect("named.options.option-2");
    let end = last.x + last.w;
    if (end - 392.).abs() > 0.01 {
        wrong.push(format!("the labelled row's buttons end at {end}"));
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// B0627: chips wrap by width as well as by count. Chips of 62/72/82/92 px (326 px with gaps) at ChipsRow width 310
/// (inner 294) are 3 + 1, at 214 are 2 + 2, at 400 or without a width 4; `per_row` stays the cap; the row's height
/// follows the line count (38 per line) and no chip passes the inner width.
#[test]
fn chips_row_wraps_by_width_and_counts_the_same_lines() {
    let chips = |extra: &str| {
        let source = format!(
            r#"kit.ChipsRow{{id="c",{extra}on_change="select",items={{{{id="t",label="Top",width=62}},{{id="l",label="Left",width=72}},{{id="r",label="Right",width=82}},{{id="b",label="Bottom",width=92}}}}}},
 ui.Text{{id="m",text="MARK",width=40,height=20}}"#
        );
        let rect = form_rects(&source);
        let mut ys: Vec<f32> = ["Top", "Left", "Right", "Bottom"]
            .map(|n| rect(n).1)
            .to_vec();
        ys.dedup_by(|a, b| (*a - *b).abs() < 1.);
        let right = ["Top", "Left", "Right", "Bottom"].map(|n| rect(n).0 + rect(n).2);
        let split = ["Left", "Right", "Bottom"].map(|n| (rect(n).1 - rect("Top").1).abs() > 1.);
        (
            ys.len(),
            rect("MARK").1,
            right.into_iter().fold(0., f32::max),
            split,
        )
    };
    let (n400, h400, ..) = chips("width=400,");
    assert_eq!(n400, 1, "fits");
    assert_eq!(chips("").0, 1, "no width");
    for (width, lines) in [(310., 2), (214., 2)] {
        let (n, h, right, split) = chips(&format!("width={width},"));
        assert_eq!(
            split,
            if width > 300. {
                [false, false, true]
            } else {
                [false, true, true]
            },
            "split {width}"
        );
        assert_eq!(n, lines, "width {width}");
        assert!(
            (h - h400 - 38. * (lines as f32 - 1.)).abs() < 0.01,
            "height {h} vs {h400}"
        );
        assert!(right <= width - 16. + 0.01, "right {right}");
    }
    let (_, h2, ..) = chips("per_row=2,");
    assert!((h2 - h400 - 38.).abs() < 0.01, "per_row caps at 2: {h2}");
}

/// B0627: a ToggleRow without `enabled` is enabled like its sibling rows: clicking its switch flips the store.
#[test]
fn toggle_row_without_enabled_is_clickable() {
    let f = fixture();
    write_palette(&f);
    let palette = f.0.join("palette.json");
    let text = fs::read_to_string(&palette).unwrap();
    fs::write(
        &palette,
        text.replace(
            r#""primary":"#,
            r#""secondaryContainer":"405060","primary":"#,
        ),
    )
    .unwrap();
    fs::write(
        f.0.join("ui/behavior.luau"),
        r#"return {stores={on=false},actions={flip=function(s) s.on=not s.on end},computed={}}"#,
    )
    .unwrap();
    fs::write(
        f.0.join("ui/main.luau"),
        r#"local ui=require("bead.ui") local kit=require("bead.kit")
return ui.Column{id="root",width=400,height=200,
 kit.ToggleRow{id="t",label="Wifi",checked=ui.bind("on"),on_activate=ui.action("flip")}}"#,
    )
    .unwrap();
    let mut s = session(&f);
    assert!(
        s.current_nodes.iter().any(|n| n.id.ends_with("switch")),
        "the switch is a click target"
    );
    let (x, y) = node_center(&s, "switch");
    let scene = s.click(x, y).unwrap().unwrap();
    s.commit(scene);
    assert_eq!(store(&s, "on"), Value::Bool(true));
}

/// B0627: a ChipsRow without a label loads, and with or without a description the space under its last chip line is
/// the padding (8 px); the chips' own 32 px height and 6 px gaps are not counted twice.
#[test]
fn chips_row_without_label_loads_and_ends_with_the_padding() {
    for description in ["", r#"description="Where the dock sits","#] {
        let f = fixture();
        write_palette(&f);
        fs::write(
            f.0.join("ui/main.luau"),
            format!(
                r#"local ui=require("bead.ui") local kit=require("bead.kit")
return ui.Column{{id="root",width=400,height=300,gap=0,
 kit.ChipsRow{{id="c",{description}on_change="select",items={{{{id="a",label="One"}},{{id="b",label="Two"}}}}}},
 ui.Text{{id="m",text="MARK",width=40,height=20}}}}"#
            ),
        )
        .unwrap();
        let s = session(&f);
        let chip = s
            .current_nodes
            .iter()
            .find(|n| n.id.ends_with("line-1.a"))
            .unwrap();
        let chip = rect(&chip.draw);
        let mark_y = s
            .current
            .primitives
            .iter()
            .find_map(|p| match p {
                Primitive::Text { text, rect, .. } if text == "MARK" => Some(rect.y),
                _ => None,
            })
            .unwrap();
        let under = mark_y - (chip.y + chip.h);
        assert!(
            (under - 8.).abs() < 0.01,
            "under {under:?} with {description:?}"
        );
    }
}
