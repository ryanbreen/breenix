#[path = "../userspace/programs/src/bounce/fps.rs"]
mod fps;

// `bounce_animation_test.py` checks that only drawn frames count.
#[test]
fn fps_measures_presentations_over_elapsed_time() {
    let mut counter = fps::FpsCounter::new(0);
    for frame in 1..=62 {
        let now = if frame == 62 { 1000 } else { frame * 16 };
        counter.tick(now);
    }
    assert_eq!(counter.display_fps, 1000 * 62 / 1000);
}
