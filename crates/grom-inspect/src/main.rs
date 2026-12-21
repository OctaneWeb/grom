//! Shows what is in a grom database, or in some of its files, without changing anything.
//!
//! Run with `cargo run -p grom-inspect -- DIRECTORY` for the tables of a database, or with
//! `FILE...` for files. Reading is up to [`grom`] and [`grom_format`]; this only puts the result
//! on the screen.

mod database;
mod files;

use std::{
    env,
    ffi::OsString,
    fs::File,
    io::{self, BufReader, IsTerminal},
    path::{Path, PathBuf},
    process::ExitCode,
};

use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, KeyCode, KeyModifiers},
};

use crate::{database::Database, files::OpenFile};

const USAGE: &str = "Usage: grom-inspect DIRECTORY
       grom-inspect FILE...

Shows the tables of the database in DIRECTORY, page by page, with each row's bytes and the file
they are in. Or shows the header and the values of grom's files, entry by entry.
Never changes anything.";

/// What is open, and what is on the screen.
struct App {
    database: Option<Database>,
    /// The files, by path, and which one is on the screen if `showing_files`.
    files: Vec<(PathBuf, OpenFile)>,
    file: usize,
    showing_files: bool,
}

fn main() -> ExitCode {
    let paths: Vec<_> = env::args_os().skip(1).collect();
    if paths.is_empty() || paths.iter().any(|path| path == "--help" || path == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(paths) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("grom-inspect: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(paths: Vec<OsString>) -> Result<(), String> {
    let mut app = match &paths[..] {
        [dir] if Path::new(dir).is_dir() => {
            let name = dir.display();
            let database = database::open(Path::new(dir)).map_err(|error| {
                format!("{name}: {error}\nTo see its files one by one: grom-inspect {name}/*.grom")
            })?;
            App {
                database: Some(database),
                files: Vec::new(),
                file: 0,
                showing_files: false,
            }
        }
        _ => App {
            database: None,
            files: open_files(paths.into_iter().map(PathBuf::from))?,
            file: 0,
            showing_files: true,
        },
    };
    if !io::stdout().is_terminal() {
        return Err("the output is not a terminal".into());
    }

    let result = ratatui::try_init().and_then(|mut terminal| show(&mut terminal, &mut app));
    ratatui::restore();
    result.map_err(|error| error.to_string())
}

fn open_files(paths: impl Iterator<Item = PathBuf>) -> Result<Vec<(PathBuf, OpenFile)>, String> {
    let open = |path: PathBuf| {
        let name = path.display().to_string();
        let file = File::open(&path).map_err(|error| format!("{name}: {error}"))?;
        let file = files::open(name.clone(), BufReader::new(file));
        Ok((path, file.map_err(|error| format!("{name}: {error}"))?))
    };
    paths.map(open).collect()
}

/// Draws what is open and reacts to keys until the user quits.
fn show(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    loop {
        terminal.draw(|frame| match &mut app.database {
            Some(database) if !app.showing_files => database::draw(frame, database),
            _ => {
                let count = app.files.len();
                let back = app.database.is_some();
                let file = &mut app.files[app.file].1;
                files::draw(frame, file, app.file + 1, count, back);
            }
        })?;

        let Some(key) = event::read()?.as_key_press_event() else {
            continue;
        };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('q') || control && key.code == KeyCode::Char('c') {
            return Ok(());
        }
        match &mut app.database {
            Some(database) if !app.showing_files => match key.code {
                KeyCode::Char('f') => show_files(app),
                code => database::key(database, code),
            },
            _ => match key.code {
                KeyCode::Esc | KeyCode::Char('f') if app.database.is_some() => {
                    app.showing_files = false;
                }
                KeyCode::Esc => return Ok(()),
                KeyCode::Left | KeyCode::Char('h') => app.file = app.file.saturating_sub(1),
                KeyCode::Right | KeyCode::Char('l') => {
                    app.file = (app.file + 1).min(app.files.len() - 1);
                }
                code => files::select(&mut app.files[app.file].1, code),
            },
        }
    }
}

/// Shows the files of the database, at the selected value if it is in one.
fn show_files(app: &mut App) {
    let Some(database) = &mut app.database else {
        return;
    };
    if app.files.is_empty() {
        match open_files(database::files(database).into_iter()) {
            Ok(files) => app.files = files,
            Err(error) => {
                database.notice = Some(error);
                return;
            }
        }
    }
    if app.files.is_empty() {
        database.notice = Some("The database has no files yet.".into());
        return;
    }
    if let Some((path, offset, len, key)) = database::location(database)
        && let Some(i) = app.files.iter().position(|(file, _)| *file == path)
    {
        app.file = i;
        files::select_value(&mut app.files[i].1, offset, len, &key);
    }
    app.showing_files = true;
}
