use crate::engine::ChannelStatus;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Color::Rgb, Style},
    text::{Line, Span},
};

pub const BG: Color = Rgb(8, 12, 21);
pub const DIM: Color = Rgb(48, 59, 86);
pub const ICE: Color = Rgb(219, 232, 255);
pub const RAIL: Color = Rgb(24, 30, 52);
pub const AMBER: Color = Rgb(255, 179, 65);
pub const DECK: [Color; 2] = [Rgb(39, 233, 255), Rgb(255, 91, 181)];
pub const OVERVIEW: [Color; 2] = [Rgb(62, 142, 171), Rgb(179, 84, 143)];

// Render each row as a widget so its background spans trailing cells too.
pub fn rows<'a>(frame: &mut Frame, area: Rect, lines: impl IntoIterator<Item = Line<'a>>) {
    for (row, line) in area.rows().zip(lines) {
        frame.render_widget(line, row);
    }
}

pub fn rail(color: Color) -> Style {
    Style::new().bg(RAIL).fg(color).bold()
}

pub fn selected() -> Style {
    Style::new().fg(BG).bg(DECK[0]).bold()
}

pub fn key(text: impl Into<String>, color: Color) -> Span<'static> {
    Span::styled(text.into(), Style::new().fg(BG).bg(color).bold())
}

pub fn deck_strip(
    index: usize,
    status: Span<'static>,
    remaining: usize,
    bpm: &str,
    track: &str,
    check_beat: bool,
    width: u16,
) -> Line<'static> {
    let color = DECK[index];
    let mut strip =
        Line::from(vec![key(["A", "B"][index], color), Span::raw(" "), status]).style(rail(color));
    let timing = format!(" {remaining}s {bpm} BPM");
    let compact =
        strip.width() + timing.len() + if check_beat { 15 } else { 0 } + 10 > usize::from(width);
    strip.push_span(Span::styled(
        if compact {
            format!(" {remaining}s {bpm}b")
        } else {
            timing
        },
        ICE,
    ));
    if check_beat {
        strip.push_span(Span::styled(
            if compact {
                " !beat 1"
            } else {
                " · Check beat 1"
            },
            AMBER,
        ));
    }
    strip.push_span(Span::styled(
        if compact {
            format!(" {track}")
        } else {
            format!(" · {track}")
        },
        ICE,
    ));
    strip
}

pub(crate) fn mixer_line(
    channel: ChannelStatus,
    volume_keys: &str,
    eq_keys: &str,
    color: Color,
    width: u16,
) -> Line<'static> {
    let wide = width >= 64;
    let n = if wide {
        (usize::from(width) - 48).min(32)
    } else {
        5
    };
    let filled = (usize::from(channel.level.min(100)) * n).div_ceil(100);
    Line::from(vec![
        Span::raw(if wide { " Volume " } else { "Vol " }),
        key(volume_keys, color),
        Span::raw(format!(" {:>3} ", channel.fader)),
        Span::raw(if wide { "  │  Low EQ " } else { "Low " }),
        key(eq_keys, color),
        Span::raw(format!(" {:>3} ", channel.bass_eq)),
        Span::raw(if wide { "  │  Peak " } else { "" }),
        Span::styled("▮".repeat(filled), color),
        Span::styled("·".repeat(n - filled), DIM),
    ])
    .style(rail(ICE))
}

pub fn header_rows(w: u16, h: u16) -> u16 {
    match (w, h) {
        (100.., 40..) => 12,
        (72.., 30..) => 5,
        (72.., 24..) => 4,
        _ => 0,
    }
}

pub fn has_cassette(area: Rect) -> bool {
    header_rows(area.width, area.height) == 12
}

pub fn body(area: Rect) -> Rect {
    let rows = header_rows(area.width, area.height);
    Rect::new(0, rows, area.width, area.height - rows)
}

pub struct Reel<'a> {
    pub title: &'a str,
    pub status: String,
    pub seconds: f64,
}

pub fn paint(frame: &mut Frame, channels: [ChannelStatus; 2], reels: [Reel; 2]) {
    let area = frame.area();
    frame
        .buffer_mut()
        .set_style(area, Style::new().bg(BG).fg(ICE));
    let header = header_rows(area.width, area.height);
    if header == 0 {
        return;
    }
    let cassette = has_cassette(area);
    let height = if cassette { 7 } else { header };
    crest(frame, Rect::new(0, 0, area.width, height), channels);
    if !cassette {
        return;
    }
    // Even the shortest demo roll (125 ms) must cross a spindle step.
    let [a, b] = reels
        .each_ref()
        .map(|r| ["─", "╱", "│", "╲"][((r.seconds * 12.) as usize) % 4]);
    let x = (area.width - 26) / 2;
    let tape = vec![
        Line::from("╔════════════════════════╗"),
        Line::from(vec![
            Span::raw("║ "),
            Span::styled("░▒▓█", DECK[0]),
            Span::styled("  B H Z   01  ", ICE),
            Span::styled("█▓▒░", DECK[1]),
            Span::raw(" ║"),
        ]),
        Line::styled(format!("║  ( {a} ) ▓▓▒░░▒▓▓ ( {b} )  ║"), AMBER),
        Line::from("║ ▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄ ║"),
        Line::from("╚══╡ ◉   ▀▀    ▀▀   ◉ ╞══╝"),
    ];
    frame.render_widget(
        ratatui::widgets::Paragraph::new(tape).style(rail(Rgb(134, 157, 201))),
        Rect::new(x, height, 26, 5),
    );
    let width = (x - 4).min(60);
    for (i, reel) in reels.into_iter().enumerate() {
        let left = if i == 0 { x - width - 2 } else { x + 28 };
        let peak = usize::from(channels[i].level.min(100)).div_ceil(5);
        let lines = vec![
            Line::styled(
                format!(" DECK {}  {}", ["A", "B"][i], reel.title),
                rail(DECK[i]),
            ),
            Line::from(format!(" {}", reel.status)),
            Line::from(vec![
                Span::raw(" PEAK  "),
                Span::styled("▮".repeat(peak), DECK[i]),
                Span::styled("·".repeat(20 - peak), DIM),
            ]),
        ];
        rows(frame, Rect::new(left, height + 1, width, 3), lines);
    }
}

// Inline images sit behind the text layer and need default-background cells.
pub fn image_lane(frame: &mut Frame, y: u16, rows: u16, head: Option<(u16, Color)>) {
    for j in y..y + rows {
        for i in 0..frame.area().width {
            let cell = &mut frame.buffer_mut()[(i, j)];
            cell.set_bg(Color::Reset);
            if let Some((x, color)) = head
                && i == x
            {
                cell.set_char('│').set_fg(color);
            }
        }
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let (Rgb(r, g, b), Rgb(x, y, z)) = (a, b) else {
        return a;
    };
    let m = |u: u8, v: u8| (u as f32 + (v as f32 - u as f32) * t.clamp(0., 1.)) as u8;
    Rgb(m(r, x), m(g, y), m(b, z))
}
fn pair(f: &mut Frame, x: u16, y: u16, t: Color, b: Color) {
    let cell = &mut f.buffer_mut()[(x, y)];
    if t == b {
        cell.set_char(' ').set_bg(t);
    } else if t == BG {
        cell.set_char('▄').set_fg(b).set_bg(BG);
    } else {
        cell.set_char('▀').set_fg(t).set_bg(b);
    }
}
const FONT: [[u8; 9]; 10] = [
    [126, 127, 99, 99, 126, 99, 99, 127, 126],
    [126, 127, 99, 99, 126, 124, 110, 103, 99],
    [127, 127, 96, 96, 124, 96, 96, 127, 127],
    [28, 62, 119, 99, 99, 127, 127, 99, 99],
    [99, 103, 110, 124, 120, 124, 110, 103, 99],
    [63, 63, 12, 12, 12, 12, 12, 63, 63],
    [99, 115, 123, 123, 111, 111, 103, 103, 99],
    [62, 127, 99, 96, 111, 103, 99, 127, 62],
    [99, 99, 99, 99, 127, 127, 99, 99, 99],
    [127, 127, 7, 14, 28, 56, 112, 127, 127],
];
const MASK: [&str; 14] = [
    "      +++++++      ",
    "    ++.......++    ",
    "   +..#######..+   ",
    "  +.###########.+  ",
    "  +#############+  ",
    " **##.........##** ",
    " **#...#####...#** ",
    " **#.   .#.   .#** ",
    " **#.  X . X  .#** ",
    " **##...# #...##** ",
    "  * .###   ###. *  ",
    "     .#######.     ",
    "      # # # #      ",
    "      . . . .      ",
];
fn crest(f: &mut Frame, r: ratatui::layout::Rect, signals: [ChannelStatus; 2]) {
    let w = r.width as usize;
    let h = r.height as usize * 2;
    let scale = if w >= 200 { 2 } else { 1 };
    let glyph = if w < 88 { 5 } else { 7 * scale };
    let width = (glyph + 1) * 10 + 6;
    let ox = (w - width) / 2;
    let [a, b] = DECK;
    let dark = Rgb(41, 32, 115);
    let white = Rgb(248, 254, 255);
    let mut pix = vec![BG; w * h];
    let hh = h - 1;
    for depth in (0..=1).rev() {
        for y in 0..hh {
            let yy = if hh == 7 {
                [0, 2, 3, 4, 6, 7, 8][y]
            } else {
                y * 9 / hh
            };
            let slant = (hh - 1 - y) * 3 / (hh - 1);
            for (i, font) in FONT.iter().enumerate() {
                let c = if i < 8 { a } else { b };
                let face = match yy {
                    0 => white,
                    1 => mix(white, c, 0.43),
                    2 => c,
                    3 => mix(dark, c, 0.61),
                    4 => mix(dark, c, 0.17),
                    5 => mix(white, c, 0.32),
                    6 => c,
                    7 => mix(dark, c, 0.80),
                    _ => mix(dark, c, 0.54),
                };
                for x in 0..glyph {
                    let gx = if glyph == 5 {
                        [0, 2, 3, 4, 6][x]
                    } else {
                        x / scale
                    };
                    if font[yy] & (64 >> gx) == 0 {
                        continue;
                    }
                    let col = ox + slant + i * (glyph + 1) + if i >= 8 { 2 } else { 0 } + x + depth;
                    let bevel = gx == 0 || (gx > 0 && font[yy] & (128 >> gx) == 0);
                    pix[(y + depth) * w + col] = if depth == 1 {
                        mix(BG, dark, 0.94)
                    } else if bevel {
                        mix(face, white, 0.22)
                    } else {
                        face
                    };
                }
            }
        }
    }
    for side in 0..2 {
        let sig = &signals[side];
        let color = [a, b][side];
        let skull = ox >= 22;
        let start = if skull { 20 } else { 0 };
        for x in 0..ox.saturating_sub(1) {
            let col = if side == 0 { x } else { w - 1 - x };
            for y in 0..h {
                let v = if skull && x < 19 {
                    let ch = MASK[y * 14 / h].as_bytes()[if side == 0 { x } else { 18 - x }];
                    match ch {
                        b'#' => mix(white, color, y as f32 / h as f32),
                        b'.' => mix(dark, color, 0.48),
                        b'+' => color,
                        b'*' => {
                            if x % 2 == 0 {
                                color
                            } else {
                                mix(dark, color, 0.6)
                            }
                        }
                        b'X' => {
                            if sig.level > 0 {
                                mix(b, a, side as f32)
                            } else {
                                DIM
                            }
                        }
                        _ => BG,
                    }
                } else if x >= start {
                    let len = ox - start;
                    let k = x - start;
                    let amp = f32::from(sig.level) / 100.;
                    let dist = y.abs_diff(h / 2);
                    let peak = (amp * (h as f32 / 2. - 1.)) as usize;
                    if dist == 0 {
                        mix(dark, color, 0.83)
                    } else if dist <= peak && k % 3 != 2 {
                        mix(color, white, dist as f32 / h as f32)
                    } else if dist == 1 + k * 4 / len && k % 4 != 3 {
                        mix(dark, color, 0.41)
                    } else if dist == 2 + k * 4 / len {
                        dark
                    } else {
                        BG
                    }
                } else {
                    BG
                };
                pix[y * w + col] = v;
            }
        }
    }
    for y in 0..h / 2 {
        for x in 0..w {
            pair(
                f,
                r.x + x as u16,
                r.y + y as u16,
                pix[y * 2 * w + x],
                pix[(y * 2 + 1) * w + x],
            );
        }
    }
}

#[test]
fn peaks_survive_without_color() {
    for w in [36, 80, 210] {
        let row = |level| {
            mixer_line(
                ChannelStatus {
                    level,
                    ..Default::default()
                },
                "Q/W",
                "E/R",
                DECK[0],
                w,
            )
            .to_string()
        };
        assert_ne!(row(0), row(100));
        assert_eq!(row(0).chars().count(), row(100).chars().count());
    }
}
