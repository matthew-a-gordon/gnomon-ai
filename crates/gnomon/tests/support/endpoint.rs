//! A fake model endpoint on a TCP listener, for the response caps (#298). It
//! needs no database, so the adapters' test files include it on its own.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The base URL of an endpoint that answers one request with `status` and
/// `body`, under a `content-length` of `length`, and then keeps the
/// connection open. With a `length` over the body's own, the response never
/// ends, so only a client that stops reading it gets an answer.
pub async fn answering(status: &str, body: String, length: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
         content-length: {length}\r\nconnection: close\r\n\r\n"
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        // The request is read first, so closing does not reset the connection
        // before the client has the response.
        let mut sent = [0; 4096];
        assert_ne!(socket.read(&mut sent).await.unwrap(), 0);
        // A client that stops at its cap closes before all of it is written.
        let _ = socket.write_all(head.as_bytes()).await;
        let _ = socket.write_all(body.as_bytes()).await;
        while socket.read(&mut sent).await.is_ok_and(|read| read > 0) {}
    });
    url
}

/// `json` with spaces after it, `length` bytes in all. It is the same JSON.
pub fn padded(json: &str, length: usize) -> String {
    assert!(json.len() <= length, "{} > {length}", json.len());
    format!("{json}{}", " ".repeat(length - json.len()))
}
