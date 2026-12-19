use crate::PrivacyGuardConfig;

pub fn should_mask_window_title(title: &str, cfg: &PrivacyGuardConfig) -> bool {
    if !cfg.enabled {
        return false;
    }
    let title = title.to_lowercase();
    cfg.sensitive_window_keywords.iter().any(|word| {
        let word = word.trim();
        !word.is_empty() && title.contains(&word.to_lowercase())
    })
}

// Return byte offsets for the secret only, preserving the header or stream endpoint.
fn secret_range(s: &str) -> Option<std::ops::Range<usize>> {
    if let Some(scheme) = ["rtmp://", "rtmps://"].into_iter().find(|scheme| {
        s.get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    }) {
        let url = s[scheme.len()..]
            .split(|c: char| c.is_whitespace() || r#""',;(){}"#.contains(c))
            .next()?;
        let (host, path) = url.split_once('/')?;
        let path = path.split(['[', ']']).next()?;
        let (app, key) = path.split_once('/')?;
        let start = scheme.len() + host.len() + app.len() + 2;
        return (!host.is_empty() && !app.is_empty() && !key.is_empty())
            .then_some(start..start + key.len());
    }
    let (start, prefix_len) = if s.get(..6).is_some_and(|v| v.eq_ignore_ascii_case("bearer"))
        && s[6..].starts_with([' ', '\t'])
    {
        (s.len() - s[6..].trim_start_matches([' ', '\t']).len(), 0)
    } else {
        let prefix = ["sk-", "ghp_", "AIza"]
            .into_iter()
            .find(|p| s.starts_with(p))?;
        (0, prefix.len())
    };
    let token = s[start..]
        .split(|c: char| !c.is_ascii_alphanumeric() && !"-._~+/=".contains(c))
        .next()?
        .trim_end_matches('.');
    if start > 0 && s[start + token.len()..].starts_with("://") {
        return None;
    }
    (token.len() > prefix_len).then_some(start..start + token.len())
}

/// Mask common API keys, bearer credentials and RTMP stream keys in diagnostic text.
pub fn redact_sensitive_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut boundary = true;
    while let Some(c) = rest.chars().next() {
        if boundary {
            if let Some(range) = secret_range(rest) {
                out.push_str(&rest[..range.start]);
                out.push_str("[REDACTED]");
                rest = &rest[range.end..];
                boundary = false;
                continue;
            }
        }
        boundary = !c.is_ascii_alphanumeric() && c != '_';
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Remove credentials before applying the general diagnostic filters.
pub fn redact_stream_secrets(text: &str, secrets: &[&str]) -> String {
    let mut masked = text.to_owned();
    let mut secrets = secrets.to_vec();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for secret in secrets {
        if !secret.is_empty() {
            masked = masked.replace(secret, "***");
        }
    }
    let lower = masked.to_ascii_lowercase();
    let mut out = String::new();
    let mut pos = 0;
    while let Some(offset) = ["rtmp://", "rtmps://", "srt://"].iter()
        .filter_map(|scheme| lower[pos..].find(scheme)).min() {
        let start = pos + offset;
        out.push_str(&masked[pos..start]);
        let url = masked[start..].split(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>')).next().unwrap_or_default();
        let base = crate::stream_url_base_for_storage(url);
        out.push_str(&base);
        if base != url && !base.ends_with("***") {
            out.push_str(" ***");
        }
        pos = start + url.len();
    }
    out.push_str(&masked[pos..]);
    redact_sensitive_text(&out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Project;

    #[test]
    fn guard_defaults_and_bounds() {
        let mut project: Project = serde_json::from_str("{}").unwrap();
        assert!(!project.privacy_guard.enabled);
        assert!(project.privacy_guard.blur_notifications);
        assert_eq!(project.privacy_guard.blur_strength, 24);
        assert!(serde_json::to_value(&project)
            .unwrap()
            .get("privacy_guard")
            .is_none());
        let cfg = &mut project.privacy_guard;
        cfg.blur_strength = 0;
        cfg.sensitive_window_keywords = vec![" \t".into(), " A\u{85}WS ".into(), "😀".repeat(65)];
        cfg.sensitive_window_keywords
            .extend((0..40).map(|i| i.to_string()));
        project.sanitize();
        let cfg = &mut project.privacy_guard;
        assert_eq!(cfg.blur_strength, 4);
        assert_eq!(cfg.sensitive_window_keywords.len(), 32);
        assert_eq!(cfg.sensitive_window_keywords[0], "AWS");
        assert_eq!(cfg.sensitive_window_keywords[1], "😀".repeat(64));
        assert_eq!(cfg.sensitive_window_keywords[31], "29");
        cfg.blur_strength = 255;
        cfg.sanitize();
        assert_eq!(cfg.blur_strength, 48);
    }

    #[test]
    fn guard_matches_only_enabled_nonempty_keywords() {
        let mut cfg = PrivacyGuardConfig::default();
        assert!(!should_mask_window_title("AWS", &cfg));
        cfg.enabled = true;
        assert!(should_mask_window_title("editor: .ENV.local", &cfg));
        cfg.sensitive_window_keywords = vec![String::new(), "  ".into(), "École".into()];
        assert!(!should_mask_window_title("ordinary", &cfg));
        assert!(should_mask_window_title("école - mail", &cfg));
    }

    #[test]
    fn masks_credentials_in_context() {
        assert_eq!(
            redact_sensitive_text("鍵=sk-proj_abc-123, ghp_12345; \"AIza123_X\""),
            "鍵=[REDACTED], [REDACTED]; \"[REDACTED]\""
        );
        assert_eq!(
            redact_sensitive_text("Authorization: bEaReR  abc.de-f_+/==\nnext"),
            "Authorization: bEaReR  [REDACTED]\nnext"
        );
        for scheme in ["rtmp", "rtmps"] {
            let endpoint = format!("{scheme}://host:1935/live/");
            assert_eq!(
                redact_sensitive_text(&format!("{endpoint}key-123?auth=test")),
                format!("{endpoint}[REDACTED]")
            );
        }
        let normal = "通常の配信 desk-top, Bearer rtmp://host/live/";
        assert_eq!(redact_sensitive_text(normal), normal);
    }

    #[test]
    fn masks_rtmp_stream_keys_after_the_first_path_segment() {
        for (input, expected) in [
            (
                "url=\"rtmp://a.rtmp.youtube.com/live2/abcd-efgh-ijkl\" next",
                "url=\"rtmp://a.rtmp.youtube.com/live2/[REDACTED]\" next",
            ),
            (
                "(rtmp://live.twitch.tv/app/live_123_abc)\nnext",
                "(rtmp://live.twitch.tv/app/[REDACTED])\nnext",
            ),
            (
                "RTMP://host/live/key/extra?auth=test next",
                "RTMP://host/live/[REDACTED] next",
            ),
            (
                "[rTmPs://[::1]:1935/custom/配信キー]",
                "[rTmPs://[::1]:1935/custom/[REDACTED]]",
            ),
        ] {
            assert_eq!(redact_sensitive_text(input), expected);
        }
    }
}
