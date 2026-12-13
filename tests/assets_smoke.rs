use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Preview {
    child: Child,
    address: SocketAddr,
    ticket: String,
    _data: tempfile::TempDir,
}

impl Preview {
    fn start(args: &[&str]) -> Self {
        let data = tempfile::tempdir().expect("isolated data directory");
        let mut child = Command::new(env!("CARGO_BIN_EXE_atelier-prompt-manager"))
            .args(args)
            .arg("--data-dir")
            .arg(data.path())
            .arg("--print-launch-url")
            .stdout(Stdio::piped())
            .spawn()
            .expect("start preview binary");
        let mut line = String::new();
        let mut output = BufReader::new(child.stdout.take().expect("preview stdout"));
        output
            .read_line(&mut line)
            .expect("read local listener address");
        let address = line
            .trim()
            .strip_prefix("ATELIER preview: http://")
            .and_then(|url| url.strip_suffix('/'))
            .expect("preview URL")
            .parse::<SocketAddr>()
            .expect("valid socket address");
        assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
        line.clear();
        output
            .read_line(&mut line)
            .expect("read explicitly requested startup URL");
        let ticket = line
            .trim()
            .split_once("#ticket=")
            .expect("startup fragment")
            .1
            .to_owned();
        Self {
            child,
            address,
            ticket,
            _data: data,
        }
    }

    fn get(&self, path: &str) -> String {
        self.request("GET", path, &[], "", false)
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
        streaming: bool,
    ) -> String {
        let timeout = Duration::from_secs(3);
        let mut stream = TcpStream::connect_timeout(&self.address, timeout).expect("connect");
        stream
            .set_read_timeout(Some(timeout))
            .expect("read timeout");
        write!(stream, "{method} {path} HTTP/1.1\r\nConnection: close\r\n").unwrap();
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            write!(stream, "Host: {}\r\n", self.address).unwrap();
        }
        for (name, value) in headers {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        write!(stream, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut response = String::new();
        if streaming {
            let mut stream = BufReader::new(stream);
            while !response.ends_with("\r\n\r\n") && stream.read_line(&mut response).unwrap() > 0 {}
        } else {
            stream.read_to_string(&mut response).expect("read response");
        }
        response
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn ships_its_static_assets_on_loopback() {
    let preview = Preview::start(&[]);
    for (path, mime) in [
        ("/", "text/html"),
        ("/styles.css", "text/css"),
        ("/app.js", "text/javascript"),
        ("/workbench.js", "text/javascript"),
        ("/model-patches.js", "text/javascript"),
        ("/jigsaw.js", "text/javascript"),
    ] {
        let response = preview.get(path);
        assert!(response.starts_with("HTTP/1.1 200"), "{path}");
        assert!(response.contains(&format!("content-type: {mime}; charset=utf-8")));
        assert!(response.contains("x-content-type-options: nosniff"));
        assert!(response.contains("x-frame-options: DENY"));
    }
    assert!(preview.get("/api/bootstrap").starts_with("HTTP/1.1 401"));
    assert!(!preview.get("/").contains("data-dev-demo="));
}

#[test]
fn demo_flag_enables_the_prototype_guard_menu() {
    let preview = Preview::start(&["--dev-demo"]);
    assert!(preview.get("/").contains("<html data-dev-demo=\"true\""));
}

#[test]
fn rejects_unauthenticated_wrong_origin_replayed_and_invalid_tickets() {
    let server = Preview::start(&[]);
    let origin = format!("http://{}", server.address);
    let headers = [
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];
    let ticket = serde_json::json!({ "ticket": server.ticket }).to_string();
    assert!(
        server
            .request("GET", "/", &[("Host", "unrelated.invalid")], "", false)
            .starts_with("HTTP/1.1 403")
    );
    assert!(server.get("/api/events").starts_with("HTTP/1.1 401"));
    assert!(
        server
            .request(
                "POST",
                "/api/session/exchange",
                &headers,
                r#"{"ticket":"invalid"}"#,
                false
            )
            .starts_with("HTTP/1.1 401")
    );
    let bad_origin = [
        ("Origin", "http://localhost:15000"),
        ("Content-Type", "application/json"),
    ];
    assert!(
        server
            .request("POST", "/api/session/exchange", &bad_origin, &ticket, false)
            .starts_with("HTTP/1.1 403")
    );
    let response = server.request("POST", "/api/session/exchange", &headers, &ticket, false);
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.contains("HttpOnly; SameSite=Strict"));
    assert!(response.contains("cache-control: no-store"));
    let cookie = response
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .and_then(|line| line.split(';').next())
        .unwrap();
    assert!(
        server
            .request("POST", "/api/session/exchange", &headers, &ticket, false)
            .starts_with("HTTP/1.1 401")
    );
    let authenticated = [("Cookie", cookie)];
    let bootstrap = server.request("GET", "/api/bootstrap", &authenticated, "", false);
    assert!(bootstrap.starts_with("HTTP/1.1 200"));
    let payload: serde_json::Value =
        serde_json::from_str(bootstrap.split_once("\r\n\r\n").unwrap().1).unwrap();
    let draft =
        serde_json::json!({ "baseRevision": 0, "workspace": payload["workspace"] }).to_string();
    let no_origin = [("Cookie", cookie), ("Content-Type", "application/json")];
    assert!(
        server
            .request("PUT", "/api/workspace", &no_origin, &draft, false)
            .starts_with("HTTP/1.1 403")
    );
    let update = [
        ("Cookie", cookie),
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];
    assert!(
        server
            .request("PUT", "/api/workspace", &update, &draft, false)
            .starts_with("HTTP/1.1 200")
    );
    let stale = server.request("PUT", "/api/workspace", &update, &draft, false);
    assert!(stale.starts_with("HTTP/1.1 409") && stale.contains("WORKSPACE_STALE"));
    let stream = server.request("GET", "/api/events", &authenticated, "", true);
    assert!(
        stream.starts_with("HTTP/1.1 200") && stream.contains("content-type: text/event-stream")
    );
}

#[test]
fn second_process_cannot_use_same_data_directory() {
    let server = Preview::start(&[]);
    let second = Command::new(env!("CARGO_BIN_EXE_atelier-prompt-manager"))
        .arg("--no-open")
        .arg("--data-dir")
        .arg(server._data.path())
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));
}

#[test]
fn checkpoint_confirmation_is_session_bound_revisioned_and_idempotent() {
    use serde_json::{Value, json};
    let first = Preview::start(&[]);
    let other = Preview::start(&[]);
    let auth = |server: &Preview| {
        let origin = format!("http://{}", server.address);
        let response = server.request(
            "POST",
            "/api/session/exchange",
            &[("Origin", &origin), ("Content-Type", "application/json")],
            &json!({"ticket":server.ticket}).to_string(),
            false,
        );
        let cookie = response
            .lines()
            .find_map(|line| line.strip_prefix("set-cookie: "))
            .and_then(|line| line.split(';').next())
            .unwrap()
            .to_owned();
        (origin, cookie)
    };
    let signed =
        |server: &Preview, auth: &(String, String), method: &str, path: &str, body: Value| {
            let headers = [
                ("Origin", auth.0.as_str()),
                ("Cookie", auth.1.as_str()),
                ("Content-Type", "application/json"),
            ];
            let response = server.request(method, path, &headers, &body.to_string(), false);
            let (head, body) = response.split_once("\r\n\r\n").unwrap();
            let status = head
                .split_ascii_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            (status, serde_json::from_str::<Value>(body).unwrap())
        };
    let one = auth(&first);
    let two = auth(&other);
    let invalid = signed(
        &first,
        &one,
        "GET",
        "/api/snapshots?scope=file",
        Value::Null,
    );
    assert_eq!(
        (invalid.0, invalid.1["error"]["code"].as_str()),
        (400, Some("INVALID_REQUEST"))
    );
    let (status, created) = signed(
        &first,
        &one,
        "POST",
        "/api/snapshots",
        json!({"scope":"global","revision":0,"note":"manual baseline"}),
    );
    assert_eq!(status, 200);
    let id = created["id"].as_str().unwrap();
    let (_, listed) = signed(
        &first,
        &one,
        "GET",
        "/api/snapshots?scope=global",
        Value::Null,
    );
    assert_eq!(listed["items"][0]["note"], "manual baseline");
    let (status, preview) = signed(
        &first,
        &one,
        "POST",
        &format!("/api/snapshots/{id}/preview-restore"),
        json!({"scope":"global","revision":0}),
    );
    assert_eq!(status, 200);
    let action = format!("/api/snapshots/{id}/restore");
    let confirm = json!({"previewToken":preview["previewToken"],"operationId":"test-operation"});
    let (status, foreign) = signed(&other, &two, "POST", &action, confirm.clone());
    assert_eq!(status, 409);
    assert_eq!(foreign["error"]["code"], "PREVIEW_STALE");
    let applied = signed(&first, &one, "POST", &action, confirm.clone());
    assert_eq!(applied, (200, json!({"revision":1,"status":"restored"})));
    assert_eq!(signed(&first, &one, "POST", &action, confirm), applied);
    let (_, listed) = signed(
        &first,
        &one,
        "GET",
        "/api/snapshots?scope=global",
        Value::Null,
    );
    assert_eq!(listed["items"][0]["kind"], "rescue");
}
