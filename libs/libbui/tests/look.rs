use libbui::Theme;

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
