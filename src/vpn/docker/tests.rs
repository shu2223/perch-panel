use super::*;
use serde_json::json;
fn new_pair() -> Pair {
    Pair::generate(
        "9.8.7.6:19191".parse().unwrap(),
        crate::vpn::pair::Policy::parse("full", "", "1.1.1.1").unwrap(),
    )
    .unwrap()
}

#[test]
fn config_is_private_and_absent_from_metadata() {
    let keys = new_pair();
    let (bytes, fingerprint) = archive(&keys, b"binary").unwrap();
    let mut tar = tar::Archive::new(&bytes[..]);
    let mut entries = tar.entries().unwrap();
    let config = entries.next().unwrap().unwrap();
    assert_eq!(config.header().mode().unwrap(), 0o400);
    assert_eq!(config.header().uid().unwrap(), 0);
    let file = entries.next().unwrap().unwrap();
    assert_eq!(file.header().mode().unwrap(), 0o500);
    assert_eq!(file.path().unwrap().to_str(), Some("perch-node"));
    for name in FILES {
        let file = entries.next().unwrap().unwrap();
        assert_eq!(file.header().mode().unwrap(), 0o400);
        assert_eq!(
            file.path().unwrap().to_str().unwrap(),
            format!("perch-server/{name}")
        );
    }
    assert!(entries.next().is_none());
    let recovered = extract(&bytes, &fingerprint).unwrap();
    assert!(serde_json::to_vec(&keys.client).unwrap() == serde_json::to_vec(&recovered).unwrap());
    assert!(extract(&bytes, "bad").is_none());
    assert!(extract(&bytes[..512], &fingerprint).is_none());
    let body = container("9.8.7.6", 19191, &fingerprint);
    let raw = serde_json::to_string(&body).unwrap();
    assert!(!raw.contains(&serde_json::to_string(&keys.client).unwrap()));
    assert!(!raw.contains(&serde_json::to_string(&keys.server).unwrap()));
    let host = body.host_config.unwrap();
    assert_eq!(host.cap_add.as_deref().unwrap(), ["NET_ADMIN"]);
    assert_eq!(host.cap_drop.as_deref().unwrap(), ["ALL"]);
    assert_eq!(host.port_bindings.as_ref().unwrap().len(), 2);
    assert_eq!(host.sysctls.as_ref().unwrap()["net.ipv4.ip_forward"], "1");
    assert!(host.privileged != Some(true) && host.binds.is_none() && host.mounts.is_none());
    assert_eq!(host.port_bindings.unwrap(), bindings(19191));
}

fn inspect_reply(fingerprint: String) -> serde_json::Value {
    let body = container("9.8.7.6", 19191, &fingerprint);
    json!({"Id":"a".repeat(64),"Name":format!("/{NAME}"),"Config":body,"HostConfig":body.host_config,
    "State":{"Status":"running","Running":true,"Health":{"Status":"healthy"}},"NetworkSettings":{"Ports":bindings(19191)}})
}

#[test]
fn wrong_container_and_missing_port_never_yield_an_import() {
    let read = |v| parse(serde_json::from_value(v).unwrap());
    let mut v = inspect_reply("b".repeat(64));
    assert!(read(v.clone()).unwrap().ready());
    assert!(!read(v.clone()).unwrap().connected);
    v["Mounts"] = json!([{"Type":"tmpfs","Destination":"/run"}]);
    assert!(read(v.clone()).unwrap().ready());
    v["Mounts"][0]["Type"] = json!("bind");
    assert!(read(v.clone()).is_none());
    v["Mounts"] = json!([]);
    v["State"]["Health"]["Log"] = json!([{"Output":"connected","ExitCode":0}]);
    assert!(read(v.clone()).unwrap().connected);
    v["HostConfig"]["RestartPolicy"]["Name"] = json!("always");
    assert!(!read(v.clone()).unwrap().restart_expected);
    v["HostConfig"]["RestartPolicy"]["Name"] = json!("unless-stopped");
    v["State"]["Health"]["Status"] = json!("starting");
    assert!(!read(v.clone()).unwrap().ready());
    v["State"]["Health"]["Status"] = json!("healthy");
    v["HostConfig"]["NetworkMode"] = json!("host");
    assert!(read(v).is_none());
    let mut v = inspect_reply("b".repeat(64));
    v["NetworkSettings"]["Ports"]["19191/tcp"] = json!(null);
    assert!(!read(v.clone()).unwrap().ready());
    v["NetworkSettings"]["Ports"] = json!(bindings(19191));
    v["NetworkSettings"]["Ports"]["19191/udp"] = json!(null);
    assert!(!read(v.clone()).unwrap().ready());
    v["Config"]["Labels"] = json!({});
    assert!(read(v).is_none());
    let mut v = inspect_reply("b".repeat(64));
    v["Config"]["Image"] = json!("unrelated:latest");
    assert!(read(v).is_none());
}

#[tokio::test]
async fn engine_rolls_back_a_port_failure_then_deploys_without_replacing() {
    use axum::{
        Router,
        body::Bytes,
        http::{Method, StatusCode, Uri},
        response::IntoResponse,
    };
    use std::sync::{Arc, Mutex};
    let saved = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let archive_copy = saved.clone();
    let fp = Arc::new(Mutex::new(String::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let handler = move |method: Method, uri: Uri, body: Bytes| {
        let saved = archive_copy.clone();
        let fp = fp.clone();
        let attempts = attempts.clone();
        async move {
            let path = uri.path();
            let id = "a".repeat(64);
            if method == Method::GET && path.ends_with("/containers/perch-aerop31/json") {
                return if saved.lock().unwrap().is_empty() {
                    (StatusCode::NOT_FOUND, r#"{"message":"No such container"}"#).into_response()
                } else {
                    axum::Json(inspect_reply(fp.lock().unwrap().clone())).into_response()
                };
            }
            if method == Method::POST && path.ends_with("/images/create") {
                assert!(uri.query().unwrap().contains(&DIGEST[7..]));
                return "{\"status\":\"Pulled\"}\n".into_response();
            }
            if method == Method::POST && path.ends_with("/containers/create") {
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                *fp.lock().unwrap() = v["Labels"][FINGERPRINT].as_str().unwrap().to_owned();
                assert_eq!(v["Image"], format!("{REPO}@{DIGEST}"));
                assert_eq!(v["HostConfig"]["PortBindings"], json!(bindings(19191)));
                return (
                    StatusCode::CREATED,
                    axum::Json(json!({"Id":id,"Warnings":[]})),
                )
                    .into_response();
            }
            if method == Method::DELETE && path.ends_with(&id) {
                assert!(!uri.query().unwrap_or("").contains("force=true"));
                saved.lock().unwrap().clear();
                return StatusCode::NO_CONTENT.into_response();
            }
            if method == Method::PUT && path.ends_with("/archive") {
                assert!(extract(&body, &fp.lock().unwrap()).is_some());
                *saved.lock().unwrap() = body.to_vec();
                return StatusCode::OK.into_response();
            }
            if method == Method::GET && path.ends_with("/archive") {
                return saved.lock().unwrap().clone().into_response();
            }
            if method == Method::POST
                && path.ends_with("/start")
                && !saved.lock().unwrap().is_empty()
            {
                if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                    return StatusCode::NO_CONTENT.into_response();
                }
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    r#"{"message":"port is already allocated"}"#,
                )
                    .into_response();
            }
            StatusCode::BAD_REQUEST.into_response()
        }
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap()
    });
    let engine = Engine(
        bollard::Docker::connect_with_http(&endpoint, 4, bollard::API_DEFAULT_VERSION).unwrap(),
    );
    let app = crate::web_tests::test_app(true);
    let job = Job::new("部署节点", NAME.into());
    let install = async || deploy(&app, &engine, "9.8.7.6", 19191, new_pair(), &job).await;
    let err = install().await.unwrap_err();
    assert!(err.contains("端口已被占用"), "{err}");
    assert!(saved.lock().unwrap().is_empty());
    install().await.unwrap();
    let node = inspect(&engine).await.unwrap().unwrap();
    let keys = client(&engine, &node).await.unwrap();
    assert!(install().await.is_err());
    assert!(
        serde_json::to_vec(&client(&engine, &node).await.unwrap()).unwrap()
            == serde_json::to_vec(&keys).unwrap()
    );
    server.abort();
}
