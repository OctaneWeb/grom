//! Run with `cargo run -p grom --example orders`.

use grom::{Db, col, schema::Schema};

#[grom::schema]
#[derive(Debug)]
pub struct Money {
    pub currency: String,
    pub cents: i64,
}

#[grom::schema]
#[derive(Debug)]
pub struct Address {
    pub city: String,
    pub country: String,
}

#[grom::schema]
#[derive(Debug)]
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

fn order(id: i64, status: &str, cents: i64, city: &str, country: &str) -> Order {
    Order {
        id,
        user_id: 7,
        status: status.into(),
        total: Money {
            currency: "USD".into(),
            cents,
        },
        created_at: 1_765_000_000_000 + id,
        shipping: Address {
            city: city.into(),
            country: country.into(),
        },
    }
}

#[tokio::main]
async fn main() -> grom::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = Db::open(dir.path()).await?;
    db.register::<Order>().await?;
    println!("{} {}\n", Order::SCHEMA.name, Order::SCHEMA);

    let mut txn = db.begin();
    let orders = [
        order(1, "paid", 1_250, "Boston", "US"),
        order(2, "pending", 9_900, "Denver", "US"),
        order(3, "paid", 48_000, "Berlin", "DE"),
        order(4, "paid", 7_500, "Austin", "US"),
    ];
    db.insert(&mut txn, orders).await?;
    txn.commit().await?;
    db.flush().await?;

    let txn = db.begin();
    let paid: Vec<Order> = db
        .table::<Order>()
        .filter(
            col("shipping.country")
                .eq("US")
                .and(col("status").eq("paid")),
        )
        .order_by_desc("total.cents")
        .limit(20)
        .fetch(&txn)
        .await?;
    for order in paid {
        println!("{order:?}");
    }

    let typo = db.table::<Order>().filter(col("total.cent").gt(10));
    println!("\n{}", typo.fetch(&txn).await.unwrap_err());
    Ok(())
}
