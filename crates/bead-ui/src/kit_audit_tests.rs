// SPDX-License-Identifier: MIT
//! B0630a: kit fixes from the B0625 audit (findings 2, 3, 7, 8, 9, 11 and 12), on its probe views and palette.
use super::*;
use crate::tests::Fixture;

/// The audit's dark probe palette; the vivid roles fall back to their base roles.
const PALETTE: &str = r#"{"formatVersion":1,"mode":"dark","colours":{
 "surface":"141a1d","onSurface":"e3eaee","onSurfaceVariant":"a9b8c0","primary":"81d4bd",
 "onPrimary":"06362b","primaryContainer":"2f4f46","onPrimaryContainer":"c8f2e6",
 "secondary":"b0cbc4","secondaryContainer":"334b46","onSecondaryContainer":"cce8e0",
 "surfaceContainer":"1c2427","surfaceContainerHigh":"263034","surfaceContainerHighest":"303b3f",
 "outline":"6c7d85","outlineVariant":"3d4b51","error":"f2b8b5","onError":"601410"}}"#;
const BEHAVIOR: &str = r#"return {stores={field="",vol=40},computed={},
 actions={mark=function(s,arg) end,noop=function(s) end,setvol=function(s,v) s.vol=v end}}"#;
const PRELUDE: &str = "local ui=require(\"bead.ui\");local kit=require(\"bead.kit\")\nreturn ";

/// Loads `view`, a Luau expression over `ui` and `kit`, as the entry view.
fn load(view: &str) -> Result<(Fixture, Session), Diagnostic> {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("ui")).unwrap();
    fs::write(f.0.join("palette.json"), PALETTE).unwrap();
    fs::write(f.0.join("ui/behavior.luau"), BEHAVIOR).unwrap();
    let main = f.0.join("ui/main.luau");
    fs::write(main, format!("{PRELUDE}{view}")).unwrap();
    let mut s = f.session();
    s.entry = "ui/main.luau".into();
    let scene = s.reload()?;
    s.check_sources()?;
    s.commit(scene);
    Ok((f, s))
}

/// `widget` alone in a 400 px page.
fn page(widget: &str) -> String {
    format!(r#"ui.Column{{id="page",width=400,height=300,padding=12,fill="surface",{widget}}}"#)
}

/// The rect of the node whose id ends with `suffix`.
fn node_rect(s: &Session, suffix: &str) -> Rect {
    let ids: Vec<&str> = s.view_nodes().iter().map(|n| n.id.as_str()).collect();
    match s.view_nodes().iter().find(|n| n.id.ends_with(suffix)) {
        Some(node) => rect(&node.draw),
        None => panic!("no node {suffix} in {ids:?}"),
    }
}

/// The first text primitive drawn with exactly `text`.
fn drawn<'a>(s: &'a Session, text: &str) -> Option<&'a Primitive> {
    s.current.primitives.iter().find(|p| match p {
        Primitive::Text { text: t, .. } => t == text,
        _ => false,
    })
}

/// A drawn box: its rect, fill and border.
type Drawn = (Rect, [u8; 4], Option<([u8; 4], f32)>);

fn as_box(p: &Primitive) -> Option<Drawn> {
    match p {
        Primitive::Rounded {
            rect, fill, border, ..
        } => Some((*rect, *fill, *border)),
        _ => None,
    }
}

/// Every box the current scene draws, in paint order.
fn boxes(s: &Session) -> Vec<Drawn> {
    s.current.primitives.iter().filter_map(as_box).collect()
}

/// The fill of the box drawn exactly over `r`.
fn fill_at(s: &Session, r: Rect) -> [u8; 4] {
    match boxes(s).into_iter().find(|b| b.0 == r) {
        Some((_, fill, _)) => fill,
        None => panic!("no box at {r:?}"),
    }
}

/// Hovers the centre of the node whose id ends with `suffix`; the fill its box then has.
fn hovered_fill(s: &mut Session, suffix: &str) -> [u8; 4] {
    let r = node_rect(s, suffix);
    if let Some(scene) = s.hover(r.x + r.w / 2., r.y + r.h / 2.).unwrap() {
        s.commit(scene);
    }
    fill_at(s, r)
}

/// B0630a (B0625 finding 2): in a 400 px page TableEditor's long cell ends by its row's right edge (400; it ran
/// 106 px past), and a cell's text box is at least the kit's label box for its size (`label_h`: 22 px for 16 px
/// text; it was 18), so the descenders of "jpqg" show.
#[test]
fn table_editor_long_cell_stays_in_its_row_with_room_for_descenders() {
    const VIEW: &str = r#"ui.Column{id="page",width=400,height=200,gap=0,fill="surface",
 kit.TableEditor{id="table",label="Workspace",field=ui.bind("field"),
  rows={{index="1",short="gy",long="Typography jpqg"}},
  on_edit="noop",on_save=ui.action("noop"),on_cancel=ui.action("noop")}}"#;
    let (_f, s) = load(VIEW).unwrap();
    let long = node_rect(&s, "row-1.long");
    let Some(Primitive::Text { rect, size, .. }) = drawn(&s, "Typography jpqg") else {
        panic!("the long cell's text is not drawn")
    };
    let room = (size * 1.35).ceil();
    let mut wrong = Vec::new();
    if long.x + long.w > 400.01 {
        wrong.push(format!("the long cell ends at {}", long.x + long.w));
    }
    if rect.h < room {
        wrong.push(format!("its text box is {} high, under {room}", rect.h));
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// B0630a (finding 3): a hovered selected option takes the hover tint of its selected fill, as Segment's options do,
/// not the plain `surfaceContainerHigh` a hovered unselected one takes: SegmentedControl, ChipsRow (its ChipRow),
/// ChoiceRow, PickerList and DeviceRow's text and icon buttons. `tint` is `hover_tint("primaryContainer")` drawn idle.
#[test]
fn a_hovered_selected_option_keeps_the_hover_tint_of_its_selected_fill() {
    const VIEW: &str = r#"ui.Column{id="page",width=600,height=760,padding=12,gap=10,fill="surface",
 kit.Button{id="tint",text="T",width=40,height=20,fill=ui.tint("primaryContainer","onSurface",.08),
  on_activate=ui.action("noop")},
 kit.SegmentedControl{id="seg",value="segb",on_change="mark",
  items={{id="sega",label="Alpha"},{id="segb",label="Beta"}}},
 kit.ChipsRow{id="days",label="Days",on_change="mark",
  items={{id="mo",label="Mon"},{id="tu",label="Tue",selected=true}}},
 kit.ChoiceRow{id="choice",width=576,label="Mode",on_change="mark",
  options={{id="x",label="Light"},{id="y",label="Dark",selected=true}}},
 kit.PickerList{id="pick",label="Zone",field=ui.bind("field"),placeholder="Filter",on_pick="mark",
  items={{id="p1",label="Oslo"},{id="p2",label="Bergen",selected=true}}},
 kit.DeviceRow{id="dev",title="Headphones",on_action="mark",
  buttons={{id="d1",label="Forget"},{id="d2",label="Connect",selected=true}}},
 kit.DeviceRow{id="icons",title="Speaker",on_action="mark",
  buttons={{id="i1",label="Mute",icon="volume_off"},
   {id="i2",label="Play",icon="play_arrow",selected=true}}}}"#;
    let (_f, mut s) = load(VIEW).unwrap();
    let tint = fill_at(&s, node_rect(&s, "page.tint"));
    let mut wrong = Vec::new();
    for (plain, chosen) in [
        ("seg.sega", "seg.segb"),
        ("days.chips.line-1.mo", "days.chips.line-1.tu"),
        ("choice.options.option-1", "choice.options.option-2"),
        ("pick.entries.entry-1", "pick.entries.entry-2"),
        ("dev.buttons.button-1", "dev.buttons.button-2"),
        ("icons.buttons.button-1", "icons.buttons.button-2"),
    ] {
        let a = hovered_fill(&mut s, plain);
        let b = hovered_fill(&mut s, chosen);
        if b == a || b != tint {
            wrong.push(format!("{chosen} {b:?}, {plain} {a:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "hovered, not the tint {tint:?}: {wrong:?}"
    );
}

/// B0630a (finding 7): optional inputs no longer fail the whole view: a PickerList with no items and no `empty`
/// (it shows no empty line, as Select), `Badge{text=3}` (drawn as "3") and a ListEditor without `remove_label`
/// (its button reads "Remove Mail", as up and down default to "up" and "down").
#[test]
fn kit_widgets_load_without_their_optional_inputs() {
    let mut wrong = Vec::new();
    let mut loaded = Vec::new();
    for widget in [
        r#"kit.PickerList{id="pick",label="Zone",field=ui.bind("field"),placeholder="Filter",
 on_pick="mark",items={}}"#,
        r#"kit.Badge{id="count",text=3}"#,
        r#"kit.ListEditor{id="list",label="Apps",items={{id="a",label="Mail"}},add_label="Add",
 on_remove="noop",on_edit=ui.action("noop")}"#,
    ] {
        let name = widget.split('{').next().unwrap();
        match load(&page(widget)) {
            Ok(view) => loaded.push(view),
            Err(e) => wrong.push(format!("{name}: {}", e.message)),
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
    assert!(drawn(&loaded[1].1, "3").is_some(), "the badge draws its 3");
    let list = loaded[2].1.view_nodes();
    let remove = list.iter().find(|n| n.id.ends_with("buttons.remove"));
    assert_eq!(remove.map(|n| n.label.as_str()), Some("Remove Mail"));
}

/// B0630a (finding 8): too narrow a width clamps instead of failing the view with "width needs pixels, percentage,
/// fill or auto": ToggleTile, SliderTile with `on_detail` and NoticeRow at 40 px, and a Slider at 0 px (at 90 %).
#[test]
fn narrow_kit_widgets_clamp_instead_of_failing() {
    let mut wrong = Vec::new();
    for widget in [
        r#"kit.ToggleTile{id="tile",width=40,height=64,label="Wi-Fi",detail="Home",icon="wifi",
 on_activate=ui.action("noop")}"#,
        r#"kit.SliderTile{id="level",width=40,height=56,label="Volume",icon="volume_up",
 value=ui.bind("vol"),on_change="setvol",on_detail=ui.action("noop")}"#,
        r#"kit.NoticeRow{id="note",width=40,title="Hi",body="There"}"#,
        r#"kit.Slider{id="slider",width=0,value=90,on_change="setvol"}"#,
    ] {
        let name = widget.split('{').next().unwrap();
        if let Err(e) = load(&page(widget)) {
            wrong.push(format!("{name}: {}", e.message));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The bordered box that holds `inner` and starts above it: a Select's popup around its first option.
fn popup_around(s: &Session, inner: Rect) -> Rect {
    let mut found = None;
    for (r, _, border) in boxes(s) {
        if border.is_some()
            && r.x <= inner.x
            && r.y < inner.y
            && r.x + r.w >= inner.x + inner.w
            && r.y + r.h >= inner.y + inner.h
        {
            found = Some(r);
        }
    }
    found.expect("a bordered box around the first option")
}

/// B0630a (finding 9): an open Select or SelectRow with 10 options and no `scroll` holds every option in its popup
/// (the list was capped at 288 px, so options 8 to 10 were drawn below the popup's border, over the next rows).
#[test]
fn an_open_select_without_scroll_holds_every_option() {
    const VIEW: &str = r#"ui.Column{id="page",width=600,height=900,padding=12,gap=8,fill="surface",
 kit.WIDGET{id="sel",width=240,row_width=576,label="Zone",text="Option 2",open=true,
  on_toggle=ui.action("noop"),on_change="mark",options=(function() local t={}
   for i=1,10 do t[i]={id="o"..i,label="Option "..i,selected=i==2} end return t end)()}}"#;
    let mut wrong = Vec::new();
    for widget in ["Select", "SelectRow"] {
        let (_f, s) = load(&VIEW.replace("WIDGET", widget)).unwrap();
        let popup = popup_around(&s, node_rect(&s, "popup.list.option-1"));
        let last = node_rect(&s, "popup.list.option-10");
        let (end, bottom) = (last.y + last.h, popup.y + popup.h);
        if end > bottom + 0.01 {
            wrong.push(format!(
                "{widget}: the last option ends at {end}, the popup at {bottom}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// B0630a (finding 11): Tab onto a PillButton draws the focus ring (a 1 px `primary` border over the pill), as on
/// every other kit button; B0098 had turned it off.
#[test]
fn a_focused_pill_button_draws_the_focus_ring() {
    const PILL: &str = r#"kit.PillButton{id="pill",label="Add",glyph="add",
 on_activate=ui.action("noop")}"#;
    let (_f, mut s) = load(&page(PILL)).unwrap();
    let pill = node_rect(&s, "page.pill");
    if let Some(scene) = s.focus_next(false).unwrap() {
        s.commit(scene);
    }
    let primary = s.palette.get("primary").unwrap();
    let ring = (pill, [0; 4], Some((primary, 1.)));
    assert!(
        boxes(&s).contains(&ring),
        "no ring {ring:?} in {:?}",
        boxes(&s)
    );
}

/// B0630a (finding 11): a ToggleRow's switch reads as its label and its state, in Switch's own words, so a screen
/// reader tells "Bluetooth, On" from "Bluetooth, Off" (both read "Bluetooth").
#[test]
fn a_toggle_row_switch_reads_its_state() {
    const VIEW: &str = r#"ui.Column{id="page",width=420,height=200,padding=12,gap=6,fill="surface",
 kit.ToggleRow{id="on",width=396,label="Bluetooth",checked=true,on_activate=ui.action("noop")},
 kit.ToggleRow{id="off",width=396,label="Bluetooth",checked=false,on_activate=ui.action("noop")}}"#;
    let (_f, s) = load(VIEW).unwrap();
    let tree = s.accessibility_tree();
    let label = |suffix: &str| {
        let node = s.view_nodes().iter().find(|n| n.id.ends_with(suffix));
        let id = accessibility::id(&node.expect("the switch").id);
        let found = tree.nodes.iter().find(|(n, _)| *n == id);
        found.and_then(|(_, n)| n.label()).map(str::to_owned)
    };
    let expected = |state: &str| Some(format!("Bluetooth, {state}"));
    assert_eq!(label("on.switch"), expected("On"));
    assert_eq!(label("off.switch"), expected("Off"));
}

/// The painted centre x of the text `label`: by its alignment in its box and its shaped advance.
fn painted_centre(s: &Session, label: &str) -> f32 {
    let Some(text) = drawn(s, label) else {
        panic!("{label:?} not drawn")
    };
    let Primitive::Text {
        rect,
        align,
        family,
        weight,
        features,
        size,
        ..
    } = text
    else {
        unreachable!()
    };
    let style = (family.as_str(), *weight, features.as_slice());
    let advance = bead_render::text_width_styled(&s.current, label, style, *size).unwrap();
    match align {
        Some(bead_render::TextAlign::Center) => rect.x + rect.w / 2.,
        Some(bead_render::TextAlign::Right) => rect.x + rect.w - advance / 2.,
        _ => rect.x + advance / 2.,
    }
}

/// B0630a (finding 12): ApplyBar's "Apply" and "Discard" are centred in their pills, as SecretRow's buttons are
/// (they sat 4 px from the left edge).
#[test]
fn apply_bar_centres_its_button_labels() {
    const BAR: &str = r#"kit.ApplyBar{id="bar",text="Restart needed",apply_label="Apply",
 discard_label="Discard",on_apply=ui.action("noop"),on_discard=ui.action("noop")}"#;
    let (_f, s) = load(&page(BAR)).unwrap();
    let mut wrong = Vec::new();
    for (id, label) in [("bar.apply", "Apply"), ("bar.discard", "Discard")] {
        let button = node_rect(&s, id);
        let (centre, middle) = (painted_centre(&s, label), button.x + button.w / 2.);
        if (centre - middle).abs() > 1. {
            wrong.push(format!(
                "{label} centred at {centre}, its button at {middle}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// B0627b (a downstream request): a FormRow without a label whose description goes under the controls (less than
/// 128 px of room) has no labels column either, so a SelectRow's field at the inner width (300 - 16 = 284) starts at
/// the inner left (8) with the description below it. A narrower bare field stays at the end, where the column put
/// it (300 - 8 - 200 = 92), and with a label the row is unchanged: field at 92, label at 8.
#[test]
fn a_form_row_without_label_and_its_description_under_starts_at_the_inner_left() {
    const VIEW: &str = r#"ui.Column{id="page",width=300,height=300,gap=0,fill="surface",
 kit.SelectRow{id="bare",row_width=300,width=284,label="",description="Shown under the field",
  text="One",on_toggle=ui.action("noop"),on_change="mark",options={{id="a",label="One"}}},
 kit.SelectRow{id="short",row_width=300,width=200,label="",description="Shown under it",
  text="One",on_toggle=ui.action("noop"),on_change="mark",options={{id="a",label="One"}}},
 kit.SelectRow{id="named",row_width=300,width=200,label="Zone",description="Shown under it too",
  text="One",on_toggle=ui.action("noop"),on_change="mark",options={{id="a",label="One"}}}}"#;
    let (_f, s) = load(VIEW).unwrap();
    let bare = node_rect(&s, "bare.row.inner.field");
    let short = node_rect(&s, "short.row.inner.field").x;
    let named = node_rect(&s, "named.row.inner.field").x;
    let text_at = |text: &str| match drawn(&s, text) {
        Some(Primitive::Text { rect, .. }) => *rect,
        _ => panic!("{text:?} not drawn"),
    };
    let (description, label) = (text_at("Shown under the field"), text_at("Zone"));
    let mut wrong = Vec::new();
    if (bare.x - 8.).abs() > 0.01 {
        wrong.push(format!("the bare field starts at {}", bare.x));
    }
    if description.y < bare.y + bare.h {
        wrong.push(format!("the description is at {}", description.y));
    }
    if (short - 92.).abs() > 0.01 {
        wrong.push(format!("the short bare field starts at {short}"));
    }
    if (named - 92.).abs() > 0.01 || (label.x - 8.).abs() > 0.01 {
        wrong.push(format!("labelled: {named} and {}", label.x));
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
