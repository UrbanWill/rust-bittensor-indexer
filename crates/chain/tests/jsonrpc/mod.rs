#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
#![allow(dead_code, reason = "each test binary uses some of the server")]
//! A JSON-RPC server over WebSocket for tests. It answers each method from a script, and keeps
//! every request it received.

use serde_json::{Value, json};
use soketto::handshake::Server;
use soketto::handshake::server::Response;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::compat::TokioAsyncReadCompatExt;

/// What the server does with one request.
#[derive(Clone, Debug)]
pub(crate) enum Reply {
    /// Answers with this result. `Value::Null` is the `null` a node sends for a value it lacks.
    Result(Value),
    /// Answers with a JSON-RPC error.
    Error {
        /// The error code.
        code: i32,
        /// The error message.
        message: &'static str,
    },
    /// Closes the socket and sends no answer.
    Drop,
}

/// One request the server received.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Request {
    /// The JSON-RPC method.
    pub method: String,
    /// The parameters, as the client sent them.
    pub params: Value,
}

#[derive(Default)]
struct State {
    script: HashMap<&'static str, Vec<Reply>>,
    /// How many requests of each method the current script of the method has answered.
    answered: HashMap<String, usize>,
    counts: HashMap<String, usize>,
    received: Vec<Request>,
}

impl State {
    fn reply_to(&mut self, request: &Value) -> Reply {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let nth = self.answered.entry(method.clone()).or_default();
        let replies = self.script.get(method.as_str());
        let reply = replies
            .and_then(|replies| replies.get(*nth).or(replies.last()))
            .cloned()
            .unwrap_or(Reply::Error {
                code: -32601,
                message: "Method not found",
            });
        *nth += 1;
        *self.counts.entry(method.clone()).or_default() += 1;
        self.received.push(Request {
            method,
            params: request["params"].clone(),
        });

        reply
    }
}

/// A server on a loopback port. It accepts every connection, so a client whose socket it
/// dropped can connect again. Dropping it stops it.
pub(crate) struct Node {
    port: u16,
    state: Arc<Mutex<State>>,
    accepting: JoinHandle<()>,
}

impl Node {
    /// Starts a server with an empty script. A method with no script answers `-32601`.
    pub(crate) async fn start() -> Node {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        let accepting = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&shared)));
            }
        });

        Node {
            port,
            state,
            accepting,
        }
    }

    /// The URL of the server. `connect` takes it, because a loopback host needs no TLS.
    pub(crate) fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    /// Sets the replies of `method`. Its first request gets the first reply, and so on, and the
    /// last reply answers every later request.
    pub(crate) fn script(&self, method: &'static str, replies: impl IntoIterator<Item = Reply>) {
        let mut state = self.state.lock().unwrap();
        state.script.insert(method, replies.into_iter().collect());
        state.answered.remove(method);
    }

    /// Sets one result as the answer to every request of `method`.
    pub(crate) fn answer(&self, method: &'static str, result: Value) {
        self.script(method, [Reply::Result(result)]);
    }

    /// The requests received since the last call, in order.
    pub(crate) fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.state.lock().unwrap().received)
    }

    /// How many requests of `method` the server has received since it started.
    pub(crate) fn count(&self, method: &str) -> usize {
        let state = self.state.lock().unwrap();
        state.counts.get(method).copied().unwrap_or(0)
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

async fn serve(stream: TcpStream, state: Arc<Mutex<State>>) -> Result<(), soketto::BoxedError> {
    let mut server = Server::new(stream.compat());
    let key = server.receive_request().await?.key();
    let accept = Response::Accept {
        key,
        protocol: None,
    };
    server.send_response(&accept).await?;
    let (mut sender, mut receiver) = server.into_builder().finish();
    loop {
        let mut text = Vec::new();
        receiver.receive_data(&mut text).await?;
        let request: Value = serde_json::from_slice(&text)?;
        let reply = state.lock().unwrap().reply_to(&request);
        let id = &request["id"];
        let answer = match reply {
            Reply::Result(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Reply::Error { code, message } => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
            Reply::Drop => return Ok(()),
        };
        sender.send_text(answer.to_string()).await?;
        sender.flush().await?;
    }
}
