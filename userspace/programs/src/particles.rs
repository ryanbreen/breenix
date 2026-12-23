//! Bouncing particle physics in a compositor window.
#[path = "particles/scene.rs"]
mod particles;
#[path = "demos/scene.rs"]
mod scene;
#[path = "particles/sim.rs"]
mod sim;
#[path = "demos/stage.rs"]
mod stage;
#[path = "demos/status.rs"]
mod status;

fn main() -> Result<(), breengel::app::AppError> {
    stage::play(particles::Particles::new())
}
