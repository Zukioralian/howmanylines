mod schedule;
mod store;
mod submit;

use axum::{
    Router,
    body::Bytes,
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{HeaderMap, StatusCode as Status, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use howmanylines::catalog;
use schedule::Shared;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env, fs,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use store::Catalog;
use submit::{RepoUrl, Sessions, Suggestion, Suggestions};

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

type ActionLimits = HashMap<(IpAddr, &'static str), Vec<u64>>;

#[derive(Clone)]
struct App {
    db: Shared,
    programs: Arc<Mutex<Vec<howmanylines::catalog::Program>>>,
    config: PathBuf,
    root: PathBuf,
    suggestions: Arc<Mutex<Suggestions>>,
    admin_password: Option<String>,
    sessions: Arc<Mutex<Sessions>>,
    scans_running: Arc<AtomicUsize>,
    scan_cache: Arc<Mutex<HashMap<String, (u64, Bytes)>>>,
    action_limits: Arc<Mutex<ActionLimits>>,
    proxy: Option<IpAddr>,
}

impl App {
    fn client_ip(&self, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
        if Some(peer.ip()) == self.proxy {
            headers
                .get("x-real-ip")
                .and_then(|s| s.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(peer.ip())
        } else {
            peer.ip()
        }
    }
    /// Sliding-window limit for expensive or abusable actions.
    fn allow_action(&self, ip: IpAddr, action: &'static str, max: usize, window: u64) -> bool {
        let now = submit::now();
        let mut limits = self.action_limits.lock().unwrap();
        if limits.len() > 65536 {
            limits.retain(|_, hits| hits.iter().any(|t| now - t < window));
        }
        let hits = limits.entry((ip, action)).or_default();
        hits.retain(|t| now - t < window);
        if hits.len() >= max {
            return false;
        }
        hits.push(now);
        true
    }
    fn is_admin(&self, headers: &HeaderMap) -> bool {
        self.admin_password.is_some()
            && self
                .sessions
                .lock()
                .unwrap()
                .valid(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()))
    }
}

fn error(status: Status, message: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_vec(&json!({"error": message})).unwrap(),
    )
        .into_response()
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
async fn list(State(app): State<App>) -> Response {
    json(app.db.lock().unwrap().list.clone())
}
async fn detail(State(app): State<App>, Path(name): Path<String>) -> Result<Response, Status> {
    let cache = app.db.lock().unwrap();
    Ok(json(
        cache
            .projects
            .get(&name)
            .ok_or(Status::NOT_FOUND)?
            .detail
            .clone(),
    ))
}
async fn history(State(app): State<App>, Path(name): Path<String>) -> Result<Response, Status> {
    let cache = app.db.lock().unwrap();
    Ok(json(
        cache
            .projects
            .get(&name)
            .ok_or(Status::NOT_FOUND)?
            .history
            .clone(),
    ))
}
async fn badge(State(app): State<App>, Path(file): Path<String>) -> Result<Response, Status> {
    let name = file.strip_suffix(".svg").ok_or(Status::NOT_FOUND)?;
    let cache = app.db.lock().unwrap();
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
    State(app): State<App>,
    Query(mut params): Query<HashMap<String, String>>,
) -> Result<Response, Status> {
    let key = (
        params.remove("a").ok_or(Status::BAD_REQUEST)?,
        params.remove("b").ok_or(Status::BAD_REQUEST)?,
    );
    if key.0 == key.1 {
        return Err(Status::BAD_REQUEST);
    }
    let mut cache = app.db.lock().unwrap();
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

fn parse_body(body: &Bytes) -> Result<Value, Response> {
    if body.len() > 16384 {
        return Err(error(Status::PAYLOAD_TOO_LARGE, "Слишком большой запрос"));
    }
    serde_json::from_slice(body).map_err(|_| error(Status::BAD_REQUEST, "Нужен JSON"))
}

fn field<'a>(body: &'a Value, name: &str) -> &'a str {
    body[name].as_str().unwrap_or_default().trim()
}

fn duplicate_response(app: &App, url: &RepoUrl) -> Option<Response> {
    let programs = app.programs.lock().unwrap();
    submit::find_duplicate(&programs, url).map(|known| {
        (
            Status::CONFLICT,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::to_vec(&json!({
                "error": "Этот репозиторий уже есть в рейтинге",
                "project": known.name,
                "category": known.category,
            }))
            .unwrap(),
        )
            .into_response()
    })
}

async fn check_repo(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let url = match submit::parse_repo_url(field(&body, "url")) {
        Ok(url) => url,
        Err(message) => return error(Status::BAD_REQUEST, message),
    };
    if let Some(response) = duplicate_response(&app, &url) {
        return response;
    }
    if let Some((at, cached)) = app.scan_cache.lock().unwrap().get(&url.key).cloned()
        && submit::now() - at < 1800
    {
        return json(cached);
    }
    let ip = app.client_ip(peer, &headers);
    if !app.allow_action(ip, "check", 10, 3600) {
        return error(
            Status::TOO_MANY_REQUESTS,
            "Лимит проверок: 10 в час с одного адреса",
        );
    }
    if app.scans_running.fetch_add(1, Ordering::SeqCst) >= 2 {
        app.scans_running.fetch_sub(1, Ordering::SeqCst);
        return error(
            Status::TOO_MANY_REQUESTS,
            "Сейчас уже идут две проверки, попробуйте через минуту",
        );
    }
    let running = app.scans_running.clone();
    let name = url.name.clone();
    let fetch = url.fetch.clone();
    let result = tokio::task::spawn_blocking(move || {
        let outcome = submit::check_public_host(&RepoUrl {
            key: fetch
                .strip_prefix("https://")
                .unwrap_or(&fetch)
                .to_ascii_lowercase(),
            fetch: fetch.clone(),
            name: name.clone(),
        })
        .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))
        .and_then(|()| {
            howmanylines::scan_repository_limited(
                &name,
                &fetch,
                submit::MAX_REPO_BYTES,
                Duration::from_secs(submit::SCAN_BUDGET_SECS),
            )
        });
        running.fetch_sub(1, Ordering::SeqCst);
        outcome
    })
    .await;
    match result {
        Ok(Ok((snapshot, downloaded))) => {
            let mut value: Value = serde_json::from_str(&snapshot).unwrap_or_default();
            value["url"] = json!(url.fetch);
            value["downloaded_bytes"] = json!(downloaded);
            value["limit_bytes"] = json!(submit::MAX_REPO_BYTES);
            let bytes = Bytes::from(serde_json::to_vec(&value).unwrap());
            let mut cache = app.scan_cache.lock().unwrap();
            if cache.len() >= 32 {
                cache.clear();
            }
            cache.insert(url.key, (submit::now(), bytes.clone()));
            json(bytes)
        }
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::FileTooLarge => error(
            Status::PAYLOAD_TOO_LARGE,
            "Репозиторий больше лимита 500 МБ, замер не делаем",
        ),
        Ok(Err(err)) => {
            eprintln!("check {}: {err}", url.fetch);
            error(
                Status::UNPROCESSABLE_ENTITY,
                "Не удалось замерить репозиторий: проверьте ссылку, репозиторий должен быть публичным Git",
            )
        }
        Err(_) => error(Status::INTERNAL_SERVER_ERROR, "Проверка прервалась"),
    }
}

async fn suggest(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let url = match submit::parse_repo_url(field(&body, "url")) {
        Ok(url) => url,
        Err(message) => return error(Status::BAD_REQUEST, message),
    };
    if let Some(response) = duplicate_response(&app, &url) {
        return response;
    }
    let ip = app.client_ip(peer, &headers);
    if !app.allow_action(ip, "suggest", 5, 3600) {
        return error(Status::TOO_MANY_REQUESTS, "Лимит заявок: 5 в час");
    }
    let name = {
        let given = field(&body, "name");
        if given.is_empty() {
            url.name.clone()
        } else {
            given.to_string()
        }
    };
    let category = {
        let given = field(&body, "category");
        if given.is_empty() {
            "Предложенные".to_string()
        } else {
            given.to_string()
        }
    };
    let comment = field(&body, "comment").to_string();
    if name.len() > 80 || category.len() > 80 || comment.len() > 500 {
        return error(Status::BAD_REQUEST, "Слишком длинный текст в заявке");
    }
    let mut store = app.suggestions.lock().unwrap();
    if store.items.iter().any(|item| {
        item.status == "pending"
            && submit::parse_repo_url(&item.url).is_ok_and(|known| known.key == url.key)
    }) {
        return error(
            Status::CONFLICT,
            "Этот репозиторий уже предложен и ждёт проверки",
        );
    }
    if store.items.iter().filter(|i| i.status == "pending").count() >= 500 {
        return error(Status::TOO_MANY_REQUESTS, "Очередь заявок переполнена");
    }
    store.items.push(Suggestion {
        id: submit::random_hex(8),
        url: url.fetch,
        name,
        category,
        comment,
        status: "pending".into(),
        created: submit::now(),
    });
    match store.save() {
        Ok(()) => (
            Status::CREATED,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::to_vec(&json!({"ok": true})).unwrap(),
        )
            .into_response(),
        Err(err) => {
            store.items.pop();
            eprintln!("suggestions save: {err}");
            error(Status::INTERNAL_SERVER_ERROR, "Не удалось сохранить заявку")
        }
    }
}

async fn admin_login(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(expected) = &app.admin_password else {
        return error(
            Status::SERVICE_UNAVAILABLE,
            "Админка выключена: на сервере не задан HOWMANYLINES_ADMIN_PASSWORD",
        );
    };
    let ip = app.client_ip(peer, &headers);
    if !app.allow_action(ip, "login", 10, 900) {
        return error(Status::TOO_MANY_REQUESTS, "Слишком много попыток входа");
    }
    let body = match parse_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    if !submit::password_matches(field(&body, "password"), expected) {
        return error(Status::UNAUTHORIZED, "Неверный пароль");
    }
    let token = app.sessions.lock().unwrap().create();
    (
        [
            (
                header::SET_COOKIE,
                format!("howmanylines_admin={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=43200"),
            ),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ],
        Bytes::from_static(b"{\"ok\":true}"),
    )
        .into_response()
}

async fn admin_logout(State(app): State<App>, headers: HeaderMap) -> Response {
    app.sessions
        .lock()
        .unwrap()
        .drop_token(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
    (
        [
            (
                header::SET_COOKIE,
                "howmanylines_admin=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0".to_string(),
            ),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ],
        Bytes::from_static(b"{\"ok\":true}"),
    )
        .into_response()
}

async fn admin_list(State(app): State<App>, headers: HeaderMap) -> Response {
    if !app.is_admin(&headers) {
        return error(Status::UNAUTHORIZED, "Нужен вход в админку");
    }
    let store = app.suggestions.lock().unwrap();
    json(Bytes::from(serde_json::to_vec(&store.list_json()).unwrap()))
}

async fn admin_decide(
    State(app): State<App>,
    Path((id, action)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !app.is_admin(&headers) {
        return error(Status::UNAUTHORIZED, "Нужен вход в админку");
    }
    if headers.get("x-howmanylines-admin").is_none() {
        return error(Status::BAD_REQUEST, "Нет служебного заголовка");
    }
    let body = match parse_body(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let mut store = app.suggestions.lock().unwrap();
    let Some(index) = store.items.iter().position(|item| item.id == id) else {
        return error(Status::NOT_FOUND, "Заявка не найдена");
    };
    if store.items[index].status != "pending" {
        return error(Status::CONFLICT, "Заявка уже обработана");
    }
    if action == "reject" {
        store.items[index].status = "rejected".into();
        return match store.save() {
            Ok(()) => json(Bytes::from_static(b"{\"ok\":true}")),
            Err(err) => {
                store.items[index].status = "pending".into();
                eprintln!("suggestions save: {err}");
                error(Status::INTERNAL_SERVER_ERROR, "Не удалось сохранить")
            }
        };
    }
    if action != "approve" {
        return error(Status::NOT_FOUND, "Неизвестное действие");
    }
    let suggestion = store.items[index].clone();
    let url = match submit::parse_repo_url(&suggestion.url) {
        Ok(url) => url,
        Err(message) => return error(Status::BAD_REQUEST, message),
    };
    drop(store);
    if let Some(response) = duplicate_response(&app, &url) {
        return response;
    }
    let name = {
        let given = field(&body, "name");
        if given.is_empty() {
            suggestion.name.clone()
        } else {
            given.to_string()
        }
    };
    let category = {
        let given = field(&body, "category");
        if given.is_empty() {
            suggestion.category.clone()
        } else {
            given.to_string()
        }
    };
    let update = {
        let given = field(&body, "update");
        if given.is_empty() {
            "commit".to_string()
        } else {
            given.to_string()
        }
    };
    {
        let programs = app.programs.lock().unwrap();
        if programs.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
            return error(Status::CONFLICT, "Проект с таким именем уже есть");
        }
    }
    let program = match submit::append_program(&app.config, &name, &category, &url.fetch, &update) {
        Ok(program) => program,
        Err(err) => {
            eprintln!("approve {name}: {err}");
            return error(
                Status::INTERNAL_SERVER_ERROR,
                "Не удалось записать в programs.toml. Проверьте, что HOWMANYLINES_CONFIG указывает на доступный для записи файл",
            );
        }
    };
    // Publish immediately; the first snapshot arrives from the background scan.
    {
        let mut programs = app.programs.lock().unwrap();
        programs.push(program.clone());
        let mut cache = app.db.lock().unwrap();
        if let Ok(project) = store::Project::load(&app.root, &program) {
            cache.projects.insert(program.name.clone(), project);
        }
        cache.refresh(&programs);
    }
    {
        let mut store = app.suggestions.lock().unwrap();
        if let Some(item) = store.items.iter_mut().find(|item| item.id == id) {
            item.status = "approved".into();
            item.name = name.clone();
            item.category = category.clone();
        }
        if let Err(err) = store.save() {
            eprintln!("suggestions save after approve: {err}");
        }
    }
    let (db, root, programs) = (app.db.clone(), app.root.clone(), app.programs.clone());
    std::thread::spawn(move || {
        schedule::update_one(&db, &root, &programs, &program);
    });
    json(Bytes::from(
        serde_json::to_vec(&json!({"ok": true, "project": name})).unwrap(),
    ))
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
    let config = PathBuf::from(env::var("HOWMANYLINES_CONFIG").unwrap_or_else(|_| "programs.toml".into()));
    let programs = catalog::parse(&fs::read_to_string(&config)?)?;
    let root = PathBuf::from(env::var_os("HOWMANYLINES_DATA").unwrap_or_else(|| "data".into()));
    let db = Arc::new(Mutex::new(Catalog::load(&root, &programs)?));
    let proxy = env::var("HOWMANYLINES_PROXY").ok().map(|s| s.parse()).transpose()?;
    let limits = Arc::new(Mutex::new(Limits {
        start: Instant::now(),
        requests: HashMap::new(),
        proxy,
    }));
    let suggestions_path = env::var_os("HOWMANYLINES_SUGGESTIONS")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("suggestions.json"));
    let admin_password = env::var("HOWMANYLINES_ADMIN_PASSWORD")
        .ok()
        .filter(|password| !password.is_empty());
    if admin_password.is_none() {
        eprintln!("admin disabled: HOWMANYLINES_ADMIN_PASSWORD is not set");
    }
    let programs = Arc::new(Mutex::new(programs));
    let app = App {
        db: db.clone(),
        programs: programs.clone(),
        config,
        root: root.clone(),
        suggestions: Arc::new(Mutex::new(Suggestions::load(suggestions_path)?)),
        admin_password,
        sessions: Arc::new(Mutex::new(Sessions::new())),
        scans_running: Arc::new(AtomicUsize::new(0)),
        scan_cache: Arc::new(Mutex::new(HashMap::new())),
        action_limits: Arc::new(Mutex::new(HashMap::new())),
        proxy,
    };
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
        .route("/api/v1/check", post(check_repo))
        .route("/api/v1/suggestions", post(suggest))
        .route("/api/v1/admin/login", post(admin_login))
        .route("/api/v1/admin/logout", post(admin_logout))
        .route("/api/v1/admin/suggestions", get(admin_list))
        .route(
            "/api/v1/admin/suggestions/{id}/{action}",
            post(admin_decide),
        )
        .route("/badge/{file}", get(badge))
        .layer(middleware::from_fn_with_state(limits, throttle))
        .with_state(app);
    let addr = env::var("HOWMANYLINES_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    eprintln!("listening on {}", listener.local_addr()?);
    if env::var("HOWMANYLINES_SCHEDULE").as_deref() != Ok("off") {
        schedule::start(db, root, programs);
    }
    axum::serve(
        listener,
        routes.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}
