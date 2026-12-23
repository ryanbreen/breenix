//! Bouncing rectangles demo.
#[path = "rectangles/scene.rs"]
mod rectangles;
#[path = "demos/scene.rs"]
mod scene;
#[path = "demos/stage.rs"]
mod stage;
#[path = "demos/status.rs"]
mod status;

fn main() -> Result<(), breengel::app::AppError> {
    stage::play(rectangles::Rectangles::new())
}
