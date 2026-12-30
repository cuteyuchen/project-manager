use super::*;
use std::{net::TcpListener as Socket, time::Duration};
use tauri::ipc::InvokeResponseBody;

#[test]
fn config_is_private_and_invalid_data_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("mcp/server.json");
    let mut config = Config::load(&path).unwrap();
    assert!(!config.options.enabled && config.options.read && !config.options.write);
    assert!(!path.exists());
    config.rotate().unwrap();
    config.save(&path).unwrap();
    assert!(Config::load(&path).unwrap().key == config.key);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }
    config.key.clear();
    config.options.enabled = true;
    config.save(&path).unwrap();
    assert!(Config::load(&path).is_err());
    fs::write(&path, b"{").unwrap();
    assert!(Config::load(&path).is_err());
    // Corrupted config can be recovered by writing a fresh disabled default with a new key.
    let mut recovered = Config::default_disabled();
    recovered.rotate().unwrap();
    recovered.save(&path).unwrap();
    let loaded = Config::load(&path).unwrap();
    assert!(!loaded.options.enabled && loaded.options.read && !loaded.options.write);
    assert_eq!(loaded.key, recovered.key);
}

#[test]
fn loopback_transport_and_lifecycle() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(exercise_server());
}

// Aborting the listener schedules cancellation. A single yield need not release the socket.
async fn assert_port_closed(port: u16) {
    let address = (Ipv4Addr::LOCALHOST, port);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match tokio::net::TcpStream::connect(address).await {
                Err(err) if err.kind() == ErrorKind::ConnectionRefused => return,
                // A connection racing the close can be reset before the next one is refused.
                Err(err) if err.kind() == ErrorKind::ConnectionReset => {}
                Err(err) => panic!("unexpected error checking port {port}: {err}"),
                Ok(stream) => drop(stream),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("port {port} still accepts connections"));
}

async fn exercise_server() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("mcp/server.json");
    let server = Mcp::default();
    let weak = Arc::downgrade(&server.0);
    let channel = Channel::new(move |message| {
        let InvokeResponseBody::Json(payload) = message else {
            panic!("expected JSON")
        };
        let request: Value = serde_json::from_str(&payload).unwrap();
        let rpc: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
        assert_eq!(rpc["method"], "ping");
        assert_eq!(request["read"], true);
        assert_eq!(request["write"], false);
        let (id, sender) = weak
            .upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .pending
            .take()
            .unwrap();
        assert_eq!(request["sequence"], id);
        let reply = Reply {
            status: 200,
            body: Some(json!({"jsonrpc":"2.0", "id":rpc["id"], "result":{}})),
        };
        assert!(sender.send(reply).is_ok());
        Ok(())
    });
    server.0.lock().unwrap().channel = Some(channel);
    let apply = |config: &Config| {
        server.configure(&mut server.0.lock().unwrap(), config.clone(), Some(&path))
    };
    let mut config = Config::load(&path).unwrap();
    config.rotate().unwrap();
    assert!(!apply(&config).unwrap().running);
    let occupied = Socket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    config.options.port = 0;
    config.options.enabled = true;
    let started = apply(&config).unwrap();
    assert!(started.running);
    config.options = started.options;
    let port = config.options.port;
    assert_ne!(port, 0);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}/mcp");
    let post = || {
        client
            .post(&url)
            .json(&json!({"jsonrpc":"2.0","id":7,"method":"ping"}))
    };
    let key = config.key.clone();
    assert_eq!(post().send().await.unwrap().status(), 401);
    assert_eq!(
        post()
            .bearer_auth(&key)
            .header("origin", "https://invalid.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        post()
            .bearer_auth(&key)
            .header("host", "invalid.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(&key)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        post()
            .bearer_auth(&key)
            .header("mcp-protocol-version", "invalid")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let mut conflict = config.clone();
    conflict.options.port = occupied.local_addr().unwrap().port();
    assert!(matches!(apply(&conflict), Err(e) if e == "bind"));
    assert_eq!(Config::load(&path).unwrap().options.port, port);
    config.rotate().unwrap();
    assert!(apply(&config).unwrap().running);
    assert_eq!(post().bearer_auth(&key).send().await.unwrap().status(), 401);
    let result = post()
        .bearer_auth(&config.key)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result, json!({"jsonrpc":"2.0","id":7,"result":{}}));
    config.options.port = 0;
    let switched = apply(&config).unwrap();
    assert!(switched.running);
    config.options = switched.options;
    assert_ne!(config.options.port, port);
    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.options.port, config.options.port);
    assert_port_closed(port).await;
    let new_url = format!("http://127.0.0.1:{}/mcp", config.options.port);
    let reply = client
        .post(new_url)
        .bearer_auth(&config.key)
        .json(&json!({"jsonrpc":"2.0","id":8,"method":"ping"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(reply, json!({"jsonrpc":"2.0","id":8,"result":{}}));
    server.stop();
    assert_port_closed(config.options.port).await;
    assert!(Config::load(&path).unwrap().options.enabled);
    config.options.enabled = false;
    assert!(!apply(&config).unwrap().running);
    assert!(!Config::load(&path).unwrap().options.enabled);
}
