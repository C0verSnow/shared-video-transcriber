//! On-screen subtitle OCR fallback for videos without usable spoken audio.
//!
//! Architecture inspired by:
//! - zibo-chen/newbee-ocr-cli (Apache-2.0): https://github.com/zibo-chen/newbee-ocr-cli
//! - YaoFANGUK/video-subtitle-extractor (Apache-2.0): https://github.com/YaoFANGUK/video-subtitle-extractor

use crate::{
    config::{private_dir, Config},
    media::{Segment, Transcript},
};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    env,
    fmt::Write as _,
    fs,
    path::Path,
    process::{Command, Stdio},
};

const DEFAULT_FPS: f64 = 1.0;
const DEFAULT_MAX_FRAMES: usize = 600;
const MIN_CONFIDENCE: f32 = 0.55;
const STATIC_FRAME_RATIO: f64 = 0.50;
const STATIC_MIN_FRAMES: usize = 5;
const MERGE_SIMILARITY: f64 = 0.80;
const REGION_REPEAT_DX: i32 = 96;
const REGION_REPEAT_DY: i32 = 64;

#[derive(Debug, Clone, Deserialize)]
pub struct OcrFrameOutput {
    pub file: String,
    pub results: Vec<OcrRegion>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OcrRegion {
    pub text: String,
    pub confidence: f32,
    pub bbox: OcrBox,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OcrBox {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

pub fn extract_subtitles(
    config: &Config,
    media: &Path,
    directory: &Path,
    source: &str,
    title: &str,
    language: &str,
) -> Result<Transcript> {
    let fps = load_fps()?;
    let max_frames = load_max_frames()?;
    let model = env::var("OCR_MODEL").unwrap_or_else(|_| "v6-tiny".into());
    let frames_dir = directory.join("frames");
    private_dir(&frames_dir)?;

    let extract_result = run_ocr_pipeline(
        config,
        media,
        &frames_dir,
        fps,
        max_frames,
        &model,
        source,
        title,
        language,
    );
    let _ = fs::remove_dir_all(&frames_dir);
    let transcript = extract_result?;

    fs::write(
        directory.join("transcript.txt"),
        format!("{}\n", transcript.text),
    )?;
    fs::write(
        directory.join("transcript.srt"),
        format_srt(&transcript.segments),
    )?;
    Ok(transcript)
}

#[allow(clippy::too_many_arguments)]
fn run_ocr_pipeline(
    config: &Config,
    media: &Path,
    frames_dir: &Path,
    fps: f64,
    max_frames: usize,
    model: &str,
    source: &str,
    title: &str,
    language: &str,
) -> Result<Transcript> {
    eprintln!("正在抽取视频画面用于字幕识别");
    extract_frames(media, frames_dir, fps, max_frames)?;
    let frame_count = fs::read_dir(frames_dir)?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
        })
        .count();
    if frame_count == 0 {
        bail!("视频没有可用画面帧，无法进行画面字幕识别");
    }

    eprintln!("正在进行画面字幕 OCR 识别（共 {frame_count} 帧）");
    let ocr_lang = map_ocr_language(language);
    let ocr_bin = &config.ocr;
    let output = Command::new(ocr_bin)
        .arg("batch")
        .arg(frames_dir)
        .args(["-l", ocr_lang, "-d", model, "-f", "jsonl", "-t", "2"])
        .output()
        .with_context(|| format!("无法启动画面字幕识别（{ocr_bin}），请检查依赖是否安装"))?;
    if !output.status.success() {
        bail!("画面字幕识别失败（退出码 {:?}）", output.status.code());
    }
    let stdout = String::from_utf8(output.stdout).context("画面字幕识别输出不是有效 UTF-8")?;
    let frames = parse_nbocr_jsonl(&stdout)?;
    build_transcript(&frames, fps, source, title, language)
}

fn extract_frames(media: &Path, frames_dir: &Path, fps: f64, max_frames: usize) -> Result<()> {
    let filter = format!("fps={fps},scale='min(1080,iw)':-2");
    let pattern = frames_dir.join("frame_%06d.jpg");
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(media)
        .args(["-an", "-vf", &filter, "-frames:v", &max_frames.to_string()])
        .args(["-q:v", "3"])
        .arg(&pattern)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("无法启动 ffmpeg 抽取视频画面")?;
    if !status.success() {
        bail!("视频没有可用画面帧，无法进行画面字幕识别");
    }
    Ok(())
}

fn load_fps() -> Result<f64> {
    let fps = match env::var("OCR_FPS") {
        Ok(value) => value
            .parse::<f64>()
            .context("OCR_FPS 必须是大于 0 的数字")?,
        Err(_) => DEFAULT_FPS,
    };
    if !(0.1..=10.0).contains(&fps) {
        bail!("OCR_FPS 必须在 0.1 到 10.0 之间");
    }
    Ok(fps)
}

fn load_max_frames() -> Result<usize> {
    let max_frames = match env::var("OCR_MAX_FRAMES") {
        Ok(value) => value
            .parse::<usize>()
            .context("OCR_MAX_FRAMES 必须是正整数")?,
        Err(_) => DEFAULT_MAX_FRAMES,
    };
    if !(1..=3600).contains(&max_frames) {
        bail!("OCR_MAX_FRAMES 必须在 1 到 3600 之间");
    }
    Ok(max_frames)
}

fn map_ocr_language(language: &str) -> &'static str {
    match language {
        "en" => "english",
        _ => "chinese",
    }
}

pub fn parse_nbocr_jsonl(input: &str) -> Result<Vec<OcrFrameOutput>> {
    let mut frames = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let parsed: OcrFrameOutput =
            serde_json::from_str(trimmed).context("画面字幕识别 JSONL 输出格式不兼容")?;
        frames.push(parsed);
    }
    Ok(frames)
}

pub fn build_transcript(
    frames: &[OcrFrameOutput],
    fps: f64,
    source: &str,
    title: &str,
    language: &str,
) -> Result<Transcript> {
    if !(0.1..=10.0).contains(&fps) {
        bail!("OCR 抽帧帧率无效");
    }
    let mut indexed: Vec<(usize, &OcrFrameOutput)> = frames
        .iter()
        .enumerate()
        .map(|(fallback, frame)| {
            (
                parse_frame_index(&frame.file).unwrap_or(fallback + 1),
                frame,
            )
        })
        .collect();
    indexed.sort_by_key(|(idx, _)| *idx);

    let total_frames = indexed.len();
    let static_texts = find_static_overlays(&indexed, total_frames);

    let mut merged: Vec<MergedCue> = Vec::new();
    let max_gap = (1.0 / fps) + 0.01;
    let mut prev_frame_idx: Option<usize> = None;
    let mut prev_regions: Vec<TrackedRegion> = Vec::new();

    for (frame_idx, frame) in indexed {
        let regions: Vec<&OcrRegion> = frame
            .results
            .iter()
            .filter(|region| region.confidence >= MIN_CONFIDENCE)
            .filter(|region| {
                let norm = normalize_text(&region.text);
                !norm.is_empty() && !static_texts.contains(&norm)
            })
            .collect();
        if regions.is_empty() {
            continue;
        }
        let start = (frame_idx.saturating_sub(1)) as f64 / fps;
        let end = frame_idx as f64 / fps;
        let contiguous = prev_frame_idx.is_some_and(|prev| frame_idx.saturating_sub(prev) <= 2);
        let novel: Vec<&OcrRegion> = if contiguous {
            regions
                .iter()
                .copied()
                .filter(|region| !matches_tracked(region, &prev_regions))
                .collect()
        } else {
            regions.clone()
        };
        prev_regions = regions.iter().map(|r| track_region(r)).collect();
        prev_frame_idx = Some(frame_idx);

        if novel.is_empty() {
            if let Some(last) = merged.last_mut() {
                if start - last.end <= max_gap {
                    last.end = end;
                }
            }
            continue;
        }
        let (text, avg_conf) = assemble_frame_text(&novel);
        let norm = normalize_text(&text);
        if norm.is_empty() {
            continue;
        }

        if let Some(last) = merged.last_mut() {
            if start - last.end <= max_gap && texts_similar(&last.norm, &norm) {
                last.end = end;
                if avg_conf > last.confidence
                    || ((avg_conf - last.confidence).abs() < 0.02
                        && text.chars().count() > last.text.chars().count())
                {
                    last.text = text;
                    last.norm = norm;
                    last.confidence = avg_conf;
                }
                continue;
            }
        }
        merged.push(MergedCue {
            start,
            end,
            text,
            norm,
            confidence: avg_conf,
        });
    }

    if merged.is_empty() {
        bail!("没有识别到有效画面字幕");
    }

    let segments: Vec<Segment> = merged
        .into_iter()
        .map(|cue| Segment {
            start: round_millis(cue.start),
            end: round_millis(cue.end),
            text: cue.text,
        })
        .collect();
    let text = segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    Ok(Transcript {
        source: source.into(),
        title: title.into(),
        text,
        language: language.into(),
        source_type: "ocr".into(),
        segments,
    })
}

pub fn format_srt(segments: &[Segment]) -> String {
    let mut out = String::new();
    for (idx, segment) in segments.iter().enumerate() {
        let _ = writeln!(out, "{}", idx + 1);
        let _ = writeln!(
            out,
            "{} --> {}",
            format_srt_timestamp(segment.start),
            format_srt_timestamp(segment.end)
        );
        let _ = writeln!(out, "{}", segment.text);
        out.push('\n');
    }
    out
}

struct MergedCue {
    start: f64,
    end: f64,
    text: String,
    norm: String,
    confidence: f32,
}

struct TrackedRegion {
    norm: String,
    cx: i32,
    cy: i32,
}

fn track_region(region: &OcrRegion) -> TrackedRegion {
    TrackedRegion {
        norm: normalize_text(&region.text),
        cx: region.bbox.x + (region.bbox.width as i32) / 2,
        cy: region.bbox.y + (region.bbox.height as i32) / 2,
    }
}

fn matches_tracked(region: &OcrRegion, previous: &[TrackedRegion]) -> bool {
    let current = track_region(region);
    previous.iter().any(|prev| {
        (current.cx - prev.cx).abs() <= REGION_REPEAT_DX
            && (current.cy - prev.cy).abs() <= REGION_REPEAT_DY
            && texts_similar(&current.norm, &prev.norm)
    })
}

fn find_static_overlays(
    indexed: &[(usize, &OcrFrameOutput)],
    total_frames: usize,
) -> HashSet<String> {
    if total_frames < STATIC_MIN_FRAMES {
        return HashSet::new();
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, frame) in indexed {
        let mut seen_in_frame = HashSet::new();
        for region in &frame.results {
            if region.confidence < MIN_CONFIDENCE {
                continue;
            }
            let norm = normalize_text(&region.text);
            if norm.is_empty() {
                continue;
            }
            seen_in_frame.insert(norm);
        }
        for key in seen_in_frame {
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    let threshold = (total_frames as f64 * STATIC_FRAME_RATIO).ceil() as usize;
    let candidates: HashSet<String> = counts
        .iter()
        .filter(|(_, count)| **count >= threshold)
        .map(|(key, _)| key.clone())
        .collect();
    if candidates.is_empty() {
        return candidates;
    }
    // Keep static text if the entire video is a single static caption card with no other text.
    let has_dynamic_text = counts.keys().any(|key| !candidates.contains(key));
    if has_dynamic_text {
        candidates
    } else {
        HashSet::new()
    }
}

fn assemble_frame_text(regions: &[&OcrRegion]) -> (String, f32) {
    let mut ordered: Vec<&OcrRegion> = regions.to_vec();
    ordered.sort_by_key(|region| (region.bbox.y, region.bbox.x));

    let mut lines: Vec<Vec<&OcrRegion>> = Vec::new();
    for region in ordered {
        if let Some(last_line) = lines.last_mut() {
            let anchor = last_line[0];
            let max_height = anchor.bbox.height.max(region.bbox.height) as i32;
            if (region.bbox.y - anchor.bbox.y).abs() * 2 <= max_height.max(1) {
                last_line.push(region);
                continue;
            }
        }
        lines.push(vec![region]);
    }

    let mut parts = Vec::new();
    let mut conf_sum = 0.0_f32;
    let mut conf_count = 0_usize;
    for mut line in lines {
        line.sort_by_key(|region| region.bbox.x);
        for region in line {
            let trimmed = region.text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
                conf_sum += region.confidence;
                conf_count += 1;
            }
        }
    }
    let avg = if conf_count > 0 {
        conf_sum / conf_count as f32
    } else {
        0.0
    };
    (parts.join(" "), avg)
}

fn parse_frame_index(path: &str) -> Option<usize> {
    let stem = Path::new(path).file_stem()?.to_str()?;
    let digits = stem.rsplit('_').next()?;
    digits.parse::<usize>().ok().filter(|idx| *idx > 0)
}

fn normalize_text(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn texts_similar(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let min_len = a_chars.len().min(b_chars.len());
    let max_len = a_chars.len().max(b_chars.len());
    if (a.contains(b) || b.contains(a)) && (min_len as f64 / max_len as f64) >= 0.60 {
        return true;
    }
    let dist = levenshtein(&a_chars, &b_chars);
    1.0 - (dist as f64 / max_len as f64) >= MERGE_SIMILARITY
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, ch_a) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, ch_b) in b.iter().enumerate() {
            let cost = usize::from(ch_a != ch_b);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn round_millis(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

fn format_srt_timestamp(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_sec = total_ms / 1000;
    let sec = total_sec % 60;
    let min = (total_sec / 60) % 60;
    let hour = total_sec / 3600;
    format!("{hour:02}:{min:02}:{sec:02},{ms:03}")
}
