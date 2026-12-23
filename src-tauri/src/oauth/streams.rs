use super::*;
use serde_json::Value;

fn youtube_base(address: &str) -> String {
    let base = flat_core::stream_url_base_for_storage(address);
    if let Some(("rtmp" | "rtmps", rest)) = base.split_once("://") {
        let host = rest
            .split(['/', ':'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if (host == "youtube.com" || host.ends_with(".youtube.com"))
            && updater::valid_url(&format!("https://{rest}"), false)
        {
            return base;
        }
    }
    StreamPlatform::Youtube.default_url_base().into()
}
fn key(value: &Value) -> StudioResult<String> {
    value
        .as_str()
        .filter(|k| graphic(k, 256) && !k.contains(['/', '?', '#', '@']))
        .map(String::from)
        .ok_or_else(|| API_RESPONSE.into())
}
impl OAuthManager {
    pub fn fetch_stream_key(
        &self,
        provider: OAuthProvider,
        stream_id: Option<String>,
    ) -> StudioResult<OAuthStreamKey> {
        let (generation, _) = self.account(provider)?;
        let get = |path| self.stream_api(provider, generation, path);
        if provider == Twitch {
            let v = get("/helix/streams/key")?;
            let platform = StreamPlatform::Twitch;
            return Ok(OAuthStreamKey {
                provider,
                platform,
                url_base: platform.default_url_base().into(),
                stream_key: key(&v["data"][0]["stream_key"])?,
                stream_id: None,
                title: None,
                alternatives: vec![],
            });
        }
        let v = get(
            "/youtube/v3/liveStreams?part=id,snippet,cdn,contentDetails&mine=true&maxResults=50",
        )?;
        let mut choices = Vec::new();
        for row in v["items"].as_array().ok_or(API_RESPONSE)? {
            let info = &row["cdn"]["ingestionInfo"];
            if row["cdn"]["ingestionType"] != "rtmp" || info.get("streamName").is_none() {
                continue;
            }
            let id = row["id"]
                .as_str()
                .filter(|id| graphic(id, 256))
                .ok_or(API_RESPONSE)?;
            let title = http::title(&row["snippet"]["title"]);
            choices.push((
                OAuthStreamChoice {
                    id: id.into(),
                    title,
                },
                row,
            ));
        }
        if choices.is_empty() {
            return Err("OAUTH_NO_STREAM: no stream available".into());
        }
        let index = if let Some(id) = stream_id {
            choices
                .iter()
                .position(|(c, _)| c.id == id)
                .ok_or("OAUTH_STREAM_NOT_FOUND: stream not found")?
        } else if choices.len() == 1 {
            0
        } else {
            let broadcasts = get(
                "/youtube/v3/liveBroadcasts?part=contentDetails&broadcastStatus=active&maxResults=5",
            )?;
            let bound = broadcasts["items"][0]["contentDetails"]["boundStreamId"].as_str();
            choices
                .iter()
                .position(|(c, _)| Some(c.id.as_str()) == bound)
                .or_else(|| {
                    choices
                        .iter()
                        .position(|(_, row)| row["contentDetails"]["isReusable"] == true)
                })
                .unwrap_or(0)
        };
        let (choice, row) = choices.remove(index);
        let info = &row["cdn"]["ingestionInfo"];
        Ok(OAuthStreamKey {
            provider,
            platform: StreamPlatform::Youtube,
            url_base: youtube_base(info["ingestionAddress"].as_str().unwrap_or_default()),
            stream_key: key(&info["streamName"])?,
            stream_id: Some(choice.id),
            title: Some(choice.title),
            alternatives: choices.into_iter().map(|(c, _)| c).collect(),
        })
    }
}
