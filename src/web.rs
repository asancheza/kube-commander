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
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
    pub namespace: Option<String>,
    pub demo: bool,
    pub port: u16,
    pub refresh_seconds: u64,
    pub prometheus: prometheus::Config,
}

struct WebState {
    options: Options,
    token: String,
    gate: Arc<Semaphore>,
}

fn router(options: Options) -> Router {
    let bytes: [u8; 32] = rand::random();
    let token = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let state = Arc::new(WebState {
        options,
        token,
        gate: Arc::new(Semaphore::new(1)),
    });
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(script))
        .route("/app.css", get(styles))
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
                Response::Bootstrap { contexts, current } => json!({
                    "type":"bootstrap", "contexts":contexts, "current":current,
                    "namespace":state.options.namespace, "demo":state.options.demo,
                    "refresh_seconds":state.options.refresh_seconds,
                }),
                Response::Rows(rows) => json!({"type":"rows","rows":rows}),
                Response::Overview(overview) => json!({"type":"overview","overview":overview}),
                Response::Metrics(metrics) => json!({"type":"metrics","metrics":metrics}),
                Response::Namespaces(namespaces) => {
                    json!({"type":"namespaces","namespaces":namespaces})
                }
                Response::Text(text) => json!({"type":"text","text":text}),
                Response::Mutated(text) => json!({"type":"mutated","text":text}),
            };
            value["warnings"] = json!(reply.warnings);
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
