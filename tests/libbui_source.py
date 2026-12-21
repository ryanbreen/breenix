"""The toolkit's own geometry and theme, for host harnesses that cannot link libbui."""
from pathlib import Path
import re
from gt710_gr_live_unwind_test import item

SRC = Path(__file__).resolve().parents[1] / 'libs/libbui/src'


def libbui(text=''):
    """A stand-in `mod libbui` for a harness's root, with `text` in it: production's Rect,
    Theme, content inset and menu bar height. The harness provides `libgfx::color::Color`."""
    height = re.search(r'pub const MENU_BAR_HEIGHT:[^\n]+', (SRC / 'widget/menu_bar.rs').read_text()).group()
    return f'''
#[allow(dead_code)]
pub mod libbui {{
    #[path = "{SRC / 'rect.rs'}"] pub mod rect;
    #[path = "{SRC / 'theme.rs'}"] pub mod theme;
    pub use rect::Rect;
    pub use theme::Theme;
    pub mod layout {{
        use super::{{Rect, Theme}};
        {item((SRC / 'layout.rs').read_text(), 'pub fn content_rect(')}
    }}
    pub mod widget {{ pub mod menu_bar {{ {height} }} }}
    {text}
}}
'''
