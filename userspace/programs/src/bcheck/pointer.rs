//! System Check's pointer: window events in device pixels, made into libbui input in logical
//! units for the scroll bar.
use libbui::InputState;

#[derive(Default)]
pub struct Pointer {
    x: i32,
    y: i32,
    buttons: u32,
}

impl Pointer {
    fn input(&mut self, x: i32, y: i32, buttons: u32, scale: i32, time_ms: u64) -> InputState {
        let before = self.buttons;
        (self.x, self.y, self.buttons) = (x, y, buttons);
        let scale = scale.max(1);
        InputState::from_raw(x / scale, y / scale, buttons, before, time_ms)
    }

    /// The pointer moved to device pixel (`x`, `y`).
    pub fn moved(&mut self, x: i32, y: i32, scale: i32, time_ms: u64) -> InputState {
        self.input(x, y, self.buttons, scale, time_ms)
    }

    /// The left button went down or up at device pixel (`x`, `y`).
    pub fn left(&mut self, pressed: bool, x: i32, y: i32, scale: i32, time_ms: u64) -> InputState {
        let buttons = if pressed { self.buttons | 1 } else { self.buttons & !1 };
        self.input(x, y, buttons, scale, time_ms)
    }

    /// The compositor took the pointer away: the button is up, with no release to act on.
    pub fn cancel(&mut self, scale: i32, time_ms: u64) -> InputState {
        self.buttons = 0;
        let scale = scale.max(1);
        InputState::from_raw(self.x / scale, self.y / scale, 0, 0, time_ms)
    }
}
