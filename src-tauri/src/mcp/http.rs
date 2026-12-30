use super::{lock_controller, Controller, Reply, Request};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN},
    server::conn::http1,
    service::service_fn,
    HeaderMap, Method, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::oneshot, task::JoinSet, time::timeout};

type State = Weak<Mutex<Controller>>;
type HttpResponse = Response<Full<Bytes>>;
const MAX_BODY: usize = 1024 * 1024;

fn empty(status: StatusCode) -> HttpResponse {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = status;
    response
}

fn check_headers(headers: &HeaderMap, port: u16, key: &str) -> Result<(), StatusCode> {
    let host = format!("127.0.0.1:{port}");
    if headers.get(HOST).map(|v| v.as_bytes()) != Some(host.as_bytes())
        || headers
            .get_all(ORIGIN)
            .iter()
            .any(|v| v != format!("http://{host}").as_str())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let token = values
        .next()
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if key.is_empty() || values.next().is_some() || !bool::from(key.as_bytes().ct_eq(token)) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

fn authorize(current: &Controller, port: u16, headers: &HeaderMap) -> Result<(), StatusCode> {
    let config = current
        .config
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !config.options.enabled || config.options.port != port || current.listener.is_none() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    check_headers(headers, port, &config.key)
}

async fn handle(
    request: hyper::Request<Incoming>,
    port: u16,
    state: State,
    queue: Arc<tokio::sync::Mutex<()>>,
) -> Result<HttpResponse, StatusCode> {
    let (parts, incoming) = request.into_parts();
    let state = state.upgrade().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    authorize(&lock_controller(&state), port, &parts.headers)?;
    if parts.uri.path_and_query().map(|v| v.as_str()) != Some("/mcp") {
        return Err(StatusCode::NOT_FOUND);
    }
    if parts.method != Method::POST {
        let mut response = empty(StatusCode::METHOD_NOT_ALLOWED);
        response
            .headers_mut()
            .insert("allow", "POST".parse().unwrap());
        return Ok(response);
    }
    if let Some(version) = parts.headers.get("mcp-protocol-version") {
        if !matches!(
            version.to_str(),
            Ok("2025-03-26" | "2025-06-18" | "2025-11-25")
        ) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    let json = parts
        .headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = timeout(
        Duration::from_secs(5),
        Limited::new(incoming, MAX_BODY).collect(),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?
    .to_bytes();
    let body = String::from_utf8(bytes.to_vec()).map_err(|_| StatusCode::BAD_REQUEST)?;
    // Only one call in the renderer at a time. Recheck credentials after reading/queueing.
    let _turn = timeout(Duration::from_secs(10), queue.lock())
        .await
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let (sender, receiver) = oneshot::channel();
    let (channel, message) = {
        let mut current = lock_controller(&state);
        authorize(&current, port, &parts.headers)?;
        let channel = current
            .channel
            .clone()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let options = current.config.as_ref().unwrap().options;
        current.sequence = current.sequence.wrapping_add(1);
        let sequence = current.sequence;
        current.pending = Some((sequence, sender));
        (
            channel,
            Request {
                sequence,
                body,
                read: options.read,
                write: options.write,
            },
        )
    };
    channel
        .send(message)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let Reply { status, body } = timeout(Duration::from_secs(90), receiver)
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let status = StatusCode::from_u16(status).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let Some(body) = body else {
        return Ok(empty(status));
    };
    let bytes = serde_json::to_vec(&body).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .header("cache-control", "no-store")
        .body(Full::new(Bytes::from(bytes)))
        .unwrap())
}

pub(super) async fn serve(socket: TcpListener, state: State) {
    let Ok(address) = socket.local_addr() else {
        return;
    };
    let queue = Arc::new(tokio::sync::Mutex::new(()));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        if connections.len() >= 16 {
            connections.join_next().await;
        }
        let Ok((stream, _)) = socket.accept().await else {
            break;
        };
        let state = state.clone();
        let queue = queue.clone();
        connections.spawn(async move {
            let service = service_fn(move |request| {
                let task = handle(request, address.port(), state.clone(), queue.clone());
                async move { Ok::<_, Infallible>(task.await.unwrap_or_else(empty)) }
            });
            let mut builder = http1::Builder::new();
            builder.keep_alive(false).max_buf_size(32 * 1024);
            let connection = builder.serve_connection(TokioIo::new(stream), service);
            let _ = timeout(Duration::from_secs(110), connection).await;
        });
    }
}
