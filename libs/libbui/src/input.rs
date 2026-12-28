/// Snapshot of mouse input state with edge detection.
#[derive(Clone, Copy, Debug)]
pub struct InputState {
    pub mouse_x: i32,
    /// Event timestamp in UI milliseconds, used for click intervals.
    pub time_ms: u64,
    pub mouse_y: i32,
    /// Left button currently held.
    pub mouse_down: bool,
    /// Left button just pressed (rising edge).
    pub mouse_pressed: bool,
    /// Left button just released (falling edge).
    pub mouse_released: bool,
}

impl InputState {
    pub fn with_time(mut self, time_ms: u64) -> Self {
        self.time_ms = time_ms;
        self
    }

    /// Construct from raw mouse_state() return values.
    ///
    /// `buttons` and `prev_buttons` are button bitmasks where bit 0 = left button.
    /// `time_ms` is the event's UI timestamp, supplied by the caller.
    pub fn from_raw(mx: i32, my: i32, buttons: u32, prev_buttons: u32, time_ms: u64) -> Self {
        let down = (buttons & 1) != 0;
        let was_down = (prev_buttons & 1) != 0;
        Self {
            time_ms,
            mouse_x: mx,
            mouse_y: my,
            mouse_down: down,
            mouse_pressed: down && !was_down,
            mouse_released: !down && was_down,
        }
    }
}

/// Events returned by widget update methods.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WidgetEvent {
    /// No interaction occurred.
    None,
    /// Widget was clicked.
    Clicked,
    /// Checkbox or toggle changed state.
    Toggled(bool),
    /// Slider or numeric input value changed.
    ValueChanged(f32),
}

/// Logical keys independent of the window-system keycode ABI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Enter,
    Escape,
    Tab,
    Space,
    Backspace,
    Insert,
    Delete,
    Char,
    PageUp,
    PageDown,
    /// A function key, by its number.
    F(u8),
}

/// A key of the number pad, for a program that does not take it for the key elsewhere that types or
/// does the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pad {
    /// What is on it, with Num Lock: a digit, an operator, a period, a comma, or `\r` for Enter.
    pub types: char,
    pub num_lock: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct KeyInput<'a> {
    pub key: Key,
    pub shift: bool,
    pub ctrl: bool,
    /// Option on a Mac keyboard.
    pub alt: bool,
    /// Command (the logo or Super key).
    pub logo: bool,
    pub text: &'a str,
    pub pad: Option<Pad>,
}
impl<'a> KeyInput<'a> {
    pub const fn new(key: Key) -> Self {
        Self {
            key,
            shift: false,
            ctrl: false,
            alt: false,
            logo: false,
            text: "",
            pad: None,
        }
    }
    pub const fn text(text: &'a str) -> Self {
        Self {
            key: Key::Char,
            shift: false,
            ctrl: false,
            alt: false,
            logo: false,
            text,
            pad: None,
        }
    }
    /// The same key with these modifiers held.
    pub const fn with_modifiers(mut self, shift: bool, ctrl: bool, alt: bool, logo: bool) -> Self {
        self.shift = shift;
        self.ctrl = ctrl;
        self.alt = alt;
        self.logo = logo;
        self
    }
    /// Whether Command or Control (the primary shortcut modifier) is held.
    pub const fn primary(&self) -> bool {
        self.logo || self.ctrl
    }
}

/// Routes a button sequence by stable widget identity, independent of later hit tests.
/// Call with the topmost enabled hit, then deliver the event to the returned widget.
/// Keep identities stable across layout changes; cancel when the owner is removed.
#[derive(Default, Debug)]
pub struct PointerCapture {
    owner: Option<u64>,
    held: bool,
}

impl PointerCapture {
    /// The stable pressed-widget identity, until release or cancellation.
    pub fn owner(&self) -> Option<u64> { self.owner }
    pub fn is_held(&self) -> bool { self.held }

    pub fn route(&mut self, input: &InputState, hit: Option<u64>) -> Option<u64> {
        if input.mouse_pressed {
            self.owner = hit;
            self.held = true;
        }
        if self.held {
            let owner = self.owner;
            if input.mouse_released || !input.mouse_down {
                self.cancel();
            }
            return owner;
        }
        // A release without a press observed by this router has no owner.
        if input.mouse_down || input.mouse_released { None } else { hit }
    }

    pub fn cancel(&mut self) {
        self.owner = None;
        self.held = false;
    }
}
