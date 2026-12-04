//! The scripted model behind a fake chat endpoint, for a runner whose
//! surface reaches its model over HTTP: a binding or a server in another
//! process. It speaks OpenAI's Chat Completions API, which gnomon's
//! `openai` adapter sends, and answers every request with
//! [`scripted_reply`], so every surface writes the same graph.
//!
//! The endpoint uses plain threads and the standard library's sockets, so a
//! runner needs no async runtime to start one. It answers one request per
//! connection and closes it.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use serde_json::{Value, json};

use crate::script::scripted_reply;

/// A running fake chat endpoint. Dropping it stops it.
pub struct ScriptedEndpoint {
    addr: SocketAddr,
    stopped: Arc<AtomicBool>,
}

impl ScriptedEndpoint {
    /// Listens on a free port of 127.0.0.1.
    pub fn start() -> io::Result<ScriptedEndpoint> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    thread::spawn(move || {
                        let _ = answer(stream);
                    });
                }
            }
        });
        Ok(ScriptedEndpoint { addr, stopped })
    }

    /// The base URL a chat model configuration names.
    pub fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    /// A configuration whose two chat roles use this endpoint.
    pub fn config(&self) -> Value {
        let model =
            json!({ "adapter": "openai", "base_url": self.base_url(), "model": "scripted" });
        json!({ "models": { "main": model, "small": model } })
    }
}

impl Drop for ScriptedEndpoint {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Wakes the accept loop so that it sees the flag.
        let _ = TcpStream::connect(self.addr);
    }
}

/// Reads one request from `stream` and writes the scripted reply.
fn answer(stream: TcpStream) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut length = 0;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let (status, reply) = match reply(&body) {
        Some(text) => (
            "200 OK",
            json!({ "choices": [{ "message": { "role": "assistant", "content": text } }] }),
        ),
        None => (
            "400 Bad Request",
            json!({ "error": { "message": "not a chat request" } }),
        ),
    };
    let reply = reply.to_string();
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    )?;
    stream.flush()
}

/// The text of the reply to a Chat Completions body: the scripted answer to
/// its schema and its first user turn.
fn reply(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let schema = body.pointer("/response_format/json_schema/schema")?;
    let prompt = body["messages"]
        .as_array()?
        .iter()
        .find(|m| m["role"] == "user")?["content"]
        .as_str()?;
    Some(scripted_reply(schema, prompt).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(endpoint: &ScriptedEndpoint, body: &Value) -> (String, Value) {
        let mut stream = TcpStream::connect(endpoint.addr).unwrap();
        let body = body.to_string();
        write!(
            stream,
            "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (
            head.lines().next().unwrap().to_owned(),
            serde_json::from_str(body).unwrap(),
        )
    }

    #[test]
    fn a_chat_request_gets_the_scripted_reply() {
        let endpoint = ScriptedEndpoint::start().unwrap();
        let schema = json!({ "properties": { "mentions": { "items": { "properties": {
            "kind": { "enum": ["person"] } } } } } });
        let request = json!({
            "messages": [
                { "role": "system", "content": "Find the mentions." },
                { "role": "user", "content": "The Episode, as a JSON string:\n\"[Ada] met [Bo].\"" }
            ],
            "response_format": { "type": "json_schema", "json_schema": { "schema": schema } }
        });
        let (status, reply) = post(&endpoint, &request);
        assert_eq!(status, "HTTP/1.1 200 OK");
        let text = reply["choices"][0]["message"]["content"].as_str().unwrap();
        let answer: Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            answer,
            json!({ "mentions": [
                { "name": "Ada", "kind": "person" },
                { "name": "Bo", "kind": "person" }
            ] })
        );
    }

    #[test]
    fn a_body_that_is_not_a_chat_request_is_refused() {
        let endpoint = ScriptedEndpoint::start().unwrap();
        let (status, _) = post(&endpoint, &json!({ "hello": 1 }));
        assert_eq!(status, "HTTP/1.1 400 Bad Request");
    }

    #[test]
    fn the_configuration_names_the_endpoint_for_both_roles() {
        let endpoint = ScriptedEndpoint::start().unwrap();
        let config = endpoint.config();
        assert_eq!(config["models"]["main"]["base_url"], endpoint.base_url());
        assert_eq!(config["models"]["small"]["adapter"], "openai");
    }
}
