//! The keyboard focus of the journal's States and Lost commits lists on `list_focus.rs`: each
//! list is one Tab stop (a focus target over its rows), the selection is the keyboard cursor, a
//! click on a row gives its list the focus, and while it has it Up/Down, Page Up/Page Down and
//! Home/End select the row they land on (the same `Select` a click sends) and Enter runs the
//! selected row's first action (what its preview's first button does; `update` checks it as it
//! would a click). The view takes the keys while it draws, after the shortcuts have left them
//! (they are fixed chords), and not while a dialog, Preferences, the palette or a credential
//! prompt covers the window. A landing row is scrolled just into view on the same frame, from
//! last frame's offset. An Enter held past its repeat delay never presses the confirmation it
//! opened (`drop_held_enter`).

use crate::list_focus;
use crate::theme::tokens;
use eframe::egui::scroll_area::ScrollAreaOutput;
use eframe::egui::{self, Event, Id, Key, Response, ScrollArea, Ui};
use glowfly_model::state::AppState;
use glowfly_model::state::journal_lost::JournalTab;
use glowfly_model::state::list_keys::{KeySet, ListKey, Place};

/// The plain moves and Enter.
const KEYS: KeySet = KeySet { open: true, ..KeySet::MOVES };

/// The focus target of `tab`'s list.
pub(crate) fn list_id(tab: JournalTab) -> Id {
    match tab {
        JournalTab::States => Id::new("journal-states-focus"),
        JournalTab::Lost => Id::new("journal-lost-focus"),
    }
}

/// Whether one of the journal's lists has the keyboard focus (it isn't typing).
pub(crate) fn focused(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.has_focus(list_id(JournalTab::States)) || m.has_focus(list_id(JournalTab::Lost)))
}

/// A list's focus this frame, from `target`.
pub(super) struct Focus {
    id: Id,
    pub focused: bool,
    /// The list took the focus this frame because the journal opened or its tab changed.
    pub took: bool,
}

/// What a key does, as an index into the list's entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    /// Select that entry.
    Select(usize),
    /// Run that entry's first action.
    Run(usize),
}

/// Registers `tab`'s focus target over the list's room (`rows` entries about to be drawn at
/// `row_h` each), named `name`; register it before the scroll area. With `want` (the journal
/// asked for its list's focus and the body is ready) and entries to land on, the list takes the
/// focus.
pub(super) fn target(ui: &mut Ui, tab: JournalTab, rows: usize, row_h: f32, name: &str, want: bool) -> Focus {
    let id = list_id(tab);
    let rect = ui.available_rect_before_wrap();
    // A page keeps one row of the last in view.
    let page = ((rect.height() / row_h).floor() as usize).saturating_sub(1);
    list_focus::target(ui, id, rect, name, page, rows > 0);
    let took = want && rows > 0;
    if took {
        list_focus::request(ui.ctx(), id);
    }
    Focus { id, focused: ui.ctx().memory(|m| m.has_focus(id)), took }
}

/// What this frame's presses do in a list of `len` entries whose selected entry is `from`: the
/// moves land on one entry, selected once and only when it differs from `from`; Enter first
/// selects where the moves before it landed, then runs the entry it acts on, if any. With `seed`
/// and no selection the first entry is selected first.
pub(super) fn acts(keys: &[ListKey], len: usize, from: Option<usize>, seed: bool) -> Vec<Act> {
    let mut out = Vec::new();
    let mut cur = from;
    if seed && from.is_none() && len > 0 {
        out.push(Act::Select(0));
        cur = Some(0);
    }
    let mut at = cur;
    let flush = |out: &mut Vec<Act>, cur: &mut Option<usize>, at: Option<usize>| {
        if at != *cur {
            out.extend(at.map(Act::Select));
            *cur = at;
        }
    };
    for key in keys {
        match key {
            ListKey::Move(mv) => {
                if let Some(to) = mv.target(len, at.map_or(Place::Outside, Place::At)) {
                    at = Some(to);
                }
            }
            ListKey::Open => {
                flush(&mut out, &mut cur, at);
                out.extend(cur.map(Act::Run));
            }
            _ => {}
        }
    }
    flush(&mut out, &mut cur, at);
    out
}

/// The scroll offset that brings `line` (of rows `row_h` high) just into a viewport `height`
/// high scrolled to `offset`: its top when it is above, its bottom when it is below; None when
/// it is in view.
pub(super) fn reveal_offset(line: usize, row_h: f32, offset: f32, height: f32) -> Option<f32> {
    let top = line as f32 * row_h;
    if top < offset {
        Some(top)
    } else if top + row_h > offset + height {
        // A viewport shorter than a row shows the row's top.
        Some((top + row_h - height).clamp(0.0, top))
    } else {
        None
    }
}

fn offset_id(id: Id) -> Id {
    id.with("offset")
}

fn held_id() -> Id {
    Id::new("journal-enter-held")
}

impl Focus {
    /// This frame's presses in the focused list as acts; none while something covers the window.
    /// Taking Enter marks it held (`drop_held_enter`).
    pub(super) fn acts(&self, ctx: &egui::Context, st: &AppState, len: usize, from: Option<usize>) -> Vec<Act> {
        let covered = st.modal.is_some() || st.palette.is_some() || st.askpass.showing() || st.prefs.is_some();
        let keys = if covered { Vec::new() } else { list_focus::take(ctx, self.id, KEYS) };
        if keys.contains(&ListKey::Open) {
            ctx.data_mut(|d| d.insert_temp(held_id(), true));
        }
        acts(&keys, len, from, self.took)
    }

    /// After a row's response: a click gives the list the focus.
    pub(super) fn row(&self, ctx: &egui::Context, resp: &Response) {
        if resp.clicked() {
            list_focus::request(ctx, self.id);
        }
    }

    /// `area`, scrolled just far enough to show entry line `reveal` (from last frame's offset),
    /// in a viewport `height` high.
    pub(super) fn area(&self, ctx: &egui::Context, area: ScrollArea, reveal: Option<usize>, row_h: f32, height: f32) -> ScrollArea {
        let Some(line) = reveal else { return area };
        let offset = ctx.data(|d| d.get_temp::<f32>(offset_id(self.id))).unwrap_or(0.0);
        match reveal_offset(line, row_h, offset, height) {
            Some(y) => area.vertical_scroll_offset(y),
            None => area,
        }
    }

    /// After the scroll area: remembers its offset, and rings the part of the list its rows fill
    /// while it has the focus and no selected row is drawn.
    pub(super) fn end<R>(&self, ui: &Ui, out: &ScrollAreaOutput<R>, selected_drawn: bool) {
        ui.ctx().data_mut(|d| d.insert_temp(offset_id(self.id), out.state.offset.y));
        if self.focused && !selected_drawn {
            tokens::focus_ring_inset(ui.painter(), crate::file_list_keys::shown_rect(out), 0);
        }
    }
}

/// While the journal draws, takes the repeats of an Enter a list took out of the input until
/// Enter is released: the journal draws before the dialog layer reads the keys, and a dialog
/// opened by that Enter focuses its default button, which a held key would press.
pub(super) fn drop_held_enter(ctx: &egui::Context) {
    if !ctx.data(|d| d.get_temp::<bool>(held_id())).unwrap_or(false) {
        return;
    }
    let released = ctx.input_mut(|i| {
        let mut released = !i.key_down(Key::Enter);
        i.events.retain(|e| match e {
            Event::Key { key: Key::Enter, pressed: true, repeat: true, .. } => false,
            Event::Key { key: Key::Enter, pressed: false, .. } => {
                released = true;
                true
            }
            _ => true,
        });
        released
    });
    if released {
        ctx.data_mut(|d| d.remove::<bool>(held_id()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glowfly_model::state::list_keys::ListMove;

    const DOWN: ListKey = ListKey::Move(ListMove::Step { down: true });
    const UP: ListKey = ListKey::Move(ListMove::Step { down: false });
    const OPEN: ListKey = ListKey::Open;

    fn edge(end: bool) -> ListKey {
        ListKey::Move(ListMove::Edge { end })
    }

    #[test]
    fn a_run_of_moves_selects_once() {
        assert_eq!(acts(&[DOWN], 3, Some(0), false), [Act::Select(1)]);
        assert_eq!(acts(&[DOWN, DOWN], 3, Some(0), false), [Act::Select(2)]);
        assert_eq!(acts(&[DOWN], 3, Some(2), false), []);
        assert_eq!(acts(&[DOWN, UP], 3, Some(0), false), [], "a net no move sends nothing");
        assert_eq!(acts(&[edge(false)], 3, Some(0), false), []);
        assert_eq!(acts(&[edge(true)], 6, Some(1), false), [Act::Select(5)]);
        assert_eq!(acts(&[DOWN], 0, None, false), []);
    }

    #[test]
    fn without_a_listed_selection_a_move_lands_on_the_first_entry() {
        assert_eq!(acts(&[UP], 3, None, false), [Act::Select(0)]);
        assert_eq!(acts(&[DOWN], 3, None, false), [Act::Select(0)]);
        assert_eq!(acts(&[edge(true)], 4, None, false), [Act::Select(3)]);
    }

    #[test]
    fn a_page_is_the_rows_in_view() {
        let page = ListKey::Move(ListMove::Page { down: true, rows: 4 });
        assert_eq!(acts(&[page], 10, Some(1), false), [Act::Select(5)]);
    }

    #[test]
    fn enter_runs_the_entry_the_moves_landed_on() {
        assert_eq!(acts(&[DOWN, OPEN], 3, Some(0), false), [Act::Select(1), Act::Run(1)]);
        assert_eq!(acts(&[OPEN], 3, Some(1), false), [Act::Run(1)]);
        assert_eq!(acts(&[OPEN], 3, None, false), []);
        assert_eq!(acts(&[OPEN, DOWN], 3, Some(0), false), [Act::Run(0), Act::Select(1)]);
    }

    #[test]
    fn taking_the_focus_selects_the_first_entry_only_without_a_selection() {
        assert_eq!(acts(&[], 3, None, true), [Act::Select(0)]);
        assert_eq!(acts(&[], 3, Some(2), true), []);
        assert_eq!(acts(&[], 0, None, true), []);
        assert_eq!(acts(&[OPEN], 3, None, true), [Act::Select(0), Act::Run(0)]);
    }

    #[test]
    fn reveal_scrolls_just_into_view() {
        let (h, offset) = (200.0, 100.0);
        assert_eq!(reveal_offset(3, 56.0, offset, h), None, "in view");
        assert_eq!(reveal_offset(1, 56.0, offset, h), Some(56.0), "above: its top");
        assert_eq!(reveal_offset(8, 56.0, offset, h), Some(8.0 * 56.0 + 56.0 - h), "below: its bottom");
        assert_eq!(reveal_offset(1999, 56.0, 0.0, 500.0), Some(1999.0 * 56.0 + 56.0 - 500.0), "the end of a long list");
        assert_eq!(reveal_offset(0, 56.0, 0.0, 20.0), Some(0.0), "a viewport shorter than a row, clamped at 0");
        assert_eq!(reveal_offset(3, 56.0, 0.0, 20.0), Some(3.0 * 56.0), "shows the row's top");
    }
}
