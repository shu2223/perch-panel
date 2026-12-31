use super::*;
use crate::vpn::PATH;

#[tokio::test]
async fn shadowrocket_is_scoped_and_secrets_require_explicit_post() {
    let app = panel(true);
    let url = "/nodes/jp/system/network/vpn";
    let get = async |url: &str| body(send(&app, url, None, ORIGIN, "").await).await;
    let post = async |url: &str, data: &str| send(&app, url, Some(data), ORIGIN, "").await;
    assert!(get("/nodes/jp/").await.contains(&format!("href=\"{url}\"")));
    assert!(get("/nodes/jp/search?q=VPN").await.contains(url));
    let setup = get(url).await;
    assert!(
        setup.contains("一键部署节点")
            && setup.contains("<input required name=\"host\"")
            && setup.contains("<input required name=\"port\"")
    );
    for data in [
        "op=deploy&host=ss.example.com&port=8787",
        "op=deploy&port=8388&host=127.0.0.1",
        "op=deploy&host=invalid%40evil.com&port=8388",
        "op=deploy&host=ss.example.com&port=443",
        "op=deploy&host=ss.example.com&port=8388&image=evil",
    ] {
        assert_eq!(post(url, data).await.status(), StatusCode::BAD_REQUEST);
    }
    let deploy = "host=jp.example.org&port=19191&op=deploy";
    assert_eq!(
        send(&app, url, Some(deploy), "null", "").await.status(),
        StatusCode::FORBIDDEN
    );
    let job = post(url, deploy).await;
    assert_eq!(job.status(), StatusCode::SEE_OTHER);
    let loc = job.headers()[header::LOCATION].to_str().unwrap();
    assert!(loc.starts_with("/nodes/jp/docker/jobs/"));
    tokio::time::timeout(Duration::from_secs(4), async {
        while !get(loc).await.contains("导入 Shadowrocket") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let state = get(url).await;
    assert!(!state.contains("ss://") && state.contains("jp.example.org:19191"));
    assert!(get(PATH).await.contains("一键部署节点"));
    let id = field(&state, "id");
    let reveal = format!("op=reveal&id={id}&host=jp.example.org");
    let r = post(url, &reveal).await;
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    let code = body(r).await;
    assert!(code.contains("vpn-qr") && code.contains("@jp.example.org:19191#Perch-Demo"));
    let token = code
        .split_once("ss://")
        .unwrap()
        .1
        .split('@')
        .next()
        .unwrap();
    assert!(!get(loc).await.contains(token));
    assert!(!get(url).await.contains(token));
    assert_eq!(post(PATH, &reveal).await.status(), StatusCode::CONFLICT);
    let del = format!("{url}/delete");
    let confirm = format!("confirm=yes&id={id}");
    assert_eq!(post(&del, &confirm).await.status(), StatusCode::CONFLICT);
    let stop = format!("op=stop&id={id}");
    assert_eq!(post(url, &stop).await.status(), StatusCode::SEE_OTHER);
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
async fn shadowrocket_agent_grants_are_enforced() {
    use crate::fleet::{Call, Level, execute};
    let app = test_app(true);
    let mut call = Call::get(PATH);
    assert_eq!(execute(&app, Level::Read, &call).await.unwrap().status, 403);
    assert_eq!(
        execute(&app, Level::Standard, &call).await.unwrap().status,
        200
    );
    call.form = Some("op=reveal&id=test&host=example.org".into());
    assert!(execute(&app, Level::Read, &call).await.is_err());
    call.path = format!("{PATH}/delete");
    call.form = Some("id=test&confirm=yes".into());
    assert!(execute(&app, Level::Standard, &call).await.is_err());
    assert_eq!(execute(&app, Level::Full, &call).await.unwrap().status, 409);
}
