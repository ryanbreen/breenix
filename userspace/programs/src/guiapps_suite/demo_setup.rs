pub(super) const DEMOS: [(&[u8], &str); 6] = [
    (b"/usr/bin/bounce", "Bounce"),
    (b"/usr/bin/particles", "Particles"),
    (b"/usr/bin/confetti", "Confetti"),
    (b"/usr/bin/demo", "Demo"),
    (b"/usr/bin/rectangles", "Rectangles"),
    (b"/usr/bin/biconkit", "Breenix Icon Kit"),
];

pub(super) fn resize_target(value: &serde_json::Value) -> Result<(u32, u32), &'static str> {
    let scale = if value["demo"] == "biconkit" {
        match value["uiScale"].as_u64() {
            Some(s @ (1 | 2)) => s as u32,
            _ => return Err("invalid icon kit UI scale"),
        }
    } else {
        1
    };
    Ok((300 * scale, 200 * scale))
}
