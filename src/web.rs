use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request as HttpRequest, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response as HttpResponse},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Semaphore;

use crate::backend::{self, Backend, Request, Response};
use crate::prometheus;

pub struct Options {
    pub views: crate::views::Config,
    pub views_path: Option<PathBuf>,
    pub costs: crate::cost::Config,
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
    pub namespace: Option<String>,
    pub demo: bool,
    pub port: u16,
    pub refresh_seconds: u64,
    pub prometheus: prometheus::Config,
}

struct WebState {
    views: std::sync::Mutex<crate::views::Config>,
    options: Options,
    token: String,
    gate: Arc<Semaphore>,
}

fn router(options: Options) -> Router {
    let bytes: [u8; 32] = rand::random();
    let token = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let state = Arc::new(WebState {
        views: std::sync::Mutex::new(options.views.clone()),
        options,
        token,
        gate: Arc::new(Semaphore::new(1)),
    });
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(script))
        .route("/app.css", get(styles))
        .route("/InterVariable.woff2", get(font))
        .route("/Inter-LICENSE.txt", get(font_license))
        .route("/api/command", post(command))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

pub async fn serve(options: Options) -> anyhow::Result<()> {
    let port = options.port;
    let demo = options.demo;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    println!("Kube Commander · http://127.0.0.1:{port}");
    println!(
        "{}",
        if demo {
            "OFFLINE DEMO · no kubectl calls · mutations disabled"
        } else {
            "LOCAL ACCESS ONLY · anyone with access to this local server can use your Kubernetes credentials."
        }
    );
    println!("Ctrl+C to stop. Let any in-flight mutation finish before closing.");
    axum::serve(listener, router(options))
        .with_graceful_shutdown(async {
            if let Err(error) = tokio::signal::ctrl_c().await {
                eprintln!("Cannot listen for Ctrl+C: {error}");
            }
        })
        .await?;
    Ok(())
}

async fn guard(
    State(state): State<Arc<WebState>>,
    request: HttpRequest,
    next: Next,
) -> HttpResponse {
    let host = request
        .headers()
        .get("host")
        .and_then(|value| value.to_str().ok());
    if !valid_host(host, state.options.port) {
        return (StatusCode::FORBIDDEN, "Only localhost requests are allowed").into_response();
    }
    let mut response = next.run(request).await;
    for (name, value) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "content-security-policy",
            "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

fn valid_host(host: Option<&str>, port: u16) -> bool {
    host.is_some_and(|host| {
        host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
    })
}

async fn index(State(state): State<Arc<WebState>>) -> Html<String> {
    Html(include_str!("../web/index.html").replace("__KUBE_TOKEN__", &state.token))
}

async fn script() -> impl IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/javascript; charset=utf-8",
        )],
        include_str!("../web/app.js"),
    )
}

async fn styles() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../web/app.css"),
    )
}

async fn font() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "font/woff2")],
        include_bytes!("../docs/InterVariable.woff2").as_slice(),
    )
}

async fn font_license() -> impl IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        include_str!("../docs/Inter-LICENSE.txt"),
    )
}

#[derive(Deserialize)]
struct Envelope {
    request: Request,
    confirmation: Option<String>,
}

fn error(status: StatusCode, message: impl Into<String>) -> HttpResponse {
    (status, Json(json!({"error":message.into()}))).into_response()
}

async fn command(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Json(mut envelope): Json<Envelope>,
) -> HttpResponse {
    if headers
        .get("x-kube-token")
        .and_then(|value| value.to_str().ok())
        != Some(&state.token)
    {
        return error(
            StatusCode::FORBIDDEN,
            "Missing or invalid local session token. Reload the page.",
        );
    }
    if let Some(origin) = headers.get("origin") {
        let expected = [
            format!("http://127.0.0.1:{}", state.options.port),
            format!("http://localhost:{}", state.options.port),
        ];
        if !origin
            .to_str()
            .is_ok_and(|origin| expected.iter().any(|value| value == origin))
        {
            return error(
                StatusCode::FORBIDDEN,
                "Cross-origin requests are not allowed",
            );
        }
    }
    if let Request::Bootstrap { preferred } = &mut envelope.request
        && preferred.is_none()
    {
        *preferred = state.options.context.clone();
    }
    if let Request::ViewConfig { reload, source } = &envelope.request {
        if *reload && source.is_some() {
            return error(
                StatusCode::BAD_REQUEST,
                "Choose reload or new configuration, not both",
            );
        }
        let next = if let Some(source) = source {
            crate::views::Config::parse(source).map(Some)
        } else if *reload {
            crate::views::Config::load(state.options.views_path.as_deref()).map(Some)
        } else {
            Ok(None)
        };
        let next = match next {
            Ok(value) => value,
            Err(error) => {
                return self::error(
                    StatusCode::BAD_REQUEST,
                    format!("{error:#}; previous configuration retained"),
                );
            }
        };
        let Ok(mut current) = state.views.lock() else {
            return error(StatusCode::INTERNAL_SERVER_ERROR, "Views state unavailable");
        };
        if let Some(next) = next {
            *current = next;
        }
        return match serde_yaml_ng::to_string(&*current) {
            Ok(source) => {
                Json(json!({"type":"config","views":*current,"source":source})).into_response()
            }
            Err(error) => self::error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
        };
    }
    if let Request::UtilityPod {
        target,
        name,
        preset,
    } = &envelope.request
    {
        if let Err(error) = crate::utility::manifest(target, name, *preset) {
            return self::error(StatusCode::BAD_REQUEST, error.to_string());
        }
        if envelope.confirmation.as_deref()
            != Some(format!("{}/{name}", target.namespace.as_deref().unwrap_or("")).as_str())
        {
            return error(
                StatusCode::BAD_REQUEST,
                "Confirm the exact namespace/new-pod-name",
            );
        }
        if state.options.demo {
            return error(StatusCode::FORBIDDEN, "Mutations are disabled in demo mode");
        }
        eprintln!(
            "Utility pod requested: context={} namespace={} name={name}",
            target.context,
            target.namespace.as_deref().unwrap_or("")
        );
    }
    let row_kind = match &envelope.request {
        Request::Fetch { kind, .. } => Some(*kind),
        _ => None,
    };
    let row_key = match &envelope.request {
        Request::Events { .. } => "events".into(),
        Request::Rbac { .. } => "rbac".into(),
        Request::Fetch { kind, .. } => kind.resource().to_owned(),
        _ => String::new(),
    };
    if let Request::Mutate {
        target,
        kind,
        resource,
        action,
    } = &envelope.request
    {
        if envelope.confirmation.as_deref() != Some(&resource.identity()) {
            return error(
                StatusCode::BAD_REQUEST,
                "Confirmation must exactly match the resource identity",
            );
        }
        if state.options.demo {
            return error(StatusCode::FORBIDDEN, "Mutations are disabled in demo mode");
        }
        eprintln!(
            "Operation requested: context={} kind={} resource={} action={}",
            target.context,
            kind.resource(),
            resource.identity(),
            action.label()
        );
    }
    if let Request::UpdateQuota { resource, .. } = &envelope.request {
        if envelope.confirmation.as_deref() != Some(&resource.identity()) {
            return error(
                StatusCode::BAD_REQUEST,
                "Confirmation must exactly match namespace/name",
            );
        }
        if state.options.demo {
            return error(StatusCode::FORBIDDEN, "Mutations are disabled in demo mode");
        }
    }
    let Ok(permit) = state.gate.clone().try_acquire_owned() else {
        return error(
            StatusCode::CONFLICT,
            "Another Kubernetes request is running. Wait for it to finish.",
        );
    };
    let demo = state.options.demo;
    let kubeconfig = state.options.kubeconfig.clone();
    let prometheus = state.options.prometheus.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if demo {
            backend::demo(envelope.request)
        } else {
            Backend::new(kubeconfig, Arc::new(AtomicBool::new(false)))
                .with_prometheus(prometheus)
                .execute(envelope.request)
        }
    })
    .await;
    match result {
        Ok(Ok(reply)) => {
            let mut value = match reply.response {
                Response::Rbac(mut inventory) => {
                    let Ok(config) = state.views.lock() else {
                        return error(StatusCode::INTERNAL_SERVER_ERROR, "Views state unavailable");
                    };
                    config.sort_rows("rbac", &mut inventory.rows, None);
                    json!({"type":"rbac","rows":inventory.rows,"inventory":inventory,"warnings":inventory.warnings})
                }
                Response::Diagnostics(bundle) => json!({"type":"diagnostics","bundle":bundle}),
                Response::Argo(inventory) => {
                    let partial = inventory.partial();
                    json!({"type":"argo","rows":inventory.rows,"sources":inventory.sources,"partial":partial})
                }
                Response::SshNode(_)
                | Response::RepoRows(..)
                | Response::RepoEditor(_)
                | Response::Network(_)
                | Response::DiscoveredTypes { .. }
                | Response::LocalShell(_)
                | Response::Session(_)
                | Response::Report { .. }
                | Response::Relations { .. } => {
                    return error(StatusCode::BAD_REQUEST, "Requested feature is TUI-only");
                }
                Response::Bootstrap { contexts, current } => {
                    let Ok(views) = state.views.lock() else {
                        return error(StatusCode::INTERNAL_SERVER_ERROR, "Views state unavailable");
                    };
                    json!({"type":"bootstrap", "contexts":contexts, "current":current,
                        "namespace":state.options.namespace, "demo":state.options.demo,
                        "refresh_seconds":state.options.refresh_seconds,"views":*views,
                        "presets":[{"name":"busybox","image":crate::utility::Preset::Busybox.image(),"description":crate::utility::Preset::Busybox.description()},
                            {"name":"netshoot","image":crate::utility::Preset::Netshoot.image(),"description":crate::utility::Preset::Netshoot.description()}]})
                }
                Response::Rows(mut rows) => {
                    if row_kind == Some(crate::model::Kind::Nodes) {
                        state.options.costs.apply(&mut rows);
                    }
                    let Ok(config) = state.views.lock() else {
                        return error(StatusCode::INTERNAL_SERVER_ERROR, "Views state unavailable");
                    };
                    if let Some(kind) = row_kind {
                        let ty = crate::custom::Type {
                            group: String::new(),
                            version: "v1".into(),
                            plural: kind.resource().into(),
                            kind: "Resource".into(),
                            namespaced: kind.namespaced(),
                        };
                        crate::views::sort_resources(config.resource(kind, &ty), &mut rows, None);
                    } else {
                        config.sort_rows(&row_key, &mut rows, None);
                    }
                    json!({"type":"rows","rows":rows,"views":*config})
                }
                Response::Overview(overview) => json!({"type":"overview","overview":overview}),
                Response::Metrics(metrics) => json!({"type":"metrics","metrics":metrics}),
                Response::Namespaces(namespaces) => {
                    json!({"type":"namespaces","namespaces":namespaces})
                }
                Response::Text(text) => json!({"type":"text","text":text}),
                Response::Mutated(text) => json!({"type":"mutated","text":text}),
            };
            let mut warnings = reply.warnings;
            if let Some(existing) = value["warnings"].as_array() {
                warnings.extend(
                    existing
                        .iter()
                        .filter_map(|w| w.as_str().map(str::to_owned)),
                );
            }
            value["warnings"] = json!(warnings);
            Json(value).into_response()
        }
        Ok(Err(failure)) => error(StatusCode::BAD_GATEWAY, format!("{failure:#}")),
        Err(failure) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Kubernetes worker failed: {failure}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request as TestRequest,
    };
    use serde_json::Value;
    use tower::ServiceExt;

    fn options() -> Options {
        Options {
            views: crate::views::Config::default(),
            views_path: None,
            costs: crate::cost::Config::default(),
            kubeconfig: None,
            context: None,
            namespace: None,
            demo: true,
            port: 7878,
            refresh_seconds: 15,
            prometheus: prometheus::Config::default(),
        }
    }

    async fn token(app: Router) -> String {
        let response = app
            .oneshot(
                TestRequest::builder()
                    .uri("/")
                    .header("host", "127.0.0.1:7878")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = String::from_utf8(
            to_bytes(response.into_body(), 100_000)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        body.split("name=\"kube-token\" content=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_owned()
    }

    async fn post_request(
        app: Router,
        token: &str,
        body: Value,
        origin: Option<&str>,
    ) -> HttpResponse {
        let mut request = TestRequest::builder()
            .method("POST")
            .uri("/api/command")
            .header("host", "127.0.0.1:7878")
            .header("content-type", "application/json")
            .header("x-kube-token", token);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        app.oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn new_explorers_apply_filters_and_return_complete_rbac_evidence() {
        let app = router(options());
        let token = token(app.clone()).await;
        let target = json!({"context":"demo-europe","namespace":null});
        for event_type in ["Normal", "Warning"] {
            let response=post_request(app.clone(),&token,json!({"request":{"op":"events","target":target,
                "filter":{"event_type":event_type,"resource":null,"reason":null,"since_seconds":null}}}),None).await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                    .unwrap();
            let rows = body["rows"].as_array().unwrap();
            assert!(!rows.is_empty());
            assert!(rows.iter().all(|r| r["status"] == event_type));
        }
        let response = post_request(
            app,
            &token,
            json!({"request":{"op":"rbac","target":target,
            "subject":{"kind":"User","name":"alice","namespace":null,"groups":["developers"]}}}),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                .unwrap();
        assert!(!body["rows"].as_array().unwrap().is_empty());
        assert!(body["rows"].to_string().contains("verbs"));
        assert!(!body["warnings"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn configuration_validation_preserves_previous_views_and_utility_needs_confirmation() {
        let app = router(options());
        let token = token(app.clone()).await;
        let valid = "views:\n  v1/nodes:\n    columns: [NAME, STATUS]\n    sort: {column: NAME, descending: true}\n";
        let body = |source| json!({"request":{"op":"view_config","reload":false,"source":source}});
        assert_eq!(
            post_request(app.clone(), &token, body(Some(valid)), None)
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            post_request(
                app.clone(),
                &token,
                body(Some("views: {nodes: {columns: [UNKNOWN]}}")),
                None
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
        let response = post_request(app.clone(), &token, body(None), None).await;
        let config: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                .unwrap();
        assert_eq!(
            config["views"]["views"]["v1/nodes"]["sort"]["descending"],
            true
        );
        let mut request = json!({"request":{"op":"utility_pod","target":{"context":"demo-europe","namespace":"tools"},"name":"debug","preset":"netshoot"}});
        assert_eq!(
            post_request(app.clone(), &token, request.clone(), None)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        request["confirmation"] = json!("tools/debug");
        assert_eq!(
            post_request(app, &token, request, None).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn embedded_font_and_license_are_local_only() {
        for (path, content_type, asset) in [
            (
                "/InterVariable.woff2",
                "font/woff2",
                include_bytes!("../docs/InterVariable.woff2").as_slice(),
            ),
            (
                "/Inter-LICENSE.txt",
                "text/plain; charset=utf-8",
                include_str!("../docs/Inter-LICENSE.txt").as_bytes(),
            ),
        ] {
            for (host, expected) in [
                ("127.0.0.1:7878", StatusCode::OK),
                ("evil.example:7878", StatusCode::FORBIDDEN),
            ] {
                let response = router(options())
                    .oneshot(
                        TestRequest::builder()
                            .uri(path)
                            .header("host", host)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), expected);
                if expected == StatusCode::OK {
                    assert_eq!(response.headers()["content-type"], content_type);
                    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
                    assert_eq!(
                        to_bytes(response.into_body(), 1_000_000)
                            .await
                            .unwrap()
                            .as_ref(),
                        asset
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn local_demo_can_list_resources_and_remote_hosts_are_rejected() {
        let app = router(options());
        let local_token = token(app.clone()).await;
        let response = post_request(app.clone(), &local_token, json!({"request":{"op":"fetch","target":{"context":"demo","namespace":null},"kind":"nodes"}}), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                .unwrap();
        assert_eq!(body["rows"].as_array().unwrap().len(), 2);
        let response = app
            .oneshot(
                TestRequest::builder()
                    .uri("/")
                    .header("host", "evil.example:7878")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn rejects_missing_token_and_cross_origin_calls() {
        let app = router(options());
        let local_token = token(app.clone()).await;
        let body = json!({"request":{"op":"bootstrap","preferred":null}});
        assert_eq!(
            post_request(app.clone(), "", body.clone(), None)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post_request(app, &local_token, body, Some("http://evil.example"))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn mutation_requires_exact_confirmation_and_demo_never_writes() {
        let app = router(options());
        let local_token = token(app.clone()).await;
        let mut body = json!({"request":{"op":"mutate","target":{"context":"demo","namespace":null},
            "kind":"nodes","action":"drain","resource":{"name":"worker","uid":"1","namespace":null,"status":"","summary":"","raw":{}}}});
        assert_eq!(
            post_request(app.clone(), &local_token, body.clone(), None)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        body["confirmation"] = json!("worker");
        assert_eq!(
            post_request(app, &local_token, body, None).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn argo_api_returns_source_states_and_respects_namespace_scope() {
        let app = router(options());
        let local_token = token(app.clone()).await;
        let response=post_request(app,&local_token,json!({"request":{"op":"fetch","target":{"context":"demo-europe","namespace":"argocd"},"kind":"argo"}}),None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                .unwrap();
        assert_eq!(body["type"], "argo");
        assert_eq!(body["partial"], false);
        assert_eq!(body["rows"].as_array().unwrap().len(), 3);
        assert_eq!(body["sources"][2]["resource"], "workflows");
        assert_eq!(body["sources"][2]["state"], "available");
        assert_eq!(body["sources"][2]["count"], 0);
    }

    #[tokio::test]
    async fn quota_updates_require_namespace_name_confirmation_and_are_disabled_in_demo() {
        let app = router(options());
        let local_token = token(app.clone()).await;
        let resource =
            crate::model::demo_resources(crate::model::Kind::ResourceQuotas, None).remove(0);
        let mut body = json!({"request":{"op":"update_quota","target":{"context":"demo","namespace":null},"resource":resource,"hard":{"pods":"30"}}});
        assert_eq!(
            post_request(app.clone(), &local_token, body.clone(), None)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        body["confirmation"] = json!("payments/compute-budget");
        assert_eq!(
            post_request(app, &local_token, body, None).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn startup_returns_context_choices_and_metrics_honor_namespace_and_range() {
        let app = router(options());
        let local_token = token(app.clone()).await;
        let response = post_request(
            app.clone(),
            &local_token,
            json!({"request":{"op":"bootstrap","preferred":null}}),
            None,
        )
        .await;
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                .unwrap();
        assert_eq!(body["current"], "");
        assert_eq!(body["contexts"].as_array().unwrap().len(), 2);
        let response = post_request(
            app.clone(),
            &local_token,
            json!({"request":{"op":"overview","target":{"context":"demo-europe","namespace":"payments"}}}),
            None,
        ).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 500_000).await.unwrap())
                .unwrap();
        assert_eq!(body["overview"]["cluster"]["name"]["data"], "demo-cluster");
        assert_eq!(
            body["overview"]["cluster"]["version"]["status"],
            "available"
        );
        assert_eq!(body["overview"]["cluster"]["version"]["data"], "v1.34.1");
        let response=post_request(app,&local_token,json!({"request":{"op":"metrics","target":{"context":"demo-europe","namespace":"payments"},"range":"6h"}}),None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 500_000).await.unwrap())
                .unwrap();
        assert_eq!(
            body["metrics"]["live"]["pods"]["data"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(body["metrics"]["history"]["range"], "6h");
        assert_eq!(
            body["metrics"]["history"]["series"]["data"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
    }
}
