//! Data is lost in every way that a test can afford, and comes back.

use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

use super::*;

const POSTGRES: &str = "postgres:18-alpine";
const REDIS: &str = "redis:8-alpine";
const STORAGE: &str = "rustfs/rustfs:1.0.7";
const BUCKET: &str = "backups";
const ACCESS_KEY: &str = "plainship-test";
const SECRET_KEY: &str = "only-for-this-test";

/// A real S3 server.
pub struct Storage {
    container: String,
    url: String,
}

impl Storage {
    /// Stores a file that no panel made.
    pub async fn put(&self, key: &str, content: Vec<u8>) {
        let url = self.url.parse().unwrap();
        let bucket = Bucket::new(url, UrlStyle::Path, BUCKET, "us-east-1").unwrap();
        let credentials = Credentials::new(ACCESS_KEY, SECRET_KEY);
        let put = bucket.put_object(Some(&credentials), key);
        let url = put.sign(Duration::from_secs(60));
        let sent = Client::new().put(url).body(content).send().await.unwrap();
        assert!(sent.status().is_success());
    }

    pub async fn start() -> Self {
        let container = docker(&[
            "run",
            "--detach",
            "--publish=127.0.0.1::9000",
            &format!("--env=RUSTFS_ACCESS_KEY={ACCESS_KEY}"),
            &format!("--env=RUSTFS_SECRET_KEY={SECRET_KEY}"),
            STORAGE,
        ]);
        let port = docker(&["port", &container, "9000/tcp"]);
        let url = format!("http://{port}");
        let storage = Self { container, url };
        let bucket = Bucket::new(
            storage.url.parse().unwrap(),
            UrlStyle::Path,
            BUCKET,
            "us-east-1",
        )
        .unwrap();
        let credentials = Credentials::new(ACCESS_KEY, SECRET_KEY);
        let create = bucket.create_bucket(&credentials);
        for _ in 0..60 {
            let url = create.sign(Duration::from_secs(60));
            let created = Client::new().put(url).send().await;
            if created.is_ok_and(|response| response.status().is_success()) {
                return storage;
            }
            sleep(Duration::from_millis(500)).await;
        }
        panic!("the storage did not start");
    }

    pub fn destination(&self) -> Value {
        json!({
            "endpoint": self.url,
            "region": "",
            "bucket": BUCKET,
            "folder": "plainship",
            "access_key": ACCESS_KEY,
            "secret_key": SECRET_KEY,
        })
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        docker(&["rm", "-fv", &self.container]);
    }
}

impl Panel {
    pub async fn put(&self, path: &str, body: Value) -> StatusCode {
        self.send(Method::PUT, path, body).await.0
    }

    pub async fn connection(&self, name: &str) -> String {
        let details = self.get(&format!("/api/apps/{name}")).await;
        details["connection"].as_str().unwrap().to_owned()
    }

    /// Makes a backup and waits until it was tested.
    pub async fn back_up(&self, name: &str) -> Value {
        let path = format!("/api/apps/{name}/backups");
        assert_eq!(self.post(&path, Value::Null).await, StatusCode::ACCEPTED);
        for _ in 0..240 {
            let record = self.get(&path).await["records"][0].clone();
            if record["status"] != "active" {
                assert_eq!(record["status"], "succeeded", "{record:#}");
                assert_eq!(record["test_error"], Value::Null, "{record:#}");
                return record;
            }
            sleep(Duration::from_millis(500)).await;
        }
        panic!("the backup did not end");
    }

    /// Does something that ends in a deploy, and waits for it.
    pub async fn change(&self, name: &str, path: &str, body: Value, state: &str) -> i64 {
        let last = self.get(&format!("/api/apps/{name}")).await["deploys"][0]["id"].clone();
        let path = format!("/api/apps/{name}/{path}");
        assert_eq!(self.post(&path, body).await, StatusCode::ACCEPTED);
        self.wait_deploy(name, last.as_i64().unwrap(), state).await
    }

    pub async fn create_database(&self, name: &str, kind: &str, version: &str) {
        let app = json!({
            "name": name, "database": kind, "version": version, "memory_mb": 256,
        });
        assert_eq!(self.post("/api/apps", app).await, StatusCode::CREATED);
        self.wait_state(name, "running").await;
    }

    pub async fn delete(&self, name: &str) {
        let path = format!("/api/apps/{name}");
        let (status, body) = self.send(Method::DELETE, &path, Value::Null).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
}

/// Asks a database something from another container, like an app would.
fn ask(image: &str, program: &str, args: &[&str]) -> String {
    let run = ["run", "--rm", "--network=plainship", image, program];
    docker(&[&run, args].concat())
}

fn sql(url: &str, query: &str) -> String {
    ask(POSTGRES, "psql", &[url, "-qtAc", query])
}

pub fn redis(url: &str, command: &[&str]) -> String {
    ask(REDIS, "redis-cli", &[&["-u", url], command].concat())
}

pub fn volumes(name: &str) -> usize {
    let filter = format!("name=-{name}-");
    docker(&["volume", "ls", "-q", "--filter", &filter])
        .lines()
        .count()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn a_destroyed_database_comes_back() {
    let storage = Storage::start().await;
    let panel = Panel::start("data");
    panel.set_up().await;
    let name = &format!("db-{}", std::process::id());
    panel.create_database(name, "postgres", "18").await;
    let url = &panel.connection(name).await;

    // Another role, with its own database, belongs in the backup too.
    sql(
        url,
        "CREATE TABLE orders AS SELECT n AS id, 'shirt ' || n AS what FROM generate_series(1, 5000) n",
    );
    sql(url, "CREATE ROLE ana LOGIN PASSWORD 'ana-secret'");
    sql(url, "CREATE DATABASE reports OWNER ana");
    let count = "SELECT count(*) FROM orders";
    let reports = &url
        .replace("postgres:", "ana:")
        .replace("ana://", "postgres://")
        .replace("/app", "/reports");
    let password = url.split([':', '@']).nth(2).unwrap();
    let reports = &reports.replace(password, "ana-secret");
    sql(reports, "CREATE TABLE monthly (total int)");

    // The data outlives the container.
    panel.change(name, "restart", Value::Null, "running").await;
    assert_eq!(sql(url, count), "5000");

    // A storage that does not work is refused, and the secret never comes back.
    let backups = format!("/api/apps/{name}/backups");
    assert_eq!(
        panel.post(&backups, Value::Null).await,
        StatusCode::CONFLICT
    );
    let mut wrong = storage.destination();
    wrong["secret_key"] = json!("not this one");
    let refused = panel.put("/api/backups", wrong).await;
    assert_eq!(refused, StatusCode::UNPROCESSABLE_ENTITY);
    let saved = panel.put("/api/backups", storage.destination()).await;
    assert_eq!(saved, StatusCode::NO_CONTENT);
    assert_eq!(panel.get("/api/backups").await["secret_key"], Value::Null);

    let backup = panel.back_up(name).await;
    assert_eq!(backup["contents"], "2 tables");
    let key = &backup["key"];

    // A restore that cannot work leaves everything as it was.
    let nothing = json!({ "key": "plainship/nothing.postgres.sql.gz" });
    panel
        .change(name, "restore", nothing, "deploy_failed")
        .await;
    assert_eq!(sql(url, count), "5000");
    assert_eq!(volumes(name), 1);

    sql(url, "DROP TABLE orders");
    sql(reports, "DROP TABLE monthly");
    panel
        .change(name, "restore", json!({ "key": key }), "running")
        .await;
    assert_eq!(sql(url, count), "5000");
    assert_eq!(sql(reports, "SELECT count(*) FROM monthly"), "0");
    let crash = &panel.wait_state(name, "running").await["last_crash"];
    assert_eq!(*crash, Value::Null, "being replaced is not a crash");

    // The data from before the restore comes back too, also after another
    // restore.
    let first = panel.get(&backups).await["replaced"][0]["at"].clone();
    panel
        .change(name, "restore", json!({ "key": key }), "running")
        .await;
    assert_eq!(sql(url, count), "5000");
    let replaced = panel.get(&backups).await["replaced"].clone();
    assert_eq!(replaced.as_array().unwrap().len(), 2, "{replaced:#}");
    assert_eq!(replaced[1]["at"], first);
    panel
        .change(name, "restore/undo", json!({ "at": first }), "running")
        .await;
    assert_eq!(sql(url, "SELECT to_regclass('orders') IS NULL"), "t");

    // Another server finds the backup, and has another password.
    let other = Panel::start("data-other");
    other.set_up().await;
    let copy = &format!("copy-{}", std::process::id());
    other.create_database(copy, "postgres", "18").await;
    let saved = other.put("/api/backups", storage.destination()).await;
    assert_eq!(saved, StatusCode::NO_CONTENT);
    let found = other.get(&format!("/api/apps/{copy}/backups/others")).await;
    assert_eq!(found[0]["app"], json!(name));
    assert_eq!(found[0]["key"], *key);
    other
        .change(copy, "restore", json!({ "key": key }), "running")
        .await;
    let copied = &other.connection(copy).await;
    assert_ne!(copied, url);
    assert_eq!(sql(copied, count), "5000");

    // Nothing stays behind.
    other.delete(copy).await;
    panel.delete(name).await;
    assert_eq!((volumes(copy), volumes(name)), (0, 0));
    assert!(containers(name).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn keys_and_files_come_back() {
    let storage = Storage::start().await;
    let panel = Panel::start("files");
    panel.set_up().await;
    let saved = panel.put("/api/backups", storage.destination()).await;
    assert_eq!(saved, StatusCode::NO_CONTENT);

    let cache = &format!("cache-{}", std::process::id());
    let site = &format!("site-{}", std::process::id());
    let app = json!({ "name": site, "image": IMAGE, "memory_mb": 64 });
    assert_eq!(panel.post("/api/apps", app).await, StatusCode::CREATED);
    panel.create_database(cache, "redis", "8").await;
    panel.wait_state(site, "running").await;

    let url = &panel.connection(cache).await;
    let anonymous = &format!("redis://{cache}:6379");
    assert!(redis(anonymous, &["get", "a"]).contains("NOAUTH"));
    assert_eq!(redis(url, &["set", "greeting", "hello"]), "OK");
    let backup = panel.back_up(cache).await;
    assert_eq!(backup["contents"], "1 key");
    assert_eq!(redis(url, &["flushall"]), "OK");
    let key = json!({ "key": backup["key"] });
    panel.change(cache, "restore", key, "running").await;
    assert_eq!(redis(url, &["get", "greeting"]), "hello");
    // Written after the restore, so it proves that saving still works.
    assert_eq!(redis(url, &["set", "after", "yes"]), "OK");
    panel.change(cache, "restart", Value::Null, "running").await;
    assert_eq!(redis(url, &["mget", "greeting", "after"]), "hello\nyes");

    // A folder starts with what the image has there, and keeps what is added.
    let folder = "/usr/share/nginx/html";
    let last = panel.wait_state(site, "running").await["deploy"]["id"].clone();
    let path = format!("/api/apps/{site}/folders");
    assert_eq!(
        panel.put(&path, json!(["data"])).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let shell = |script: &str| docker(&["exec", &containers(site)[0], "sh", "-c", script]);
    // Also when the image does not have it.
    let uploads = "/srv/uploads";
    shell("mkdir /srv/uploads && echo dog > /srv/uploads/2.txt && chown -R nginx /srv/uploads");
    assert_eq!(
        panel.put(&path, json!([folder, uploads])).await,
        StatusCode::ACCEPTED
    );
    panel
        .wait_deploy(site, last.as_i64().unwrap(), "running")
        .await;
    assert_eq!(shell("cat /srv/uploads/2.txt"), "dog");
    assert_eq!(
        shell("stat -c %U /srv/uploads /srv/uploads/2.txt"),
        "nginx\nnginx"
    );
    let last = panel.wait_state(site, "running").await["deploy"]["id"].clone();
    assert_eq!(
        panel.put(&path, json!([folder])).await,
        StatusCode::ACCEPTED
    );
    panel
        .wait_deploy(site, last.as_i64().unwrap(), "running")
        .await;
    assert_eq!(shell("ls /srv"), "");
    shell("mkdir /usr/share/nginx/html/photos && echo cat > /usr/share/nginx/html/photos/1.txt");
    shell("chown -R nginx /usr/share/nginx/html/photos");
    panel.change(site, "deploy", json!({}), "running").await;
    assert_eq!(shell("cat /usr/share/nginx/html/photos/1.txt"), "cat");

    let backup = panel.back_up(site).await;
    assert_eq!(backup["contents"], "3 files");
    shell("rm -r /usr/share/nginx/html/photos");
    let key = json!({ "key": backup["key"] });
    panel.change(site, "restore", key, "running").await;
    assert_eq!(shell("cat /usr/share/nginx/html/photos/1.txt"), "cat");
    let owner = shell("stat -c %U /usr/share/nginx/html/photos/1.txt");
    assert_eq!(owner, "nginx");

    // A folder that the backup does not know keeps what it has.
    let last = panel.wait_state(site, "running").await["deploy"]["id"].clone();
    assert_eq!(
        panel.put(&path, json!([folder, uploads])).await,
        StatusCode::ACCEPTED
    );
    panel
        .wait_deploy(site, last.as_i64().unwrap(), "running")
        .await;
    assert_eq!(shell("cat /srv/uploads/2.txt"), "dog", "it was kept");
    let key = json!({ "key": backup["key"] });
    panel.change(site, "restore", key, "running").await;
    assert_eq!(shell("cat /srv/uploads/2.txt"), "dog");

    // Without its volume, an app does not start as if it was new.
    let container = &containers(site)[0];
    let format = r#"{{range .Mounts}}{{if eq .Destination "/srv/uploads"}}{{.Name}}{{end}}{{end}}"#;
    let volume = &docker(&["inspect", "--format", format, container]);
    docker(&["rm", "-f", container]);
    docker(&["volume", "rm", volume]);
    let last = panel.get(&format!("/api/apps/{site}")).await["deploys"][0]["id"].clone();
    let restart = format!("/api/apps/{site}/restart");
    panel.post(&restart, Value::Null).await;
    panel
        .wait_deploy(site, last.as_i64().unwrap(), "deploy_failed")
        .await;
    let failed = panel.get(&format!("/api/apps/{site}")).await["deploys"][0].clone();
    let error = failed["error"].as_str().unwrap();
    assert!(
        error.contains("The data in /srv/uploads is missing"),
        "{error}"
    );
    let last = failed["id"].as_i64().unwrap();
    assert_eq!(
        panel.put(&path, json!([folder])).await,
        StatusCode::ACCEPTED
    );
    panel.wait_deploy(site, last, "running").await;
    assert_eq!(shell("cat /usr/share/nginx/html/photos/1.txt"), "cat");

    // Days later, what the restore replaced goes away, and what is in use
    // stays. The next backup starts on its own.
    assert_eq!(volumes(cache), 2);
    assert!(volumes(site) > 1);
    let path = format!("/api/apps/{site}/backups");
    let before = panel.get(&path).await["records"].as_array().unwrap().len();
    let later = "UPDATE volumes SET retired_at = 1 WHERE retired_at IS NOT NULL;
                 UPDATE backups SET started_at = started_at - 90000;";
    let changed = std::process::Command::new("sqlite3")
        .args(["-cmd", ".timeout 5000"])
        .arg(panel.data.join("plainship.db"))
        .arg(later)
        .status();
    assert!(changed.unwrap().success());
    for _ in 0..180 {
        let records = panel.get(&path).await["records"].clone();
        if records.as_array().unwrap().len() > before
            && records[0]["status"] == "succeeded"
            && (volumes(site), volumes(cache)) == (1, 1)
        {
            break;
        }
        sleep(Duration::from_millis(500)).await;
    }
    assert_eq!((volumes(site), volumes(cache)), (1, 1));
    let records = panel.get(&path).await["records"].clone();
    assert!(records.as_array().unwrap().len() > before, "{records:#}");
    assert_eq!(records[0]["status"], "succeeded", "{records:#}");
    assert_eq!(shell("cat /usr/share/nginx/html/photos/1.txt"), "cat");

    panel.delete(site).await;
    panel.delete(cache).await;
    assert_eq!((volumes(site), volumes(cache)), (0, 0));
}
