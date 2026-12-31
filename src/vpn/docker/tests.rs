use super::*;

#[test]
fn config_is_private_and_absent_from_metadata() {
    let pass = super::super::secret();
    let bytes = archive(&pass).unwrap();
    let mut tar = tar::Archive::new(&bytes[..]);
    for entry in tar.entries().unwrap() {
        let file = entry.unwrap();
        assert_eq!(file.header().mode().unwrap(), 0o400);
        assert_eq!(file.header().uid().unwrap(), 65534);
    }
    assert_eq!(extract(&bytes).as_deref(), Some(pass.as_str()));
    assert!(extract(&archive("wrong").unwrap()).is_none());
    let body = container("ss.example.org", 19191);
    let raw = serde_json::to_string(&body).unwrap();
    assert!(!raw.contains(&pass) && !raw.contains("password"));
    let host = body.host_config.unwrap();
    assert!(host.privileged != Some(true) && host.binds.is_none() && host.mounts.is_none());
    assert_eq!(host.port_bindings.unwrap(), bindings(19191));
}

fn inspect_reply() -> serde_json::Value {
    let body = container("ss.example.org", 19191);
    json!({"Id":"a".repeat(64),"Name":format!("/{NAME}"),"Config":body,"HostConfig":body.host_config,
    "State":{"Status":"running","Running":true},"NetworkSettings":{"Ports":bindings(19191)}})
}

#[test]
fn wrong_container_and_missing_udp_never_yield_an_import() {
    let read = |v| parse(serde_json::from_value(v).unwrap());
    let mut v = inspect_reply();
    assert!(read(v.clone()).unwrap().ready());
    v["NetworkSettings"]["Ports"]["8388/udp"] = json!(null);
    assert!(!read(v.clone()).unwrap().ready());
    v["Config"]["Labels"] = json!({});
    assert!(read(v).is_none());
    let mut v = inspect_reply();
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let handler = move |method: Method, uri: Uri, body: Bytes| {
        let saved = archive_copy.clone();
        let attempts = attempts.clone();
        async move {
            let path = uri.path();
            let id = "a".repeat(64);
            if method == Method::GET && path.ends_with("/containers/perch-shadowrocket/json") {
                return if saved.lock().unwrap().is_empty() {
                    (StatusCode::NOT_FOUND, r#"{"message":"No such container"}"#).into_response()
                } else {
                    axum::Json(inspect_reply()).into_response()
                };
            }
            if method == Method::POST && path.ends_with("/images/create") {
                assert!(uri.query().unwrap().contains(&DIGEST[7..]));
                return "{\"status\":\"Pulled\"}\n".into_response();
            }
            if method == Method::POST && path.ends_with("/containers/create") {
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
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
                assert!(extract(&body).is_some());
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
    let id = "a".repeat(64);
    let install = async || deploy(&app, &engine, "ss.example.org", 19191, &job).await;
    let err = install().await.unwrap_err();
    assert!(err.contains("端口已被占用"), "{err}");
    assert!(saved.lock().unwrap().is_empty());
    install().await.unwrap();
    let pass = password(&engine, &id).await.unwrap();
    assert_eq!(pass.len(), 32);
    assert!(install().await.is_err());
    assert_eq!(password(&engine, &id).await.unwrap(), pass);
    server.abort();
}
