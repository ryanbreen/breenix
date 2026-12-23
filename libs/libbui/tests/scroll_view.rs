//! The scroll view: what it reveals, which bars it shows, and a press held on a bar's track.
use libbui::widget::scroll_view::ScrollView;
use libbui::{InputState, Rect};

fn view(width: i32, height: i32) -> ScrollView {
    let mut view = ScrollView::new(Rect::new(20, 10, 212, 112));
    view.set_content(width, height);
    view
}

#[test]
fn reveal_scrolls_just_enough_and_shows_the_start_of_what_does_not_fit() {
    // Both bars show, so 200 by 100 of the content does.
    let mut v = view(1000, 1000);
    assert_eq!(v.view(), Rect::new(20, 10, 200, 100));
    assert!(!v.reveal(Rect::new(0, 0, 200, 100)), "what is in view moves nothing");
    let part = Rect::new(300, 400, 50, 20);
    assert!(v.reveal(part));
    assert_eq!(v.offset(), (150, 320), "its far edges meet the view's");
    assert_eq!(v.place(part), Rect::new(170, 90, 50, 20));
    assert!(v.reveal(Rect::new(100, 330, 60, 20)));
    assert_eq!(v.offset(), (100, 320), "the axis that already shows it stays");
    assert!(v.reveal(Rect::new(500, 600, 400, 300)));
    assert_eq!(v.offset(), (500, 600));
    // From past it, too.
    v.set_offset(800, 900);
    assert!(v.reveal(Rect::new(500, 600, 400, 300)));
    assert_eq!(v.offset(), (500, 600));
}

#[test]
fn a_bar_takes_room_that_can_make_the_other_one_needed() {
    assert_eq!(view(212, 112).view(), Rect::new(20, 10, 212, 112), "content that fits has no bar");
    assert_eq!(view(200, 113).view(), Rect::new(20, 10, 200, 112));
    assert_eq!(view(201, 113).view(), Rect::new(20, 10, 200, 100));
    assert_eq!(view(213, 101).view(), Rect::new(20, 10, 200, 100));
    // With room kept for the bars, neither changes what shows.
    let mut kept = ScrollView::new(Rect::new(0, 0, 212, 112)).with_gutter(12);
    for (width, height) in [(200, 100), (201, 100), (200, 101), (900, 900)] {
        kept.set_content(width, height);
        assert_eq!(kept.view(), Rect::new(0, 0, 200, 100));
        assert_eq!(kept.can_scroll(), (width, height) != (200, 100));
    }
}

#[test]
fn a_press_held_on_the_track_pages_until_the_thumb_reaches_it() {
    let mut v = view(0, 1000);
    // The bar is 112 high; the press is three quarters of the way down it.
    let (x, y) = (226, 94);
    let at = |down: u32, before: u32, ms: u64| InputState::from_raw(x, y, down, before, ms);
    assert!(v.update(&at(1, 0, 1000)), "the press is the bar's");
    let first = v.offset().1;
    assert!(first > 0 && v.held());
    let mut now = 1000 + v.wake().expect("a held press asks for a tick");
    assert!(v.wake().is_none(), "each wait is given once");
    let (mut moves, mut ticks) = (0, 0);
    while ticks < 50 {
        moves += i32::from(v.tick(now));
        ticks += 1;
        now += v.wake().expect("the press is still held");
    }
    // The thumb, 20 long, covers the press, however long that is held.
    let thumb = 10 + (112 - 20) * v.offset().1 / (1000 - 112);
    assert!(moves > 1 && (thumb..thumb + 20).contains(&y), "{moves} moves, thumb at {thumb}");
    assert!(v.update(&at(0, 1, now)), "and so is its release");
    assert!(!v.held() && v.wake().is_none() && !v.tick(now + 1000));
}
