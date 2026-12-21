use grom::{Db, Error, Expr, all, columns};
use tempfile::{TempDir, tempdir};

#[grom::schema]
#[derive(Clone, Debug, PartialEq)]
pub struct Money {
    pub currency: String,
    pub cents: i64,
}

#[grom::schema]
#[derive(Clone, Debug, PartialEq)]
pub struct Address {
    pub street: String,
    pub country: String,
}

#[grom::schema]
#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub id: i64,
    pub user_id: i64,
    // "pending" | "paid" | "shipped" | "cancelled"
    pub status: String,
    pub total: Money,
    // Unix milliseconds
    pub created_at: i64,
    pub shipping: Address,
}

#[grom::schema]
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub age: u32,
    pub nickname: Option<String>,
}

#[grom::schema]
#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub name: String,
    pub address: Address,
    pub profile: Profile,
}

fn address(country: &str) -> Address {
    Address {
        street: "1 A Street".into(),
        country: country.into(),
    }
}

fn user(name: &str, country: &str, age: u32, nickname: Option<&str>) -> User {
    User {
        name: name.into(),
        address: address(country),
        profile: Profile {
            age,
            nickname: nickname.map(Into::into),
        },
    }
}

fn order(id: i64) -> Order {
    Order {
        id,
        user_id: id % 3,
        status: ["pending", "paid", "shipped", "cancelled"][id as usize % 4].into(),
        total: Money {
            currency: "USD".into(),
            cents: id * 100,
        },
        created_at: 1_700_000_000_000 + id,
        shipping: address("US"),
    }
}

async fn open() -> (TempDir, Db) {
    let dir = tempdir().unwrap();
    let db = Db::open(dir.path()).await.unwrap();
    db.register::<User>().await.unwrap();
    db.register::<Order>().await.unwrap();
    (dir, db)
}

async fn with_users() -> (TempDir, Db) {
    let (dir, db) = open().await;
    let mut txn = db.begin();
    let users = [
        user("ada", "US", 36, Some("countess")),
        user("bob", "US", 29, None),
        user("cat", "DE", 50, Some("cc")),
        user("dan", "US", 30, None),
        user("eve", "US", 36, Some("e")),
    ];
    txn.insert(users).unwrap();
    txn.commit().unwrap();
    (dir, db)
}

fn names(users: Vec<User>) -> String {
    let names: Vec<_> = users.into_iter().map(|user| user.name).collect();
    names.join(" ")
}

#[tokio::test]
async fn sorts_and_limits() {
    let (_dir, db) = with_users().await;
    let txn = db.begin();
    let user = columns::<User>();
    let (age, nickname) = (user.profile.age, user.profile.nickname);

    let in_us = user.address.country.eq("US").and(age.gte(30));
    let found = txn.find_sorted(in_us, [age.asc()], 20).await.unwrap();
    assert_eq!(
        found,
        [
            self::user("dan", "US", 30, None),
            self::user("ada", "US", 36, Some("countess")),
            self::user("eve", "US", 36, Some("e")),
        ]
    );

    let sorted =
        async |order: Vec<_>, limit| names(txn.find_sorted(all(), order, limit).await.unwrap());
    assert_eq!(sorted(vec![], 9).await, "ada bob cat dan eve");
    assert_eq!(sorted(vec![], 2).await, "ada bob");
    assert_eq!(sorted(vec![], 0).await, "");
    assert_eq!(sorted(vec![age.asc()], 0).await, "");
    let oldest = vec![age.desc(), user.name.desc()];
    assert_eq!(sorted(oldest, 3).await, "cat eve ada");
    assert_eq!(sorted(vec![nickname.asc()], 9).await, "bob dan cat ada eve");
    assert_eq!(
        sorted(vec![nickname.desc()], 9).await,
        "eve ada cat bob dan"
    );
}

#[tokio::test]
async fn every_operator_works_and_handles_null() {
    let (_dir, db) = with_users().await;
    let matching = async |expr: Expr<User>| names(db.begin().find(expr).await.unwrap());
    let profile = columns::<User>().profile;
    let (age, nickname) = (profile.age, profile.nickname);

    assert_eq!(matching(all()).await, "ada bob cat dan eve");
    assert_eq!(matching(age.eq(36)).await, "ada eve");
    assert_eq!(matching(age.ne(36)).await, "bob cat dan");
    assert_eq!(matching(age.lt(30)).await, "bob");
    assert_eq!(matching(age.lte(30)).await, "bob dan");
    assert_eq!(matching(age.gt(36)).await, "cat");
    assert_eq!(matching(age.gte(36)).await, "ada cat eve");
    assert_eq!(matching(!age.eq(36)).await, "bob cat dan");
    assert_eq!(matching(age.lt(30).or(age.gt(36))).await, "bob cat");
    assert_eq!(matching(age.gt(0)).await, "ada bob cat dan eve");
    assert_eq!(matching(age.gt(u32::MAX)).await, "");
    assert_eq!(matching(age.lte(u32::MAX)).await, "ada bob cat dan eve");

    assert_eq!(matching(nickname.is_null()).await, "bob dan");
    assert_eq!(matching(nickname.lt("z")).await, "ada cat eve");
    assert_eq!(matching(nickname.ne("e")).await, "ada bob cat dan");
    assert_eq!(matching(age.eq(36).and(nickname.eq("e"))).await, "eve");
}

#[tokio::test]
async fn an_unregistered_table_is_an_error() {
    let (_dir, db) = open().await;
    let unregistered = db.begin().find(all::<Money>()).await.unwrap_err();
    assert_eq!(unregistered.to_string(), "`Money` is not registered");
    let money = Money {
        currency: "USD".into(),
        cents: 1,
    };
    assert!(db.begin().insert([money]).is_err());
}

#[tokio::test]
async fn tables_are_separate_and_survive_reopening() {
    let (dir, db) = with_users().await;
    for ids in [0..10, 10..20] {
        let mut txn = db.begin();
        txn.insert(ids.map(order)).unwrap();
        txn.commit().unwrap();
        db.flush().await.unwrap();
    }
    db.compact().await.unwrap();
    drop(db);

    let db = Db::open(dir.path()).await.unwrap();
    db.register::<Order>().await.unwrap();
    db.register::<User>().await.unwrap();
    let users = db.begin().find(all::<User>()).await.unwrap();
    assert_eq!(names(users), "ada bob cat dan eve");
    let columns = columns::<Order>();
    let paid = columns.status.eq("paid").and(columns.total.cents.gt(500));
    let newest_first = [columns.created_at.desc()];
    let paid = db.begin().find_sorted(paid, newest_first, 9).await.unwrap();
    assert_eq!(paid, [17, 13, 9].map(order));

    let mut txn = db.begin();
    txn.insert((20..30).map(order)).unwrap();
    let orders = txn.find(all::<Order>()).await.unwrap();
    assert_eq!(orders, (0..30).map(order).collect::<Vec<_>>());
}

#[tokio::test]
async fn queries_follow_their_transaction() {
    let (_dir, db) = with_users().await;
    let count = async |txn: &Db| txn.find(all::<User>()).await.unwrap().len();
    let insert_user = |txn: &mut Db, name| txn.insert([user(name, "FR", 20, None)]).unwrap();

    let before = db.begin();
    let mut txn = db.begin();
    insert_user(&mut txn, "fay");
    assert_eq!(count(&txn).await, 6, "sees its own insert");
    assert_eq!(count(&db.begin()).await, 5, "which nobody else does yet");
    let mut other = db.begin();
    insert_user(&mut other, "gus");
    let mut counted = db.begin();
    assert_eq!(count(&counted).await, 5);
    insert_user(&mut counted, "hal");

    txn.commit().unwrap();
    other.commit().unwrap();
    let conflict = counted.commit();
    assert!(matches!(conflict, Err(Error::Conflict)), "the count is off");
    assert_eq!(count(&before).await, 5);
    assert_eq!(count(&db.begin()).await, 7);
}

#[tokio::test]
async fn a_changed_schema_is_refused() {
    mod newer {
        #[grom::schema]
        pub struct User {
            pub name: String,
            pub email: String,
        }
    }
    let (dir, db) = with_users().await;
    let taken = db.register::<newer::User>().await.unwrap_err();
    assert!(matches!(taken, Error::NameTaken("User")));
    db.flush().await.unwrap();
    drop(db);

    let db = Db::open(dir.path()).await.unwrap();
    let changed = db.register::<newer::User>().await.unwrap_err();
    assert_eq!(
        changed.to_string(),
        "`User` was stored as { name: String, address: { street: String, country: String }, \
         profile: { age: u32, nickname: Option<String> } } but is now { name: String, email: \
         String }"
    );
    assert!(db.begin().find(all::<newer::User>()).await.is_err());
    db.register::<User>().await.unwrap();
    let users = db.begin().find(all::<User>()).await.unwrap();
    assert_eq!(users.len(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_database_serves_many_tasks() {
    let (_dir, db) = with_users().await;
    let db = std::sync::Arc::new(db);
    let id = columns::<Order>().id;
    let tasks: Vec<_> = (0..20)
        .map(|n| {
            let db = db.clone();
            tokio::spawn(async move {
                let mut txn = db.begin();
                txn.insert([order(n)]).unwrap();
                txn.commit().unwrap();
                let mine = db.begin().find(id.eq(n)).await.unwrap();
                assert_eq!(mine, [order(n)]);
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    let sorted = db.begin().find_sorted(all(), [id.asc()], 99).await;
    assert_eq!(sorted.unwrap(), (0..20).map(order).collect::<Vec<_>>());
}

/// The same table as it might look in several versions of a program.
macro_rules! item {
    ($module:ident, $($index:tt)*) => {
        mod $module {
            #[grom::schema]
            #[derive(Clone, Debug, PartialEq)]
            pub struct Place {
                pub country: String,
                pub zip: Option<i32>,
            }

            #[grom::schema($($index)*)]
            #[derive(Clone, Debug, PartialEq)]
            pub struct Item {
                pub id: u32,
                pub place: Option<Place>,
                pub tags: Vec<Place>,
                pub weight: f64,
            }

            pub fn item(id: u32) -> Item {
                let place = Place {
                    country: ["DE", "US", "US\0", "U", ""][id as usize % 5].into(),
                    zip: (id % 3 != 0).then_some(id as i32 % 7 - 3),
                };
                Item {
                    id,
                    tags: vec![place.clone(); id as usize % 2],
                    place: (id % 4 != 0).then_some(place),
                    weight: f64::from(id % 9) - 4.0,
                }
            }

            /// Filters that between them use every operator, on every kind of column.
            pub fn filters() -> Vec<grom::Expr<Item>> {
                let item = grom::columns::<Item>();
                let (country, zip) = (item.place.country, item.place.zip);
                vec![
                    country.eq("US"),
                    country.eq("nowhere"),
                    country.ne("US"),
                    country.gt("U"),
                    country.lte("US"),
                    country.is_null(),
                    !country.is_null(),
                    zip.lt(0),
                    zip.lte(0),
                    zip.gt(-2),
                    zip.gte(-2),
                    zip.is_null(),
                    zip.gte(-2).and(zip.lt(2)),
                    zip.lt(-2).or(country.eq("DE")),
                    zip.eq(1).or(item.weight.lt(0.0)),
                    country.eq("US").and(item.weight.gte(-0.0)),
                    country.eq("US").and(!zip.eq(0)).or(zip.is_null()),
                ]
            }
        }
    };
}

item!(plain,);
item!(by_place, index(place.country, place.zip));
item!(by_zip, index(place.zip, weight));

/// Runs every filter of `$module` and returns the ids of the rows found by each.
macro_rules! run_filters {
    ($txn:expr, $module:ident) => {{
        let mut results: Vec<Vec<u32>> = Vec::new();
        for filter in $module::filters() {
            let items = $txn.find(filter).await.unwrap();
            results.push(items.iter().map(|item| item.id).collect());
        }
        results
    }};
}

#[tokio::test]
async fn indexes_do_not_change_what_a_query_returns() {
    let dir = tempdir().unwrap();
    let db = Db::open(dir.path()).await.unwrap();
    db.register::<plain::Item>().await.unwrap();
    let mut txn = db.begin();
    txn.insert((0..200).map(plain::item)).unwrap();
    let expected = run_filters!(&txn, plain);
    assert!(expected.iter().filter(|ids| !ids.is_empty()).count() > 15);

    let dir = tempdir().unwrap();
    let db = Db::open(dir.path()).await.unwrap();
    db.register::<by_place::Item>().await.unwrap();
    for start in [0, 50, 100] {
        let mut txn = db.begin();
        txn.insert((start..start + 50).map(by_place::item)).unwrap();
        txn.commit().unwrap();
        match start {
            0 => db.compact().await.unwrap(),
            50 => db.flush().await.unwrap(),
            _ => {}
        }
    }
    let mut txn = db.begin();
    txn.insert((150..200).map(by_place::item)).unwrap();
    assert_eq!(run_filters!(&txn, by_place), expected);
    txn.commit().unwrap();
    db.compact().await.unwrap();
    assert_eq!(run_filters!(&db.begin(), by_place), expected);
}

#[tokio::test]
async fn indexes_can_be_added_and_removed_later() {
    let dir = tempdir().unwrap();
    let mut expected = vec![Vec::new(); plain::filters().len()];
    // What each filter finds without any indexes, for comparison.
    let reference_dir = tempdir().unwrap();
    let reference = Db::open(reference_dir.path()).await.unwrap();
    reference.register::<plain::Item>().await.unwrap();

    // Each version adds rows, so an index that came back has to cover what it missed.
    macro_rules! run_version {
        ($module:ident, $ids:expr) => {{
            let mut txn = reference.begin();
            txn.insert($ids.map(plain::item)).unwrap();
            txn.commit().unwrap();

            let db = Db::open(dir.path()).await.unwrap();
            let before = db.begin();
            db.register::<$module::Item>().await.unwrap();
            let mut txn = db.begin();
            txn.insert($ids.map($module::item)).unwrap();
            txn.commit().unwrap();
            db.flush().await.unwrap();

            let name = stringify!($module);
            assert_eq!(run_filters!(&before, $module), expected, "before {name}");
            expected = run_filters!(&reference.begin(), plain);
            assert_eq!(run_filters!(&db.begin(), $module), expected, "{name}");
        }};
    }
    run_version!(plain, (0..40));
    run_version!(by_place, (40..80));
    run_version!(by_zip, (80..120));
    run_version!(plain, (120..160));
    run_version!(by_place, (160..200));
    assert!(expected.iter().filter(|ids| !ids.is_empty()).count() > 15);
}

#[tokio::test]
async fn an_indexed_query_only_conflicts_with_rows_it_could_find() {
    let item = |id, country: &str| by_place::Item {
        place: Some(by_place::Place {
            country: country.into(),
            zip: None,
        }),
        ..by_place::item(id)
    };
    let dir = tempdir().unwrap();
    let db = Db::open(dir.path()).await.unwrap();
    db.register::<by_place::Item>().await.unwrap();

    let commits = async |inserted: &str| {
        let mut txn = db.begin();
        let in_us = columns::<by_place::Item>().place.country.eq("US");
        txn.find(in_us).await.unwrap();
        txn.insert([item(1, "FR")]).unwrap();

        let mut other = db.begin();
        other.insert([item(2, inserted)]).unwrap();
        other.commit().unwrap();
        txn.commit().is_ok()
    };
    assert!(commits("DE").await, "the index rules it out");
    assert!(!commits("US").await);
}

#[tokio::test]
async fn registering_again_does_not_reuse_row_ids() {
    let (_dir, db) = open().await;
    let mut txn = db.begin();
    txn.insert([order(0)]).unwrap();
    db.register::<Order>().await.unwrap();
    let mut other = db.begin();
    other.insert([order(1)]).unwrap();
    other.commit().unwrap();
    txn.commit().unwrap();
    let orders = db.begin().find(all::<Order>()).await.unwrap();
    assert_eq!(orders, [order(0), order(1)]);
}

#[tokio::test]
async fn without_begin_every_call_is_a_transaction() {
    let (_dir, mut db) = with_users().await;
    let before = db.begin();
    db.insert([user("fay", "FR", 20, None)]).unwrap();
    db.insert([user("gus", "FR", 21, None)]).unwrap();
    db.put(b"key", b"value").unwrap();
    let in_france = || columns::<User>().address.country.eq("FR");
    assert_eq!(names(db.find(in_france()).await.unwrap()), "fay gus");
    assert_eq!(names(before.find(in_france()).await.unwrap()), "");
    assert_eq!(db.get(b"key").await.unwrap().unwrap(), b"value");
    db.delete(b"key").unwrap();
    assert_eq!(db.begin().get(b"key").await.unwrap(), None);
    db.commit().unwrap();
}
