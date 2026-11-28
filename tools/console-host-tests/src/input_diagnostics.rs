//! The host console has no guest renderer thread. The keyboard harness still
//! uses the production lane representation for its host-keyboard consumer.
#[path = "../../../kernel/src/input/host/progress.rs"]
#[allow(dead_code)]
mod progress;

pub mod host {
    pub mod diagnostics {
        pub use super::super::progress::Site;
        use super::super::progress::{At, Lane};

        #[allow(dead_code)] // The keyboard harness, not the library, enters this lane.
        pub static INPUT: Lane = Lane::new();

        #[allow(dead_code)] // VT effects run through this seam in the library tests.
        pub fn render_site(_: Site) -> Option<At<'static>> {
            None
        }
    }
}
