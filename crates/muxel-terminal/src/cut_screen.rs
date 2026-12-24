//! What a smaller alternate screen cuts off, kept until the screen grows again.
//!
//! The emulator doesn't rewrap the alternate screen: what no longer fits is
//! gone, and the program is expected to draw itself again. It only does that if
//! it hears of the new size. A program that was busy until the screen had grown
//! back finds the size it already knew and draws nothing, which left every row
//! cut off. So the cut parts come back as the screen grows, in the rows the
//! program has written nothing into since.

use alacritty_terminal::Term;
use alacritty_terminal::grid::{Dimensions, GridCell, Row};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, CellExtra};
use alacritty_terminal::term::test::TermSize;
use std::sync::Arc;

/// The alternate screen as it was left, with everything that's cut off.
#[derive(Default)]
pub(crate) struct CutScreen {
    above: Vec<Vec<Cell>>,
    /// The rows on the screen at their full width; see [`mark`].
    shown: Vec<Vec<Cell>>,
    below: Vec<Vec<Cell>>,
    cursor: Point,
    /// The cursor's column before a narrower screen moved it.
    column: Column,
}

/// Resizes `term`, puts back what then fits of `cut` and keeps the rest there.
pub(crate) fn resize<T>(term: &mut Term<T>, cut: &mut Option<CutScreen>, cols: usize, rows: usize) {
    let kept = cut.take();
    if !term.mode().contains(TermMode::ALT_SCREEN) {
        // This one is rewrapped, and an alternate screen always starts empty.
        term.resize(TermSize::new(cols, rows));
        return;
    }
    let mut kept = kept.unwrap_or_default();
    let grid = term.grid();
    let old_rows = grid.screen_lines();
    let same: Vec<Option<usize>> = (0..old_rows)
        .map(|line| {
            let row = &grid[Line::from(line)];
            kept.shown.iter().position(|cells| untouched(cells, row))
        })
        .collect();
    let cursor = grid.cursor.point;
    let column = if cursor == kept.cursor && same[cursor.line.0 as usize].is_some() {
        kept.column
    } else {
        cursor.column
    };

    // The whole screen, shown from row `top` on. What's cut off above and below
    // belongs next to the first and the last row, and only there.
    let mut whole = Vec::new();
    if same[0] == Some(0) {
        whole.append(&mut kept.above);
    }
    let mut top = whole.len();
    let ends_the_same = same[old_rows - 1] == Some(old_rows - 1);
    whole.extend(same.iter().enumerate().map(|(line, same)| match same {
        Some(index) => std::mem::take(&mut kept.shown[*index]),
        None => grid[Line::from(line)][..].to_vec(),
    }));
    if ends_the_same {
        whole.append(&mut kept.below);
    }

    term.resize(TermSize::new(cols, rows));
    let mut back = 0;
    if rows < old_rows {
        // As the emulator does it: up until the cursor's row is the last one.
        top += (cursor.line.0 as usize + 1).saturating_sub(rows);
    } else {
        back = top.min(rows - old_rows);
        top -= back;
    }
    let mut shown = whole.split_off(top);
    let below = shown.split_off(rows.min(shown.len()));
    let above = whole;
    let is_cut = !above.is_empty()
        || column.0 >= cols
        || below.iter().flatten().any(|cell| !cell.is_empty())
        || shown
            .iter()
            .any(|cells| cells.iter().skip(cols).any(|cell| !cell.is_empty()));

    shown.resize_with(rows, Vec::new);
    let grid = term.grid_mut();
    for (line, cells) in shown.iter_mut().enumerate() {
        if cells.len() < cols {
            cells.resize(cols, Cell::default());
        }
        if is_cut {
            mark(&mut cells[..cols]);
        }
        grid[Line::from(line)][..].clone_from_slice(&cells[..cols]);
    }
    grid.cursor.point.line += back;
    grid.cursor.point.column = column.min(Column(cols - 1));
    grid.saved_cursor.point.line += back;
    let cursor = grid.cursor.point;
    if back > 0 {
        term.selection = None;
    }
    if is_cut {
        *cut = Some(CutScreen {
            above,
            shown,
            below,
            cursor,
            column,
        });
    }
}

/// Marks a row's cells with storage of their own, which looks like nothing. A
/// cell that's written or erased loses its mark, a scrolled one takes it along.
fn mark(cells: &mut [Cell]) {
    let blank = Arc::new(CellExtra::default());
    for cell in cells {
        cell.extra = Some(match cell.extra.take() {
            Some(extra) if *extra != *blank => Arc::new(CellExtra::clone(&extra)),
            _ => blank.clone(),
        });
    }
}

/// Whether `row` is the one marked in `cells`, with nothing written into it.
fn untouched(cells: &[Cell], row: &Row<Cell>) -> bool {
    cells.len() >= row.len()
        && cells
            .iter()
            .zip(row)
            .all(|(kept, now)| match (&kept.extra, &now.extra) {
                (Some(mark), Some(extra)) => Arc::ptr_eq(mark, extra),
                _ => false,
            })
}

#[cfg(test)]
mod tests {
    use super::{CutScreen, resize};
    use alacritty_terminal::Term;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::Line;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::Processor;

    const FOUR_ROWS: &str = "\x1b[?1049h\x1b[1;1Hone, and the first end\
        \x1b[2;1Htwo, and the second end\x1b[3;1Hthree, and the third end\x1b[4;1Hfour, and the last end";

    struct Screen {
        term: Term<VoidListener>,
        parser: Processor,
        cut: Option<CutScreen>,
    }

    impl Screen {
        fn new(cols: usize, rows: usize, output: &str) -> Self {
            let mut screen = Self {
                term: Term::new(Config::default(), &TermSize::new(cols, rows), VoidListener),
                parser: Processor::new(),
                cut: None,
            };
            screen.write(output);
            screen
        }

        fn write(&mut self, output: &str) {
            self.parser.advance(&mut self.term, output.as_bytes());
        }

        fn resize(&mut self, cols: usize, rows: usize) {
            resize(&mut self.term, &mut self.cut, cols, rows);
        }

        fn rows(&self) -> Vec<String> {
            let grid = self.term.grid();
            (0..grid.screen_lines())
                .map(|line| {
                    let text: String = grid[Line::from(line)]
                        .into_iter()
                        .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER))
                        .map(|cell| cell.c)
                        .collect();
                    text.trim_end().to_string()
                })
                .collect()
        }

        fn cursor(&self) -> (i32, usize) {
            let point = self.term.grid().cursor.point;
            (point.line.0, point.column.0)
        }
    }

    #[test]
    fn a_dip_the_program_missed_leaves_the_screen_as_it_was() {
        for (cols, rows) in [(8, 4), (30, 2), (8, 2), (8, 1)] {
            let mut screen = Screen::new(30, 4, FOUR_ROWS);
            screen.write("\x1b[2;12H");
            let before = (screen.rows(), screen.cursor());
            screen.resize(cols, rows);
            assert_ne!(screen.rows(), before.0);
            screen.resize(30, 4);
            assert_eq!((screen.rows(), screen.cursor()), before, "{cols}x{rows}");
            assert!(screen.cut.is_none());
        }
    }

    #[test]
    fn a_row_the_program_wrote_into_stays_as_the_program_left_it() {
        for (written, row) in [
            ("\x1b[2;1HTWO", "TWO, and"),
            // The same text again, for the narrow screen.
            ("\x1b[2;1Htwo, and", "two, and"),
            ("\x1b[2;5H\x1b[K", "two,"),
            ("\x1b[2;8H\x1b[X", "two, an"),
        ] {
            let mut screen = Screen::new(30, 4, FOUR_ROWS);
            screen.resize(8, 4);
            screen.write(written);
            screen.resize(30, 4);
            assert_eq!(
                screen.rows(),
                [
                    "one, and the first end",
                    row,
                    "three, and the third end",
                    "four, and the last end"
                ],
                "{written:?}"
            );
        }
    }

    #[test]
    fn nothing_comes_back_once_the_program_has_drawn_or_cleared_the_smaller_screen() {
        for (written, rows) in [
            (
                "\x1b[1;1Hthree, a\x1b[2;1Hfour, an",
                ["three, a", "four, an"],
            ),
            ("\x1b[2J", ["", ""]),
            ("\x1b[?1049l\x1b[?1049h", ["", ""]),
            ("\x1bc\x1b[?1049h", ["", ""]),
        ] {
            let mut screen = Screen::new(30, 4, FOUR_ROWS);
            screen.resize(8, 2);
            assert_eq!(screen.rows(), ["three, a", "four, an"]);
            screen.write(written);
            screen.resize(30, 4);
            assert_eq!(screen.rows()[..2], rows, "{written:?}");
            assert_eq!(screen.rows()[2..], ["", ""], "{written:?}");
        }

        // Left for good: the main screen's next size drops what was kept.
        let mut screen = Screen::new(30, 4, FOUR_ROWS);
        screen.resize(8, 2);
        screen.write("\x1b[?1049l");
        screen.resize(30, 4);
        assert!(screen.cut.is_none());
    }

    #[test]
    fn a_cut_end_goes_where_its_row_scrolls() {
        let mut screen = Screen::new(30, 4, FOUR_ROWS);
        screen.resize(8, 4);
        // Rows two to four scroll up by one, below a first row that stays.
        screen.write("\x1b[2;4r\x1b[4;1H\n");
        screen.resize(30, 4);
        assert_eq!(
            screen.rows(),
            [
                "one, and the first end",
                "three, and the third end",
                "four, and the last end",
                ""
            ]
        );
    }

    #[test]
    fn rows_cut_off_above_stay_away_once_the_first_row_scrolled() {
        let mut screen = Screen::new(30, 4, FOUR_ROWS);
        screen.resize(30, 2);
        screen.write("\n");
        screen.resize(30, 4);
        assert_eq!(screen.rows(), ["four, and the last end", "", "", ""]);
    }

    #[test]
    fn growing_step_by_step_shows_as_much_as_fits() {
        // The wide character takes columns 6 and 7.
        let mut screen = Screen::new(12, 1, "\x1b[?1049habcdef\u{5bbd}ghij\x1b[1;1H");
        screen.resize(9, 1);
        assert_eq!(screen.rows(), ["abcdef\u{5bbd}g"]);
        screen.resize(4, 1);
        assert_eq!(screen.rows(), ["abcd"]);
        // Half of it doesn't fit, as when the screen shrinks to this width.
        screen.resize(7, 1);
        let mut shrunk = Screen::new(12, 1, "\x1b[?1049habcdef\u{5bbd}ghij\x1b[1;1H");
        shrunk.resize(7, 1);
        assert_eq!(screen.rows(), shrunk.rows());
        screen.resize(8, 1);
        assert_eq!(screen.rows(), ["abcdef\u{5bbd}"]);
        screen.resize(14, 1);
        assert_eq!(screen.rows(), ["abcdef\u{5bbd}ghij"]);
        assert!(screen.cut.is_none());
    }
}
