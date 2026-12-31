use age::x25519;
use flate2::{write::GzEncoder, Compression};
use serde_json::json;
use shared_video_transcriber::{
    browser::{
        auth_state, check_browser_version_compat, chromium_args, cleanup_singleton_locks,
        navigate_error, should_queue_cdp_event, AuthState,
    },
    media::{
        decide_target_retry, extract_aweme_id, extract_url, find_video, find_video_by_id,
        is_aweme_detail_url, is_no_speech_ffmpeg_error, is_non_speech_text, is_silent_pcm_wav,
        normalize_play_url, parse_aweme_detail_response, parse_dom_video_result,
        parse_mobile_share_html, parse_page_diagnostics, parse_whisper, select_video,
        select_video_candidates, should_fallback_to_ocr, AudioFailureKind, AwemeDetailOutcome,
        NetworkTracker, Segment, TargetRetryDecision, TempFileGuard, TranscribeMode,
    },
    network::{
        format_error_chain, parse_bilibili_mainland, parse_cloudflare_trace_mainland,
        parse_ipip_mainland, parse_qq_mainland,
    },
    ocr::{build_transcript, format_srt, parse_nbocr_jsonl, OcrBox, OcrFrameOutput, OcrRegion},
    profile::{decrypt_archive, encrypt_archive, normalize_profile_prefix, parse_identity},
    telegram::parse_retry_after,
};
use std::{fs, path::Path, time::Duration};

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
    assert!(parse_bilibili_mainland(
        r#"{"code":0,"data":{"addr":"183.24.92.161","country":"中国","province":"广东"}}"#
    )
    .unwrap());
    assert!(!parse_bilibili_mainland(
        r#"{"code":0,"data":{"addr":"1.2.3.4","country":"中国","province":"香港特别行政区"}}"#
    )
    .unwrap());
    assert!(parse_qq_mainland(
        r#"{"ret":0,"ip":"183.24.92.161","country":"中国","province":"广东省"}"#
    )
    .unwrap());
    assert!(
        !parse_qq_mainland(r#"{"ret":0,"ip":"1.2.3.4","country":"中国","province":"台湾省"}"#)
            .unwrap()
    );
    assert!(parse_cloudflare_trace_mainland("ip=183.24.92.161\nloc=CN\n").unwrap());
    assert!(!parse_cloudflare_trace_mainland("ip=8.8.8.8\nloc=US\n").unwrap());
    let io_err = std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out");
    assert_eq!(format_error_chain(&io_err), "connect timed out");
}

#[test]
fn matches_aweme_detail_api_urls_only() {
    assert!(is_aweme_detail_url(
        "https://www.douyin.com/aweme/v1/web/aweme/detail/?aweme_id=123"
    ));
    assert!(is_aweme_detail_url(
        "https://www.douyin.com/aweme/v1/web/aweme/detail?aweme_id=123"
    ));
    assert!(is_aweme_detail_url(
        "https://www.douyin.com/aweme/v2/web/aweme/detail/?aweme_id=123"
    ));
    assert!(is_aweme_detail_url(
        "https://www.iesdouyin.com/web/api/v2/aweme/iteminfo/?item_ids=123"
    ));
    assert!(!is_aweme_detail_url(
        "https://www.douyin.com/aweme/v1/web/aweme/detail_extra/?aweme_id=123"
    ));
    assert!(!is_aweme_detail_url(
        "https://www.douyin.com/aweme/v1/web/aweme/related/?aweme_id=123"
    ));
}

#[test]
fn parses_aweme_detail_outcomes_for_video_filter_and_risk_control() {
    let ok_body = br#"{"status_code":0,"aweme_detail":{"desc":"ok","video":{}}}"#;
    assert!(matches!(
        parse_aweme_detail_response(200, ok_body),
        AwemeDetailOutcome::Video(_)
    ));
    let filtered =
        br#"{"status_code":0,"aweme_detail":null,"filter_detail":{"filter_reason":"status_self_see"}}"#;
    assert_eq!(
        parse_aweme_detail_response(200, filtered),
        AwemeDetailOutcome::Filtered("status_self_see".into())
    );
    assert!(matches!(
        parse_aweme_detail_response(403, b"forbidden"),
        AwemeDetailOutcome::RiskControl(_)
    ));
    assert!(matches!(
        parse_aweme_detail_response(200, b""),
        AwemeDetailOutcome::RiskControl(_)
    ));
    assert!(matches!(
        parse_aweme_detail_response(200, br#"{"status_code":8}"#),
        AwemeDetailOutcome::RiskControl(_)
    ));
}

#[test]
fn finds_video_from_render_data_camelcase_and_skips_empty_stubs() {
    let payload = json!([
        {
            "desc": "空占位",
            "video": { "play_addr": { "url_list": [] } }
        },
        {
            "app": {
                "aweme": {
                    "desc": "桌面SSR视频",
                    "video": {
                        "bitRateList": [
                            {
                                "format": "mp4",
                                "bitRate": 200,
                                "playAddr": [{"src": "https://cdn.test/ssr-low.mp4"}]
                            }
                        ],
                        "playAddr": [{"src": "https://cdn.test/ssr-fallback.mp4"}]
                    }
                }
            }
        }
    ]);
    let found = find_video(&payload).unwrap();
    let (urls, title) = select_video_candidates(&found).unwrap();
    assert_eq!(title, "桌面SSR视频");
    assert_eq!(
        urls,
        vec![
            "https://cdn.test/ssr-low.mp4",
            "https://cdn.test/ssr-fallback.mp4"
        ]
    );
}

#[test]
fn extracts_dom_video_urls_and_ignores_blob_sources() {
    let dom = json!({
        "title": "示例标题 - 抖音",
        "urls": [
            "blob:https://www.douyin.com/1234",
            "https://v3-web.douyinvod.com/a.mp4",
            "https://v3-web.douyinvod.com/a.mp4",
            "https://v3-web.douyinvod.com/b.mp4"
        ]
    });
    let (urls, title) = parse_dom_video_result(&dom).unwrap();
    assert_eq!(title, "示例标题");
    assert_eq!(
        urls,
        vec![
            "https://v3-web.douyinvod.com/a.mp4",
            "https://v3-web.douyinvod.com/b.mp4"
        ]
    );
    assert!(parse_dom_video_result(&json!({"title": "", "urls": ["blob:https://x/1"]})).is_none());
}

#[test]
fn detects_captcha_and_canonical_retry_url_from_page_diagnostics() {
    let normal = parse_page_diagnostics(&json!({
        "origin": "https://www.douyin.com",
        "pathname": "/video/7690563427277802786",
        "readyState": "complete",
        "title": "普通视频 - 抖音",
        "snippet": "如何接收短信验证码教程",
        "hasCaptchaDom": false
    }));
    assert!(!normal.captcha);
    assert_eq!(
        normal.canonical_url.as_deref(),
        Some("https://www.douyin.com/video/7690563427277802786")
    );

    let captcha = parse_page_diagnostics(&json!({
        "origin": "https://www.douyin.com",
        "pathname": "/verify_center",
        "readyState": "complete",
        "title": "安全验证",
        "snippet": "请完成下列验证",
        "hasCaptchaDom": true
    }));
    assert!(captcha.captcha);
    assert_eq!(captcha.canonical_url, None);
}

#[test]
#[ignore = "Invoked by CI to verify Node docker-session.mjs age archives decrypt in Rust"]
fn decrypts_external_docker_login_archive_compatible_with_rust_restore() {
    let archive = std::env::var("SVT_VERIFY_ARCHIVE").expect("SVT_VERIFY_ARCHIVE");
    let key_raw = std::env::var("SVT_VERIFY_KEY").expect("SVT_VERIFY_KEY");
    let identity = parse_identity(key_raw.trim()).unwrap();
    let work = tempfile::tempdir().unwrap();
    decrypt_archive(Path::new(&archive), work.path(), &identity).unwrap();
    assert!(work.path().join("browser.ini").is_file());
    assert!(work.path().join("login-valid.json").is_file());
    assert_eq!(
        fs::read_to_string(work.path().join("user-data/Default/Cookies")).unwrap(),
        "interop-cookie-value"
    );
    assert_eq!(
        fs::read_to_string(work.path().join("user-data/Default/Cache/entry")).unwrap(),
        "interop-cache-entry"
    );
    assert!(!work.path().join("user-data/SingletonLock").exists());
}

#[test]
fn chromium_args_include_stealth_and_locale_without_automation_flags() {
    let args = chromium_args(Path::new("/tmp/user-data"), 9333);
    assert!(args.iter().any(|a| a == "--remote-debugging-port=9333"));
    assert!(args.iter().any(|a| a == "--window-size=1440,1000"));
    assert!(args.iter().any(|a| a == "--lang=zh-CN"));
    assert!(args
        .iter()
        .any(|a| a == "--disable-blink-features=AutomationControlled"));
    assert!(args
        .iter()
        .any(|a| a == "--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
    assert!(args.iter().any(|a| a == "--disable-quic"));
    assert!(!args.iter().any(|a| a.contains("enable-automation")));
    assert!(!args.iter().any(|a| a.contains("--headless")));
}

#[test]
fn cleanup_singleton_locks_removes_locks_only() {
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("SingletonLock"), "lock").unwrap();
    fs::write(work.path().join("SingletonCookie"), "cookie").unwrap();
    fs::write(work.path().join("Local State"), "keep").unwrap();
    cleanup_singleton_locks(work.path()).unwrap();
    assert!(!work.path().join("SingletonLock").exists());
    assert!(!work.path().join("SingletonCookie").exists());
    assert!(work.path().join("Local State").is_file());
}

#[test]
fn cdp_event_filter_skips_data_received_and_keeps_network_and_page() {
    assert!(!should_queue_cdp_event(
        &json!({"method": "Network.dataReceived"})
    ));
    assert!(should_queue_cdp_event(
        &json!({"method": "Network.requestWillBeSent"})
    ));
    assert!(should_queue_cdp_event(
        &json!({"method": "Network.loadingFailed"})
    ));
    assert!(should_queue_cdp_event(
        &json!({"method": "Page.loadEventFired"})
    ));
    assert!(!should_queue_cdp_event(
        &json!({"method": "Runtime.consoleAPICalled"})
    ));
}

#[test]
fn browser_version_compat_warns_only_on_major_downgrade() {
    assert!(check_browser_version_compat("Chrome/156.0.8078.79", "Chrome/156.0.8078.79").is_none());
    assert!(check_browser_version_compat("Chrome/154.0.0.0", "Chrome/156.0.8078.79").is_none());
    let warn = check_browser_version_compat("Chrome/156.0.8078.79", "Chrome/140.0.0.0").unwrap();
    assert!(warn.contains("140"));
    assert!(warn.contains("156"));
}

#[test]
fn decide_target_retry_extends_interactive_and_aborts_on_captcha() {
    assert_eq!(
        decide_target_retry(1, 2, "interactive", false, false, 3, false),
        TargetRetryDecision::ExtendWait(Duration::from_secs(45))
    );
    assert_eq!(
        decide_target_retry(1, 2, "interactive", false, false, 3, true),
        TargetRetryDecision::RetryAfter(Duration::from_secs(10))
    );
    assert_eq!(
        decide_target_retry(1, 2, "complete", false, true, 0, false),
        TargetRetryDecision::RetryAfter(Duration::from_secs(15))
    );
    assert_eq!(
        decide_target_retry(1, 2, "interactive", true, false, 3, false),
        TargetRetryDecision::Abort
    );
    assert_eq!(
        decide_target_retry(2, 2, "complete", false, false, 0, true),
        TargetRetryDecision::Abort
    );
}

#[test]
fn extracts_aweme_id_and_normalizes_playwm_urls() {
    assert_eq!(
        extract_aweme_id("https://www.douyin.com/video/7708739702790459569").as_deref(),
        Some("7708739702790459569")
    );
    assert_eq!(
        extract_aweme_id("https://www.iesdouyin.com/share/video/7702458437526899978/").as_deref(),
        Some("7702458437526899978")
    );
    assert_eq!(
        extract_aweme_id("https://www.douyin.com/discover?modal_id=7690563427277802786").as_deref(),
        Some("7690563427277802786")
    );
    assert_eq!(extract_aweme_id("https://v.douyin.com/5rrrLdlaP2Q/"), None);
    assert_eq!(
        normalize_play_url("https://aweme.snssdk.com/aweme/v1/playwm/?video_id=abc"),
        "https://aweme.snssdk.com/aweme/v1/play/?video_id=abc"
    );
}

#[test]
fn parses_iesdouyin_mobile_share_router_data_and_filter_list() {
    let ok_html = r#"<html><script>window._ROUTER_DATA = {"loaderData":{"video_(id)/page":{"videoInfoRes":{"item_list":[{"aweme_id":"7708739702790459569","desc":"移动端视频","video":{"play_addr":{"url_list":["https://aweme.snssdk.com/aweme/v1/playwm/?video_id=v1"]}}}]}}}};</script></html>"#;
    match parse_mobile_share_html(ok_html, Some("7708739702790459569")) {
        AwemeDetailOutcome::Video(detail) => {
            let (urls, title) = select_video_candidates(&detail).unwrap();
            assert_eq!(title, "移动端视频");
            assert_eq!(
                urls,
                vec!["https://aweme.snssdk.com/aweme/v1/play/?video_id=v1"]
            );
        }
        other => panic!("expected video, got {other:?}"),
    }

    let filtered_html = r#"<html><script>window._ROUTER_DATA = {"loaderData":{"video_(id)/page":{"videoInfoRes":{"item_list":[],"filter_list":[{"filter_reason":"status_delete"}]}}}};</script></html>"#;
    assert_eq!(
        parse_mobile_share_html(filtered_html, Some("123")),
        AwemeDetailOutcome::Filtered("status_delete".into())
    );
}

#[test]
fn find_video_by_id_prefers_matching_aweme_id_over_related_recommendations() {
    let payload = json!({
        "related": [
            {
                "aweme_id": "111111",
                "desc": "无关推荐视频",
                "video": {"play_addr": {"url_list": ["https://cdn.test/related.mp4"]}}
            }
        ],
        "target": {
            "aweme_id": "7708739702790459569",
            "desc": "目标视频",
            "video": {"play_addr": {"url_list": ["https://cdn.test/target.mp4"]}}
        }
    });
    let matched = find_video_by_id(&payload, Some("7708739702790459569")).unwrap();
    let (urls, title) = select_video_candidates(&matched).unwrap();
    assert_eq!(title, "目标视频");
    assert_eq!(urls, vec!["https://cdn.test/target.mp4"]);
    assert!(find_video_by_id(&payload, Some("999999")).is_none());
}

#[test]
fn network_tracker_records_pre_header_detail_failure_and_doc_status() {
    let mut tracker = NetworkTracker::default();
    assert!(tracker
        .on_event(&json!({
            "method": "Network.requestWillBeSent",
            "params": {"requestId": "doc1", "type": "Document", "request": {"url": "https://www.douyin.com/video/123"}}
        }))
        .is_none());
    assert!(tracker
        .on_event(&json!({
            "method": "Network.responseReceived",
            "params": {"requestId": "doc1", "response": {"status": 200, "url": "https://www.douyin.com/video/123"}}
        }))
        .is_none());
    assert!(tracker
        .on_event(&json!({
            "method": "Network.requestWillBeSent",
            "params": {"requestId": "det1", "type": "XHR", "request": {"url": "https://www.douyin.com/aweme/v1/web/aweme/detail/?aweme_id=123"}}
        }))
        .is_none());
    assert!(tracker
        .on_event(&json!({
            "method": "Network.loadingFailed",
            "params": {"requestId": "det1", "errorText": "net::ERR_TIMED_OUT"}
        }))
        .is_none());
    assert_eq!(tracker.doc_status, Some(200));
    assert_eq!(tracker.detail_sent, 1);
    assert_eq!(tracker.detail_seen, 0);
    assert_eq!(tracker.detail_failed, 1);
    assert_eq!(tracker.net_total, 2);
    assert_eq!(tracker.net_failed, 1);
    assert!(!tracker.captcha_net);
    // Background rmc-nocaptcha telemetry iframe must not be misclassified as captcha.
    assert!(tracker
        .on_event(&json!({
            "method": "Network.requestWillBeSent",
            "params": {"requestId": "nc1", "type": "Document", "request": {"url": "https://lf-rc1.yhgfb-cn-static.com/obj/rc-verifycenter/rmc-nocaptcha/1.0.0.54/index.html"}}
        }))
        .is_none());
    assert!(!tracker.captcha_net);
}

#[test]
fn audio_failure_classification_and_temp_file_guard() {
    assert!(should_fallback_to_ocr(AudioFailureKind::NoSpeech));
    assert!(!should_fallback_to_ocr(AudioFailureKind::Fatal));
    assert!(is_no_speech_ffmpeg_error(
        "Output file #0 does not contain any stream"
    ));
    assert!(!is_no_speech_ffmpeg_error("Permission denied"));

    let work = tempfile::tempdir().unwrap();
    let temp_wav = work.path().join("audio.wav");
    fs::write(&temp_wav, b"wav").unwrap();
    {
        let _guard = TempFileGuard::new(vec![temp_wav.clone()]);
        assert!(temp_wav.exists());
    }
    assert!(!temp_wav.exists());
}

#[test]
fn profile_prefix_normalization_and_archive_excludes_caches_and_rejects_symlinks() {
    assert_eq!(
        normalize_profile_prefix(" /profiles/douyin/ ").unwrap(),
        "profiles/douyin"
    );
    assert!(normalize_profile_prefix("///").is_err());

    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    fs::create_dir_all(source.join("user-data/Default/Cache")).unwrap();
    fs::create_dir_all(source.join("user-data/Default/GPUCache")).unwrap();
    fs::write(source.join("browser.ini"), "ok").unwrap();
    fs::write(source.join("user-data/Default/Cache/entry"), "keep").unwrap();
    fs::write(source.join("user-data/Default/GPUCache/junk"), "drop").unwrap();
    let key = x25519::Identity::generate();
    let archive = work.path().join("profile.age");
    encrypt_archive(&source, &archive, &key).unwrap();
    let restored = work.path().join("restored");
    fs::create_dir(&restored).unwrap();
    decrypt_archive(&archive, &restored, &key).unwrap();
    assert!(restored.join("user-data/Default/Cache/entry").is_file());
    assert!(!restored.join("user-data/Default/GPUCache").exists());

    // Build an encrypted tar.gz containing a symlink and confirm decrypt_archive rejects it.
    let bad_archive = work.path().join("symlink.age");
    let recipient = key.to_public();
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .unwrap();
    let encrypted = encryptor
        .wrap_output(fs::File::create(&bad_archive).unwrap())
        .unwrap();
    let compressed = GzEncoder::new(encrypted, Compression::default());
    let mut builder = tar::Builder::new(compressed);
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_cksum();
    builder
        .append_link(&mut header, "evil-link", "/etc/passwd")
        .unwrap();
    builder
        .into_inner()
        .unwrap()
        .finish()
        .unwrap()
        .finish()
        .unwrap();
    let bad_dest = work.path().join("bad-dest");
    fs::create_dir(&bad_dest).unwrap();
    assert!(decrypt_archive(&bad_archive, &bad_dest, &key).is_err());
}

#[test]
fn telegram_retry_after_parser_clamps_backoff() {
    assert_eq!(
        parse_retry_after(&json!({"parameters": {"retry_after": 7}})),
        Duration::from_secs(7)
    );
    assert_eq!(
        parse_retry_after(&json!({"parameters": {"retry_after": 120}})),
        Duration::from_secs(30)
    );
    assert_eq!(
        parse_retry_after(&json!({"parameters": {"retry_after": 0}})),
        Duration::from_secs(1)
    );
    assert_eq!(parse_retry_after(&json!({})), Duration::from_secs(2));
}
