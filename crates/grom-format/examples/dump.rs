//! Lists what is in a file. Run with `cargo run -p grom-format --example dump -- FILE...`.

use std::{env, fs::File, io};

fn main() -> io::Result<()> {
    for path in env::args_os().skip(1) {
        let mut file = File::open(&path)?;
        let header = grom_format::read_header(&mut file)?;
        let kind = if header.complete {
            "complete"
        } else {
            "changes"
        };
        println!("{} ({kind})", path.display());
        for (key, slot) in header.entries {
            match slot {
                Some(slot) => {
                    let value = grom_format::read_value(&mut file, slot)?;
                    println!("  {} = {}", key.escape_ascii(), value.escape_ascii());
                }
                None => println!("  {} was removed", key.escape_ascii()),
            }
        }
    }
    Ok(())
}
