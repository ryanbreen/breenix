"""The toolkit's own geometry and theme, for host harnesses that cannot link libbui."""
from pathlib import Path
from gt710_gr_live_unwind_test import item

SRC = Path(__file__).resolve().parents[1] / 'libs/libbui/src'


def libbui(text=''):
    """A stand-in `mod libbui` for a harness's root, with `text` in it: production's Rect,
    Theme, content inset and menu bar geometry, and a scroll view at rest. The harness provides `libgfx::color::Color`."""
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
    }}
    pub mod scroll_bar {{
        pub struct ScrollBar;
        impl ScrollBar {{ {next(line for line in (SRC / 'widget/scroll_bar.rs').read_text().splitlines() if 'const DEFAULT_WIDTH' in line)} }}
    }}
    // Content that fits its view.
    pub mod scroll_view {{
        #[derive(Clone, Copy, Debug)] pub struct ScrollView;
        impl ScrollView {{
            pub fn new(_: super::super::Rect) -> Self {{ Self }}
            pub fn with_gutter(self, _: i32) -> Self {{ self }}
            pub fn offset(&self) -> (i32, i32) {{ (0, 0) }}
        }}
    }} }}
    {text}
}}
'''
