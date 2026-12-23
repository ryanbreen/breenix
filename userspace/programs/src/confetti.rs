//! Colorful confetti driven by window pointer events.
#[path = "confetti/scene.rs"]
mod confetti;
#[path = "demos/scene.rs"]
mod scene;
#[path = "demos/stage.rs"]
mod stage;
#[path = "demos/status.rs"]
mod status;

fn main() -> Result<(), breengel::app::AppError> {
    stage::play(confetti::Confetti::new())
}
