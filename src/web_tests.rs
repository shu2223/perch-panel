//! Drive the same router as a browser. No Docker daemon or host sampling is needed.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

#[path = "vpn/web_tests.rs"]
mod vpn_tests;

const TOKEN: &str = "test-only-key-used-for-auth-in-unit-tests";
const HOST: &str = "127.0.0.1:8787";
const ORIGIN: &str = "http://127.0.0.1:8787";

fn panel(demo: bool) -> Router {
    router(test_app(demo))
}
pub(crate) fn test_app(demo: bool) -> App {
    let gate = Arc::new(Gate::new(8787, TOKEN.into(), None).unwrap());
    let simulation = demo.then(crate::demo::Demo::default);
    let node = Arc::new(Node {
        records: Default::default(),
        metrics: Default::default(),
        control: Default::default(),
        notices: notify::Notices::new(demo),
        sites: sites::Sites::new(demo, 8787, None),
        jobs: Default::default(),
        ops: ops::Operations::new(demo, 8787).unwrap(),
        files: files::Files::new(demo).unwrap(),
        reading: Arc::new(RwLock::new(Reading::new(demo::host(0)))),
        history: if let Some(sim) = &simulation {
            Arc::new(RwLock::new(History::preview(&sim.snapshot().services)))
        } else {
            Default::default()
        },
        simulation: simulation.map(|s| Arc::new(Mutex::new(s))),
        writes: Default::default(),
    });
    App {
        gate,
        node,
        studio: Arc::new(k8s::Studio::new(demo)),
        port: 8787,
    }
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
        "/search",
        "/search?q=sshd",
        "/system",
        "/backups",
        "/notifications",
        "/system/network",
        "/system/network/vpn/p31",
        "/system/panel",
        "/system/processes/trends",
        "/system/processes/trends/a",
        "/system/processes/trends/a/csv",
        "/system/checks",
        "/system/availability",
        "/system/maintenance",
        "/system/access",
        "/system/access/key",
        "/sites",
        "/docker",
        "/docker/new",
        "/docker/backups/import",
        "/docker/compose/blog/compare",
        "/docker/resources",
        "/docker/c/a",
        "/k8s",
        "/k8s/default/pods/web/logs/nginx",
        "/k8s/default/resources",
        "/k8s/default/yaml",
        "/files",
        "/files/download?path=doc",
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
    assert!(path.starts_with("/docker/jobs/"));
    tokio::task::yield_now().await;
    let task = body(send(&app, path, None, ORIGIN, "").await).await;
    assert!(task.contains("模拟部署完成"));
    let id = task
        .split_once("href=\"/docker/c/")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let path = &format!("/docker/c/{id}");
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
    let overview = body(send(&app, "/", None, ORIGIN, "").await).await;
    assert!(overview.contains("主机资源正常"));
    assert!(overview.contains("容器 6/8 运行中"));
    assert!(!overview.contains("异常退出"));
}
#[tokio::test]
async fn deployment_explains_local_access_and_keeps_choices_on_return() {
    let app = panel(true);
    let route = "/docker/new/nginx";
    let page = body(send(&app, route, None, ORIGIN, "").await).await;
    for term in [
        "英文",
        "127.0.0.1",
        "不对公网开放",
        "峰值",
        "预留",
        "退出",
        "如何选",
    ] {
        assert!(page.contains(term), "{term}");
    }
    assert!(!page.contains("<script"));
    assert!(page.contains("512 MiB · 整机 6.25%"));
    let over = body(
        send(
            &app,
            route,
            Some("name=my-web&port=8319&memory=16384"),
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(over.contains("超过主机的物理内存"));
    let values = "name=my-web&port=8319&cpu=50&memory=512&confirm=edit";
    let edit = body(send(&app, route, Some(values), ORIGIN, "").await).await;
    assert!(edit.contains("预览部署") && edit.contains("my-web") && edit.contains("8319"));
    assert!(edit.contains("value=\"50\" selected") && edit.contains("value=\"512\" selected"));
    let bad = body(
        send(
            &app,
            route,
            Some("name=oops!&port=8319&cpu=50&memory=512"),
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(
        bad.contains("名称须") && bad.contains("oops!") && bad.contains("value=\"512\" selected")
    );
}

#[tokio::test]
async fn deployment_checks_resource_choices_before_accepting_a_job() {
    let app = panel(true);
    let route = "/docker/new/nginx";
    let deploy = async |s: &str| send(&app, route, Some(s), ORIGIN, "").await;
    for fields in [
        "cpu=35&memory=128",
        "cpu=100&memory=127",
        "cpu=600",
        "memory=-1",
        "cpu=50&cpu=100",
        "memory=90000",
    ] {
        let r = deploy(&format!("name=limited&port=8277&{fields}&confirm=yes")).await;
        assert!(r.headers().get(header::LOCATION).is_none());
        assert!(
            !body(send(&app, "/docker", None, ORIGIN, "").await)
                .await
                .contains("limited")
        );
    }
    let form = "name=limited&port=8277&cpu=50&memory=256";
    let preview = body(deploy(form).await).await;
    assert!(preview.contains("0.5 核") && preview.contains("256 MiB"));
    assert_eq!(field(&preview, "cpu"), "50");
    assert_eq!(field(&preview, "memory"), "256");
    let r = deploy(&format!("{form}&confirm=yes")).await;
    tokio::task::yield_now().await;
    let task = body(
        send(
            &app,
            r.headers()[header::LOCATION].to_str().unwrap(),
            None,
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    let id = task
        .split_once("href=\"/docker/c/")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    for suffix in ["", "/app/update"] {
        let html =
            body(send(&app, &format!("/docker/c/{id}{suffix}"), None, ORIGIN, "").await).await;
        assert!(html.contains("0.5 核") && html.contains("256 MiB"));
    }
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
        maud::html! {},
        Default::default(),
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
async fn directory_and_search_survive_missing_docker_and_stale_samples() {
    let state = test_app(false);
    let app = router(state.clone());
    let form = format!("token={TOKEN}");
    let r = send(&app, "/login", Some(&form), ORIGIN, "").await;
    let cookie = r.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let directory = body(send(&app, "/search?q=%20", None, ORIGIN, cookie).await).await;
    assert!(directory.contains("常用搜索") && !directory.contains("未搜索容器"));
    assert!(!directory.contains("常用入口") && !directory.contains("└"));
    assert!(directory.contains("服务器设置") && directory.contains("管理中心"));
    assert!(!directory.contains("多机演示"));
    assert_eq!(directory.matches("role=\"search\"").count(), 1);
    assert_eq!(directory.matches("class=\"item\"").count(), 0);
    let search = "/search?q=3155";
    let found = body(send(&app, search, None, ORIGIN, cookie).await).await;
    assert!(found.contains("/system/processes/3155") && found.contains("demo-worker"));
    assert!(!found.contains("/terminate") && !found.contains(TOKEN));
    state.node.reading.write().unwrap().sampled -= std::time::Duration::from_secs(12);
    let stale = body(send(&app, search, None, ORIGIN, cookie).await).await;
    assert!(stale.contains("未搜索进程") && !stale.contains("/system/processes/3155"));
    let long = body(
        send(
            &app,
            &format!("/search?q={}", "a".repeat(65)),
            None,
            ORIGIN,
            cookie,
        )
        .await,
    )
    .await;
    assert!(long.contains("搜索内容过长"));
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

#[tokio::test]
async fn center_can_lower_then_restore_management_access() {
    let app = panel(true);
    let home = body(send(&app, "/", None, ORIGIN, "").await).await;
    assert!(home.contains("/center/access") && home.contains("标准权限"));
    let op = "/system/services/system/demo-web.service/restart";
    for (old, new, expected) in [
        ("standard", "full", "完全权限"),
        ("full", "read", "只读权限"),
        ("read", "standard", "标准权限"),
    ] {
        let form = format!("from={old}&level={new}&confirm=yes");
        let res = send(&app, "/center/access", Some(&form), ORIGIN, "").await;
        assert_eq!(res.status(), StatusCode::SEE_OTHER);
        let overview = body(send(&app, "/fleet", None, ORIGIN, "").await).await;
        assert!(overview.contains(expected));
        if new == "read" {
            assert_eq!(
                send(&app, op, Some("confirm=yes&stamp=1"), ORIGIN, "")
                    .await
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
    }
    assert_eq!(
        send(&app, op, Some("confirm=yes&stamp=1"), ORIGIN, "")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn identity_changes_require_confirmation_and_the_current_center() {
    let app = panel(true);
    for (url, form, origin) in [
        (
            "/center/access",
            "from=standard&level=full&confirm=no",
            ORIGIN,
        ),
        (
            "/center/access",
            "from=standard&level=full&confirm=yes",
            "null",
        ),
        ("/center/access", "from=read&level=full&confirm=yes", ORIGIN),
        (
            "/nodes/jp/center/access",
            "from=standard&level=full&confirm=yes",
            ORIGIN,
        ),
    ] {
        assert!(
            send(&app, url, Some(form), origin, "")
                .await
                .status()
                .is_client_error()
        );
    }
    assert!(
        body(send(&app, "/", None, ORIGIN, "").await)
            .await
            .contains("标准权限")
    );
}

#[tokio::test]
async fn ignore_then_archive_a_single_failure() {
    let app = panel(true);
    let unit = "/system/services/system/demo-web.service";
    let submit = format!("{unit}/incident");
    let initial = body(send(&app, unit, None, ORIGIN, "").await).await;
    assert!(initial.contains("失败原因") && initial.contains("无法连接上游"));
    for (action, status) in [
        ("ignore", StatusCode::SEE_OTHER),
        ("archive", StatusCode::SEE_OTHER),
        ("archive", StatusCode::CONFLICT),
    ] {
        let form = format!("incident=demo-1&op={action}&confirm=yes");
        assert_eq!(
            send(&app, &submit, Some(&form), ORIGIN, "").await.status(),
            status
        );
        for path in ["/", "/fleet/alerts"] {
            assert!(
                !body(send(&app, path, None, ORIGIN, "").await)
                    .await
                    .contains("系统服务失败")
            );
        }
        if action == "ignore" {
            assert!(
                body(send(&app, unit, None, ORIGIN, "").await)
                    .await
                    .contains("本次已忽略")
            );
        }
    }
    let history = body(send(&app, "/system/services/history", None, ORIGIN, "").await).await;
    assert!(history.contains("已清除失败标记") && history.contains("无法连接上游"));
    let after = body(send(&app, unit, None, ORIGIN, "").await).await;
    assert!(after.contains("inactive") && !after.contains("Started demo-web"));
}

#[tokio::test]
async fn service_incident_to_recovery_is_visible_across_pages() {
    let app = panel(true);
    let detail = "/system/services/system/demo-web.service";
    let op = format!("{detail}/restart");
    let overview = body(send(&app, "/", None, ORIGIN, "").await).await;
    assert!(overview.contains("1 项系统服务失败") && overview.contains(detail));
    let initial = body(send(&app, detail, None, ORIGIN, "").await).await;
    assert!(initial.contains("exit-code") && initial.contains("未收到有效"));
    let confirm = body(send(&app, &op, None, ORIGIN, "").await).await;
    assert!(confirm.contains("确认重启"));
    let post = Some("confirm=yes&stamp=1");
    assert_eq!(
        send(&app, &op, post, "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &app,
            "/system/services/system/ssh.service/stop",
            post,
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, &op, Some("confirm=no&stamp=1"), ORIGIN, "")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, &op, post, ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        send(&app, &op, post, ORIGIN, "").await.status(),
        StatusCode::CONFLICT
    );
    let done = body(send(&app, detail, None, ORIGIN, "").await).await;
    assert!(done.contains("HTTP 200"));
    assert!(
        !body(send(&app, "/", None, ORIGIN, "").await)
            .await
            .contains("系统服务失败")
    );
    let recorded = body(send(&app, "/system/logs?source=panel", None, ORIGIN, "").await).await;
    assert!(recorded.contains("重启 demo-web.service"));
}

#[tokio::test]
async fn process_and_storage_are_scoped_and_use_real_confirmation() {
    let app = panel(true);
    let proc = body(send(&app, "/system/processes?sort=memory", None, ORIGIN, "").await).await;
    assert!(proc.find("demo-worker").unwrap() < proc.find("mariadbd").unwrap());
    let op = "/system/processes/3155/terminate";
    assert_eq!(
        send(&app, "/system/processes/1/terminate", None, ORIGIN, "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let post = Some("confirm=yes&stamp=1");
    assert_eq!(
        send(&app, op, post, "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, op, Some("confirm=yes&stamp=42"), ORIGIN, "")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(&app, op, post, ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        send(&app, op, post, ORIGIN, "").await.status(),
        StatusCode::CONFLICT
    );
    assert!(
        !body(send(&app, "/system/processes", None, ORIGIN, "").await)
            .await
            .contains("demo-worker")
    );
    let scan = "/system/storage";
    assert_eq!(
        send(&app, scan, Some("root=/home/../etc"), ORIGIN, "")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(
        body(send(&app, scan, Some("root=%2Fvar"), ORIGIN, "").await)
            .await
            .contains("/var/lib")
    );
    assert_eq!(
        send(&app, "/system/logs?unit=-o", None, ORIGIN, "")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn all_host_operations_require_login() {
    let app = panel(false);
    for path in [
        "/sites",
        "/sites/new",
        "/docker/jobs",
        "/docker/compose/blog/start",
        "/docker/c/1/remove",
        "/docker/c/1/app/update",
        "/docker/c/1/resources",
        "/backups/trim",
        "/sites/certificates",
        "/docker/volumes/volume/restore",
        "/system/services",
        "/system/processes",
        "/system/storage",
        "/system/logs",
        "/system/services/system/ssh.service/stop",
    ] {
        for form in [None, Some("confirm=yes&stamp=1")] {
            let r = send(&app, path, form, ORIGIN, "").await;
            assert_eq!(r.status(), StatusCode::SEE_OTHER);
            assert_eq!(r.headers()[header::LOCATION], "/login");
        }
    }
}

fn field<'a>(text: &'a str, key: &str) -> &'a str {
    text.split_once(&format!("name=\"{key}\" value=\""))
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

#[tokio::test]
async fn browser_file_workflow_preserves_content_and_blocks_stale_saves() {
    let app = panel(true);
    let edit = "/files/edit?path=app.conf";
    let file = "/files/download?path=app.conf";
    let get = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let before = get(file).await;
    let form = get(edit).await;
    let stamp = field(&form, "stamp");
    let text = format!("\n<demo> & 中文{}\n", "a".repeat(5000));
    let save = format!("path=app.conf&stamp={stamp}&content={}", ops::encode(&text));
    assert_eq!(
        send(&app, "/files/edit", Some(&save), "null", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, "/files/edit", Some(&save), ORIGIN, "")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    let stale = send(&app, "/files/edit", Some(&save), ORIGIN, "").await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let draft = body(stale).await;
    assert!(
        draft.contains("未提交的草稿")
            && draft.contains("spellcheck=\"false\">\n\n&lt;demo&gt;")
            && !draft.contains("<demo>")
    );
    assert_eq!(get(file).await, text);
    assert!(get(edit).await.contains("&lt;demo&gt; &amp;"));
    let history = get("/files/history").await;
    let rev = field(&history, "rev");
    assert!(history.contains(&format!("/files/history/compare?path=&amp;rev={rev}")));
    assert!(!get("/files/item?path=app.conf").await.contains("查看差异"));
    assert_eq!(
        get(&format!("/files/download?path=&rev={rev}")).await,
        before
    );
    let comparison = get(&format!("/files/history/compare?path=&rev={rev}")).await;
    assert!(
        comparison.contains("版本差异")
            && comparison.contains("&lt;demo&gt;")
            && !comparison.contains("<demo>")
    );
    assert_eq!(
        field(&comparison, "revision_stamp"),
        field(&history, "revision_stamp")
    );
    let wrong = format!(
        "path=&action=recover&stamp={}&rev={rev}&revision_stamp=bad&confirm=yes",
        field(&history, "stamp")
    );
    assert_eq!(
        send(&app, "/files/change", Some(&wrong), ORIGIN, "")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(get(file).await, text);
    let restore = format!(
        "path=&action=recover&stamp={}&rev={rev}&revision_stamp={}&confirm=yes",
        field(&history, "stamp"),
        field(&history, "revision_stamp")
    );
    assert_eq!(
        send(&app, "/files/change", Some(&restore), ORIGIN, "")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(get(file).await, before);
    let events = get("/system/logs?source=panel").await;
    assert!(events.contains("恢复版本") && !events.contains("app.conf"));
}

#[tokio::test]
async fn files_reject_private_paths_and_unconfirmed_actions() {
    let app = panel(true);
    for path in [
        "/files?path=..",
        "/files/edit?path=%2Fetc%2Fos-release",
        "/files?path=.perch-history",
        "/files/download?rev=..%2Ff",
        "/files/history?path=website%2F..",
    ] {
        assert_eq!(
            send(&app, path, None, ORIGIN, "").await.status(),
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    let item = body(send(&app, "/files/item?path=app.conf", None, ORIGIN, "").await).await;
    let stamp = field(&item, "stamp");
    for args in [
        "action=trash",
        "action=chmod&target=777&confirm=yes",
        "action=move&target=..%2Fx",
        "action=copy&target=.key",
    ] {
        let form = format!("path=app.conf&stamp={stamp}&{args}");
        assert_eq!(
            send(&app, "/files/change", Some(&form), ORIGIN, "")
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let r = send(
        &app,
        "/files/download?path=website%2Findex.html",
        None,
        ORIGIN,
        "",
    )
    .await;
    assert_eq!(
        r.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        r.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename*=UTF-8''index.html"
    );
    assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
}

#[tokio::test]
async fn upload_is_create_only_and_zip_extraction_never_replaces_a_directory() {
    let app = panel(true);
    let upload = async |name: &str| {
        let data = format!(
            "--perch\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: text/plain\r\n\r\nfirst\nsecond\r\n--perch--\r\n"
        );
        let req = Request::post("/files/upload?path=uploads")
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=perch")
            .body(Body::from(data))
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    };
    assert_eq!(upload("文件 1.txt").await, StatusCode::SEE_OTHER);
    assert_eq!(upload("文件 1.txt").await, StatusCode::CONFLICT);
    assert_eq!(upload(".secret").await, StatusCode::BAD_REQUEST);
    let change = async |from: &str, action: &str, to: &str| {
        let view =
            body(send(&app, &format!("/files/item?path={from}"), None, ORIGIN, "").await).await;
        let form = format!(
            "action={action}&path={from}&target={to}&stamp={}",
            field(&view, "stamp")
        );
        send(&app, "/files/change", Some(&form), ORIGIN, "")
            .await
            .status()
    };
    assert_eq!(
        change("uploads", "pack", "archive.zip").await,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        change("archive.zip", "extract", "reports").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        change("archive.zip", "extract", "copy").await,
        StatusCode::SEE_OTHER
    );
    let path = format!(
        "/files/download?path={}",
        ops::encode("copy/uploads/文件 1.txt")
    );
    assert_eq!(
        body(send(&app, &path, None, ORIGIN, "").await).await,
        "first\nsecond"
    );
}

async fn job_result(app: &Router, route: &str, form: &str) -> String {
    let start = send(app, route, Some(form), ORIGIN, "").await;
    assert_eq!(start.status(), StatusCode::SEE_OTHER, "{route}");
    let task = start.headers()[header::LOCATION].to_str().unwrap();
    assert!(task.starts_with("/docker/jobs/"));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::task::yield_now().await;
            let page = body(send(app, task, None, ORIGIN, "").await).await;
            if !page.contains("正在执行") {
                return page;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("job timeout {route}"))
}
fn task_container(task: &str) -> String {
    let id = task
        .split_once("href=\"/docker/c/")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    format!("/docker/c/{id}")
}
#[tokio::test]
async fn resource_audit_is_read_only_and_keeps_idle_containers_visible() {
    let app = panel(true);
    let path = "/docker/resources";
    let get = async |q: &str| send(&app, &format!("{path}?{q}"), None, ORIGIN, "").await;
    let unused = body(get("usage=unlinked").await).await;
    for name in ["archive_old", "nginx:stable", "migration_private"] {
        assert!(unused.contains(name), "{name}");
    }
    for name in ["redis_data", ">bridge<", ">none<", ">host<"] {
        assert!(!unused.contains(name), "{name}");
    }
    let idle = body(get("kind=volume&usage=idle&q=redis").await).await;
    assert!(idle.contains("redis-cache") && idle.contains("redis_data"));
    assert!(!idle.contains("archive_old"));
    assert_eq!(get("kind=oops").await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(get("usage=oops").await.status(), StatusCode::BAD_REQUEST);
    // A Compose project link can contain a full 128-character name.
    assert_eq!(
        get(&format!("q={}", "x".repeat(128))).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        get(&format!("q={}", "x".repeat(129))).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, path, Some(""), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, path, Some(""), ORIGIN, "").await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}
#[tokio::test]
async fn application_update_rollback_remove_and_reuse_original_volume() {
    let app = panel(true);
    let submit = "name=reader&port=8040&confirm=yes";
    let created = job_result(&app, "/docker/new/freshrss", submit).await;
    let first = task_container(&created);
    let volume = format!("perch-reader-{}", &first["/docker/c/".len()..][..16]);
    let restore = format!("/docker/volumes/{volume}/restore");
    let view = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let change =
        async |path: &str, form: &str| send(&app, path, Some(form), ORIGIN, "").await.status();
    assert!(view(&first).await.contains(&volume));
    assert!(
        view(&format!("{first}/app/check"))
            .await
            .contains("HTTP 200")
    );
    assert!(!view(&restore).await.contains("确认重装"));
    let update = format!("{first}/app/update");
    assert_ne!(
        change(&update, "name=reader&confirm=yes&ack=no").await,
        StatusCode::SEE_OTHER
    );
    let form = "name=reader&confirm=yes&ack=yes&rebuild=yes";
    let next = task_container(&job_result(&app, &update, form).await);
    assert_ne!(next, first);
    assert!(view(&next).await.contains(&volume));
    assert_ne!(
        change(&format!("{first}/start"), "confirm=yes").await,
        StatusCode::SEE_OTHER
    );
    let back = job_result(&app, &format!("{next}/app/rollback"), form).await;
    assert_eq!(task_container(&back), first);
    let delete = format!("{next}/remove");
    assert_ne!(
        change(&delete, "name=other&confirm=yes").await,
        StatusCode::SEE_OTHER
    );
    let retired = format!(
        "name=perch-prev-{}&confirm=yes",
        &next["/docker/c/".len()..][..16]
    );
    assert_eq!(change(&delete, &retired).await, StatusCode::SEE_OTHER);
    assert_ne!(
        change(&format!("{first}/remove"), submit).await,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        change(&format!("{first}/stop"), "confirm=yes").await,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        change(&format!("{first}/remove"), submit).await,
        StatusCode::SEE_OTHER
    );
    assert!(view(&restore).await.contains("确认重装"));
    let retained = view("/docker/resources?kind=volume&usage=retained").await;
    assert!(retained.contains(&restore) && retained.contains("用此卷重装"));
    assert!(
        !view("/docker/resources?usage=unlinked")
            .await
            .contains(&volume)
    );
    let new = task_container(&job_result(&app, &restore, "confirm=yes&port=8041").await);
    let last = view(&new).await;
    assert!(last.contains(&volume) && last.contains("127.0.0.1:8041"));
}
const COMPARE: &str = "/docker/compose/blog/compare";
async fn compose_input(app: &Router, doc: &str, filename: bool, origin: &str) -> Response {
    let extra = if filename {
        r#"; filename="hidden-demo.yml""#
    } else {
        ""
    };
    let payload = format!(
        "--perch\r\nContent-Disposition: form-data; name=\"config\"{extra}\r\n\r\n{doc}\r\n--perch--\r\n"
    );
    let req = Request::post(COMPARE)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, origin)
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=perch")
        .body(Body::from(payload))
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}

#[tokio::test]
async fn compose_preview_is_read_only_preserves_project_and_omits_private_fields() {
    let app = panel(true);
    let stop = "/docker/compose/blog/stop";
    let before = body(send(&app, stop, None, ORIGIN, "").await).await;
    let form = body(send(&app, COMPARE, None, ORIGIN, "").await).await;
    assert!(form.contains("预览配置差异") && form.contains("预览文件差异"));
    let input = r#"
name: blog
services:
  db: {image: "mariadb:11.4", volumes: ["db:/var/lib/mysql"]}
  web:
    image: "wordpress:6-apache"
    environment: {TOKEN: private-demo}
    command: "private-demo"
    ports: ["0.0.0.0:8089:80"]
    volumes: ["shared:/site", "scratch:/var/www/html", "external:/lost"]
    depends_on: [db]
volumes:
  db:
  shared: {name: redis_data}
  scratch: {}
  external: {external: true}
"#;
    for upload in [true, false] {
        let r = compose_input(&app, input, upload, ORIGIN).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        let page = body(r).await;
        for phrase in [
            "/system/network?q=8089&amp;protocol=tcp",
            "只读预览",
            "127.0.0.1:8088",
            "0.0.0.0:8089",
            "四项一致",
            "blog_scratch",
            "可能使用空卷",
            "其他项目或容器",
            "外部卷",
            "挂载需要复核",
            "非回环",
        ] {
            assert!(page.contains(phrase), "{phrase}");
        }
        for private in [
            "private-demo",
            "hidden-demo.yml",
            "TOKEN",
            "/blog/start",
            "/blog/stop",
            "<textarea",
        ] {
            assert!(!page.contains(private), "{private}");
        }
        assert_eq!(
            page.matches("class=\"panel os-panel compose-entry\"")
                .count(),
            2
        );
    }
    let after = body(send(&app, stop, None, ORIGIN, "").await).await;
    assert_eq!(field(&before, "stamp"), field(&after, "stamp"));
    assert_eq!(
        compose_input(&app, input, true, "null").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        compose_input(&panel(false), input, true, ORIGIN)
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn compose_bad_input_is_discarded_and_never_has_side_effects() {
    let app = panel(true);
    for text in [
        "services: {bad: {image: private-demo, image: secret}}",
        "name: private-demo\nservices: {a: {image: x}}",
        "services: [private-demo",
        "services: {a: {image: ok}}\r\n--perch\r\nContent-Disposition: form-data; name=\"config\"\r\n\r\nprivate-demo",
        &"x".repeat(65537),
        &"x".repeat(100000),
    ] {
        let r = compose_input(&app, text, true, ORIGIN).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let msg = body(r).await;
        assert!(
            msg.contains("role=\"alert\"")
                && !msg.contains("private-demo")
                && !msg.contains("hidden-demo")
        );
    }
    let valid = format!(
        "services: {{a: {{image: alpine}}}}\n# {}",
        "n".repeat(10000)
    );
    let page = body(compose_input(&app, &valid, false, ORIGIN).await).await;
    assert!(page.contains("仅配置有") && page.contains("仅主机有") && !page.contains("nnnnnnnn"));
}

#[tokio::test]
async fn compose_plan_checks_members_and_refuses_stale_requests() {
    let app = panel(true);
    let group = "/docker/compose/blog";
    let stop = format!("{group}/stop");
    let page = body(send(&app, &stop, None, ORIGIN, "").await).await;
    assert!(page.find("blog-web-1").unwrap() < page.find("blog-db-1").unwrap());
    let confirm = format!("confirm=yes&stamp={}", ops::encode(field(&page, "stamp")));
    assert_eq!(
        send(&app, &stop, Some(&confirm), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        job_result(&app, &stop, &confirm)
            .await
            .contains("已核对 2 个")
    );
    assert!(job_result(&app, &stop, &confirm).await.contains("重新核对"));
    let start = format!("{group}/start");
    let page = body(send(&app, &start, None, ORIGIN, "").await).await;
    assert!(page.find("blog-db-1").unwrap() < page.find("blog-web-1").unwrap());
    let confirm = format!("confirm=yes&stamp={}", ops::encode(field(&page, "stamp")));
    assert!(
        job_result(&app, &start, &confirm)
            .await
            .contains("已核对 2 个")
    );
}

#[tokio::test]
async fn website_preview_confirmation_and_undo_follow_the_last_saved_version() {
    let app = panel(true);
    let page = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let commit = async |change: &str| send(&app, "/sites", Some(change), ORIGIN, "").await;
    let list = page("/sites/new").await;
    let stamp = field(&list, "stamp");
    let change = format!("stamp={stamp}&op=add&domain=DOCS.localhost&port=8088");
    let preview = body(commit(&change).await).await;
    assert!(preview.contains("确认绑定域名"));
    assert!(!page("/sites").await.contains("docs.localhost"));
    assert_eq!(
        commit(&change.replace("&port=8088", "&port=8787"))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        commit(&change.replace("DOCS.localhost", "bad.localhost%0A%7B"))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let form = format!("{change}&confirm=yes");
    assert_eq!(
        send(&app, "/sites", Some(&form), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    let applied = commit(&form).await;
    assert_eq!(applied.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        applied.headers()[header::LOCATION],
        "/sites/view/docs.localhost"
    );
    assert!(
        page("/sites/view/docs.localhost/check")
            .await
            .contains("本机 HTTPS 访问正常")
    );
    assert_eq!(commit(&form).await.status(), StatusCode::CONFLICT);
    let after = page("/sites").await;
    let undo = format!("stamp={}&op=undo&confirm=yes", field(&after, "stamp"));
    assert_eq!(commit(&undo).await.status(), StatusCode::SEE_OTHER);
    assert!(!page("/sites").await.contains("docs.localhost"));
    assert!(page("/sites").await.contains("blog.localhost"));
}

#[tokio::test]
async fn access_rules_are_previewed_verified_and_reversible() {
    let app = panel(true);
    let page = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let submit = async |data: &str| send(&app, "/sites", Some(data), ORIGIN, "").await;
    let first = page("/sites/view/blog.localhost").await;
    let f = format!(
        "op=access&domain=blog.localhost&stamp={}",
        field(&first, "stamp")
    );
    assert_eq!(
        submit(&format!("{f}&confirm=yes")).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        submit(&format!("{f}&allow=1.1.1.1%0A%7B&confirm=yes"))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let change = format!("{f}&allow=192.0.2.0%2F24");
    let preview = body(submit(&change).await).await;
    assert!(preview.contains("仅允许 192.0.2.0/24"));
    let check = "/sites/view/blog.localhost/check";
    assert!(page(check).await.contains("本机 HTTPS 访问正常"));
    let confirm = format!("{change}&confirm=yes");
    assert_eq!(submit(&confirm).await.status(), StatusCode::SEE_OTHER);
    assert!(page(check).await.contains("已限制本机访问"));
    assert_eq!(submit(&confirm).await.status(), StatusCode::CONFLICT);
    let undo = format!(
        "stamp={}&op=undo&confirm=yes",
        field(&page("/sites").await, "stamp")
    );
    assert_eq!(submit(&undo).await.status(), StatusCode::SEE_OTHER);
    assert!(page(check).await.contains("本机 HTTPS 访问正常"));
}
#[tokio::test]
async fn network_shows_local_services_docker_and_scope_filters() {
    let app = panel(true);
    let get =
        async |query: &str| send(&app, &format!("/system/network?{query}"), None, ORIGIN, "").await;
    let view = body(get("").await).await;
    for value in [
        "[::]:22",
        "PID 781",
        "ens3",
        "近 7 天",
        "blog-web-1",
        "/system/processes/781",
    ] {
        assert!(view.contains(value), "{value}");
    }
    let matches = body(get("scope=local&protocol=tcp&q=8088").await).await;
    assert!(matches.contains("blog-web-1") && !matches.contains("PID 781"));
    assert!(
        body(get("scope=any&protocol=udp").await)
            .await
            .contains("当前没有匹配的端口")
    );
    assert_eq!(get("scope=invalid").await.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn notifications_are_rate_limited_and_forms_require_the_panel_origin() {
    let app = panel(true);
    let post =
        async |path: &str, form: &str, origin: &str| send(&app, path, Some(form), origin, "").await;
    for path in [
        "/notifications",
        "/backups",
        "/backups/import",
        "/backups/inspect",
    ] {
        assert_eq!(post(path, "", "null").await.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        post("/notifications", "", ORIGIN).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        post("/notifications", "", ORIGIN).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let page = body(send(&app, "/notifications", None, ORIGIN, "").await).await;
    assert!(page.contains("模拟送达") && page.contains("Perch 测试通知"));
}
#[tokio::test]
async fn backups_are_separate_from_file_history_and_require_fresh_confirmation() {
    let app = panel(true);
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let post = async |form: &str| send(&app, "/backups", Some(form), ORIGIN, "").await;
    let create = "op=create&source=website";
    let preview = body(post(create).await).await;
    assert!(preview.contains("确认创建备份"));
    assert!(get("/backups").await.contains("还没有备份"));
    assert_eq!(
        post(&format!("{create}&stamp=fake&confirm=yes"))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let commit = format!("{create}&stamp={}&confirm=yes", field(&preview, "stamp"));
    assert_eq!(post(&commit).await.status(), StatusCode::SEE_OTHER);
    let listing = get("/backups").await;
    assert!(listing.contains("校验并下载") && !get("/files").await.contains("pf1-"));
    let name = field(&listing, "name");
    assert!(name.starts_with("pf1-"));
    let row = listing.split_once("action=\"/backups/inspect\"").unwrap().1;
    let inspect = async |stamp: &str| {
        send(
            &app,
            "/backups/inspect",
            Some(&format!("name={name}&stamp={stamp}")),
            ORIGIN,
            "",
        )
        .await
    };
    assert_eq!(inspect("old").await.status(), StatusCode::CONFLICT);
    let result = body(inspect(field(row, "stamp")).await).await;
    assert!(result.contains("备份对比") && result.contains("website/index.html"));
    assert!(result.contains("内容相同") && result.contains("预览恢复"));
    assert!(!result.contains("永久删除") && !result.contains("清理备份"));
    let download = send(
        &app,
        &format!("/backups/download?name={name}"),
        None,
        ORIGIN,
        "",
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert!(
        download.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
    let stale = format!("op=delete&name={name}&stamp=no&confirm=yes");
    assert_eq!(post(&stale).await.status(), StatusCode::CONFLICT);
    assert!(get("/backups").await.contains("校验并下载"));
    assert_eq!(
        send(
            &app,
            "/backups/download?name=perch-daily-v1.json",
            None,
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let schedule = "op=schedule&source=website&at=02%3A20&stamp=&confirm=yes";
    assert_eq!(post(schedule).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(post(schedule).await.status(), StatusCode::CONFLICT);
    assert!(get("/backups").await.contains("下次备份"));
}

#[tokio::test]
async fn volume_backup_requires_a_stopped_source_and_a_separate_new_application() {
    let app = panel(true);
    let post = async |url: &str, form: &str| send(&app, url, Some(form), ORIGIN, "").await;
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let created = job_result(
        &app,
        "/docker/new/freshrss",
        "name=news&port=8270&confirm=yes",
    )
    .await;
    let original = task_container(&created);
    let route = format!("{original}/backup");
    let source = format!("perch-news-{}", &original["/docker/c/".len()..][..16]);
    let save = format!("volume={source}&confirm=yes");
    assert!(get(&route).await.contains("先停止应用"));
    assert_eq!(post(&route, &save).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        post(&format!("{original}/stop"), "confirm=yes")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        post(&route, "volume=wrong&confirm=yes").await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, &route, Some(&save), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(job_result(&app, &route, &save).await.contains("已备份"));
    let list = get("/docker/backups").await;
    let path = list
        .split_once("href=\"/docker/backups/pv2-")
        .unwrap()
        .1
        .split_once("/download\"")
        .unwrap()
        .0;
    let digest = path.split('-').nth(2).unwrap();
    assert_eq!(digest.len(), 64);
    assert!(list.contains(&format!("SHA-256 <code>{digest}</code>")));
    let archive = send(
        &app,
        &format!("/docker/backups/pv2-{path}/download"),
        None,
        ORIGIN,
        "",
    )
    .await;
    assert_eq!(archive.status(), StatusCode::OK);
    let raw = to_bytes(archive.into_body(), 1024 * 1024).await.unwrap();
    let target = panel(true);
    let upload = async |hash: &str, trust: &str| {
        let mut multipart = format!(
            "--testpart\r\nContent-Disposition: form-data; name=\"trusted\"\r\n\r\n{trust}\r\n\
            --testpart\r\nContent-Disposition: form-data; name=\"checksum\"\r\n\r\n{hash}\r\n\
            --testpart\r\nContent-Disposition: form-data; name=\"file\"; filename=\"pv2-{path}\"\r\nContent-Type: application/x-tar\r\n\r\n"
        ).into_bytes();
        multipart.extend_from_slice(&raw);
        multipart.extend_from_slice(b"\r\n--testpart--\r\n");
        let req = Request::post("/docker/backups/import")
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header(
                header::CONTENT_TYPE,
                "multipart/form-data; boundary=testpart",
            )
            .body(Body::from(multipart))
            .unwrap();
        target.clone().oneshot(req).await.unwrap()
    };
    assert_eq!(
        upload(&"a".repeat(65), "yes").await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        upload(digest, "yes!").await.status(),
        StatusCode::BAD_REQUEST
    );
    let imported = upload(digest, "yes").await;
    assert_eq!(imported.status(), StatusCode::OK);
    let result = body(imported).await;
    assert!(result.contains(&format!("SHA-256 <code>{digest}</code>")));
    let inspect = format!("/docker/backups/pv2-{path}/inspect");
    let hint = send(
        &target,
        &inspect,
        Some(&format!("stamp={}", field(&result, "stamp"))),
        ORIGIN,
        "",
    )
    .await;
    assert_eq!(hint.status(), StatusCode::OK);
    let check = body(hint).await;
    assert!(
        check.contains("备份镜像 ID")
            && check.contains("linux/amd64")
            && !check.contains("旧版未记录")
    );
    assert_eq!(
        upload(digest, "yes").await.status(),
        StatusCode::BAD_REQUEST
    );
    assert!(
        !body(send(&target, "/docker", None, ORIGIN, "").await)
            .await
            .contains(">news<")
    );
    let restore = format!("/docker/backups/pv2-{path}/restore");
    let form = format!(
        "stamp={}&name=news&port=8272&confirm=yes",
        field(&list, "stamp")
    );
    assert_eq!(
        post(&restore, &form).await.status(),
        StatusCode::BAD_REQUEST
    );
    let preview = form
        .replace("name=news", "name=newer")
        .replace("&confirm=yes", "");
    let html = body(post(&restore, &preview).await).await;
    assert!(
        html.contains("已校验 2 项")
            && html.contains("备份镜像 ID")
            && html.contains("确认恢复并启动")
    );
    let done = job_result(&app, &restore, &form.replace("name=news", "name=newer")).await;
    let other = task_container(&done);
    assert_ne!(other, original);
    assert!(!get(&other).await.contains(&source));
    assert!(get(&original).await.contains(&source));
    assert!(get("/backups").await.contains("还没有备份"));
    assert_ne!(
        send(
            &app,
            "/docker/backups/perch-daily-v1.json/download",
            None,
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn autostart_is_a_read_only_check_linked_from_maintenance_and_onboarding() {
    let app = panel(true);
    let get = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let panel = get("/system/panel").await;
    let section = panel
        .split_once("id=\"autostart\"")
        .unwrap()
        .1
        .split_once("</section>")
        .unwrap()
        .0;
    for expected in [
        "模拟配置",
        "常驻",
        "已启用",
        "与当前进程一致",
        "SSH 转发会随连接断开",
    ] {
        assert!(section.contains(expected), "{expected}");
    }
    assert!(
        section.contains("href=\"/system/panel?view=boot#autostart\"")
            && !section.contains("method=\"post\"")
            && !section.contains("FragmentPath")
            && !section.contains("MainPID")
    );
    assert!(
        get("/system/panel?view=boot")
            .await
            .contains("href=\"/system/panel#autostart\"")
    );
    for path in ["/system/checks", "/system/maintenance"] {
        assert!(get(path).await.contains("href=\"/system/panel#autostart\""));
    }
    assert!(
        get("/search?q=linger")
            .await
            .contains("href=\"/system/panel?via=linger\"")
    );
}

#[tokio::test]
async fn staged_panel_versions_can_be_previewed_and_reverted_without_arbitrary_targets() {
    let app = panel(true);
    let route = "/system/panel";
    let page = async || body(send(&app, route, None, ORIGIN, "").await).await;
    let change = async |form: &str| send(&app, route, Some(form), ORIGIN, "").await;
    let before = page().await;
    let start = field(&before, "current");
    let target = field(&before, "target");
    let preview = format!("choice=upgrade&current={start}&target={target}");
    assert!(body(change(&preview).await).await.contains("核对版本切换"));
    assert_eq!(page().await, before);
    let confirm = format!("{preview}&confirm=yes");
    assert_eq!(
        send(&app, route, Some(&confirm), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        change(&confirm.replace(target, "elsewhere")).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(change(&confirm).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(change(&confirm).await.status(), StatusCode::CONFLICT);
    let after = page().await;
    assert_eq!(field(&after, "target"), start);
    assert!(after.contains("升级并验证通过"));
    let rollback = format!("choice=rollback&current={target}&target={start}&confirm=yes");
    assert_eq!(change(&rollback).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(field(&page().await, "current"), start);
}

#[tokio::test]
async fn host_workspace_cannot_be_selected_by_the_browser_or_change_existing_storage() {
    let route = "/system/panel/workspace";
    let guarded = panel(false);
    let demo = panel(true);
    let req = "current=valid&confirm=yes";
    assert_eq!(
        send(&guarded, route, Some(req), ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        send(&demo, route, Some(req), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&demo, route, Some(req), ORIGIN, "").await.status(),
        StatusCode::CONFLICT
    );
    let injected = format!("{req}&path=%2Fetc");
    assert_eq!(
        send(&demo, route, Some(&injected), ORIGIN, "")
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(
        body(send(&demo, "/files", None, ORIGIN, "").await)
            .await
            .contains("welcome.txt")
    );
}
#[tokio::test]
async fn live_operations_and_a_version_switch_exclude_each_other() {
    use std::sync::atomic::Ordering;
    let state = test_app(true);
    let app = router(state.clone());
    let control = &state.node.control;
    let route = "/system/panel";
    let page = body(send(&app, route, None, ORIGIN, "").await).await;
    let confirm = format!(
        "choice=upgrade&current={}&target={}&confirm=yes",
        field(&page, "current"),
        field(&page, "target")
    );
    let post = async |url: &str, form: &str| send(&app, url, Some(form), ORIGIN, "").await.status();
    let task = control.activity().unwrap();
    assert_eq!(post(route, &confirm).await, StatusCode::CONFLICT);
    drop(task);
    let lock = control.changes.try_write().unwrap();
    assert!(control.activity().is_none());
    assert_eq!(
        post("/files/change", "").await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(lock);
    control.restarting.store(true, Ordering::Release);
    assert!(control.activity().is_none());
    for url in [
        "/backups",
        "/files/change",
        "/system/panel/workspace",
        "/sites",
        "/docker/new/nginx",
    ] {
        assert_eq!(post(url, "").await, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(post(route, &confirm).await, StatusCode::CONFLICT);
    assert_eq!(
        send(&app, "/system", None, ORIGIN, "").await.status(),
        StatusCode::OK
    );
    control.restarting.store(false, Ordering::Release);
    assert_eq!(post(route, &confirm).await, StatusCode::SEE_OTHER);
}

async fn login_cookie(app: &Router) -> String {
    let r = send(app, "/login", Some(&format!("token={TOKEN}")), ORIGIN, "").await;
    r.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .into()
}

#[tokio::test]
async fn signed_in_sessions_are_private_and_revocations_match_the_preview() {
    let app = panel(false);
    let url = "/system/access";
    let first = login_cookie(&app).await;
    let second = login_cookie(&app).await;
    let overview = send(&app, url, None, ORIGIN, &first).await;
    assert_eq!(overview.headers()[header::CACHE_CONTROL], "no-store");
    let page = body(overview).await;
    assert!(page.contains("当前会话") && page.contains("退出其他会话"));
    assert!(!page.contains(TOKEN) && !page.contains(&first[6..]) && !page.contains(&second[6..]));
    let preview = format!("tag=others&generation={}", field(&page, "generation"));
    let confirm = format!("{preview}&confirm=yes");
    let response = send(&app, url, Some(&preview), ORIGIN, &first).await;
    assert!(body(response).await.contains("确认撤销"));
    assert_eq!(
        send(&app, url, Some(&confirm), "null", &first)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, url, None, ORIGIN, &second).await.status(),
        StatusCode::OK
    );
    let third = login_cookie(&app).await;
    assert_eq!(
        send(&app, url, Some(&confirm), ORIGIN, &first)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let page = body(send(&app, url, None, ORIGIN, &first).await).await;
    let tag = field(page.split_once("value=\"others\"").unwrap().1, "tag");
    assert_eq!(tag.len(), 32);
    let one = format!(
        "tag={tag}&generation={}&confirm=yes",
        field(&page, "generation")
    );
    assert_eq!(
        send(&app, url, Some(&one), ORIGIN, &first).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        send(&app, url, None, ORIGIN, &third).await.headers()[header::LOCATION],
        "/login"
    );
    assert_eq!(
        send(&app, url, None, ORIGIN, &second).await.status(),
        StatusCode::OK
    );
    let page = body(send(&app, url, None, ORIGIN, &first).await).await;
    let all = format!(
        "tag=others&generation={}&confirm=yes",
        field(&page, "generation")
    );
    assert_eq!(
        send(&app, url, Some(&all), ORIGIN, &first).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        send(&app, url, None, ORIGIN, &second).await.headers()[header::LOCATION],
        "/login"
    );
    let page = body(send(&app, url, None, ORIGIN, &first).await).await;
    assert!(page.contains("管理员撤销会话") && !page.contains("退出其他会话"));
}
#[tokio::test]
async fn preview_and_manual_installations_do_not_expose_key_controls() {
    let app = panel(true);
    let url = "/system/access/key";
    let form = "stage=prepare&key=hidden-input-which-should-never-be-echoed";
    let r = send(&app, url, Some(form), ORIGIN, "").await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert!(!body(r).await.contains("hidden-input"));
    let app = panel(false);
    let login = send(&app, "/login", Some(&format!("token={TOKEN}")), ORIGIN, "").await;
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let r = send(&app, url, Some(form), ORIGIN, cookie).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert!(!body(r).await.contains("hidden-input"));
}

#[tokio::test]
async fn process_to_unit_to_journal_and_exit_review() {
    let app = panel(true);
    let content = body(send(&app, "/system/processes/914", None, ORIGIN, "").await).await;
    assert!(content.contains("dockerd") && content.contains("docker.service"));
    assert!(content.contains("/system/services/system/docker.service"));
    assert!(content.contains("该进程是服务主进程") && !content.contains("结束进程"));
    let unit = body(
        send(
            &app,
            "/system/services/system/docker.service",
            None,
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(unit.contains("/system/processes/914"));
    assert_eq!(
        send(&app, "/system/processes/99999", None, ORIGIN, "")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            &app,
            "/system/processes/3155/terminate?stamp=999",
            None,
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let result = send(
        &app,
        "/system/processes/3155/terminate",
        Some("confirm=yes&stamp=1"),
        ORIGIN,
        "",
    )
    .await;
    let target = result.headers()[header::LOCATION].to_str().unwrap();
    assert!(target.starts_with("/system/processes/review/"));
    for _ in 0..2 {
        let content = body(send(&app, target, None, ORIGIN, "").await).await;
        assert!(content.contains("原进程已退出") && content.contains("demo-worker"));
    }
    let rows = body(send(&app, "/system/processes?sent=9", None, ORIGIN, "").await).await;
    assert!(rows.contains(target) && !rows.contains("PID 9 发送结束请求"));
    assert_eq!(
        send(&app, "/system/processes/review/invalid", None, ORIGIN, "")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let logs = body(
        send(
            &app,
            "/system/logs?source=panel&export=txt",
            None,
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert_eq!(logs.matches("发送 SIGTERM").count(), 1);
}
#[tokio::test]
async fn journal_period_count_and_text_exports_are_bounded_and_authenticated() {
    let app = panel(true);
    let url = "/system/logs?unit=demo-web.service&period=previous&count=300&q=STOPPED";
    let page = body(send(&app, url, None, ORIGIN, "").await).await;
    assert!(page.contains("Stopped demo-web.service") && !page.contains("无法连接上游"));
    let export = format!("{url}&export=txt");
    let r = send(&app, &export, None, ORIGIN, "").await;
    assert_eq!(
        r.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert!(
        r.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("attachment")
    );
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        body(r).await,
        "23:50:02 systemd[1] Stopped demo-web.service."
    );
    for fields in [
        "period=last",
        "period=custom",
        "period=custom&start=no&end=no",
        "period=hour&source=panel",
        "count=900",
        "export=html",
        "unit=-bad.service",
        "q=a%0ab",
    ] {
        let r = send(&app, &format!("/system/logs?{fields}"), None, ORIGIN, "").await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert!(r.headers().get(header::CONTENT_DISPOSITION).is_none());
    }
    let html = body(
        send(
            &app,
            "/system/logs?period=custom&start=2026-01-01T10%3A40&end=2026-01-01T10%3A49",
            None,
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(html.contains("2026-01-01T10:40") && html.contains("暂无可见记录"));
    let closed = panel(false);
    assert_eq!(
        send(&closed, &export, None, ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn maintenance_requires_explicit_check_and_cannot_run_a_package_action() {
    let app = panel(true);
    let url = "/system/maintenance";
    let page = body(send(&app, url, None, ORIGIN, "").await).await;
    assert!(
        page.contains("系统提示需要重启")
            && page.contains("检查可用更新")
            && !page.contains("demo-lib")
    );
    assert_eq!(
        send(&app, url, Some("mode=upgrade"), "null", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for bad in [
        "mode=install",
        "mode=upgrade&action=confirm",
        "mode=remove",
        "mode=reboot",
        "mode=update",
    ] {
        assert!(
            send(&app, url, Some(bad), ORIGIN, "")
                .await
                .status()
                .is_client_error()
        );
    }
    assert_eq!(
        send(&app, url, Some("mode=upgrade"), ORIGIN, "")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    let page = body(send(&app, url, None, ORIGIN, "").await).await;
    assert!(
        page.contains("可升级 2 个")
            && page.contains("本次未升级 1 个")
            && page.contains("含安全更新源")
    );
    let filtered = body(send(&app, "/system/maintenance?q=LIB", None, ORIGIN, "").await).await;
    assert!(filtered.contains("demo-lib") && !filtered.contains("demo-tools"));
    let r = send(&app, url, Some("mode=unused"), ORIGIN, "").await;
    let clean = body(
        send(
            &app,
            r.headers()[header::LOCATION].to_str().unwrap(),
            None,
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(clean.contains("demo-legacy") && !clean.contains("demo-tools"));
    assert!(
        body(send(&app, url, None, ORIGIN, "").await)
            .await
            .contains("demo-tools")
    );
}

#[tokio::test]
async fn file_history_cleanup_is_scoped_and_rechecks_the_preview() {
    let app = panel(true);
    let get = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let save = async |value: &str| {
        let editor = get("/files/edit?path=app.conf").await;
        let stamp = field(&editor, "stamp");
        let form = format!("path=app.conf&stamp={stamp}&content={value}");
        assert_eq!(
            send(&app, "/files/edit", Some(&form), ORIGIN, "")
                .await
                .status(),
            StatusCode::SEE_OTHER
        );
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    };
    save("v1").await;
    save("v2").await;
    let url = "/files/history";
    let preview = "path=&q=app&keep=1&stage=preview";
    let page = body(send(&app, url, Some(preview), ORIGIN, "").await).await;
    assert!(page.contains("本次清理 1 个版本") && page.contains("永久清理所列版本"));
    let stamp = field(&page, "stamp");
    let first = format!("path=&q=app&keep=1&stage=confirm&stamp={stamp}&count=1");
    assert_eq!(
        send(&app, url, Some(&first), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    save("v3").await;
    assert_eq!(
        send(&app, url, Some(&first), ORIGIN, "").await.status(),
        StatusCode::CONFLICT
    );
    assert!(get(url).await.contains("3 个版本"));
    let page = body(send(&app, url, Some(preview), ORIGIN, "").await).await;
    let form = format!(
        "path=&q=app&keep=1&stage=confirm&stamp={}&count=2",
        field(&page, "stamp")
    );
    let extra = format!("{form}&rev=other.txt");
    assert!(
        send(&app, url, Some(&extra), ORIGIN, "")
            .await
            .status()
            .is_client_error()
    );
    assert_eq!(
        send(&app, url, Some(&form), ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        send(&app, url, Some(&form), ORIGIN, "").await.status(),
        StatusCode::CONFLICT
    );
    let history = get(url).await;
    assert!(history.contains("1 个版本"));
    let rev = field(&history, "rev");
    assert_eq!(get(&format!("/files/download?path=&rev={rev}")).await, "v2");
    assert_eq!(get("/files/download?path=app.conf").await, "v3");
    let events = get("/system/logs?source=panel").await;
    assert!(events.contains("清理历史版本") && !events.contains("app.conf"));
}

#[tokio::test]
async fn alert_preferences_preview_reject_stale_tabs_and_control_the_dashboard() {
    let app = panel(true);
    let page = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let inbox = "/notifications";
    let url = "/notifications/rules";
    let start = page(inbox).await;
    let revision = field(&start, "revision");
    let values = format!("revision={revision}&cpu=80&memory=85&disk=10");
    let apply = format!("{values}&stage=apply");
    assert_eq!(
        send(&app, url, Some(&apply), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    let r = send(
        &app,
        url,
        Some(&format!("{values}&stage=preview")),
        ORIGIN,
        "",
    )
    .await;
    assert!(body(r).await.contains("告警 ≥ 10% · 恢复 ≤ 5%"));
    assert_eq!(field(&page(inbox).await, "disk"), "90");
    for bad in [
        apply.replace("disk=10", "disk=0"),
        apply.replace("disk=10", "disk=101"),
        format!("{apply}&destination=http://invalid.test"),
    ] {
        assert!(
            send(&app, url, Some(&bad), ORIGIN, "")
                .await
                .status()
                .is_client_error()
        );
    }
    assert_eq!(
        send(&app, url, Some(&apply), ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        send(&app, url, Some(&apply), ORIGIN, "").await.status(),
        StatusCode::CONFLICT
    );
    assert!(page("/").await.contains("系统盘使用率达到 10%"));
    assert!(page("/systems").await.contains("需要关注"));
    let state = page(inbox).await;
    assert_eq!(field(&state, "disk"), "10");
    let revision = field(&state, "revision");
    let preview = body(
        send(
            &app,
            url,
            Some(&format!("revision={revision}&stage=reset")),
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(preview.contains("系统盘 · 10% → 90%"));
    assert_eq!(field(&preview, "disk"), "90");
    let reset = format!("revision={revision}&cpu=90&memory=90&disk=90&stage=apply");
    assert_eq!(
        send(&app, url, Some(&reset), ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
    assert!(page("/").await.contains("主机资源正常"));
}

#[tokio::test]
async fn resizing_reuses_the_image_and_volume_and_rolls_back_the_limits() {
    let app = panel(true);
    let original = task_container(
        &job_result(
            &app,
            "/docker/new/freshrss",
            "name=rss&port=8543&confirm=yes",
        )
        .await,
    );
    let get = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    let route = format!("{original}/resources");
    let before = get(&route).await;
    let image = field(&before, "image");
    let form = format!("name=rss&image={image}&cpu=50&memory=384");
    let preview = body(
        send(
            &app,
            &route,
            Some(&format!("{form}&confirm=preview")),
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    let volume = format!("perch-rss-{}", &original["/docker/c/".len()..][..16]);
    assert!(preview.contains("不设上限 → 0.5 核") && preview.contains(&volume));
    assert!(preview.contains("回退不会恢复卷内数据"));
    let settings = body(
        send(
            &app,
            &route,
            Some(&format!("{form}&confirm=edit")),
            ORIGIN,
            "",
        )
        .await,
    )
    .await;
    assert!(settings.contains("预览调整") && settings.contains("value=\"384\" selected"));
    assert!(settings.contains("0.5 核 · 整机 12.5%"));
    assert_eq!(field(&preview, "image"), image);
    assert!(get(&original).await.contains("调整资源"));
    let confirmed = format!("{form}&confirm=yes&ack=yes");
    let updated = job_result(&app, &route, &confirmed).await;
    assert!(updated.contains("沿用当前镜像"));
    let next = task_container(&updated);
    assert_ne!(next, original);
    assert_eq!(
        send(&app, &route, Some(&confirmed), ORIGIN, "")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let detail = get(&next).await;
    assert!(detail.contains("384 MiB") && detail.contains(&volume));
    assert_eq!(
        field(&get(&format!("{next}/resources")).await, "image"),
        image
    );
    let back = format!("{next}/app/rollback");
    assert!(get(&back).await.contains("384 MiB → 不设上限"));
    let restored = job_result(&app, &back, "name=rss&ack=yes&confirm=yes").await;
    assert_eq!(task_container(&restored), original);
    assert!(get(&original).await.contains("不设上限"));
}
#[tokio::test]
async fn resizing_checks_the_current_target_and_rejects_unrecognized_values() {
    let app = panel(true);
    let url = task_container(
        &job_result(&app, "/docker/new/nginx", "name=test&port=8039&confirm=yes").await,
    );
    let path = format!("{url}/resources");
    let edit = body(send(&app, &path, None, ORIGIN, "").await).await;
    let image = field(&edit, "image");
    let form = format!("name=test&image={image}&cpu=75&memory=256&confirm=yes&ack=yes");
    for invalid in [
        form.replace("cpu=75", "cpu=33"),
        form.replace("memory=256", "memory=300"),
        form.replace("ack=yes", "ack="),
        form.replace("name=test", "name=other"),
        form.replace(image, "latest"),
        format!("{form}&port=3000"),
    ] {
        assert!(
            send(&app, &path, Some(&invalid), ORIGIN, "")
                .await
                .status()
                .is_client_error()
        );
    }
    assert_eq!(
        send(&app, &path, Some(&form), "https://other.invalid", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let same = form.replace("cpu=75&memory=256", "cpu=0&memory=0");
    assert!(
        body(send(&app, &path, Some(&same), ORIGIN, "").await)
            .await
            .contains("上限没有变化")
    );
    assert_eq!(
        send(&app, &path, None, ORIGIN, "").await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn certificate_checks_are_opt_in_scoped_and_stale_forms_cannot_enable_them() {
    let app = panel(true);
    let path = "/sites/certificates";
    let get = async || body(send(&app, path, None, ORIGIN, "").await).await;
    let post = async |s: &str| send(&app, path, Some(s), ORIGIN, "").await;
    let first = get().await;
    assert!(first.contains("未开启") && first.contains("blog.localhost"));
    assert!(!first.contains("status.localhost"));
    let fields = |html: &str| {
        format!(
            "stamp={}&revision={}",
            field(html, "stamp"),
            field(html, "revision")
        )
    };
    let payload = fields(&first);
    assert_eq!(
        post(&format!("{payload}&stage=check&domain=other.localhost"))
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        post(&format!("{payload}&stage=check")).await.status(),
        StatusCode::SEE_OTHER
    );
    let checked = get().await;
    assert!(checked.contains("最近检查") && checked.contains("剩余") && checked.contains("未开启"));
    let enable = format!("{payload}&stage=enable");
    assert!(body(post(&enable).await).await.contains("确认开启定时检查"));
    assert!(get().await.contains("未开启"));
    let start = format!("{enable}&confirm=yes");
    assert_eq!(
        send(&app, path, Some(&start), "https://elsewhere.invalid", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(post(&start).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(post(&start).await.status(), StatusCode::CONFLICT);
    let enabled = get().await;
    assert!(enabled.contains("关闭定时检查"));
    let change = format!(
        "op=disable&domain=blog.localhost&stamp={}&confirm=yes",
        field(&enabled, "stamp")
    );
    assert_eq!(
        send(&app, "/sites", Some(&change), ORIGIN, "")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        post(&format!("{}&stage=disable&confirm=yes", fields(&enabled)))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let empty = get().await;
    assert!(empty.contains("暂无已启用的网站") && !empty.contains("blog.localhost"));
    assert_eq!(
        post(&format!("{}&stage=disable&confirm=yes", fields(&empty)))
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert!(get().await.contains("未开启"));
}

#[tokio::test]
async fn readiness_reflects_actions_but_only_summarizes_private_configuration() {
    let app = panel(true);
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let path = "/system/checks";
    assert!(get("/search").await.contains(path));
    assert!(get("/system/panel").await.contains(path));
    assert!(get("/search?q=VPS").await.contains(path));
    let before = get(path).await;
    assert!(before.contains("接管检查") && before.contains("检测到失败的系统服务"));
    assert!(before.contains("还没有工作目录 ZIP") && before.contains("未启用定时计划"));
    assert_eq!(before.matches("class=\"check-label ").count(), 14);
    assert!(before.contains("K8s 接入配置") && before.contains("使用演示集群"));
    assert!(
        !before.contains("blog.localhost")
            && !before.contains("website")
            && !before.contains(TOKEN)
    );
    assert_eq!(
        send(&app, path, Some("action=start"), ORIGIN, "")
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    let service = "/system/services/system/demo-web.service/restart";
    assert_eq!(
        send(&app, service, Some("confirm=yes&stamp=1"), ORIGIN, "")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    let backups = "/backups";
    let create = "op=create&source=website";
    let preview = body(send(&app, backups, Some(create), ORIGIN, "").await).await;
    let commit = format!("{create}&stamp={}&confirm=yes", field(&preview, "stamp"));
    assert_eq!(
        send(&app, backups, Some(&commit), ORIGIN, "")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    let plan = "op=schedule&source=website&at=04%3A10&stamp=&confirm=yes";
    assert_eq!(
        send(&app, backups, Some(plan), ORIGIN, "").await.status(),
        StatusCode::SEE_OTHER
    );
    let after = get(path).await;
    assert!(
        after.contains("未见失败的系统服务")
            && after.contains("列出 1 份 ZIP")
            && after.contains("已设置每日计划")
    );
    assert!(!after.contains("pf1-") && !after.contains("website") && !after.contains("127.0.0.1"));
}

#[tokio::test]
async fn monitoring_must_be_bound_to_an_authorized_unit_and_confirmed_on_the_current_page() {
    let state = test_app(true);
    let app = router(state.clone());
    let route = "/system/availability";
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let post = async |value: &str| send(&app, route, Some(value), ORIGIN, "").await;
    let before = get(route).await;
    assert!(before.contains("demo-web.service") && before.contains("已开启 0 / 1"));
    assert!(get("/system/services").await.contains(route));
    assert!(
        get("/system/services/system/demo-web.service")
            .await
            .contains(route)
    );
    let revision = field(&before, "revision");
    let form = format!("unit=demo-web.service&scope=system&enable=true&revision={revision}");
    let page = body(post(&form).await).await;
    assert!(page.contains("确认开启检查") && page.contains("127.0.0.1:8080"));
    assert!(state.node.notices.monitoring().1.is_empty());
    let confirmed = format!("{form}&confirm=yes");
    assert_eq!(
        post(&format!("{confirmed}&port=9000")).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        post(&confirmed.replace("demo-web.service", "ssh.service"))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&confirmed.replace("system", "user")).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, route, Some(&confirmed), "https://example.invalid", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(post(&confirmed).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(post(&confirmed).await.status(), StatusCode::CONFLICT);
    let (id, gen_id) = state.node.notices.due(Duration::ZERO)[0];
    let now = host::unix_seconds();
    state.node.notices.observed(id, gen_id, Some(503), now - 30);
    assert!(!get("/").await.contains("服务入口响应异常"));
    state.node.notices.observed(id, gen_id, Some(503), now);
    assert!(get("/").await.contains("服务入口响应异常"));
    assert!(get(route).await.contains("HTTP 503"));
    assert!(
        get("/system/checks")
            .await
            .contains("有本机 HTTP 入口响应异常")
    );
    let messages = get("/notifications").await;
    assert!(
        messages.contains("服务入口连续两次响应异常") && !messages.contains("demo-web.service")
    );
    let after = get(route).await;
    let disable = confirmed
        .replace(revision, field(&after, "revision"))
        .replace("enable=true", "enable=false");
    assert_eq!(post(&disable).await.status(), StatusCode::SEE_OTHER);
    assert!(state.node.notices.monitoring().1.is_empty());
    assert!(!get("/").await.contains("服务入口响应异常"));
}

#[tokio::test]
async fn process_and_container_links_verify_membership_and_reject_old_pids() {
    let state = test_app(true);
    let web = state
        .snapshot()
        .await
        .unwrap()
        .services
        .into_iter()
        .find(|s| s.name == "blog-web-1")
        .unwrap();
    let app = router(state);
    let get = async |url: &str| send(&app, url, None, ORIGIN, "").await;
    let url = format!("/docker/c/{}", web.id);
    let tab = format!("{url}?tab=processes");
    let view = body(get(&tab).await).await;
    assert_eq!(view.matches(">apache2<").count(), 3);
    assert!(view.contains("apache2") && !view.contains("mariadbd") && !view.contains("结束进程"));
    let process = "/system/processes/1892";
    let origin = format!("{process}?container={}&stamp=1", web.id);
    assert!(view.contains(&origin.replace('&', "&amp;")));
    for uri in [process, origin.as_str()] {
        let info = body(get(uri).await).await;
        assert!(info.contains("所属容器") && info.contains("blog-web-1"));
        assert!(info.contains(&tab) && info.contains(&format!("{url}?tab=logs")));
        assert!(info.contains("Compose 项目") && !info.contains("结束进程"));
    }
    for stale in [
        origin.replace("stamp=1", "stamp=99"),
        origin.replace(&web.id, &"b".repeat(64)),
        origin.replace("1892?", "1340?"),
        format!("{process}?stamp=1"),
    ] {
        assert_eq!(get(&stale).await.status(), StatusCode::CONFLICT);
    }
    assert_eq!(
        send(
            &app,
            &format!("{url}/stop"),
            Some("confirm=yes"),
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(get(&origin).await.status(), StatusCode::CONFLICT);
    let after = body(get(&tab).await).await;
    assert!(after.contains("没有稳定运行的进程") && !after.contains("apache2"));
    assert!(!body(get(process).await).await.contains("查看容器日志"));
}

#[tokio::test]
async fn expired_samples_do_not_claim_live_container_processes() {
    let state = test_app(true);
    let id = state.snapshot().await.unwrap().services[0].id.clone();
    state.node.reading.write().unwrap().sampled =
        std::time::Instant::now() - std::time::Duration::from_secs(11);
    let app = router(state);
    let response = send(
        &app,
        &format!("/docker/c/{id}?tab=processes"),
        None,
        ORIGIN,
        "",
    )
    .await;
    let html = body(response).await;
    assert!(html.contains("采样过期") && !html.contains("apache2"));
}

#[tokio::test]
async fn process_watch_is_opt_in_bound_to_one_identity_and_exports_only_numbers() {
    let state = test_app(true);
    let app = router(state.clone());
    let get = async |url: &str| send(&app, url, None, ORIGIN, "").await;
    let post = async |url: &str, form: &str| send(&app, url, Some(form), ORIGIN, "").await;
    let detail = "/system/processes/1892";
    let root = "/system/processes/trends";
    let start = "/system/processes/1892/track";
    let form = "stamp=1&name=apache2";
    assert!(body(get(detail).await).await.contains("记录 1 小时趋势"));
    assert!(body(get(root).await).await.contains("还没有记录"));
    assert_eq!(get(start).await.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        send(&app, start, Some(form), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    for bad in ["stamp=9&name=apache2", "stamp=1&name=wrong"] {
        assert_eq!(post(start, bad).await.status(), StatusCode::CONFLICT);
    }
    let first = post(start, form).await;
    assert_eq!(first.status(), StatusCode::SEE_OTHER);
    let url = first.headers()[header::LOCATION].to_str().unwrap();
    assert!(url.starts_with(&format!("{root}/")));
    let id = url.rsplit('/').next().unwrap();
    assert_eq!(id.len(), 32);
    let pinned = format!("{detail}?trend={id}");
    assert_eq!(post(start, form).await.headers()[header::LOCATION], url);
    assert_eq!(get(&pinned).await.status(), StatusCode::OK);
    assert_eq!(
        get(&format!("/system/processes/1893?trend={id}"))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(body(get(detail).await).await.contains("查看进程趋势"));
    let csv = format!("{url}/csv");
    assert_eq!(get(&csv).await.status(), StatusCode::CONFLICT);
    let now = std::time::Instant::now();
    let epoch = host::unix_seconds();
    let sample = |tick| Reading {
        host: demo::host(tick),
        sampled: now + std::time::Duration::from_secs(tick * 3),
        epoch: epoch + tick * 3,
    };
    for tick in 1..=3 {
        state.node.ops.sample_trends(&sample(tick))
    }
    let page = body(get(url).await).await;
    assert!(
        page.contains("3 个样本")
            && page.contains("http-equiv=\"refresh\"")
            && page.contains("CPU 峰值")
    );
    assert!(!page.contains("UTC UTC"));
    assert!(
        !body(get(&format!("{url}?pause=1")).await)
            .await
            .contains("http-equiv=\"refresh\"")
    );
    let file = get(&csv).await;
    assert_eq!(file.status(), StatusCode::OK);
    assert!(
        file.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment; filename=\"perch-process-1892-")
    );
    let data = body(file).await;
    assert_eq!(data.lines().count(), 4);
    assert!(data.lines().nth(1).unwrap().contains(",,"));
    assert!(!data.contains("apache") && !data.contains(id));
    let stop = format!("{url}/stop");
    assert_eq!(
        send(&app, &stop, Some("action=finish"), "null", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&stop, "action=bad").await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        post(&stop, "action=finish").await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        post(&stop, "action=finish").await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(get(&pinned).await.status(), StatusCode::CONFLICT);
    assert_eq!(get(detail).await.status(), StatusCode::OK);
    state.node.ops.sample_trends(&sample(4));
    assert_eq!(body(get(&csv).await).await, data);
    let next = post(start, form).await;
    let other = next.headers()[header::LOCATION].to_str().unwrap();
    assert_ne!(url, other);
    let mut change = sample(5);
    change.host.processes.retain(|p| p.pid != 1892);
    state.node.ops.sample_trends(&change);
    state.node.ops.sample_trends(&sample(6));
    let ended = body(get(other).await).await;
    assert!(ended.contains("无法继续核对原进程") && ended.contains("0 个样本"));
    assert!(!ended.contains("http-equiv=\"refresh\""));
}

const WEB_PREVIEW: &str = "/k8s/default/deployments/web/preview";
const COMMIT: &str = "/k8s/confirm";

#[tokio::test]
async fn cluster_changes_are_bound_to_a_login_and_record_only_the_submission() {
    let mut state = test_app(false);
    // Real panel sessions and authorization, but no user credentials or cluster.
    state.studio = Arc::new(k8s::Studio::new(true));
    let app = router(state);
    let first = login_cookie(&app).await;
    let second = login_cookie(&app).await;
    let preview = body(
        send(
            &app,
            WEB_PREVIEW,
            Some("op=scale&version=1201&replicas=3"),
            ORIGIN,
            &first,
        )
        .await,
    )
    .await;
    let ticket = field(&preview, "ticket");
    let form = format!("ticket={ticket}&confirm=yes");
    let journal = "/system/logs?source=panel&q=K8s";
    let entry = "Deployment default/web · 提交变更（调整至 3 个副本）";
    assert_eq!(
        send(&app, COMMIT, Some(&form), ORIGIN, &second)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(
        !body(send(&app, journal, None, ORIGIN, &first).await)
            .await
            .contains(entry)
    );
    let response = send(&app, COMMIT, Some(&form), ORIGIN, &first).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let receipt = response.headers()[header::LOCATION].to_str().unwrap();
    assert!(
        !body(send(&app, receipt, None, ORIGIN, &second).await)
            .await
            .contains("已提交 default/web")
    );
    assert!(
        body(send(&app, receipt, None, ORIGIN, &first).await)
            .await
            .contains("已提交 default/web")
    );
    let events = body(send(&app, journal, None, ORIGIN, &first).await).await;
    assert!(events.contains(entry) && !events.contains(ticket) && !events.contains(TOKEN));
    let next = body(
        send(
            &app,
            WEB_PREVIEW,
            Some("op=restart&version=1202"),
            ORIGIN,
            &first,
        )
        .await,
    )
    .await;
    let next_form = format!("ticket={}&confirm=yes", field(&next, "ticket"));
    send(&app, "/logout", Some(""), ORIGIN, &first).await;
    let login = login_cookie(&app).await;
    assert_eq!(
        send(&app, COMMIT, Some(&next_form), ORIGIN, &login)
            .await
            .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn cluster_filters_previous_logs_and_empty_states() {
    let app = panel(true);
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let filtered = get("/k8s?ns=default&attention=true&q=WORKER").await;
    assert!(filtered.contains("CrashLoopBackOff") && !filtered.contains("nginx:stable-alpine"));
    assert!(
        filtered.contains("q=WORKER&amp;attention=true") && !filtered.contains("id=\"services\"")
    );
    let previous = "/k8s/default/pods/worker-7b9fd68b56-p4c01/logs/worker?previous=true";
    assert!(filtered.contains(previous));
    assert!(get(previous).await.contains("previous worker exited"));
    let invalid = "/k8s/default/pods/web-7b9fd68b54-p4c01/logs/nginx?previous=true";
    assert_eq!(
        send(&app, invalid, None, ORIGIN, "").await.status(),
        StatusCode::BAD_REQUEST
    );
    assert!(
        get("/k8s?q=stable-alpine")
            .await
            .contains("web-7b9fd68b54-")
    );
    let node = get("/k8s?q=worker-02").await;
    assert!(node.contains("web-7b9fd68b54-p4c02") && !node.contains("web-7b9fd68b54-p4c01"));
    assert!(
        get("/k8s?ns=sandbox")
            .await
            .contains("当前命名空间没有 Pod")
    );
    assert!(
        get("/k8s?q=absent")
            .await
            .contains("已加载的 Pod 中没有匹配项")
    );
    assert_eq!(
        send(
            &app,
            &format!("/k8s?q={}", "a".repeat(65)),
            None,
            ORIGIN,
            ""
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&app, WEB_PREVIEW, None, ORIGIN, "").await.headers()[header::LOCATION],
        "/k8s?ns=default"
    );
}

async fn preview_ticket(panel: &Router, edit: &str) -> String {
    let review = send(panel, WEB_PREVIEW, Some(edit), ORIGIN, "").await;
    assert_eq!(review.status(), StatusCode::OK);
    let html = body(review).await;
    assert!(html.contains("perch-demo") && html.contains("default"));
    let ticket = field(&html, "ticket");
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

#[tokio::test]
async fn cluster_switch_and_node_tickets_never_follow_a_different_tab() {
    let app = panel(true);
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let post = async |url: &str, form: &str| send(&app, url, Some(form), ORIGIN, "").await;
    let lab = "/k8s/default/resources?cluster=perch-lab";
    let default = "/k8s/default/resources";
    let path = "/k8s/default/nodes/worker-01/preview?cluster=perch-lab";
    let overview = get("/k8s?cluster=perch-lab").await;
    assert!(overview.contains("nginx:alpine") && !overview.contains("CrashLoopBackOff"));
    assert!(
        overview.contains("/logs/metrics?cluster=perch-lab")
            && overview.contains("preview?cluster=perch-lab")
    );
    assert_eq!(
        send(&app, "/k8s?cluster=not-enabled", None, ORIGIN, "")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let snapshot = send(&app, "/k8s/default/resources?auto=true", None, ORIGIN, "").await;
    assert_eq!(snapshot.headers()["refresh"], "30");
    let html = body(snapshot).await;
    assert!(html.contains("820 m / 4000 m") && html.contains("36 m") && html.contains("152.0 MiB"));
    let review = async || {
        let page = body(post(path, "stop=true&version=42").await).await;
        assert!(page.contains("确认暂停调度") && page.contains("perch-lab"));
        format!("ticket={}&confirm=yes", field(&page, "ticket"))
    };
    let a = review().await;
    let b = review().await;
    assert!(!get(lab).await.contains("恢复调度"));
    let res = post("/k8s/confirm?cluster=perch-demo", &a).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let dest = res.headers()[header::LOCATION].to_str().unwrap();
    assert!(dest.contains("cluster=perch-lab") && get(dest).await.contains("已提交节点 worker-01"));
    assert!(get(lab).await.contains("恢复调度") && !get(default).await.contains("恢复调度"));
    for stale in [&a, &b] {
        assert_eq!(post(COMMIT, stale).await.status(), StatusCode::CONFLICT)
    }
    let resume = body(post(path, "stop=false&version=43").await).await;
    assert_eq!(
        post(
            COMMIT,
            &format!("ticket={}&confirm=yes", field(&resume, "ticket"))
        )
        .await
        .status(),
        StatusCode::SEE_OTHER
    );
    assert!(!get(lab).await.contains("恢复调度"));
}

#[tokio::test]
async fn yaml_create_update_is_scoped_single_use_and_not_written_to_history() {
    let app = panel(true);
    let path = "/k8s/sandbox/yaml?cluster=perch-lab";
    let index = "/k8s?ns=sandbox&cluster=perch-lab";
    let post = async |url: &str, form: &str| send(&app, url, Some(form), ORIGIN, "").await;
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let yaml = |port| {
        format!(
            "apiVersion: v1\nkind: Service\nmetadata:\n  name: public\n  annotations:\n    note: private-example\nspec:\n  ports:\n    - port: {port}\n"
        )
    };
    let encode = |input: &str| {
        form_urlencoded::Serializer::new(String::new())
            .append_pair("manifest", input)
            .finish()
    };
    let preview = async |port, verb: &str| {
        let page = body(post(path, &encode(&yaml(port))).await).await;
        assert!(
            page.contains(verb) && page.contains("perch-lab") && !page.contains("private-example")
        );
        format!("ticket={}&confirm=yes", field(&page, "ticket"))
    };
    let a = preview(8101, "创建").await;
    let b = preview(8102, "创建").await;
    assert!(!get(index).await.contains("8101/TCP"));
    assert_eq!(post(COMMIT, &a).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(post(COMMIT, &b).await.status(), StatusCode::CONFLICT);
    assert!(get(index).await.contains("8101/TCP"));
    assert!(!get("/k8s?ns=sandbox").await.contains("8101/TCP"));
    let a = preview(8102, "更新").await;
    let b = preview(8103, "更新").await;
    assert_eq!(post(COMMIT, &a).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(post(COMMIT, &b).await.status(), StatusCode::CONFLICT);
    assert!(get(index).await.contains("8102/TCP"));
    assert_eq!(
        post(
            path,
            &encode(&yaml(80).replace("name: public", "name: public\n  namespace: default"))
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let logs = get("/system/logs?source=panel&q=K8s").await;
    assert!(
        logs.contains("perch-lab · Service sandbox/public") && !logs.contains("private-example")
    );
    let large = format!("# {}\n{}", "x".repeat(6100), yaml(8104));
    assert_eq!(post(path, &encode(&large)).await.status(), StatusCode::OK);
    assert_eq!(
        post(path, &encode(&"x".repeat(65537))).await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn panel_navigation_preserves_search_and_service_context() {
    let app = panel(true);
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let home = get("/?pause=1&span=15").await;
    assert!(home.contains("popovertarget=\"metrics-help\""));
    assert!(home.contains("aria-current=\"page\"") && home.contains("资源使用率"));
    assert!(!home.contains("/mark.svg") && !home.contains("<script"));
    for (query, target) in [
        ("我的网站打不开怎么办", "/system/services"),
        ("内存不够", "/system/processes"),
        ("怎么备份", "/backups"),
        ("我要安装软件", "/docker/new"),
    ] {
        let encoded = crate::ops::encode(query);
        let result =
            body(send(&app, &format!("/search?q={encoded}"), None, ORIGIN, "").await).await;
        assert!(
            result.contains(&format!("{target}?via={encoded}")),
            "{query}"
        );
    }
    let services = get("/system/services?via=demo").await;
    assert!(services.contains("/search?q=demo") && services.contains("返回搜索结果"));
    assert!(services.contains("demo-web.service?via=demo"));
    let detail = get("/system/services/system/demo-web.service?via=demo").await;
    assert!(detail.contains("unit=demo-web.service&amp;via=demo"));
    let logs = get("/system/logs?scope=system&unit=demo-web.service&via=demo").await;
    assert!(logs.contains("/system/services/system/demo-web.service?via=demo#recent-logs"));
    let invalid = send(
        &app,
        "/system/logs?via=demo&unexpected=no",
        None,
        ORIGIN,
        "",
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let special = get("/system/logs?via=web%26%23%22").await;
    assert!(special.contains("/search?q=web%26%23%22"));
    let unknown = get("/search?q=unknownZZ999").await;
    assert!(unknown.contains("没有匹配") && unknown.contains("常用搜索"));
}

#[tokio::test]
async fn fleet_demo_has_scoped_hosts_and_an_offline_recovery_path() {
    let app = panel(true);
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let home = get("/").await;
    assert!(home.contains("主机概览") && home.contains("多机演示"));
    let switch = send(&app, "/scenario/multi", Some(""), ORIGIN, "").await;
    assert_eq!(switch.status(), StatusCode::SEE_OTHER);
    let cookie = switch.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let landing = send(&app, "/", None, ORIGIN, cookie).await;
    assert_eq!(landing.headers()[header::LOCATION], "/fleet");
    let fleet = get("/fleet").await;
    for text in [
        "群集概览",
        "管理中心",
        "ubuntu-sg-01",
        "ubuntu-jp-01",
        "离线",
        "模拟数据",
    ] {
        assert!(fleet.contains(text), "{text}");
    }
    let jp = get("/nodes/jp/").await;
    assert!(jp.contains("ubuntu-jp-01") && jp.contains("href=\"/nodes/jp/docker\""));
    assert!(jp.contains("action=\"/nodes/jp/search\"") && !jp.contains("href=\"/docker\""));
    let detail = get("/nodes/jp/system/services").await;
    assert!(detail.contains("/nodes/jp/system/services/system/demo-web.service"));
    assert!(get("/fleet/offline").await.contains("重新检查"));
    assert_eq!(
        send(&app, "/nodes/de/docker", None, ORIGIN, "")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let prod = panel(false);
    let signed = send(&prod, "/login", Some(&format!("token={TOKEN}")), ORIGIN, "").await;
    let cookie = signed.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    for url in ["/fleet", "/nodes/jp/"] {
        assert_eq!(
            send(&prod, url, None, ORIGIN, cookie).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn demo_writes_stay_on_the_selected_server_across_tabs() {
    let app = panel(true);
    let url = "/nodes/jp/docker/new/nginx";
    let form = "name=tokyo-only&port=8080&confirm=yes";
    assert_eq!(
        send(&app, url, Some(form), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    let response = send(&app, url, Some(form), ORIGIN, "").await;
    let job = response.headers()[header::LOCATION].to_str().unwrap();
    assert!(job.starts_with("/nodes/jp/docker/jobs/"));
    tokio::task::yield_now().await;
    let get = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    assert!(get(job).await.contains("模拟部署完成"));
    assert!(get("/fleet/jobs").await.contains(job));
    assert!(get("/nodes/jp/docker").await.contains("tokyo-only"));
    for path in ["/docker", "/nodes/sg/docker", "/nodes/us/docker"] {
        assert!(!get(path).await.contains("tokyo-only"));
    }
    assert!(
        get("/nodes/sg/system/panel")
            .await
            .contains("当前主机承载管理中心")
    );
    assert!(
        !get("/nodes/jp/system/panel")
            .await
            .contains("当前主机承载管理中心")
    );
    assert!(get("/nodes/jp/system/checks").await.contains("Agent 状态"));
    assert_eq!(
        send(&app, "/nodes/us/system/panel", Some(""), ORIGIN, "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(get("/fleet/offline?check=1").await.contains("复查结果"));
}

#[tokio::test]
async fn module_names_and_agent_settings_are_searchable_in_context() {
    let app = panel(true);
    let get = async |path: &str| body(send(&app, path, None, ORIGIN, "").await).await;
    for (label, url) in [
        ("应用管理", "/docker"),
        ("网络管理", "/system/network"),
        ("备份与恢复", "/backups"),
        ("服务器设置", "/system/checks"),
        ("Docker 资源", "/docker"),
        ("文件备份", "/backups"),
    ] {
        let q = crate::ops::encode(label);
        assert!(
            get(&format!("/search?q={q}"))
                .await
                .contains(&format!("href=\"{url}?via={q}\"")),
            "{label}"
        );
    }
    let q = crate::ops::encode("Agent 状态");
    assert!(
        get(&format!("/nodes/us/search?q={q}"))
            .await
            .contains("/nodes/us/system/checks?via=")
    );
    assert!(!get("/search?q=agent").await.contains("/system/checks?via="));
    let services = get("/nodes/jp/system/services?scope=user").await;
    assert!(services.contains("perch-agent.service") && !services.contains("perch-panel.service"));
    for path in ["/nodes/jp/system", "/nodes/jp/system/maintenance"] {
        let body = get(path).await;
        assert!(
            !body.contains("/nodes/jp/system/panel") && !body.contains("/nodes/jp/system/access")
        );
    }
}

#[tokio::test]
async fn fleet_target_checks_permissions_before_dispatch() {
    use crate::fleet::{Call, Level, execute};
    let app = test_app(true);
    let mut call = Call::get("/system");
    assert_eq!(execute(&app, Level::Read, &call).await.unwrap().status, 200);
    call.path = "/docker/new/nginx".into();
    call.form = Some("name=fleet&port=8073".into());
    assert!(execute(&app, Level::Read, &call).await.is_err());
    assert_eq!(
        execute(&app, Level::Standard, &call).await.unwrap().status,
        200
    );
    call.path = "/system/maintenance".into();
    assert!(execute(&app, Level::Standard, &call).await.is_err());
    for path in [
        "/login",
        "/system/panel",
        "/api/fleet",
        "//evil",
        "/system/../login",
        "/files/%2e%2e/login",
        "/system/access",
    ] {
        call.path = path.into();
        assert!(execute(&app, Level::Full, &call).await.is_err(), "{path}");
    }
}

#[tokio::test]
async fn account_migration_is_bound_to_the_origin_session_and_current_file() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("perch-test-{}", auth::random_key()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("login");
    fs::write(&path, TOKEN).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut state = test_app(false);
    Arc::get_mut(&mut state.gate)
        .unwrap()
        .configure(path.clone(), TOKEN)
        .unwrap();
    let app = router(state);
    let sid = login_cookie(&app).await;
    let url = "/system/access/account";
    let form =
        format!("username=admin&current={TOKEN}&password=temporary-sample&repeat=temporary-sample");
    assert_eq!(send(&app, url, Some(&form), ORIGIN, "").await.status(), 303);
    for origin in ["null", "http://localhost:8787", "https://other.test"] {
        assert_eq!(
            send(&app, url, Some(&form), origin, &sid).await.status(),
            403
        );
    }
    assert_eq!(
        send(
            &app,
            url,
            Some(&form.replace("temporary-sample", "")),
            ORIGIN,
            &sid
        )
        .await
        .status(),
        400
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), TOKEN);
    fs::write(&path, "externally-changed").unwrap();
    assert_eq!(
        send(&app, url, Some(&form), ORIGIN, &sid).await.status(),
        409
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "externally-changed");
    fs::write(&path, TOKEN).unwrap();
    assert_eq!(
        send(&app, url, Some(&form), ORIGIN, &sid).await.status(),
        303
    );
    let raw = fs::read_to_string(&path).unwrap();
    assert!(auth::valid_file(&raw) && !auth::valid_file(&raw[..64]));
    assert!(!raw.contains(TOKEN) && !raw.contains("temporary-sample"));
    assert_eq!(
        send(&app, "/system/access", None, ORIGIN, &sid)
            .await
            .status(),
        303
    );
    let mut state = test_app(false);
    let origin = "https://panel.example.test";
    let mut gate = Gate::new(8787, raw.clone(), Some(origin.into())).unwrap();
    gate.configure(path.clone(), &raw).unwrap();
    state.gate = Arc::new(gate);
    let app = router(state);
    let post = |source: &str, fields: &str| {
        app.clone().oneshot(
            Request::post("/login")
                .header(header::HOST, "panel.example.test")
                .header(header::ORIGIN, source)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(fields.to_owned()))
                .unwrap(),
        )
    };
    let correct = "username=admin&password=temporary-sample";
    assert_eq!(post(ORIGIN, correct).await.unwrap().status(), 403);
    let ok = post(origin, correct).await.unwrap();
    assert_eq!(ok.status(), 303);
    assert!(
        ok.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("; Secure")
    );
    let malformed = post(origin, "temporary-sample=1&password=temporary-sample")
        .await
        .unwrap();
    assert_eq!(malformed.status(), 400);
    assert!(!body(malformed).await.contains("temporary-sample"));
    let mut previous = None;
    for fields in [
        format!("token={TOKEN}"),
        correct.replace("admin", "other"),
        correct.replace("sample", "wrong"),
    ]
    .iter()
    .cycle()
    .take(8)
    {
        let rejected = post(origin, fields).await.unwrap();
        assert_eq!(rejected.status(), 401);
        assert!(!rejected.headers().contains_key(header::SET_COOKIE));
        let page = body(rejected).await;
        if let Some(prior) = previous {
            assert_eq!(page, prior)
        }
        previous = Some(page);
    }
    assert_eq!(post(origin, correct).await.unwrap().status(), 429);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}
