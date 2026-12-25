//! An app of the catalog from one request to a page that opens, and what is
//! left when that does not work: nothing.

use reqwest::redirect::Policy;

use super::*;

impl Panel {
    async fn install(&self, id: &str, body: Value) -> StatusCode {
        self.post(&format!("/api/catalog/{id}"), body).await
    }

    /// Waits until an installation ends, and says how.
    async fn installed(&self, name: &str) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let progress = self.get(&format!("/api/catalog/installs/{name}")).await;
            if progress["status"] != "active" {
                return progress;
            }
            assert!(Instant::now() < deadline, "{name} takes too long");
            sleep(Duration::from_millis(300)).await;
        }
    }

    async fn details(&self, name: &str) -> Value {
        self.get(&format!("/api/apps/{name}")).await
    }

    async fn delete_at(&self, path: &str) {
        let (status, body) = self.send(Method::DELETE, path, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{path}: {body}");
    }
}

fn volumes(app: &str) -> Vec<String> {
    docker(&["volume", "ls", "--format", "{{.Name}}"])
        .lines()
        .filter(|name| name.contains(app))
        .map(str::to_owned)
        .collect()
}

/// Asks until the answer has this status. Certificates take a moment.
async fn answer(visitor: &Client, url: &str, status: u16) -> reqwest::Response {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let answer = visitor.get(url).send().await;
        if let Ok(answer) = answer
            && answer.status() == status
        {
            return answer;
        }
        assert!(Instant::now() < deadline, "{url} never answered {status}");
        sleep(Duration::from_millis(300)).await;
    }
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_app_of_the_catalog_with_its_database_and_a_second_domain() {
    let mut panel = Panel::start("catalog");
    let app = format!("e2e-cat-{}", std::process::id());
    let domain = format!("{app}.localhost");
    let www = format!("www.{domain}");
    panel.set_up().await;

    let body = json!({ "name": app, "domain": domain });
    assert_eq!(
        panel.install("listmonk", body.clone()).await,
        StatusCode::ACCEPTED
    );
    // It is there at once, and nothing else can change it.
    let status = panel.install("listmonk", body).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let progress = panel.installed(&app).await;
    assert_eq!(progress["status"], "succeeded", "{progress}");
    let overview = panel
        .wait("both to run", |overview| {
            [app.clone(), format!("{app}-db")]
                .iter()
                .all(|name| find(overview, name).is_some_and(|app| app["state"] == "running"))
        })
        .await;
    let running = find(&overview, &app).unwrap();
    assert_eq!(running["catalog"], "listmonk");
    assert_eq!(running["folders"], json!(["/listmonk/uploads"]));
    // One deploy, and not one for each thing that was configured.
    let details = panel.details(&app).await;
    assert_eq!(details["deploys"].as_array().unwrap().len(), 1);

    let main = visitor(&panel, &domain);
    let base = format!("https://{domain}:{}", panel.https_port);
    let page = answer(&main, &format!("{base}/admin/login"), 200).await;
    assert!(page.text().await.unwrap().contains("listmonk"));

    // Another domain that leads to the first one, and then the opposite.
    let domains = format!("/api/apps/{app}/domains");
    let second = json!({ "domain": www, "redirect_to": domain });
    assert_eq!(panel.post(&domains, second).await, StatusCode::CREATED);
    let client = |domain: &str| {
        Client::builder()
            .resolve(domain, SocketAddr::from(([127, 0, 0, 1], panel.https_port)))
            .tls_danger_accept_invalid_certs(true)
            .redirect(Policy::none())
            .build()
            .unwrap()
    };
    let (from_www, from_main) = (client(&www), client(&domain));
    let www_base = format!("https://{www}:{}", panel.https_port);
    let page = "/a%20b/c?d=e&f=%2F";
    let location = |answer: &reqwest::Response| {
        let location = answer.headers()["location"].to_str().unwrap();
        location.to_owned()
    };
    let moved = answer(&from_www, &format!("{www_base}{page}"), 308).await;
    assert_eq!(location(&moved), format!("{base}{page}"));

    let swap = json!({ "redirect_to": www });
    let path = format!("{domains}/{domain}");
    let (status, _) = panel.send(Method::PUT, &path, swap).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let moved = answer(&from_main, &format!("{base}{page}"), 308).await;
    assert_eq!(location(&moved), format!("{www_base}{page}"));
    answer(&from_www, &format!("{www_base}/admin/login"), 200).await;
    // The one that opens the app comes first.
    let details = panel.details(&app).await;
    assert_eq!(details["domains"][0]["name"], www.as_str());
    assert_eq!(details["domains"][1]["redirect_to"], www.as_str());

    let itself = json!({ "redirect_to": domain });
    let (status, _) = panel.send(Method::PUT, &path, itself).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let nowhere = json!({ "redirect_to": "elsewhere.localhost" });
    let (status, _) = panel.send(Method::PUT, &path, nowhere).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Without its target, the first one opens the app again.
    panel.delete_at(&format!("{domains}/{www}")).await;
    answer(&from_main, &format!("{base}/admin/login"), 200).await;

    panel.delete_at(&format!("/api/apps/{app}/steps")).await;
    panel
        .wait("the first steps to go", |overview| {
            find(overview, &app).is_some_and(|app| app["catalog"].is_null())
        })
        .await;
    panel.delete_at(&format!("/api/apps/{app}")).await;
    panel.delete_at(&format!("/api/apps/{app}-db")).await;
    assert!(volumes(&app).is_empty());
    remove_proxy(&mut panel);
    std::fs::remove_dir_all(&panel.data).unwrap();
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_installation_that_does_not_end_leaves_nothing() {
    let mut panel = Panel::start("catalog-undo");
    let app = format!("e2e-undo-{}", std::process::id());
    let database = format!("{app}-db");
    let domain = format!("{app}.localhost");
    panel.set_up().await;
    let body = json!({ "name": app, "domain": domain });

    // Something with the name that its database would get stays as it is.
    let mine = json!({ "name": database, "image": IMAGE, "memory_mb": 64 });
    assert_eq!(panel.post("/api/apps", mine).await, StatusCode::CREATED);
    panel.wait_state(&database, "running").await;
    let status = panel.install("listmonk", body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = panel
        .send(Method::GET, &format!("/api/apps/{app}"), Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(containers(&database).len(), 1);

    // So does an app that has the domain.
    let domains = format!("/api/apps/{database}/domains");
    let add = json!({ "domain": domain });
    assert_eq!(panel.post(&domains, add).await, StatusCode::CREATED);
    let other = json!({ "name": format!("{app}-2"), "domain": domain });
    let status = panel.install("listmonk", other).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        panel.details(&database).await["domains"][0]["name"],
        domain.as_str()
    );
    panel.delete_at(&format!("/api/apps/{database}")).await;

    // Canceled while the database starts.
    assert_eq!(
        panel.install("listmonk", body.clone()).await,
        StatusCode::ACCEPTED
    );
    panel
        .wait("the database to begin", |overview| {
            find(overview, &app).is_some_and(|app| app["step"] == "database")
                && find(overview, &database).is_some()
        })
        .await;
    let cancel = format!("/api/apps/{app}/cancel");
    assert_eq!(panel.post(&cancel, json!({})).await, StatusCode::ACCEPTED);
    let progress = panel.installed(&app).await;
    assert_eq!(progress["status"], "failed", "{progress}");
    let gone =
        |overview: &Value| find(overview, &app).is_none() && find(overview, &database).is_none();
    panel.wait("both to be gone", gone).await;
    assert!(containers(&app).is_empty() && containers(&database).is_empty());
    assert!(volumes(&app).is_empty());

    // The panel ends in the middle, and the next one finishes the cleaning.
    assert_eq!(panel.install("listmonk", body).await, StatusCode::ACCEPTED);
    panel
        .wait("the database to begin again", |overview| {
            find(overview, &database).is_some_and(|app| app["step"] == "checking")
        })
        .await;
    panel.process.kill().unwrap();
    panel.process.wait().unwrap();
    let data = panel.data.clone();
    drop(panel);
    let mut panel = Panel::start_with(data, None);
    panel.sign_in().await;
    panel.wait("the leftovers to be gone", gone).await;
    assert!(containers(&app).is_empty() && containers(&database).is_empty());
    assert!(volumes(&app).is_empty());
    let progress = panel.installed(&app).await;
    assert_eq!(progress["status"], "failed", "{progress}");

    remove_proxy(&mut panel);
    std::fs::remove_dir_all(&panel.data).unwrap();
}
