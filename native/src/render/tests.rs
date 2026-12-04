use super::*;
use herdr_client::protocol::PaneSurfaceScrollMetrics;

fn run(row: u16, col: u16, text: &str) -> Run {
    Run {
        row,
        col,
        cells: text.chars().count() as u16,
        flags: flags::ASCII,
        fg: 1,
        bg: 2,
        text: text.into(),
    }
}

fn sample() -> RenderFrame {
    RenderFrame {
        cols: 10,
        rows: 2,
        cursor: Cursor {
            x: 1,
            y: 1,
            visible: true,
            shape: CursorShape::Bar,
        },
        foreground: 0xffeeeeee,
        background: 0xff111111,
        cursor_color: 0xffaaaaaa,
        panes: vec![Pane {
            id: "p1".into(),
            rect: Rect {
                x: 0,
                y: 0,
                width: 10,
                height: 2,
            },
            focused: true,
            mouse_reporting: true,
            alternate_screen: false,
            content_revision: 0x0102_0304_0506_0708,
            scroll: None,
        }],
        splits: Vec::new(),
        popup: None,
        runs: vec![run(0, 0, "hello"), run(0, 7, "xyz"), run(1, 2, "ok")],
    }
}

#[test]
fn text_spans_rows_and_fills_gaps() {
    let frame = sample();
    assert_eq!(frame.text((0, 0), (9, 0)), "hello  xyz");
    assert_eq!(frame.text((1, 0), (3, 0)), "ell");
    assert_eq!(frame.text((7, 0), (3, 1)), "xyz\n  ok");
    assert_eq!(frame.text((3, 1), (7, 0)), "xyz\n  ok", "reversed ends");
}

#[test]
fn packing_has_the_documented_layout() {
    let packed = sample().pack();
    assert_eq!(
        u32::from_le_bytes(packed[0..4].try_into().unwrap()),
        FORMAT_VERSION
    );
    assert_eq!(u16::from_le_bytes([packed[4], packed[5]]), 10);
    assert_eq!(u16::from_le_bytes([packed[6], packed[7]]), 2);
    assert_eq!(packed[12], 1, "cursor visible");
    assert_eq!(packed[13], CursorShape::Bar as u8);
    // version, size, cursor, three colours, no popup.
    let panes = 4 + 4 + 6 + 12 + 1;
    assert_eq!(packed[panes - 1], 0);
    assert_eq!(u16::from_le_bytes([packed[panes], packed[panes + 1]]), 1);
    let pane_flags = packed[panes + 2 + 8];
    assert_eq!(pane_flags, 0b0011);
    assert_eq!(
        packed[panes + 2 + 8 + 1..][..8],
        [8, 7, 6, 5, 4, 3, 2, 1],
        "content revision"
    );
    // The pane's rect, flags, revision and ID, then no splits.
    let splits = panes + 2 + 8 + 1 + 8 + 2 + 2;
    assert_eq!(u16::from_le_bytes([packed[splits], packed[splits + 1]]), 0);
    let runs = splits + 2;
    assert_eq!(
        u32::from_le_bytes(packed[runs..runs + 4].try_into().unwrap()),
        3
    );
    assert!(packed.ends_with(b"\x02\x00ok"));
}

#[test]
fn long_strings_are_cut_at_a_character_boundary() {
    let mut out = Vec::new();
    let text = "é".repeat(40_000);
    put_str(&mut out, &text);
    let len = usize::from(u16::from_le_bytes([out[0], out[1]]));
    assert!(len <= usize::from(u16::MAX));
    assert!(std::str::from_utf8(&out[2..]).is_ok());
}

#[test]
fn a_scrolled_pane_and_a_split_pack_after_the_fixed_fields() {
    let mut frame = sample();
    frame.panes[0].scroll = Some(Scroll {
        offset_from_bottom: 3,
        max_offset_from_bottom: 40,
        viewport_rows: 2,
    });
    frame.splits = vec![split()];
    let packed = frame.pack();
    let pane = 4 + 4 + 6 + 12 + 1 + 2;
    assert_eq!(packed[pane + 8], 0b1011, "the scroll position follows");
    let scroll = pane + 8 + 1 + 8;
    assert_eq!(
        packed[scroll..scroll + 12],
        [3, 0, 0, 0, 40, 0, 0, 0, 2, 0, 0, 0]
    );
    let splits = scroll + 12 + 2 + 2;
    assert_eq!(
        packed[splits..splits + 2 + 1 + 2 + 8 + 8 + 1 + 2],
        [
            1, 0, // one split
            1, // down
            1, 0, // the second part begins at row 1
            0, 0, 0, 0, 10, 0, 2, 0, // area
            0, 0, 0, 0, 10, 0, 2, 0, // handle
            2, 1, 0, // path
        ]
    );
}

fn split() -> Split {
    let area = Rect {
        x: 0,
        y: 0,
        width: 10,
        height: 2,
    };
    Split {
        path: vec![true, false],
        direction: SplitDirection::Down,
        position: 1,
        area,
        handle: area,
    }
}

#[test]
fn panes_and_splits_keep_the_daemons_words_for_them() {
    let rect = SurfaceRect {
        x: 1,
        y: 2,
        width: 30,
        height: 10,
    };
    let inner = SurfaceRect {
        x: 2,
        y: 3,
        width: 28,
        height: 8,
    };
    let pane = Pane::from(&PaneSurfacePane {
        pane_id: "w1:p2".into(),
        content_revision: 86,
        rect,
        inner_rect: inner,
        scrollbar_rect: None,
        scroll: Some(PaneSurfaceScrollMetrics {
            offset_from_bottom: 5,
            max_offset_from_bottom: u64::MAX,
            viewport_rows: 8,
        }),
        focused: true,
        mouse_reporting: false,
        sgr_pixel_mouse: false,
        alternate_screen_active: true,
        pixel_width: 0,
        pixel_height: 0,
    });
    assert_eq!(pane.id, "w1:p2");
    assert_eq!(
        pane.rect,
        inner.into(),
        "the content area, inside any border"
    );
    assert_eq!(pane.content_revision, 86);
    assert!(pane.focused && pane.alternate_screen && !pane.mouse_reporting);
    assert_eq!(
        pane.scroll,
        Some(Scroll {
            offset_from_bottom: 5,
            max_offset_from_bottom: u32::MAX,
            viewport_rows: 8,
        })
    );

    // Herdr's surface calls a side-by-side split horizontal; its API, right.
    let side_by_side = Split::from(&PaneSurfaceSplit {
        direction: PaneSurfaceSplitDirection::Horizontal,
        pos: 40,
        area: rect,
        hit_rect: inner,
        path: vec![false, true],
    });
    assert_eq!(side_by_side.direction, SplitDirection::Right);
    assert_eq!(side_by_side.position, 40);
    assert_eq!(side_by_side.path, [false, true]);
    assert_eq!(
        (side_by_side.area, side_by_side.handle),
        (rect.into(), inner.into())
    );
    let stacked = Split::from(&PaneSurfaceSplit {
        direction: PaneSurfaceSplitDirection::Vertical,
        pos: 12,
        area: rect,
        hit_rect: rect,
        path: Vec::new(),
    });
    assert_eq!(stacked.direction, SplitDirection::Down);
}

/// The packed layout is a contract with `RenderFrame.kt`, whose unit test
/// parses this same fixture. Set `BELLTERM_BLESS=1` to rewrite it after
/// a deliberate format change, and bump `FORMAT_VERSION` with it.
#[test]
fn packed_frame_matches_the_kotlin_fixture() {
    let mut frame = sample();
    frame.panes[0].scroll = Some(Scroll {
        offset_from_bottom: 3,
        max_offset_from_bottom: 40,
        viewport_rows: 2,
    });
    frame.splits = vec![split()];
    frame.popup = Some(Rect {
        x: 2,
        y: 0,
        width: 4,
        height: 1,
    });
    frame.runs.push(Run {
        row: 1,
        col: 6,
        cells: 2,
        flags: flags::WIDE | flags::BOLD | flags::BACKGROUND,
        fg: 0xff102030,
        bg: 0xff405060,
        text: "界".into(),
    });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../app/src/test/resources/frame-v2.bin");
    if std::env::var_os("BELLTERM_BLESS").is_some() {
        std::fs::write(&path, frame.pack()).unwrap();
    }
    assert_eq!(std::fs::read(&path).unwrap(), frame.pack());
}
