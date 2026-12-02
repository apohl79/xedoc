#![allow(clippy::expect_used)]

use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_xedoc::test_xedoc;
use core_test_support::wait_for_event;
use tokio::sync::oneshot;
use tokio::time::Duration;
use tokio::time::advance;
use xedoc_features::Feature;
use xedoc_login::XedocAuth;
use xedoc_protocol::protocol::EventMsg;
use xedoc_protocol::protocol::Op;
use xedoc_protocol::user_input::UserInput;

const NETWORK_RETRY_DELAY: Duration = Duration::from_secs(60);

fn input(text: &str) -> Op {
    Op::UserInput {
        items: vec![UserInput::Text {
            text: text.into(),
            text_elements: Vec::new(),
        }],
        final_output_json_schema: None,
        responsesapi_client_metadata: None,
        additional_context: Default::default(),
        thread_settings: Default::default(),
    }
}

fn chunk(body: String) -> StreamingSseChunk {
    StreamingSseChunk { gate: None, body }
}

fn disconnected_stream(gate: oneshot::Receiver<()>) -> Vec<StreamingSseChunk> {
    vec![StreamingSseChunk {
        gate: Some(gate),
        body: String::new(),
    }]
}

#[tokio::test]
async fn retries_repeated_network_disconnects_without_replaying_completed_tools() {
    skip_if_no_network!();

    let (disconnect_first, first_gate) = oneshot::channel();
    let (disconnect_second, second_gate) = oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![chunk(responses::sse(vec![
            responses::ev_function_call(
                "call_once",
                "shell_command",
                &serde_json::json!({"command": "echo RETRY_TOOL"}).to_string(),
            ),
            responses::ev_completed("resp-tool"),
        ]))],
        disconnected_stream(first_gate),
        disconnected_stream(second_gate),
        vec![chunk(responses::sse(vec![
            responses::ev_assistant_message("msg-recovered", "recovered"),
            responses::ev_completed("resp-recovered"),
        ]))],
    ])
    .await;

    let mut builder = test_xedoc().with_config(|config| {
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let fixture = builder
        .build_with_streaming_server(&server)
        .await
        .expect("build test Xedoc");
    let xedoc = fixture.xedoc;
    xedoc.submit(input("preserve this turn")).await.unwrap();

    wait_for_event(&xedoc, |event| {
        matches!(event, EventMsg::ExecCommandBegin(_))
    })
    .await;
    server.wait_for_request_count(2).await;
    drop(disconnect_first);
    let first_retry_state =
        wait_for_event(&xedoc, |event| matches!(event, EventMsg::StreamError(_))).await;
    let EventMsg::StreamError(first_retry_state) = first_retry_state else {
        unreachable!();
    };
    assert!(first_retry_state.message.contains("Network disconnected"));

    tokio::task::yield_now().await;
    tokio::time::pause();
    advance(NETWORK_RETRY_DELAY - Duration::from_secs(1)).await;
    assert_eq!(server.requests().await.len(), 2);
    advance(Duration::from_secs(1)).await;
    server.wait_for_request_count(3).await;
    tokio::time::resume();
    drop(disconnect_second);
    let second_retry_state =
        wait_for_event(&xedoc, |event| matches!(event, EventMsg::StreamError(_))).await;
    let EventMsg::StreamError(second_retry_state) = second_retry_state else {
        unreachable!();
    };
    assert!(second_retry_state.message.contains("Network disconnected"));

    tokio::task::yield_now().await;
    tokio::time::pause();
    advance(NETWORK_RETRY_DELAY).await;
    server.wait_for_request_count(4).await;
    tokio::time::resume();

    let mut later_tool_executions = 0;
    loop {
        let event = xedoc
            .next_event()
            .await
            .expect("event stream remains open")
            .msg;
        match event {
            EventMsg::ExecCommandBegin(_) => later_tool_executions += 1,
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    assert_eq!(
        later_tool_executions, 0,
        "completed tool ran again after retry"
    );

    let requests = server.requests().await;
    assert_eq!(requests.len(), 4);
    for request in &requests[2..] {
        let body = String::from_utf8_lossy(request);
        assert!(body.contains("preserve this turn"));
        assert!(body.contains("call_once"));
        assert!(body.contains("RETRY_TOOL"));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn interrupt_cancels_pending_network_retry() {
    skip_if_no_network!();

    let (disconnect, gate) = oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![disconnected_stream(gate)]).await;
    let mut builder = test_xedoc().with_config(|config| {
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let fixture = builder
        .build_with_streaming_server(&server)
        .await
        .expect("build test Xedoc");
    let xedoc = fixture.xedoc;
    xedoc
        .submit(input("cancel while disconnected"))
        .await
        .unwrap();

    server.wait_for_request_count(1).await;
    drop(disconnect);
    let retry_state = wait_for_event(&xedoc, |event| {
        matches!(event, EventMsg::StreamError(error) if error.message.contains("Network disconnected"))
    })
    .await;
    assert!(matches!(retry_state, EventMsg::StreamError(_)));

    xedoc.submit(Op::Interrupt).await.unwrap();
    wait_for_event(&xedoc, |event| matches!(event, EventMsg::TurnAborted(_))).await;
    tokio::time::pause();
    advance(NETWORK_RETRY_DELAY * 2).await;
    assert_eq!(server.requests().await.len(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn classic_remote_compaction_retries_network_disconnect() {
    skip_if_no_network!();

    let (disconnect, gate) = oneshot::channel();
    let compacted_history = serde_json::json!({
        "output": [{
            "type": "compaction",
            "encrypted_content": "RECOVERED_COMPACTION"
        }]
    })
    .to_string();
    let (server, _) = start_streaming_sse_server(vec![
        vec![chunk(responses::sse(vec![
            responses::ev_assistant_message("msg-before-compact", "before compact"),
            responses::ev_completed("resp-before-compact"),
        ]))],
        disconnected_stream(gate),
        vec![chunk(compacted_history)],
    ])
    .await;

    let mut builder = test_xedoc()
        .with_auth(XedocAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
        });
    let fixture = builder
        .build_with_streaming_server(&server)
        .await
        .expect("build test Xedoc");
    let xedoc = fixture.xedoc;
    xedoc
        .submit(input("retain compaction context"))
        .await
        .unwrap();
    wait_for_event(&xedoc, |event| matches!(event, EventMsg::TurnComplete(_))).await;

    xedoc.submit(Op::Compact).await.unwrap();
    server.wait_for_request_count(2).await;
    drop(disconnect);
    let retry_state = wait_for_event(&xedoc, |event| {
        matches!(event, EventMsg::StreamError(error) if error.message.contains("Network disconnected"))
    })
    .await;
    assert!(matches!(retry_state, EventMsg::StreamError(_)));

    tokio::time::pause();
    advance(NETWORK_RETRY_DELAY).await;
    server.wait_for_request_count(3).await;
    tokio::time::resume();
    wait_for_event(&xedoc, |event| matches!(event, EventMsg::TurnComplete(_))).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 3);
    let first: serde_json::Value =
        serde_json::from_slice(&zstd::stream::decode_all(&requests[1][..]).unwrap()).unwrap();
    let retry: serde_json::Value =
        serde_json::from_slice(&zstd::stream::decode_all(&requests[2][..]).unwrap()).unwrap();
    assert_eq!(first["input"], retry["input"]);
    assert!(
        retry["input"]
            .to_string()
            .contains("retain compaction context")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn v2_remote_compaction_retries_network_disconnect() {
    skip_if_no_network!();

    let (disconnect, gate) = oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![chunk(responses::sse(vec![
            responses::ev_assistant_message("msg-before-compact", "before compact"),
            responses::ev_completed("resp-before-compact"),
        ]))],
        disconnected_stream(gate),
        vec![chunk(responses::sse(vec![
            serde_json::json!({
                "type": "response.output_item.done",
                "item": {"type": "compaction", "encrypted_content": "RECOVERED_COMPACTION"}
            }),
            responses::ev_completed("resp-compact"),
        ]))],
    ])
    .await;

    let mut builder = test_xedoc()
        .with_auth(XedocAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
            let _ = config.features.enable(Feature::RemoteCompactionV2);
        });
    let fixture = builder
        .build_with_streaming_server(&server)
        .await
        .expect("build test Xedoc");
    let xedoc = fixture.xedoc;
    xedoc.submit(input("retain v2 context")).await.unwrap();
    wait_for_event(&xedoc, |event| matches!(event, EventMsg::TurnComplete(_))).await;

    xedoc.submit(Op::Compact).await.unwrap();
    server.wait_for_request_count(2).await;
    drop(disconnect);
    let retry_state = wait_for_event(&xedoc, |event| {
        matches!(event, EventMsg::StreamError(_) | EventMsg::Error(_))
    })
    .await;
    assert!(
        matches!(&retry_state, EventMsg::StreamError(error) if error.message.contains("Network disconnected")),
        "expected network retry state, got {retry_state:?}"
    );
    tokio::task::yield_now().await;
    tokio::time::pause();
    advance(NETWORK_RETRY_DELAY).await;
    server.wait_for_request_count(3).await;
    tokio::time::resume();
    let completion = wait_for_event(&xedoc, |event| {
        matches!(event, EventMsg::TurnComplete(_) | EventMsg::Error(_))
    })
    .await;
    assert!(
        matches!(completion, EventMsg::TurnComplete(_)),
        "expected compaction completion, got {completion:?}"
    );
    let requests = server.requests().await;
    assert_eq!(requests.len(), 3);
    let first: serde_json::Value =
        serde_json::from_slice(&zstd::stream::decode_all(&requests[1][..]).unwrap()).unwrap();
    let retry: serde_json::Value =
        serde_json::from_slice(&zstd::stream::decode_all(&requests[2][..]).unwrap()).unwrap();
    assert_eq!(first["input"], retry["input"]);
    assert!(retry["input"].to_string().contains("retain v2 context"));
    server.shutdown().await;
}
