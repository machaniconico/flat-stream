use flat_output::{format_session_subtitles, format_srt, format_vtt, SubtitleCue, SubtitleFormat};

fn cue(start_ms: u64, end_ms: u64, text: &str) -> SubtitleCue {
    SubtitleCue {
        start_ms,
        end_ms,
        text: text.into(),
    }
}

#[test]
fn captions_theme4_format_srt_and_format_vtt_exact_bytes_and_escaping() {
    let cues = [
        cue(42, 55, " \t\u{0000}\r\n\u{0085} "),
        cue(
            2_003,
            3_049,
            "  日本語\x01 & <猫>\r\n \t\r English --> &amp;  ",
        ),
        cue(3_600_007, 3_600_007, "同時刻"),
        cue(360_000_890, 360_000_000, "逆順"),
    ];
    assert_eq!(
        format_srt(&cues).as_bytes(),
        concat!(
            "1\n00:00:02,003 --> 00:00:03,049\n日本語 & <猫>\nEnglish --> &amp;\n\n",
            "2\n01:00:00,007 --> 01:00:00,107\n同時刻\n\n",
            "3\n100:00:00,890 --> 100:00:00,990\n逆順\n\n",
        )
        .as_bytes(),
    );
    assert_eq!(
        format_vtt(&cues).as_bytes(),
        concat!(
            "WEBVTT\n\n",
            "00:00:02.003 --> 00:00:03.049\n日本語 &amp; &lt;猫&gt;\nEnglish --&gt; &amp;amp;\n\n",
            "01:00:00.007 --> 01:00:00.107\n同時刻\n\n",
            "100:00:00.890 --> 100:00:00.990\n逆順\n\n",
        )
        .as_bytes(),
    );
    assert_eq!(format_vtt(&[]).as_bytes(), b"WEBVTT\n\n");
    assert_eq!(format_srt(&[]).as_bytes(), b"");
}

#[test]
fn captions_theme4_session_formatter_rebases_first_emitted_cue_to_zero() {
    let epoch = 1_796_000_000_000;
    let empty = [
        cue(epoch - 99_000, epoch - 12, " \r\n "),
        cue(epoch - 5, epoch, "\0\x07\t"),
    ];
    let cues = [
        empty[0].clone(),
        empty[1].clone(),
        cue(epoch, epoch + 1, " はじめ \r\n first "),
        cue(epoch + 900, epoch + 1_225, "二番目 & second"),
        cue(epoch + 1_225, epoch + 1_200, "最後"),
    ];
    let (srt, count) = format_session_subtitles(&cues, SubtitleFormat::Srt);
    assert_eq!(count, 3);
    assert_eq!(
        srt.as_bytes(),
        concat!(
            "1\n00:00:00,000 --> 00:00:00,100\nはじめ\nfirst\n\n",
            "2\n00:00:00,900 --> 00:00:01,225\n二番目 & second\n\n",
            "3\n00:00:01,225 --> 00:00:01,325\n最後\n\n",
        )
        .as_bytes(),
    );
    let (vtt, count) = format_session_subtitles(&cues, SubtitleFormat::Vtt);
    assert_eq!(count, 3);
    assert_eq!(
        vtt.as_bytes(),
        concat!(
            "WEBVTT\n\n",
            "00:00:00.000 --> 00:00:00.100\nはじめ\nfirst\n\n",
            "00:00:00.900 --> 00:00:01.225\n二番目 &amp; second\n\n",
            "00:00:01.225 --> 00:00:01.325\n最後\n\n",
        )
        .as_bytes(),
    );
    assert_eq!(
        format_session_subtitles(&empty, SubtitleFormat::Srt),
        (String::new(), 0)
    );
    assert_eq!(
        format_session_subtitles(&empty, SubtitleFormat::Vtt),
        ("WEBVTT\n\n".into(), 0)
    );
}
