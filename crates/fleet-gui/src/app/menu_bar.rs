//! The app's menu bar.
//!
//! Every action bound without a key context is in a menu, unless
//! [`NOT_IN_MENUS`] says why not; a test below fails when one is bound
//! without either (#226).

use gpui::{Menu, MenuItem};

use super::keymap;

/// The context-free key bindings' actions that no menu item has, and why
/// (checked by the tests below).
#[cfg(test)]
const NOT_IN_MENUS: &[(&str, &str)] = &[
    // Numbered keys, as ⌘1…⌘9 in Terminal; the palette lists them.
    ("fleet::FocusPane1", "numbered pane key"),
    ("fleet::FocusPane2", "numbered pane key"),
    ("fleet::FocusPane3", "numbered pane key"),
    ("fleet::FocusPane4", "numbered pane key"),
    ("fleet::SelectTab", "numbered tab key (⌥⌘1…⌥⌘9)"),
    ("fleet::AnswerChoice", "numbered choice key (⌃⌥1…⌃⌥6)"),
];

/// The menus, in the menu bar's order.
pub fn menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "fleet".into(),
            items: vec![
                MenuItem::action("Settings…", keymap::OpenSettings),
                MenuItem::action("Command Palette…", keymap::CommandPalette),
                MenuItem::separator(),
                MenuItem::action("Switch fleetd…", keymap::SwitchFleetd),
                MenuItem::action("Install agent skill", keymap::InstallSkill),
                MenuItem::separator(),
                MenuItem::action("Quit fleet", keymap::Quit),
            ],
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Agent…", keymap::NewAgent),
                MenuItem::action("New Terminal", keymap::NewTerminal),
                MenuItem::action("New Tab", keymap::NewTab),
                MenuItem::separator(),
                MenuItem::action("Split Right", keymap::SplitRight),
                MenuItem::action("Split Down", keymap::SplitDown),
                MenuItem::separator(),
                MenuItem::action("Close Pane", keymap::ClosePane),
                MenuItem::action("Close Tab", keymap::CloseTab),
                MenuItem::action("Reopen Closed Pane", keymap::ReopenClosedPane),
                MenuItem::separator(),
                MenuItem::action("Save Output…", keymap::SaveOutput),
                MenuItem::action("Open Output in Editor", keymap::OpenOutput),
            ],
        },
        Menu {
            // AppKit adds AutoFill, Dictation and Emoji & Symbols to it.
            name: "Edit".into(),
            items: vec![
                MenuItem::action("Undo", keymap::Undo),
                MenuItem::action("Redo", keymap::Redo),
                MenuItem::separator(),
                MenuItem::action("Cut", keymap::Cut),
                MenuItem::action("Copy", keymap::Copy),
                MenuItem::action("Paste", keymap::Paste),
                MenuItem::action("Select All", keymap::SelectAll),
                MenuItem::action("Clear Scrollback", keymap::ClearScrollback),
                MenuItem::separator(),
                MenuItem::action("Find…", keymap::Find),
                MenuItem::action("Find Next", keymap::FindNext),
                MenuItem::action("Find Previous", keymap::FindPrevious),
                MenuItem::action("Search All Agents…", keymap::SearchAllAgents),
            ],
        },
        Menu {
            name: "Agent".into(),
            items: vec![
                MenuItem::action("Restart", keymap::RestartPane),
                MenuItem::action("Kill…", keymap::KillPane),
                MenuItem::separator(),
                MenuItem::action("Rename…", keymap::RenamePane),
                MenuItem::action("Edit Labels…", keymap::EditLabelsPane),
                MenuItem::action("Duplicate…", keymap::DuplicatePane),
                MenuItem::action("Save as Role…", keymap::SaveAsRole),
                MenuItem::separator(),
                MenuItem::action("Peek", keymap::PeekFocused),
                MenuItem::action("Show Changes", keymap::ShowChanges),
                MenuItem::separator(),
                MenuItem::action("Send to Agents…", keymap::SendToAgents),
                MenuItem::action("Next Agent That Needs You", keymap::NextNeedsYou),
                MenuItem::action("Reply to Question…", keymap::ReplyToQuestion),
                MenuItem::separator(),
                MenuItem::action("Remove Exited Agents…", keymap::RemoveExited),
            ],
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Graph", keymap::ToggleGraph),
                MenuItem::action("Switch Project…", keymap::SwitchProject),
                MenuItem::separator(),
                MenuItem::action("Filter Sidebar", keymap::FocusFilter),
                MenuItem::action("Show All Agents", keymap::ShowAll),
                MenuItem::action("Show Agents That Need You", keymap::ShowNeedsYou),
                MenuItem::action("Show Running Agents", keymap::ShowRunning),
                MenuItem::action("Show Exited Agents", keymap::ShowExited),
                MenuItem::separator(),
                MenuItem::action("Group by Folder", keymap::GroupByFolder),
                MenuItem::action("Group by Repository", keymap::GroupByRepo),
                MenuItem::action("Collapse All Groups", keymap::CollapseAllGroups),
                MenuItem::action("Expand All Groups", keymap::ExpandAllGroups),
                MenuItem::separator(),
                MenuItem::action("Maximize Pane", keymap::ToggleMaximize),
                MenuItem::separator(),
                MenuItem::action("Bigger", keymap::ZoomIn),
                MenuItem::action("Smaller", keymap::ZoomOut),
                MenuItem::action("Actual Size", keymap::ZoomReset),
            ],
        },
        Menu {
            name: "Window".into(),
            items: vec![
                MenuItem::action("Show Next Tab", keymap::NextTab),
                MenuItem::action("Show Previous Tab", keymap::PrevTab),
                MenuItem::separator(),
                MenuItem::action("Next Agent", keymap::NextAgent),
                MenuItem::action("Previous Agent", keymap::PreviousAgent),
                MenuItem::separator(),
                MenuItem::action("Focus Pane on the Left", keymap::FocusLeft),
                MenuItem::action("Focus Pane on the Right", keymap::FocusRight),
                MenuItem::action("Focus Pane Above", keymap::FocusUp),
                MenuItem::action("Focus Pane Below", keymap::FocusDown),
            ],
        },
        Menu {
            name: "Help".into(),
            items: vec![MenuItem::action(
                "Keyboard Shortcuts",
                keymap::ShowShortcuts,
            )],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::keymap::bind_keys;
    use gpui::{Action, TestAppContext};

    /// Every action item, submenus included.
    fn actions(items: &[MenuItem], out: &mut Vec<Box<dyn Action>>) {
        for item in items {
            match item {
                MenuItem::Action { action, .. } => out.push(action.boxed_clone()),
                MenuItem::Submenu(m) => actions(&m.items, out),
                MenuItem::Separator | MenuItem::SystemMenu(_) => {}
            }
        }
    }

    fn menu_actions() -> Vec<Box<dyn Action>> {
        let mut out = Vec::new();
        for m in menus() {
            actions(&m.items, &mut out);
        }
        out
    }

    fn left_out(name: &str) -> bool {
        NOT_IN_MENUS.iter().any(|(n, _)| *n == name)
    }

    /// Every action bound without a key context, with its exact value,
    /// is a menu item (or listed in `NOT_IN_MENUS` with a reason).
    #[gpui::test]
    fn every_context_free_binding_is_in_a_menu(cx: &mut TestAppContext) {
        let in_menus = menu_actions();
        cx.update(|cx| {
            bind_keys(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let mut bound_left_out = Vec::new();
            for b in keymap.bindings().filter(|b| b.predicate().is_none()) {
                let action = b.action();
                if left_out(action.name()) {
                    bound_left_out.push(action.name());
                    continue;
                }
                assert!(
                    in_menus.iter().any(|a| a.partial_eq(action)),
                    "{action:?} ({:?}) is bound but in no menu: add a MenuItem in \
                     app::menu_bar::menus, or list it in NOT_IN_MENUS",
                    b.keystrokes()
                );
            }
            // The list stays honest: what it names is bound without a
            // context and in no menu.
            for (name, _) in NOT_IN_MENUS {
                assert!(bound_left_out.contains(name), "{name} is not bound");
                assert!(
                    !in_menus.iter().any(|a| a.name() == *name),
                    "{name} is in a menu too"
                );
            }
        });
    }

    /// No action is in two menu items.
    #[test]
    fn no_action_is_in_two_items() {
        let all = menu_actions();
        for (i, a) in all.iter().enumerate() {
            assert!(
                !all[i + 1..].iter().any(|b| b.partial_eq(a.as_ref())),
                "{a:?} is in the menus twice"
            );
        }
    }
}
