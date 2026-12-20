//! Grid layouts: Automatic (every camera, in a near-square grid) or a fixed
//! rows × columns. A fixed layout with more cameras than slots shows them a
//! page at a time; only the cameras on the page stream.

use std::ops::Range;

/// (setting value, menu label), in menu order.
pub const LAYOUTS: [(&str, &str); 7] = [
    ("auto", "_Automatic"),
    ("1x2", "_1 × 2"),
    ("1x3", "1 × _3"),
    ("2x2", "_2 × 2"),
    ("3x3", "3 × 3"),
    ("3x4", "3 × _4"),
    ("4x4", "4 × 4"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridLayout {
    /// All cameras on one page, as square as possible.
    Auto,
    Fixed {
        rows: usize,
        columns: usize,
    },
}

impl GridLayout {
    /// From the setting: "auto" or "<rows>x<columns>". Anything else is Auto.
    pub fn parse(value: &str) -> Self {
        let fixed = value.split_once('x').and_then(|(r, c)| Some((r.parse().ok()?, c.parse().ok()?)));
        match fixed {
            Some((rows, columns)) if rows > 0 && columns > 0 => Self::Fixed { rows, columns },
            _ => Self::Auto,
        }
    }

    /// What to show of `count` cameras on `page` (clamped to the last page).
    pub fn page(self, count: usize, page: usize) -> Page {
        let (rows, columns, per_page) = match self {
            Self::Auto => {
                let columns = auto_columns(count);
                (count.div_ceil(columns).max(1), columns, count.max(1))
            }
            Self::Fixed { rows, columns } => (rows, columns, rows * columns),
        };
        let pages = count.div_ceil(per_page).max(1);
        let page = page.min(pages - 1);
        let start = page * per_page;
        Page { rows, columns, cameras: start..(start + per_page).min(count), page, pages }
    }
}

/// One page of the grid.
#[derive(Debug, PartialEq)]
pub struct Page {
    pub rows: usize,
    pub columns: usize,
    /// Indexes into the camera list.
    pub cameras: Range<usize>,
    /// This page (from 0) and how many there are.
    pub page: usize,
    pub pages: usize,
}

impl Page {
    /// Slots in the layout, filled or not.
    pub fn slots(&self) -> usize {
        self.rows * self.columns
    }
}

/// Columns for a near-square grid: 1→1, 2→2, 4→2, 5→3, 9→3, 10→4.
fn auto_columns(count: usize) -> usize {
    let mut columns = 1;
    while columns * columns < count {
        columns += 1;
    }
    columns
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_settings() {
        assert_eq!(GridLayout::parse("auto"), GridLayout::Auto);
        assert_eq!(GridLayout::parse("1x2"), GridLayout::Fixed { rows: 1, columns: 2 });
        assert_eq!(GridLayout::parse("3x4"), GridLayout::Fixed { rows: 3, columns: 4 });
        for bad in ["", "0x2", "x", "3x", "big"] {
            assert_eq!(GridLayout::parse(bad), GridLayout::Auto, "{bad}");
        }
        for (value, _) in LAYOUTS {
            let parsed = GridLayout::parse(value);
            assert!(value == "auto" || parsed != GridLayout::Auto, "{value}");
        }
    }

    #[test]
    fn automatic_is_one_square_page() {
        let columns: Vec<usize> = [0, 1, 2, 3, 4, 5, 9, 10, 16].iter().map(|&n| auto_columns(n)).collect();
        assert_eq!(columns, [1, 1, 2, 2, 2, 3, 3, 4, 4]);
        let page = GridLayout::Auto.page(5, 3);
        assert_eq!(page, Page { rows: 2, columns: 3, cameras: 0..5, page: 0, pages: 1 });
        assert_eq!(GridLayout::Auto.page(0, 0).pages, 1);
    }

    #[test]
    fn fixed_layouts_page_through_the_cameras() {
        let two = GridLayout::parse("1x2");
        assert_eq!(two.page(9, 0), Page { rows: 1, columns: 2, cameras: 0..2, page: 0, pages: 5 });
        assert_eq!(two.page(9, 4).cameras, 8..9);
        // Past the end: the last page.
        assert_eq!(two.page(9, 7).page, 4);
        // Fewer cameras than slots: one page, the rest of the slots empty.
        let big = GridLayout::parse("4x4").page(9, 0);
        assert_eq!((big.slots(), big.pages, big.cameras), (16, 1, 0..9));
        assert_eq!(GridLayout::parse("3x4").page(12, 0).pages, 1);
        assert_eq!(GridLayout::parse("3x4").page(13, 1).cameras, 12..13);
    }
}
