//! The toolkit's type beside the window title of the same look.
use libbui::Theme;

// The window chrome's look, whose title size the toolkit's type steps down from.
#[path = "../../../userspace/programs/src/bwm/look.rs"]
#[allow(dead_code)] // Only the title sizes are read here.
mod chrome;

#[test]
fn the_type_steps_down_from_the_window_title() {
    // Ruling DEV-627(2)(d): a heading is no larger than the window title of the same look, body
    // text is a step below it, and secondary text a step below body. The fixture keeps the one
    // size its drawing tests were approved with.
    for (theme, name) in [(Theme::current(), "current"), (Theme::alt(), "alt")] { // look-guard:ok: every look is checked
        let (t, title) = (theme.text, chrome::Look::named(name).expect("bwm has the look").title_size);
        assert!(t.heading <= title && t.body < t.heading && t.small < t.body, "{name}: {t:?} title {title}");
    }
}
