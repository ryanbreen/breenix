use libbui::{widget::tab_bar::{TabBar, TabEvent}, InputState, Rect, Theme};
use libgfx::color::Color;
pub fn run() {
    let scale=super::ui_scale();
    for bitmap in [false, true] {
        let mut theme = Theme::fixture();
        theme.use_bitmap_font = bitmap;
        let paper = Color::rgb(13, 27, 41);
        let mut fb=super::ui_frame(160,60);fb.reset(paper);
        let width = libbui::text::text_width(b"WWWW", &theme) + 16;
        let mut bar = TabBar::new(Rect::new(10, 10, width + 1, 24), vec![b"WWWW", b"Tab2"], &theme);
        bar.draw(&mut fb.fb(), &theme);
        for y in 0..60*scale { for x in 0..160*scale {
            if !(10*scale..(11+width as usize)*scale).contains(&x) || !(10*scale..34*scale).contains(&y) {
                assert_eq!(fb.color(x,y), paper, "bitmap={bitmap} at {x},{y}");
            }
        }}
        let mut click = |x: i32| {
            bar.update(&InputState::from_raw(x, 20, 1, 0, 100));
            bar.update(&InputState::from_raw(x, 20, 0, 1, 100))
        };
        assert_eq!(click(10+width-1), TabEvent::None, "tab one ends too soon");
        assert_eq!(click(10+width), TabEvent::Selected(1));
    }
}
