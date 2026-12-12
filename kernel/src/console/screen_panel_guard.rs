/// The serial suite panel belongs to tty1, even while another text VT is visible.
fn may_draw_panel() -> bool {
    vt::foreground() == 1 && may_draw()
}
