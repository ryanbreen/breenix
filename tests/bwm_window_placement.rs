//! Host tests for the placement used by bwm window discovery; run with rustc --test.
#[allow(dead_code)] // Only the sizes are read here.
#[path = "../userspace/programs/src/bwm/look.rs"]
mod look;
#[path = "../userspace/programs/src/bwm/placement.rs"]
mod placement;

#[test]
fn cascaded_terminals_stay_between_the_bars() {
    for (width, height, scale) in [(2560, 1600, 2), (1280, 800, 1)] {
        let look = look::active();
        let top = look.taskbar_height * scale;
        let bottom = height - look.appbar_height * scale;
        let window = [750 + 2 * look.border_width * scale, 550 + (look.title_bar_height + 2 * look.border_width) * scale];
        for index in 0..32 {
            let (x, y) = placement::cascade_position(
                [0, top, width, bottom - top], window, scale, index,
            );
            assert!(x >= 0 && x as usize + window[0] <= width, "window {}: x={}", index, x);
            assert!(y as usize >= top && y as usize + window[1] <= bottom, "window {}: y={}", index, y);
        }
    }
}

#[test]
fn a_new_window_never_opens_on_top_of_an_open_one() {
    // Files' window on the 2560x1600 desktop. One of three closes, so the next has the last one's index.
    let desktop = [0, 56, 2560, 1400];
    let mut open: Vec<_> = (0..3).map(|i| placement::cascade_position(desktop, [1924, 1268], 2, i)).collect();
    open.remove(0);
    // The first two have no remembered place, and the others the one their title was last at,
    // where a window is still open.
    for remembered in [None, None, Some((34, 57)), Some((34, 57)), Some((34, 57)), Some((34, 57))] {
        let (x, y) = placement::open_position(desktop, [1924, 1268], 2, open.len(), remembered, &open);
        assert!(open.iter().all(|o| (o.0 - x).abs() >= 40 || (o.1 - y).abs() >= 40), "({x}, {y}) covers one of {open:?}");
        open.push((x, y));
    }
    assert_eq!(placement::open_position(desktop, [1924, 1268], 2, 3, Some((-90, 700)), &[]), (-90, 700), "a free place is kept as it was");
    // A window as large as the desktop has one place.
    assert_eq!(placement::open_position(desktop, [2560, 1400], 2, 1, None, &[(0, 56)]), (0, 56));
}

#[test]
fn exact_fit_and_oversized_windows_keep_the_top_left_accessible() {
    for size in [[1280, 736], [1500, 900], [1270, 730]] {
        for index in 0..16 {
            let (x, y) = placement::cascade_position([0, 28, 1280, 736], size, 1, index);
            assert!(x >= 0 && y >= 28);
            if size[0] >= 1280 { assert_eq!(x, 0); }
            if size[1] >= 736 { assert_eq!(y, 28); }
        }
    }
}

#[test]
fn mode_changes_keep_decorated_windows_reachable() {
    use placement::{fit, Frame, Layout, Rect};
    let look = look::active();
    let (top, bottom) = (look.taskbar_height, look.appbar_height);
    // The captured R240 EDID catalogue and the virtio catalogue, respectively.
    for catalogue in [&[(1024, 768, 1), (1280, 1024, 1), (2560, 2048, 2)][..],
                      &[(1280, 800, 1), (2560, 1600, 2)][..]] {
        for &(old_w, old_h, old_scale) in catalogue {
            let old = Layout::for_mode(old_w, old_h, old_scale);
            for &(width, height, scale) in catalogue {
                let new = Layout::for_mode(width, height, scale);
                assert_eq!(new.taskbar, Rect { x: 0, y: 0, width, height: top * scale });
                assert_eq!(new.appbar, Rect { x: 0, y: (height - bottom * scale) as i32, width, height: bottom * scale });
                assert_eq!(new.work, Rect { x: 0, y: (top * scale) as i32, width, height: height - (top + bottom) * scale });
                let decoration = [2 * look.border_width * old_scale, (look.title_bar_height + 2 * look.border_width) * old_scale];
                let size = [750 + decoration[0], 550 + decoration[1]];
                let mut positions = Vec::new();
                for index in 0..32 {
                    positions.push(placement::cascade_position([0, old.work.y as usize, old.work.width, old.work.height], size, old_scale, index));
                }
                positions.extend([(old_w as i32 - size[0] as i32, (old_h - bottom * old_scale) as i32 - size[1] as i32),
                                  (-5000, -5000), (10000, 10000)]);
                for (x, y) in positions {
                    for dimensions in [size, [old_w + width, old_h + height]] {
                        let frame = Frame { rect: Rect { x, y, width: dimensions[0], height: dimensions[1] }, decoration };
                        let result = fit(frame, new.work, [100, 80]);
                        let r = result.rect;
                        assert!(r.x >= new.work.x && r.y >= new.work.y);
                        assert!(r.x as i64 + r.width as i64 <= new.work.x as i64 + new.work.width as i64);
                        assert!(r.y as i64 + r.height as i64 <= new.work.y as i64 + new.work.height as i64);
                        assert!(r.width >= 100 + decoration[0] && r.height >= 80 + decoration[1]);
                        assert_eq!(result.decoration, decoration);
                        assert_eq!(r.width, dimensions[0].min(new.work.width));
                        assert_eq!(r.height, dimensions[1].min(new.work.height));
                        if x >= new.work.x && y >= new.work.y
                            && x as i64 + dimensions[0] as i64 <= new.work.x as i64 + new.work.width as i64
                            && y as i64 + dimensions[1] as i64 <= new.work.y as i64 + new.work.height as i64 {
                            assert_eq!(result, frame);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn minimum_content_takes_priority_when_work_area_is_too_small() {
    use placement::{fit, Frame, Rect};
    let frame = Frame { rect: Rect { x: -100, y: -100, width: 500, height: 500 }, decoration: [4, 36] };
    let work = Rect { x: 10, y: 28, width: 80, height: 100 };
    assert_eq!(fit(frame, work, [100, 80]).rect, Rect { x: 10, y: 28, width: 104, height: 116 });
}

#[test]
fn a_fitting_window_is_not_enlarged_to_the_minimum() {
    use placement::{fit, Frame, Rect};
    let frame = Frame { rect: Rect { x: 20, y: 50, width: 50, height: 70 }, decoration: [4, 36] };
    let work = Rect { x: 0, y: 28, width: 1024, height: 704 };
    assert_eq!(fit(frame, work, [100, 80]), frame);
}
