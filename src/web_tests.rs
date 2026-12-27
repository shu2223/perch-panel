//! Drive the same router as a browser. No Docker daemon or host sampling is needed.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

const TOKEN: &str = "test-only-key-used-for-auth-in-unit-tests";
const HOST: &str = "127.0.0.1:8787";
const ORIGIN: &str = "http://127.0.0.1:8787";

fn panel(demo: bool) -> Router {
    let gate = Arc::new(Gate::new(8787, TOKEN.into(), None).unwrap());
    let simulation = demo.then(crate::demo::Demo::default);
    let node = Arc::new(Node {
        reading: Arc::new(RwLock::new(Reading::new(demo::host(0)))),
        history: if let Some(sim) = &simulation {
            Arc::new(RwLock::new(History::preview(&sim.snapshot().services)))
        } else {
            Default::default()
        },
        simulation: simulation.map(Mutex::new),
        writes: Default::default(),
    });
    router(App {
        gate,
        node,
        studio: Arc::new(k8s::Studio::new(demo)),
        port: 8787,
    })
}
async fn send(app: &Router, url: &str, form: Option<&str>, origin: &str, cookie: &str) -> Response {
    let req = Request::builder()
        .uri(url)
        .method(if form.is_some() { "POST" } else { "GET" })
        .header(header::HOST, HOST)
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.unwrap_or_default().to_owned()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}
async fn body(r: Response) -> String {
    String::from_utf8(to_bytes(r.into_body(), 1024 * 1024).await.unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn auth_required_for_host_and_docker_and_revoked_on_logout() {
    let app = panel(false);
    let form = format!("token={TOKEN}");
    for url in [
        "/",
        "/system",
        "/docker",
        "/docker/new",
        "/docker/c/a",
        "/k8s",
        "/k8s/default/pods/web/logs/nginx",
    ] {
        let r = send(&app, url, None, ORIGIN, "").await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(r.headers()[header::LOCATION], "/login");
    }
    let r = send(&app, "/login", Some(&form), "https://other.test", "").await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = send(&app, "/login", Some(&form), ORIGIN, "").await;
    let session = r.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(session.contains("HttpOnly") && session.contains("SameSite=Strict"));
    let cookie = session.split(';').next().unwrap();
    let home = send(&app, "/", None, ORIGIN, cookie).await;
    assert_eq!(home.status(), StatusCode::OK);
    assert_eq!(home.headers()[header::REFERRER_POLICY], "same-origin");
    assert!(!body(home).await.contains(TOKEN));
    send(&app, "/logout", Some(""), ORIGIN, cookie).await;
    assert_eq!(
        send(&app, "/", None, ORIGIN, cookie).await.status(),
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn demo_writes_are_explicit_local_and_persist_across_views() {
    let app = panel(true);
    let url = "/docker/new/nginx";
    let preview = "name=test-web&port=8080";
    let commit = format!("{preview}&confirm=yes");
    assert!(
        body(send(&app, url, Some(preview), ORIGIN, "").await)
            .await
            .contains("确认部署")
    );
    let bad = send(&app, url, Some(&commit), "null", "").await;
    assert_eq!(bad.status(), StatusCode::FORBIDDEN);
    assert!(
        !body(send(&app, "/docker", None, ORIGIN, "").await)
            .await
            .contains("test-web")
    );
    let created = send(&app, url, Some(&commit), ORIGIN, "").await;
    let path = created.headers()[header::LOCATION].to_str().unwrap();
    assert!(path.starts_with("/docker/c/"));
    let detail = body(send(&app, path, None, ORIGIN, "").await).await;
    assert!(detail.contains("test-web") && detail.contains("127.0.0.1:8080"));
    let stop = format!("{path}/stop");
    send(&app, &stop, None, ORIGIN, "").await;
    assert!(
        body(send(&app, path, None, ORIGIN, "").await)
            .await
            .contains("运行中")
    );
    send(&app, &stop, Some("confirm=yes"), ORIGIN, "").await;
    assert!(
        body(send(&app, path, None, ORIGIN, "").await)
            .await
            .contains("已停止")
    );
}
#[test]
fn escaped_host_and_missing_data() {
    let mut h = demo::host(5);
    h.hostname = "<script>bad()</script>".into();
    h.disk_total = 0;
    let html = ui::dashboard(
        &Reading::new(h),
        &History::default(),
        false,
        Options::default(),
    )
    .0;
    assert!(!html.contains("<script>"));
    assert!(html.contains("部分数据缺失"));
}

#[tokio::test]
async fn monitoring_controls_are_server_rendered_and_keep_filters() {
    let app = panel(true);
    let html = body(
        send(
            &app,
            "/?filter=blog&cols=1&span=15&pause=1",
            None,
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(html.contains("charts single") && html.contains("blog-db-1"));
    assert!(
        !html.contains("grafana")
            && !html.contains("<script")
            && !html.contains("http-equiv=\"refresh\"")
    );
    assert!(html.contains("span=15&amp;cols=2&amp;pause=1&amp;filter=blog"));
    let fleet = body(send(&app, "/systems", None, ORIGIN, "").await).await;
    assert!(fleet.contains("运行中的容器") && fleet.contains("grafana"));
    let results = body(send(&app, "/search?q=blog", None, ORIGIN, "").await).await;
    assert!(results.contains("blog-web-1"));
}
#[tokio::test]
async fn theme_changes_use_a_same_origin_post() {
    let app = panel(true);
    assert_eq!(
        send(&app, "/theme", Some(""), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    let r = send(&app, "/theme", Some(""), ORIGIN, "").await;
    let header = r.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(header.contains("perch_theme=light"));
    let html = body(send(&app, "/system", None, ORIGIN, "perch_theme=light").await).await;
    assert!(html.contains("<html class=\"light\"") && html.contains("切换深色"));
}

const WEB_PREVIEW: &str = "/k8s/default/deployments/web/preview";
const COMMIT: &str = "/k8s/confirm";

async fn preview_ticket(panel: &Router, edit: &str) -> String {
    let review = send(panel, WEB_PREVIEW, Some(edit), ORIGIN, "").await;
    assert_eq!(review.status(), StatusCode::OK);
    let html = body(review).await;
    assert!(html.contains("perch-demo") && html.contains("default"));
    let ticket = html
        .split_once("name=\"ticket\" value=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    format!("ticket={ticket}&confirm=yes")
}

#[tokio::test]
async fn studio_scopes_lists_and_container_logs_to_namespace() {
    let app = panel(true);
    let overview = body(send(&app, "/k8s", None, ORIGIN, "").await).await;
    assert!(overview.contains("CrashLoopBackOff") && overview.contains("80/TCP"));
    assert!(!overview.contains("prometheus:v3") && !overview.contains("<script"));
    let other = body(send(&app, "/k8s?ns=monitoring", None, ORIGIN, "").await).await;
    assert!(other.contains("grafana") && !other.contains("CrashLoopBackOff"));
    let path = "/k8s/default/pods/web-7b9fd68b54-p4c01/logs/metrics";
    let r = send(&app, path, None, ORIGIN, "").await;
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    assert!(body(r).await.contains("GET /metrics"));
    let missing = path.replace("default", "monitoring");
    assert_eq!(
        send(&app, &missing, None, ORIGIN, "").await.status(),
        StatusCode::NOT_FOUND
    );
    for url in [
        "/k8s?ns=a.b",
        "/k8s?ns=..%2Fapps",
        "/k8s/default/pods/a%2Fb/logs/nginx",
        "/k8s/default/pods/web/logs/..",
        "/k8s/-bad/pods/web/logs/nginx",
    ] {
        assert_eq!(
            send(&app, url, None, ORIGIN, "").await.status(),
            StatusCode::BAD_REQUEST,
            "{url}"
        );
    }
}

#[tokio::test]
async fn studio_only_applies_reviewed_changes_once_and_rejects_stale_objects() {
    let app = panel(true);
    let scale = preview_ticket(&app, "op=scale&replicas=0&version=1201").await;
    let restart = preview_ticket(&app, "op=restart&version=1201").await;
    assert_eq!(
        send(&app, COMMIT, Some(&scale), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &app,
            COMMIT,
            Some(scale.split('&').next().unwrap()),
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let original = body(send(&app, "/k8s", None, ORIGIN, "").await).await;
    assert!(original.contains("web-7b9fd68b54-p4c01"));
    let result = send(&app, COMMIT, Some(&scale), ORIGIN, "").await;
    assert_eq!(result.status(), StatusCode::SEE_OTHER);
    let dest = result.headers()[header::LOCATION].to_str().unwrap();
    let after = body(send(&app, dest, None, ORIGIN, "").await).await;
    assert!(after.contains("已提交 default/web") && !after.contains("web-7b9fd68b54-"));
    assert!(
        !body(send(&app, dest, None, ORIGIN, "").await)
            .await
            .contains("已提交")
    );
    for form in [&scale, &restart] {
        assert_eq!(
            send(&app, COMMIT, Some(form), ORIGIN, "").await.status(),
            StatusCode::CONFLICT
        );
    }
    assert_eq!(
        send(
            &app,
            WEB_PREVIEW,
            Some("op=restart&version=1202"),
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn studio_checks_actions_bounds_and_object_version_before_preview() {
    let app = panel(true);
    for form in [
        "op=delete&version=1201",
        "op=scale&replicas=-1&version=1201",
        "op=scale&replicas=101&version=1201",
        "op=scale&replicas=2&version=1201",
        "op=restart&replicas=1&version=1201",
    ] {
        assert_eq!(
            send(&app, WEB_PREVIEW, Some(form), ORIGIN, "")
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        send(
            &app,
            WEB_PREVIEW,
            Some("op=restart&version=1199"),
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(
            &panel(false),
            COMMIT,
            Some("ticket=no&confirm=yes"),
            ORIGIN,
            ""
        )
        .await
        .headers()[header::LOCATION],
        "/login"
    );
    let restart = preview_ticket(&app, "op=restart&version=1201").await;
    let submitted = send(&app, COMMIT, Some(&restart), ORIGIN, "").await;
    assert_eq!(submitted.status(), StatusCode::SEE_OTHER);
    let updated = body(send(&app, "/k8s", None, ORIGIN, "").await).await;
    assert!(updated.contains("web-7b9fd68b5f-p4c01"));
}
