use libbui::{widget::tab_bar::TabBar, InputState, Rect, Theme, WidgetEvent};

#[test]
fn bitmap_tab_hit_testing_precedes_the_first_draw() {
    let mut theme = Theme::current();
    theme.use_bitmap_font = true;
    let mut bar = TabBar::new(Rect::new(0, 0, 100, 24), vec![b"WWWWWW", b"Second"], &theme);
    let width = libbui::text::text_width(b"WWWWWW", &theme) + 16;
    let input = InputState { mouse_x: width - 1, mouse_y: 12, mouse_down: false, mouse_pressed: false, mouse_released: true, time_ms: 1 };
    assert_eq!(bar.update(&input), WidgetEvent::None);
    assert_eq!(bar.update(&InputState { mouse_x: width, ..input }), WidgetEvent::ValueChanged(1.0));
}

#[test]
fn pill_tabs_start_at_the_left_and_hit_where_they_are_drawn() {
    let mut theme = Theme::current();
    theme.use_bitmap_font = true;
    let mut bar = TabBar::new(Rect::new(0, 0, 800, 24), vec![b"one", b"two"], &theme).with_pills();
    let at = |x| InputState { mouse_x: x, mouse_y: 12, mouse_down: false, mouse_pressed: false, mouse_released: true, time_ms: 1 };
    // Two 160-unit pills after a 4-unit margin; a click on the rest of the strip is no tab's.
    assert_eq!(bar.update(&at(164)), WidgetEvent::ValueChanged(1.0));
    assert_eq!(bar.update(&at(324)), WidgetEvent::None);
    assert_eq!(bar.update(&at(3)), WidgetEvent::None);
    assert_eq!(bar.update(&at(163)), WidgetEvent::ValueChanged(0.0));
}
