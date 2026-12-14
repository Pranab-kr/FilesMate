//! Standalone loopback fixture for the sidecar supervisor. No model or network
//! downloads. A real process owns the socket and checks the launch contract.
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
};

fn main() {
    let args = env::args().collect::<Vec<_>>();
    for pair in [["--host", "127.0.0.1"], ["--port", "0"]] {
        assert!(args.windows(2).any(|v| v == pair));
    }
    assert!(args.iter().any(|a| a == "--offline"));
    assert!(args.windows(2).any(|v| v == ["--reasoning", "off"]));
    let key = env::var("LLAMA_API_KEY").unwrap();
    assert_eq!(key.len(), 64);
    assert!(!args.iter().any(|s| s.contains(&key)));
    let open = args
        .iter()
        .any(|s| s.ends_with("open-model/model.gguf") || s.ends_with("open-model\\model.gguf"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    eprintln!(
        "server is listening on http://{}",
        listener.local_addr().unwrap()
    );
    let mut loading = true;
    for socket in listener.incoming() {
        let mut socket = socket.unwrap();
        let mut reader = BufReader::new(&socket);
        let mut length = 0;
        let mut auth = false;
        let mut route = String::new();
        reader.read_line(&mut route).unwrap();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.trim().split_once(':') {
                if name.eq_ignore_ascii_case("authorization") {
                    auth = value.trim() == format!("Bearer {key}");
                }
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let (status, body) = if route.starts_with("GET /v1/models ") {
            assert!(!auth);
            if open {
                ("200 OK", "{}")
            } else if loading {
                loading = false;
                ("503 Loading", "{}")
            } else {
                ("401 Unauthorized", "{}")
            }
        } else {
            assert!(route.starts_with("POST /v1/chat/completions ") && auth);
            let body = String::from_utf8(bytes).unwrap();
            if !body.contains("\"max_tokens\":1,") {
                assert!(
                    body.contains("\"strict\":true") && body.contains("\"type\":\"json_schema\"")
                );
            }
            (
                "200 OK",
                r#"{"choices":[{"message":{"content":"{\"status\":\"notInFiles\",\"claims\":[]}"}}]}"#,
            )
        };
        write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    }
}
