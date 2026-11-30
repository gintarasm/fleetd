//! Keyboard navigation in sheets and the Settings window (ADR 0101):
//! which key moves the focus, steps a control, or picks the next choice;
//! and in the sidebar's list (ADR 0172): the next row, and what ← and →
//! do to its tree. The views map gpui keystrokes onto these.

use super::sidebar_tree::{Disclosure, RowLayout};

/// Where Tab moves the focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusMove {
    Next,
    Prev,
}

/// Tab is Next, Shift-Tab is Prev; with ⌘, ⌃ or ⌥ held it is something
/// else (a shortcut), so `None`. `other_modifiers`: any of those held.
pub fn focus_move(key: &str, shift: bool, other_modifiers: bool) -> Option<FocusMove> {
    if key != "tab" || other_modifiers {
        return None;
    }
    Some(if shift {
        FocusMove::Prev
    } else {
        FocusMove::Next
    })
}

/// The kind of control an arrow key steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// A segmented control (pills): ← and → only.
    Row,
    /// A stepper: ← and ↓ step down, → and ↑ step up.
    Stepper,
}

/// −1 or +1 for an unmodified arrow key the control takes.
pub fn arrow_step(key: &str, any_modifier: bool, axis: Axis) -> Option<i32> {
    if any_modifier {
        return None;
    }
    match (key, axis) {
        ("left", _) | ("down", Axis::Stepper) => Some(-1),
        ("right", _) | ("up", Axis::Stepper) => Some(1),
        _ => None,
    }
}

/// The choice `step` places from `current` in `all`; `None` at either end
/// (the selection stops there, it does not wrap) or when `current` is not
/// one of them.
pub fn step_choice<T: Copy + PartialEq>(all: &[T], current: T, step: i32) -> Option<T> {
    let at = all.iter().position(|c| *c == current)?;
    let next = at.checked_add_signed(step as isize)?;
    all.get(next).copied()
}

/// The sidebar row `delta` places from `anchor` in `order` (the rows as
/// drawn), stopping at the ends. Without an anchor in `order`: the first
/// row going down, the last going up. `None` for no rows.
pub fn next_row(order: &[u64], anchor: Option<u64>, delta: i32) -> Option<u64> {
    let last = order.len().checked_sub(1)?;
    let at = match anchor.and_then(|a| order.iter().position(|&id| id == a)) {
        Some(at) => at.saturating_add_signed(delta as isize).min(last),
        None if delta < 0 => last,
        None => 0,
    };
    Some(order[at])
}

/// What ← or → does on a sidebar row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeStep {
    /// Open or close the row's children.
    ToggleRow,
    /// The anchor goes to the row's parent, at this index.
    Select(usize),
    /// Collapse the row's group.
    CloseGroup,
}

/// ← (`left`) or → on row `index` of a group drawn as `rows`. ← closes
/// the row's open children, else goes to its parent, and from a root
/// closes the group; → opens closed children. `rows_fold`: no filter
/// holds the trees open; `groups_fold`: no typed text holds the groups
/// open.
pub fn tree_arrow(
    left: bool,
    rows: &[RowLayout],
    index: usize,
    rows_fold: bool,
    groups_fold: bool,
) -> Option<TreeStep> {
    let row = rows.get(index)?;
    if !left {
        return (row.disclosure == Disclosure::Closed).then_some(TreeStep::ToggleRow);
    }
    if row.disclosure == Disclosure::Open && rows_fold {
        return Some(TreeStep::ToggleRow);
    }
    match rows[..index].iter().rposition(|r| r.depth < row.depth) {
        Some(parent) => Some(TreeStep::Select(parent)),
        None => groups_fold.then_some(TreeStep::CloseGroup),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sidebar_tree::{Disclosure, RowLayout};

    #[test]
    fn tab_moves_forward_and_shift_tab_back() {
        assert_eq!(focus_move("tab", false, false), Some(FocusMove::Next));
        assert_eq!(focus_move("tab", true, false), Some(FocusMove::Prev));
    }

    #[test]
    fn tab_with_command_control_or_option_is_not_focus() {
        assert_eq!(focus_move("tab", false, true), None);
        assert_eq!(focus_move("tab", true, true), None);
        assert_eq!(focus_move("space", false, false), None);
    }

    #[test]
    fn pills_take_left_and_right_only() {
        assert_eq!(arrow_step("left", false, Axis::Row), Some(-1));
        assert_eq!(arrow_step("right", false, Axis::Row), Some(1));
        assert_eq!(arrow_step("up", false, Axis::Row), None);
        assert_eq!(arrow_step("down", false, Axis::Row), None);
        assert_eq!(arrow_step("right", true, Axis::Row), None);
    }

    #[test]
    fn steppers_take_all_four_arrows() {
        assert_eq!(arrow_step("left", false, Axis::Stepper), Some(-1));
        assert_eq!(arrow_step("down", false, Axis::Stepper), Some(-1));
        assert_eq!(arrow_step("right", false, Axis::Stepper), Some(1));
        assert_eq!(arrow_step("up", false, Axis::Stepper), Some(1));
        assert_eq!(arrow_step("a", false, Axis::Stepper), None);
    }

    #[test]
    fn choices_step_without_wrapping() {
        let all = ['a', 'b', 'c'];
        assert_eq!(step_choice(&all, 'a', 1), Some('b'));
        assert_eq!(step_choice(&all, 'b', -1), Some('a'));
        assert_eq!(step_choice(&all, 'c', 1), None);
        assert_eq!(step_choice(&all, 'a', -1), None);
        assert_eq!(step_choice(&all, 'z', 1), None);
    }

    #[test]
    fn next_row_steps_through_the_drawn_order_and_stops_at_the_ends() {
        let order = [3, 2, 1];
        assert_eq!(next_row(&order, Some(3), 1), Some(2));
        assert_eq!(next_row(&order, Some(2), -1), Some(3));
        assert_eq!(next_row(&order, Some(1), 1), Some(1));
        assert_eq!(next_row(&order, Some(3), -1), Some(3));
        assert_eq!(next_row(&order, Some(3), 2), Some(1));
    }

    #[test]
    fn next_row_without_a_drawn_anchor_starts_at_an_end() {
        let order = [3, 2, 1];
        assert_eq!(next_row(&order, None, 1), Some(3));
        assert_eq!(next_row(&order, None, -1), Some(1));
        assert_eq!(next_row(&order, Some(9), 1), Some(3));
        assert_eq!(next_row(&[], Some(3), 1), None);
        assert_eq!(next_row(&[], None, -1), None);
    }

    fn at(depth: usize, disclosure: Disclosure) -> RowLayout {
        RowLayout {
            depth,
            disclosure,
            ..RowLayout::FLAT
        }
    }

    #[test]
    fn left_closes_the_row_then_goes_to_the_parent_then_closes_the_group() {
        let rows = [
            at(0, Disclosure::Open),
            at(1, Disclosure::Leaf),
            at(1, Disclosure::Closed),
            at(0, Disclosure::Leaf),
        ];
        let left = |i| tree_arrow(true, &rows, i, true, true);
        assert_eq!(left(0), Some(TreeStep::ToggleRow));
        assert_eq!(left(1), Some(TreeStep::Select(0)));
        assert_eq!(left(2), Some(TreeStep::Select(0)));
        assert_eq!(left(3), Some(TreeStep::CloseGroup));
    }

    #[test]
    fn right_opens_a_closed_row_only() {
        let rows = [at(0, Disclosure::Closed), at(0, Disclosure::Open)];
        let right = |i| tree_arrow(false, &rows, i, true, true);
        assert_eq!(right(0), Some(TreeStep::ToggleRow));
        assert_eq!(right(1), None);
        assert_eq!(right(7), None);
    }

    #[test]
    fn a_filter_holds_rows_open_and_typed_text_holds_groups_open() {
        let rows = [at(0, Disclosure::Open)];
        assert_eq!(
            tree_arrow(true, &rows, 0, false, true),
            Some(TreeStep::CloseGroup)
        );
        assert_eq!(tree_arrow(true, &rows, 0, false, false), None);
    }
}
