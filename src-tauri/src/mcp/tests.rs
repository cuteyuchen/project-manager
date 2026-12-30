use super::*;
use std::net::TcpListener as Socket;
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
}

#[test]
fn loopback_transport_and_lifecycle() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(exercise_server());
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
    let reserve = || Socket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let occupied = reserve();
    config.options.port = reserve().local_addr().unwrap().port();
    config.options.enabled = true;
    let port = config.options.port;
    assert!(apply(&config).unwrap().running);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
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
    config.options.port = reserve().local_addr().unwrap().port();
    assert!(apply(&config).unwrap().running);
    tokio::task::yield_now().await;
    assert!(tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .is_err());
    server.stop();
    tokio::task::yield_now().await;
    assert!(
        tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, config.options.port))
            .await
            .is_err()
    );
    assert!(Config::load(&path).unwrap().options.enabled);
    config.options.enabled = false;
    assert!(!apply(&config).unwrap().running);
    assert!(!Config::load(&path).unwrap().options.enabled);
}
