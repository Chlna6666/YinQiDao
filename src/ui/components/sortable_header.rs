use gpui::{App, MouseDownEvent, Stateful, Window, div, prelude::*, px};
use lucide_gpui::icon;

use crate::ui::theme::{self, ACCENT_RED, text_tertiary};

/// Sort direction for a clickable table header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortDirection {
    Ascending,
    Descending,
}

impl SortDirection {
    pub(crate) fn toggled(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }
}

/// Which key a table is sorted by, plus the current direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SortState<K> {
    pub key: K,
    pub direction: SortDirection,
}

impl<K: Copy + PartialEq> SortState<K> {
    /// Clicking the active column flips its direction; clicking another
    /// column starts a fresh ascending sort.
    pub(crate) fn next(current: Option<Self>, key: K) -> Self {
        Self::next_with_initial(current, key, SortDirection::Ascending)
    }

    /// Same as [`Self::next`] but lets a column choose its first-click
    /// direction (for example "liked" starts with liked tracks first).
    pub(crate) fn next_with_initial(current: Option<Self>, key: K, initial: SortDirection) -> Self {
        match current {
            Some(state) if state.key == key => Self {
                key,
                direction: state.direction.toggled(),
            },
            _ => Self {
                key,
                direction: initial,
            },
        }
    }
}

/// A compact header cell with a sort indicator. Layout modifiers (width,
/// flex growth, right alignment) are applied by the caller so the same
/// component fits different table column specs.
pub(crate) fn sortable_header_cell<K: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    key: K,
    sort: Option<SortState<K>>,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    let active = sort.filter(|state| state.key == key);
    let arrow = match active.map(|state| state.direction) {
        Some(SortDirection::Ascending) => icon!(arrow_up),
        Some(SortDirection::Descending) => icon!(arrow_down),
        None => icon!(arrow_up_down),
    };
    let arrow_color = if active.is_some() {
        ACCENT_RED.into()
    } else {
        text_tertiary().into()
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .hover(|style| style.text_color(theme::text_secondary()))
        .child(div().child(label))
        .child(
            theme::themed_icon(arrow, 11.0, arrow_color).opacity(if active.is_some() {
                1.0
            } else {
                0.55
            }),
        )
        .on_mouse_down(gpui::MouseButton::Left, on_click)
}

/// Stable index sort with both directions. Ties keep the original order so
/// sorting by one key never scrambles equal rows unpredictably.
pub(crate) fn sort_indices<K: Ord>(
    indices: &mut [usize],
    direction: SortDirection,
    key: impl Fn(usize) -> K,
) {
    let mut keyed: Vec<(usize, K)> = indices.iter().map(|index| (*index, key(*index))).collect();
    keyed.sort_by(|(a_index, a_key), (b_index, b_key)| {
        let order = a_key.cmp(b_key);
        let order = match direction {
            SortDirection::Ascending => order,
            SortDirection::Descending => order.reverse(),
        };
        order.then_with(|| a_index.cmp(b_index))
    });
    for (slot, (index, _)) in indices.iter_mut().zip(keyed) {
        *slot = index;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Key {
        Name,
        Length,
    }

    #[test]
    fn sort_state_toggles_active_key_and_resets_new_key() {
        let first = SortState::next(None, Key::Name);
        assert_eq!(first.direction, SortDirection::Ascending);

        let second = SortState::next(Some(first), Key::Name);
        assert_eq!(second.direction, SortDirection::Descending);

        let third = SortState::next(Some(second), Key::Length);
        assert_eq!(third.key, Key::Length);
        assert_eq!(third.direction, SortDirection::Ascending);
    }

    #[test]
    fn sort_state_honours_a_column_specific_initial_direction() {
        let first = SortState::next_with_initial(None, Key::Length, SortDirection::Descending);
        assert_eq!(first.direction, SortDirection::Descending);

        let second =
            SortState::next_with_initial(Some(first), Key::Length, SortDirection::Descending);
        assert_eq!(second.direction, SortDirection::Ascending);
    }

    #[test]
    fn index_sort_orders_both_directions_and_keeps_ties_stable() {
        let values = [("b", 2), ("a", 2), ("c", 1), ("a", 1)];
        let mut indices: Vec<usize> = (0..values.len()).collect();

        sort_indices(&mut indices, SortDirection::Ascending, |index| {
            values[index].1
        });
        assert_eq!(indices, vec![2, 3, 0, 1]);

        sort_indices(&mut indices, SortDirection::Descending, |index| {
            values[index].1
        });
        assert_eq!(indices, vec![0, 1, 2, 3]);

        sort_indices(&mut indices, SortDirection::Ascending, |index| {
            values[index].0
        });
        assert_eq!(indices, vec![1, 3, 0, 2]);
    }
}
