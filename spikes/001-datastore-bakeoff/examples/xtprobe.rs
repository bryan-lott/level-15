//! Probe XTDB pgwire compatibility with tokio-postgres call styles.
use tokio_postgres::{NoTls, types::Type};

#[tokio::main]
async fn main() {
    let (c, conn) = tokio_postgres::connect("host=127.0.0.1 port=54330 user=xtdb dbname=xtdb", NoTls).await.unwrap();
    tokio::spawn(conn);
    let bytes: &[u8] = &[0, 255, 16, 0];
    let links = vec!["a".to_string(), "b".to_string()];
    macro_rules! probe {
        ($name:literal, $e:expr) => {
            match $e.await {
                Ok(v) => println!("OK   {}: {:?}", $name, v),
                Err(e) => println!("FAIL {}: {}", $name, e.as_db_error().map(|d| d.message().to_string()).unwrap_or(e.to_string())),
            }
        };
    }
    probe!("select $1 (prepare)", async { c.query_one("SELECT $1 AS x", &[&"hi"]).await.map(|r| r.get::<_, String>(0)) });
    probe!("select $1::varchar (prepare)", async { c.query_one("SELECT $1::varchar AS x", &[&"hi"]).await.map(|r| r.get::<_, String>(0)) });
    probe!("insert (prepare)", c.execute("INSERT INTO probe (_id, v) VALUES ($1, $2)", &[&"p1", &"v"]));
    probe!("insert casts (prepare)", c.execute("INSERT INTO probe (_id, v) VALUES ($1::varchar, $2::varchar)", &[&"p1", &"v"]));
    probe!("insert (prepare_typed)", async {
        let st = c.prepare_typed("INSERT INTO probe (_id, v) VALUES ($1, $2)", &[Type::TEXT, Type::TEXT]).await?;
        c.execute(&st, &[&"p2", &"v"]).await
    });
    probe!("insert text (query_typed)", async {
        c.query_typed("INSERT INTO probe (_id, v) VALUES ($1, $2)", &[(&"p3", Type::TEXT), (&"v", Type::TEXT)]).await.map(|r| r.len())
    });
    probe!("insert bytea (query_typed)", async {
        c.query_typed("INSERT INTO probe (_id, b) VALUES ($1, $2)", &[(&"p4", Type::TEXT), (&bytes, Type::BYTEA)]).await.map(|r| r.len())
    });
    probe!("insert text[] (query_typed)", async {
        c.query_typed("INSERT INTO probe (_id, l) VALUES ($1, $2)", &[(&"p5", Type::TEXT), (&links, Type::TEXT_ARRAY)]).await.map(|r| r.len())
    });
    probe!("read bytea", async {
        c.query_typed("SELECT b FROM probe WHERE _id = $1", &[(&"p4", Type::TEXT)]).await.map(|r| r.iter().map(|r| r.get::<_, Vec<u8>>(0)).collect::<Vec<_>>())
    });
    probe!("read text[]", async {
        c.query_typed("SELECT l FROM probe WHERE _id = $1", &[(&"p5", Type::TEXT)]).await.map(|r| r.iter().map(|r| r.get::<_, Vec<String>>(0)).collect::<Vec<_>>())
    });
    probe!("read _system_from as SystemTime", async {
        c.query_typed("SELECT _system_from FROM probe WHERE _id = $1", &[(&"p4", Type::TEXT)]).await.map(|r| r.iter().map(|r| r.get::<_, std::time::SystemTime>(0)).collect::<Vec<_>>())
    });
    let now = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    probe!("filter _system_from > $1 timestamptz", async {
        c.query_typed("SELECT _id FROM probe WHERE _system_from > $1", &[(&now, Type::TIMESTAMPTZ)]).await.map(|r| r.len())
    });
    probe!("select (prepare, no params)", async { c.query("SELECT _id FROM probe", &[]).await.map(|r| r.len()) });
    probe!("show await_token", async { c.simple_query("SHOW AWAIT_TOKEN").await.map(|r| r.len()) });
}
