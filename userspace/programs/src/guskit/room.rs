//! The room bwm's chrome takes, for Gus Kit's first window. Gus Kit and its host tests
//! compile this beside bwm's look; bwm, which has no use for it, leaves it out.
use super::look::Look;

impl Look {
    /// The logical width and height the bars and a window's frame take from a screen: what an
    /// app sizing its first window leaves for them.
    pub const fn chrome_room(&self) -> [u32; 2] {
        let frame = 2 * self.border_width as u32;
        [frame, (self.taskbar_height + self.appbar_height + self.title_bar_height) as u32 + frame]
    }
}
