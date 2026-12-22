//! Which rows of the playlist are selected. Works on the rows that are shown, in their order.

use std::collections::HashSet;

#[derive(Default)]
pub struct Selection {
    ids: HashSet<u64>,
    /// Where a range starts.
    anchor: Option<u64>,
    /// The row that the keyboard moves from.
    cursor: Option<u64>,
}

impl Selection {
    pub fn ids(&self) -> &HashSet<u64> {
        &self.ids
    }

    pub fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    pub fn cursor(&self) -> Option<u64> {
        self.cursor
    }

    pub fn select_only(&mut self, id: u64) {
        self.ids = HashSet::from([id]);
        self.anchor = Some(id);
        self.cursor = Some(id);
    }

    pub fn click(&mut self, id: u64, ctrl: bool, shift: bool, rows: &[u64]) {
        if shift {
            self.extend_to(id, ctrl, rows);
        } else if ctrl {
            if !self.ids.remove(&id) {
                self.ids.insert(id);
            }
            self.anchor = Some(id);
            self.cursor = Some(id);
        } else {
            self.select_only(id);
        }
    }

    /// The menu is about the selection, unless it was opened somewhere else.
    pub fn right_click(&mut self, id: u64) {
        if !self.contains(id) {
            self.select_only(id);
        }
    }

    pub fn select_all(&mut self, rows: &[u64]) {
        self.ids = rows.iter().copied().collect();
    }

    /// Moves the cursor by some rows, and stops at the ends.
    pub fn step(&mut self, by: isize, shift: bool, rows: &[u64]) {
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        // Without a cursor, come in from the end that lies behind.
        let from = match self.position(self.cursor, rows) {
            Some(at) => at as isize,
            None if by < 0 => rows.len() as isize,
            None => -1,
        };
        let to = from.saturating_add(by).clamp(0, last as isize) as usize;
        if shift {
            self.extend_to(rows[to], false, rows);
        } else {
            self.select_only(rows[to]);
        }
    }

    /// Forgets what is not shown any more, so that nothing unseen can be removed.
    pub fn keep(&mut self, rows: &[u64]) {
        let shown: HashSet<u64> = rows.iter().copied().collect();
        self.ids.retain(|id| shown.contains(id));
        self.anchor = self.anchor.filter(|id| shown.contains(id));
        self.cursor = self.cursor.filter(|id| shown.contains(id));
    }

    /// The row to select when the selected ones are removed.
    pub fn after_removal(&self, rows: &[u64]) -> Option<u64> {
        let first = rows.iter().position(|id| self.contains(*id))?;
        let rest = |id: &&u64| !self.contains(**id);
        let after = rows[first..].iter().find(rest);
        after.or_else(|| rows[..first].iter().rfind(rest)).copied()
    }

    fn extend_to(&mut self, id: u64, add: bool, rows: &[u64]) {
        let anchor = self.anchor.or(self.cursor);
        let (Some(from), Some(to)) = (self.position(anchor, rows), self.position(Some(id), rows))
        else {
            return self.select_only(id);
        };
        if !add {
            self.ids.clear();
        }
        self.ids.extend(&rows[from.min(to)..=from.max(to)]);
        self.cursor = Some(id);
    }

    fn position(&self, id: Option<u64>, rows: &[u64]) -> Option<usize> {
        rows.iter().position(|row| Some(*row) == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROWS: [u64; 6] = [10, 11, 12, 13, 14, 15];

    fn sorted(selection: &Selection) -> Vec<u64> {
        let mut ids: Vec<u64> = selection.ids().iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn clicks() {
        let mut s = Selection::default();
        s.click(12, false, false, &ROWS);
        s.click(14, false, true, &ROWS);
        assert_eq!(sorted(&s), [12, 13, 14]);
        // The range turns around its first end.
        s.click(10, false, true, &ROWS);
        assert_eq!(sorted(&s), [10, 11, 12]);
        s.click(11, true, false, &ROWS);
        s.click(15, true, false, &ROWS);
        assert_eq!(sorted(&s), [10, 12, 15]);
        s.right_click(12);
        assert_eq!(sorted(&s), [10, 12, 15]);
        s.right_click(13);
        assert_eq!(sorted(&s), [13]);
    }

    #[test]
    fn keys() {
        let mut s = Selection::default();
        s.step(1, false, &ROWS);
        assert_eq!(sorted(&s), [10]);
        s.step(1, true, &ROWS);
        s.step(1, true, &ROWS);
        s.step(-1, true, &ROWS);
        assert_eq!(sorted(&s), [10, 11]);
        s.step(isize::MAX, false, &ROWS);
        assert_eq!(sorted(&s), [15]);
        s.step(isize::MIN, false, &ROWS);
        assert_eq!(sorted(&s), [10]);
        s.step(1, false, &[]);
        assert_eq!(sorted(&s), [10]);
    }

    #[test]
    fn keys_without_a_cursor() {
        for (by, row) in [(1, 10), (-1, 15), (isize::MIN, 10), (isize::MAX, 15)] {
            let mut s = Selection::default();
            s.step(by, false, &ROWS);
            assert_eq!(sorted(&s), [row]);
        }
    }

    #[test]
    fn removal_and_hidden_rows() {
        let mut s = Selection::default();
        s.click(12, false, false, &ROWS);
        s.click(13, false, true, &ROWS);
        assert_eq!(s.after_removal(&ROWS), Some(14));
        assert_eq!(s.after_removal(&[11, 12, 13]), Some(11));
        assert_eq!(s.after_removal(&[12, 13]), None);
        s.keep(&[10, 13]);
        assert_eq!(sorted(&s), [13]);
    }
}
