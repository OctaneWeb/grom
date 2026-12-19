use grom_schema::{Catalog, Error, Scalar, Schema, schema};
use rkyv::rancor;

#[schema(crate = grom_schema)]
#[derive(Clone, Debug, PartialEq)]
struct Geo {
    lat: f32,
    lon: f64,
}

#[schema(crate = grom_schema)]
#[derive(Clone, Debug, PartialEq)]
struct Place {
    name: String,
    geo: Option<Geo>,
}

#[schema(crate = grom_schema)]
#[derive(Clone, Debug, PartialEq)]
struct Visit {
    id: u64,
    tiny: i8,
    r#type: String,
    done: bool,
    place: Place,
    earlier: Vec<Place>,
    note: Option<String>,
}

fn visit() -> Visit {
    let place = Place {
        name: "a place with a name too long to inline".into(),
        geo: Some(Geo {
            lat: 0.1,
            lon: -0.0,
        }),
    };
    Visit {
        id: u64::MAX,
        tiny: -5,
        r#type: "work".into(),
        done: true,
        earlier: vec![place.clone(), place.clone()],
        place,
        note: None,
    }
}

/// Reads `path` from an archived `visit`.
fn read(visit: &Visit, path: &str) -> Scalar<'static> {
    let bytes = rkyv::to_bytes::<rancor::Error>(visit).unwrap();
    let row = rkyv::access::<ArchivedVisit, rancor::Error>(&bytes).unwrap();
    match Visit::path(path).unwrap().read(row) {
        Scalar::String(text) => Scalar::from(&*text),
        Scalar::Null => Scalar::Null,
        Scalar::Bool(value) => Scalar::Bool(value),
        Scalar::Int(value) => Scalar::Int(value),
        Scalar::Float(value) => Scalar::Float(value),
    }
}

#[test]
fn describes_nested_structs() {
    assert_eq!(Visit::SCHEMA.name, "Visit");
    let place = "{ name: String, geo: Option<{ lat: f32, lon: f64 }> }";
    assert_eq!(
        Visit::SCHEMA.to_string(),
        format!(
            "{{ id: u64, tiny: i8, type: String, done: bool, place: {place}, \
             earlier: Vec<{place}>, note: Option<String> }}"
        )
    );
}

#[test]
fn reads_columns_by_path() {
    let mut visit = visit();
    assert_eq!(read(&visit, "id"), u64::MAX.into());
    assert_eq!(read(&visit, "tiny"), (-5).into());
    assert_eq!(read(&visit, "type"), "work".into());
    assert_eq!(read(&visit, "done"), true.into());
    assert_eq!(read(&visit, "place.name"), visit.place.name.as_str().into());
    assert_eq!(read(&visit, "place.geo.lat"), 0.1f32.into());
    assert_eq!(read(&visit, "place.geo.lon"), 0.0.into());
    assert_eq!(read(&visit, "note"), Scalar::Null);
    visit.note = Some("hi".into());
    visit.place.geo = None;
    assert_eq!(read(&visit, "note"), "hi".into());
    assert_eq!(read(&visit, "place.geo.lat"), Scalar::Null);
}

#[test]
fn rejects_paths_that_are_not_scalar_columns() {
    for path in [
        "",
        "nope",
        "place.nope",
        "id.x",
        "place..name",
        "earlier.name",
        "note.x",
    ] {
        let expected = Error::UnknownColumn {
            table: "Visit",
            column: path.into(),
        };
        assert_eq!(Visit::path(path).unwrap_err(), expected);
    }
    for path in ["place", "place.geo", "earlier"] {
        let error = Visit::path(path).unwrap_err();
        assert!(
            matches!(error, Error::NotComparable { .. }),
            "{path}: {error}"
        );
    }
}

#[test]
fn literals_are_checked_and_converted() {
    let check = |path: &str, value: Scalar<'static>| Visit::path(path).unwrap().check(value);
    assert_eq!(check("id", 3.into()), Ok(3.into()));
    assert_eq!(check("note", "x".into()), Ok("x".into()));
    assert_eq!(check("id", Scalar::Null), Ok(Scalar::Null));
    assert_eq!(check("place.geo.lon", 3.into()), Ok(3.0.into()));
    assert_eq!(check("place.geo.lat", 0.1f64.into()), Ok(0.1f32.into()));

    let error = check("place.name", 3.into()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "column `place.name` is a String, so it cannot be compared to 3"
    );
    assert!(check("id", 1.5.into()).is_err());
    assert!(check("id", "1".into()).is_err());
    assert!(check("done", 1.into()).is_err());
}

#[test]
fn scalars_have_a_total_order() {
    let sorted: Vec<Scalar> = vec![Scalar::Null, f64::MIN.into(), 1.5.into(), f64::NAN.into()];
    assert!(sorted.is_sorted_by(|a, b| a < b));
    assert_eq!(Scalar::from(-0.0), Scalar::from(0.0));
    assert_eq!(Scalar::from(f64::NAN), Scalar::from(f64::NAN));
}

#[test]
fn a_catalog_allows_one_struct_per_name() {
    mod other {
        #[grom_schema::schema(crate = grom_schema)]
        pub struct Geo {
            pub lat: f32,
            pub lon: f64,
        }
    }
    let mut catalog = Catalog::default();
    assert_eq!(catalog.require::<Geo>(), Err(Error::NotRegistered("Geo")));
    catalog.register::<Geo>().unwrap();
    catalog.register::<Geo>().unwrap();
    catalog.require::<Geo>().unwrap();
    assert_eq!(
        catalog.register::<other::Geo>(),
        Err(Error::NameTaken("Geo"))
    );
    assert_eq!(
        catalog.require::<other::Geo>(),
        Err(Error::NotRegistered("Geo"))
    );
    assert_eq!(catalog.tables().count(), 1);
}
