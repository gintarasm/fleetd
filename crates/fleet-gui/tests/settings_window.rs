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
    if fleet_gui::app::reduce_transparency() {
        return; // The window is opaque: the slider is off.
    }
    let before = s.app.read_with(cx, |a, _| a.theme().window.a);
    click_slider(cx, &s, "opacity-slider", 1.0);
    let after = s.app.read_with(cx, |a, _| a.theme().window.a);
    assert_eq!(config(cx, &s).window_opacity, 1.0);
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
    // Confirm before killing's Reset to default, now off its default.
    press(cx, &s, "tab tab space");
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
    // Shift-Tab past the sidebar wraps to the last stops: Open config.toml,
    // then Option as Meta.
    let before = config(cx, &s).option_as_meta;
    press(
        cx,
        &s,
        "shift-tab shift-tab shift-tab shift-tab shift-tab left",
    );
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

/// Clicks `selector`'s track at `fraction` of its width.
fn click_slider(cx: &mut TestAppContext, s: &Setup, selector: &'static str, fraction: f32) {
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.run_until_parked();
    let b = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    let at = point(
        b.origin.x + b.size.width * fraction.clamp(0.0, 0.999),
        b.center().y,
    );
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

/// The names of `GuiConfig`'s fields, as serde reads them.
fn gui_config_fields() -> &'static [&'static str] {
    use serde::de::{Error, Visitor};
    struct Capture<'a>(&'a mut &'static [&'static str]);
    impl<'de> serde::Deserializer<'de> for Capture<'_> {
        type Error = serde::de::value::Error;
        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
            Err(Error::custom("only the fields"))
        }
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            _: V,
        ) -> Result<V::Value, Self::Error> {
            *self.0 = fields;
            Err(Error::custom("captured"))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map enum identifier ignored_any
        }
    }
    let mut fields: &'static [&'static str] = &[];
    let _ = <GuiConfig as serde::Deserialize>::deserialize(Capture(&mut fields));
    assert!(!fields.is_empty(), "GuiConfig's fields are read");
    fields
}

/// Every `[gui]` key has a control in Settings (#258); `presets` is left
/// out on purpose (Roles supersede them, #256).
#[gpui::test]
fn every_gui_config_field_has_a_control(cx: &mut TestAppContext) {
    const LEFT_OUT: [&str; 1] = ["presets"];
    // The field, the section that shows it, and its row.
    const CONTROLS: [(&str, &str, &str); 23] = [
        ("confirm_kill", "General", "confirm-kill"),
        ("notifications", "General", "notifications"),
        ("celebrate", "General", "celebrate"),
        ("agent_clipboard", "General", "agent-clipboard"),
        ("focus_mode", "General", "focus-mode"),
        ("reduce_motion", "General", "motion"),
        ("theme", "Appearance", "theme"),
        ("glass", "Appearance", "glass"),
        ("blur", "Appearance", "blur"),
        ("window_opacity", "Appearance", "opacity"),
        ("agent_emoji", "Appearance", "agent-marks"),
        ("font_family", "Terminal", "font-family"),
        ("font_size", "Terminal", "font-size"),
        ("cursor_blink", "Terminal", "cursor-blink"),
        ("option_as_meta", "Terminal", "option-as-meta"),
        ("default_command", "Agents", "default-command"),
        ("default_dir", "Agents", "default-folder"),
        ("editor", "Agents", "editor"),
        ("connection", "Agents", "connection"),
        ("fold_finished", "Agents", "fold-finished"),
        ("keep_failed", "Agents", "keep-failed"),
        ("close_finished_panes", "Agents", "close-finished-panes"),
        ("presets", "", ""),
    ];
    let fields = gui_config_fields();
    for f in fields {
        assert!(
            CONTROLS.iter().any(|(name, ..)| name == f),
            "[gui] {f} has no control in Settings (add one, or a row here)"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let view = s.settings.root(cx).unwrap();
    for (field, section, row) in CONTROLS {
        assert!(fields.contains(&field), "{field} is not a GuiConfig field");
        if LEFT_OUT.contains(&field) {
            continue;
        }
        let section = Section::ALL
            .into_iter()
            .find(|s| s.title() == section)
            .unwrap();
        view.update(cx, |w, cx| w.show_section(section, cx));
        let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
        vcx.run_until_parked();
        let selector: &'static str = Box::leak(format!("settings-row-{row}").into_boxed_str());
        assert!(
            vcx.debug_bounds(selector).is_some(),
            "[gui] {field}: no {selector} in {section:?}"
        );
    }
}

/// Blur and Window opacity are sliders with their value beside them; a
/// click sets the value under it, the arrow keys step it (#258).
#[gpui::test]
fn blur_and_opacity_are_sliders_with_their_value_shown(cx: &mut TestAppContext) {
    if fleet_gui::app::reduce_transparency() {
        return; // Both are off while the window is opaque.
    }
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Appearance");
    let shown = |cx: &mut TestAppContext, value: &'static str| {
        s.settings
            .read_with(cx, |w, cx| w.slider_label(value, cx))
            .unwrap()
    };
    assert_eq!(shown(cx, "blur"), "40 pt");
    assert_eq!(shown(cx, "opacity"), "84 %");
    click_slider(cx, &s, "blur-slider", 1.0);
    assert_eq!(config(cx, &s).blur, 80.0);
    assert_eq!(shown(cx, "blur"), "80 pt");
    click_slider(cx, &s, "blur-slider", 0.25);
    assert_eq!(config(cx, &s).blur, 20.0);
    assert_eq!(load_config(dir.path()).unwrap().blur, 20.0);
    click_slider(cx, &s, "opacity-slider", 0.0);
    assert_eq!(config(cx, &s).window_opacity, 0.76);
    assert_eq!(shown(cx, "opacity"), "76 %");
    // The sidebar, Theme, Liquid glass (when it takes the keyboard), Blur.
    let stops = if fleet_gui::app::glass_available() {
        "tab tab tab tab"
    } else {
        "tab tab tab"
    };
    press(cx, &s, stops);
    press(cx, &s, "right up");
    assert_eq!(config(cx, &s).blur, 40.0);
    press(cx, &s, "left");
    assert_eq!(config(cx, &s).blur, 30.0);
}

/// Agents › Open files with writes `[gui] editor`, and open panes use it
/// for the next ⌘-click at once (#258).
#[gpui::test]
fn the_editor_field_writes_its_key_and_panes_follow(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Agents");
    let view = s.settings.root(cx).unwrap();
    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::Editor, " zed ".into(), cx);
        w.commit(TextSetting::Editor, cx);
    });
    assert_eq!(config(cx, &s).editor, "zed");
    assert_eq!(load_config(dir.path()).unwrap().editor, "zed");
    let shown = view.read_with(cx, |w, cx| w.field_text(TextSetting::Editor, cx));
    assert_eq!(shown, "zed");
    let pane = s.app.read_with(cx, |a, _| a.focused());
    let editor = s.app.read_with(cx, |a, cx| {
        a.pane_view(pane)
            .expect("pane")
            .read(cx)
            .editor()
            .to_owned()
    });
    assert_eq!(editor, "zed", "the open pane follows at once");
    // A line that does not parse is shown, not applied.
    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::Editor, "code 'r".into(), cx);
        w.commit(TextSetting::Editor, cx);
    });
    assert!(view.read_with(cx, |w, _| w.field_error(TextSetting::Editor).is_some()));
    assert_eq!(config(cx, &s).editor, "zed");
    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::Editor, String::new(), cx);
        w.commit(TextSetting::Editor, cx);
    });
    assert_eq!(config(cx, &s).editor, "");
}

/// Appearance › Agent marks picks colours or emoji (`agent_emoji`), which
/// the workspace reads as it draws (#258).
#[gpui::test]
fn agent_marks_write_agent_emoji(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Appearance");
    click(cx, &s, "agent-marks-Emoji");
    assert!(config(cx, &s).agent_emoji);
    assert!(load_config(dir.path()).unwrap().agent_emoji);
    click(cx, &s, "agent-marks-Colour");
    assert!(!config(cx, &s).agent_emoji);
}

/// Agents › Connection shows where the app is connected, read-only, with
/// Change… (#258); Open config.toml sits under the sidebar, locally only.
#[gpui::test]
fn connection_row_and_open_config_show_the_target(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Agents");
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("connection-change").is_some());
    assert!(vcx.debug_bounds("open-config").is_some());
    let shown = s
        .settings
        .read_with(&vcx, |w, cx| w.connection_label(cx))
        .unwrap();
    assert_eq!(shown, "fleetd on this Mac");
}

#[gpui::test]
fn open_config_is_left_out_for_a_remote_fleetd(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let app = cx.new(|cx| {
        AppState::without_session(
            Target::Ssh {
                dest: "me@box".into(),
            },
            dir.path().to_owned(),
            GuiConfig::default(),
            Theme::dark(),
            cx,
        )
    });
    cx.update(|cx| AppState::install(app.clone(), cx));
    let state = app.clone();
    let _ws = cx.add_window(|window, cx| Workspace::new(state, window, cx));
    cx.update(open_settings);
    cx.run_until_parked();
    let settings = cx.update(|cx| settings_window(cx)).unwrap();
    settings
        .update(cx, |w, _, cx| w.show_section(Section::Agents, cx))
        .unwrap();
    let mut vcx = VisualTestContext::from_window(settings.into(), cx);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("open-config").is_none());
    assert!(vcx.debug_bounds("connection-change").is_some());
    let shown = settings
        .read_with(&vcx, |w, cx| w.connection_label(cx))
        .unwrap();
    assert_eq!(shown, "me@box");
}

/// Open config.toml opens the file in `[gui] editor`, or the default text
/// editor; a missing file is made first, so there is one to open (#258).
#[gpui::test]
fn open_config_opens_the_file_in_the_editor(cx: &mut TestAppContext) {
    use std::sync::{Arc, Mutex};
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let opened: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let log = opened.clone();
    s.settings
        .update(cx, |w, _, _| {
            w.set_opener(move |argv, _| log.lock().unwrap().push(argv));
        })
        .unwrap();
    let path = dir
        .path()
        .join("config.toml")
        .to_string_lossy()
        .into_owned();
    click(cx, &s, "open-config");
    assert!(dir.path().join("config.toml").exists(), "made to be opened");
    assert_eq!(
        opened.lock().unwrap().last().unwrap(),
        &["open".to_owned(), "-t".to_owned(), path.clone()]
    );
    s.app.update(cx, |a, cx| {
        a.change_settings(
            vec![fleet_gui::core::settings::Change::Editor("zed".into())],
            cx,
        )
        .unwrap()
    });
    click(cx, &s, "open-config");
    assert_eq!(
        opened.lock().unwrap().last().unwrap(),
        &["zed".to_owned(), path]
    );
    assert!(load_config(dir.path()).is_ok());
}

/// `selector` is drawn. Only a positive check: gpui 0.2.2 keeps a frame's
/// debug bounds after the element is gone, so absence is asserted on the
/// state instead.
fn drawn(cx: &mut TestAppContext, s: &Setup, selector: &'static str) -> bool {
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.run_until_parked();
    vcx.debug_bounds(selector).is_some()
}

/// Reset to default (#259): ↺ shows only off the default; it removes the
/// key from `[gui]`, keeps the comments, and the default applies live.
#[gpui::test]
fn reset_removes_the_key_and_restores_the_default_live(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "# mine\n[gui]\n# big text\nfont_size = 15 # big\nblur = 20\neditor = \"zed\"\n",
    )
    .unwrap();
    let s = setup(cx, dir.path(), load_config(dir.path()).unwrap());
    show(cx, &s, "settings-section-Terminal");
    let view = s.settings.root(cx).unwrap();
    let shows_reset =
        |cx: &mut TestAppContext, key: &str| view.read_with(cx, |w, cx| w.shows_reset(key, cx));
    assert!(drawn(cx, &s, "reset-font_size"));
    assert!(shows_reset(cx, "font_size"));
    assert!(!shows_reset(cx, "font_family"), "at its default");
    click(cx, &s, "reset-font_size");
    assert_eq!(config(cx, &s).font_size, 13.0);
    let pane = s.app.read_with(cx, |a, _| a.focused());
    let size = s.app.read_with(cx, |a, cx| {
        a.pane_view(pane).expect("pane").read(cx).font_size()
    });
    assert_eq!(size, 13.0, "the open pane follows at once");
    let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(!text.contains("font_size"), "{text}");
    assert!(text.contains("# mine"), "{text}");
    assert!(text.contains("# big text"), "{text}");
    assert!(text.contains("blur = 20"), "{text}");
    assert!(!shows_reset(cx, "font_size"), "back at its default");

    // A field shows the default text.
    show(cx, &s, "settings-section-Agents");
    click(cx, &s, "reset-editor");
    assert_eq!(config(cx, &s).editor, "");
    let shown = view.read_with(cx, |w, cx| w.field_text(TextSetting::Editor, cx));
    assert_eq!(shown, "");
    assert_eq!(load_config(dir.path()).unwrap().blur, 20.0);
    assert!(
        !std::fs::read_to_string(dir.path().join("config.toml"))
            .unwrap()
            .contains("editor")
    );
}

/// Escape in a field with unsaved text puts the saved text back and
/// writes nothing, not even when the field then loses focus (#259).
#[gpui::test]
fn escape_in_a_dirty_field_reverts_and_writes_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Agents");
    let view = s.settings.root(cx).unwrap();
    let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
    vcx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |w, cx| {
            w.focus_field(TextSetting::DefaultCommand, window, cx);
            w.set_field_text(TextSetting::DefaultCommand, "codex 'open".into(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    let shown = view.read_with(&vcx, |w, cx| w.field_text(TextSetting::DefaultCommand, cx));
    assert_eq!(shown, "claude");
    // Focus leaves the field: its commit changes nothing.
    vcx.update(|window, cx| {
        view.update(cx, |w, cx| w.focus_field(TextSetting::Editor, window, cx));
    });
    vcx.run_until_parked();
    assert!(!dir.path().join("config.toml").exists());
    assert_eq!(config(cx, &s).default_command, ["claude"]);
    assert_eq!(
        view.read_with(cx, |w, _| w.saved_mark()),
        None,
        "nothing was saved"
    );
}

/// A field that applies a new value shows ✓ Saved beside it for a moment;
/// a commit that changed nothing (a click elsewhere) shows nothing (#259).
#[gpui::test]
fn a_field_shows_saved_briefly_after_it_applies(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    show(cx, &s, "settings-section-Agents");
    let view = s.settings.root(cx).unwrap();
    view.update(cx, |w, cx| w.commit(TextSetting::Editor, cx));
    assert_eq!(view.read_with(cx, |w, _| w.saved_mark()), None);
    view.update(cx, |w, cx| {
        w.set_field_text(TextSetting::Editor, "zed".into(), cx);
        w.commit(TextSetting::Editor, cx);
    });
    assert_eq!(
        view.read_with(cx, |w, _| w.saved_mark()),
        Some(TextSetting::Editor)
    );
    assert!(drawn(cx, &s, "saved-Editor"));
    cx.executor()
        .advance_clock(fleet_gui::app::settings_saved_for());
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |w, _| w.saved_mark()), None);
}

/// A switch or pill that cannot be saved says why on its own row, not
/// under the pane (#259).
#[gpui::test]
fn switch_and_pill_errors_show_on_their_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    // A file that does not parse cannot be written back.
    std::fs::write(dir.path().join("config.toml"), "[gui\n").unwrap();
    click(cx, &s, "switch-confirm-kill");
    let view = s.settings.root(cx).unwrap();
    let error = |cx: &mut TestAppContext, key: &'static str| {
        view.read_with(cx, |w, _| w.row_error(key).map(str::to_owned))
    };
    assert!(error(cx, "confirm_kill").is_some());
    assert!(config(cx, &s).confirm_kill, "not applied");
    assert!(drawn(cx, &s, "settings-row-error-confirm_kill"));
    assert_eq!(
        view.read_with(cx, |w, _| w.error().map(str::to_owned)),
        None
    );
    show(cx, &s, "settings-section-Appearance");
    click(cx, &s, "theme-Dark");
    assert!(error(cx, "theme").is_some());
    assert!(drawn(cx, &s, "settings-row-error-theme"));
    assert_eq!(error(cx, "confirm_kill"), None, "one error at a time");
    std::fs::remove_file(dir.path().join("config.toml")).unwrap();
    click(cx, &s, "theme-Dark");
    assert_eq!(error(cx, "theme"), None);
}

/// Every disabled Appearance control says why, by the system flags (#259):
/// Reduce Transparency turns off Glass, Blur and Opacity; before macOS 26
/// Glass is off; glass over the whole window turns Blur off while Window
/// opacity stays on and says it sets the panes under the glass (#270).
#[gpui::test]
fn disabled_controls_say_why(cx: &mut TestAppContext) {
    use fleet_gui::core::settings::{
        GLASS_BLUR_NOTE, GLASS_OPACITY_HINT, NO_GLASS_NOTE, REDUCE_TRANSPARENCY_NOTE, SystemFlags,
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[gui]\nglass = \"window\"\n",
    )
    .unwrap();
    let s = setup(cx, dir.path(), load_config(dir.path()).unwrap());
    show(cx, &s, "settings-section-Appearance");
    let view = s.settings.root(cx).unwrap();
    let set = |cx: &mut TestAppContext, flags: SystemFlags| {
        view.update(cx, |w, cx| w.set_system_flags(flags, cx));
    };
    let reason = |cx: &mut TestAppContext, control: &'static str| {
        view.read_with(cx, |w, cx| w.off_reason(control, cx))
    };
    let modern = SystemFlags {
        glass_available: true,
        ..SystemFlags::default()
    };

    // Reduce Transparency: all three off, each saying so.
    set(
        cx,
        SystemFlags {
            reduce_transparency: true,
            ..modern
        },
    );
    for control in ["glass", "blur", "opacity"] {
        assert_eq!(reason(cx, control), Some(REDUCE_TRANSPARENCY_NOTE));
    }
    assert!(drawn(cx, &s, "settings-hint-blur"));
    assert!(drawn(cx, &s, "settings-hint-opacity"));
    click_slider(cx, &s, "blur-slider", 1.0);
    click_slider(cx, &s, "opacity-slider", 1.0);
    click(cx, &s, "glass-Off");
    let c = config(cx, &s);
    assert_eq!((c.blur, c.window_opacity), (40.0, 0.84), "off: no change");
    assert_eq!(c.glass, GlassChoice::Window);

    // Before macOS 26: Glass is off; the blur is used, so Blur is on.
    set(cx, SystemFlags::default());
    assert_eq!(reason(cx, "glass"), Some(NO_GLASS_NOTE));
    assert_eq!(reason(cx, "blur"), None);
    click(cx, &s, "glass-Off");
    assert_eq!(config(cx, &s).glass, GlassChoice::Window);
    click_slider(cx, &s, "blur-slider", 1.0);
    assert_eq!(config(cx, &s).blur, 80.0);

    // Glass over the window: Blur off; Opacity on, with what it sets.
    set(cx, modern);
    assert_eq!(reason(cx, "glass"), None);
    assert_eq!(reason(cx, "blur"), Some(GLASS_BLUR_NOTE));
    assert_eq!(reason(cx, "opacity"), None);
    assert_eq!(
        view.read_with(cx, |w, cx| w.opacity_hint(cx)),
        Some(GLASS_OPACITY_HINT)
    );
    assert!(drawn(cx, &s, "settings-hint-opacity"));
    click_slider(cx, &s, "blur-slider", 0.0);
    assert_eq!(config(cx, &s).blur, 80.0, "Blur is off");
    click_slider(cx, &s, "opacity-slider", 1.0);
    assert_eq!(config(cx, &s).window_opacity, 1.0, "Opacity stays on");
    click(cx, &s, "glass-Off");
    assert_eq!(config(cx, &s).glass, GlassChoice::Off);
    assert_eq!(reason(cx, "blur"), None);
}

/// A click on any field focuses it and typing goes into it: the window's
/// own mouse-down (which ends editing elsewhere) does not take the focus
/// back (#259, as #276 did for the Keys filter).
#[gpui::test]
fn a_click_focuses_each_field_and_typing_goes_in(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let s = setup(cx, dir.path(), GuiConfig::default());
    let view = s.settings.root(cx).unwrap();
    for (section, which, selector) in [
        (
            "settings-section-Terminal",
            TextSetting::FontFamily,
            "field-FontFamily",
        ),
        (
            "settings-section-Agents",
            TextSetting::DefaultCommand,
            "field-DefaultCommand",
        ),
        (
            "settings-section-Agents",
            TextSetting::DefaultDir,
            "field-DefaultDir",
        ),
        (
            "settings-section-Agents",
            TextSetting::Editor,
            "field-Editor",
        ),
    ] {
        show(cx, &s, section);
        click(cx, &s, selector);
        let mut vcx = VisualTestContext::from_window(s.settings.into(), cx);
        vcx.update(|window, _| window.activate_window());
        vcx.simulate_input("x");
        vcx.run_until_parked();
        let text = view.read_with(&vcx, |w, cx| w.field_text(which, cx));
        assert!(text.ends_with('x'), "{which:?}: {text:?}");
    }
}
