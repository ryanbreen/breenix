extern crate alloc;
extern crate self as libbui;
#[path = "../libs/libbui/src/tree.rs"]
pub mod tree;
#[path = "../userspace/programs/src/guskit/node.rs"]
mod node;
use libbui::tree::Role;
use libjson::json;

#[test]
fn builders_publish_canvas_status_and_controls() {
    let bounds = [1, 2, 100, 100];
    let canvas = node::canvas(bounds, &node::Shown { place: [-7, 4, 2, 3], used: Some([-9, 4, 1, 1]), percent: 50, digest: [0xab; 32] });
    assert_eq!(canvas.role, Role::Canvas);
    assert_eq!(canvas.value, json!({"x":-7,"y":4,"width":2,"height":3,"percent":50,"used":[-9,4,1,1],"sha256":"ab".repeat(32)}));
    let status = node::status(bounds, &node::Status { tool: "brush", size: "medium", width: 11, style: "outline", color: [1,2,3], undo: 2, redo: 1, dirty: true, file: Some("a.bmp"), message: "saved", font_path: "/fonts/display.ttf", font_size: 16.0 });
    assert_eq!(status.role, Role::Status);
    assert_eq!(status.value, json!({"tool":"brush","size":"medium","width":11,"style":"outline","color":[1,2,3],"undo":2,"redo":1,"dirty":true,"file":"a.bmp","message":"saved","font":{"path":"/fonts/display.ttf","size":16.0}}));
    let well = node::well(bounds, [1, 2, 3], true);
    assert_eq!((well.key.as_str(), well.role, well.value), ("color-well", Role::Button, json!({"color":[1,2,3],"open":true})));
    assert_eq!(node::hue(bounds).key, "hue");
    assert_eq!(node::sv(bounds).key, "sv");
}

#[test]
fn picker_mapping_matches_restored_controls() {
    assert_eq!(node::hue_at(50, 100), 180);
    assert_eq!(node::sv_at(99, 0, 100), (252, 252));
    assert_eq!(node::sv_at(0, 99, 100), (0, 0));
    assert_eq!(node::hsv_to_rgb(0, 255, 255), [255,0,0]);
    assert_eq!(node::hsv_to_rgb(120, 255, 255), [0,255,0]);
    assert_eq!(node::hsv_to_rgb(240, 255, 255), [0,0,255]);
    assert_eq!(node::hsv_to_rgb(30, 255, 255), [255,128,0]);
    assert_eq!(node::hsv_to_rgb(45, 0, 42), [42; 3]);
    // A swatch puts the knobs where its colour is; a grey leaves the hue where it was.
    assert_eq!(node::rgb_to_hsv([42; 3]), (None, 0, 42));
    for color in [[255, 0, 0], [255, 0, 128], [230, 126, 34], [39, 174, 96], [41, 128, 185], [12, 9, 200]] {
        let (hue, sat, val) = node::rgb_to_hsv(color);
        let back = node::hsv_to_rgb(hue.expect("a hue"), sat, val);
        assert!(back.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 3), "{color:?} came back as {back:?}");
    }
}
