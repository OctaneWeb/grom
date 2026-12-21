use std::io::{Cursor, ErrorKind, Write};

use grom_format::{measure, read_header, read_value, write_header};

/// The bytes of a file with these entries.
fn file(complete: bool, entries: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
    let mut file = Vec::new();
    let sizes = entries
        .iter()
        .map(|(key, value)| (key.as_bytes().to_vec(), value.map(measure)));
    write_header(&mut file, complete, sizes).unwrap();
    for value in entries.iter().filter_map(|(_, value)| *value) {
        file.write_all(value).unwrap();
    }
    file
}

#[test]
fn reads_back_what_was_written() {
    let big = vec![7; 5_000_000];
    let entries = [
        ("b", Some(&b"not sorted"[..])),
        ("a", Some(&big)),
        ("removed", None),
        ("empty", Some(b"")),
        ("c", Some(b"last")),
    ];
    for complete in [true, false] {
        let mut file = Cursor::new(file(complete, &entries));
        let header = read_header(&mut file).unwrap();
        assert_eq!(header.complete, complete);
        assert_eq!(header.entries.len(), entries.len());
        // Backwards, so that reading does not depend on the order.
        for ((key, slot), (expected_key, expected)) in header.entries.iter().zip(&entries).rev() {
            assert_eq!(key, expected_key.as_bytes());
            let value = slot.map(|slot| read_value(&mut file, slot).unwrap());
            assert_eq!(value.as_deref(), *expected);
        }
    }
    let nothing = read_header(&mut Cursor::new(file(true, &[]))).unwrap();
    assert!(nothing.entries.is_empty());
}

#[test]
fn any_flipped_bit_or_missing_byte_is_detected() {
    let good = file(
        false,
        &[("a", Some(b"first")), ("b", None), ("c", Some(b"second"))],
    );
    let read_all = |bytes: &[u8]| {
        let mut file = Cursor::new(bytes);
        let header = read_header(&mut file)?;
        let mut slots = header.entries.iter().filter_map(|(_, slot)| *slot);
        slots.try_for_each(|slot| read_value(&mut file, slot).map(drop))
    };
    read_all(&good).unwrap();

    for at in 0..good.len() {
        for bit in 0..8 {
            let mut bad = good.clone();
            bad[at] ^= 1 << bit;
            let error = read_all(&bad).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "bit {bit} of {at}");
        }
        let error = read_all(&good[..at]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData, "{at} bytes");
    }
    let mut longer = good.clone();
    longer.push(0);
    assert!(read_all(&longer).is_err());
}
