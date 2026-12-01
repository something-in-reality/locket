//! [`Columns`]: lines of cells aligned in columns, as `belmont status` prints its table and
//! `belmont plan` and `belmont apply` their lines. A cell's width is the width of its text
//! without its ANSI styles.

use std::fmt::Write as _;

/// The width of each column but the last.
#[derive(Debug)]
pub(crate) struct Columns(Vec<usize>);

impl Columns {
    /// Returns the columns each as wide as its widest cell among `rows`.
    pub(crate) fn fit<'a, const N: usize>(rows: impl IntoIterator<Item = [&'a str; N]>) -> Columns {
        let mut widths = [0; N];
        for row in rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(visible(cell));
            }
        }
        Columns(widths.to_vec())
    }

    /// Returns `cells` as one line: each cell padded to its column, two spaces between columns,
    /// a cell past the columns as it is, and a cell's further lines indented to its column.
    pub(crate) fn line<const N: usize>(&self, cells: [&str; N]) -> String {
        let (mut line, mut indent) = (String::new(), 0);
        for (index, cell) in cells.into_iter().enumerate() {
            let width = self.0.get(index).copied().unwrap_or_default();
            let cell = cell
                .trim_end()
                .replace('\n', &format!("\n{}", " ".repeat(indent)));
            let padding = width.saturating_sub(visible(&cell)) + 2;
            write!(line, "{cell}{:padding$}", "").expect("a string takes every write");
            indent += width + 2;
        }
        line.trim_end().to_owned()
    }
}

/// Returns the width of `cell`'s text, its ANSI styles stripped.
fn visible(cell: &str) -> usize {
    anstream::adapter::strip_str(cell)
        .to_string()
        .chars()
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Word;

    // Cells align under the widest of their column, a styled cell as wide as its text, a line
    // ends on its last character, and a cell's further lines start at its column.
    #[test]
    fn cells_align_and_further_lines_indent() {
        let columns = Columns::fit([["a", "changes"], ["dev-3", "new"]]);
        assert_eq!(
            columns.line(["a", "new", "x\ny\n"]),
            "a      new      x\n                y"
        );
        assert_eq!(columns.line(["dev-3", "changes", ""]), "dev-3  changes");
        let styled = columns.line(["a", &Word("new").to_string(), "x"]);
        assert_eq!(
            anstream::adapter::strip_str(&styled).to_string(),
            "a      new      x"
        );
    }
}
