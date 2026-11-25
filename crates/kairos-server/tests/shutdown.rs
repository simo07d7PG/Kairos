//! Stopping a whole server while the page follows it: the window keeps `/api/thread/events`
//! open for as long as it lives, and shutdown must not wait for it. Work cut off by the
//! shutdown is on disk and comes back at the next start.

use std::{
    collections::VecDeque,
    fs,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use kairos_core::{DataDirs, agent::Settings, config::Config, testing};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, DRAIN_LIMIT, Listen, Server, TaskManager, start_state};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
/// Shutdown must finish well inside this, and so before the drain limit could end it.
const QUICK: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Lanes {
    desk: Mutex<VecDeque<MockReply>>,
    job: Mutex<VecDeque<MockReply>>,
}

fn lane_of(body: &Value) -> &'static str {
    let first = body["messages"][0]["content"][0]["text"].as_str().unwrap_or("");
    if first.contains("Lane: desk") { "desk" } else { "job" }
}

fn done(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

/// A reply that does not come before the test is over.
fn never(text: &str) -> MockReply {
    MockReply::Delayed(Duration::from_secs(120), Box::new(done(text)))
}

async fn mock(lanes: Arc<Lanes>) -> MockServer {
    MockServer::start_with(move |body, _| {
        let queue = if lane_of(body) == "desk" { &lanes.desk } else { &lanes.job };
        queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(|| done("네."))
    })
    .await
}

/// A whole server over the data in `root`, as the app starts it, on the scripted API.
async fn launch(root: &Path, api: &MockServer) -> Server {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let base_url = api.base_url.clone();
    let manager = TaskManager::new(
        Settings::from_config(&Config::default()),
        testing::toolbox(),
        dirs,
        workdir,
        Arc::new(move || {
            let options = ClientOptions {
                base_url: base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            };
            Client::new("test-key", options).map_err(|e| e.to_string())
        }),
    );
    let state = AppState::new(manager, TOKEN.to_owned());
    start_state(state, Listen::FreeLocalPort).await.expect("start")
}

/// Reads up to the end of the response head; returns the head and the body bytes after it.
async fn read_head(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = stream.read(&mut buffer).await.expect("read");
        assert_ne!(read, 0, "the connection closed before the response head");
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
            return (head, bytes[end + 4..].to_vec());
        }
    }
}

fn request(path: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\nAccept: text/event-stream\r\n\r\n"
    )
}

/// Opens a server-sent event stream and leaves it open, as the page does.
async fn follow(addr: SocketAddr, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request(path).as_bytes()).await.expect("write");
    let (head, _) = read_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
    assert!(head.to_ascii_lowercase().contains("text/event-stream"), "{path}: {head}");
    stream
}

/// Asks for the state once and keeps the connection open and idle afterwards (keep-alive),
/// as the page's polling leaves it.
async fn idle_after_state(addr: SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request("/api/thread/state").as_bytes()).await.expect("write");
    let (head, mut body) = read_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
        })
        .expect("content-length");
    let mut buffer = [0u8; 4096];
    while body.len() < length {
        let read = stream.read(&mut buffer).await.expect("read");
        assert_ne!(read, 0, "closed before the body ended");
        body.extend_from_slice(&buffer[..read]);
    }
    stream
}

/// Whether the server closed the connection (an end of stream or a reset), rather than
/// leaving it open.
async fn closed_by_server(mut stream: TcpStream) -> bool {
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut rest)).await.is_ok()
}

async fn shut_down_quickly(server: Server) {
    assert!(QUICK < DRAIN_LIMIT);
    let started = Instant::now();
    tokio::time::timeout(QUICK, server.shutdown())
        .await
        .unwrap_or_else(|_| panic!("shutdown took longer than {QUICK:?}"))
        .expect("clean shutdown");
    eprintln!("shutdown took {:?}", started.elapsed());
}

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..600 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never saw {what}");
}

fn thread_json(server: &Server) -> Vec<Value> {
    let (entries, _) = server.state().tasks().thread().window(None, 1000);
    entries.iter().map(|entry| serde_json::to_value(entry).expect("entry")).collect()
}

fn status_of(server: &Server, id: &str) -> String {
    let summary = server.state().tasks().list().into_iter().find(|task| task.id == id);
    serde_json::to_value(summary.expect("the job").status)
        .expect("status")
        .as_str()
        .unwrap_or("")
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_does_not_wait_for_a_page_that_follows_the_thread() {
    let temp = tempfile::tempdir().expect("temp dir");
    let api = mock(Arc::default()).await;
    let server = launch(temp.path(), &api).await;
    let addr = server.addr();
    let thread = follow(addr, "/api/thread/events").await;
    let notable = follow(addr, "/api/notable").await;
    let idle = idle_after_state(addr).await;

    shut_down_quickly(server).await;
    assert!(closed_by_server(thread).await, "the thread stream was left open");
    assert!(closed_by_server(notable).await, "the notable stream was left open");
    assert!(closed_by_server(idle).await, "the idle connection was left open");
    assert!(TcpStream::connect(addr).await.is_err(), "still listening");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_mid_turn_with_a_running_and_a_queued_job_is_quick_and_loses_nothing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let lanes = Arc::new(Lanes::default());
    let api = mock(lanes.clone()).await;
    lanes.desk.lock().expect("lock").extend([never("늦은 답"), done("다시 켜진 뒤의 답")]);
    lanes.job.lock().expect("lock").extend([never("늦은 끝"), done("둘째 끝.")]);
    let server = launch(temp.path(), &api).await;
    let addr = server.addr();
    let tasks = server.state().tasks_arc();

    let first = tasks.start_job("첫째 일", "끝").expect("first job").id;
    let second = tasks.start_job("둘째 일", "끝").expect("second job").id;
    tasks.post_message("견적 비교 끝났어?", &[]).expect("message");
    let lane = |name: &str| api.requests().iter().filter(|r| lane_of(&r.body) == name).count();
    until("the desk and the first job waiting on the API", || {
        lane("desk") == 1 && lane("job") == 1
    })
    .await;
    let state = serde_json::to_value(tasks.thread_state()).expect("state");
    assert_eq!(state["desk"]["busy"], true, "{state:#}");
    assert_eq!(state["jobs"][0]["status"], "running", "{state:#}");
    assert_eq!(state["jobs"][1]["status"], "queued", "{state:#}");

    let streams = vec![
        follow(addr, "/api/thread/events").await,
        follow(addr, &format!("/api/tasks/{first}/events")).await,
        follow(addr, "/api/notable").await,
        idle_after_state(addr).await,
    ];
    shut_down_quickly(server).await;
    for stream in streams {
        assert!(closed_by_server(stream).await, "a connection was left open");
    }
    drop(tasks);

    // The next start: the cut-off desk turn is answered, the queued job runs, and the running
    // job is reported as stopped by the shutdown and can be continued.
    let server = launch(temp.path(), &api).await;
    let tasks = server.state().tasks_arc();
    until("the desk's answer and the second job's end", || {
        let thread = thread_json(&server);
        let answered =
            thread.iter().any(|e| e["from"] == "desk" && e["event"]["text"] == "다시 켜진 뒤의 답");
        answered
            && status_of(&server, &second) != "queued"
            && status_of(&server, &second) != "running"
    })
    .await;
    let thread = thread_json(&server);
    let owner = thread.iter().filter(|e| e["from"] == "owner").count();
    assert_eq!(owner, 1, "the message is there once");
    let interrupted: Vec<&Value> = thread
        .iter()
        .filter(|e| e["job"] == first.as_str() && e["event"]["type"] == "finished")
        .collect();
    assert_eq!(interrupted.len(), 1, "{interrupted:#?}");
    assert_eq!(interrupted[0]["event"]["status"], "interrupted");
    assert_eq!(status_of(&server, &first), "interrupted");
    let second_ended: Vec<&Value> = thread
        .iter()
        .filter(|e| e["job"] == second.as_str() && e["event"]["type"] == "finished")
        .collect();
    assert_eq!(second_ended.len(), 1, "{second_ended:#?}");
    assert_eq!(second_ended[0]["event"]["answer"], "둘째 끝.");

    tasks.resume(&first).expect("the interrupted job continues");
    until("the first job's end after resuming", || {
        let status = status_of(&server, &first);
        status != "queued" && status != "running"
    })
    .await;
    drop(tasks);
    shut_down_quickly(server).await;
}
