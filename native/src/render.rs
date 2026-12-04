//! What the Kotlin view draws: style runs read back from libghostty's render
//! state, plus what the daemon says of the panes and splits under them: the
//! geometry hit testing needs, and what a request about a pane's content or
//! a split's size has to name. All of it is packed into one little-endian
//! buffer so a frame crosses JNI as a single byte array.

use herdr_client::protocol::{
    PaneSurfacePane, PaneSurfaceSplit, PaneSurfaceSplitDirection, SurfaceRect,
};

/// Bits of [`Run::flags`]. Kotlin mirrors these in `RenderFrame.kt`.
pub mod flags {
    pub const BOLD: u16 = 1;
    pub const ITALIC: u16 = 2;
    pub const UNDERLINE: u16 = 4;
    pub const STRIKETHROUGH: u16 = 8;
    pub const FAINT: u16 = 16;
    /// A single character two cells wide.
    pub const WIDE: u16 = 32;
    pub const INVISIBLE: u16 = 64;
    /// The run paints its own background rather than the default.
    pub const BACKGROUND: u16 = 128;
    /// Printable ASCII only, one character per cell: drawable as one string.
    pub const ASCII: u16 = 256;
}

/// Bumped whenever the packed layout changes.
pub const FORMAT_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub row: u16,
    pub col: u16,
    pub cells: u16,
    pub flags: u16,
    /// Resolved colours as opaque ARGB.
    pub fg: u32,
    pub bg: u32,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Block,
    Bar,
    Underline,
    Hollow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
    pub shape: CursorShape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl From<SurfaceRect> for Rect {
    fn from(rect: SurfaceRect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }
}

/// Where a pane's viewport sits in its scrollback, in rows. The scrollback
/// row at the top of the viewport is `max_offset_from_bottom -
/// offset_from_bottom`, which is how the rows `pane.copy_search` answers in
/// become rows on screen; `pane.scroll` takes a new `offset_from_bottom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll {
    pub offset_from_bottom: u32,
    pub max_offset_from_bottom: u32,
    pub viewport_rows: u32,
}

/// A pane's content area in surface cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    pub id: String,
    pub rect: Rect,
    pub focused: bool,
    pub mouse_reporting: bool,
    pub alternate_screen: bool,
    /// Which content the frame shows. A request that names it, as
    /// `pane.copy_search` must, is refused once the pane has moved on.
    pub content_revision: u64,
    pub scroll: Option<Scroll>,
}

impl From<&PaneSurfacePane> for Pane {
    fn from(pane: &PaneSurfacePane) -> Self {
        // Search addresses rows as `u32`, so nothing past that is reachable.
        let rows = |rows: u64| u32::try_from(rows).unwrap_or(u32::MAX);
        Self {
            id: pane.pane_id.clone(),
            rect: pane.inner_rect.into(),
            focused: pane.focused,
            mouse_reporting: pane.mouse_reporting,
            alternate_screen: pane.alternate_screen_active,
            content_revision: pane.content_revision,
            scroll: pane.scroll.map(|scroll| Scroll {
                offset_from_bottom: rows(scroll.offset_from_bottom),
                max_offset_from_bottom: rows(scroll.max_offset_from_bottom),
                viewport_rows: rows(scroll.viewport_rows),
            }),
        }
    }
}

/// How a split lays out its two parts, in the words of Herdr's API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    /// Side by side, the second part to the right.
    Right,
    /// One above the other, the second part below.
    Down,
}

/// The divider between the two parts of a split in the tab's layout, for
/// resizing it: `layout.set_split_ratio` takes `path` and, as its ratio, how
/// far along `area` the second part should begin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    /// The way down from the tab's root split to this one: at each split on
    /// it, `false` for its first part and `true` for its second.
    pub path: Vec<bool>,
    pub direction: SplitDirection,
    /// The column (`Right`) or row (`Down`) where the second part begins.
    pub position: u16,
    /// The cells the two parts cover together.
    pub area: Rect,
    /// The cells around the divider that take hold of it.
    pub handle: Rect,
}

impl From<&PaneSurfaceSplit> for Split {
    fn from(split: &PaneSurfaceSplit) -> Self {
        Self {
            path: split.path.clone(),
            direction: match split.direction {
                PaneSurfaceSplitDirection::Horizontal => SplitDirection::Right,
                PaneSurfaceSplitDirection::Vertical => SplitDirection::Down,
            },
            position: split.pos,
            area: split.area.into(),
            handle: split.hit_rect.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RenderFrame {
    pub cols: u16,
    pub rows: u16,
    pub cursor: Cursor,
    pub foreground: u32,
    pub background: u32,
    pub cursor_color: u32,
    pub panes: Vec<Pane>,
    pub splits: Vec<Split>,
    /// The popup's area, when one is open; input goes to it, not a pane.
    pub popup: Option<Rect>,
    pub runs: Vec<Run>,
}

impl RenderFrame {
    /// Plain text of the cells from `start` to `end` inclusive, in reading
    /// order, with trailing blanks of each row trimmed.
    pub fn text(&self, start: (u16, u16), end: (u16, u16)) -> String {
        let (start, end) = if (start.1, start.0) <= (end.1, end.0) {
            (start, end)
        } else {
            (end, start)
        };
        let mut lines = Vec::new();
        for row in start.1..=end.1.min(self.rows.saturating_sub(1)) {
            let from = if row == start.1 { start.0 } else { 0 };
            let to = if row == end.1 {
                end.0
            } else {
                self.cols.saturating_sub(1)
            };
            let mut line = String::new();
            let mut col = from;
            for run in self.runs.iter().filter(|run| run.row == row) {
                if run.col + run.cells <= from || run.col > to {
                    continue;
                }
                while col < run.col {
                    line.push(' ');
                    col += 1;
                }
                if run.flags & flags::ASCII != 0 {
                    let skip = usize::from(from.saturating_sub(run.col));
                    let take = usize::from(to.min(run.col + run.cells - 1) + 1 - run.col.max(from));
                    line.extend(run.text.chars().skip(skip).take(take));
                } else {
                    line.push_str(&run.text);
                }
                col = run.col + run.cells;
            }
            lines.push(line.trim_end().to_owned());
        }
        lines.join("\n")
    }

    pub fn pack(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.runs.len() * 24);
        put32(&mut out, FORMAT_VERSION);
        put16(&mut out, self.cols);
        put16(&mut out, self.rows);
        put16(&mut out, self.cursor.x);
        put16(&mut out, self.cursor.y);
        out.push(u8::from(self.cursor.visible));
        out.push(self.cursor.shape as u8);
        put32(&mut out, self.foreground);
        put32(&mut out, self.background);
        put32(&mut out, self.cursor_color);
        match self.popup {
            Some(rect) => {
                out.push(1);
                put_rect(&mut out, rect);
            }
            None => out.push(0),
        }
        put16(
            &mut out,
            u16::try_from(self.panes.len()).unwrap_or(u16::MAX),
        );
        for pane in self.panes.iter().take(usize::from(u16::MAX)) {
            put_rect(&mut out, pane.rect);
            out.push(
                u8::from(pane.focused)
                    | (u8::from(pane.mouse_reporting) << 1)
                    | (u8::from(pane.alternate_screen) << 2)
                    | (u8::from(pane.scroll.is_some()) << 3),
            );
            out.extend_from_slice(&pane.content_revision.to_le_bytes());
            if let Some(scroll) = pane.scroll {
                put32(&mut out, scroll.offset_from_bottom);
                put32(&mut out, scroll.max_offset_from_bottom);
                put32(&mut out, scroll.viewport_rows);
            }
            put_str(&mut out, &pane.id);
        }
        put16(
            &mut out,
            u16::try_from(self.splits.len()).unwrap_or(u16::MAX),
        );
        for split in self.splits.iter().take(usize::from(u16::MAX)) {
            out.push(split.direction as u8);
            put16(&mut out, split.position);
            put_rect(&mut out, split.area);
            put_rect(&mut out, split.handle);
            // No layout nests anywhere near this deep.
            let path = &split.path[..split.path.len().min(usize::from(u8::MAX))];
            out.push(path.len() as u8);
            out.extend(path.iter().map(|second| u8::from(*second)));
        }
        put32(&mut out, u32::try_from(self.runs.len()).unwrap_or(u32::MAX));
        for run in &self.runs {
            put16(&mut out, run.row);
            put16(&mut out, run.col);
            put16(&mut out, run.cells);
            put16(&mut out, run.flags);
            put32(&mut out, run.fg);
            put32(&mut out, run.bg);
            put_str(&mut out, &run.text);
        }
        out
    }
}

fn put16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_rect(out: &mut Vec<u8>, rect: Rect) {
    for value in [rect.x, rect.y, rect.width, rect.height] {
        put16(out, value);
    }
}

/// A length-prefixed UTF-8 string, cut at a character boundary if longer
/// than a `u16` length can say.
fn put_str(out: &mut Vec<u8>, text: &str) {
    let mut end = text.len().min(usize::from(u16::MAX));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    put16(out, end as u16);
    out.extend_from_slice(&text.as_bytes()[..end]);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
