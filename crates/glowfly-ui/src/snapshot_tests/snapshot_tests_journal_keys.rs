//! The keyboard focus of the journal's States list: it takes the focus when the journal opens
//! (once its timeline is there), a click on a row gives it too, Tab leaves it in one press, Up,
//! Down, Page, Home and End send the existing Select, Enter sends Restore for the selected state
//! (alone, or after the moves before it), a dialog covering the window takes the keys, a held
//! Enter never presses the confirmation it opened, End scrolls the last row into view and Esc
//! still closes the journal. The Lost commits list's keys are in snapshot_tests_journal_lost.rs.

use super::snapshot_tests::{keys_harness, remove_fixture, with_repo};
use super::snapshot_tests_journal::{journal, row};
use crate::journal::keys;
use crate::snapshot_check::CheckSnapshot;
use eframe::egui::accesskit::Role;
use eframe::egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use glowfly_core::journal::{Event as JournalEvent, RowKey, Subject, Timeline};
use glowfly_core::settings::ThemeChoice;
use glowfly_model::journal::JournalMsg;
use glowfly_model::msg::{JobMsg, Msg};
use glowfly_model::state::journal::{JournalView, row_label};
use glowfly_model::state::{AppState, Modal};
use std::path::PathBuf;

type H = Harness<'static, (AppState, Vec<Msg>)>;

/// The journal fixture with row `selected` selected and its list asking for the focus, drawn with
/// the shortcuts; its first frames done, nothing sent yet.
fn focused(name: &str, selected: usize) -> (H, PathBuf) {
    let (mut st, dir) = with_repo(ThemeChoice::Dark, name);
    journal(&mut st, selected);
    st.view.journal_focus = true;
    let mut h = keys_harness(st, true);
    h.run();
    h.state_mut().1.clear();
    (h, dir)
}

fn keys_of(h: &H) -> Vec<RowKey> {
    h.state().0.session.journal.view.as_ref().unwrap().rows().iter().map(|r| r.key()).collect()
}

/// The journal's messages the frames so far sent, cleared.
fn sent(h: &mut H) -> Vec<JournalMsg> {
    let got = h
        .state()
        .1
        .iter()
        .filter_map(|m| match m {
            Msg::Journal(j) => Some(j.clone()),
            _ => None,
        })
        .collect();
    h.state_mut().1.clear();
    got
}

/// Presses `keys` together in one frame.
fn press(h: &mut H, keys: &[Key]) -> Vec<JournalMsg> {
    for k in keys {
        h.press_key(*k);
    }
    h.run_ok();
    sent(h)
}

#[test]
fn journal_states_focused() {
    let (mut st, dir) = with_repo(ThemeChoice::Dark, "journal-states-focused");
    journal(&mut st, 1);
    st.view.journal_focus = true;
    let mut h = keys_harness(st, true);
    h.run();
    assert!(keys::focused(&h.ctx));
    assert!(!h.state().0.view.journal_focus, "the view took the request");
    assert!(sent(&mut h).is_empty(), "a row is already selected");
    h.check_snapshot("journal_states_focused");
    drop(h);
    remove_fixture(&dir);
}

#[test]
fn moves_select_rows() {
    let (mut h, dir) = focused("journal-keys-moves", 1);
    let rows = keys_of(&h);
    assert_eq!(press(&mut h, &[Key::ArrowDown]), [JournalMsg::Select(rows[2].clone())]);
    assert_eq!(press(&mut h, &[Key::ArrowUp]), [JournalMsg::Select(rows[0].clone())]);
    assert_eq!(press(&mut h, &[Key::Home]), [JournalMsg::Select(rows[0].clone())]);
    assert_eq!(press(&mut h, &[Key::End]), [JournalMsg::Select(rows[5].clone())]);
    let page = press(&mut h, &[Key::PageDown]);
    let [JournalMsg::Select(to)] = page.as_slice() else { panic!("{page:?}") };
    assert!(rows[2..].contains(to), "a page lands further down: {to:?}");
    assert!(press(&mut h, &[Key::ArrowDown, Key::ArrowUp]).is_empty(), "a net no move sends nothing");
    drop(h);
    remove_fixture(&dir);

    let (mut h, dir) = focused("journal-keys-first", 0);
    assert!(press(&mut h, &[Key::Home]).is_empty(), "Home on the first row");
    assert!(press(&mut h, &[Key::ArrowUp]).is_empty(), "Up on the first row");
    drop(h);
    remove_fixture(&dir);

    let (mut h, dir) = focused("journal-keys-last", 5);
    assert!(press(&mut h, &[Key::ArrowDown]).is_empty(), "Down on the last row");
    drop(h);
    remove_fixture(&dir);
}

#[test]
fn enter_restores_the_selected_state() {
    let (mut h, dir) = focused("journal-keys-enter", 1);
    let rows = keys_of(&h);
    assert_eq!(press(&mut h, &[Key::Enter]), [JournalMsg::Restore(rows[1].clone())]);
    assert_eq!(
        press(&mut h, &[Key::ArrowDown, Key::Enter]),
        [JournalMsg::Select(rows[2].clone()), JournalMsg::Restore(rows[2].clone())],
        "the Select goes first, and Enter acts on the row it landed on"
    );
    drop(h);
    remove_fixture(&dir);

    // The current state's button is disabled; update says why.
    let (mut h, dir) = focused("journal-keys-enter-current", 0);
    let rows = keys_of(&h);
    assert_eq!(press(&mut h, &[Key::Enter]), [JournalMsg::Restore(rows[0].clone())]);
    drop(h);
    remove_fixture(&dir);
}

#[test]
fn opening_selects_and_focuses_the_first_row() {
    let unselected = |name: &str, flag: bool| {
        let (mut st, dir) = with_repo(ThemeChoice::Dark, name);
        journal(&mut st, 1);
        let view = st.session.journal.view.as_mut().unwrap();
        view.selected = None;
        view.preview = None;
        st.view.journal_focus = flag;
        (keys_harness(st, true), dir)
    };
    let (mut h, dir) = unselected("journal-open-focus", true);
    h.run();
    let rows = keys_of(&h);
    assert!(keys::focused(&h.ctx));
    assert_eq!(sent(&mut h), [JournalMsg::Select(rows[0].clone())], "the newest state is selected once");
    drop(h);
    remove_fixture(&dir);

    let (mut h, dir) = unselected("journal-open-no-flag", false);
    h.run();
    assert!(!keys::focused(&h.ctx));
    assert!(sent(&mut h).is_empty());
    drop(h);
    remove_fixture(&dir);

    // A loading timeline keeps the request.
    let (mut st, dir) = with_repo(ThemeChoice::Dark, "journal-open-loading");
    st.session.journal.view = Some(JournalView { generation: 1, loading: true, ..Default::default() });
    st.view.journal_focus = true;
    let mut h = keys_harness(st, true);
    h.run_steps(4);
    assert!(h.state().0.view.journal_focus, "the request waits for the body");
    assert!(!keys::focused(&h.ctx));
    drop(h);
    remove_fixture(&dir);
}

#[test]
fn a_click_focuses_the_list_and_tab_leaves_it() {
    let (mut st, dir) = with_repo(ThemeChoice::Dark, "journal-click-focus");
    journal(&mut st, 1);
    let mut h = keys_harness(st, true);
    h.run();
    assert!(!keys::focused(&h.ctx));
    let labels: Vec<String> = {
        let st = &h.state().0;
        let lang = st.settings.lang();
        st.session.journal.view.as_ref().unwrap().rows().iter().map(|r| row_label(lang, r)).collect()
    };
    let rows = keys_of(&h);
    h.get_by_label(&labels[2]).click();
    h.run();
    assert!(keys::focused(&h.ctx), "the click focused the list");
    assert!(sent(&mut h).contains(&JournalMsg::Select(rows[2].clone())));
    h.press_key(Key::Tab);
    h.run();
    assert!(!keys::focused(&h.ctx), "one Tab leaves the list");
    for label in &labels {
        assert!(h.query_all_by_label(label).all(|n| !n.is_focused()), "{label} is no Tab stop");
    }
    drop(h);
    remove_fixture(&dir);
}

#[test]
fn keys_wait_under_a_dialog_and_are_not_typing() {
    let (mut h, dir) = focused("journal-keys-dialog", 1);
    h.state_mut().0.modal = Some(Modal::Shortcuts { filter: String::new() });
    h.run();
    h.state_mut().1.clear();
    h.press_key(Key::ArrowDown);
    h.press_key(Key::Enter);
    h.run_ok();
    assert!(sent(&mut h).is_empty(), "a dialog covers the list");
    h.state_mut().0.modal = None;
    h.run();
    // The dialog took the list's focus; the list takes it back with a click.
    h.get_by_role_and_label(Role::Button, &row_text(&h, 1)).click();
    h.run();
    assert!(keys::focused(&h.ctx));
    h.state_mut().1.clear();
    let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
    h.input_mut().modifiers = ctrl;
    h.input_mut().events.push(Event::Key { key: Key::Z, physical_key: None, pressed: true, repeat: false, modifiers: ctrl });
    h.run_ok();
    h.input_mut().modifiers = Modifiers::NONE;
    assert!(h.state().1.iter().any(|m| matches!(m, Msg::Job(JobMsg::Undo))), "a focused journal list isn't typing");
    drop(h);
    remove_fixture(&dir);
}

/// Row `n`'s accessible name.
fn row_text(h: &H, n: usize) -> String {
    let st = &h.state().0;
    row_label(st.settings.lang(), &st.session.journal.view.as_ref().unwrap().rows()[n])
}

fn accepted_or_closed(h: &H) -> bool {
    h.state().1.iter().any(|m| matches!(m, Msg::ConfirmAccepted | Msg::CloseModal))
}

fn enter(pressed: bool, repeat: bool) -> Event {
    Event::Key { key: Key::Enter, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE }
}

#[test]
fn a_held_enter_never_presses_the_confirmation() {
    let (mut h, dir) = focused("journal-held-enter", 1);
    let rows = keys_of(&h);
    // Enter goes down and stays down.
    h.input_mut().events.push(enter(true, false));
    h.run_ok();
    assert_eq!(sent(&mut h), [JournalMsg::Restore(rows[1].clone())]);
    h.state_mut().0.modal = Some(Modal::Confirm {
        title: "Restore main?".into(),
        body: "main moves.".into(),
        button: "Restore".into(),
        then: Box::new(Msg::ClearLog),
        cancel_default: false,
    });
    h.run_ok();
    // The key's repeats arrive: the dialog's focused default button doesn't see them.
    h.input_mut().events.push(enter(true, true));
    h.run_ok();
    h.input_mut().events.push(enter(true, true));
    h.run_ok();
    assert!(!accepted_or_closed(&h), "a held Enter doesn't press the dialog");
    // Released, then pressed fresh: the dialog's default runs.
    h.input_mut().events.push(enter(false, false));
    h.run_ok();
    h.press_key(Key::Enter);
    h.run_ok();
    assert!(h.state().1.iter().any(|m| matches!(m, Msg::ConfirmAccepted)), "a fresh Enter presses the default");
    drop(h);
    remove_fixture(&dir);
}

#[test]
fn end_scrolls_the_last_row_into_view() {
    let (mut st, dir) = with_repo(ThemeChoice::Dark, "journal-end-scroll");
    let at = st.snap.as_ref().unwrap().commits[0].oid;
    let rows: Vec<_> =
        (0..40).map(|n| row(Subject::Branch("main".into()), at, 60 * n, JournalEvent::Other, &format!("entry {n}"), Some("x"))).collect();
    let first = rows[0].key();
    let last = rows[39].key();
    let timeline = Timeline { rows, capped: false, head: None, tips: Vec::new() };
    st.session.journal.view =
        Some(JournalView { generation: 1, timeline: Some(Ok(timeline)), selected: Some(first), ..Default::default() });
    st.view.journal_focus = true;
    let mut h = keys_harness(st, true);
    h.run_ok();
    assert!(keys::focused(&h.ctx));
    assert!(h.query_by_label("entry 39").is_none(), "only the visible rows are drawn");
    h.state_mut().1.clear();
    assert_eq!(press(&mut h, &[Key::End]), [JournalMsg::Select(last)]);
    assert!(h.query_by_label("entry 39").is_some(), "the jump landed at once");
    drop(h);
    remove_fixture(&dir);
}

#[test]
fn esc_still_closes_the_journal() {
    let (mut st, dir) = with_repo(ThemeChoice::Dark, "journal-esc-focused");
    journal(&mut st, 1);
    st.view.journal_focus = true;
    let mut h = super::snapshot_tests_esc::app_harness(st);
    h.run();
    assert!(keys::focused(&h.ctx));
    h.press_key(Key::Escape);
    h.run_ok();
    assert!(sent(&mut h).contains(&JournalMsg::Close));
    drop(h);
    remove_fixture(&dir);
}
