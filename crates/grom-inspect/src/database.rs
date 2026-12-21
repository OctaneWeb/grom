//! The database as tables of rows, as admin pages of databases show them.
//!
//! What a row holds comes from [`grom::decode`]: this only lays it out.

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use grom::{Db, Type, Value};
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Cell, Paragraph, Row, Table},
};
use tokio::runtime::Runtime;

use crate::files::{HEADER, MUTED, SELECTED, hex_dump, shorten, size};

/// How many rows a page has.
pub const PAGE: usize = 50;

/// The widest a column of the grid gets.
const COLUMN: usize = 40;

/// What the sidebar lists: the tables, and after them every key there is.
struct Source {
    name: String,
    /// What `#[grom::schema]` wrote about the table's struct, and what that means, if this can
    /// tell. Empty for the keys.
    description: String,
    ty: Option<Type>,
    is_table: bool,
    total: usize,
}

/// A row of a table, or a key with its value.
struct Item {
    id: u64,
    /// The key, if this is not a row.
    key: Vec<u8>,
    bytes: Vec<u8>,
    /// The row, or why it cannot be read. `None` if this is not a row.
    row: Option<Result<Value, String>>,
    location: Option<(PathBuf, u64)>,
}

/// A database, and which part of it is on the screen.
pub struct Database {
    dir: String,
    db: Db,
    runtime: Runtime,
    sources: Vec<Source>,
    source: usize,
    /// Whether keys go to the sidebar rather than to the rows.
    sidebar: bool,
    /// Whether rows are shown as documents rather than in a grid.
    documents: bool,
    page: usize,
    /// The rows of the page, or why one cannot be read.
    items: Vec<Result<Item, String>>,
    selected: usize,
    /// The first row on the screen, or the first line for documents.
    first: usize,
    /// The first column on the screen after the id, and how many there are.
    column: usize,
    columns: usize,
    /// How far the selected row is scrolled, if it is shown with its bytes.
    detail: Option<usize>,
    /// Something to tell until the next key.
    pub notice: Option<String>,
}

/// Opens the database in `dir`, for reading only.
pub fn open(dir: &Path) -> Result<Database, String> {
    let text = |error: grom::Error| error.to_string();
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    let runtime = runtime.map_err(|error| error.to_string())?;
    let db = runtime.block_on(Db::open_read_only(dir)).map_err(text)?;
    let tables = runtime.block_on(db.tables()).map_err(text)?;
    let tables = tables.into_iter().map(|(name, description)| Source {
        ty: Type::parse(&description),
        name,
        description,
        is_table: true,
        total: 0,
    });
    let keys = Source {
        name: "all keys".into(),
        description: String::new(),
        ty: None,
        is_table: false,
        total: 0,
    };
    let mut database = Database {
        dir: dir.display().to_string(),
        db,
        runtime,
        sources: tables.chain([keys]).collect(),
        source: 0,
        sidebar: false,
        documents: false,
        page: 0,
        items: Vec::new(),
        selected: 0,
        first: 0,
        column: 0,
        columns: 0,
        detail: None,
        notice: None,
    };
    for source in 0..database.sources.len() {
        // Counting reads no values, so it cannot fail on a damaged one.
        database.sources[source].total = database.fetch(source, 0..0).map_err(text)?.0;
    }
    database.load();
    Ok(database)
}

/// The files of the database, oldest first.
pub fn files(database: &Database) -> Vec<PathBuf> {
    database.db.files()
}

/// Where the selected value is: its file, offset and length, and its key if it is not a row.
pub fn location(database: &Database) -> Option<(PathBuf, u64, u64, Vec<u8>)> {
    let item = database.items.get(database.selected)?.as_ref().ok()?;
    let (path, offset) = item.location.clone()?;
    Some((path, offset, item.bytes.len() as u64, item.key.clone()))
}

impl Database {
    /// How many items `source` has, and the ones at the positions in `part`.
    fn fetch(&self, source: usize, part: Range<usize>) -> grom::Result<(usize, Vec<Item>)> {
        let source = &self.sources[source];
        if !source.is_table {
            let (total, entries) = self.runtime.block_on(self.db.entries(part))?;
            let items = entries.into_iter().map(|(key, bytes, location)| Item {
                id: 0,
                key,
                bytes,
                row: None,
                location,
            });
            return Ok((total, items.collect()));
        }
        let (total, rows) = self.runtime.block_on(self.db.rows(&source.name, part))?;
        let items = rows.into_iter().map(|(id, bytes, location)| {
            let row = match &source.ty {
                Some(ty) => grom::decode(ty, &bytes).map_err(|error| error.to_string()),
                None => Err("this version cannot read the table's description".into()),
            };
            Item {
                id,
                key: Vec::new(),
                bytes,
                row: Some(row),
                location,
            }
        });
        Ok((total, items.collect()))
    }

    /// Reads the rows of the page.
    fn load(&mut self) {
        let total = self.sources[self.source].total;
        self.page = self.page.min(total.saturating_sub(1) / PAGE);
        let part = self.page * PAGE..total.min((self.page + 1) * PAGE);
        self.items = match self.fetch(self.source, part.clone()) {
            Ok((_, items)) => items.into_iter().map(Ok).collect(),
            // One of them cannot be read: find out which.
            Err(_) => part
                .map(|i| match self.fetch(self.source, i..i + 1) {
                    Ok((_, items)) => items.into_iter().next().ok_or("it is gone".into()),
                    Err(error) => Err(error.to_string()),
                })
                .collect(),
        };
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
    }

    fn total(&self) -> usize {
        self.sources[self.source].total
    }

    /// Selects the next row, or the previous one, also on another page.
    fn step(&mut self, forward: bool) {
        if forward && self.selected + 1 < self.items.len() {
            self.selected += 1;
        } else if forward && (self.page + 1) * PAGE < self.total() {
            self.page += 1;
            self.selected = 0;
            self.load();
        } else if !forward && self.selected > 0 {
            self.selected -= 1;
        } else if !forward && self.page > 0 {
            self.page -= 1;
            self.selected = PAGE - 1;
            self.load();
        }
    }

    fn turn_to(&mut self, page: usize) {
        self.page = page;
        self.selected = 0;
        self.first = 0;
        self.load();
    }

    fn choose(&mut self, source: usize) {
        if source != self.source {
            self.source = source;
            self.column = 0;
            self.turn_to(0);
        }
    }
}

/// Reacts to a key.
pub fn key(database: &mut Database, key: KeyCode) {
    let d = database;
    d.notice = None;
    if let Some(scroll) = &mut d.detail {
        match key {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Backspace => d.detail = None,
            KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *scroll += 1,
            KeyCode::PageUp => *scroll = scroll.saturating_sub(20),
            KeyCode::PageDown => *scroll += 20,
            KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => {
                d.step(matches!(key, KeyCode::Right | KeyCode::Char('l')));
                d.detail = Some(0);
            }
            _ => {}
        }
        return;
    }
    if d.sidebar {
        match key {
            KeyCode::Up | KeyCode::Char('k') => d.choose(d.source.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => d.choose((d.source + 1) % d.sources.len()),
            KeyCode::Tab | KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                d.sidebar = false;
            }
            _ => {}
        }
        return;
    }
    let is_table = d.sources[d.source].is_table;
    match key {
        KeyCode::Tab | KeyCode::BackTab => d.sidebar = true,
        KeyCode::Up | KeyCode::Char('k') => d.step(false),
        KeyCode::Down | KeyCode::Char('j') => d.step(true),
        KeyCode::Left | KeyCode::Char('h') => d.column = d.column.saturating_sub(1),
        KeyCode::Right | KeyCode::Char('l') => {
            d.column = (d.column + 1).min(d.columns.saturating_sub(1));
        }
        KeyCode::PageUp | KeyCode::Char('p') => d.turn_to(d.page.saturating_sub(1)),
        KeyCode::PageDown | KeyCode::Char('n') => d.turn_to(d.page + 1),
        KeyCode::Home | KeyCode::Char('g') => d.turn_to(0),
        KeyCode::End | KeyCode::Char('G') => d.turn_to(usize::MAX),
        KeyCode::Char('v') if is_table => {
            d.documents = !d.documents;
            d.first = 0;
        }
        KeyCode::Enter if !d.items.is_empty() => d.detail = Some(0),
        _ => {}
    }
}

pub fn draw(frame: &mut Frame, database: &mut Database) {
    let d = database;
    let areas = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ]);
    let [top, body, bottom] = areas.areas(frame.area());

    let keys = d.sources.last().map_or(0, |keys| keys.total);
    let summary = format!(
        "{} files · {keys} keys · {} tables · read-only ",
        d.db.files().len(),
        d.sources.len() - 1,
    );
    let summary_width = summary.chars().count() as u16;
    let [path, summary_area] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(summary_width)]).areas(top);
    // If the path is too long, its end says more than its start.
    let room = usize::from(path.width).saturating_sub(" grom  ".len() + 2);
    let dir = d.dir.chars().rev().collect::<String>();
    let dir: String = clip(&dir, room).chars().rev().collect();
    let path_line = Line::from(vec![" grom ".reversed().bold(), " ".into(), dir.bold()]);
    frame.render_widget(path_line, path);
    frame.render_widget(Line::raw(summary).fg(MUTED), summary_area);

    let widest = d
        .sources
        .iter()
        .map(|source| source.name.chars().count() + source.total.to_string().len() + 5);
    let side_width = widest
        .max()
        .unwrap_or(0)
        .clamp(14, 32)
        .min(usize::from(body.width / 3));
    let [side, main] =
        Layout::horizontal([Constraint::Length(side_width as u16), Constraint::Fill(1)])
            .areas(body);
    if d.detail.is_some() && !d.items.is_empty() {
        draw_detail(frame, body, d);
        return draw_help(frame, bottom, d);
    }
    draw_sidebar(frame, side, d);
    if d.documents && d.sources[d.source].is_table {
        draw_documents(frame, main, d);
    } else {
        draw_grid(frame, main, d);
    }
    draw_help(frame, bottom, d);
}

fn draw_help(frame: &mut Frame, bottom: Rect, d: &Database) {
    let keys = if let Some(notice) = &d.notice {
        vec![format!(" {notice}").red()]
    } else if d.detail.is_some() {
        help(
            &[
                ("↑ ↓", "scroll"),
                ("← →", "row"),
                ("f", "in its file"),
                ("Esc", "back"),
                ("q", "quit"),
            ],
            bottom.width,
        )
    } else if d.sidebar {
        help(
            &[
                ("↑ ↓", "table"),
                ("Tab", "rows"),
                ("f", "files"),
                ("q", "quit"),
            ],
            bottom.width,
        )
    } else {
        let mut keys = vec![("↑ ↓", "row"), ("PgUp PgDn", "page")];
        if !d.documents || !d.sources[d.source].is_table {
            keys.push(("← →", "columns"));
        }
        keys.push(("Enter", "bytes"));
        if d.sources[d.source].is_table {
            keys.push(("v", if d.documents { "grid" } else { "documents" }));
        }
        keys.extend([
            ("Tab", "tables"),
            ("f", "files"),
            ("Home End", "first and last page"),
            ("q", "quit"),
        ]);
        help(&keys, bottom.width)
    };
    frame.render_widget(Line::from(keys), bottom);
}

/// What the keys do, as many as fit in `width` columns, and always the last one.
fn help(keys: &[(&str, &str)], width: u16) -> Vec<Span<'static>> {
    let width_of = |(key, what): &&(&str, &str)| key.chars().count() + what.chars().count() + 4;
    let Some((last, keys)) = keys.split_last() else {
        return Vec::new();
    };
    let mut room = usize::from(width).saturating_sub(width_of(&last));
    let fitting = keys.iter().take_while(|key| {
        let fits = width_of(key) <= room;
        room = room.saturating_sub(width_of(key));
        fits
    });
    let keys = fitting
        .chain([last])
        .flat_map(|(key, what)| [format!(" {key} ").bold(), format!("{what}  ").fg(MUTED)]);
    keys.collect()
}

/// The border of a part of the screen, which stands out if keys go to it.
fn block(focused: bool) -> Block<'static> {
    let block = Block::bordered();
    match focused {
        true => block.border_style(Style::new().fg(SELECTED)),
        false => block,
    }
}

fn draw_sidebar(frame: &mut Frame, area: Rect, d: &Database) {
    let width = usize::from(area.width.saturating_sub(2));
    let mut lines = Vec::new();
    let mut selected = 0;
    if d.sources.len() == 1 {
        lines.push(Line::raw(" no tables").fg(MUTED));
    }
    for (i, source) in d.sources.iter().enumerate() {
        if !source.is_table {
            lines.push(Line::raw("─".repeat(width)).fg(MUTED));
        }
        let count = source.total.to_string();
        let name = clip(&source.name, width.saturating_sub(count.len() + 3));
        let gap = width.saturating_sub(name.chars().count() + count.len() + 2);
        let mut line = Line::from(vec![
            format!(" {name}{} ", " ".repeat(gap)).into(),
            count.fg(MUTED),
        ]);
        if i == d.source {
            selected = lines.len();
            line = line.style(Modifier::REVERSED);
        }
        lines.push(line);
    }
    let height = usize::from(area.height.saturating_sub(2)).max(1);
    let lines = lines.split_off((selected + 1).saturating_sub(height).min(lines.len()));
    let block = block(d.sidebar).title(" Tables ".bold());
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// The title of the rows' part of the screen, and where on the pages it is.
fn titled(d: &Database, area: Rect) -> Block<'static> {
    let source = &d.sources[d.source];
    let total = source.total;
    let start = d.page * PAGE;
    let what = if source.is_table { "rows" } else { "keys" };
    let position = match total {
        0 => format!(" no {what} "),
        _ => format!(
            " {what} {}–{} of {total} · page {} of {} ",
            start + 1,
            start + d.items.len(),
            d.page + 1,
            total.div_ceil(PAGE),
        ),
    };
    let mut block = block(!d.sidebar)
        .title(format!(" {} ", source.name).bold())
        .title_top(Line::raw(position).right_aligned());
    if !source.description.is_empty() {
        // Leaves room for which columns are on the screen.
        let room = usize::from(area.width).saturating_sub(28);
        let description = clip(&source.description, room);
        block = block.title_bottom(format!(" {description} ").fg(MUTED));
    }
    block
}

fn draw_grid(frame: &mut Frame, area: Rect, d: &mut Database) {
    let source = &d.sources[d.source];
    let mut block = titled(d, area);
    if d.items.is_empty() {
        let empty = match source.is_table {
            true => "The table has no rows.",
            false => "The database has no keys.",
        };
        frame.render_widget(Paragraph::new(empty.fg(MUTED)).block(block), area);
        return;
    }

    // The titles of the columns, and the cells of each row after the id, or why there are none.
    type Cells = Result<Vec<Line<'static>>, String>;
    let (titles, rows): (Vec<String>, Vec<Cells>) = if !source.is_table {
        let titles = ["key", "length", "value", "file"].map(String::from).into();
        let rows = d.items.iter().map(|item| match item {
            Ok(item) => Ok(vec![
                shorten(&item.key, COLUMN, COLUMN / 2),
                Line::raw(item.bytes.len().to_string()).right_aligned(),
                match item.bytes.is_empty() {
                    true => Line::raw("empty").fg(MUTED),
                    false => shorten(&item.bytes, COLUMN, 0),
                },
                item.location.as_ref().map_or("".into(), |(path, offset)| {
                    Line::raw(format!("{} at {offset}", file_name(path))).fg(MUTED)
                }),
            ]),
            Err(error) => Err(error.clone()),
        });
        (titles, rows.collect())
    } else if let Some(ty) = &source.ty {
        let columns = columns(ty);
        let titles = columns.iter().map(|(name, _)| name.clone()).collect();
        let rows = d.items.iter().map(|item| match item {
            Ok(Item {
                row: Some(Ok(row)), ..
            }) => Ok(columns
                .iter()
                .map(|(_, path)| cell(lookup(row, path)))
                .collect()),
            Ok(Item {
                row: Some(Err(error)),
                ..
            })
            | Err(error) => Err(error.clone()),
            Ok(_) => Ok(Vec::new()),
        });
        (titles, rows.collect())
    } else {
        let rows = d.items.iter().map(|item| match item {
            Ok(item) => Ok(vec![shorten(&item.bytes, COLUMN, 0)]),
            Err(error) => Err(error.clone()),
        });
        (vec!["bytes".into()], rows.collect())
    };

    // Each column is as wide as what it has on this page.
    let mut widths: Vec<_> = titles.iter().map(|title| title.chars().count()).collect();
    for row in rows.iter().flatten() {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    let widths: Vec<_> = widths.into_iter().map(|width| width.min(COLUMN)).collect();
    // Keys have no id, so they are numbered.
    let ids = d.items.iter().enumerate().map(|(i, item)| match item {
        Ok(item) if source.is_table => item.id.to_string(),
        Ok(_) => (d.page * PAGE + i + 1).to_string(),
        Err(_) => "?".into(),
    });
    let ids: Vec<_> = ids.collect();
    let id_width = ids.iter().map(String::len).max().unwrap_or(0).max(2);

    // As many columns as fit, from the first one on the screen, and of the next one what fits
    // if that is enough to be of use.
    d.columns = titles.len();
    d.column = d.column.min(d.columns.saturating_sub(1));
    let mut room = usize::from(area.width.saturating_sub(2)).saturating_sub(id_width + 2);
    let mut shown = Vec::new();
    for (column, &width) in widths.iter().enumerate().skip(d.column) {
        if width > room && !shown.is_empty() && room < width.min(8) {
            break;
        }
        shown.push((column, width.min(room)));
        if width > room {
            break;
        }
        room = room.saturating_sub(width + 2);
    }
    let is_cut = shown
        .last()
        .is_some_and(|(column, width)| *width < widths[*column]);
    if shown.len() < titles.len() || is_cut {
        let last = shown.last().map_or(0, |(column, _)| column + 1);
        let columns = format!(" columns {}–{last} of {} ", d.column + 1, titles.len());
        block = block.title_bottom(Line::raw(columns).right_aligned());
    }

    let height = usize::from(area.height.saturating_sub(3)).max(1);
    d.first = d.first.min(d.selected);
    d.first = d.first.max((d.selected + 1).saturating_sub(height));
    let is_row = source.is_table;
    let lines = rows.iter().zip(&ids).enumerate().skip(d.first).take(height);
    let lines = lines.map(|(i, (row, id))| {
        let id = Line::raw(id.clone()).fg(MUTED).right_aligned();
        let cells = shown.iter().map(|(column, _)| match row {
            Ok(row) => row.get(*column).cloned().unwrap_or_default(),
            Err(_) => Line::default(),
        });
        let style = match i == d.selected {
            true => Style::new().add_modifier(Modifier::REVERSED),
            false => Style::new(),
        };
        Row::new(std::iter::once(id).chain(cells).map(Cell::from)).style(style)
    });
    let id_title = if is_row { "id" } else { "#" };
    let header = std::iter::once(format!("{id_title:>id_width$}")).chain(
        shown
            .iter()
            .map(|(column, width)| clip(&titles[*column], *width)),
    );
    let constraints = std::iter::once(id_width)
        .chain(shown.iter().map(|(_, width)| *width))
        .map(|width| Constraint::Length(width as u16));
    let inner = block.inner(area);
    let table = Table::new(lines, constraints)
        .header(Row::new(header).fg(HEADER).bold())
        .column_spacing(2)
        .block(block);
    frame.render_widget(table, area);

    // Why a row cannot be read goes across all of its columns.
    let x = inner
        .x
        .saturating_add(id_width as u16 + 2)
        .min(inner.right());
    let shown_rows = rows.iter().enumerate().skip(d.first).take(height);
    for (line, (_, row)) in shown_rows.enumerate() {
        let y = inner.y + 1 + line as u16;
        if let Err(error) = row
            && y < inner.bottom()
        {
            let area = Rect::new(x, y, inner.right() - x, 1);
            frame.render_widget(Line::raw(error.clone()).red(), area);
        }
    }
}

fn draw_documents(frame: &mut Frame, area: Rect, d: &mut Database) {
    let block = titled(d, area);
    let width = usize::from(area.width.saturating_sub(2));
    let fit = Fit {
        width,
        items: 10,
        wrap: false,
    };
    let mut lines = Vec::new();
    let mut selected = 0..0;
    for (i, item) in d.items.iter().enumerate() {
        let start = lines.len();
        let id = match item {
            Ok(item) => format!(" {} ", item.id),
            Err(_) => " ? ".into(),
        };
        let rule = "─".repeat(width.saturating_sub(id.chars().count() + 1));
        let mut heading = Line::from(vec!["─".fg(MUTED), id.bold(), rule.fg(MUTED)]);
        if i == d.selected {
            heading = heading.style(Modifier::REVERSED);
        }
        lines.push(heading);
        describe(item, &fit, &mut lines);
        if i == d.selected {
            selected = start..lines.len();
        }
    }
    if lines.is_empty() {
        lines.push(Line::raw("The table has no rows.").fg(MUTED));
    }

    // All of the selected row, or as much of it as fits.
    let height = usize::from(area.height.saturating_sub(2)).max(1);
    d.first = d.first.min(selected.start);
    d.first = d
        .first
        .max(selected.end.saturating_sub(height))
        .min(selected.start);
    let lines = lines.split_off(d.first.min(lines.len()));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// What is in `item`, as lines of `name: value`.
fn describe(item: &Result<Item, String>, fit: &Fit, out: &mut Vec<Line<'static>>) {
    match item {
        Ok(Item {
            row: Some(Ok(Value::Struct(fields))),
            ..
        }) => document(fields, 2, fit, out),
        Ok(Item {
            row: Some(Ok(value)),
            ..
        }) => out.push(Line::from(vec!["  ".into(), styled(value)])),
        Ok(Item {
            row: Some(Err(error)),
            ..
        })
        | Err(error) => out.push(Line::raw(format!("  {error}")).red()),
        Ok(item) => {
            let mut key = shorten(&item.key, fit.width.saturating_sub(7), fit.width / 3);
            key.spans.insert(0, "  key: ".fg(HEADER));
            out.push(key);
        }
    }
}

fn draw_detail(frame: &mut Frame, area: Rect, d: &mut Database) {
    let source = &d.sources[d.source];
    let Some(item) = d.items.get(d.selected) else {
        return;
    };
    let title = match item {
        Ok(item) if source.is_table => format!(" {} · row {} ", source.name, item.id),
        _ if source.is_table => format!(" {} ", source.name),
        _ => " Key ".into(),
    };
    let block = block(true).title(title.bold());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let wide = inner.width >= 130;
    let [left, right] = match wide {
        true => Layout::horizontal([Constraint::Fill(1), Constraint::Length(76)])
            .spacing(3)
            .areas(inner),
        false => [inner, Rect::default()],
    };
    let mut lines = match item.as_ref().map(|item| &item.location) {
        Ok(Some((path, offset))) => vec![Line::from(vec![
            "stored in ".fg(MUTED),
            file_name(path).into(),
            " at offset ".fg(MUTED),
            offset.to_string().into(),
            ", ".fg(MUTED),
            size(item.as_ref().map_or(0, |item| item.bytes.len() as u64)).into(),
        ])],
        Ok(None) => vec!["only in memory".fg(MUTED).into()],
        Err(_) => Vec::new(),
    };
    lines.push(Line::default());
    let fit = Fit {
        width: usize::from(left.width),
        items: 1000,
        wrap: true,
    };
    describe(item, &fit, &mut lines);
    for line in &mut lines {
        // Without the indent that separates documents on a page.
        if let Some(first) = line.spans.first_mut()
            && first.content.starts_with("  ")
        {
            first.content = first.content[2..].to_owned().into();
        }
    }
    let mut bytes = vec![Line::raw("bytes").fg(HEADER).bold()];
    if let Ok(item) = item {
        bytes.extend(hex_dump(&item.bytes, 4096));
    }
    if !wide {
        lines.push(Line::default());
        lines.append(&mut bytes);
    }

    let height = usize::from(inner.height).max(1);
    let longest = lines.len().max(bytes.len());
    let scroll = d.detail.unwrap_or(0).min(longest.saturating_sub(height));
    d.detail = Some(scroll);
    let from = |lines: Vec<Line<'static>>| {
        let mut lines = lines;
        Paragraph::new(lines.split_off(scroll.min(lines.len())))
    };
    frame.render_widget(from(lines), left);
    if wide {
        frame.render_widget(from(bytes), right);
    }
}

/// The columns of a table: their names and where their values are in a row.
fn columns(ty: &Type) -> Vec<(String, Vec<usize>)> {
    fn add(ty: &Type, name: String, path: Vec<usize>, out: &mut Vec<(String, Vec<usize>)>) {
        match ty {
            Type::Struct(fields) if !fields.is_empty() => {
                for (i, (field, ty)) in fields.iter().enumerate() {
                    let name = match name.is_empty() {
                        true => field.clone(),
                        false => format!("{name}.{field}"),
                    };
                    add(ty, name, [&path[..], &[i]].concat(), out);
                }
            }
            Type::Option(inner) => add(inner, name, path, out),
            _ => out.push((name, path)),
        }
    }
    let mut out = Vec::new();
    add(ty, String::new(), Vec::new(), &mut out);
    out
}

static NULL: Value = Value::Null;

/// The value of a column in `row`. Null if a struct that has it is.
fn lookup<'a>(row: &'a Value, path: &[usize]) -> &'a Value {
    match (path.split_first(), row) {
        (None, _) => row,
        (Some((i, rest)), Value::Struct(fields)) => fields
            .get(*i)
            .map_or(&NULL, |(_, value)| lookup(value, rest)),
        _ => &NULL,
    }
}

/// A value in a cell of the grid.
fn cell(value: &Value) -> Line<'static> {
    match value {
        Value::Null => Line::raw("null").fg(MUTED).italic(),
        Value::String(text) => Line::raw(clip(&clean(text, COLUMN + 1), COLUMN)),
        Value::Int(_) | Value::F32(_) | Value::F64(_) => {
            Line::raw(inline(value, COLUMN)).right_aligned()
        }
        _ => Line::raw(clip(&inline(value, COLUMN + 1), COLUMN)),
    }
}

/// How documents fit on the screen: in `width` columns, showing `items` of each list, and
/// either cutting long text short or continuing it on the next lines.
struct Fit {
    width: usize,
    items: usize,
    wrap: bool,
}

/// Lines of `name: value`, with the fields of a struct and the items of a list under it.
fn document(fields: &[(String, Value)], indent: usize, fit: &Fit, out: &mut Vec<Line<'static>>) {
    for (name, value) in fields {
        let pad = Span::raw(" ".repeat(indent));
        let room = fit.width.saturating_sub(indent + name.chars().count() + 2);
        match value {
            Value::Struct(inner) if !inner.is_empty() => {
                out.push(Line::from(vec![pad, format!("{name}:").fg(HEADER)]));
                document(inner, indent + 2, fit, out);
            }
            Value::List(items) if inline(value, room + 1).chars().count() > room => {
                let count = format!(" {}", count(items.len())).fg(MUTED);
                out.push(Line::from(vec![pad, format!("{name}:").fg(HEADER), count]));
                list(items, indent + 2, fit, out);
            }
            _ => scalar(indent, Some(name), value, fit, out),
        }
    }
}

fn count(items: usize) -> String {
    match items {
        1 => "1 item".into(),
        _ => format!("{items} items"),
    }
}

/// Lines with a dash for each item, and the item next to it.
fn list(items: &[Value], indent: usize, fit: &Fit, out: &mut Vec<Line<'static>>) {
    let room = fit.width.saturating_sub(indent + 2);
    for item in items.iter().take(fit.items) {
        let start = out.len();
        match item {
            Value::Struct(fields) if !fields.is_empty() => document(fields, indent + 2, fit, out),
            Value::List(inner) if inline(item, room + 1).chars().count() > room => {
                let count = count(inner.len()).fg(MUTED);
                out.push(Line::from(vec![" ".repeat(indent + 2).into(), count]));
                list(inner, indent + 2, fit, out);
            }
            _ => scalar(indent + 2, None, item, fit, out),
        }
        // Every line starts with its indent, in which the dash goes.
        out[start].spans[0] = format!("{}- ", " ".repeat(indent)).fg(MUTED);
    }
    if items.len() > fit.items {
        let rest = format!("{}… {} more", " ".repeat(indent), items.len() - fit.items);
        out.push(Line::raw(rest).fg(MUTED));
    }
}

/// A line of `name: value`, or more if the value is long text and `fit` says to wrap.
fn scalar(
    indent: usize,
    name: Option<&str>,
    value: &Value,
    fit: &Fit,
    out: &mut Vec<Line<'static>>,
) {
    let mut line = vec![Span::raw(" ".repeat(indent))];
    let mut used = indent;
    if let Some(name) = name {
        line.push(format!("{name}: ").fg(HEADER));
        used += name.chars().count() + 2;
    }
    let room = fit.width.saturating_sub(used).max(1);
    let Value::String(text) = value else {
        line.push(styled(value));
        out.push(Line::from(line));
        return;
    };
    let limit = if fit.wrap { usize::MAX } else { room + 1 };
    let quoted: Vec<char> = format!("\"{}\"", clean(text, limit)).chars().collect();
    if quoted.len() <= room || !fit.wrap {
        line.push(clip(&quoted.iter().collect::<String>(), room).green());
        out.push(Line::from(line));
        return;
    }
    // What does not fit continues on lines of its own.
    line.push(quoted[..room].iter().collect::<String>().green());
    out.push(Line::from(line));
    let rest = &quoted[room..];
    let room = fit.width.saturating_sub(indent + 2).max(1);
    for part in rest.chunks(room) {
        let part = part.iter().collect::<String>().green();
        out.push(Line::from(vec![" ".repeat(indent + 2).into(), part]));
    }
}

/// A value on a line of a document, colored by its type.
fn styled(value: &Value) -> Span<'static> {
    let text = inline(value, 200);
    match value {
        Value::Null => text.fg(MUTED),
        Value::Bool(_) => text.yellow(),
        Value::Int(_) | Value::F32(_) | Value::F64(_) => text.fg(Color::Magenta),
        Value::String(_) => text.green(),
        Value::List(_) | Value::Struct(_) => text.into(),
    }
}

/// A value on one line, like `[1, "a"]` or `{ x: 1 }`, given up on after `limit` characters.
fn inline(value: &Value, limit: usize) -> String {
    struct Out {
        text: String,
        chars: usize,
        limit: usize,
    }
    impl Out {
        fn push(&mut self, text: &str) {
            if self.chars <= self.limit {
                self.text.push_str(text);
                self.chars += text.chars().count();
            }
        }
    }
    fn add(value: &Value, out: &mut Out) {
        if out.chars > out.limit {
            return;
        }
        match value {
            Value::Null => out.push("null"),
            Value::Bool(value) => out.push(&value.to_string()),
            Value::Int(value) => out.push(&value.to_string()),
            Value::F32(value) => out.push(&format!("{value:?}")),
            Value::F64(value) => out.push(&format!("{value:?}")),
            Value::String(text) => {
                out.push("\"");
                out.push(&clean(text, out.limit.saturating_sub(out.chars) + 1));
                out.push("\"");
            }
            Value::List(items) => {
                out.push("[");
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(", ");
                    }
                    add(item, out);
                }
                out.push("]");
            }
            Value::Struct(fields) if fields.is_empty() => out.push("{}"),
            Value::Struct(fields) => {
                out.push("{ ");
                for (i, (name, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(", ");
                    }
                    out.push(name);
                    out.push(": ");
                    add(value, out);
                }
                out.push(" }");
            }
        }
    }
    let mut out = Out {
        text: String::new(),
        chars: 0,
        limit,
    };
    add(value, &mut out);
    out.text
}

/// Up to `limit` characters of `text`, with control characters written out as escapes.
fn clean(text: &str, limit: usize) -> String {
    let chars = text.chars().take(limit);
    let escaped = chars.flat_map(|c| match c.is_control() {
        true => c.escape_default().collect::<Vec<_>>(),
        false => vec![c],
    });
    escaped.collect()
}

/// `text` in `width` characters, ending with … if some had to go.
fn clip(text: &str, width: usize) -> String {
    match text.chars().count() > width {
        true => text
            .chars()
            .take(width.saturating_sub(1))
            .chain(['…'])
            .collect(),
        false => text.to_owned(),
    }
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};
    use tempfile::TempDir;

    use super::*;

    #[grom::schema]
    #[derive(Clone)]
    struct Place {
        city: String,
        zip: Option<u32>,
    }

    #[grom::schema]
    #[derive(Clone)]
    struct Person {
        name: String,
        age: u8,
        home: Option<Place>,
        tags: Vec<String>,
        places: Vec<Place>,
    }

    fn person(i: usize) -> Person {
        let place = |city: &str| Place {
            city: city.into(),
            zip: i.is_multiple_of(2).then_some(10_000 + i as u32),
        };
        Person {
            name: format!("person {i}"),
            age: (i % 100) as u8,
            home: (!i.is_multiple_of(3)).then(|| place("Lima")),
            tags: (0..i % 3).map(|t| format!("tag {t}")).collect(),
            places: (0..i % 4).map(|_| place("Oslo")).collect(),
        }
    }

    /// A database with `people` rows, and with what `more` adds to it.
    fn database(people: usize, more: impl FnOnce(&mut Db)) -> (TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let db = Db::open(dir.path()).await.unwrap();
            db.register::<Person>().await.unwrap();
            let mut txn = db.begin();
            txn.insert((0..people).map(person)).unwrap();
            txn.put(b"settings", b"dark").unwrap();
            more(&mut txn);
            txn.commit().unwrap();
            db.flush().await.unwrap();
        });
        let database = open(dir.path()).unwrap();
        (dir, database)
    }

    fn screen(d: &mut Database, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, d)).unwrap();
        let buffer = terminal.backend().buffer();
        let lines = buffer.content.chunks(width.into());
        let lines = lines.map(|line| line.iter().map(|cell| cell.symbol()).collect());
        lines.collect()
    }

    #[track_caller]
    fn assert_shows(screen: &[String], text: &str) {
        let shows = screen.iter().any(|line| line.contains(text));
        assert!(shows, "no {text:?} in\n{}", screen.join("\n"));
    }

    fn press(d: &mut Database, keys: &[KeyCode]) {
        for code in keys {
            key(d, *code);
        }
    }

    #[test]
    fn shows_tables_page_by_page() {
        let (_dir, mut d) = database(120, |_| {});
        let first = screen(&mut d, 150, 30);
        for text in [
            " grom ",
            "1 files · 122 keys · 1 tables · read-only",
            "│ Person    120│",
            "│ all keys  122│",
            "rows 1–50 of 120 · page 1 of 3",
            "id  name       age  home.city  home.zip  tags                places",
            " 1  person 1     1  Lima       null      [\"tag 0\"]           [{ city: \"Oslo\", zip: null }]",
            " 2  person 2     2  Lima          10002  [\"tag 0\", \"tag 1\"]  [{ city: \"Oslo\", zip: 10002 }, { city: …",
            " 3  person 3     3  null       null      []",
            "{ name: String, age: u8, home: Option<{ city: String, zip: Option<u32> }>,",
        ] {
            assert_shows(&first, text);
        }

        press(&mut d, &[KeyCode::PageDown]);
        assert_shows(&screen(&mut d, 150, 30), "rows 51–100 of 120 · page 2 of 3");
        assert_eq!(d.selected, 0);
        // Up from the top of a page goes to the end of the one before.
        press(&mut d, &[KeyCode::Up]);
        assert_eq!((d.page, d.selected), (0, 49));
        press(&mut d, &[KeyCode::Down]);
        assert_eq!((d.page, d.selected), (1, 0));
        press(&mut d, &[KeyCode::End]);
        let last = screen(&mut d, 150, 30);
        assert_shows(&last, "rows 101–120 of 120 · page 3 of 3");
        assert_shows(&last, "119  person 119");
        press(&mut d, &[KeyCode::PageDown, KeyCode::End]);
        assert_eq!(d.page, 2, "stays on the last page");
        press(&mut d, &[KeyCode::Home]);
        assert_shows(&screen(&mut d, 150, 30), "page 1 of 3");
    }

    #[test]
    fn scrolls_through_the_columns() {
        let (_dir, mut d) = database(10, |_| {});
        let narrow = screen(&mut d, 70, 20);
        assert_shows(&narrow, "id  name      age  home.city  home.zip");
        assert_shows(&narrow, "columns 1–");
        press(&mut d, &[KeyCode::Right, KeyCode::Right]);
        let scrolled = screen(&mut d, 70, 20);
        assert_shows(&scrolled, "id  home.city  home.zip");
        assert_shows(&scrolled, "columns 3–");
        for _ in 0..10 {
            press(&mut d, &[KeyCode::Right]);
        }
        assert_shows(&screen(&mut d, 70, 20), "id  places ");
    }

    #[test]
    fn shows_rows_as_documents_and_with_their_bytes() {
        let (_dir, mut d) = database(10, |_| {});
        press(&mut d, &[KeyCode::Char('v'), KeyCode::Down, KeyCode::Down]);
        let documents = screen(&mut d, 80, 40);
        for text in [
            "─ 2 ─────",
            "  name: \"person 2\"",
            "  home:",
            "    city: \"Lima\"",
            "    zip: 10002",
            "  tags: [\"tag 0\", \"tag 1\"]",
            "  places: 2 items",
            "    - city: \"Oslo\"",
            "      zip: 10002",
            "v grid",
        ] {
            assert_shows(&documents, text);
        }

        press(&mut d, &[KeyCode::Enter]);
        let detail = screen(&mut d, 80, 40);
        for text in [
            "Person · row 2",
            "stored in 00000000.grom at offset ",
            "name: \"person 2\"",
            "bytes",
            "00000030  70 65 72 73 6f 6e 20 32  02 00 00 00 01 00 00 00  person 2········",
            "← → row",
        ] {
            assert_shows(&detail, text);
        }
        let (path, offset, len, key) = location(&d).unwrap();
        assert_eq!(path, files(&d)[0]);
        assert!(key.is_empty());
        let contents = std::fs::read(&path).unwrap();
        let Ok(item) = &d.items[d.selected] else {
            panic!()
        };
        let at = offset as usize;
        assert_eq!(len as usize, item.bytes.len());
        assert_eq!(&contents[at..at + item.bytes.len()], item.bytes);

        press(&mut d, &[KeyCode::Right]);
        assert_shows(&screen(&mut d, 80, 40), "Person · row 3");
        // Wide enough for the bytes to go next to the row.
        let wide = screen(&mut d, 180, 40);
        let next_to =
            |line: &String| line.contains("name: \"person 3\"") && line.contains("   00000010  ");
        assert!(wide.iter().any(next_to), "{}", wide.join("\n"));
        press(&mut d, &[KeyCode::Esc]);
        assert_eq!(d.detail, None);
    }

    #[test]
    fn long_text_continues_in_the_detail() {
        let long = format!("{}end", "word ".repeat(100));
        let row = Value::Struct(vec![("text".into(), Value::String(long.clone()))]);
        let fit = Fit {
            width: 40,
            items: 10,
            wrap: true,
        };
        let mut lines = Vec::new();
        let Value::Struct(fields) = &row else {
            unreachable!()
        };
        document(fields, 0, &fit, &mut lines);
        let text: String = lines.iter().map(|line| line.to_string()).collect();
        assert_eq!(
            text.replace("  ", "").replace("text: ", ""),
            format!("\"{long}\"")
        );
        assert!(lines.iter().all(|line| line.width() <= 40));

        let mut short = Vec::new();
        document(fields, 0, &Fit { wrap: false, ..fit }, &mut short);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].width(), 40);
        assert!(short[0].to_string().ends_with('…'), "{}", short[0]);

        let list = Value::List((0..30).map(Value::Int).collect());
        let mut lines = Vec::new();
        document(
            &[("n".into(), list)],
            0,
            &Fit { wrap: false, ..fit },
            &mut lines,
        );
        assert_eq!(lines[0].to_string(), "n: 30 items");
        assert_eq!(lines[1].to_string(), "  - 0");
        assert_eq!(lines.last().unwrap().to_string(), "  … 20 more");
    }

    #[test]
    fn lists_every_key() {
        let (_dir, mut d) = database(3, |_| {});
        press(&mut d, &[KeyCode::Tab, KeyCode::Down]);
        assert!(d.sidebar);
        press(&mut d, &[KeyCode::Enter, KeyCode::End]);
        let keys = screen(&mut d, 120, 30);
        assert_shows(&keys, "keys 1–5 of 5 · page 1 of 1");
        assert_shows(&keys, "grom/rows/Person/0000000000000000");
        let settings = |line: &String| {
            ["5  settings ", " 4  dark ", "00000000.grom"]
                .iter()
                .all(|text| line.contains(text))
        };
        assert!(keys.iter().any(settings), "{}", keys.join("\n"));
        press(&mut d, &[KeyCode::Char('G'), KeyCode::Up]);
        press(
            &mut d,
            &[KeyCode::Down, KeyCode::Down, KeyCode::Down, KeyCode::Down],
        );
        assert_eq!(location(&d).unwrap().3, b"settings");
        press(&mut d, &[KeyCode::Enter]);
        assert_shows(&screen(&mut d, 120, 30), "key: settings");
    }

    #[test]
    fn rows_that_cannot_be_read_do_not_hide_the_others() {
        let (_dir, mut d) = database(2, |txn| {
            txn.put(b"grom/schema/Odd/", b"{ a: u128 }").unwrap();
            txn.put(b"grom/rows/Odd/\0\0\0\0\0\0\0\x09", b"\x01\x02")
                .unwrap();
            txn.put(b"grom/schema/Short/", b"{ a: u64 }").unwrap();
            txn.put(b"grom/rows/Short/\0\0\0\0\0\0\0\x0a", b"abc")
                .unwrap();
        });
        // The tables come by name: Odd, Person, Short.
        let odd = screen(&mut d, 100, 20);
        assert_shows(&odd, "id  bytes");
        assert_shows(&odd, " 9  0102");
        press(&mut d, &[KeyCode::Char('v')]);
        assert_shows(
            &screen(&mut d, 100, 20),
            "this version cannot read the table's description",
        );
        press(&mut d, &[KeyCode::Char('v'), KeyCode::Tab, KeyCode::Down]);
        press(&mut d, &[KeyCode::Down, KeyCode::Tab]);
        let short = screen(&mut d, 100, 20);
        assert_shows(
            &short,
            "10  the row does not match the description of its table",
        );
    }

    #[test]
    fn an_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = open(dir.path()).unwrap();
        let empty = screen(&mut d, 80, 20);
        assert_shows(&empty, "no tables");
        assert_shows(&empty, "The database has no keys.");
        assert_shows(&empty, "0 files · 0 keys · 0 tables");
        assert!(location(&d).is_none());
        press(
            &mut d,
            &[
                KeyCode::Enter,
                KeyCode::Down,
                KeyCode::PageDown,
                KeyCode::End,
            ],
        );
        screen(&mut d, 80, 20);
        assert!(open(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn any_size_can_be_drawn() {
        let (_dir, mut d) = database(60, |_| {});
        let modes: [&[KeyCode]; 5] = [
            &[],
            &[KeyCode::Char('v')],
            &[KeyCode::Enter],
            &[KeyCode::Esc, KeyCode::Tab, KeyCode::Down, KeyCode::Tab],
            &[KeyCode::Enter],
        ];
        for keys in modes {
            press(&mut d, keys);
            for (width, height) in (1..100)
                .step_by(3)
                .flat_map(|w| [1, 2, 5, 9, 30].map(|h| (w, h)))
            {
                screen(&mut d, width, height);
            }
        }
    }
}
