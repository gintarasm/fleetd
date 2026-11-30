//! The Settings window (issue #28) in the gpui shell: it opens once, and
//! each control writes `config.toml` and takes effect without a restart.
#![cfg(target_os = "macos")]

use std::path::Path;

use fleet_gui::app::{
    AppState, SettingsWindow, TextSetting, Theme, Workspace, open_settings, open_settings_at,
    settings_window,
};
use fleet_gui::core::config::{GuiConfig, load_config};
use fleet_gui::core::cursor_blink::BlinkChoice;
use fleet_gui::core::glass::{Backdrop, GlassChoice};
use fleet_gui::core::settings::{OptionAsMeta, Section, ThemeChoice};
use fleet_gui::core::state::GuiState;
use fleet_gui::core::target::Target;
use fleet_gui::core::theme::Appearance;
use gpui::{
    AppContext, Entity, KeyUpEvent, Keystroke, Modifiers, ScrollDelta, ScrollWheelEvent,
    TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};

struct Setup {
    app: Entity<AppState>,
    ws: WindowHandle<Workspace>,
    settings: WindowHandle<SettingsWindow>,
}

fn setup(cx: &mut TestAppContext, dir: &Path, config: GuiConfig) -> Setup {
    let dir = dir.to_owned();
    let app = cx.new(|cx| AppState::without_session(Target::Local, dir, config, Theme::dark(), cx));
    cx.update(|cx| AppState::install(app.clone(), cx));
    let state = app.clone();
    let ws = cx.add_window(|window, cx| Workspace::new(state, window, cx));
    cx.update(open_settings);
    cx.run_until_parked();
    let settings = cx
        .update(|cx| settings_window(cx))
        .expect("Settings is open");
    Setup { app, ws, settings }
}

fn click(cx: &mut TestAppContext, s: &Setup, selector: &'static str) {
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.run_until_parked();
    let at = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
        .center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

fn config(cx: &mut TestAppContext, s: &Setup) -> GuiConfig {
    s.app.read_with(cx, |a, _| a.config().clone())
}

fn show(cx: &mut TestAppContext, s: &Setup, section: &'static str) {
    click(cx, s, section);
}

#[gpui::test]
fn settings_opens_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let windows = cx.update(|cx| cx.windows().len());
    assert_eq!(windows, 2, "the workspace and Settings");
    cx.update(open_settings);
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    assert_eq!(cx.update(|cx| settings_window(cx)), Some(s.settings));
    let section = s.settings.read_with(cx, |w, _| w.section()).unwrap();
    assert_eq!(
        section,
        Section::General,
        "the first section, on a first open"
    );
}

#[gpui::test]
fn font_size_applies_to_open_panes_and_is_saved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Terminal");
    click(cx, &s, "font-size-up");
    assert_eq!(config(cx, &s).font_size, 14.0);
    let pane = s.app.read_with(cx, |a, _| a.focused());
    let size = s.app.read_with(cx, |a, cx| {
        a.pane_view(pane).expect("pane").read(cx).font_size()
    });
    assert_eq!(size, 14.0, "the open pane follows at once");
    assert_eq!(load_config(dir.path()).unwrap().font_size, 14.0);
}

#[gpui::test]
fn theme_choice_overrides_the_system_appearance(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Appearance");
    click(cx, &s, "theme-Dark");
    let appearance = s.app.read_with(cx, |a, _| a.theme().appearance);
    assert_eq!(appearance, Appearance::Dark);
    click(cx, &s, "theme-Light");
    let appearance = s.app.read_with(cx, |a, _| a.theme().appearance);
    assert_eq!(appearance, Appearance::Light);
    assert!(
        std::fs::read_to_string(dir.path().join("config.toml"))
            .unwrap()
            .contains("theme = \"light\"")
    );
}

#[gpui::test]
fn window_opacity_tints_the_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Appearance");
    let before = s.app.read_with(cx, |a, _| a.theme().window.a);
    click(cx, &s, "opacity-up");
    let after = s.app.read_with(cx, |a, _| a.theme().window.a);
    assert_eq!(config(cx, &s).window_opacity, 0.86);
    assert!(after > before, "{before} -> {after}");
}

#[gpui::test]
fn glass_choice_applies_live_where_the_system_has_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let backdrop = |cx: &mut TestAppContext| s.ws.read_with(cx, |w, _| w.backdrop()).unwrap();
    show(cx, &s, "settings-section-Appearance");
    let before = backdrop(cx);
    assert!(
        matches!(before, Backdrop::Blur | Backdrop::Opaque),
        "off by default: {before:?}"
    );
    click(cx, &s, "glass-Sidebar and bar");
    let c = config(cx, &s);
    if c.glass == GlassChoice::Chrome {
        // macOS 26 without Reduce Transparency: the control is live.
        assert_eq!(backdrop(cx), Backdrop::GlassChrome);
        assert_eq!(load_config(dir.path()).unwrap().glass, GlassChoice::Chrome);
        click(cx, &s, "glass-Window");
        assert_eq!(backdrop(cx), Backdrop::GlassWindow);
        click(cx, &s, "glass-Off");
        assert_eq!(backdrop(cx), Backdrop::Blur);
        assert_eq!(load_config(dir.path()).unwrap().glass, GlassChoice::Off);
    } else {
        // No glass here, or Reduce Transparency: the control is inert.
        assert_eq!(c.glass, GlassChoice::Off);
        assert_eq!(backdrop(cx), before);
    }
}

#[gpui::test]
fn motion_override_beats_the_system_setting(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-General");
    click(cx, &s, "motion-Reduced");
    assert!(s.ws.read_with(cx, |w, _| w.reduces_motion()).unwrap());
    click(cx, &s, "motion-Full");
    assert!(!s.ws.read_with(cx, |w, _| w.reduces_motion()).unwrap());
}

#[gpui::test]
fn switches_toggle_their_settings(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-General");
    click(cx, &s, "switch-confirm-kill");
    click(cx, &s, "switch-notifications");
    let c = config(cx, &s);
    assert!(!c.confirm_kill && c.notifications);
    let saved = load_config(dir.path()).unwrap();
    assert!(!saved.confirm_kill && saved.notifications);
    click(cx, &s, "switch-confirm-kill");
    assert!(config(cx, &s).confirm_kill);
}

#[gpui::test]
fn focus_mode_and_celebration_switches_start_off_and_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-General");
    let c = config(cx, &s);
    assert!(!c.focus_mode && !c.celebrate);
    click(cx, &s, "switch-focus-mode");
    click(cx, &s, "switch-celebrate");
    let c = config(cx, &s);
    assert!(c.focus_mode && c.celebrate);
    let saved = load_config(dir.path()).unwrap();
    assert!(saved.focus_mode && saved.celebrate);
}

#[gpui::test]
fn text_fields_apply_on_return_and_when_they_lose_focus(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Agents");
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.update(|window, _| window.activate_window());
    let view = s.settings.root(&mut vcx).unwrap();

    // Return applies the focused field.
    vcx.update(|window, cx| {
        view.update(cx, |w, cx| {
            w.set_field_text(
                TextSetting::DefaultCommand,
                "codex --model 'o 3'".into(),
                cx,
            );
            w.focus_field(TextSetting::DefaultCommand, window, cx);
        });
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let c = s.app.read_with(&vcx, |a, _| a.config().clone());
    assert_eq!(c.default_command, ["codex", "--model", "o 3"]);

    // Moving to another field applies the one left.
    vcx.update(|window, cx| {
        view.update(cx, |w, cx| {
            w.focus_field(TextSetting::DefaultDir, window, cx);
            w.set_field_text(TextSetting::DefaultDir, "  ~/work ".into(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        view.update(cx, |w, cx| {
            w.focus_field(TextSetting::DefaultCommand, window, cx)
        });
    });
    vcx.run_until_parked();
    let c = s.app.read_with(&vcx, |a, _| a.config().clone());
    assert_eq!(c.default_dir, "~/work");
    // The field shows what was kept.
    let shown = view.read_with(&vcx, |w, cx| w.field_text(TextSetting::DefaultDir, cx));
    assert_eq!(shown, "~/work");
    assert_eq!(load_config(dir.path()).unwrap().default_dir, "~/work");
}

#[gpui::test]
fn a_command_that_does_not_parse_is_shown_not_applied(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let view = s.settings.root(cx).unwrap();
    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::DefaultCommand, "claude 'open".into(), cx);
        w.commit(TextSetting::DefaultCommand, cx);
    });
    let error = view.read_with(cx, |w, _| {
        w.field_error(TextSetting::DefaultCommand)
            .map(str::to_owned)
    });
    assert!(error.is_some_and(|e| e.contains("cannot parse")));
    assert_eq!(config(cx, &s).default_command, ["claude"]);
    assert!(!dir.path().join("config.toml").exists());
}

/// Each field keeps its own error, under it, until it is valid (#239).
#[gpui::test]
fn a_field_error_stays_until_that_field_is_valid(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Agents");
    let view = s.settings.root(cx).unwrap();
    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::DefaultCommand, "claude 'open".into(), cx);
        w.commit(TextSetting::DefaultCommand, cx);
    });
    let error = |cx: &mut TestAppContext| {
        view.read_with(cx, |w, _| {
            w.field_error(TextSetting::DefaultCommand)
                .map(str::to_owned)
        })
    };
    let bad = error(cx);
    assert!(bad.is_some());
    let drawn = |cx: &mut TestAppContext| {
        let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
        vcx.run_until_parked();
        vcx.debug_bounds("settings-error-DefaultCommand").is_some()
    };
    assert!(drawn(cx));

    // Another field applying, and a switch, leave it.
    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::DefaultDir, "~/work".into(), cx);
        w.commit(TextSetting::DefaultDir, cx);
    });
    assert_eq!(error(cx), bad);
    show(cx, &s, "settings-section-General");
    click(cx, &s, "switch-confirm-kill");
    assert!(!config(cx, &s).confirm_kill);
    assert_eq!(error(cx), bad);
    show(cx, &s, "settings-section-Agents");
    assert!(drawn(cx));

    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::DefaultCommand, "codex".into(), cx);
        w.commit(TextSetting::DefaultCommand, cx);
    });
    assert_eq!(error(cx), None);
}

#[gpui::test]
fn opening_settings_reads_edits_made_to_the_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    s.settings
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    std::fs::write(
        dir.path().join("config.toml"),
        "[gui]\nfont_size = 18\ntheme = \"dark\"\n",
    )
    .unwrap();
    cx.update(open_settings);
    cx.run_until_parked();
    let c = config(cx, &s);
    assert_eq!(
        (c.font_size, c.theme),
        (18.0, fleet_gui::core::settings::ThemeChoice::Dark)
    );
    let reopened = cx.update(|cx| settings_window(cx)).unwrap();
    assert_ne!(reopened, s.settings, "a new window");
}

#[gpui::test]
fn option_as_meta_has_a_four_way_picker(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Terminal");
    for (selector, want) in [
        ("option-as-meta-Left", OptionAsMeta::Left),
        ("option-as-meta-Right", OptionAsMeta::Right),
        ("option-as-meta-None", OptionAsMeta::None),
        ("option-as-meta-Both", OptionAsMeta::Both),
    ] {
        click(cx, &s, selector);
        assert_eq!(config(cx, &s).option_as_meta, want);
        assert_eq!(load_config(dir.path()).unwrap().option_as_meta, want);
    }
}

/// Keys pressed and released in Settings, one after another (gpui's
/// keyboard click is on key up).
fn press(cx: &mut TestAppContext, s: &Setup, keys: &str) {
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.update(|window, _| window.activate_window());
    for key in keys.split(' ') {
        vcx.simulate_keystrokes(key);
        vcx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse(key).unwrap(),
        });
        vcx.run_until_parked();
    }
}

#[gpui::test]
fn tab_reaches_the_switches_and_space_toggles_them(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-General");
    // The sidebar, then Confirm before killing.
    press(cx, &s, "tab tab space");
    assert!(!config(cx, &s).confirm_kill);
    assert!(!load_config(dir.path()).unwrap().confirm_kill);
    // Return does not click a switch.
    press(cx, &s, "enter");
    assert!(!config(cx, &s).confirm_kill);
    press(cx, &s, "tab space");
    assert!(config(cx, &s).notifications);
}

/// The sidebar is one Tab stop: ↑ and ↓ move between the sections, without
/// wrapping; ⌘[ and ⌘] do from anywhere in the window (#257).
#[gpui::test]
fn the_sidebar_moves_between_sections_with_arrows_and_cmd_brackets(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let section = |cx: &mut TestAppContext| s.settings.read_with(cx, |w, _| w.section()).unwrap();
    press(cx, &s, "tab down");
    assert_eq!(section(cx), Section::Appearance);
    press(cx, &s, "down down");
    assert_eq!(section(cx), Section::Agents);
    press(cx, &s, "up");
    assert_eq!(section(cx), Section::Terminal);
    press(cx, &s, "up up up");
    assert_eq!(section(cx), Section::General);
    // The next Tab leaves the sidebar for the section's first control.
    press(cx, &s, "tab space");
    assert!(!config(cx, &s).confirm_kill);
    press(cx, &s, "cmd-]");
    assert_eq!(section(cx), Section::Appearance);
    press(cx, &s, "cmd-]");
    assert_eq!(section(cx), Section::Terminal);
    press(cx, &s, "cmd-[");
    assert_eq!(section(cx), Section::Appearance);
    press(cx, &s, "cmd-[ cmd-[");
    assert_eq!(section(cx), Section::General);
}

#[gpui::test]
fn arrows_pick_choices_and_step_steppers(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Appearance");
    press(cx, &s, "tab tab right");
    assert_eq!(config(cx, &s).theme, ThemeChoice::Light);
    show(cx, &s, "settings-section-Terminal");
    // The sidebar, Font family, then Font size.
    press(cx, &s, "tab tab tab up");
    assert_eq!(config(cx, &s).font_size, 14.0);
    press(cx, &s, "left left right");
    assert_eq!(config(cx, &s).font_size, 13.0);
    assert_eq!(load_config(dir.path()).unwrap().font_size, 13.0);
    // Cursor blink: → picks the next choice, stopping at the end.
    press(cx, &s, "tab right");
    assert_eq!(config(cx, &s).cursor_blink, BlinkChoice::On);
    press(cx, &s, "right right");
    assert_eq!(config(cx, &s).cursor_blink, BlinkChoice::Off);
    press(cx, &s, "left");
    assert_eq!(config(cx, &s).cursor_blink, BlinkChoice::On);
    // Shift-Tab past the sidebar wraps to the last stop: Option as Meta.
    let before = config(cx, &s).option_as_meta;
    press(cx, &s, "shift-tab shift-tab shift-tab shift-tab left");
    let after = config(cx, &s).option_as_meta;
    if after == before {
        press(cx, &s, "right");
        assert_ne!(config(cx, &s).option_as_meta, before);
    }
}

fn close_settings(cx: &mut TestAppContext) {
    let open = cx
        .update(|cx| settings_window(cx))
        .expect("Settings is open");
    open.update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
}

fn open_section(cx: &mut TestAppContext) -> Section {
    let w = cx
        .update(|cx| settings_window(cx))
        .expect("Settings is open");
    w.read_with(cx, |w, _| w.section()).unwrap()
}

/// Settings opens on the section shown last, also after a relaunch;
/// `open_settings_at` still wins (#257).
#[gpui::test]
fn reopening_settings_shows_the_last_section(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Terminal");
    close_settings(cx);
    cx.update(open_settings);
    cx.run_until_parked();
    assert_eq!(open_section(cx), Section::Terminal);
    s.app.update(cx, |a, _| a.save_now());
    assert_eq!(
        GuiState::load(dir.path()).settings_section,
        Some(Section::Terminal)
    );
    close_settings(cx);
    cx.update(|cx| open_settings_at(Section::Roles, cx));
    cx.run_until_parked();
    assert_eq!(open_section(cx), Section::Roles);
}

/// The window is resizable, opens at 720×560 the first time, and at the
/// size it was left at after that (#257).
#[gpui::test]
fn the_settings_frame_is_remembered(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let shown = |cx: &mut TestAppContext| {
        let w = cx
            .update(|cx| settings_window(cx))
            .expect("Settings is open");
        w.update(cx, |_, window, _| window.bounds().size).unwrap()
    };
    assert_eq!(shown(cx), size(px(720.), px(560.)));
    {
        let vcx = VisualTestContext::from_window(s.settings.into(), cx);
        vcx.simulate_resize(size(px(800.), px(640.)));
        vcx.run_until_parked();
    }
    close_settings(cx);
    cx.update(open_settings);
    cx.run_until_parked();
    assert_eq!(shown(cx), size(px(800.), px(640.)));
    s.app.update(cx, |a, _| a.save_now());
    let frame = GuiState::load(dir.path()).settings_frame.expect("saved");
    assert_eq!((frame.width, frame.height), (800.0, 640.0));
}

/// At the minimum size (680×480) every section scrolls, so its last row
/// can be brought into view (#257).
#[gpui::test]
fn at_the_minimum_size_every_sections_last_row_scrolls_into_view(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let view = s.settings.root(cx).unwrap();
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.simulate_resize(size(px(680.), px(480.)));
    vcx.run_until_parked();
    let height = vcx.update(|window, _| window.viewport_size().height);
    for section in Section::ALL {
        vcx.update(|_, cx| view.update(cx, |w, cx| w.show_section(section, cx)));
        vcx.run_until_parked();
        let content = vcx
            .debug_bounds("settings-content")
            .expect("the content pane is drawn");
        assert!(content.bottom() <= height, "{section:?}: the pane fits");
        let end = vcx.debug_bounds("settings-end").expect("the end is drawn");
        if section == Section::Keys {
            assert!(
                end.bottom() > content.bottom(),
                "Keys is longer than the pane"
            );
        }
        vcx.simulate_event(ScrollWheelEvent {
            position: content.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-20_000.))),
            ..Default::default()
        });
        vcx.run_until_parked();
        let end = vcx.debug_bounds("settings-end").expect("the end is drawn");
        assert!(
            end.bottom() <= content.bottom() + px(0.5),
            "{section:?}: the last row ends at {:?}, the pane at {:?}",
            end.bottom(),
            content.bottom()
        );
    }
}

/// Settings › Roles (ADR 0135) lists the roles read-only: grouped, the
/// overseer badged, a load error in red under its row.
#[gpui::test]
fn roles_section_lists_roles_with_their_load_errors(cx: &mut TestAppContext) {
    use fleet_gui::core::roles::Roles;
    use fleet_proto::{RoleInfo, RoleList, RoleManages, RoleSource, RoleSpec};
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let role = |name: &str, source: RoleSource| RoleInfo {
        spec: Some(RoleSpec {
            name: name.into(),
            program: vec!["claude".into()],
            ..Default::default()
        }),
        source: source as i32,
        ..Default::default()
    };
    let mut overseer = role("overseer", RoleSource::RoleUser);
    overseer.spec.as_mut().unwrap().manages = RoleManages::Fleet as i32;
    let mut broken = role("broken", RoleSource::RoleUser);
    broken.error = "unknown key \"supervise\"".into();
    let list = RoleList {
        roles: vec![overseer, broken, role("claude", RoleSource::RoleBuiltin)],
        ..Default::default()
    };
    show(cx, &s, "settings-section-Roles");
    let section = s.settings.read_with(cx, |w, _| w.section()).unwrap();
    assert_eq!(section, Section::Roles);
    // No daemon to list them: the GUI's presets, with a note saying why.
    {
        let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("settings-roles-note").is_some());
    }
    let dir = s
        .settings
        .read_with(cx, |w, _| w.roles_dir().to_owned())
        .unwrap();
    s.app.update(cx, |a, cx| {
        a.set_roles_for(&dir, Roles::from_list(list), cx)
    });
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("settings-roles-note").is_none());
    assert!(vcx.debug_bounds("settings-roles").is_some());
    assert!(vcx.debug_bounds("role-fleet-0").is_some());
    assert!(vcx.debug_bounds("role-error-1").is_some());
    assert!(vcx.debug_bounds("role-error-0").is_none());
    assert!(vcx.debug_bounds("role-row-2").is_some());
}

/// Settings › Keys (#260): typing in the filter narrows the list, and a
/// group with nothing left goes.
#[gpui::test]
fn typing_in_the_keys_filter_narrows_the_list(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(fleet_gui::app::bind_keys);
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Keys");
    click(cx, &s, "keys-filter");
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.run_until_parked();
    // (`debug_bounds` keeps what earlier frames drew, so what has gone is
    // asked of the window.)
    let all = shown_actions(&mut vcx, &s);
    assert!(all.contains(&"fleet::SplitDown") && all.contains(&"fleet::NewTab"));
    assert!(vcx.debug_bounds("shortcut-fleet::SplitDown").is_some());
    assert!(vcx.debug_bounds("keys-group-Tabs").is_some());
    assert!(vcx.debug_bounds("keys-none").is_none());
    vcx.simulate_input("split");
    vcx.run_until_parked();
    assert_eq!(
        shown_actions(&mut vcx, &s),
        ["fleet::SplitRight", "fleet::SplitDown"]
    );
    // By its keys too.
    vcx.simulate_keystrokes("cmd-a");
    vcx.simulate_input("⇧⌘d");
    vcx.run_until_parked();
    assert_eq!(shown_actions(&mut vcx, &s), ["fleet::SplitDown"]);
    assert!(vcx.debug_bounds("keys-none").is_none());
    vcx.simulate_input("zzz");
    vcx.run_until_parked();
    assert!(shown_actions(&mut vcx, &s).is_empty());
    assert!(vcx.debug_bounds("keys-none").is_some());
}

/// The actions of the shortcuts Settings › Keys lists now.
fn shown_actions(vcx: &mut VisualTestContext, s: &Setup) -> Vec<&'static str> {
    let rows = s.settings.read_with(vcx, |w, cx| w.shown_shortcuts(cx));
    rows.unwrap().iter().map(|(row, _)| row.action).collect()
}

/// The Keys list is reached with Tab, past the filter, and scrolls with
/// the arrow, page, Home and End keys (#260).
#[gpui::test]
fn the_keys_list_is_scrolled_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(fleet_gui::app::bind_keys);
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Keys");
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.run_until_parked();
    // The click focused the window: sidebar, filter, then the list.
    vcx.simulate_keystrokes("tab tab");
    vcx.simulate_input("split");
    vcx.run_until_parked();
    assert_eq!(
        shown_actions(&mut vcx, &s),
        ["fleet::SplitRight", "fleet::SplitDown"],
        "the second stop is the filter"
    );
    vcx.simulate_keystrokes("cmd-a backspace tab");
    vcx.run_until_parked();
    let top = |vcx: &mut VisualTestContext| vcx.debug_bounds("keys-list").expect("the list").top();
    let start = top(&mut vcx);
    let press = |vcx: &mut VisualTestContext, key: &str| {
        vcx.simulate_keystrokes(key);
        vcx.run_until_parked();
        top(vcx)
    };
    let down = press(&mut vcx, "down");
    assert!(down < start, "↓ scrolls: {start:?} -> {down:?}");
    assert_eq!(press(&mut vcx, "up"), start);
    let page = press(&mut vcx, "pagedown");
    assert!(page < down, "Page Down goes further: {down:?} -> {page:?}");
    let end = press(&mut vcx, "end");
    assert!(end < page);
    assert_eq!(press(&mut vcx, "down"), end, "it stops at the end");
    assert_eq!(press(&mut vcx, "home"), start);
    assert_eq!(press(&mut vcx, "up"), start, "and at the top");
}
