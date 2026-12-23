//! Independent literal oracle for the widget scene, separate from producer geometry.
pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 400;
/// The menu bar under the fixture look (DEV-645): a 36-unit bar, its first row at y 43 to 79.
pub const MENU: [i32; 4] = [0, 0, 640, 36];
pub const ENTRY: [i32; 4] = [20, 42, 240, 28];
pub const SUBMIT: [i32; 4] = [280, 42, 100, 28];
pub const DISABLED: [i32; 4] = [400, 42, 120, 28];
pub const CHECKBOX: [i32; 4] = [20, 90, 180, 24];
pub const SLIDER: [i32; 4] = [220, 90, 240, 24];
pub const LIST: [i32; 4] = [20, 150, 200, 100];
pub const TABS: [i32; 4] = [260, 150, 300, 24];
pub const TERMINAL: [i32; 4] = [280, 210, 32, 32];
pub const STATUS: [i32; 4] = [260, 270, 100, 24];
pub const ROW_HEIGHT: i32 = 20;
pub const LIST_ITEMS: usize = 20;
pub const CELL_WIDTH: i32 = 8;
pub const CELL_HEIGHT: i32 = 16;
