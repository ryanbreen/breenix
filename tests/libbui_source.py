"""The toolkit's own geometry and theme, for host harnesses that cannot link libbui."""
from pathlib import Path
from gt710_gr_live_unwind_test import item

SRC = Path(__file__).resolve().parents[1] / 'libs/libbui/src'


def libbui(text=''):
    """A stand-in `mod libbui` for a harness's root, with `text` in it: production's Rect,
    Theme, content inset and menu bar geometry. The harness provides `libgfx::color::Color`."""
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
    pub mod widget {{ pub mod menu_bar {{
        #[path = "{SRC / 'widget/menu_metrics.rs'}"] mod metrics;
        pub use metrics::*;
    }} }}
    {text}
}}
'''
