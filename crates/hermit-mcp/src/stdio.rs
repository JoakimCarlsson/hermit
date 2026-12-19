//! The stdio transport: newline-delimited JSON-RPC.
//!
//! Every line of the input is one message; every reply is one line of the
//! output. Nothing else is ever written to the output, so logs must go to
//! stderr.

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::thread;

use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::rpc::{Server, needs_ordering};

/// Serves messages read from `reader`, writing replies to `writer`.
///
/// Tool calls run strictly one at a time in arrival order, and their replies
/// are written in that order; other requests run at once, so a slow tool call
/// does not block `ping`.
/// Returns after the reader reaches end of input and every reply is written.
pub async fn serve<R, W>(server: Arc<Server>, reader: R, writer: W)
where
    R: BufRead + Send + 'static,
    W: Write + Send + 'static,
{
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();
    thread::spawn(move || {
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if line_tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let (out_tx, out_rx) = mpsc::unbounded_channel::<String>();
    let writer_thread = thread::spawn(move || write_replies(writer, out_rx));
    let mut tasks = JoinSet::new();
    let (call_tx, mut call_rx) = mpsc::unbounded_channel::<String>();
    let call_server = Arc::clone(&server);
    let call_out = out_tx.clone();
    let call_worker = tokio::spawn(async move {
        while let Some(line) = call_rx.recv().await {
            if let Some(reply) = call_server.handle_text(&line).await {
                let _ = call_out.send(reply);
            }
        }
    });
    while let Some(line) = line_rx.recv().await {
        if line.trim().is_empty() {
            continue;
        }
        if needs_ordering(&line) {
            let _ = call_tx.send(line);
            continue;
        }
        let server = Arc::clone(&server);
        let out = out_tx.clone();
        tasks.spawn(async move {
            if let Some(reply) = server.handle_text(&line).await {
                let _ = out.send(reply);
            }
        });
    }
    drop(call_tx);
    let _ = call_worker.await;
    while tasks.join_next().await.is_some() {}
    drop(out_tx);
    let _ = tokio::task::spawn_blocking(move || writer_thread.join()).await;
}

/// Writes each reply as one flushed line until the channel closes or writing fails.
fn write_replies<W: Write>(mut writer: W, mut replies: mpsc::UnboundedReceiver<String>) {
    while let Some(reply) = replies.blocking_recv() {
        if writeln!(writer, "{reply}")
            .and_then(|()| writer.flush())
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Mutex;

    use serde_json::Value;

    use super::*;
    use crate::config::BrowserSource;

    /// A writer that appends into a shared buffer.
    #[derive(Clone)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        /// Appends the bytes to the shared buffer.
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        /// Does nothing; the buffer is always current.
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// One reply line per request, none for notifications or blank lines.
    #[tokio::test]
    async fn one_line_per_request() {
        let server = Arc::new(Server::new(BrowserSource::Attach(
            "http://127.0.0.1:1".into(),
        )));
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
            "\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "garbage\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
        );
        let buffer = Shared(Arc::new(Mutex::new(Vec::new())));
        serve(
            server,
            Cursor::new(input.as_bytes().to_vec()),
            buffer.clone(),
        )
        .await;
        let text = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        let mut replies: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 3);
        replies.sort_by_key(|reply| reply["id"].as_i64().unwrap_or(-1));
        assert_eq!(replies[0]["error"]["code"], crate::rpc::PARSE_ERROR);
        assert_eq!(replies[1]["id"], 1);
        assert_eq!(replies[2]["id"], 2);
    }
}
