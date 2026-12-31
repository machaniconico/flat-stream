//! Nonblocking synthetic harness. The pipe worker may block in either direction,
//! but only the independent owner waits for the process or deletes its ring.
#![forbid(unsafe_code)]
use super::{game_capture_helper_command, GameCaptureSessionDir, TextureShareError};
use flat_core::game_capture::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::Command,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

enum Request {
    V1(GameCaptureRpcRequest),
    V2(GameCaptureRpcRequestV2),
}
impl Request {
    fn encode(&self) -> Result<Vec<u8>, GameCaptureRpcError> {
        match self {
            Self::V1(r) => encode_game_capture_request(r),
            Self::V2(r) => encode_game_capture_request_v2(r),
        }
    }
    fn decode(&self, line: &[u8]) -> Result<GameCaptureRpcReply, GameCaptureRpcFault> {
        match self {
            Self::V1(r) => decode_game_capture_reply(line, r),
            Self::V2(r) => decode_game_capture_reply_v2(line, r),
        }
    }
}
pub struct GameCaptureHelper {
    v2: bool,
    requests: SyncSender<Request>,
    replies: Receiver<GameCaptureRpcReply>,
    pending: bool,
    _cancel: SyncSender<()>,
}
impl GameCaptureHelper {
    /// Consumes the directory so that even a stalled child is reaped before cleanup.
    pub fn synthetic(
        executable: &Path,
        session: GameCaptureSessionDir,
    ) -> Result<Self, TextureShareError> {
        Self::spawn(executable, session, false)
    }
    pub fn synthetic_v2(
        executable: &Path,
        session: GameCaptureSessionDir,
    ) -> Result<Self, TextureShareError> {
        Self::spawn(executable, session, true)
    }
    fn spawn(
        executable: &Path,
        session: GameCaptureSessionDir,
        v2: bool,
    ) -> Result<Self, TextureShareError> {
        let mut cmd = game_capture_helper_command(executable, &session, true)?;
        if v2 {
            cmd.arg("--wire-v2");
        }
        let (requests, input) = mpsc::sync_channel(1);
        let (output, replies) = mpsc::sync_channel(1);
        let (cancel, stop) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("game-helper-owner".into())
            .spawn(move || {
                supervise(cmd, input, output, stop);
                drop(session);
            })
            .map_err(|_| TextureShareError::Backend("game capture worker".into()))?;
        Ok(Self {
            v2,
            requests,
            replies,
            pending: false,
            _cancel: cancel,
        })
    }
    pub fn submit(&mut self, request: GameCaptureRpcRequest) -> Result<(), GameCaptureRpcError> {
        self.send(Request::V1(request))
    }
    pub fn submit_v2(
        &mut self,
        request: GameCaptureRpcRequestV2,
    ) -> Result<(), GameCaptureRpcError> {
        self.send(Request::V2(request))
    }
    fn send(&mut self, request: Request) -> Result<(), GameCaptureRpcError> {
        if self.pending || self.v2 != matches!(request, Request::V2(_)) {
            return Err(GameCaptureRpcError::InvalidState);
        }
        request.encode()?;
        self.requests
            .try_send(request)
            .map_err(|_| GameCaptureRpcError::Transport)?;
        self.pending = true;
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Option<GameCaptureRpcReply>, GameCaptureRpcError> {
        match self.replies.try_recv() {
            Ok(reply) => {
                self.pending = false;
                Ok(Some(reply))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(GameCaptureRpcError::Transport),
        }
    }
}
fn supervise(
    mut cmd: Command,
    input: Receiver<Request>,
    output: SyncSender<GameCaptureRpcReply>,
    stop: Receiver<()>,
) {
    let Ok(mut child) = cmd.spawn() else { return };
    let writer = child.stdin.take();
    let reader = child.stdout.take();
    let io = thread::Builder::new()
        .name("game-helper-pipes".into())
        .spawn(move || {
            let (Some(mut writer), Some(reader)) = (writer, reader) else {
                return;
            };
            let mut reader = BufReader::new(reader);
            while let Ok(request) = input.recv() {
                let Ok(bytes) = request.encode() else {
                    break;
                };
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    break;
                }
                let mut line = Vec::with_capacity(GAME_CAPTURE_RPC_MAX_LINE_BYTES + 2);
                if reader
                    .by_ref()
                    .take((GAME_CAPTURE_RPC_MAX_LINE_BYTES + 2) as u64)
                    .read_until(b'\n', &mut line)
                    .is_err()
                {
                    break;
                }
                let Ok(reply) = request.decode(&line) else {
                    break;
                };
                if output.try_send(reply).is_err() {
                    break;
                }
            }
        });
    let tick = Duration::from_millis(5);
    while io.as_ref().is_ok_and(|t| !t.is_finished())
        && matches!(
            stop.recv_timeout(tick),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    {
        if !matches!(child.try_wait(), Ok(None)) {
            break;
        }
    }
    // Closing the request channel closes stdin on a record boundary. Never join
    // a blocked pipe thread, even if shutdown itself has stopped responding.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(200) {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => thread::sleep(tick),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}
