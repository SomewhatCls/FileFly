//! Type-to-select in the file list: typing the start of a name selects the first item that begins with it.

use crate::prelude::*;

/// How long a pause ends the typed string: the next key starts a new one.
const TIMEOUT: Duration = Duration::from_millis(1000);

pub(crate) struct TypeAhead {
    text: String,
    last_key: Instant,
}

impl Default for TypeAhead {
    fn default() -> Self {
        Self { text: String::new(), last_key: Instant::now() }
    }
}

impl TypeAhead {
    fn active(&self) -> bool {
        !self.text.is_empty() && self.last_key.elapsed() < TIMEOUT
    }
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

/// Finds the first visible row whose name starts with `needle` (already lowercased).
/// When `needle` is the same character repeated (e.g. `"aaa"`) and no name starts with the whole
/// string, steps through items starting with that character from after `current`, wrapping around.
fn find_match(
    len: usize,
    current: Option<usize>,
    needle: &str,
    starts: impl Fn(usize, &str) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if let Some(pos) = (0..len).find(|&pos| starts(pos, needle)) {
        return Some(pos);
    }
    // The same key again and again ("aaa") steps through the names starting with that letter,
    // from the selected item on, unless a name starts with the whole string.
    //TODO: On duplication cycling, do not extend the label.
    let mut chars = needle.chars();
    let first = chars.next()?;
    let mut repeated = false;
    for c in chars {
        if c != first {
            return None;
        }
        repeated = true;
    }
    if !repeated {
        return None;
    }
    let mut buf = [0u8; 4];
    let letter = first.encode_utf8(&mut buf);
    let start = current.map_or(0, |c| c + 1);
    (0..len).map(|k| (start + k) % len).find(|&pos| starts(pos, letter))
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
        if !ta.active() {
            ta.text.clear();
        }
        ta.last_key = Instant::now();
        if ta.text.is_empty() && typed.trim().is_empty() {
            return; // a leading space is not part of a name
        }
        ta.text.push_str(typed);
        let needle = ta.text.to_lowercase();
        let tab = &mut self.win.tabs[ti];
        if let Some(tr) = tab.trash.as_mut() {
            let current = tr.anchor.filter(|&a| a < tr.view.len());
            let hit = find_match(tr.view.len(), current, &needle, |pos, s| {
                tr.rows[tr.view[pos]].name_lc.starts_with(s)
            });
            match hit {
                Some(pos) => {
                    let ri = tr.view[pos];
                    tr.selected.clear();
                    tr.selected.insert(ri);
                    tr.anchor = Some(pos);
                    tr.scroll_to = Some(pos);
                    tr.scroll_center = true;
                }
                None => error_beep(),
            }
            return;
        }
        let src = tab.source();
        let current = tab
            .anchor
            .as_ref()
            .and_then(|a| tab.index_of(a))
            .and_then(|i| tab.view.iter().position(|&v| v == i));
        let hit = find_match(tab.view.len(), current, &needle, |pos, s| {
            src[tab.view[pos]].name.to_lowercase().starts_with(s)
        });
        match hit {
            Some(pos) => {
                let path = src[tab.view[pos]].path.clone();
                tab.select_only(path);
                tab.scroll_to = Some(pos);
                tab.scroll_center = true;
            }
            None => error_beep(),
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

    fn lookup(names: &[&str], current: Option<usize>, needle: &str) -> Option<usize> {
        find_match(names.len(), current, needle, |pos, s| names[pos].starts_with(s))
    }

    #[test]
    fn prefix_and_cycling() {
        let names = ["alpha", "apricot", "beta", "aardvark"];
        // Exact multi-char prefix beats repeated-letter cycling.
        assert_eq!(lookup(&names, Some(0), "aa"), Some(3));
        // Repeated letter cycles from after `current` and wraps around.
        assert_eq!(lookup(&names, Some(0), "aaa"), Some(1));
        assert_eq!(lookup(&names, Some(1), "aaa"), Some(3));
        assert_eq!(lookup(&names, Some(3), "aaa"), Some(0));
        // Multi-char non-repeated miss does not fall back to first letter.
        assert_eq!(lookup(&names, Some(0), "az"), None);
    }

    #[test]
    fn empty_list_returns_none() {
        assert_eq!(lookup(&[], None, "a"), None);
        assert_eq!(lookup(&[], Some(0), "aa"), None);
    }
}
