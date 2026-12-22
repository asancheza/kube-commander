use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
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
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::backend::{self, Backend, Request, Response};
use crate::prometheus;

pub struct Options {
    pub allow_sensitive: bool,
    pub repos_dir: PathBuf,
    pub ssh: crate::ssh::Config,
    pub links: crate::links::Config,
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
    read_queue: Arc<Semaphore>,
    sessions: Arc<std::sync::Mutex<crate::local::Sessions>>,
    log: crate::command_log::Log,
}

fn router(options: Options) -> Router {
    let bytes: [u8; 32] = rand::random();
    let token = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let state = Arc::new(WebState {
        views: std::sync::Mutex::new(options.views.clone()),
        options,
        token,
        gate: Arc::new(Semaphore::new(1)),
        read_queue: Arc::new(Semaphore::new(8)),
        sessions: crate::local::Sessions::shared(),
        log: crate::command_log::Log::default(),
    });
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(script))
        .route("/app.css", get(styles))
        .route("/InterVariable.woff2", get(font))
        .route("/Inter-LICENSE.txt", get(font_license))
        .route("/api/command", post(command))
        .route("/api/local", post(local_command))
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
    if options.allow_sensitive {
        println!(
            "SENSITIVE OPERATIONS ENABLED · local shells, Git and Kubernetes writes use your permissions."
        );
    } else {
        println!(
            "READ-ONLY · restart with --allow-sensitive to enable confirmed writes and terminal sessions."
        );
    }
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
        ("x-frame-options", "SAMEORIGIN"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "content-security-policy",
            "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'self'; base-uri 'none'; form-action 'none'",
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
    #[serde(default)]
    review: bool,
}

fn error(status: StatusCode, message: impl Into<String>) -> HttpResponse {
    (status, Json(json!({"error":message.into()}))).into_response()
}

fn authentication_error(state: &WebState, headers: &HeaderMap) -> Option<HttpResponse> {
    if headers
        .get("x-kube-token")
        .and_then(|value| value.to_str().ok())
        != Some(&state.token)
    {
        return Some(error(
            StatusCode::FORBIDDEN,
            "Missing or invalid local session token. Reload the page.",
        ));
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
            return Some(error(
                StatusCode::FORBIDDEN,
                "Cross-origin requests are not allowed",
            ));
        }
    }
    None
}

#[derive(Deserialize)]
struct LocalEnvelope {
    request: crate::local::Request,
    confirmation: Option<String>,
}

async fn acquire_backend(
    state: &WebState,
    sensitive: bool,
) -> Result<OwnedSemaphorePermit, HttpResponse> {
    if sensitive {
        return state.gate.clone().try_acquire_owned().map_err(|_| {
            error(
                StatusCode::CONFLICT,
                "Another request is running; wait for it to finish",
            )
        });
    }
    let _queued = state.read_queue.clone().try_acquire_owned().map_err(|_| {
        error(
            StatusCode::CONFLICT,
            "The read queue is full; wait for pending requests to finish",
        )
    })?;
    match tokio::time::timeout(Duration::from_secs(30), state.gate.clone().acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        Ok(Err(_)) => Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The backend request gate is closed",
        )),
        Err(_) => Err(error(
            StatusCode::CONFLICT,
            "Timed out waiting for the backend; refresh after pending requests finish",
        )),
    }
}

async fn local_command(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Json(envelope): Json<LocalEnvelope>,
) -> HttpResponse {
    if let Some(error) = authentication_error(&state, &headers) {
        return error;
    }
    if envelope.request.sensitive() && (state.options.demo || !state.options.allow_sensitive) {
        return error(
            StatusCode::FORBIDDEN,
            "Sensitive local operations require --allow-sensitive and are disabled in demo mode",
        );
    }
    let permit = if envelope.request.exclusive() {
        let permit = match acquire_backend(&state, envelope.request.sensitive()).await {
            Ok(permit) => permit,
            Err(response) => return response,
        };
        Some(permit)
    } else {
        None
    };
    let options = crate::local::Options {
        root: state.options.repos_dir.clone(),
        links: state.options.links.clone(),
        ssh: state.options.ssh.clone(),
        kubeconfig: state.options.kubeconfig.clone(),
        allow_sensitive: state.options.allow_sensitive,
        demo: state.options.demo,
        log: state.log.clone(),
    };
    let sessions = state.sessions.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let backend = Backend::new(options.kubeconfig.clone(), Arc::new(AtomicBool::new(false)))
            .with_command_log(options.log.clone());
        crate::local::execute(
            &backend,
            &options,
            envelope.request,
            envelope.confirmation.as_deref(),
            &sessions,
        )
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(failure)) => error(StatusCode::BAD_REQUEST, format!("{failure:#}")),
        Err(failure) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Local worker failed: {failure}"),
        ),
    }
}

async fn command(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Json(mut envelope): Json<Envelope>,
) -> HttpResponse {
    if let Some(error) = authentication_error(&state, &headers) {
        return error;
    }
    if envelope.review {
        if let Request::Change {
            target,
            resource,
            change,
        } = &envelope.request
        {
            return match crate::operations::review(target, resource, change) {
                Ok(text) => {
                    Json(json!({"type":"report","title":"Review workload change","text":text}))
                        .into_response()
                }
                Err(failure) => error(StatusCode::BAD_REQUEST, format!("{failure:#}")),
            };
        }
        return error(
            StatusCode::BAD_REQUEST,
            "Review is supported for workload changes only",
        );
    }
    if let Request::Change { resource, .. } = &envelope.request
        && envelope.confirmation.as_deref() != Some(&resource.identity())
    {
        return error(
            StatusCode::BAD_REQUEST,
            "Confirm the exact resource identity",
        );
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
    let sensitive = matches!(
        &envelope.request,
        Request::Mutate { .. }
            | Request::UpdateQuota { .. }
            | Request::Change { .. }
            | Request::UtilityPod { .. }
    );
    if sensitive {
        if state.options.demo {
            return error(StatusCode::FORBIDDEN, "Mutations are disabled in demo mode");
        }
        if !state.options.allow_sensitive {
            return error(
                StatusCode::FORBIDDEN,
                "Sensitive operations are disabled; restart with --allow-sensitive to opt in",
            );
        }
    }
    let permit = match acquire_backend(&state, sensitive).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };
    let demo = state.options.demo;
    let kubeconfig = state.options.kubeconfig.clone();
    let prometheus = state.options.prometheus.clone();
    let log = state.log.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if demo {
            backend::demo(envelope.request)
        } else {
            Backend::new(kubeconfig, Arc::new(AtomicBool::new(false)))
                .with_prometheus(prometheus)
                .with_command_log(log)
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
                | Response::LocalShell(_)
                | Response::Session(_) => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "Use the managed local-operation API for this feature",
                    );
                }
                Response::Network(inventory) => json!({"type":"network","rows":inventory.rows,
                    "sources":inventory.report,"partial":inventory.partial,"inventory":inventory}),
                Response::DiscoveredTypes {
                    context,
                    types,
                    error,
                } => json!({"type":"types","context":context,"types":types,"error":error}),
                Response::Report { title, body } => {
                    json!({"type":"report","title":title,"text":body})
                }
                Response::Relations { context, uid, body } => {
                    json!({"type":"relations","context":context,"uid":uid,"text":body})
                }
                Response::Bootstrap { contexts, current } => {
                    let Ok(views) = state.views.lock() else {
                        return error(StatusCode::INTERNAL_SERVER_ERROR, "Views state unavailable");
                    };
                    json!({"type":"bootstrap", "contexts":contexts, "current":current,
                        "namespace":state.options.namespace, "demo":state.options.demo,
                        "refresh_seconds":state.options.refresh_seconds,"views":*views,
                        "allow_sensitive":state.options.allow_sensitive,
                        "repos_root":state.options.repos_dir,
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
            allow_sensitive: false,
            repos_dir: PathBuf::from("."),
            ssh: crate::ssh::Config::default(),
            links: crate::links::Config::default(),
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
        post_at(app, "/api/command", token, body, origin).await
    }

    async fn post_at(
        app: Router,
        path: &str,
        token: &str,
        body: Value,
        origin: Option<&str>,
    ) -> HttpResponse {
        let mut request = TestRequest::builder()
            .method("POST")
            .uri(path)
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
    async fn shared_reports_and_discovery_are_available_without_sensitive_opt_in() {
        let app = router(options());
        let token = token(app.clone()).await;
        let target = json!({"context":"demo-europe","namespace":"default"});
        for (request, expected) in [
            (json!({"op":"network","target":target}), "network"),
            (json!({"op":"discover_types","target":target}), "types"),
            (json!({"op":"permissions","target":target}), "report"),
            (
                json!({"op":"custom","target":target,"resource_type":{
                    "group":"batch","version":"v1","plural":"jobs","kind":"Job","namespaced":true
                }}),
                "rows",
            ),
        ] {
            let response =
                post_request(app.clone(), &token, json!({"request":request}), None).await;
            assert_eq!(response.status(), StatusCode::OK);
            let value: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1_000_000).await.unwrap())
                    .unwrap();
            assert_eq!(value["type"], expected);
        }
        let response = post_request(
            app,
            &token,
            json!({"request":{
            "op":"custom","target":target,"resource_type":{
                "group":"","version":"v1","plural":"secrets","kind":"Secret","namespaced":true
            }}}),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn local_api_enforces_token_origin_opt_in_and_demo_before_spawning() {
        let app = router(options());
        let token = token(app.clone()).await;
        let start = json!({"request":{"op":"session_start","target":{
            "context":"fixture","namespace":"default"},"session":{"mode":"local"},"cols":80,"rows":24},
            "confirmation":"RUN"});
        for (credential, origin, expected) in [
            ("invalid", None, StatusCode::FORBIDDEN),
            (
                token.as_str(),
                Some("https://other.example"),
                StatusCode::FORBIDDEN,
            ),
            (token.as_str(), None, StatusCode::FORBIDDEN),
        ] {
            assert_eq!(
                post_at(app.clone(), "/api/local", credential, start.clone(), origin)
                    .await
                    .status(),
                expected
            );
        }
        let response = post_at(
            app.clone(),
            "/api/local",
            &token,
            json!({"request":{"op":"session_list"}}),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let value: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                .unwrap();
        assert!(value["sessions"].as_array().unwrap().is_empty());
        let mut live = options();
        live.demo = false;
        let app = router(live);
        let token = super::tests::token(app.clone()).await;
        assert_eq!(
            post_at(app, "/api/local", &token, start, None)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    fn gate_state() -> Arc<WebState> {
        let bytes: [u8; 32] = rand::random();
        Arc::new(WebState {
            views: std::sync::Mutex::new(crate::views::Config::default()),
            options: options(),
            token: format!("{bytes:x?}"),
            gate: Arc::new(Semaphore::new(1)),
            read_queue: Arc::new(Semaphore::new(8)),
            sessions: crate::local::Sessions::shared(),
            log: crate::command_log::Log::default(),
        })
    }

    #[tokio::test]
    async fn read_requests_wait_without_queueing_sensitive_operations() {
        let state = gate_state();
        let busy = state.gate.clone().acquire_owned().await.unwrap();
        let queued_state = state.clone();
        let read = tokio::spawn(async move { acquire_backend(&queued_state, false).await });
        tokio::task::yield_now().await;
        assert!(!read.is_finished());
        assert_eq!(
            acquire_backend(&state, true).await.unwrap_err().status(),
            StatusCode::CONFLICT
        );
        drop(busy);
        let permit = tokio::time::timeout(Duration::from_secs(1), read)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(state.gate.available_permits(), 0);
        drop(permit);
        assert_eq!(state.gate.available_permits(), 1);
    }

    #[tokio::test]
    async fn read_queue_rejects_excess_pending_requests() {
        let state = gate_state();
        let _busy = state.gate.clone().acquire_owned().await.unwrap();
        let _queued = state
            .read_queue
            .clone()
            .acquire_many_owned(8)
            .await
            .unwrap();
        assert_eq!(
            acquire_backend(&state, false).await.unwrap_err().status(),
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn local_polling_does_not_wait_for_the_cluster_request_gate() {
        let state = gate_state();
        let _busy = state.gate.clone().acquire_owned().await.unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-kube-token", HeaderValue::from_str(&state.token).unwrap());
        let response = local_command(
            State(state),
            headers,
            Json(LocalEnvelope {
                request: crate::local::Request::SessionList,
                confirmation: None,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn workload_preview_is_read_only_but_execution_requires_opt_in() {
        let resource =
            crate::model::demo_resources(crate::model::Kind::Deployments, Some("default"))
                .remove(0);
        let target = json!({"context":"fixture","namespace":resource.namespace});
        let body = json!({"request":{"op":"change","target":target,"resource":resource,
            "change":{"action":"scale","replicas":0}},"review":true});
        let app = router(options());
        let token = token(app.clone()).await;
        let response = post_request(app, &token, body.clone(), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let value: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap())
                .unwrap();
        assert!(value["text"].as_str().unwrap().contains("Scaling down"));
        let mut live = options();
        live.demo = false;
        let app = router(live);
        let token = super::tests::token(app.clone()).await;
        let mut body = body;
        body["review"] = json!(false);
        body["confirmation"] = json!(resource.identity());
        assert_eq!(
            post_request(app, &token, body, None).await.status(),
            StatusCode::FORBIDDEN
        );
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
    async fn live_logs_stream_without_sensitive_opt_in_and_are_bounded_in_number() {
        let app = router(options());
        let token = token(app.clone()).await;
        let pod = json!({"name":"api-7d9f","namespace":"payments","uid":"u1","status":"","summary":"",
            "raw":{"kind":"Pod","spec":{"containers":[{"name":"api"},{"name":"proxy"}]}}});
        let target = json!({"context":"demo-europe","namespace":null});
        let call = |body: Value| {
            let app = app.clone();
            let token = token.clone();
            async move {
                let response =
                    post_at(app, "/api/local", &token, json!({"request": body}), None).await;
                let status = response.status();
                let body: Value = serde_json::from_slice(
                    &to_bytes(response.into_body(), 2_000_000).await.unwrap(),
                )
                .unwrap();
                (status, body)
            }
        };
        let (status, started) = call(json!({"op":"log_start","target":target,"resource":pod,
            "container":"proxy","tail":3}))
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        assert_eq!(started["type"], "log_stream");
        assert_eq!(started["container"], "proxy");
        assert_eq!(started["containers"].as_array().unwrap().len(), 2);
        assert_eq!(started["limits"]["lines"], crate::logstream::MAX_LINES);
        let id = started["id"].as_str().unwrap().to_owned();
        let last = started["last"].as_u64().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
        let (status, polled) = call(json!({"op":"log_poll","id":id,"after":last})).await;
        assert_eq!(status, StatusCode::OK, "{polled}");
        let lines = polled["lines"].as_array().unwrap();
        assert!(!lines.is_empty(), "new lines arrive after the first reply");
        assert!(
            lines
                .iter()
                .all(|line| line["seq"].as_u64().unwrap() > last)
        );
        assert!(lines[0]["text"].as_str().unwrap().contains("[DEMO]"));
        assert_eq!(polled["status"]["state"], "live");

        let (status, refused) = call(json!({"op":"log_start","target":target,"resource":pod,
            "container":"worker"}))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(refused["error"].as_str().unwrap().contains("not in pod"));
        let mut ids = vec![id.clone()];
        for _ in 0..3 {
            let (status, body) =
                call(json!({"op":"log_start","target":target,"resource":pod})).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            ids.push(body["id"].as_str().unwrap().to_owned());
        }
        let (status, full) = call(json!({"op":"log_start","target":target,"resource":pod})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(full["error"].as_str().unwrap().contains("maximum 4"));
        for id in &ids {
            let (status, _) = call(json!({"op":"log_stop","id":id})).await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, gone) = call(json!({"op":"log_poll","id":id,"after":0})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(gone["error"].as_str().unwrap().contains("open it again"));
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
