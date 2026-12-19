//! Output side of the helper: a thread that owns stdout and never blocks callers.
//!
//! Control messages are written in order. Frames are coalesced: when the host
//! reads slower than the browser paints, only the newest frame is written and
//! the dirty rectangles of the dropped ones are merged into it.

use std::io::Write;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use crate::protocol::{self, Frame, HelperMessage, Rect};

/// One entry of the writer queue.
#[derive(Debug)]
enum Item {
    /// A message to write.
    Message(HelperMessage),
    /// Write everything queued before this entry, then end the thread.
    Stop,
}

/// Handle used to queue messages for the writer thread.
#[derive(Debug, Clone)]
pub struct OutputHandle {
    /// Queue feeding the writer thread.
    sender: Sender<Item>,
}

impl OutputHandle {
    /// Queues a message; it is dropped silently when the writer already ended.
    pub fn send(&self, message: HelperMessage) {
        let _ = self.sender.send(Item::Message(message));
    }
}

/// The writer thread together with its handle.
#[derive(Debug)]
pub struct Output {
    /// Handle that queues messages.
    handle: OutputHandle,
    /// The writer thread.
    thread: Option<JoinHandle<()>>,
}

/// Returns the smallest rectangle containing both inputs.
fn union(a: Rect, b: Rect) -> Rect {
    if a.width == 0 || a.height == 0 {
        return b;
    }
    if b.width == 0 || b.height == 0 {
        return a;
    }
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = (a.x + a.width).max(b.x + b.width);
    let bottom = (a.y + a.height).max(b.y + b.height);
    Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    }
}

/// Folds `newer` into `older`, keeping the newer pixels and the combined dirty area.
fn merge_frames(older: &Frame, mut newer: Frame) -> Frame {
    if older.width == newer.width && older.height == newer.height {
        newer.dirty = union(older.dirty, newer.dirty);
    }
    newer
}

/// Pulls messages off the queue, merging consecutive frames.
///
/// Returns the batch to write and whether the writer must stop after it, or
/// `None` when the queue is closed and empty.
fn next_batch(queue: &Receiver<Item>) -> Option<(Vec<HelperMessage>, bool)> {
    let mut batch = Vec::new();
    let mut stop = false;
    match queue.recv().ok()? {
        Item::Message(message) => batch.push(message),
        Item::Stop => stop = true,
    }
    while !stop {
        match queue.try_recv() {
            Ok(Item::Message(message)) => batch.push(message),
            Ok(Item::Stop) => stop = true,
            Err(_) => break,
        }
    }
    let mut merged: Vec<HelperMessage> = Vec::with_capacity(batch.len());
    for message in batch {
        match (merged.last_mut(), message) {
            (Some(HelperMessage::Frame(older)), HelperMessage::Frame(newer)) => {
                *older = merge_frames(older, newer);
            }
            (_, message) => merged.push(message),
        }
    }
    Some((merged, stop))
}

impl Output {
    /// Starts a writer thread that owns `sink`.
    #[must_use]
    pub fn start<W: Write + Send + 'static>(mut sink: W) -> Self {
        let (sender, queue) = mpsc::channel();
        let thread = thread::spawn(move || {
            while let Some((batch, stop)) = next_batch(&queue) {
                for message in batch {
                    if protocol::write_helper(&mut sink, &message).is_err() {
                        return;
                    }
                }
                if stop {
                    return;
                }
            }
        });
        Self {
            handle: OutputHandle { sender },
            thread: Some(thread),
        }
    }

    /// Returns a clonable handle for queueing messages.
    #[must_use]
    pub fn handle(&self) -> OutputHandle {
        self.handle.clone()
    }

    /// Waits until everything queued so far has been written, then ends the thread.
    pub fn finish(mut self) {
        let _ = self.handle.sender.send(Item::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Closed, read_helper};
    use std::io;
    use std::sync::{Arc, Mutex};

    /// A cloneable in-memory sink for the writer thread.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        /// Appends to the shared buffer.
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }

        /// Does nothing, the buffer is in memory.
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Builds a one-row frame whose dirty area is `dirty`.
    fn frame(dirty: Rect, fill: u8) -> Frame {
        let mut frame = Frame::full(4, 1, vec![fill; 16]);
        frame.dirty = dirty;
        frame
    }

    /// Union of dirty rectangles covers both inputs; empty ones are ignored.
    #[test]
    fn union_covers_both() {
        let a = Rect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        let b = Rect {
            x: 5,
            y: 1,
            width: 1,
            height: 4,
        };
        assert_eq!(
            union(a, b),
            Rect {
                x: 0,
                y: 0,
                width: 6,
                height: 5
            }
        );
        assert_eq!(union(Rect::default(), b), b);
    }

    /// Queued frames collapse into the newest one with merged dirty area,
    /// and control messages after them keep their order.
    #[test]
    fn frames_are_coalesced_and_order_kept() {
        let (sender, queue) = mpsc::channel();
        let left = Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        let right = Rect {
            x: 3,
            y: 0,
            width: 1,
            height: 1,
        };
        let items = [
            Item::Message(HelperMessage::Frame(frame(left, 1))),
            Item::Message(HelperMessage::Frame(frame(right, 2))),
            Item::Message(HelperMessage::Closed(Closed { reason: "x".into() })),
            Item::Stop,
        ];
        for item in items {
            sender.send(item).unwrap();
        }
        let (batch, stop) = next_batch(&queue).unwrap();
        assert!(stop);
        assert_eq!(batch.len(), 2);
        match &batch[0] {
            HelperMessage::Frame(merged) => {
                assert_eq!(merged.pixels[0], 2);
                assert_eq!(merged.dirty.width, 4);
            }
            other => panic!("expected a frame, got {other:?}"),
        }
        assert!(matches!(batch[1], HelperMessage::Closed(_)));
    }

    /// Messages sent to the writer arrive on the sink once it finished.
    #[test]
    fn writer_thread_writes_everything() {
        let sink = Shared::default();
        let output = Output::start(sink.clone());
        output.handle().send(HelperMessage::Closed(Closed {
            reason: "done".into(),
        }));
        output.finish();
        let bytes = sink.0.lock().unwrap().clone();
        let message = read_helper(&mut io::Cursor::new(bytes)).unwrap().unwrap();
        assert!(matches!(message, HelperMessage::Closed(_)));
    }
}
