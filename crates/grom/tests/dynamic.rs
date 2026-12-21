//! Reading a database without its structs, as `grom-inspect` does.

use grom::{Db, Error, Type, Value, decode};
use tempfile::tempdir;

#[grom::schema]
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub flag: bool,
    pub x: i16,
}

#[grom::schema]
#[derive(Clone, Debug, PartialEq)]
pub struct Every {
    pub yes: bool,
    pub big: u64,
    pub small: u8,
    pub negative: i8,
    pub short: i16,
    pub word: u16,
    pub int: i32,
    pub unsigned: u32,
    pub long: i64,
    pub half: f32,
    pub full: f64,
    pub inline: String,
    pub text: String,
    pub maybe: Option<u64>,
    pub nothing: Option<u64>,
    pub point: Option<Point>,
    pub no_point: Option<Point>,
    pub numbers: Vec<u16>,
    pub words: Vec<String>,
    pub points: Vec<Point>,
    pub nested: Vec<Vec<i64>>,
    pub empty: Vec<u64>,
    pub maybe_list: Option<Vec<u8>>,
}

fn every(i: u64) -> Every {
    Every {
        yes: i.is_multiple_of(2),
        big: u64::MAX - i,
        small: 200,
        negative: -100,
        short: -30_000,
        word: 60_000,
        int: -2_000_000_000,
        unsigned: 4_000_000_000,
        long: i64::MIN + 1,
        half: -1.5,
        full: 1e300,
        inline: "short".into(),
        text: format!("a text that is too long to be stored inline, number {i}"),
        maybe: Some(7),
        nothing: None,
        point: Some(Point { flag: true, x: -5 }),
        no_point: None,
        numbers: vec![1, 2, 3],
        words: vec!["one".into(), "a longer word than eight bytes".into()],
        points: vec![Point { flag: false, x: 1 }, Point { flag: true, x: 2 }],
        nested: vec![vec![], vec![-1, 1]],
        empty: Vec::new(),
        maybe_list: Some(vec![9]),
    }
}

fn expected(i: u64) -> Value {
    let int = |n: i128| Value::Int(n);
    let point = |flag, x| {
        Value::Struct(vec![
            ("flag".into(), Value::Bool(flag)),
            ("x".into(), int(x)),
        ])
    };
    let fields = [
        ("yes", Value::Bool(i.is_multiple_of(2))),
        ("big", int((u64::MAX - i).into())),
        ("small", int(200)),
        ("negative", int(-100)),
        ("short", int(-30_000)),
        ("word", int(60_000)),
        ("int", int(-2_000_000_000)),
        ("unsigned", int(4_000_000_000)),
        ("long", int((i64::MIN + 1).into())),
        ("half", Value::F32(-1.5)),
        ("full", Value::F64(1e300)),
        ("inline", Value::String("short".into())),
        (
            "text",
            Value::String(format!(
                "a text that is too long to be stored inline, number {i}"
            )),
        ),
        ("maybe", int(7)),
        ("nothing", Value::Null),
        ("point", point(true, -5)),
        ("no_point", Value::Null),
        ("numbers", Value::List(vec![int(1), int(2), int(3)])),
        (
            "words",
            Value::List(vec![
                Value::String("one".into()),
                Value::String("a longer word than eight bytes".into()),
            ]),
        ),
        ("points", Value::List(vec![point(false, 1), point(true, 2)])),
        (
            "nested",
            Value::List(vec![
                Value::List(vec![]),
                Value::List(vec![int(-1), int(1)]),
            ]),
        ),
        ("empty", Value::List(vec![])),
        ("maybe_list", Value::List(vec![int(9)])),
    ];
    Value::Struct(fields.map(|(name, value)| (name.into(), value)).into())
}

#[tokio::test]
async fn decodes_every_type_without_the_struct() {
    let dir = tempdir().unwrap();
    let db = Db::open(dir.path()).await.unwrap();
    db.register::<Every>().await.unwrap();
    db.register::<Point>().await.unwrap();
    let mut txn = db.begin();
    txn.insert((0..5).map(every)).unwrap();
    txn.insert([Point { flag: true, x: 3 }]).unwrap();
    txn.commit().unwrap();

    let tables = db.tables().await.unwrap();
    let names: Vec<_> = tables.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["Every", "Point"]);
    let ty = Type::parse(&tables[0].1).unwrap();

    // Before they are flushed, rows are only in memory.
    let (total, rows) = db.rows("Every", 1..3).await.unwrap();
    assert_eq!(total, 5);
    assert_eq!(rows.len(), 2);
    for (i, (id, bytes, location)) in rows.into_iter().enumerate() {
        assert_eq!(id, i as u64 + 1);
        assert_eq!(location, None);
        assert_eq!(decode(&ty, &bytes).unwrap(), expected(i as u64 + 1));
    }

    db.flush().await.unwrap();
    drop(db);
    let db = Db::open_read_only(dir.path()).await.unwrap();
    let (total, rows) = db.rows("Every", 4..100).await.unwrap();
    assert_eq!(total, 5);
    let (id, bytes, location) = &rows[0];
    assert_eq!(decode(&ty, bytes).unwrap(), expected(4));
    let (file, offset) = location.clone().unwrap();
    assert_eq!(file, db.files()[0]);
    let contents = std::fs::read(&file).unwrap();
    let offset = offset as usize;
    assert_eq!(&contents[offset..offset + bytes.len()], bytes);
    assert_eq!(*id, 4);

    // A part past the end is empty, and a table that does not exist has no rows.
    assert_eq!(db.rows("Every", 10..20).await.unwrap(), (5, vec![]));
    assert_eq!(db.rows("Nothing", 0..20).await.unwrap(), (0, vec![]));
    let (_, points) = db.rows("Point", 0..1).await.unwrap();
    let point = Type::parse(&tables[1].1).unwrap();
    let value = decode(&point, &points[0].1).unwrap();
    let Value::Struct(fields) = value else {
        panic!("{value:?}")
    };
    assert_eq!(fields[1], ("x".into(), Value::Int(3)));
}

#[test]
fn reads_descriptions() {
    let ty = Type::parse("{ a: Option<Vec<{ b: u8 }>>, c: f64 }").unwrap();
    let inner = Type::Struct(vec![(
        "b".into(),
        Type::Int {
            signed: false,
            bits: 8,
        },
    )]);
    let a = Type::Option(Box::new(Type::List(Box::new(inner))));
    assert_eq!(
        ty,
        Type::Struct(vec![("a".into(), a), ("c".into(), Type::F64)])
    );
    for text in [
        "",
        "u128",
        "{ a: u8",
        "{ a: u8 } ",
        "Option<u8",
        "Vec<>",
        "{ a u8 }",
        &"Vec<".repeat(1000),
    ] {
        assert_eq!(Type::parse(text), None, "{text}");
    }
}

#[test]
fn damaged_rows_are_errors() {
    let ty = Type::parse(&<Every as grom::Column>::describe()).unwrap();
    let row = rkyv::to_bytes::<rkyv::rancor::Error>(&every(1)).unwrap();
    assert_eq!(decode(&ty, &row).unwrap(), expected(1));
    assert!(decode(&ty, &row[1..]).is_err());
    assert!(matches!(decode(&ty, &[]), Err(Error::Mismatch)));
    // Every change of a byte either still decodes or is an error, and never panics.
    for i in 0..row.len() {
        for flip in [1, 0x80, 0xff] {
            let mut damaged = row.to_vec();
            damaged[i] ^= flip;
            let _ = decode(&ty, &damaged);
        }
    }
    // A list that claims to be huge.
    let ty = Type::parse("{ a: Vec<bool> }").unwrap();
    let mut row = [0u8; 8];
    row[4..].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(decode(&ty, &row), Err(Error::Mismatch)));
}

#[tokio::test]
async fn read_only_leaves_the_directory_alone() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(Db::open_read_only(&missing).await.is_err());
    assert!(!missing.exists());

    let db = Db::open(dir.path()).await.unwrap();
    let mut txn = db.begin();
    txn.put(b"plain", b"value").unwrap();
    txn.commit().unwrap();
    db.flush().await.unwrap();
    let mut txn = db.begin();
    txn.put(b"plain", b"newer").unwrap();
    txn.commit().unwrap();
    db.compact().await.unwrap();

    // While `db` has it open, and without what is not flushed yet.
    let mut txn = db.begin();
    txn.put(b"later", b"x").unwrap();
    txn.commit().unwrap();
    let viewer = Db::open_read_only(dir.path()).await.unwrap();
    assert_eq!(viewer.files().len(), 1);
    let (total, entries) = viewer.entries(0..10).await.unwrap();
    assert_eq!(total, 1);
    assert_eq!(&entries[0].0, b"plain");
    assert_eq!(&entries[0].1, b"newer");
    let mut txn = viewer.begin();
    txn.put(b"other", b"y").unwrap();
    txn.commit().unwrap();
    assert!(matches!(viewer.flush().await, Err(Error::ReadOnly)));
    assert!(matches!(viewer.compact().await, Err(Error::ReadOnly)));
    drop(db);

    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["00000001.grom", "LOCK"]);
}
