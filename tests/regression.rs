use age::x25519;
use serde_json::json;
use shared_video_transcriber::{
    browser::{auth_state, navigate_error, AuthState},
    media::{
        extract_url, is_non_speech_text, is_silent_pcm_wav, parse_whisper, select_video,
        select_video_candidates, Segment, TranscribeMode,
    },
    network::{parse_cloudflare_trace_mainland, parse_ipip_mainland},
    ocr::{build_transcript, format_srt, parse_nbocr_jsonl, OcrBox, OcrFrameOutput, OcrRegion},
    profile::{decrypt_archive, encrypt_archive},
};
use std::fs;

#[test]
fn accepts_douyin_share_text_only() {
    assert_eq!(
        extract_url("3.24 分享 https://v.douyin.com/abc123/ 复制打开抖音").unwrap(),
        "https://v.douyin.com/abc123/"
    );
    assert_eq!(
        extract_url("douyin.com/video/123456").unwrap(),
        "https://douyin.com/video/123456"
    );
    for value in [
        "https://youtube.com/watch?v=a",
        "https://bilibili.com/video/a",
        "https://evildouyin.com/video/a",
        "https://douyin.com.evil.test/video/1",
        "https://evil.test/v.douyin.com/abc/",
    ] {
        assert!(extract_url(value).is_err(), "must reject {value}");
    }
}

#[test]
fn login_requires_authenticated_self_response() {
    assert_eq!(
        auth_state(&json!({"status_code":0,"user":{"uid":"123"}})),
        AuthState::Valid
    );
    assert_eq!(
        auth_state(&json!({"status_code":0,"user":{"uid":"0"}})),
        AuthState::Unknown
    );
    assert_eq!(auth_state(&json!({"status_code":8})), AuthState::Expired);
    assert_eq!(
        auth_state(&json!({"cookies":["sessionid"]})),
        AuthState::Unknown
    );
}

#[test]
fn chooses_progressive_audio_video_instead_of_silent_dash() {
    let value = json!({"desc":"测试","video":{"bit_rate":[
        {"format":"dash","bit_rate":10,"play_addr":{"url_list":["https://cdn.test/silent"]}},
        {"format":"mp4","bit_rate":300,"play_addr":{"url_list":["https://cdn.test/high"]}},
        {"format":"mp4","bit_rate":100,"play_addr":{"url_list":["https://cdn.test/low"]}}
    ]}});
    assert_eq!(
        select_video(&value).unwrap(),
        ("https://cdn.test/low".into(), "测试".into())
    );
}

#[test]
fn whisper_millisecond_offsets_are_converted_once() {
    let value = json!({"result":{"language":"zh"},"transcription":[{"offsets":{"from":1230,"to":4560},"text":" 你好 "}]});
    let result = parse_whisper(&value, "source", "title").unwrap();
    assert_eq!(result.segments[0].start, 1.23);
    assert_eq!(result.segments[0].end, 4.56);
    assert_eq!(result.text, "你好");
    assert_eq!(result.source_type, "audio");
    assert!(parse_whisper(
        &json!({"result":{"language":"zh"},"transcription":[]}),
        "",
        ""
    )
    .is_err());
    assert!(parse_whisper(
        &json!({"result":{"language":"zh"},"transcription":[{"offsets":{"from":0,"to":2000},"text":" [音乐] "},{"offsets":{"from":2000,"to":4000},"text":" ♪ ♫ "}]}),
        "",
        ""
    )
    .is_err());
    assert!(is_non_speech_text("[BLANK_AUDIO]"));
    assert!(is_non_speech_text("(Music)"));
    assert!(!is_non_speech_text("[音乐] 你好世界"));
}

#[test]
fn transcribe_mode_parser_accepts_known_modes_only() {
    assert_eq!(TranscribeMode::parse("auto").unwrap(), TranscribeMode::Auto);
    assert_eq!(
        TranscribeMode::parse("audio").unwrap(),
        TranscribeMode::Audio
    );
    assert_eq!(TranscribeMode::parse("ocr").unwrap(), TranscribeMode::Ocr);
    assert!(TranscribeMode::parse("unknown").is_err());
}

#[test]
fn ocr_merges_adjacent_frames_filters_static_watermarks_and_formats_srt() {
    let make_frame = |idx: usize, subtitle: &str, conf: f32| OcrFrameOutput {
        file: format!("/tmp/frames/frame_{idx:06}.jpg"),
        results: vec![
            OcrRegion {
                text: "@抖音号123".into(),
                confidence: 0.95,
                bbox: OcrBox {
                    x: 12,
                    y: 16,
                    width: 120,
                    height: 24,
                },
            },
            OcrRegion {
                text: subtitle.into(),
                confidence: conf,
                bbox: OcrBox {
                    x: 100,
                    y: 380,
                    width: 400,
                    height: 48,
                },
            },
            OcrRegion {
                text: "噪点".into(),
                confidence: 0.25,
                bbox: OcrBox {
                    x: 200,
                    y: 200,
                    width: 40,
                    height: 20,
                },
            },
        ],
    };
    let frames = vec![
        make_frame(1, "你好世界", 0.85),
        make_frame(2, "你好世界", 0.95),
        make_frame(3, "你好世界。", 0.90),
        make_frame(4, "第二句画面字幕", 0.92),
        make_frame(5, "第二句画面字幕", 0.88),
        make_frame(6, "第二句画面字幕", 0.91),
    ];
    let transcript = build_transcript(&frames, 1.0, "src", "title", "zh").unwrap();
    assert_eq!(transcript.source_type, "ocr");
    assert_eq!(transcript.segments.len(), 2);
    assert_eq!(transcript.segments[0].text, "你好世界");
    assert_eq!(transcript.segments[0].start, 0.0);
    assert_eq!(transcript.segments[0].end, 3.0);
    assert_eq!(transcript.segments[1].text, "第二句画面字幕");
    assert_eq!(transcript.segments[1].start, 3.0);
    assert_eq!(transcript.segments[1].end, 6.0);
    let srt = format_srt(&transcript.segments);
    assert!(srt.contains("00:00:00,000 --> 00:00:03,000\n你好世界\n"));
    assert!(srt.contains("00:00:03,000 --> 00:00:06,000\n第二句画面字幕\n"));
}

#[test]
fn ocr_keeps_single_static_caption_when_no_other_text_exists() {
    let frames: Vec<OcrFrameOutput> = (1..=6)
        .map(|idx| OcrFrameOutput {
            file: format!("/tmp/frames/frame_{idx:06}.jpg"),
            results: vec![OcrRegion {
                text: "人生如逆旅".into(),
                confidence: 0.93,
                bbox: OcrBox {
                    x: 100,
                    y: 220,
                    width: 300,
                    height: 50,
                },
            }],
        })
        .collect();
    let transcript = build_transcript(&frames, 1.0, "src", "title", "zh").unwrap();
    assert_eq!(transcript.segments.len(), 1);
    assert_eq!(transcript.segments[0].text, "人生如逆旅");
}

#[test]
fn ocr_jsonl_parser_reads_valid_lines() {
    let sample = "\n{\"file\":\"/tmp/frame_000001.jpg\",\"results\":[{\"text\":\"测试\",\"confidence\":0.9,\"bbox\":{\"x\":1,\"y\":2,\"width\":30,\"height\":20}}]}\n";
    let parsed = parse_nbocr_jsonl(sample).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].results[0].text, "测试");
    let _ = Segment {
        start: 0.0,
        end: 1.0,
        text: "ok".into(),
    };
}

#[test]
fn full_profile_roundtrip_preserves_ini_databases_and_caches() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    fs::create_dir_all(source.join("user-data/Default/Cache")).unwrap();
    fs::create_dir_all(source.join("user-data/Default/IndexedDB")).unwrap();
    for (name, contents) in [
        ("browser.ini", "config"),
        ("user-data/Default/Cookies", "cookies"),
        ("user-data/Default/Cache/entry", "cached"),
        ("user-data/Default/IndexedDB/data", "indexed"),
    ] {
        fs::write(source.join(name), contents).unwrap();
    }
    fs::write(source.join("user-data/SingletonLock"), "runtime").unwrap();
    let key = x25519::Identity::generate();
    let encrypted = work.path().join("profile.age");
    encrypt_archive(&source, &encrypted, &key).unwrap();
    let destination = work.path().join("restored");
    fs::create_dir(&destination).unwrap();
    decrypt_archive(&encrypted, &destination, &key).unwrap();
    assert_eq!(
        fs::read(destination.join("browser.ini")).unwrap(),
        b"config"
    );
    assert_eq!(
        fs::read(destination.join("user-data/Default/Cache/entry")).unwrap(),
        b"cached"
    );
    assert_eq!(
        fs::read(destination.join("user-data/Default/IndexedDB/data")).unwrap(),
        b"indexed"
    );
    assert!(!destination.join("user-data/SingletonLock").exists());
    assert!(decrypt_archive(
        &encrypted,
        &work.path().join("wrong-key"),
        &x25519::Identity::generate()
    )
    .is_err());
    let mut damaged = fs::read(&encrypted).unwrap();
    let end = damaged.len() - 1;
    damaged[end] ^= 1;
    fs::write(&encrypted, damaged).unwrap();
    let rejected = work.path().join("damaged");
    fs::create_dir(&rejected).unwrap();
    assert!(decrypt_archive(&encrypted, &rejected, &key).is_err());
    assert_eq!(fs::read_dir(rejected).unwrap().count(), 0);
}

#[test]
fn detects_silent_and_audible_pcm_wav() {
    let work = tempfile::tempdir().unwrap();
    let silent = work.path().join("silent.wav");
    let audible = work.path().join("audible.wav");
    let make_wav = |samples: &[i16]| {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&16000u32.to_le_bytes());
        bytes.extend_from_slice(&32000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    };
    fs::write(&silent, make_wav(&[0, 10, -10, 0])).unwrap();
    fs::write(&audible, make_wav(&[0, 500, -1200, 0])).unwrap();
    assert!(is_silent_pcm_wav(&silent).unwrap());
    assert!(!is_silent_pcm_wav(&audible).unwrap());
}

#[test]
fn ocr_suppresses_repeated_chapter_header_across_frames() {
    let header = OcrRegion {
        text: "第一幕·认知博弈".into(),
        confidence: 0.96,
        bbox: OcrBox {
            x: 100,
            y: 120,
            width: 300,
            height: 40,
        },
    };
    let frames = vec![
        OcrFrameOutput {
            file: "frame_000001.jpg".into(),
            results: vec![
                header.clone(),
                OcrRegion {
                    text: "先搞清楚一件事".into(),
                    confidence: 0.95,
                    bbox: OcrBox {
                        x: 100,
                        y: 620,
                        width: 300,
                        height: 44,
                    },
                },
            ],
        },
        OcrFrameOutput {
            file: "frame_000002.jpg".into(),
            results: vec![
                header,
                OcrRegion {
                    text: "面试官不是裁判".into(),
                    confidence: 0.95,
                    bbox: OcrBox {
                        x: 100,
                        y: 620,
                        width: 300,
                        height: 44,
                    },
                },
            ],
        },
    ];
    let transcript = build_transcript(&frames, 1.0, "src", "title", "zh").unwrap();
    assert_eq!(transcript.segments.len(), 2);
    assert_eq!(
        transcript.segments[0].text,
        "第一幕·认知博弈 先搞清楚一件事"
    );
    assert_eq!(transcript.segments[1].text, "面试官不是裁判");
}

#[test]
fn detects_cdp_navigation_errors() {
    assert_eq!(navigate_error(&json!({"frameId": "1"})), None);
    assert_eq!(
        navigate_error(&json!({"frameId": "1", "errorText": "  "})),
        None
    );
    assert_eq!(
        navigate_error(&json!({"frameId": "1", "errorText": "net::ERR_TIMED_OUT"})),
        Some("net::ERR_TIMED_OUT")
    );
}

#[test]
fn collects_deduplicated_video_mirror_candidates() {
    let value = json!({
        "desc": "多线路测试",
        "video": {
            "bit_rate": [
                {
                    "format": "mp4",
                    "bit_rate": 100,
                    "play_addr": {
                        "url_list": ["https://a.test/1.mp4", "https://b.test/1.mp4"]
                    }
                }
            ],
            "play_addr": {
                "url_list": ["https://b.test/1.mp4", "https://c.test/2.mp4"]
            }
        }
    });
    let (urls, title) = select_video_candidates(&value).unwrap();
    assert_eq!(title, "多线路测试");
    assert_eq!(
        urls,
        vec![
            "https://a.test/1.mp4",
            "https://b.test/1.mp4",
            "https://c.test/2.mp4"
        ]
    );
}

#[test]
fn verifies_mainland_ip_from_ipip_and_cloudflare() {
    assert!(parse_ipip_mainland(
        r#"{"ret":"ok","data":{"ip":"183.24.92.161","location":["中国","广东","广州","","电信"]}}"#
    )
    .unwrap());
    assert!(!parse_ipip_mainland(
        r#"{"ret":"ok","data":{"ip":"1.2.3.4","location":["中国","香港","","",""]}}"#
    )
    .unwrap());
    assert!(!parse_ipip_mainland(
        r#"{"ret":"ok","data":{"ip":"8.8.8.8","location":["美国","加利福尼亚","","",""]}}"#
    )
    .unwrap());
    assert!(parse_cloudflare_trace_mainland("ip=183.24.92.161\nloc=CN\n").unwrap());
    assert!(!parse_cloudflare_trace_mainland("ip=8.8.8.8\nloc=US\n").unwrap());
}
