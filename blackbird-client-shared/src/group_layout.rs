//! The vertical layout of a list of variable-height items, such as the groups
//! of the library or the entries a frontend flattens them into.
//!
//! A frontend that virtualises a long list (drawing only what is on screen)
//! needs to know where each item starts, which item a line belongs to, and
//! which items a range of lines shows. [`GroupLayout`] answers all three from
//! the items' line counts, which the frontend supplies, so the same structure
//! serves any frontend whatever its notion of a line (a terminal row, a
//! fixed-height pixel row, and so on).

use std::ops::Range;

/// The line offsets of a list of items, each some number of lines tall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupLayout {
    /// The first line of each item, followed by the total line count, so that
    /// item `i` spans `starts[i]..starts[i + 1]`.
    starts: Vec<usize>,
}

impl Default for GroupLayout {
    fn default() -> Self {
        Self { starts: vec![0] }
    }
}

impl GroupLayout {
    /// Lays out items with the given line counts, in order.
    pub fn new(line_counts: impl IntoIterator<Item = usize>) -> Self {
        let line_counts = line_counts.into_iter();
        let mut starts = Vec::with_capacity(line_counts.size_hint().0 + 1);
        let mut line = 0;
        starts.push(line);
        for count in line_counts {
            line += count;
            starts.push(line);
        }
        Self { starts }
    }

    /// Lays out `items`, each `line_count(item)` lines tall.
    pub fn from_items<T>(items: &[T], line_count: impl Fn(&T) -> usize) -> Self {
        Self::new(items.iter().map(line_count))
    }

    /// The number of items.
    pub fn len(&self) -> usize {
        self.starts.len() - 1
    }

    /// Whether there are no items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The number of lines all the items take together.
    pub fn total_lines(&self) -> usize {
        self.starts[self.len()]
    }

    /// The first line of item `index`. An index past the end is the line
    /// after the last item.
    pub fn start_of(&self, index: usize) -> usize {
        self.starts[index.min(self.len())]
    }

    /// Where item `index` starts, as a fraction of the total lines (0 at the
    /// top, approaching 1 at the bottom), for placing a marker for it on a
    /// scrollbar. `None` past the last item, or when there are no lines.
    pub fn fraction_of(&self, index: usize) -> Option<f32> {
        if index >= self.len() || self.total_lines() == 0 {
            return None;
        }
        Some(self.start_of(index) as f32 / self.total_lines() as f32)
    }

    /// The number of lines item `index` takes, or 0 past the end.
    #[cfg(test)]
    fn lines_of(&self, index: usize) -> usize {
        self.start_of(index + 1) - self.start_of(index)
    }

    /// The item that `line` belongs to, with the line of the item it is, or
    /// `None` past the last line. Items with no lines are never returned.
    pub fn item_at(&self, line: usize) -> Option<(usize, usize)> {
        if line >= self.total_lines() {
            return None;
        }
        let index = self.starts[..self.len()].partition_point(|&start| start <= line) - 1;
        Some((index, line - self.starts[index]))
    }

    /// The items that show any of `lines`, plus up to `buffer` items on
    /// either side, which a frontend can prepare ahead of scrolling to them.
    /// Empty when no item shows any of `lines`.
    pub fn visible(&self, lines: Range<usize>, buffer: usize) -> Range<usize> {
        let lines = lines.start..lines.end.min(self.total_lines());
        if lines.is_empty() {
            return 0..0;
        }
        let Some((first, _)) = self.item_at(lines.start) else {
            return 0..0;
        };
        let last = self
            .item_at(lines.end - 1)
            .map_or(first, |(index, _)| index);
        first.saturating_sub(buffer)..(last + 1 + buffer).min(self.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_start_where_the_previous_ones_end() {
        let layout = GroupLayout::new([2, 1, 3]);
        assert_eq!(layout.len(), 3);
        assert_eq!(layout.total_lines(), 6);
        assert_eq!(
            (0..4).map(|i| layout.start_of(i)).collect::<Vec<_>>(),
            [0, 2, 3, 6]
        );
        assert_eq!(layout.lines_of(2), 3);
        assert_eq!(layout.lines_of(3), 0);
    }

    #[test]
    fn lines_map_to_the_item_that_shows_them() {
        let layout = GroupLayout::from_items(&["ab", "", "c", "def"], |s| s.len());
        assert_eq!(layout.item_at(0), Some((0, 0)));
        assert_eq!(layout.item_at(1), Some((0, 1)));
        // The empty item is skipped.
        assert_eq!(layout.item_at(2), Some((2, 0)));
        assert_eq!(layout.item_at(5), Some((3, 2)));
        assert_eq!(layout.item_at(6), None);
        assert_eq!(GroupLayout::default().item_at(0), None);
    }

    #[test]
    fn fractions_are_where_items_start() {
        let layout = GroupLayout::new([2, 1, 1]);
        assert_eq!(layout.fraction_of(0), Some(0.0));
        assert_eq!(layout.fraction_of(1), Some(0.5));
        assert_eq!(layout.fraction_of(2), Some(0.75));
        assert_eq!(layout.fraction_of(3), None);
        assert_eq!(GroupLayout::new([0]).fraction_of(0), None);
    }

    #[test]
    fn visible_items_cover_the_range_with_a_buffer() {
        let layout = GroupLayout::new([2; 10]);
        assert_eq!(layout.visible(3..7, 0), 1..4);
        assert_eq!(layout.visible(3..7, 2), 0..6);
        assert_eq!(layout.visible(18..30, 1), 8..10);
        assert_eq!(layout.visible(20..30, 1), 0..0);
        assert_eq!(layout.visible(4..4, 1), 0..0);
    }
}
