//! Animated graphics demo.
#[path = "demo/scene.rs"]
mod demo;
#[path = "demos/scene.rs"]
mod scene;
#[path = "demos/stage.rs"]
mod stage;
#[path = "demos/status.rs"]
mod status;

fn main() -> Result<(), breengel::app::AppError> {
    stage::play(demo::Demo::new())
}
