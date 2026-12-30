use flat_capture::texture_share::{GameCaptureHelper, GameCaptureSessionDir};
use flat_core::game_capture::{
    GameCaptureRpcCall, GameCaptureRpcError, GameCaptureRpcRequest, GameCaptureRpcResult,
};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

#[test]
fn single_flight_and_cleanup_after_drop() {
    let root = std::env::temp_dir().canonicalize().unwrap();
    let dir = GameCaptureSessionDir::create(&root).unwrap();
    let path = dir.path().to_owned();
    let mut helper = GameCaptureHelper::synthetic(
        Path::new(env!("CARGO_BIN_EXE_flat_game_capture_helper")),
        dir,
    )
    .unwrap();
    let hello = GameCaptureRpcRequest {
        id: 1,
        call: GameCaptureRpcCall::Hello {
            protocol_version: 1,
        },
    };
    helper.submit(hello.clone()).unwrap();
    assert_eq!(helper.submit(hello), Err(GameCaptureRpcError::InvalidState));
    let start = Instant::now();
    loop {
        if let Some(reply) = helper.poll().unwrap() {
            assert_eq!(
                reply.result,
                Ok(GameCaptureRpcResult::Hello { synthetic: true })
            );
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(6));
        thread::sleep(Duration::from_millis(5));
    }
    drop(helper);
    let start = Instant::now();
    while path.exists() {
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(5));
    }
}
