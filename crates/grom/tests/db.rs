use grom::{Db, Error, Expr, Query, Txn, col, schema};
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
    let mut db = Db::open(dir.path()).await.unwrap();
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
    db.insert(&mut txn, users).await.unwrap();
    txn.commit().await.unwrap();
    (dir, db)
}

async fn names(db: &Db, query: Query<User>) -> Vec<String> {
    let users = query.fetch(&db.begin()).await.unwrap();
    users.into_iter().map(|user| user.name).collect()
}

#[tokio::test]
async fn filters_sorts_and_limits() {
    let (_dir, db) = with_users().await;
    let query = || db.table::<User>();

    let us: Vec<User> = query()
        .filter(
            col("address.country")
                .eq("US")
                .and(col("profile.age").gte(30)),
        )
        .order_by("profile.age")
        .limit(20)
        .fetch(&db.begin())
        .await
        .unwrap();
    assert_eq!(
        us,
        [
            user("dan", "US", 30, None),
            user("ada", "US", 36, Some("countess")),
            user("eve", "US", 36, Some("e")),
        ]
    );

    assert_eq!(
        names(&db, query()).await,
        ["ada", "bob", "cat", "dan", "eve"]
    );
    assert_eq!(names(&db, query().limit(2)).await, ["ada", "bob"]);
    assert_eq!(names(&db, query().limit(0)).await, [""; 0]);
    let sorted = query().order_by_desc("profile.age").order_by_desc("name");
    assert_eq!(names(&db, sorted.limit(3)).await, ["cat", "eve", "ada"]);
    let by_nickname = query().order_by("profile.nickname");
    assert_eq!(
        names(&db, by_nickname).await,
        ["bob", "dan", "cat", "ada", "eve"]
    );
}

#[tokio::test]
async fn every_operator_works_and_handles_null() {
    let (_dir, db) = with_users().await;
    let matching = async |expr: Expr| names(&db, db.table().filter(expr)).await.join(" ");
    let age = || col("profile.age");
    let nickname = || col("profile.nickname");

    assert_eq!(matching(age().eq(36)).await, "ada eve");
    assert_eq!(matching(age().ne(36)).await, "bob cat dan");
    assert_eq!(matching(age().lt(30)).await, "bob");
    assert_eq!(matching(age().lte(30)).await, "bob dan");
    assert_eq!(matching(age().gt(36)).await, "cat");
    assert_eq!(matching(age().gte(36)).await, "ada cat eve");
    assert_eq!(matching(!age().eq(36)).await, "bob cat dan");
    assert_eq!(matching(age().lt(30).or(age().gt(36))).await, "bob cat");
    assert_eq!(matching(age().gt(-1)).await, "ada bob cat dan eve");

    assert_eq!(matching(nickname().is_null()).await, "bob dan");
    assert_eq!(matching(nickname().lt("z")).await, "ada cat eve");
    assert_eq!(matching(nickname().ne("e")).await, "ada bob cat dan");

    let both = db.table().filter(age().eq(36)).filter(nickname().eq("e"));
    assert_eq!(names(&db, both).await, ["eve"]);
}

#[tokio::test]
async fn mistakes_are_errors_even_on_an_empty_table() {
    let (_dir, db) = open().await;
    let error = async |query: Query<User>| query.fetch(&db.begin()).await.unwrap_err().to_string();
    assert_eq!(
        error(db.table().filter(col("profile.agee").eq(1))).await,
        "`User` has no column `profile.agee`"
    );
    assert_eq!(
        error(
            db.table()
                .filter(col("name").eq("a").and(!col("name").eq(1)))
        )
        .await,
        "column `name` is a String, so it cannot be compared to 1"
    );
    assert!(
        error(db.table().order_by("address"))
            .await
            .contains("cannot be compared")
    );

    let unregistered = db.table::<Money>().fetch(&db.begin()).await.unwrap_err();
    assert_eq!(unregistered.to_string(), "`Money` is not registered");
    let money = Money {
        currency: "USD".into(),
        cents: 1,
    };
    assert!(db.insert(&mut db.begin(), [money]).await.is_err());
}

#[tokio::test]
async fn tables_are_separate_and_survive_reopening() {
    let (dir, db) = with_users().await;
    for ids in [0..10, 10..20] {
        let mut txn = db.begin();
        db.insert(&mut txn, ids.map(order)).await.unwrap();
        txn.commit().await.unwrap();
        db.flush().await.unwrap();
    }
    db.compact().await.unwrap();
    drop(db);

    let mut db = Db::open(dir.path()).await.unwrap();
    db.register::<Order>().await.unwrap();
    db.register::<User>().await.unwrap();
    let tables: Vec<_> = db.catalog().tables().map(|table| table.name).collect();
    assert_eq!(tables, ["Order", "User"]);
    assert_eq!(
        db.table::<User>().fetch(&db.begin()).await.unwrap().len(),
        5
    );
    let paid: Vec<Order> = db
        .table()
        .filter(col("status").eq("paid").and(col("total.cents").gt(500)))
        .order_by_desc("created_at")
        .fetch(&db.begin())
        .await
        .unwrap();
    assert_eq!(paid, [17, 13, 9].map(order));
}

#[tokio::test]
async fn queries_follow_their_transaction() {
    let (_dir, db) = with_users().await;
    let count = async |txn: &Txn| db.table::<User>().fetch(txn).await.unwrap().len();

    let before = db.begin();
    let mut txn = db.begin();
    db.insert(&mut txn, [user("fay", "FR", 20, None)])
        .await
        .unwrap();
    assert_eq!(count(&txn).await, 6, "sees its own insert");
    assert_eq!(count(&db.begin()).await, 5, "which nobody else does yet");
    let mut other = db.begin();
    db.insert(&mut other, [user("gus", "FR", 21, None)])
        .await
        .unwrap();

    txn.commit().await.unwrap();
    assert!(matches!(other.commit().await, Err(Error::Conflict)));
    assert_eq!(count(&before).await, 5);
    assert_eq!(count(&db.begin()).await, 6);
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
    let (dir, mut db) = with_users().await;
    let taken = db.register::<newer::User>().await.unwrap_err();
    assert!(matches!(
        taken,
        Error::Schema(schema::Error::NameTaken("User"))
    ));
    db.flush().await.unwrap();
    drop(db);

    let mut db = Db::open(dir.path()).await.unwrap();
    let changed = db.register::<newer::User>().await.unwrap_err();
    assert!(matches!(
        changed,
        Error::Schema(schema::Error::Changed { .. })
    ));
    assert!(db.table::<newer::User>().fetch(&db.begin()).await.is_err());
    db.register::<User>().await.unwrap();
    assert_eq!(
        db.table::<User>().fetch(&db.begin()).await.unwrap().len(),
        5
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_database_serves_many_tasks() {
    let (_dir, db) = with_users().await;
    let db = std::sync::Arc::new(db);
    let tasks: Vec<_> = (0..20)
        .map(|id| {
            let db = db.clone();
            tokio::spawn(async move {
                loop {
                    let mut txn = db.begin();
                    db.insert(&mut txn, [order(id)]).await.unwrap();
                    match txn.commit().await {
                        Ok(()) => break,
                        Err(Error::Conflict) => continue,
                        Err(other) => panic!("{other}"),
                    }
                }
                let mine = db.table::<Order>().filter(col("id").eq(id));
                assert_eq!(mine.fetch(&db.begin()).await.unwrap(), [order(id)]);
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    let txn = db.begin();
    let orders = db.table::<Order>().order_by("id").fetch(&txn);
    assert_eq!(
        orders.await.unwrap(),
        (0..20).map(order).collect::<Vec<_>>()
    );
}
