#[path = "../userspace/programs/src/bounce/sim.rs"]
mod sim;

use sim::Simulation;

#[test]
fn initial_velocity_is_in_pixels_per_second() {
    let mut sim = Simulation::new(400, 300);
    sim.advance(16);
    // The red ball starts at (50, 40) with velocity (300, 250).
    assert_eq!((sim.spheres[0].px(), sim.spheres[0].py()), (54, 44));
}

#[test]
fn a_long_gap_advances_at_most_four_frames_without_debt() {
    let mut sim = Simulation::new(400, 300);
    sim.advance(16_000);
    assert_eq!(sim.epochs(), 4);
    sim.advance(16);
    assert_eq!(sim.epochs(), 5);
}

#[test]
fn speed_saturates_and_bound_presses_leave_velocities_unchanged() {
    let mut sim = Simulation::new(400, 300);
    for _ in 0..100 { sim.change_speed(true); }
    assert_eq!(sim.speed_pct(), 400);
    let at_max = sim.spheres.clone();
    sim.change_speed(true);
    assert_eq!(sim.spheres, at_max);
    for _ in 0..100 { sim.change_speed(false); }
    assert_eq!(sim.speed_pct(), 25);
    let at_min = sim.spheres.clone();
    sim.change_speed(false);
    assert_eq!(sim.spheres, at_min);
}

#[test]
fn empty_clicks_cap_each_sphere_at_the_fastest_launch_at_400_percent() {
    let mut sim = Simulation::new(400, 300);
    let cap_sq = (1200_i64 << 10).pow(2) + (1000_i64 << 10).pow(2);
    for click in 1..=30 {
        assert!(!sim.click(8, 8));
        for s in &sim.spheres {
            assert!(s.vx * s.vx + s.vy * s.vy <= cap_sq, "click {click}: {s:?}");
        }
    }
    // The red ball reaches the ceiling along its original (300, 250) heading.
    let red = &sim.spheres[0];
    assert!((red.vx - (1200 << 10)).abs() <= 1);
    assert!((red.vy - (1000 << 10)).abs() <= 1);
}

#[test]
fn clicks_leave_balls_already_above_the_boost_cap_unchanged() {
    let mut sim = Simulation::new(400, 300);
    for _ in 0..5 {
        assert!(!sim.click(8, 8));
    }
    for _ in 0..10 {
        sim.change_speed(true);
    }
    assert_eq!(sim.speed_pct(), 400);
    let before = sim.spheres.clone();
    assert!(!sim.click(8, 8));
    for (ball, prior) in sim.spheres.iter().zip(&before) {
        assert_eq!((ball.vx, ball.vy), (prior.vx, prior.vy));
    }
}

#[test]
fn empty_clicks_keep_squared_speeds_representable_in_i64() {
    let mut sim = Simulation::new(400, 300);
    for _ in 0..30 {
        assert!(!sim.click(8, 8));
    }
    for s in &sim.spheres {
        let speed_sq = i128::from(s.vx).pow(2) + i128::from(s.vy).pow(2);
        assert!(speed_sq <= i128::from(i64::MAX));
    }
}

#[test]
fn impelling_one_sphere_leaves_the_others_unchanged() {
    let mut sim = Simulation::new(400, 300);
    let before = sim.spheres.clone();
    let (x, y) = (sim.spheres[0].px(), sim.spheres[0].py());
    assert!(sim.click(x, y));
    assert_ne!(sim.spheres[0], before[0]);
    assert_eq!(&sim.spheres[1..], &before[1..]);
}

#[test]
fn epochs_remain_bounded_after_resize() {
    let mut sim = Simulation::new(400, 300);
    for _ in 0..600 { sim.advance(16); }
    assert!(sim.all_inside());
    sim.resize(200, 150);
    for _ in 0..600 { sim.advance(16); }
    assert!(sim.all_inside());
}

#[test]
fn advance_carries_fractional_epochs_and_caps_work() {
    let mut split = Simulation::new(400, 300);
    let mut whole = Simulation::new(400, 300);
    split.advance(15);
    assert_eq!(split.spheres, whole.spheres);
    split.advance(1);
    whole.advance(16);
    assert_eq!(whole.epochs(), 1);
    assert_eq!(split.spheres, whole.spheres);
    let mut capped = Simulation::new(400, 300);
    let mut thousand = Simulation::new(400, 300);
    capped.advance(16_000_000);
    thousand.advance(16_000);
    assert_eq!(capped.spheres, thousand.spheres);
}

#[test]
fn bounds_failure_remains_sticky() {
    let mut sim = Simulation::new(400, 300);
    sim.resize(10, 10);
    sim.advance(16);
    assert!(!sim.all_inside());
    sim.resize(400, 300);
    sim.advance(16);
    assert!(!sim.all_inside());
}
