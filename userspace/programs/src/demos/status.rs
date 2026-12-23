use libbui::tree::{Flag, Node, Role, Tree};
use serde_json::{json, Value};

use crate::scene::Area;

pub struct Object {
    pub bounds: [i64; 4],
    pub value: Value,
}

/// A demo's tree. Bounds are logical, as an app reports them; `width` and `height` are the
/// window's device pixels. `inBounds` holds when the objects lie in the scene now and
/// `stayed_inside`, for a simulation that watches its own steps.
pub fn build(demo: &str, speed: i32, epochs: u64, stayed_inside: bool, area: Area, name: &str, objects: &[Object]) -> Tree {
    let bounds: [i64; 4] = [0, 0, area.w.into(), area.h.into()];
    let inside = objects.iter().all(|o| {
        let [x, y, w, h] = o.bounds;
        x >= 0 && y >= 0 && x + w <= bounds[2] && y + h <= bounds[3]
    });
    let children = objects.iter().enumerate().map(|(index, object)| Node {
        key: format!("{name}-{index}"), parent: Some("status".into()), role: Role::Button,
        name: format!("{name}-{index}"), value: object.value.clone(), bounds: object.bounds,
        clip: bounds, flags: vec![Flag::Enabled, Flag::Visible],
    }).collect();
    Tree { root: Node {
        key: "status".into(), parent: None, role: Role::Status, name: demo.into(),
        value: json!({"demo": demo, "objects": objects.len(), "speed": speed, "epochs": epochs,
            "inBounds": stayed_inside && inside, "width": area.w * area.scale, "height": area.h * area.scale}),
        bounds, clip: bounds, flags: vec![Flag::Enabled, Flag::Visible],
    }, children }
}
