#[path = "../userspace/programs/src/bwm/settings.rs"]
pub mod settings;

use settings::{with_display, Settings};

#[test]
fn settings_are_read_from_their_lines() {
    let valid = Settings::parse("# mine\n\nfont.size=12\nclock.visible=false\ndisplay.mode=1920x1080\ndisplay.scale=2\nclock.24-hour=true\nlook=alt\nappearance=light\n");
    assert_eq!(valid, Settings { font_size: 12.0, clock_visible: false, display_mode: Some((1920, 1080)), display_scale: Some(2),
        look: Some("alt".into()), light: true, warnings: Vec::new() });
    assert_eq!(Settings::parse("display.scale=1\n").display_scale, Some(1));
    assert_eq!(Settings::parse(""), Settings::default());
}

/// #2799: one typo used to leave no desktop.
#[test]
fn a_bad_line_costs_only_itself_and_is_named() {
    let good = "clock.visible=false\ndisplay.scale=2\n";
    for bad in ["unknown=1", "font.szie=12", "font.size = 12", "font.size", "font.size=NaN", "font.size=0", "font.size=12pt", "clock.24-hour=on",
        "display.mode=1024x", "display.mode=0x768", "display.mode= 1024x768", "display.mode=1024x768 ", "display.mode=1024X768",
        "display.mode=4294967296x768", "display.mode=+1x768", "clock.visible=true", "appearance=grey", "display.scale=1"] {
        // After the good lines, and as a last line without its end.
        for text in [format!("{good}{bad}\n"), format!("{good}{bad}")] {
            let parsed = Settings::parse(&text);
            assert_eq!((parsed.warnings.len(), parsed.clock_visible, parsed.display_scale, parsed.display_mode), (1, false, Some(2), None), "{bad:?}");
            assert_eq!(parsed.font_size, 14.0, "{bad:?}");
            assert!(parsed.warnings[0].starts_with("line 3 ") && parsed.warnings[0].ends_with(bad), "{:?}", parsed.warnings);
        }
    }
    // A line that was passed over does not count as the setting's first.
    let parsed = Settings::parse("display.scale=3\ndisplay.scale=2");
    assert_eq!((parsed.display_scale, parsed.warnings.len()), (Some(2), 1));
}

#[test]
fn a_file_that_cannot_be_read_as_text_keeps_its_good_lines() {
    let root = std::env::temp_dir().join(format!("bwm-settings-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("bwm.conf");
    std::fs::write(&path, b"look=\xff\nfont.size=12\n").unwrap();
    assert_eq!(Settings::load(&path).font_size, 12.0);
    // The directory in place of a file.
    let unread = Settings::load(&root);
    assert_eq!((unread.font_size, unread.warnings.len()), (14.0, 1));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn display_updates_preserve_other_lines_byte_for_byte() {
    let original = "# configuration\r\nfont.size=12\n\nclock.visible=false\r\ndisplay.mode=800x600\ndisplay.scale=1\n# end\n";
    assert_eq!(with_display(original, (1920, 1080), 2), "# configuration\r\nfont.size=12\n\nclock.visible=false\r\ndisplay.mode=1920x1080\ndisplay.scale=2\n# end\n");
    assert_eq!(with_display("# untouched\nfont.size=14\n", (1024, 768), 1), "# untouched\nfont.size=14\ndisplay.mode=1024x768\ndisplay.scale=1\n");
    assert_eq!(with_display("# no newline", (640, 480), 2), "# no newline\ndisplay.mode=640x480\ndisplay.scale=2\n");
}
