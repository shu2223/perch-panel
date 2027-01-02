use super::*;
use crate::vpn::PATH;

#[tokio::test]
async fn aerop31_is_scoped_and_secrets_require_explicit_post() {
    let app = panel(true);
    let url = "/nodes/jp/system/network/vpn/p31";
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let post = async |url: &str, data: &str| send(&app, url, Some(data), ORIGIN, "").await;
    assert!(get("/nodes/jp/").await.contains(&format!("href=\"{url}\"")));
    assert!(get("/nodes/jp/search?q=VPN").await.contains(url));
    assert!(get("/nodes/jp/search?q=P3.1").await.contains(url));
    let setup = get(url).await;
    assert!(
        setup.contains("一键部署节点")
            && setup.contains("<input required name=\"host\"")
            && setup.contains("<input required name=\"port\"")
    );
    for data in [
        "op=deploy&host=9.8.7.6&port=8787",
        "op=deploy&port=42000&host=127.0.0.1",
        "op=deploy&host=invalid%40evil.com&port=42000",
        "op=deploy&host=9.8.7.6&port=443",
        "op=deploy&host=9.8.7.6&port=42000&image=evil",
    ] {
        assert_eq!(post(url, data).await.status(), StatusCode::BAD_REQUEST);
    }
    for bad in [
        "mode=split",
        "mode=full&routes=8.8.8.0%2F24",
        "dns=127.0.0.1",
        "mode=split&routes=9.8.7.0%2F24",
        "dns=9.8.7.6",
        "mode=pair",
    ] {
        assert_eq!(
            post(url, &format!("op=deploy&host=9.8.7.6&port=19191&{bad}"))
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert!(setup.contains("value=\"native\" checked"));
    assert!(setup.contains("value=\"docker\""));
    let deploy = "host=9.8.7.6&port=19191&op=deploy&backend=native";
    assert_eq!(
        send(&app, url, Some(deploy), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    let job = post(url, deploy).await;
    assert_eq!(job.status(), StatusCode::SEE_OTHER);
    let loc = job.headers()[header::LOCATION].to_str().unwrap();
    assert!(loc.starts_with("/nodes/jp/docker/jobs/"));
    tokio::time::timeout(Duration::from_secs(4), async {
        while !get(loc).await.contains("显示 P3.1 二维码") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let state = get(url).await;
    assert!(!state.contains("aerop://3.1/") && state.contains("9.8.7.6:19191"));
    assert!(get(PATH).await.contains("一键部署节点"));
    assert!(state.contains("原生部署") && state.contains("客户端联网") && state.contains("未验证"));
    let id = field(&state, "id");
    assert_eq!(
        post(url, &format!("op=restart&id={id}")).await.status(),
        StatusCode::SEE_OTHER
    );
    let reveal = format!("op=reveal&id={id}&host=9.8.7.6");
    let r = post(url, &reveal).await;
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    let code = body(r).await;
    assert!(code.contains("vpn-qr") && code.contains("#Perch-Demo"));
    let token = code
        .split_once("aerop://3.1/")
        .unwrap()
        .1
        .split('#')
        .next()
        .unwrap();
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    let download = format!("op=download&id={id}");
    let response = post(url, &download).await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        response.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains(".zip")
    );
    let data = axum::body::to_bytes(response.into_body(), 32768)
        .await
        .unwrap();
    assert!(B64.decode(token).unwrap().as_slice() == data.as_ref());
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).unwrap();
    assert_eq!(zip.len(), 4);
    for name in ["ca.der", "cert.der", "secret.key"] {
        assert!(zip.by_name(name).unwrap().size() > 32);
    }
    let mut config = String::new();
    std::io::Read::read_to_string(&mut zip.by_name("p3.toml").unwrap(), &mut config).unwrap();
    assert!(config.contains("9.8.7.6:19191") && config.contains("full"));
    assert!(!get(loc).await.contains(token));
    assert!(!get(url).await.contains(token));
    assert_eq!(post(PATH, &reveal).await.status(), StatusCode::CONFLICT);
    let del = format!("{url}/delete");
    let confirm = format!("confirm=yes&id={id}");
    assert_eq!(post(&del, &confirm).await.status(), StatusCode::CONFLICT);
    let stop = format!("op=stop&id={id}");
    assert_eq!(post(url, &stop).await.status(), StatusCode::SEE_OTHER);
    assert_eq!(post(url, &download).await.status(), StatusCode::CONFLICT);
    assert_eq!(post(url, &reveal).await.status(), StatusCode::CONFLICT);
    assert_eq!(
        post(url, &format!("op=start&id={id}")).await.status(),
        StatusCode::SEE_OTHER
    );
    assert!(body(post(url, &reveal).await).await.contains(token));
    post(url, &stop).await;
    assert_eq!(post(&del, &confirm).await.status(), StatusCode::SEE_OTHER);
    assert!(get(url).await.contains("一键部署节点"));
    assert_eq!(post(url, &stop).await.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn aerop31_agent_grants_are_enforced() {
    use crate::fleet::{Call, Level, execute};
    let app = test_app(true);
    let mut old = Call::get("/system/network/vpn");
    old.form = Some("op=deploy&host=9.8.7.6&port=19191".into());
    assert!(execute(&app, Level::Full, &old).await.is_err());
    old.path = "/system/network/vpn/p2".into();
    assert!(execute(&app, Level::Full, &old).await.is_err());
    let mut call = Call::get(PATH);
    assert_eq!(execute(&app, Level::Read, &call).await.unwrap().status, 403);
    assert_eq!(
        execute(&app, Level::Standard, &call).await.unwrap().status,
        200
    );
    call.form = Some("op=deploy&backend=native&host=9.8.7.6&port=19191".into());
    assert!(execute(&app, Level::Standard, &call).await.is_err());
    call.form = Some("op=reveal&id=test&host=example.org".into());
    assert!(execute(&app, Level::Read, &call).await.is_err());
    call.path = format!("{PATH}/delete");
    call.form = Some("id=test&confirm=yes".into());
    assert!(execute(&app, Level::Standard, &call).await.is_err());
    assert_eq!(execute(&app, Level::Full, &call).await.unwrap().status, 409);
}

#[tokio::test]
async fn gateway_setup_does_not_require_a_docker_socket() {
    let app = panel(false);
    let login = send(&app, "/login", Some(&format!("token={TOKEN}")), ORIGIN, "").await;
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let page = send(&app, PATH, None, ORIGIN, cookie).await;
    assert_eq!(page.status(), StatusCode::OK);
    let html = body(page).await;
    assert!(html.contains("原生部署") && html.contains("Docker") && html.contains("systemd"));
    if !crate::access::root() {
        let post = send(
            &app,
            PATH,
            Some("op=deploy&backend=native&host=9.8.7.6&port=42000"),
            ORIGIN,
            cookie,
        )
        .await;
        assert_eq!(post.status(), StatusCode::FORBIDDEN);
    }
}
