//! Transport tests: both implementations, the bounded buffer, and framing.

use close_app_server::transport::line::LINE_TERMINATOR;
use close_app_server::transport::{Overflow, TransportError};
use close_app_server::{
    ClientMessage, Decision, LineTransport, MemoryTransport, ServerMessage, Transport,
    PROTOCOL_VERSION,
};

fn delta(seq: u64) -> ServerMessage {
    ServerMessage::MessageDelta {
        turn_id: "t-1".to_string(),
        seq,
        text: format!("chunk {seq}"),
    }
}

fn seq_of(msg: &ServerMessage) -> u64 {
    match msg {
        ServerMessage::MessageDelta { seq, .. } => *seq,
        other => panic!("expected a delta, got {other:?}"),
    }
}

#[tokio::test]
async fn memory_transport_carries_messages_both_ways() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(ClientMessage::Shutdown { id: None });
    assert_eq!(
        transport.recv().await.expect("recv"),
        Some(ClientMessage::Shutdown { id: None })
    );
    transport.send(delta(1)).await.expect("send");
    assert_eq!(transport.pop_outbound(), Some(delta(1)));
}

#[tokio::test]
async fn memory_transport_preserves_send_order() {
    let mut transport = MemoryTransport::with_capacity(16);
    for seq in 1..=5 {
        transport.send(delta(seq)).await.expect("send");
    }
    let mut seen = Vec::new();
    while let Some(msg) = transport.pop_outbound() {
        seen.push(seq_of(&msg));
    }
    assert_eq!(seen, vec![1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn full_buffer_is_reported_as_backpressure() {
    let mut transport = MemoryTransport::with_capacity(2);
    transport.send(delta(1)).await.expect("first fits");
    transport.send(delta(2)).await.expect("second fits");
    let err = transport
        .send(delta(3))
        .await
        .expect_err("third must be refused");
    assert_eq!(err, TransportError::Backpressure { capacity: 2 });
    assert_eq!(transport.outbound_len(), 2, "a refused send queues nothing");
    assert_eq!(transport.dropped(), 0, "nothing was dropped");
}

#[tokio::test]
async fn drop_oldest_keeps_the_newest_messages() {
    let mut transport = MemoryTransport::with_policy(2, Overflow::DropOldest);
    for seq in 1..=3 {
        transport.send(delta(seq)).await.expect("send");
    }
    assert_eq!(transport.dropped(), 1);
    assert_eq!(transport.outbound_len(), 2);
    let first = transport.pop_outbound().expect("queued");
    assert_eq!(seq_of(&first), 2, "the oldest delta is the one that went");
    let second = transport.pop_outbound().expect("queued");
    assert_eq!(seq_of(&second), 3);
}

#[tokio::test]
async fn zero_capacity_is_lifted_to_one() {
    let mut transport = MemoryTransport::with_capacity(0);
    transport.send(delta(1)).await.expect("first fits");
    assert_eq!(
        transport.send(delta(2)).await.expect_err("second refused"),
        TransportError::Backpressure { capacity: 1 }
    );
}

#[tokio::test]
async fn closed_transport_refuses_sends() {
    let mut transport = MemoryTransport::new();
    transport.close();
    assert!(transport.is_closed());
    assert_eq!(
        transport.send(delta(1)).await.expect_err("closed"),
        TransportError::Closed
    );
}

#[tokio::test]
async fn empty_queue_reads_as_end_of_stream() {
    let mut transport = MemoryTransport::new();
    assert_eq!(transport.recv().await.expect("recv"), None);
    assert!(!transport.is_closed(), "empty is not closed");
}

#[tokio::test]
async fn line_transport_writes_one_message_per_line() {
    let mut transport = LineTransport::new(tokio::io::empty(), Vec::new());
    transport.send(delta(1)).await.expect("send");
    transport.send(delta(2)).await.expect("send");
    let bytes = transport.into_writer();
    let text = String::from_utf8(bytes).expect("utf-8");
    let lines: Vec<&str> = text
        .split(LINE_TERMINATOR)
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(lines.len(), 2, "one line per message");
    for (index, line) in lines.iter().enumerate() {
        let msg: ServerMessage = serde_json::from_str(line).expect("parse");
        assert_eq!(seq_of(&msg), index as u64 + 1);
    }
}

#[tokio::test]
async fn line_transport_keeps_multibyte_text_intact() {
    let mut transport = LineTransport::new(tokio::io::empty(), Vec::new());
    let msg = ServerMessage::MessageDelta {
        turn_id: "t-1".to_string(),
        seq: 1,
        text: "\u{4f60}\u{597d}\u{ff0c}\u{4e16}\u{754c}".to_string(),
    };
    transport.send(msg.clone()).await.expect("send");
    let bytes = transport.into_writer();
    let text = String::from_utf8(bytes).expect("utf-8");
    let line = text.trim_end_matches(LINE_TERMINATOR);
    let back: ServerMessage = serde_json::from_str(line).expect("parse");
    assert_eq!(back, msg);
}

#[tokio::test]
async fn line_transport_decodes_messages_and_skips_blank_lines() {
    let hello = serde_json::to_string(&ClientMessage::Hello {
        id: None,
        protocol_version: PROTOCOL_VERSION,
        client_name: None,
    })
    .expect("hello");
    let approve = serde_json::to_string(&ClientMessage::ApproveTool {
        id: None,
        call_id: "c-1".to_string(),
        decision: Decision::Approve,
    })
    .expect("approve");
    let input = format!("{hello}\n\n   \n{approve}\n");
    let mut transport = LineTransport::new(input.as_bytes(), Vec::new());
    assert!(matches!(
        transport.recv().await.expect("first"),
        Some(ClientMessage::Hello { .. })
    ));
    assert!(matches!(
        transport.recv().await.expect("second"),
        Some(ClientMessage::ApproveTool {
            decision: Decision::Approve,
            ..
        })
    ));
    assert_eq!(transport.recv().await.expect("eof"), None);
}

#[tokio::test]
async fn line_transport_reports_eof() {
    let mut transport = LineTransport::new("".as_bytes(), Vec::new());
    assert_eq!(transport.recv().await.expect("eof"), None);
}

#[tokio::test]
async fn line_transport_rejects_a_malformed_frame() {
    let mut transport = LineTransport::new("{oops}\n".as_bytes(), Vec::new());
    match transport.recv().await.expect_err("malformed frame") {
        TransportError::Malformed { message } => assert!(!message.is_empty()),
        other => panic!("expected a malformed error, got {other:?}"),
    }
}

#[tokio::test]
async fn line_transport_accepts_crlf_frames() {
    let input = "{\"type\":\"shutdown\"}\r\n";
    let mut transport = LineTransport::new(input.as_bytes(), Vec::new());
    assert_eq!(
        transport.recv().await.expect("crlf frame"),
        Some(ClientMessage::Shutdown { id: None })
    );
}
