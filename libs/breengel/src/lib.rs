//! Breengel — Breenix Graphical Environment Library
//!
//! Client library for GUI applications on Breenix. Apps create windows via
//! Breengel, draw into GPU surfaces, and receive input events from BWM.
//!
//! # Architecture
//!
//! ```text
//! ┌──────────┐  ┌──────────┐  ┌──────────┐
//! │  bterm   │  │  bcheck  │  │  bounce  │   ← GUI apps (Breengel clients)
//! └────┬─────┘  └────┬─────┘  └────┬─────┘
//!      │             │             │
//!      └─────────────┼─────────────┘
//!                    │
//!              ┌─────┴─────┐
//!              │  Breengel │   ← This library
//!              └─────┬─────┘
//!                    │
//!         ┌──────────┼──────────┐
//!         │          │          │
//!    ┌────┴────┐ ┌───┴───┐ ┌───┴───┐
//!    │libbreenix│ │libgfx │ │libbui │
//!    │(syscalls)│ │(draw) │ │(widg.)│
//!    └─────────┘ └───────┘ └───────┘
//! ```
//!
//! # Quick Start
//!
//! This example requires Breenix and a running BWM server; host doctests compile it only.
//!
//! ```rust,no_run
//! use breengel::{Window, Event};
//!
//! let mut win = Window::new(b"My App", 400, 300).unwrap();
//! loop {
//!     // Poll for input events
//!     for event in win.poll_events() {
//!         match event {
//!             Event::KeyPress { ascii, .. } => { /* handle key */ }
//!             Event::CloseRequested => std::process::exit(0),
//!             _ => {}
//!         }
//!     }
//!     // Draw into the acquired GPU target
//!     let surface = win.surface().unwrap();
//!     surface.clear(libgfx::color::Color::BLACK);
//!     win.present().unwrap();
//! }
//! ```

mod window;
mod tree_commit;
mod event;
mod edit;
pub mod clock;
pub mod timer;
pub mod folders;
pub mod font;
pub mod look;
pub mod tree;
pub mod tree_page;

pub use window::Window;
pub use event::{buttons, keys, Delivered, Event, Modifiers};
pub use edit::{dialog_key, text_field_key};
pub use window::{Acquired, Committed, Handled};
pub use font::FontConfig;
pub use libgfx::ttf_font::CachedFont;
#[cfg(target_arch = "x86_64")]
pub use libbreenix::graphics::{WindowInputEvent, input_event_type};
pub use libgfx::color::Color;
pub use libbui::widget::tab_bar::TabBar;
pub use libbui::{InputState, Rect, Theme};

/// GPU window drawing over opaque target handles.
pub use libgfx::surface::Surface;
