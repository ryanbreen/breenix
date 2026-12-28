//! The pointer's shape around a context menu, by the app runner's loop and no window. libbui keeps
//! the shape asked for once for the whole process, so this test has a process of its own.
use breengel::app::{App, Runner, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::{buttons, Delivered, Event, Handled, Modifiers, Surface, Theme};
use libbui::pointer::{want, Shape};
use libbui::shortcut::Shortcut;
use libbui::widget::context_menu::ContextMenu;
use libbui::widget::menu_panel::{MenuEvent, MenuItem};
use libbui::Rect;

/// A window full of text, with a menu on the right button, as Terminal has.
#[derive(Default)]
struct Grid(Option<ContextMenu>);

impl App for Grid {
    fn event(&mut self, event: &UiEvent<'_>, _: &mut Ui) -> Handled {
        let taken = match (event, &mut self.0) {
            (UiEvent::Pointer(input), Some(menu)) => menu.update(input),
            (UiEvent::Pointer(_), None) => {
                want(Shape::Text);
                return Handled::NoChange;
            }
            (UiEvent::Key(key), Some(menu)) => menu.key(key),
            (UiEvent::SecondaryPress { x, y }, None) => {
                let items = vec![MenuItem::new(b"Copy", 1, Shortcut::NONE)];
                self.0 = Some(ContextMenu::open(items, (*x, *y), Rect::new(0, 0, 400, 300), Theme::active()));
                return Handled::Redraw;
            }
            (UiEvent::WindowFocus(false), Some(_)) => MenuEvent::Closed,
            _ => MenuEvent::None,
        };
        if taken != MenuEvent::None {
            self.0 = None;
        }
        Handled::Redraw
    }
    fn draw(&mut self, _: &mut Surface, _: &Theme) {}
    fn tree(&self) -> Tree {
        unreachable!("no frame is drawn")
    }
}

/// DEV-678 (4): the I-beam stayed over an open menu, and the arrow after it, until the pointer moved.
#[test]
fn a_menu_that_opens_or_closes_under_a_still_pointer_changes_its_shape() {
    let mut app = Grid::default();
    let mut runner = Runner::new(&mut app, (800, 600), 2, 1);
    runner.layout();
    let mut after = |event| {
        runner.deliver(&Delivered { serial: 1, time_ns: 1_000_000, clicks: 0, modifiers: Default::default(), num_lock: false, event });
        runner.pointer_news()
    };
    let secondary = || Event::MouseButton { button: buttons::RIGHT, pressed: true, x: 100, y: 100 };
    let press = |pressed| Event::MouseButton { button: buttons::LEFT, pressed, x: 600, y: 500 };
    let escape = Event::KeyPress { ascii: 27, keycode: 1, modifiers: Modifiers::default(), text: String::new(), repeat: false };
    assert_eq!(after(Event::MouseMove { x: 100, y: 100 }), Some(Shape::Text));
    // Escape, a press outside, and the window losing the keyboard, where the app drops the open menu.
    for close in [escape, press(true), Event::FocusLost] {
        assert_eq!(after(secondary()), Some(Shape::Arrow), "before {close:?}");
        assert_eq!(after(Event::MouseMove { x: 100, y: 100 }), None, "the menu has the pointer");
        assert_eq!(after(close.clone()), Some(Shape::Text), "{close:?}");
        assert_eq!(after(press(false)), None);
    }
}
