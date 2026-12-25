//! MySQL, MariaDB, and MongoDB, from their creation to another server. The
//! images are large, so each one goes away before the next.

use super::{data::Storage, data::volumes, *};

struct Case {
    kind: &'static str,
    version: &'static str,
    image: &'static str,
    /// The variable with the password, inside the container.
    secret: &'static str,
    memory_mb: i64,
    /// Asks something, given the image, the address, and the question.
    ask: fn(&str, &str, &str) -> (bool, String),
    fill: String,
    destroy: &'static str,
    /// Answers `whole` when nothing is missing.
    count: &'static str,
    whole: &'static str,
    contents: &'static str,
}

/// Asks from another container, like an app would.
fn run(image: &str, command: &[&str]) -> (bool, String) {
    let start = ["run", "--rm", "--network=plainship", image];
    let output = Command::new("docker")
        .args([&start, command].concat())
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    if !output.status.success() {
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    }
    (output.status.success(), text.trim().to_owned())
}

fn sql(program: &str, image: &str, url: &str, question: &str) -> (bool, String) {
    let parts: Vec<&str> = url.split(['/', ':', '@']).collect();
    let [_, _, _, user, password, host, port, database] = parts[..] else {
        panic!("{url}");
    };
    let command = [
        program,
        &format!("--host={host}"),
        &format!("--port={port}"),
        &format!("--user={user}"),
        &format!("--password={password}"),
        &format!("--database={database}"),
        "--batch",
        "--skip-column-names",
        "--execute",
        question,
    ];
    run(image, &command)
}

fn mysql(image: &str, url: &str, question: &str) -> (bool, String) {
    sql("mysql", image, url, question)
}

fn mariadb(image: &str, url: &str, question: &str) -> (bool, String) {
    sql("mariadb", image, url, question)
}

fn mongo(image: &str, url: &str, question: &str) -> (bool, String) {
    run(
        image,
        &["mongosh", "--quiet", "--norc", url, "--eval", question],
    )
}

/// Everything that a careless copy would forget.
const FILL_SQL: &str = r"
    CREATE TABLE orders (id INT PRIMARY KEY AUTO_INCREMENT, what VARCHAR(40), raw VARBINARY(9));
    INSERT INTO orders (what, raw) WITH RECURSIVE n AS
        (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
        SELECT concat('camiseta não ', i), 0x00FF0A5C27 FROM n;
    CREATE TABLE audit (id INT);
    CREATE TRIGGER noted AFTER DELETE ON orders FOR EACH ROW INSERT INTO audit VALUES (OLD.id);
    CREATE PROCEDURE total() SELECT count(*) FROM orders;
    CREATE EVENT cleaning ON SCHEDULE EVERY 1 SECOND DO INSERT INTO audit VALUES (0);
    ALTER EVENT cleaning DISABLE;
    CREATE USER ana IDENTIFIED BY 'ana-secret';
    CREATE ROLE reader;
    GRANT SELECT ON app.orders TO reader;
    GRANT reader TO ana;
    CREATE DATABASE `the reports`;
    CREATE TABLE `the reports`.monthly (total INT);
    GRANT ALL ON `the reports`.* TO ana;
    CREATE DEFINER = ana VIEW seen AS SELECT id FROM orders;";
const DESTROY_SQL: &str = "DROP TABLE orders; DROP DATABASE `the reports`; DROP USER ana";
const COUNT_SQL: &str = r"
    SELECT concat_ws(',',
        (SELECT count(*) FROM orders WHERE raw = 0x00FF0A5C27 AND what LIKE '% não %'),
        (SELECT count(*) FROM `the reports`.monthly),
        (SELECT count(*) FROM information_schema.triggers WHERE trigger_schema = 'app'),
        (SELECT count(*) FROM information_schema.routines WHERE routine_schema = 'app'),
        (SELECT count(*) FROM information_schema.events WHERE event_schema = 'app'),
        (SELECT count(*) FROM information_schema.views WHERE table_schema = 'app'))";
const WHOLE_SQL: &str = "1000,0,1,1,1,1";

const FILL_MONGO: &str = r"
    db.orders.insertMany([...Array(1000).keys()].map((n) => ({ n, what: 'camiseta não' })))
    db.orders.createIndex({ n: 1 }, { unique: true, name: 'by_n' })
    db.getSiblingDB('reports').monthly.insertOne({ total: 1 })
    db.createUser({ user: 'ana', pwd: 'ana-secret', roles: ['read'] })
    const session = db.getMongo().startSession()
    session.startTransaction()
    session.getDatabase('app').orders.insertOne({ n: 1000, what: 'in a transaction' })
    session.commitTransaction()";
const COUNT_MONGO: &str = r"
    print([db.orders.countDocuments(), db.getSiblingDB('reports').monthly.countDocuments(),
        db.orders.getIndexes().filter(({ name, unique }) => name === 'by_n' && unique).length,
        db.getUsers().users.length].join())";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn mysql_comes_back() {
    comes_back(Case {
        kind: "mysql",
        version: "9.7",
        image: "mysql:9.7",
        secret: "MYSQL_ROOT_PASSWORD",
        memory_mb: 512,
        ask: mysql,
        fill: format!("{FILL_SQL} SET DEFAULT ROLE reader TO ana"),
        destroy: DESTROY_SQL,
        count: COUNT_SQL,
        whole: WHOLE_SQL,
        contents: "3 tables",
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn mariadb_comes_back() {
    comes_back(Case {
        kind: "mariadb",
        version: "12.3",
        image: "mariadb:12.3",
        secret: "MYSQL_ROOT_PASSWORD",
        memory_mb: 256,
        ask: mariadb,
        fill: format!("{FILL_SQL} SET DEFAULT ROLE reader FOR ana"),
        destroy: DESTROY_SQL,
        count: COUNT_SQL,
        whole: WHOLE_SQL,
        contents: "3 tables",
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn mongodb_comes_back() {
    comes_back(Case {
        kind: "mongodb",
        version: "9.0",
        image: "mongo:9.0",
        secret: "MONGO_INITDB_ROOT_PASSWORD",
        memory_mb: 512,
        ask: mongo,
        fill: FILL_MONGO.into(),
        destroy: "db.orders.drop(); db.getSiblingDB('reports').dropDatabase(); db.dropUser('ana')",
        count: COUNT_MONGO,
        whole: "1001,1,1,1",
        contents: "1002 documents",
    })
    .await;
}

async fn create(panel: &Panel, name: &str, case: &Case) {
    let app = |memory_mb| {
        json!({
            "name": name, "database": case.kind, "version": case.version, "memory_mb": memory_mb,
        })
    };
    let refused = panel.post("/api/apps", app(case.memory_mb - 1)).await;
    assert_eq!(refused, StatusCode::UNPROCESSABLE_ENTITY);
    let created = panel.post("/api/apps", app(case.memory_mb)).await;
    assert_eq!(created, StatusCode::CREATED);
    panel.wait_state(name, "running").await;
}

async fn comes_back(case: Case) {
    let had_image = !docker(&["images", "-q", case.image]).is_empty();
    let storage = Storage::start().await;
    let panel = Panel::start(case.kind);
    panel.set_up().await;
    let saved = panel.put("/api/backups", storage.destination()).await;
    assert_eq!(saved, StatusCode::NO_CONTENT);
    let name = &format!("{}-{}", case.kind, std::process::id());
    create(&panel, name, &case).await;
    let url = &panel.connection(name).await;
    let ask = |url: &str, question: &str| {
        let (worked, answer) = (case.ask)(case.image, url, question);
        assert!(worked, "{question}: {answer}");
        answer
    };
    ask(url, &case.fill);
    assert_eq!(ask(url, case.count), case.whole);

    // The data outlives the container.
    panel.change(name, "restart", Value::Null, "running").await;
    assert_eq!(ask(url, case.count), case.whole);

    let backup = panel.back_up(name).await;
    assert_eq!(backup["contents"], case.contents);
    let key = &json!({ "key": backup["key"] });

    ask(url, case.destroy);
    panel.change(name, "restore", key.clone(), "running").await;
    assert_eq!(ask(url, case.count), case.whole);
    let crash = &panel.wait_state(name, "running").await["last_crash"];
    assert_eq!(*crash, Value::Null, "being replaced is not a crash");
    // Users come back with their own password.
    let password = url.split([':', '@']).nth(2).unwrap();
    let ana = url
        .replace("root:", "ana:")
        .replace(password, "ana-secret")
        .replace("?authSource=admin", "");
    let harmless = if case.kind == "mongodb" {
        "print(1)"
    } else {
        "SELECT 1"
    };
    assert_eq!(ask(&ana, harmless), "1");

    // What the restore replaced comes back too, without the orders.
    let backups = format!("/api/apps/{name}/backups");
    let at = panel.get(&backups).await["replaced"][0]["at"].clone();
    panel
        .change(name, "restore/undo", json!({ "at": at }), "running")
        .await;
    let (worked, answer) = (case.ask)(case.image, url, case.count);
    assert!(!worked || answer != case.whole, "{answer}");

    // The password is only where the database itself needs it.
    let container = &containers(name)[0];
    assert!(!docker(&["logs", container]).contains(password));
    let found = docker(&[
        "inspect",
        "--format",
        "{{.Args}} {{.Config.Cmd}}",
        container,
    ]);
    assert!(!found.contains(password));
    let inside = docker(&["exec", container, "printenv", case.secret]);
    assert_eq!(inside, password);

    refuses_what_does_not_fit(&panel, &storage, name).await;

    // Another server finds the backup, and keeps its own password.
    panel.delete(name).await;
    let other = Panel::start(&format!("{}-other", case.kind));
    other.set_up().await;
    let copy = &format!("copy-{}-{}", case.kind, std::process::id());
    create(&other, copy, &case).await;
    let saved = other.put("/api/backups", storage.destination()).await;
    assert_eq!(saved, StatusCode::NO_CONTENT);
    let found = other.get(&format!("/api/apps/{copy}/backups/others")).await;
    assert!(
        found
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["key"] == key["key"]),
        "{found:#}"
    );
    other.change(copy, "restore", key.clone(), "running").await;
    let copied = &other.connection(copy).await;
    assert!(!copied.contains(password));
    assert_eq!(ask(copied, case.count), case.whole);
    // It can be backed up again from there.
    assert_eq!(other.back_up(copy).await["contents"], case.contents);

    // Nothing stays behind.
    other.delete(copy).await;
    assert_eq!((volumes(copy), volumes(name)), (0, 0));
    assert!(containers(name).is_empty());
    if !had_image {
        assert!(docker(&["images", "-q", case.image]).is_empty());
    }
}

/// A backup says how large its content is, so one that claims to be huge is
/// refused before anything is touched.
async fn refuses_what_does_not_fit(panel: &Panel, storage: &Storage, name: &str) {
    let backup = panel.get(&format!("/api/apps/{name}/backups")).await["records"][0].clone();
    let key = backup["key"].as_str().unwrap().replace("T", "T9");
    let huge = "\0".repeat(100) + "plainship-size:900000000000000\0";
    storage.put(&key, huge.into()).await;
    let last = panel.get(&format!("/api/apps/{name}")).await["deploys"][0]["id"].clone();
    let path = format!("/api/apps/{name}/restore");
    let (status, body) = panel.send(Method::POST, &path, json!({ "key": key })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("Nothing was changed"), "{error}");
    let deploys = panel.get(&format!("/api/apps/{name}")).await["deploys"].clone();
    assert_eq!(deploys[0]["id"], last);
}
