use super::*;
use axum::{
    Router,
    http::{HeaderMap, Method, Uri, header},
};
use serde_json::Value;

#[test]
fn configuration_is_explicit_and_unambiguous() {
    assert!(Source::select(Some("".into()), None).is_err());
    assert!(Source::select(None, None).unwrap().is_none());
    assert!(Source::select(None, Some("0".into())).unwrap().is_none());
    assert!(Source::select(None, Some("typo".into())).is_err());
    assert!(Source::select(Some("test".into()), Some("1".into())).is_err());
}

#[tokio::test]
async fn insecure_transports_and_credential_plugins_are_refused_before_client_creation() {
    let make = |url: &str| Config::new(url.parse().unwrap());
    let reject = |config| assert!(Cluster::connect("test".into(), config).is_err());
    reject(make("http://example.invalid"));
    let secure = make("https://example.invalid");
    let mut insecure = secure.clone();
    insecure.accept_invalid_certs = true;
    reject(insecure);
    let mut exec = secure.clone();
    exec.auth_info.exec = Some(Default::default());
    reject(exec);
    let mut provider = secure.clone();
    provider.auth_info.auth_provider = Some(Default::default());
    reject(provider);
    assert!(Cluster::connect("test".into(), secure).is_ok());
}

async fn fake_api(
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, String) {
    let query = uri.query().unwrap_or_default();
    let path = uri.path();
    if method == Method::PATCH {
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "application/merge-patch+json"
        );
        let patch: Value = serde_json::from_str(&body).unwrap();
        if patch["metadata"]["resourceVersion"] == "stale" {
            return (StatusCode::CONFLICT, "private error".into());
        }
        assert_eq!(patch["metadata"]["resourceVersion"], "7");
        match path {
            "/apis/apps/v1/namespaces/dev/deployments/web/scale" => {
                assert_eq!(patch["spec"], json!({"replicas": 0}));
                return (StatusCode::OK, json!({"spec": {"replicas": 0}}).to_string());
            }
            "/apis/apps/v1/namespaces/dev/deployments/web" => {
                let stamp = &patch["spec"]["template"]["metadata"]["annotations"]["kubectl.kubernetes.io/restartedAt"];
                stamp.as_str().unwrap().parse::<Timestamp>().unwrap();
                return (
                    StatusCode::OK,
                    json!({"metadata": {"name":"web"}}).to_string(),
                );
            }
            _ => return (StatusCode::NOT_FOUND, String::new()),
        }
    }
    assert_eq!(method, Method::GET);
    let response = match path {
        "/api/v1/namespaces/dev/pods/web-123/log" => {
            for expected in [
                "container=sidecar",
                "limitBytes=65536",
                "tailLines=100",
                "timestamps=true",
            ] {
                assert!(query.contains(expected));
            }
            if query.contains("previous=true") {
                return (StatusCode::OK, "prior instance".to_string());
            }
            return (StatusCode::OK, "x".repeat(LOG_LIMIT + 100));
        }
        "/apis/apps/v1/namespaces/dev/deployments/web" => {
            json!({"metadata":{"name":"web","resourceVersion":"7"}})
        }
        "/api/v1/namespaces/other/pods" => return (StatusCode::FORBIDDEN, "private error".into()),
        _ => {
            assert!(query.contains(&format!("limit={LIST_LIMIT}")));
            let name = match path {
                "/api/v1/namespaces" => "dev",
                "/api/v1/namespaces/dev/pods" => "web-123",
                "/api/v1/namespaces/dev/services" => "web-svc",
                "/apis/apps/v1/namespaces/dev/deployments" => "web",
                _ => return (StatusCode::NOT_FOUND, String::new()),
            };
            json!({
                "metadata":{"continue": if name == "dev" { "next-page" } else { "" }},
                "items":[{"metadata":{"name":name}}]
            })
        }
    };
    (StatusCode::OK, response.to_string())
}

#[tokio::test]
async fn loopback_checks_scoping_logs_and_conditional_patches() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(fake_api);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    // Only the in-process mock uses HTTP. Never read a user's configuration in tests.
    let cluster = Cluster {
        context: "loopback".into(),
        namespace: "dev".into(),
        client: Client::try_from(Config::new(uri.parse().unwrap())).unwrap(),
    };
    let spaces = cluster.namespaces().await.unwrap();
    assert_eq!(spaces.items, ["dev"]);
    assert!(spaces.truncated);
    let pods = cluster.pods("dev").await.unwrap();
    assert!(!pods.truncated);
    assert_eq!(pods.items[0].metadata.name.as_deref(), Some("web-123"));
    let services = cluster.services("dev").await.unwrap();
    assert_eq!(services.items[0].metadata.name.as_deref(), Some("web-svc"));
    let deployments = cluster.deployments("dev").await.unwrap();
    assert_eq!(deployments.items[0].metadata.name.as_deref(), Some("web"));
    let item = cluster.deployment("dev", "web").await.unwrap();
    assert_eq!(item.metadata.resource_version.as_deref(), Some("7"));
    let logs = cluster
        .logs("dev", "web-123", "sidecar", false)
        .await
        .unwrap();
    assert_eq!(logs.len(), LOG_LIMIT);
    assert_eq!(
        cluster
            .logs("dev", "web-123", "sidecar", true)
            .await
            .unwrap(),
        "prior instance"
    );
    let denied = cluster.pods("other").await.err().unwrap();
    assert_eq!(denied.0, StatusCode::FORBIDDEN);
    assert!(!denied.1.contains("private error"));
    for change in [Change::Scale(0), Change::Restart] {
        cluster.change("dev", "web", "7", change).await.unwrap();
        let conflict = cluster
            .change("dev", "web", "stale", change)
            .await
            .unwrap_err();
        assert_eq!(conflict.0, StatusCode::CONFLICT);
        assert!(!conflict.1.contains("private error"));
    }
    server.abort();
}

#[tokio::test]
async fn kubeconfig_exposes_only_named_contexts_and_their_own_namespaces() {
    let file: Kubeconfig=serde_json::from_value(json!({
        "apiVersion":"v1","kind":"Config","current-context":"blue",
        "contexts":[
            {"name":"blue","context":{"cluster":"one","namespace":"dev","user":"viewer"}},
            {"name":"green/test & admin","context":{"cluster":"two","namespace":"prod","user":"viewer"}}
        ],
        "clusters":[{"name":"one","cluster":{"server":"https://one.invalid"}},
            {"name":"two","cluster":{"server":"https://two.invalid"}}],
        "users":[{"name":"viewer","user":{"token":"fake-test-token"}}]
    })).unwrap();
    assert_eq!(Cluster::contexts(file.clone(), "").unwrap().len(), 1);
    assert!(Cluster::contexts(file.clone(), "unknown").is_err());
    let clusters = Cluster::contexts(file, "blue,green/test & admin").unwrap();
    assert_eq!(
        (&*clusters[0].namespace, &*clusters[1].namespace),
        ("dev", "prod")
    );
    assert_eq!(
        crate::k8s::view::link("/k8s?ns=prod".into(), Some(&clusters[1].context)),
        "/k8s?ns=prod&cluster=green%2Ftest+%26+admin"
    );
}

#[tokio::test]
async fn metrics_negotiation_and_api_dry_runs_preserve_method_version_and_scope() {
    use crate::k8s::manifest::Plan;
    use std::sync::{Arc, Mutex};
    let records = Arc::new(Mutex::new(Vec::new()));
    let saved = records.clone();
    let app=Router::new().fallback(move |method:Method,uri:Uri,headers:HeaderMap,body:String|{
        let saved=saved.clone();
        async move{
            let missing=(StatusCode::NOT_FOUND,json!({"kind":"Status","apiVersion":"v1","status":"Failure","code":404,"reason":"NotFound","message":"private"}).to_string());
            if method==Method::GET{
                let value=match uri.path(){
                    "/apis/metrics.k8s.io/v1/nodes"=>return missing,
                    "/apis/metrics.k8s.io/v1beta1/nodes"=>json!({"items":[{"usage":{"cpu":"90m"}}]}),
                    "/apis/metrics.k8s.io/v1/namespaces/dev/pods"=>json!({"items":[{"metadata":{"name":"sample"}}]}),
                    "/api/v1/namespaces/dev/services/new"=>return missing,
                    "/api/v1/namespaces/dev/services/old"=>json!({"metadata":{"name":"old","resourceVersion":"806"}}),
                    _=>return (StatusCode::FORBIDDEN,"forbidden".into()),
                };
                return (StatusCode::OK,value.to_string());
            }
            let data:Value=serde_json::from_str(&body).unwrap();
            saved.lock().unwrap().push((method,uri,headers[header::CONTENT_TYPE].to_str().unwrap().to_owned(),data));
            (StatusCode::OK,"{}".to_owned())
        }
    });
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let c = Cluster {
        context: "test".into(),
        namespace: "dev".into(),
        client: Client::try_from(Config::new(url.parse().unwrap())).unwrap(),
    };
    assert_eq!(
        c.metrics(None).await.unwrap().items[0]["usage"]["cpu"],
        "90m"
    );
    assert_eq!(
        c.metrics(Some("dev")).await.unwrap().items[0]["metadata"]["name"],
        "sample"
    );
    assert!(c.metrics(Some("denied")).await.is_err());
    for name in ["new", "old"] {
        let doc = format!(
            "apiVersion: v1\nkind: Service\nmetadata: {{name: {name}}}\nspec: {{ports: [{{port: 80}}]}}"
        );
        let mut plan = Plan::parse("dev", &doc).unwrap();
        c.review(&mut plan).await.unwrap();
        c.submit(&plan, false).await.unwrap();
    }
    c.schedule("worker-1", "17", true).await.unwrap();
    server.abort();
    let rec = records.lock().unwrap();
    assert_eq!(rec.len(), 5);
    for (i, (method, uri, kind, doc)) in rec[..4].iter().enumerate() {
        let query = uri.query().unwrap();
        assert_eq!(query.contains("dryRun=All"), i % 2 == 0);
        assert!(query.contains("fieldValidation=Strict") && !query.contains("force="));
        assert_eq!(doc["metadata"]["namespace"], "dev");
        assert_eq!(doc["spec"]["ports"][0]["port"], 80);
        if i < 2 {
            assert_eq!(method, Method::POST);
            assert_eq!(uri.path(), "/api/v1/namespaces/dev/services");
            assert!(doc["metadata"].get("resourceVersion").is_none());
        } else {
            assert_eq!(method, Method::PATCH);
            assert_eq!(uri.path(), "/api/v1/namespaces/dev/services/old");
            assert_eq!(kind, "application/apply-patch+yaml");
            assert_eq!(doc["metadata"]["resourceVersion"], "806");
        }
    }
    assert_eq!(rec[4].1.path(), "/api/v1/nodes/worker-1");
    assert_eq!(
        rec[4].3,
        json!({"metadata":{"resourceVersion":"17"},"spec":{"unschedulable":true}})
    );
}
