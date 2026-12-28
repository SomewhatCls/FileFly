//! Type-to-select in the file list: typing the start of a name selects the first item that begins with it.

use crate::prelude::*;

/// How long a pause ends the typed string: the next key starts a new one.
const TIMEOUT: Duration = Duration::from_millis(1000);

pub(crate) struct TypeAhead {
    text: String,
    /// Lowercased character currently being cycled by repeated presses of the same key.
    cycling: Option<char>,
    /// Selection index and manual kind filter after the previous step; a change means the user
    /// manually clicked something else, so the next key starts a fresh query.
    last_current: Option<usize>,
    last_kind: Option<bool>,
    last_key: Instant,
}

impl Default for TypeAhead {
    fn default() -> Self {
        Self {
            text: String::new(),
            cycling: None,
            last_current: None,
            last_kind: None,
            last_key: Instant::now(),
        }
    }
}

enum Step {
    Ignored,
    Hit(usize),
    Miss,
}

impl TypeAhead {
    fn active(&self) -> bool {
        !self.text.is_empty() && self.last_key.elapsed() < TIMEOUT
    }

    /// Clears the active type-ahead query and cycling state (e.g. on mouse click or rename start).
    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.cycling = None;
        self.last_current = None;
        self.last_kind = None;
    }

    /// Processes `typed` against a visible list of `len` items (with `starts(pos, prefix)` testing
    /// lowercased names). During repeated-key cycling the displayed `text` is kept to that single
    /// character instead of growing (`"aaa"`).
    fn step(
        &mut self,
        typed: &str,
        len: usize,
        current: Option<usize>,
        kind: Option<bool>,
        starts: impl Fn(usize, &str) -> bool,
    ) -> Step {
        if !self.active() || current != self.last_current || kind != self.last_kind {
            self.text.clear();
            self.cycling = None;
        }
        self.last_key = Instant::now();
        self.last_kind = kind;
        if self.text.is_empty() && typed.trim().is_empty() {
            self.last_current = current;
            return Step::Ignored; // a leading space is not part of a name
        }

        // If already cycling a letter and the same key is pressed again, step to the next match
        // without extending the label.
        if let Some(ch) = self.cycling {
            let typed_lc = typed.to_lowercase();
            if !typed_lc.is_empty() && typed_lc.chars().all(|c| c == ch) {
                return match cycle_char(len, current, ch, &starts) {
                    Some(pos) => {
                        self.last_current = Some(pos);
                        Step::Hit(pos)
                    }
                    None => {
                        self.last_current = current;
                        Step::Miss
                    }
                };
            }
            self.cycling = None;
        }

        self.text.push_str(typed);
        let needle = self.text.to_lowercase();
        if len == 0 {
            self.last_current = current;
            return Step::Miss;
        }
        if let Some(pos) = (0..len).find(|&pos| starts(pos, &needle)) {
            self.last_current = Some(pos);
            return Step::Hit(pos);
        }
        // The same key again and again steps through the names starting with that letter, from the
        // selected item on, unless a name starts with the whole string.
        if let Some(first) = repeated_char(&needle) {
            if let Some(pos) = cycle_char(len, current, first, &starts) {
                if let Some(c) = self.text.chars().next() {
                    self.text.truncate(c.len_utf8());
                }
                self.cycling = Some(first);
                self.last_current = Some(pos);
                return Step::Hit(pos);
            }
        }
        self.last_current = current;
        Step::Miss
    }
}

/// Returns `Some(c)` if `s` consists of the same character `c` repeated at least twice.
fn repeated_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let first = chars.next()?;
    let second = chars.next()?;
    (second == first && chars.all(|c| c == first)).then_some(first)
}

/// Finds the next item starting with `ch` after `current`, wrapping around.
fn cycle_char(
    len: usize,
    current: Option<usize>,
    ch: char,
    starts: &impl Fn(usize, &str) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let mut buf = [0u8; 4];
    let letter = ch.encode_utf8(&mut buf);
    let start = current.map_or(0, |c| c + 1);
    (0..len).map(|k| (start + k) % len).find(|&pos| starts(pos, letter))
}

/// The system's error sound (nothing elsewhere).
fn error_beep() {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBeep(kind: u32) -> i32;
        }
        const MB_ICONHAND: u32 = 0x10;
        // SAFETY: plain call with a constant argument.
        unsafe { MessageBeep(MB_ICONHAND) };
    }
}

impl Explorer {
    /// Extends the typed string by `typed` (or starts a new one after a pause) and selects the first
    /// item of the list, in the order shown, whose name starts with it. Without a match the selection
    /// stays where it is.
    pub(crate) fn type_ahead(&mut self, ti: usize, typed: &str) {
        if self.win.tabs[ti].special() && self.win.tabs[ti].trash.is_none() {
            return;
        }
        let ta = &mut self.win.typeahead;
        let tab = &mut self.win.tabs[ti];
        if let Some(tr) = tab.trash.as_mut() {
            if tr.selected.is_empty() {
                tr.typeahead_kind = None;
            }
            let kind = tr.typeahead_kind;
            let current = tr.anchor.filter(|&a| a < tr.view.len());
            match ta.step(typed, tr.view.len(), current, kind, |pos, s| {
                let row = &tr.rows[tr.view[pos]];
                kind.is_none_or(|is_dir| row.is_dir == is_dir) && row.name_lc.starts_with(s)
            }) {
                Step::Hit(pos) => {
                    let ri = tr.view[pos];
                    tr.selected.clear();
                    tr.selected.insert(ri);
                    tr.anchor = Some(pos);
                    tr.scroll_to = Some(pos);
                    tr.scroll_center = true;
                }
                Step::Miss => error_beep(),
                Step::Ignored => {}
            }
            return;
        }
        if tab.selected.is_empty() {
            tab.typeahead_kind = None;
        }
        let kind = tab.typeahead_kind;
        let src = tab.source();
        let current = tab
            .anchor
            .as_ref()
            .and_then(|a| tab.index_of(a))
            .and_then(|i| tab.view.iter().position(|&v| v == i));
        match ta.step(typed, tab.view.len(), current, kind, |pos, s| {
            let e = &src[tab.view[pos]];
            kind.is_none_or(|is_dir| e.is_dir == is_dir)
                && e.name.to_lowercase().starts_with(s)
        }) {
            Step::Hit(pos) => {
                let path = src[tab.view[pos]].path.clone();
                tab.select_only(path);
                tab.scroll_to = Some(pos);
                tab.scroll_center = true;
            }
            Step::Miss => error_beep(),
            Step::Ignored => {}
        }
    }

    /// The typed string as a subtle label in the corner of the active pane while it is still valid.
    pub(crate) fn draw_type_ahead(&self, ui: &Ui, panes: &[(u64, Rect)]) {
        let ta = &self.win.typeahead;
        if !ta.active() {
            return;
        }
        let Some(&(_, rect)) = panes.iter().find(|(id, _)| *id == self.win.tabs[self.win.active].id) else { return };
        let (m, pal) = (&self.win.m, &self.win.pal);
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, win_id("type_ahead")));
        let galley = painter.layout_no_wrap(ta.text.clone(), FontId::proportional(m.font), pal.text);
        let pad = m.pad;
        let size = galley.size() + vec2(pad * 2.0, pad);
        let r = Rect::from_min_size(pos2(rect.left() + pad, rect.bottom() - pad - size.y), size);
        painter.rect_filled(r, CornerRadius::same(m.radius), pal.flyout);
        painter.rect_stroke(r, CornerRadius::same(m.radius), Stroke::new(1.0, pal.control_stroke), StrokeKind::Inside);
        painter.galley(r.min + vec2(pad, pad * 0.5), galley, pal.text);
        // Redraw once more when it expires, so the label goes away without further input.
        ui.ctx().request_repaint_after(TIMEOUT.saturating_sub(ta.last_key.elapsed()) + Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(ta: &mut TypeAhead, names: &[&str], current: &mut Option<usize>, typed: &str) -> Option<usize> {
        match ta.step(typed, names.len(), *current, None, |pos, s| names[pos].starts_with(s)) {
            Step::Hit(pos) => {
                *current = Some(pos);
                Some(pos)
            }
            Step::Miss | Step::Ignored => None,
        }
    }

    #[test]
    fn cycling_does_not_extend_label() {
        let names = ["alpha", "apricot", "beta"];
        let mut ta = TypeAhead::default();
        let mut cur = None;

        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(0));
        assert_eq!(ta.text, "a");

        // Second and third 'a' cycle through 'a' items while keeping label at "a".
        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(1));
        assert_eq!(ta.text, "a");
        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(0));
        assert_eq!(ta.text, "a");

        // A different key exits cycling and refines from "a".
        assert_eq!(drive(&mut ta, &names, &mut cur, "p"), Some(1));
        assert_eq!(ta.text, "ap");
    }

    #[test]
    fn exact_prefix_beats_cycling_then_cycles_all() {
        let names = ["alpha", "aardvark", "apricot"];
        let mut ta = TypeAhead::default();
        let mut cur = None;

        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(0));
        assert_eq!(ta.text, "a");

        // "aa" matches "aardvark" by exact prefix, so the label extends.
        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(1));
        assert_eq!(ta.text, "aa");

        // Next 'a' has no "aaa" match, enters cycling on 'a' and wraps cleanly through all 'a' items.
        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(2));
        assert_eq!(ta.text, "a");
        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(0));
        assert_eq!(ta.text, "a");
        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(1));
        assert_eq!(ta.text, "a");
    }

    #[test]
    fn miss_and_empty_list() {
        let names = ["alpha", "beta"];
        let mut ta = TypeAhead::default();
        let mut cur = None;

        assert_eq!(drive(&mut ta, &names, &mut cur, " "), None);
        assert_eq!(ta.text, "");

        assert_eq!(drive(&mut ta, &names, &mut cur, "a"), Some(0));
        assert_eq!(drive(&mut ta, &names, &mut cur, "z"), None);
        assert_eq!(ta.text, "az");

        let mut empty_ta = TypeAhead::default();
        let mut empty_cur = None;
        assert_eq!(drive(&mut empty_ta, &[], &mut empty_cur, "a"), None);
        assert_eq!(drive(&mut empty_ta, &[], &mut empty_cur, "a"), None);
    }

    #[test]
    fn manual_kind_scopes_jumps_and_switches_reset_query() {
        // (name, is_dir)
        let items = [
            ("alpha", true),
            ("beta", true),
            ("apricot.txt", false),
            ("banana.txt", false),
        ];
        let step_items = |ta: &mut TypeAhead,
                          cur: &mut Option<usize>,
                          kind: Option<bool>,
                          typed: &str| {
            match ta.step(typed, items.len(), *cur, kind, |pos, s| {
                kind.is_none_or(|d| items[pos].1 == d) && items[pos].0.starts_with(s)
            }) {
                Step::Hit(pos) => {
                    *cur = Some(pos);
                    Some(pos)
                }
                Step::Miss | Step::Ignored => None,
            }
        };

        // No manual selection: typeahead jumps to folder "alpha", and remains unrestricted.
        let mut ta = TypeAhead::default();
        let mut cur = None;
        assert_eq!(step_items(&mut ta, &mut cur, None, "a"), Some(0));
        assert_eq!(step_items(&mut ta, &mut cur, None, "p"), Some(2)); // file "apricot.txt"

        // Manual left-click on a folder -> only jumps to folders.
        cur = Some(0);
        assert_eq!(step_items(&mut ta, &mut cur, Some(true), "b"), Some(1)); // folder "beta"
        assert_eq!(ta.text, "b"); // fresh query after manual click
        assert_eq!(step_items(&mut ta, &mut cur, Some(true), "a"), None); // no folder "ba*"

        // Manual left-click on a file -> resets query and only jumps to files.
        cur = Some(2);
        assert_eq!(step_items(&mut ta, &mut cur, Some(false), "b"), Some(3)); // file "banana.txt"
        assert_eq!(ta.text, "b");
        assert_eq!(step_items(&mut ta, &mut cur, Some(false), "a"), Some(3)); // "ba" -> "banana.txt"

        // Clearing type-ahead (e.g. on mouse click or rename start) ends the active query.
        ta.clear();
        assert!(!ta.active());
        assert_eq!(ta.text, "");
    }
}
