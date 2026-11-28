pub(super) fn open_window<T, E>(
    ui_scale: u32,
    create: impl FnOnce(&[u8], u32, u32) -> Result<T, E>,
) -> Result<T, E> {
    assert!((1..=2).contains(&ui_scale), "invalid icon kit UI scale");
    // Publish the scaled size at creation so bwm can place the whole frame.
    create(b"Breenix Icon Kit", 600 * ui_scale, 480 * ui_scale)
}
