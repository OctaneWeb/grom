//! The entries of a file, as `grom_format` reads them, and their values in bytes.

use std::{
    fs::File,
    io::{self, BufReader},
    iter,
};

use grom_format::{Header, Slot};
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Cell, Paragraph, Row, Table},
};

pub const HEADER: Color = Color::Cyan;
pub const PAYLOAD: Color = Color::Blue;
pub const SELECTED: Color = Color::Yellow;
pub const MUTED: Color = Color::DarkGray;

/// A file and which part of it is on the screen.
pub struct OpenFile {
    name: String,
    file: BufReader<File>,
    len: u64,
    header: Header,
    /// The entry whose value is shown.
    selected: usize,
    /// The first entry on the screen, and how many fit.
    first: usize,
    page: usize,
}

pub fn open(name: String, mut file: BufReader<File>) -> io::Result<OpenFile> {
    Ok(OpenFile {
        name,
        header: grom_format::read_header(&mut file)?,
        len: file.get_ref().metadata()?.len(),
        file,
        selected: 0,
        first: 0,
        page: 1,
    })
}

/// Moves the selection, if `key` is for that.
pub fn select(file: &mut OpenFile, key: KeyCode) {
    let selected = file.selected;
    let last = file.header.entries.len().saturating_sub(1);
    let target = match key {
        KeyCode::Up | KeyCode::Char('k') => selected.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => selected + 1,
        KeyCode::PageUp => selected.saturating_sub(file.page),
        KeyCode::PageDown => selected + file.page,
        KeyCode::Home | KeyCode::Char('g') => 0,
        KeyCode::End | KeyCode::Char('G') => last,
        _ => selected,
    };
    file.selected = target.min(last);
}

/// Selects the entry whose value is at `offset` and `len` long, and that has `key` unless that
/// is empty. Empty values take no room, so they are where the next value is.
pub fn select_value(file: &mut OpenFile, offset: u64, len: u64, key: &[u8]) {
    let is_it = |(entry, slot): &(Vec<u8>, Option<Slot>)| {
        let is_there = slot.is_some_and(|slot| slot.offset == offset && slot.len == len);
        is_there && (key.is_empty() || entry == key)
    };
    if let Some(i) = file.header.entries.iter().position(is_it) {
        file.selected = i;
    }
}

/// Draws `file`, which is number `number` of `count`. With `back`, Esc goes back to the tables.
pub fn draw(frame: &mut Frame, file: &mut OpenFile, number: usize, count: usize, back: bool) {
    let areas = Layout::vertical([
        Constraint::Length(6),
        Constraint::Fill(3),
        Constraint::Fill(2),
        Constraint::Length(1),
    ]);
    let [header, entries, value, keys] = areas.areas(frame.area());
    draw_header(frame, header, file, number, count);
    draw_entries(frame, entries, file);
    draw_value(frame, value, file);

    let mut help = " ↑ ↓ PgUp PgDn Home End  select    q  quit".to_owned();
    if back {
        help = help.replace("    q  quit", "    Esc  tables    q  quit");
    }
    if count > 1 {
        help.insert_str(0, " ← →  file   ");
    }
    frame.render_widget(Line::raw(help).fg(MUTED), keys);
}

fn draw_header(frame: &mut Frame, area: Rect, file: &OpenFile, number: usize, count: usize) {
    let entries = &file.header.entries;
    let slots = || entries.iter().filter_map(|(_, slot)| *slot);
    let values = slots().count();
    let payload_len: u64 = slots().map(|slot| slot.len).sum();
    let header_len = file.len.saturating_sub(payload_len);

    let kind = if file.header.complete {
        [
            "complete".green().bold(),
            ", replaces all older files".into(),
        ]
    } else {
        [
            "changes".yellow().bold(),
            " to what is in older files".into(),
        ]
    };
    let version = format!("    format version {}", grom_format::VERSION);
    let removed = entries.len() - values;
    let selected = entries.get(file.selected).and_then(|(_, slot)| *slot);
    let lines = vec![
        Line::from_iter(kind.into_iter().chain([version.fg(MUTED)])),
        Line::from(vec![
            "entries ".into(),
            format!("{}", entries.len()).bold(),
            "    with a value ".into(),
            format!("{values}").bold(),
            "    removed ".into(),
            format!("{removed}").bold(),
        ]),
        map_of(file.len, header_len, selected, area.width.saturating_sub(2)),
        Line::from(vec![
            "■".fg(HEADER),
            format!(" header {}   ", size(header_len)).into(),
            "■".fg(PAYLOAD),
            format!(" payload {}   ", size(payload_len)).into(),
            "■".fg(SELECTED),
            " selected value   ".into(),
            format!("{} in total", size(file.len)).fg(MUTED),
        ]),
    ];

    let number = match count {
        1 => String::new(),
        _ => format!(" {number} of {count} "),
    };
    // If the path is too long, its end says more than its start.
    let room = usize::from(area.width).saturating_sub(number.len() + "┌  ─┐".chars().count());
    let name_len = file.name.chars().count();
    let name: String = if name_len > room {
        let end = file.name.chars().skip(name_len + 1 - room.max(1));
        iter::once('…').chain(end).collect()
    } else {
        file.name.clone()
    };
    let block = Block::bordered()
        .title(format!(" {name} ").bold())
        .title_top(Line::raw(number).right_aligned());
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// A bar that stands for the whole file, colored by what is where.
fn map_of(len: u64, header_len: u64, selected: Option<Slot>, width: u16) -> Line<'static> {
    let width = u64::from(width);
    // Divided last for precision, and wide enough not to overflow.
    let offset = |cell: u64| (u128::from(len) * u128::from(cell) / u128::from(width)) as u64;
    let cells = (0..width).map(|cell| {
        let (start, end) = (offset(cell), offset(cell + 1).max(offset(cell) + 1));
        let has = |slot: Slot| slot.offset < end && start < slot.offset + slot.len;
        "█".fg(if selected.is_some_and(has) {
            SELECTED
        } else if start < header_len {
            HEADER
        } else {
            PAYLOAD
        })
    });
    cells.collect()
}

fn draw_entries(frame: &mut Frame, area: Rect, file: &mut OpenFile) {
    // Without the borders and the titles.
    file.page = usize::from(area.height).saturating_sub(3).max(1);
    file.first = file.first.min(file.selected);
    file.first = file
        .first
        .max((file.selected + 1).saturating_sub(file.page));

    let count = file.header.entries.len();
    let number_width = count.to_string().len().max(1);
    let offset_width = file.len.to_string().len().max("offset".len());
    let fixed = number_width + 2 * offset_width + "checksum".len();
    // Five gaps of two columns, and the borders.
    let rest = usize::from(area.width).saturating_sub(fixed + 5 * 2 + 2);
    let (key_width, value_width) = (rest.div_ceil(2), rest / 2);

    let shown = file.header.entries.iter().enumerate();
    let shown = shown.skip(file.first).take(file.page);
    let rows = shown.map(|(i, (key, slot))| {
        let number = format!("{:>number_width$}", i + 1).fg(MUTED);
        // The end of a key tells it apart from the next one, so cut from the middle.
        let key = shorten(key, key_width, key_width / 2);
        let row = match slot {
            Some(slot) => Row::new([
                Cell::from(number),
                Cell::from(key),
                Cell::from(format!("{:>offset_width$}", slot.offset)),
                Cell::from(format!("{:>offset_width$}", slot.len)),
                Cell::from(format!("{:08x}", slot.crc).fg(MUTED)),
                Cell::from(match grom_format::read_value(&mut file.file, *slot) {
                    Ok(value) if value.is_empty() => "empty".fg(MUTED).into(),
                    Ok(value) => shorten(&value, value_width, 0),
                    Err(error) => error.to_string().red().into(),
                }),
            ]),
            None => Row::new([
                Cell::from(number),
                Cell::from(key),
                Cell::from(format!("{:>offset_width$}", "-").fg(MUTED)),
                Cell::from(format!("{:>offset_width$}", "-").fg(MUTED)),
                Cell::from("-".fg(MUTED)),
                Cell::from("removed".red()),
            ]),
        };
        let is_selected = i == file.selected;
        let style = Style::new().add_modifier(Modifier::REVERSED);
        row.style(if is_selected { style } else { Style::new() })
    });

    let widths = [
        number_width,
        key_width,
        offset_width,
        offset_width,
        "checksum".len(),
        value_width,
    ];
    let titles = [
        format!("{:>number_width$}", "#"),
        "key".into(),
        format!("{:>offset_width$}", "offset"),
        format!("{:>offset_width$}", "length"),
        "checksum".into(),
        "value".into(),
    ];
    let position = format!(" {} of {count} ", (file.selected + 1).min(count));
    let table = Table::new(rows, widths.map(|width| Constraint::Length(width as u16)))
        .header(Row::new(titles).fg(HEADER).bold())
        .column_spacing(2)
        .block(
            Block::bordered()
                .title(" Entries ".bold())
                .title_top(Line::raw(position).right_aligned()),
        );
    frame.render_widget(table, area);
}

fn draw_value(frame: &mut Frame, area: Rect, file: &mut OpenFile) {
    let mut block = Block::bordered().title(" Value ".bold());
    let mut lines = Vec::new();
    if let Some((key, slot)) = file.header.entries.get(file.selected) {
        let width = usize::from(area.width).saturating_sub("┌ Value of  ┐".len());
        let mut title = shorten(key, width, width / 2);
        title.spans.insert(0, " Value of ".bold());
        title.push_span(" ");
        block = Block::bordered().title(title);

        match slot.map(|slot| grom_format::read_value(&mut file.file, slot)) {
            Some(Ok(value)) if value.is_empty() => lines.push("The value is empty.".into()),
            Some(Ok(value)) => {
                lines = hex_dump(&value, usize::from(area.height).saturating_sub(2));
            }
            Some(Err(error)) => lines.push(error.to_string().red().into()),
            None => lines.push("The key was removed. An older file may still have it.".into()),
        }
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// Shows as much of `value` as fits in `height` lines.
pub fn hex_dump(value: &[u8], height: usize) -> Vec<Line<'static>> {
    let rows = value.len().div_ceil(16);
    let shown = if rows > height {
        height.saturating_sub(1)
    } else {
        rows
    };
    let lines = value.chunks(16).take(shown).enumerate().map(|(i, bytes)| {
        let hex: String = (0..16)
            .map(|i| {
                let gap = if i == 8 { " " } else { "" };
                match bytes.get(i) {
                    Some(byte) => format!("{gap}{byte:02x} "),
                    None => format!("{gap}   "),
                }
            })
            .collect();
        let text = bytes.iter().map(|byte| match is_text(byte) {
            true => Span::raw(char::from(*byte).to_string()),
            false => "·".fg(MUTED),
        });
        let offset = format!("{:08x}  ", i * 16).fg(MUTED);
        Line::from_iter([offset, hex.into(), " ".into()].into_iter().chain(text))
    });
    let mut lines: Vec<_> = lines.collect();
    if shown < rows {
        let rest = format!("… {} more bytes", value.len() - shown * 16);
        lines.push(rest.fg(MUTED).into());
    }
    lines
}

/// Fits `bytes` in `width` columns: text as it is, and other bytes in hexadecimal. If something
/// has to be left out, `tail` of the columns are for the end.
pub fn shorten(bytes: &[u8], width: usize, tail: usize) -> Line<'static> {
    if fitting(bytes.iter(), width) == bytes.len() {
        return Line::from(spans(bytes));
    }
    let start = fitting(bytes.iter(), width.saturating_sub(tail + 1));
    let end = fitting(bytes.iter().rev(), tail);
    let mut line = Line::from(spans(&bytes[..start]));
    line.push_span("…".fg(MUTED));
    line.extend(spans(&bytes[bytes.len() - end..]));
    line
}

/// How many of `bytes` fit in `width` columns.
fn fitting<'a>(bytes: impl Iterator<Item = &'a u8>, width: usize) -> usize {
    let mut used = 0;
    let fits = |byte: &&u8| {
        used += if is_text(byte) { 1 } else { 2 };
        used <= width
    };
    bytes.take_while(fits).count()
}

fn spans(bytes: &[u8]) -> Vec<Span<'static>> {
    let runs = bytes.chunk_by(|a, b| is_text(a) == is_text(b));
    runs.map(|run| match is_text(&run[0]) {
        true => Span::raw(String::from_utf8_lossy(run).into_owned()),
        false => run
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            .fg(MUTED),
    })
    .collect()
}

fn is_text(byte: &u8) -> bool {
    matches!(byte, b' '..=b'~')
}

pub fn size(bytes: u64) -> String {
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64;
    let mut unit = "B";
    for larger in units {
        if size < 1024.0 {
            break;
        }
        size /= 1024.0;
        unit = larger;
    }
    match unit {
        "B" => format!("{bytes} B"),
        _ => format!("{size:.1} {unit}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, Write};

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    /// Opens a file with these entries, in which the byte at `damaged` is wrong.
    fn file(entries: &[(&[u8], Option<&[u8]>)], damaged: Option<u64>) -> OpenFile {
        let mut file = tempfile::tempfile().unwrap();
        let sizes = entries
            .iter()
            .map(|(key, value)| (key.to_vec(), value.map(grom_format::measure)));
        grom_format::write_header(&mut file, false, sizes).unwrap();
        for value in entries.iter().filter_map(|(_, value)| *value) {
            file.write_all(value).unwrap();
        }
        if let Some(back) = damaged {
            file.seek(io::SeekFrom::End(-(back as i64))).unwrap();
            file.write_all(b"!").unwrap();
        }
        open("a.grom".into(), BufReader::new(file)).unwrap()
    }

    /// What is on a screen of this size, line by line.
    fn screen(file: &mut OpenFile, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw(frame, file, 1, 2, false))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let lines = buffer.content.chunks(width.into());
        lines
            .map(|line| line.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    #[track_caller]
    fn assert_shows(screen: &[String], text: &str) {
        let shows = screen.iter().any(|line| line.contains(text));
        assert!(shows, "no {text:?} in\n{}", screen.join("\n"));
    }

    #[test]
    fn shows_the_header_and_the_values() {
        let entries: [(&[u8], Option<&[u8]>); 4] = [
            (b"name", Some(b"Ada \"the\" Countess\x00\x01")),
            (b"row/\x00\x07", None),
            (b"empty", Some(b"")),
            (b"long", Some(&[b'x'; 5000])),
        ];
        let mut file = file(&entries, None);
        let first = screen(&mut file, 100, 30);
        for text in [
            "a.grom",
            "1 of 2",
            "changes to what is in older files    format version 2",
            "entries 4    with a value 3    removed 1",
            "payload 4.9 KiB",
            "Ada \"the\" Countess0001",
            "row/0007",
            "removed",
            "xxx…",
            "Value of name",
            "00000000  41 64 61 20 22 74 68 65  22 20 43 6f 75 6e 74 65  Ada \"the\" Counte",
            "00000010  73 73 00 01                                       ss··",
            "← →  file",
        ] {
            assert_shows(&first, text);
        }

        select(&mut file, KeyCode::Down);
        let removed = screen(&mut file, 100, 30);
        assert_shows(
            &removed,
            "The key was removed. An older file may still have it.",
        );
        select(&mut file, KeyCode::Down);
        assert_shows(&screen(&mut file, 100, 30), "The value is empty.");
        select(&mut file, KeyCode::Down);
        let long = screen(&mut file, 100, 30);
        assert_shows(&long, "4 of 4");
        assert_shows(&long, " more bytes");
        select(&mut file, KeyCode::Down);
        assert_eq!(file.selected, 3, "stays on the last one");
    }

    #[test]
    fn selects_a_value_by_where_it_is() {
        let entries: [(&[u8], Option<&[u8]>); 4] = [
            (b"a", Some(b"")),
            (b"b", Some(b"")),
            (b"c", Some(b"xy")),
            (b"d", None),
        ];
        let mut file = file(&entries, None);
        let offset = |i: usize| file.header.entries[i].1.unwrap().offset;
        let (empty, c) = (offset(1), offset(2));
        assert_eq!(offset(0), empty, "empty values take no room");
        assert_eq!(offset(2), empty, "so does the value after them");
        select_value(&mut file, c, 2, b"");
        assert_eq!(file.selected, 2);
        select_value(&mut file, empty, 0, b"b");
        assert_eq!(file.selected, 1);
        select_value(&mut file, 999, 2, b"");
        assert_eq!(file.selected, 1, "stays where it was");
    }

    #[test]
    fn a_long_path_keeps_its_end() {
        let mut file = file(&[], None);
        file.name = format!("/{}/00000007.grom", "directory/".repeat(20));
        let screen = screen(&mut file, 60, 24);
        assert!(screen[0].starts_with("┌ …"), "{}", screen[0]);
        assert!(
            screen[0].ends_with("/00000007.grom ─ 1 of 2 ┐"),
            "{}",
            screen[0]
        );
    }

    #[test]
    fn scrolls_to_the_selected_entry() {
        let keys: Vec<_> = (0..1000).map(|n| format!("key {n}")).collect();
        let entries: Vec<_> = keys.iter().map(|key| (key.as_bytes(), None)).collect();
        let mut file = file(&entries, None);
        screen(&mut file, 80, 24);
        let page = file.page;
        assert!(page > 3);
        for (key, expected) in [
            (KeyCode::PageDown, page),
            (KeyCode::End, 999),
            (KeyCode::Up, 998),
            (KeyCode::PageUp, 998 - page),
            (KeyCode::Home, 0),
            (KeyCode::Up, 0),
        ] {
            select(&mut file, key);
            assert_eq!(file.selected, expected);
            let screen = screen(&mut file, 80, 24);
            assert_shows(&screen, &format!("{}  key {expected} ", expected + 1));
            assert_shows(&screen, &format!("{} of 1000", expected + 1));
        }
    }

    #[test]
    fn a_damaged_value_does_not_hide_the_others() {
        let entries: [(&[u8], Option<&[u8]>); 2] = [(b"a", Some(b"good")), (b"b", Some(b"bad"))];
        let mut file = file(&entries, Some(1));
        select(&mut file, KeyCode::End);
        let screen = screen(&mut file, 120, 24);
        assert_shows(&screen, "good");
        assert_shows(&screen, "│a checksum does not match");
    }

    #[test]
    fn any_size_can_be_drawn() {
        let mut empty = file(&[], None);
        assert_shows(&screen(&mut empty, 80, 24), "0 of 0");
        let mut file = file(&[(b"key \x00\x01", Some(&[0; 100])), (b"", None)], None);
        for (width, height) in (1..90).flat_map(|w| [1, 3, 7, 12, 40].map(|h| (w, h))) {
            screen(&mut empty, width, height);
            screen(&mut file, width, height);
        }
    }

    #[test]
    fn shortens_to_the_width() {
        let shorten = |bytes: &[u8], width, tail| {
            let line = shorten(bytes, width, tail);
            assert!(line.width() <= width, "{line}");
            line.to_string()
        };
        assert_eq!(shorten(b"abcdef", 6, 3), "abcdef");
        assert_eq!(shorten(b"abcdefg", 6, 3), "ab…efg");
        assert_eq!(shorten(b"abcdefg", 6, 0), "abcde…");
        assert_eq!(shorten(b"ab\x00\xff", 6, 0), "ab00ff");
        assert_eq!(shorten(b"ab\x00\xff", 5, 0), "ab00…");
        assert_eq!(shorten(b"ab\x00\xff", 4, 2), "a…ff");
        assert_eq!(shorten(b"a\\'\"", 4, 0), "a\\'\"");
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(64 << 20), "64.0 MiB");
        assert_eq!(size(u64::MAX), "16777216.0 TiB");
    }
}
