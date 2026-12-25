//! The stats stream follows the app's proxy setting. In its own process: the
//! setting is process-wide.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::json;
use tm_limits::http::set_app_proxy;
use tm_sync::client::HubEndpoint;
use tm_sync::client::stream::{StatsStream, StreamUpdate};
use tm_sync::protocol::encode_sse_event;

const WAIT: Duration = Duration::from_secs(10);

/// A loopback server that answers every request with one snapshot naming
/// `label` and holds the stream open; yields the request lines it saw.
fn sse_server(label: &'static str) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut open = Vec::new();
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let lines = BufReader::new(socket.try_clone().unwrap()).lines();
            let head: Vec<String> = lines.map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
            let _ = tx.send(head[0].clone());
            let event =
                encode_sse_event("snapshot", &json!({ "stats": { "devices": [], "from": label }, "revision": 1 }));
            write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n{event}").unwrap();
            open.push(socket);
        }
    });
    (base, rx)
}

#[test]
fn a_running_stream_moves_to_the_changed_proxy() {
    let (first, first_saw) = sse_server("first");
    let (second, second_saw) = sse_server("second");
    let (hub, hub_saw) = sse_server("hub");
    set_app_proxy(&first, "");

    let (tx, rx) = channel();
    // TEST-NET-1: only a proxy ever sees a request for it.
    let stream = StatsStream::start(HubEndpoint::new("http://192.0.2.1:17321", None), move |u| {
        let _ = tx.send(u);
    });
    let expect = |label: &str| {
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), StreamUpdate::Connected);
        match rx.recv_timeout(WAIT).unwrap() {
            StreamUpdate::Stats { stats, .. } => assert_eq!(stats["from"], label),
            other => panic!("{other:?}"),
        }
    };
    let line = "GET http://192.0.2.1:17321/api/stats/stream HTTP/1.1";
    expect("first");
    assert_eq!(first_saw.recv_timeout(WAIT).unwrap(), line);

    // The next thing reported is the new connection, not an Offline.
    set_app_proxy(&second, "");
    stream.restart();
    expect("second");
    assert_eq!(second_saw.recv_timeout(WAIT).unwrap(), line);
    assert!(first_saw.try_recv().is_err());
    drop(stream);

    // A Hub on the user's own network stays direct.
    let (tx, rx) = channel();
    let _local = StatsStream::start(HubEndpoint::new(&hub, None), move |u| {
        let _ = tx.send(u);
    });
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), StreamUpdate::Connected);
    assert_eq!(hub_saw.recv_timeout(WAIT).unwrap(), "GET /api/stats/stream HTTP/1.1");
    assert!(second_saw.try_recv().is_err());
}
