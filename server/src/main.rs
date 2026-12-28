mod schedule;
mod store;

use axum::{
    Router,
    body::Bytes,
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{StatusCode as Status, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use omni_lines::catalog;
use schedule::Shared;
use std::{
    collections::HashMap,
    env, fs,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};
use store::Catalog;

struct Limits {
    start: Instant,
    requests: HashMap<IpAddr, u16>,
    proxy: Option<IpAddr>,
}
impl Limits {
    fn allow(&mut self, addr: IpAddr) -> bool {
        if self.start.elapsed().as_secs() >= 60 {
            self.requests.clear();
            self.start = Instant::now();
        }
        if self.requests.len() >= 65536 && !self.requests.contains_key(&addr) {
            return false;
        }
        let used = self.requests.entry(addr).or_default();
        if *used >= 120 {
            return false;
        }
        *used += 1;
        true
    }
}

async fn throttle(
    State(limits): State<Arc<Mutex<Limits>>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let allowed = {
        let mut limits = limits.lock().unwrap();
        let ip = if Some(peer.ip()) == limits.proxy {
            req.headers()
                .get("x-real-ip")
                .and_then(|s| s.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(peer.ip())
        } else {
            peer.ip()
        };
        limits.allow(ip)
    };
    if !allowed {
        return (Status::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "60")]).into_response();
    }
    next.run(req).await
}

fn json(body: Bytes) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}
async fn list(State(db): State<Shared>) -> Response {
    json(db.lock().unwrap().list.clone())
}
async fn detail(State(db): State<Shared>, Path(name): Path<String>) -> Result<Response, Status> {
    let cache = db.lock().unwrap();
    Ok(json(
        cache
            .projects
            .get(&name)
            .ok_or(Status::NOT_FOUND)?
            .detail
            .clone(),
    ))
}
async fn history(State(db): State<Shared>, Path(name): Path<String>) -> Result<Response, Status> {
    let cache = db.lock().unwrap();
    Ok(json(
        cache
            .projects
            .get(&name)
            .ok_or(Status::NOT_FOUND)?
            .history
            .clone(),
    ))
}
async fn badge(State(db): State<Shared>, Path(file): Path<String>) -> Result<Response, Status> {
    let name = file.strip_suffix(".svg").ok_or(Status::NOT_FOUND)?;
    let cache = db.lock().unwrap();
    let svg = cache
        .projects
        .get(name)
        .and_then(|p| p.badge.clone())
        .ok_or(Status::NOT_FOUND)?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        svg,
    )
        .into_response())
}
async fn compare(
    State(db): State<Shared>,
    Query(mut params): Query<HashMap<String, String>>,
) -> Result<Response, Status> {
    let key = (
        params.remove("a").ok_or(Status::BAD_REQUEST)?,
        params.remove("b").ok_or(Status::BAD_REQUEST)?,
    );
    if key.0 == key.1 {
        return Err(Status::BAD_REQUEST);
    }
    let mut cache = db.lock().unwrap();
    if let Some(bytes) = cache.comparisons.get(&key) {
        return Ok(json(bytes.clone()));
    }
    let a = cache.projects.get(&key.0).ok_or(Status::NOT_FOUND)?;
    let b = cache.projects.get(&key.1).ok_or(Status::NOT_FOUND)?;
    if a.category != b.category {
        return Err(Status::UNPROCESSABLE_ENTITY);
    }
    if a.head.is_none() || b.head.is_none() {
        return Err(Status::CONFLICT);
    }
    let bytes = Bytes::from([b"[".as_slice(), &a.detail, b",", &b.detail, b"]"].concat());
    if cache.comparisons.len() >= 64 {
        cache.comparisons.clear();
    }
    cache.comparisons.insert(key, bytes.clone());
    Ok(json(bytes))
}

async fn asset(Path(name): Path<String>) -> Result<Response, Status> {
    let (mime, bytes): (&str, &'static [u8]) = match name.as_str() {
        "app.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../web/app.js"),
        ),
        "style.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../web/style.css"),
        ),
        "mark.svg" | "favicon.ico" => ("image/svg+xml", include_bytes!("../web/mark.svg")),
        "layers.svg" => ("image/svg+xml", include_bytes!("../web/layers.svg")),
        "latin.woff2" => ("font/woff2", include_bytes!("../web/latin.woff2")),
        "cyrillic.woff2" => ("font/woff2", include_bytes!("../web/cyrillic.woff2")),
        "OFL.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("../web/OFL.txt"),
        ),
        _ => return Err(Status::NOT_FOUND),
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        bytes,
    )
        .into_response())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = env::var("OMNI_CONFIG").unwrap_or_else(|_| "programs.toml".into());
    let programs = catalog::parse(&fs::read_to_string(config)?)?;
    let root = PathBuf::from(env::var_os("OMNI_DATA").unwrap_or_else(|| "data".into()));
    let db = Arc::new(Mutex::new(Catalog::load(&root, &programs)?));
    let proxy = env::var("OMNI_PROXY").ok().map(|s| s.parse()).transpose()?;
    let limits = Arc::new(Mutex::new(Limits {
        start: Instant::now(),
        requests: HashMap::new(),
        proxy,
    }));
    let routes = Router::new()
        .route(
            "/",
            get(|| async { axum::response::Html(include_str!("../web/index.html")) }),
        )
        .route("/{asset}", get(asset))
        .route("/api/v1/projects", get(list))
        .route("/api/v1/projects/{name}", get(detail))
        .route("/api/v1/projects/{name}/history", get(history))
        .route("/api/v1/compare", get(compare))
        .route("/badge/{file}", get(badge))
        .layer(middleware::from_fn_with_state(limits, throttle))
        .with_state(db.clone());
    let addr = env::var("OMNI_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    eprintln!("listening on {}", listener.local_addr()?);
    if env::var("OMNI_SCHEDULE").as_deref() != Ok("off") {
        schedule::start(db, root, programs);
    }
    axum::serve(
        listener,
        routes.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}
