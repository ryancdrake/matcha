// Transaction helper tests: the all-or-nothing contract and the rollback on
// failure. These exercise the REAL transaction path (BEGIN IMMEDIATE … COMMIT),
// not a mock: the db is a real file, the statements are real writes.

use matcha::{db, query};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_db(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_tx_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
        let mut dir = base.clone();
        let mut attempt = 0u32;
        loop {
            match std::fs::create_dir(&dir) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                    attempt += 1;
                    dir = format!("{}_{}", base.display(), attempt).into();
                }
                Err(e) => panic!("create temp dir {}: {}", dir.display(), e),
            }
        }
        dir
    });
    std::fs::write(dir.join("config.toml"), "[embed]\nprovider = \"none\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    dir.join("matcha.db")
}

async fn count(conn: &turso::Connection, table: &str) -> i64 {
    query::query(
        conn,
        &format!("SELECT COUNT(*) FROM {table}"),
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap()
    .into_iter()
    .next()
    .unwrap_or(-1)
}

/// A successful transaction commits every statement.
#[tokio::test(flavor = "current_thread")]
async fn transaction_commits_on_success() {
    let _g = ENV_LOCK.lock().await;
    let path = temp_db("commit");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    query::transaction(&conn, |c| query::transaction::box_future(async {
        query::execute(
            c,
            "INSERT INTO entries (kind, title, content, project) VALUES ('decision', 't1', 'c1', 'p')",
            vec![],
        )
        .await?;
        query::execute(
            c,
            "INSERT INTO entries (kind, title, content, project) VALUES ('decision', 't2', 'c2', 'p')",
            vec![],
        )
        .await?;
        Ok(())
    }))
    .await
    .unwrap();
    drop(conn);

    let conn = db::open_central(&path).await.unwrap();
    assert_eq!(count(&conn, "entries").await, 2, "both rows must commit");
    std::fs::remove_file(&path).ok();
}

/// A failed transaction rolls back EVERY statement — the half-applied-write
/// contract. The second insert violates a CHECK; the first must not survive.
#[tokio::test(flavor = "current_thread")]
async fn transaction_rolls_back_on_failure() {
    let _g = ENV_LOCK.lock().await;
    let path = temp_db("rollback");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let err = query::transaction(&conn, |c| query::transaction::box_future(async {
        query::execute(
            c,
            "INSERT INTO entries (kind, title, content, project) VALUES ('decision', 'ok', 'c', 'p')",
            vec![],
        )
        .await?;
        // kind 'wizard' violates the CHECK — this must fail the whole tx.
        query::execute(
            c,
            "INSERT INTO entries (kind, title, content, project) VALUES ('wizard', 'bad', 'c', 'p')",
            vec![],
        )
        .await?;
        Ok(())
    }))
    .await;
    assert!(err.is_err(), "the CHECK violation must surface");
    drop(conn);

    let conn = db::open_central(&path).await.unwrap();
    assert_eq!(
        count(&conn, "entries").await,
        0,
        "the first row must be rolled back with the failing one"
    );
    std::fs::remove_file(&path).ok();
}

/// The transaction sees its own writes and commits them as one unit.
#[tokio::test(flavor = "current_thread")]
async fn transaction_is_a_single_unit() {
    let _g = ENV_LOCK.lock().await;
    let path = temp_db("unit");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let seen = query::transaction(&conn, |c| query::transaction::box_future(async {
        query::execute(
            c,
            "INSERT INTO entries (kind, title, content, project) VALUES ('decision', 'u', 'c', 'p')",
            vec![],
        )
        .await?;
        let n = count(c, "entries").await;
        Ok(n)
    }))
    .await
    .unwrap();
    assert_eq!(seen, 1, "the tx must see its own write");
    drop(conn);

    let conn = db::open_central(&path).await.unwrap();
    assert_eq!(count(&conn, "entries").await, 1, "and it must commit");
    std::fs::remove_file(&path).ok();
}