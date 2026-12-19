//! Run with `cargo run -p grom-store --example basic`.

use grom_store::{Options, Store};
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Archive, Serialize, Deserialize, Debug)]
#[rkyv(derive(Debug))]
struct User {
    name: String,
    age: u32,
}

#[tokio::main]
async fn main() -> grom_store::Result<()> {
    let dir = tempfile::tempdir()?;
    // Tiny shards, so that a handful of users is enough to fill several.
    let options = Options { shard_bytes: 64 };
    let mut store = Store::<User>::open_with(dir.path(), options).await?;

    for (i, name) in ["ada", "brian", "grace", "ken", "linus"].iter().enumerate() {
        let name = format!("{name} the programmer");
        store.put(
            format!("user:{i}"),
            &User {
                name,
                age: 30 + i as u32,
            },
        )?;
    }
    println!("in memory:      {:?}", store.stats());

    store.flush().await?;
    println!("after flush:    {:?}", store.stats());

    let name = "ada lovelace".to_string();
    store.put("user:0", &User { name, age: 36 })?;
    store.remove("user:4");
    store.flush().await?;
    println!("after changes:  {:?}", store.stats());

    store.compact().await?;
    println!("after compact:  {:?}\n", store.stats());

    for shard in store.shards() {
        println!("{}", shard.path().file_name().unwrap().display());
        for (key, slot) in shard.index() {
            println!("  {} -> {slot:?}", key.escape_ascii());
        }
    }

    let ada = store.get("user:0").await?.expect("was just written");
    println!("\nzero-copy:    {} is {}", ada.name, ada.age);
    println!("deserialized: {:?}", ada.deserialize()?);
    Ok(())
}
