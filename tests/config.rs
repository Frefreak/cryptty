use std::path::Path;

use cryptty::config::{Config, user_path};
use cryptty::terminal::{PALETTE, Theme};

const DEFAULT_PIXELS_AT_1_5X: f32 = if cfg!(target_os = "macos") {
    28.5
} else {
    38.0
};

#[test]
fn option_as_alt_defaults_and_explicit_modes_parse() {
    use cryptty::config::OptionAsAlt;

    assert_eq!(
        Config::parse("").unwrap().window.option_as_alt,
        OptionAsAlt::OnlyLeft,
    );
    for (name, expected) in [
        ("none", OptionAsAlt::None),
        ("only_left", OptionAsAlt::OnlyLeft),
        ("only_right", OptionAsAlt::OnlyRight),
        ("both", OptionAsAlt::Both),
    ] {
        let text = format!("window: {{option_as_alt: {name}}}");
        assert_eq!(
            Config::parse(&text).unwrap().window.option_as_alt,
            expected
        );
    }
    assert!(Config::parse("window: {option_as_alt: left}").is_err());
}

#[test]
fn agent_picker_binding_and_programs() {
    use winit::keyboard::{Key, ModifiersState as M, NamedKey};
    let default = Config::default();
    let key = Key::Character("a".into());
    let mods = M::CONTROL | M::SHIFT;
    assert!(default.keyboard.opens_agent_picker(&key, mods));
    assert!(!default.keyboard.opens_agent_picker(&key, M::CONTROL));
    assert_eq!(default.agents.programs, ["codex", "claude", "agy"]);

    let config = Config::parse(
        "keyboard:\n  bindings: [{key: F8, action: AgentPicker}]\nagents: {programs: []}",
    ).unwrap();
    assert!(!config.keyboard.opens_agent_picker(&key, mods));
    assert!(
        config
            .keyboard
            .opens_agent_picker(&Key::Named(NamedKey::F8), M::empty())
    );
    assert!(config.agents.programs.is_empty());
    assert!(Config::parse("agents: {monitor: [codex]}").is_err());
}

#[test]
fn keyboard_bindings_match_exact_modifiers_and_preserve_escape_bytes() {
    use winit::keyboard::{Key, ModifiersState as M, NamedKey};
    let config = Config::parse(
        r#"
keyboard:
  bindings:
    - {key: Enter, modifiers: [Shift], text: "old"}
    - {key: Enter, modifiers: [Shift], text: "\u001b\r"}
    - {key: v, modifiers: [Control, Shift], text: "paste override"}
    - {key: F1, text: ""}
    - {key: 中, text: "文"}
"#,
    )
    .unwrap();
    let enter = Key::Named(NamedKey::Enter);
    assert_eq!(config.keyboard.text_for(&enter, M::SHIFT), Some("\x1b\r"));
    assert_eq!(config.keyboard.text_for(&enter, M::empty()), None);
    assert_eq!(
        config.keyboard.text_for(&enter, M::SHIFT | M::CONTROL),
        None
    );
    assert_eq!(
        config
            .keyboard
            .text_for(&Key::Character("v".into()), M::SHIFT | M::CONTROL),
        Some("paste override")
    );
    assert_eq!(
        config
            .keyboard
            .text_for(&Key::Named(NamedKey::F1), M::empty()),
        Some("")
    );
    assert_eq!(
        config
            .keyboard
            .text_for(&Key::Character("中".into()), M::empty()),
        Some("文")
    );
    assert!(
        Config::default()
            .keyboard
            .text_for(&enter, M::SHIFT)
            .is_none()
    );
}

#[test]
fn keyboard_bindings_reject_unknown_keys_modifiers_and_fields() {
    for binding in [
        "{key: Entter, text: x}",
        "{key: '', text: x}",
        "{key: Enter, modifiers: [Shfit], text: x}",
        "{key: Enter, modifiers: Shift, text: x}",
        "{key: Enter, modifiers: [Shift]}",
        "{key: Enter, text: x, typo: true}",
    ] {
        assert!(
            Config::parse(&format!("keyboard: {{bindings: [{binding}]}}"))
                .is_err(),
            "Accepted invalid binding: {binding}"
        );
    }
}

struct TestDirectory(std::path::PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("cryptty-config-{}-{id}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn missing_environment_warns_and_uses_defaults() {
    const CHILD: &str = "CRYPTTY_CONFIG_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let config = Config::load().unwrap();
        assert_eq!(config.colors.theme(), Theme::default());
        assert!(!config.font.hinting);
        assert_eq!(config.font.size.pixels(1.5), DEFAULT_PIXELS_AT_1_5X);
        assert_eq!(config.window.padding.physical(1.0), (2, 2));
        return;
    }
    for empty in [false, true] {
        let mut command =
            std::process::Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "missing_environment_warns_and_uses_defaults",
            "--nocapture",
        ]);
        command.env(CHILD, "1");
        for key in ["HOME", "XDG_CONFIG_HOME"] {
            if empty {
                command.env(key, "");
            } else {
                command.env_remove(key);
            }
        }
        let output = command.output().unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("Warning: HOME and XDG_CONFIG_HOME"));
        assert!(stderr.contains("using built-in defaults"));
    }
}

#[test]
fn missing_config_is_created_with_current_defaults() {
    let directory = TestDirectory::new();
    let path = directory.path().join("nested/cryptty/cryptty.yaml");
    let loaded = Config::read(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.lines().all(|line| line.starts_with('#')));
    let saved = Config::read(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    for config in [loaded, saved] {
        assert_eq!(config.colors.theme(), Theme::default());
        assert!(!config.font.hinting);
        assert_eq!(config.font.size.pixels(1.5), DEFAULT_PIXELS_AT_1_5X);
        assert_eq!(config.window.padding.physical(1.0), (2, 2));
    }
}

#[test]
fn existing_config_is_preserved_even_when_invalid() {
    let directory = TestDirectory::new();
    let path = directory.path().join("cryptty.yaml");
    for (text, valid) in [("font: {hinting: true}\n", true), ("font: [", false)]
    {
        std::fs::write(&path, text).unwrap();
        let result = Config::read(&path);
        assert_eq!(result.is_ok(), valid);
        if let Ok(config) = result {
            assert!(config.font.hinting);
        }
        let updated = std::fs::read_to_string(&path).unwrap();
        if valid {
            assert!(updated.starts_with(text));
            assert!(!updated.contains("#   hinting:"));
            assert!(updated.contains("#   size: 19"));
            Config::read(&path).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
        } else {
            assert_eq!(updated, text);
        }
    }
}

#[test]
fn config_directory_errors_are_reported() {
    let directory = TestDirectory::new();
    let parent = directory.path().join("file");
    std::fs::write(&parent, "occupied").unwrap();
    assert!(Config::read(&parent.join("cryptty.yaml")).is_err());
}

#[test]
fn simultaneous_startups_append_defaults_once() {
    for existing in [false, true] {
        let directory = TestDirectory::new();
        let path = directory.path().join("cryptty.yaml");
        if existing {
            std::fs::write(&path, "font: {size: 24}\n").unwrap();
        }
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    let config = Config::read(path).unwrap();
                    let pixels = if !existing {
                        DEFAULT_PIXELS_AT_1_5X
                    } else if cfg!(target_os = "macos") {
                        36.0
                    } else {
                        48.0
                    };
                    assert_eq!(config.font.size.pixels(1.5), pixels);
                });
            }
        });
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text.matches("#   hinting: false").count(), 1);
    }
}

#[test]
fn partial_theme_overrides_preserve_other_palette_entries() {
    let config = Config::parse(
        r##"
window:
  padding:
    x: 2
colors:
  primary:
    foreground: "#123456"
    background: "0x234567"
  normal:
    blue: "#6272a4"
  bright:
    red: "#ABCDEF"
"##,
    )
    .unwrap();
    let theme = config.colors.theme();
    assert_eq!(theme.foreground, 0x123456);
    assert_eq!(theme.background, 0x234567);
    assert_eq!(theme.cursor, theme.foreground);
    assert_eq!(theme.palette[4], 0x6272a4);
    assert_eq!(theme.palette[9], 0xabcdef);
    for i in (0..16).filter(|i| *i != 4 && *i != 9) {
        assert_eq!(theme.palette[i], PALETTE[i]);
    }
    assert_eq!(config.window.padding.physical(1.25), (2, 2));
    assert_eq!(config.window.padding.physical(2.0), (4, 4));
    for empty in ["", "# Comment-only file", "{}"] {
        assert_eq!(
            Config::parse(empty).unwrap().colors.theme(),
            Theme::default()
        );
    }
}

#[test]
fn malformed_colors_padding_and_unknown_keys_report_errors() {
    for color in ["123456", "#12345", "#1234567", "#-12345", "#aabbgg"] {
        let text = format!("colors:\n  primary:\n    foreground: '{color}'");
        assert!(Config::parse(&text).is_err(), "{color}");
    }
    for text in [
        "window: {padding: {x: -1}}",
        "window: {padding: {x: 65536}}",
        "window: {padding: {x: 1.5}}",
        "window: {padding: {x: '2'}}",
        "window: {paddding: 2}",
        "colors: {primary: {foregound: '#123456'}}",
        "colors: {normal: {blu: '#123456'}}",
        "colors: {unknown: 1}",
        "font: {sizes: 20}",
        "font: {hinting: 'false'}",
        "font: {hinting: 1}",
        "window: [1, 2]",
        "window: {padding: {x: 1, x: 2}}",
        "{}\n---\n{}",
    ] {
        assert!(Config::parse(text).is_err(), "{text}");
    }
}

#[test]
fn font_size_uses_points_and_scales_with_the_display() {
    let cases = if cfg!(target_os = "macos") {
        [("12", 12.0), ("11.25", 11.25), ("19", 19.0)]
    } else {
        [("12", 16.0), ("11.25", 15.0), ("19.5", 26.0)]
    };
    for (value, pixels) in cases {
        let config =
            Config::parse(&format!("font: {{size: {value}}}")).unwrap();
        assert_eq!(config.font.size.pixels(1.0), pixels);
        assert_eq!(config.font.size.pixels(2.0), pixels * 2.0);
    }
    for value in ["0", "-1", ".nan", ".inf", "-.inf", "'19'", "true"] {
        assert!(Config::parse(&format!("font: {{size: {value}}}")).is_err());
    }
    let config = Config::parse("window: {padding: {x: 0, y: 0}}").unwrap();
    assert_eq!(config.window.padding.physical(2.0), (0, 0));
}

#[test]
fn config_path_uses_only_the_user_directory() {
    assert_eq!(
        user_path(Some("/user/config".into()), Some("/user/home".into()))
            .unwrap(),
        Path::new("/user/config/cryptty/cryptty.yaml"),
    );
    for xdg in [None, Some("".into())] {
        assert_eq!(
            user_path(xdg, Some("/user/home".into())).unwrap(),
            Path::new("/user/home/.config/cryptty/cryptty.yaml"),
        );
    }
    assert!(user_path(Some("relative".into()), Some("/home".into())).is_err());
    assert!(user_path(None, Some("relative".into())).is_err());
    assert!(user_path(None, None).is_err());
}

#[test]
fn font_hinting_accepts_boolean_overrides() {
    assert!(!Config::parse("").unwrap().font.hinting);
    assert!(Config::parse("font: {hinting: true}").unwrap().font.hinting);
    assert!(
        !Config::parse("font: {hinting: false}")
            .unwrap()
            .font
            .hinting
    );
}

#[test]
fn font_family_is_configurable_and_defaults_to_fantasque() {
    let default = Config::parse("").unwrap();
    assert_eq!(default.font.family, "FantasqueSansM Nerd Font Mono");
    let config = Config::parse("font: {family: Menlo}").unwrap();
    assert_eq!(config.font.family, "Menlo");
    assert_eq!(config.font.size.pixels(1.5), DEFAULT_PIXELS_AT_1_5X);
    assert!(Config::parse("font: {family: [Menlo]}").is_err());
}

#[test]
fn font_mappings_accept_multiple_disjoint_ranges() {
    let config = Config::parse(
        r#"
font:
  codepoint_map:
    - ranges: ["U+23CE", "U+25B2-U+25BC", "U+10FFFF"]
      family: " DejaVu Sans Mono "
    - ranges: ["U+2580-U+259F"]
      family: Menlo
"#,
    )
    .unwrap();
    let maps = &config.font.codepoint_map;
    assert_eq!(maps.len(), 2);
    assert_eq!(maps[0].family(), "DejaVu Sans Mono");
    for ch in ['⏎', '▲', '▼', '\u{10ffff}'] {
        assert!(maps[0].contains(ch), "{ch:?}");
    }
    for ch in ['A', '█', '░'] {
        assert!(!maps[0].contains(ch), "{ch:?}");
    }
    assert!(maps[1].contains('█'));
    assert!(maps[1].contains('░'));
    assert!(!maps[1].contains('⏎'));
    assert!(
        Config::parse("font: {codepoint_map: []}")
            .unwrap()
            .font
            .codepoint_map
            .is_empty()
    );
}

#[test]
fn invalid_font_mapping_ranges_are_rejected_during_parsing() {
    for range in [
        "",
        "23CE",
        "U+",
        "U+-1",
        "U+nope",
        "U+110000",
        "U+D800",
        "U+DFFF",
        "U+25BC-U+25B2",
        "U+0041-U+D800",
        "U++0041",
        "U+0041-U+0042-U+0043",
    ] {
        let yaml = format!(
            "font: {{codepoint_map: [{{ranges: [{range:?}], family: Menlo}}]}}"
        );
        assert!(Config::parse(&yaml).is_err(), "{range}");
    }
    for mapping in [
        "{ranges: [], family: Menlo}",
        "{ranges: ['U+0041'], family: '  '}",
        "{ranges: ['U+0041'], family: [Menlo]}",
        "{ranges: 'U+0041', family: Menlo}",
        "{ranges: ['U+0041'], familiy: Menlo}",
        "{ranges: ['U+0041']}",
    ] {
        let yaml = format!("font: {{codepoint_map: [{mapping}]}}");
        assert!(Config::parse(&yaml).is_err(), "{mapping}");
    }
}

#[test]
fn omitted_font_mappings_leave_fallback_selection_unrestricted() {
    for text in [
        "",
        "font: {}",
        "font: {fallback: ['LXGW WenKai GB Screen']}",
        "font: {codepoint_map: []}",
    ] {
        let config = Config::parse(text).unwrap();
        assert!(config.font.codepoint_map.is_empty(), "{text}");
    }
}

#[test]
fn mapping_comments_do_not_enable_implicit_mappings() {
    let directory = TestDirectory::new();
    let path = directory.path().join("cryptty.yaml");
    for text in [
        "font:\n  size: 21\n  # codepoint_map: []\n",
        "# font:\n#   codepoint_map: []\n",
        "font:\n  # codepoint_map:\n  # - family: LXGW WenKai Mono Screen\n  #   ranges: [U+2E80-U+9FFF]\n",
    ] {
        std::fs::write(&path, text).unwrap();
        assert!(Config::read(&path).unwrap().font.codepoint_map.is_empty());
        let updated = std::fs::read_to_string(&path).unwrap();
        assert!(Config::read(&path).unwrap().font.codepoint_map.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
    }
}

#[test]
fn vim_entry_defaults_and_custom_bindings_follow_keymap_precedence() {
    use winit::keyboard::{Key, ModifiersState as M, NamedKey};
    let default_key = Key::Character("j".into());
    let default_mods = M::CONTROL | M::SHIFT;
    let default = Config::default().keyboard;
    assert!(default.enters_vim(&default_key, default_mods));
    assert!(!default.enters_vim(&default_key, M::CONTROL));
    assert_eq!(default.text_for(&default_key, default_mods), None);

    let keyboard = Config::parse(
        r#"
keyboard:
  bindings:
    - {key: Enter, modifiers: [Shift], text: "\r"}
"#,
    )
    .unwrap()
    .keyboard;
    assert!(keyboard.enters_vim(&default_key, default_mods));

    let keyboard = Config::parse(
        r#"
keyboard:
  bindings:
    - {key: F6, modifiers: [Alt], action: VimMode}
    - {key: k, modifiers: [Control], action: VimMode}
    - {key: k, modifiers: [Control], text: ""}
"#,
    )
    .unwrap()
    .keyboard;
    assert!(keyboard.enters_vim(&Key::Named(NamedKey::F6), M::ALT));
    assert!(!keyboard.enters_vim(&Key::Named(NamedKey::F6), M::empty()));
    assert!(!keyboard.enters_vim(&default_key, default_mods));
    let k = Key::Character("k".into());
    assert!(!keyboard.enters_vim(&k, M::CONTROL));
    assert_eq!(keyboard.text_for(&k, M::CONTROL), Some(""));

    let keyboard = Config::parse(
        r#"
keyboard:
  bindings:
    - {key: j, modifiers: [Control, Shift], text: ""}
"#,
    )
    .unwrap()
    .keyboard;
    assert!(!keyboard.enters_vim(&default_key, default_mods));
    assert_eq!(keyboard.text_for(&default_key, default_mods), Some(""));

    let keyboard = Config::parse(
        r#"
keyboard:
  bindings:
    - {key: j, modifiers: [Control, Shift], text: "x"}
    - {key: j, modifiers: [Control, Shift], action: VimMode}
"#,
    )
    .unwrap()
    .keyboard;
    assert!(keyboard.enters_vim(&default_key, default_mods));
    assert_eq!(keyboard.text_for(&default_key, default_mods), None);
}

#[test]
fn bindings_require_one_supported_output() {
    for binding in [
        "{key: j}",
        "{key: j, text: x, action: VimMode}",
        "{key: j, action: Unknown}",
        "{key: j, action: 1}",
    ] {
        assert!(
            Config::parse(&format!("keyboard: {{bindings: [{binding}]}}"))
                .is_err(),
            "accepted invalid binding: {binding}"
        );
    }
}

#[test]
fn opacity_and_blur_defaults_ranges_and_types() {
    let config = Config::parse("").unwrap();
    assert_eq!(config.window.opacity.get(), 1.0);
    assert!(!config.window.blur);
    for value in ["0", "0.8", "1"] {
        let config =
            Config::parse(&format!("window: {{opacity: {value}, blur: true}}"))
                .unwrap();
        assert_eq!(config.window.opacity.get(), value.parse::<f32>().unwrap());
        assert!(config.window.blur);
    }
    for value in ["-0.1", "1.1", ".nan", ".inf", "-.inf", "'0.8'", "true"] {
        assert!(
            Config::parse(&format!("window: {{opacity: {value}}}")).is_err()
        );
    }
    assert!(Config::parse("window: {blur: 7}").is_err());
}

#[test]
fn opengl_format_defaults_to_float_and_rejects_unknown_values() {
    use cryptty::config::OpenGlColorFormat;

    assert_eq!(
        Config::parse("").unwrap().window.opengl_color_format,
        OpenGlColorFormat::Rgba16f,
    );
    for (name, expected) in [
        ("rgba8", OpenGlColorFormat::Rgba8),
        ("rgba16f", OpenGlColorFormat::Rgba16f),
    ] {
        let text = format!("window: {{opengl_color_format: {name}}}");
        assert_eq!(
            Config::parse(&text).unwrap().window.opengl_color_format,
            expected,
        );
    }
    assert!(Config::parse("window: {opengl_color_format: rgba32}").is_err());
}

#[test]
fn font_embolden_defaults_to_zero_and_accepts_bounded_pixel_values() {
    assert_eq!(Config::parse("").unwrap().font.embolden.pixels(), 0.0);
    for value in [0.0, 0.15, 1.0] {
        let config =
            Config::parse(&format!("font: {{embolden: {value}}}")).unwrap();
        assert_eq!(config.font.embolden.pixels(), value);
    }
    for value in ["-0.1", "1.01", ".nan", ".inf", "true", "heavy"] {
        assert!(
            Config::parse(&format!("font: {{embolden: {value}}}")).is_err()
        );
    }
}

#[test]
fn local_config_merges_nested_fields_and_replaces_lists() {
    let directory = TestDirectory::new();
    let path = directory.path().join("cryptty.yaml");
    let local = directory.path().join("cryptty.local.yaml");
    std::fs::write(
        &path,
        concat!(
            "font: {size: 14, family: Shared, fallback: [A, B]}\n",
            "window: {padding: {x: 3, y: 4}, opacity: 0.8}\n",
            "keyboard: {bindings: [{key: F1, text: shared}]}\n",
        ),
    )
    .unwrap();
    Config::read(&path).unwrap();
    let base = std::fs::read_to_string(&path).unwrap();
    let overrides = concat!(
        "font: {size: 17, fallback: [Local]}\n",
        "window: {padding: {x: 7}}\n",
        "keyboard: {bindings: []}\n",
    );
    std::fs::write(&local, overrides).unwrap();
    let config = Config::read(&path).unwrap();
    assert_eq!(
        config.font.size.pixels(1.0),
        Config::parse("font: {size: 17}")
            .unwrap()
            .font
            .size
            .pixels(1.0)
    );
    assert_eq!(config.font.family, "Shared");
    assert_eq!(config.font.fallback, ["Local"]);
    assert_eq!(config.window.padding.x, 7);
    assert_eq!(config.window.padding.y, 4);
    assert_eq!(config.window.opacity.get(), 0.8);
    assert_eq!(
        config.keyboard.text_for(
            &winit::keyboard::Key::Named(winit::keyboard::NamedKey::F1),
            winit::keyboard::ModifiersState::empty(),
        ),
        None
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), base);
    assert_eq!(std::fs::read_to_string(&local).unwrap(), overrides);
}

#[test]
fn optional_local_config_is_reread_and_can_be_removed() {
    let directory = TestDirectory::new();
    let path = directory.path().join("cryptty.yaml");
    let local = directory.path().join("cryptty.local.yaml");
    std::fs::write(&path, "font: {family: Shared}").unwrap();
    assert_eq!(Config::read(&path).unwrap().font.family, "Shared");
    assert!(!local.exists());
    for text in ["", "# local settings\n", "{}", "null"] {
        std::fs::write(&local, text).unwrap();
        assert_eq!(Config::read(&path).unwrap().font.family, "Shared");
        assert_eq!(std::fs::read_to_string(&local).unwrap(), text);
    }
    for family in ["First", "Second"] {
        std::fs::write(&local, format!("font: {{family: {family}}}")).unwrap();
        assert_eq!(Config::read(&path).unwrap().font.family, family);
    }
    std::fs::remove_file(local).unwrap();
    assert_eq!(Config::read(&path).unwrap().font.family, "Shared");
}

#[test]
fn local_config_applies_when_base_is_missing_or_empty() {
    for base in [None, Some(""), Some("# shared defaults\n")] {
        let directory = TestDirectory::new();
        let path = directory.path().join("cryptty.yaml");
        if let Some(base) = base {
            std::fs::write(&path, base).unwrap();
        }
        let local = directory.path().join("cryptty.local.yaml");
        std::fs::write(&local, "font: {family: Local}").unwrap();
        assert_eq!(Config::read(&path).unwrap().font.family, "Local");
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .lines()
                .all(|line| line.starts_with('#'))
        );
    }
}

#[test]
fn invalid_local_config_reports_its_path_and_preserves_files() {
    let directory = TestDirectory::new();
    let path = directory.path().join("cryptty.yaml");
    let local = directory.path().join("cryptty.local.yaml");
    Config::read(&path).unwrap();
    let base = std::fs::read_to_string(&path).unwrap();
    for text in [
        "font: [",
        "font: {size: 0}",
        "font: {szie: 17}",
        "font: null",
        "[]",
        "font: {size: 17, size: 18}",
    ] {
        std::fs::write(&local, text).unwrap();
        let error = Config::read(&path).unwrap_err();
        assert!(format!("{error:#}").contains("cryptty.local.yaml"));
        assert_eq!(std::fs::read_to_string(&local).unwrap(), text);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), base);
    }
    std::fs::remove_file(&local).unwrap();
    std::fs::create_dir(&local).unwrap();
    assert!(
        format!("{:#}", Config::read(&path).unwrap_err())
            .contains("Cannot read local config")
    );
}

#[test]
fn command_output_limits_and_key_are_configurable() {
    use winit::keyboard::{Key, ModifiersState as M};
    let cfg = Config::parse("").unwrap();
    assert_eq!(
        (cfg.command_output.max_lines, cfg.command_output.max_bytes),
        (100, 16384)
    );
    assert!(cfg.keyboard.copies_command_output(
        &Key::Character("o".into()),
        M::CONTROL | M::SHIFT
    ));
    let cfg = Config::parse("command_output: {max_lines: 2, max_bytes: 12}\nkeyboard:\n  bindings: [{key: F8, modifiers: [], action: CopyCommandOutput}]").unwrap();
    assert_eq!(
        (cfg.command_output.max_lines, cfg.command_output.max_bytes),
        (2, 12)
    );
    assert!(cfg.keyboard.copies_command_output(
        &Key::Named(winit::keyboard::NamedKey::F8),
        M::empty()
    ));
    assert!(!cfg.keyboard.copies_command_output(
        &Key::Character("o".into()),
        M::CONTROL | M::SHIFT
    ));
}

#[test]
fn media_hints_can_be_rebound_without_changing_copy_output() {
    use winit::keyboard::{Key, ModifiersState as M};
    let mods = M::CONTROL | M::SHIFT;
    let cfg = Config::parse("").unwrap();
    assert!(cfg.keyboard.enters_media(&Key::Character("e".into()), mods));
    assert!(
        cfg.keyboard
            .copies_command_output(&Key::Character("o".into()), mods)
    );
    let cfg =
        Config::parse("keyboard:\n  bindings: [{key: x, action: MediaHints}]")
            .unwrap();
    assert!(!cfg.keyboard.enters_media(&Key::Character("e".into()), mods));
    assert!(
        cfg.keyboard
            .enters_media(&Key::Character("x".into()), M::empty())
    );
}
