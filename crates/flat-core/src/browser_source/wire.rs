//! Framing and validation shared by both ends of the private pipe.
use super::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, BufRead, Read};

pub const MAX: u64 = 9_007_199_254_740_991;
pub const LIMIT: u64 = 6_295_552;
pub fn line(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    input.take(LIMIT).read_until(b'\n', &mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.last() != Some(&b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(bytes))
}
#[derive(Clone, Copy, Debug)]
pub enum Fault {
    Parse,
    Request,
    Method,
    Params,
    Denied,
    Unavailable,
    State,
    Ring,
    Host,
}
use Fault::*;
impl Fault {
    pub fn value(self) -> Value {
        let (code, message) = match self {
            Parse => (-32700, "parse_error"),
            Request => (-32600, "invalid_request"),
            Method => (-32601, "method_not_found"),
            Params => (-32602, "invalid_params"),
            Fault::Denied => (-32001, "policy_denied"),
            Unavailable => (-32002, "native_unavailable"),
            State => (-32003, "invalid_state"),
            Ring => (-32004, "ring_io"),
            Host => (-32005, "host_failed"),
        };
        json!({ "code":code,"message":message })
    }
}
pub fn decode(line: &[u8]) -> Result<Value, Fault> {
    let v = serde_json::from_slice(line).map_err(|_| Parse)?;
    if !crate::audio_plugin_protocol::unique_members(line) {
        return Err(Request);
    }
    Ok(v)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(default)]
    pub css: String,
    #[serde(default = "opaque")]
    pub video_format: u32,
    #[serde(default)]
    pub audio_ring: bool,
    source: Source,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Https {
        url: String,
    },
    Localhost {
        url: String,
        #[serde(default)]
        approved: bool,
    },
    LocalHtml {
        html: String,
    },
}
fn opaque() -> u32 {
    1
}
impl Open {
    fn validate(&self) -> Result<(), Fault> {
        if !matches!(self.video_format, 1 | 2)
            || !self.css.is_empty() && self.video_format != 2
            || validate_browser_css(self.css.as_bytes()).is_err()
            || !(1..=MAX).contains(&self.generation)
            || ![self.width, self.height]
                .into_iter()
                .all(|n| (64..=3840).contains(&n))
            || !(1..=60).contains(&self.fps)
        {
            return Err(Params);
        }
        match &self.source {
            Source::LocalHtml { html } => validate_local_html(html.as_bytes()).map_err(|_| Params),
            Source::Https { url } if check_url(url, false).is_ok() => Ok(()),
            Source::Localhost { url, approved }
                if *approved
                    && check_url(url, true).is_ok_and(|d| d.mode == BrowserUrlMode::Localhost) =>
            {
                Ok(())
            }
            _ => Err(Fault::Denied),
        }
    }
}
pub enum Action {
    Hello,
    Open(Open),
    Ping,
    Shutdown,
    Step(u64),
    Visibility(bool),
    Gate(u64, bool),
    AudioStep(u64),
    Crash,
}
pub enum Answer {
    Hello(bool),
    Opened(u64),
    Empty,
    Seq(u64),
    Epoch(u64),
}
fn action(method: &str, p: &Value, synthetic: bool) -> Result<Action, Fault> {
    match method {
        "hello" if p == &json!({"version":1}) => Ok(Action::Hello),
        "open" => {
            let o: Open = serde_json::from_value(p.clone()).map_err(|_| Params)?;
            o.validate()?;
            Ok(Action::Open(o))
        }
        "ping" if p == &json!({}) => Ok(Action::Ping),
        "shutdown" if p == &json!({}) => Ok(Action::Shutdown),
        "audio_step" | "step" | "crash" if !synthetic => Err(Method),
        "crash" if p == &json!({}) => Ok(Action::Crash),
        "set_visibility" if p.as_object().is_some_and(|o| o.len() == 1) => {
            Ok(Action::Visibility(p["active"].as_bool().ok_or(Params)?))
        }
        "audio_gate" if p.as_object().is_some_and(|o| o.len() == 2) => Ok(Action::Gate(
            p["epoch"]
                .as_u64()
                .filter(|e| (1..=MAX).contains(e))
                .ok_or(Params)?,
            p["enabled"].as_bool().ok_or(Params)?,
        )),
        "audio_step" if p.as_object().is_some_and(|o| o.len() == 1) => Ok(Action::AudioStep(
            p["now_ns"].as_u64().filter(|&t| t <= MAX).ok_or(Params)?,
        )),
        "set_visibility" | "audio_gate" | "audio_step" => Err(Params),
        "step" if p.as_object().is_some_and(|o| o.len() == 1) => Ok(Action::Step(
            p["now_ns"].as_u64().filter(|&t| t <= MAX).ok_or(Params)?,
        )),
        "hello" | "ping" | "shutdown" | "step" | "crash" => Err(Params),
        _ => Err(Method),
    }
}
pub fn respond(
    bytes: &[u8],
    next: &mut u64,
    synthetic: bool,
    dispatch: impl FnOnce(Action) -> Result<Answer, Fault>,
) -> String {
    let mut id = None;
    let result = (|| {
        let v = decode(bytes)?;
        let n = v["id"]
            .as_u64()
            .filter(|i| (1..=2147483647).contains(i))
            .ok_or(Request)?;
        id = Some(n);
        let method = v["method"].as_str().ok_or(Request)?;
        if n != *next
            || v["jsonrpc"] != "2.0"
            || v.as_object().map(|o| o.len()) != Some(4)
            || v.get("params").is_none()
        {
            return Err(Request);
        }
        *next += 1;
        dispatch(action(method, &v["params"], synthetic)?)
    })();
    let mut reply = json!({"jsonrpc":"2.0","id":id});
    match result {
        Err(f) => reply["error"] = f.value(),
        Ok(a) => {
            reply["result"] = match a {
                Answer::Hello(test) => {
                    json!({"version":1,"mode":if test{"synthetic"}else{"native"}})
                }
                Answer::Opened(generation) => json!({"generation":generation}),
                Answer::Empty => json!({}),
                Answer::Epoch(epoch) => json!({"epoch":epoch}),
                Answer::Seq(seq) => json!({"seq":seq}),
            }
        }
    }
    reply.to_string()
}
