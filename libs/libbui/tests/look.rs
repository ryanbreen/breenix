use libbui::Theme;

// The window chrome's look, whose title size the toolkit's type steps down from.
#[path = "../../../userspace/programs/src/bwm/look.rs"]
#[allow(dead_code)] // Only the title sizes are read here.
mod chrome;

/// scripts/gui-style-guard.sh reaches the toolkit only through this: a build starts in the look
/// `BREENIX_LOOK` names, so the guard's run is not the product's look under another name.
#[test]
fn a_build_starts_in_the_look_breenix_look_names() {
    let expected = match option_env!("BREENIX_LOOK") {
        Some("alt") => Theme::alt(),
        Some("fixture") => Theme::fixture(),
        _ => Theme::current(), // look-guard:ok: the default an unset BREENIX_LOOK means
    };
    assert_eq!(format!("{:?}", Theme::active()), format!("{expected:?}"));
}

/// Ruling DEV-624: in the three looks, a heading is at least body text, labels and secondary text are
/// a step below body, and the spacing scale only grows.
#[test]
fn every_look_steps_its_type_down_and_its_spacing_up() {
    for theme in [Theme::current(), Theme::fixture(), Theme::alt()] { // look-guard:ok: every look is checked
        let t = theme.text;
        assert!(t.heading >= t.body && t.body >= t.small && t.small > 0.0, "{t:?}");
        let s = theme.space;
        assert!(0 < s.xs && s.xs < s.s && s.s < s.m && s.m < s.l && s.l < s.xl && s.xl < s.xxl, "{s:?}");
    }
    // Ruling DEV-627(2)(d): a heading is no larger than the window title of the same look, body
    // text is a step below it, and secondary text a step below body. The fixture keeps the one
    // size its drawing tests were approved with.
    for (theme, name) in [(Theme::current(), "current"), (Theme::alt(), "alt")] { // look-guard:ok: every look is checked
        let (t, title) = (theme.text, chrome::Look::named(name).expect("bwm has the look").title_size);
        assert!(t.heading <= title && t.body < t.heading && t.small < t.body, "{name}: {t:?} title {title}");
    }
}

/// A control's box holds a line of body text inside its hairlines, and a row holds the box of a
/// check box, so restyling a look cannot clip a label.
#[test]
fn every_look_fits_its_text_in_its_controls() {
    for theme in [Theme::current(), Theme::fixture(), Theme::alt()] { // look-guard:ok: every look is checked
        let line = libbui::text::text_height(&theme);
        assert!(theme.control_height >= line + 2 * (theme.border_width + theme.space.xs), "control {} line {line}", theme.control_height);
        assert!(theme.row_height >= line && theme.row_height >= theme.check_size, "row {}", theme.row_height);
        assert!(2 * theme.radius <= theme.check_size, "radius {} check {}", theme.radius, theme.check_size);
    }
}
