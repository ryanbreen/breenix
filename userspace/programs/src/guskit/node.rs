//! Pure semantic nodes and the restored integer HSV picker mapping.
use libbui::tree::{Flag, Node, Role};
use serde_json::{json, Value};

fn node(key: &str, role: Role, bounds: [i64; 4], value: Value) -> Node {
    Node { key: key.into(), parent: Some("root".into()), role, name: key.into(), value,
        bounds, clip: bounds, flags: vec![Flag::Enabled, Flag::Visible] }
}

/// What the window shows of the drawing: the part of it, in its pixels, at which zoom, and what is drawn on it at all.
/// The digest changes with what is drawn.
pub struct Shown { pub place: [i32; 4], pub used: Option<[i32; 4]>, pub percent: i32, pub digest: [u8; 32] }
pub fn canvas(bounds: [i64; 4], shown: &Shown) -> Node {
    let sha256: String = shown.digest.iter().map(|b| format!("{b:02x}")).collect();
    let [x, y, width, height] = shown.place;
    node("canvas", Role::Canvas, bounds, json!({"x":x,"y":y,"width":width,"height":height,"percent":shown.percent,"used":shown.used,"sha256":sha256}))
}

pub struct Status<'a> {
    pub tool: &'a str, pub size: &'a str, pub width: i32, pub style: &'a str, pub color: [u8; 3],
    pub undo: usize, pub redo: usize, pub dirty: bool,
    pub file: Option<&'a str>, pub message: &'a str,
    pub font_path: &'a str, pub font_size: f32,
}
pub fn status(bounds: [i64; 4], s: &Status<'_>) -> Node {
    node("status", Role::Status, bounds, json!({"tool":s.tool,"size":s.size,"width":s.width,"style":s.style,"color":s.color,
        "undo":s.undo,"redo":s.redo,"dirty":s.dirty,"file":s.file,"message":s.message,
        "font":{"path":s.font_path,"size":s.font_size}}))
}
/// The colour well, which opens the picker.
pub fn well(bounds: [i64; 4], color: [u8; 3], open: bool) -> Node {
    node("color-well", Role::Button, bounds, json!({"color":color,"open":open}))
}
/// The texture well, which opens the textures.
pub fn texture_well(bounds: [i64; 4], texture: &str, open: bool) -> Node {
    node("texture-well", Role::Button, bounds, json!({"texture":texture,"open":open}))
}
/// The swatch of a texture, `texture-` and its number.
pub fn texture(bounds: [i64; 4], number: usize, name: &str, chosen: bool) -> Node {
    let mut n = node(&format!("texture-{number}"), Role::Button, bounds, Value::Null);
    n.name = name.into();
    if chosen { n.flags.push(Flag::Selected); }
    n
}
/// The well of the letters' font and size, which opens the fonts.
pub fn letters_well(bounds: [i64; 4], font: &str, size: i32, open: bool) -> Node {
    node("letters-well", Role::Button, bounds, json!({"font":font,"size":size,"open":open}))
}
/// A font in the popover, `font-` and its number, or a size of letters, `letters-` and its pixels.
pub fn letters(bounds: [i64; 4], key: &str, name: &str, chosen: bool) -> Node {
    let mut n = node(key, Role::Button, bounds, Value::Null);
    n.name = name.into();
    if chosen { n.flags.push(Flag::Selected); }
    n
}
/// A polygon that is being drawn: the corners set so far, and whether a click would close it.
pub fn polygon(bounds: [i64; 4], corners: &[(i32, i32)], closes: bool) -> Node {
    node("polygon", Role::Canvas, bounds, json!({"corners":corners,"closes":closes}))
}
/// The thing that is selected: the tool that draws such a one, the box round its points in the image, the points of a
/// line or a polygon, and the middles of the box's handles in the window.
pub fn selection(bounds: [i64; 4], tool: &str, place: [i32; 4], points: &[(i32, i32)], handles: &[(i32, i32)]) -> Node {
    node("selection", Role::Canvas, bounds, json!({"tool":tool,"place":place,"points":points,"handles":handles}))
}
/// The text that is being written: its letters, and the characters that the caret and the
/// selection stand at.
pub fn text(bounds: [i64; 4], text: &str, caret: usize, selection: Option<(usize, usize)>) -> Node {
    let mut n = node("text", Role::Textfield, bounds, json!({"text":text,"caret":caret,"selection":selection.map(|(a, b)| [a, b])}));
    n.flags.extend([Flag::Focused, Flag::Editable]);
    n
}
/// The sixteen preset colours: four greys from black to white, then twelve hues at full
/// saturation, thirty degrees apart.
pub fn preset(index: usize) -> [u8; 3] {
    if index < 4 { hsv_to_rgb(0, 0, (index * 85) as u8) } else { hsv_to_rgb(((index - 4) * 30) as u16, 255, 255) }
}
pub fn hue(bounds: [i64; 4]) -> Node { node("hue", Role::Canvas, bounds, Value::Null) }
pub fn sv(bounds: [i64; 4]) -> Node { node("sv", Role::Canvas, bounds, Value::Null) }

/// For a point inside the hue bar, hue is floor(x * 360 / width).
pub fn hue_at(x: usize, width: usize) -> u16 { (x * 360 / width) as u16 }
/// For a point inside the square, saturation rises left to right and value
/// falls top to bottom: floor(x*255/size), floor((size-1-y)*255/size).
pub fn sv_at(x: usize, y: usize, size: usize) -> (u8, u8) {
    ((x * 255 / size) as u8, ((size - 1 - y) * 255 / size) as u8)
}
/// Convert degrees and 0..255 saturation/value with the original integer rounding.
pub fn hsv_to_rgb(hue: u16, sat: u8, val: u8) -> [u8; 3] {
    if sat == 0 { return [val; 3]; }
    let (h, s, v) = ((hue % 360) as u32, sat as u32, val as u32);
    let sector = h * 6 / 360;
    let f = h * 6 - sector * 360;
    let p = v * (255 - s) / 255;
    let q = v * (255 - s * f / 360) / 255;
    let t = v * (255 - s * (360 - f) / 360) / 255;
    let (r, g, b) = match sector { 0 => (v,t,p), 1 => (q,v,p), 2 => (p,v,t),
        3 => (p,q,v), 4 => (t,p,v), _ => (v,p,q) };
    [r as u8, g as u8, b as u8]
}

/// The nearest hue, saturation, and value to a colour; a grey has no hue.
pub fn rgb_to_hsv(color: [u8; 3]) -> (Option<u16>, u8, u8) {
    let [r, g, b] = color.map(i32::from);
    let (most, least) = (r.max(g).max(b), r.min(g).min(b));
    let span = most - least;
    if span == 0 { return (None, 0, most as u8); }
    // Sixtieths of the circle from the primary the colour is nearest to, rounded.
    let (from, by) = if most == r { (0, g - b) } else if most == g { (120, b - r) } else { (240, r - g) };
    let hue = (from + (60 * by + 360 * span + span / 2) / span).rem_euclid(360);
    (Some(hue as u16), ((255 * span + most / 2) / most) as u8, most as u8)
}

/// Semantic collaboration state supplied by the session model.
pub trait Collaboration {
    fn collab_value(&self) -> Value;
}
pub fn collab(bounds: [i64; 4], model: &impl Collaboration) -> Node {
    node("collab", Role::Status, bounds, model.collab_value())
}

/// A shared dialog's nodes (`Dialog::tree_nodes` under `key`, in logical units) in device
/// pixels: its form's rows in `fields`, with what is inside them, are published under the row's
/// own key, and the dialog node carries `value`.
pub fn dialog(nodes: Vec<Node>, key: &str, fields: &[&str], value: Value, scale: i32) -> Vec<Node> {
    let form = format!("{key}.form/");
    let named = |k: &str| k.strip_prefix(&form).filter(|row| fields.contains(&row.split('/').next().unwrap_or(row))).map(String::from);
    nodes.into_iter().map(|mut n| {
        if n.key == key { n.value = value.clone(); }
        if let Some(name) = named(&n.key) { n.key = name; }
        if let Some(name) = n.parent.as_deref().and_then(named) { n.parent = Some(name); }
        n.bounds = n.bounds.map(|v| v * i64::from(scale));
        n.clip = n.clip.map(|v| v * i64::from(scale));
        n
    }).collect()
}
