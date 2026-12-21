//! What `#[grom::schema]` generates.

use grom::{Column, Scalar, Schema, columns};
use rkyv::rancor;

#[grom::schema]
struct Geo {
    lat: f32,
    lon: f64,
}

#[grom::schema]
struct Place {
    name: String,
    geo: Option<Geo>,
}

#[grom::schema(index(note, place.geo.lon, r#type))]
struct Visit {
    id: u64,
    tiny: i8,
    r#type: String,
    done: bool,
    place: Place,
    earlier: Vec<Place>,
    note: Option<String>,
}

#[test]
fn describes_nested_structs() {
    assert_eq!(Visit::NAME, "Visit");
    let place = "{ name: String, geo: Option<{ lat: f32, lon: f64 }> }";
    assert_eq!(
        Visit::describe(),
        format!(
            "{{ id: u64, tiny: i8, type: String, done: bool, place: {place}, \
             earlier: Vec<{place}>, note: Option<String> }}"
        )
    );
}

#[test]
fn columns_are_numbered_in_order_without_lists() {
    let visit = columns::<Visit>();
    let numbers = [
        visit.id.number(),
        visit.tiny.number(),
        visit.r#type.number(),
        visit.done.number(),
        visit.place.name.number(),
        visit.place.geo.lat.number(),
        visit.place.geo.lon.number(),
        visit.note.number(),
    ];
    assert_eq!(numbers, [0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(Visit::WIDTH, 8);
    assert_eq!(Visit::indexes(), [7, 6, 2]);
    assert!(Place::indexes().is_empty());
}

fn encode<V: Scalar>(value: V::Literal<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    V::encode_literal(value, &mut out);
    out
}

#[test]
fn stored_columns_are_encoded_like_literals() {
    let encoded = |visit: &Visit| {
        let bytes = rkyv::to_bytes::<rancor::Error>(visit).unwrap();
        let row = rkyv::access::<ArchivedVisit, rancor::Error>(&bytes).unwrap();
        let encode = |column| {
            let mut out = Vec::new();
            Visit::encode(row, column, &mut out);
            out
        };
        (0..Visit::WIDTH).map(encode).collect::<Vec<_>>()
    };
    let name = "a place with a name too long to inline";
    let place = |geo| Place {
        name: name.into(),
        geo,
    };
    let mut visit = Visit {
        id: u64::MAX,
        tiny: -5,
        r#type: "work".into(),
        done: true,
        earlier: vec![place(None)],
        place: place(Some(Geo {
            lat: 0.1,
            lon: -0.0,
        })),
        note: None,
    };
    let null = vec![0];
    let mut expected = [
        encode::<u64>(u64::MAX),
        encode::<i8>(-5),
        encode::<String>("work"),
        encode::<bool>(true),
        encode::<String>(name),
        encode::<f32>(0.1),
        encode::<f64>(0.0),
        null.clone(),
    ];
    assert_eq!(encoded(&visit), expected);
    visit.place.geo = None;
    visit.note = Some("hi".into());
    expected[5] = null.clone();
    expected[6] = null;
    expected[7] = encode::<String>("hi");
    assert_eq!(encoded(&visit), expected);
}

/// Checks that encoding the values, given in ascending order, keeps that order.
fn check_order<V: Scalar>(values: Vec<V::Literal<'_>>) {
    let encoded: Vec<_> = values.into_iter().map(encode::<V>).collect();
    assert!(encoded.is_sorted_by(|a, b| a < b), "{encoded:?}");
    for (i, a) in encoded.iter().enumerate() {
        assert!(a > &vec![0], "nulls come first");
        let mut others = encoded[i + 1..].iter();
        assert!(others.all(|b| !b.starts_with(a)), "{a:?} starts another");
    }
}

#[test]
fn encodings_sort_like_the_values() {
    check_order::<bool>(vec![false, true]);
    check_order::<u8>((0..=255).collect());
    check_order::<i8>((-128..=127).collect());
    check_order::<i64>(vec![i64::MIN, -256, -1, 0, 255, 256, i64::MAX]);
    check_order::<u64>(vec![0, 255, 256, u64::MAX]);
    macro_rules! floats {
        ($($ty:ident)+) => {$(
            let (max, min) = ($ty::INFINITY, $ty::MIN_POSITIVE);
            check_order::<$ty>(vec![-max, -1.5, -1.0, -min, 0.0, min, 1.0, 1.5, max, $ty::NAN]);
            assert_eq!(encode::<$ty>(-0.0), encode::<$ty>(0.0));
        )+};
    }
    floats! { f32 f64 }
    check_order::<String>(vec![
        "",
        "\0",
        "\0\0",
        "\0\u{1}",
        "\u{1}",
        "a",
        "a\0",
        "a\0b",
        "a\u{1}",
        "ab",
        "b",
        "é",
        "\u{10ffff}",
    ]);
}
