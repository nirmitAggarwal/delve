//! Rich preview preparation.
//!
//! The inspector asks this module for a `Prepared` value on a worker thread.
//! Everything that can block — shelling out to ffmpeg/ffprobe/fc-scan, decoding
//! an image, reading a text file — happens here so the GTK main thread only
//! uploads ready textures and starts a timer.
//!
//! There are deliberately no new dependency crates: media inspection uses the
//! same optional command-line tools the thumbnailer already relies on, and every
//! backend degrades to a helpful message instead of failing the preview.

use crate::fs::Entry;
use gdk_pixbuf::prelude::PixbufAnimationExt;
use gtk4::gdk;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What kind of preview a file gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    /// A still bitmap (PNG, JPEG, SVG, …).
    Image,
    /// A GIF/APNG/animated WebP that can be played in the panel.
    Animated,
    /// A film: sampled frames play as a short clip.
    Video,
    /// A sound file: waveform plus duration.
    Audio,
    /// A font file: rendered specimen.
    Font,
    /// A PDF: first page.
    Pdf,
    /// Plain text: scrollable snippet.
    Text,
    /// No preview backend.
    None,
}

/// Map an extension to a preview backend. Kept pure so it is testable without
/// touching the filesystem.
pub fn classify(ext: &str) -> PreviewKind {
    match ext {
        "gif" | "apng" => PreviewKind::Animated,
        // PNG and WebP may be animated; the player checks and falls back to a
        // still frame when they are not.
        "png" | "webp" => PreviewKind::Animated,
        "jpg" | "jpeg" | "bmp" | "tiff" | "tif" | "avif" | "svg" | "ico" => PreviewKind::Image,
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "mpg" | "mpeg" | "ogv" | "ts"
        | "m2ts" | "wmv" | "flv" => PreviewKind::Video,
        "mp3" | "flac" | "ogg" | "oga" | "wav" | "m4a" | "opus" | "aac" | "wma" => {
            PreviewKind::Audio
        }
        "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2" | "pfb" | "pfa" => PreviewKind::Font,
        "pdf" => PreviewKind::Pdf,
        _ => PreviewKind::None,
    }
}

pub fn kind_for(entry: &Entry) -> PreviewKind {
    if entry.is_dir || entry.broken_link {
        return PreviewKind::None;
    }
    if entry.is_font() {
        return PreviewKind::Font;
    }
    let kind = classify(&entry.ext());
    if kind == PreviewKind::None && entry.is_text() {
        return PreviewKind::Text;
    }
    kind
}

/// True when the panel should replace the file icon with a preview stage.
pub fn is_previewable(entry: &Entry, text_preview: bool) -> bool {
    match kind_for(entry) {
        PreviewKind::None => false,
        PreviewKind::Text => text_preview,
        _ => true,
    }
}

/// Everything the inspector needs, already decoded where possible.
pub enum Prepared {
    /// A still image, a one-line description and the short badge shown over it.
    Still(Option<PathBuf>, String, &'static str),
    /// A file the UI plays with its own `PixbufAnimation` (GIF/APNG/WebP) plus
    /// a description used for the caption.
    Animated(PathBuf, String),
    /// Sampled video frames, already uploaded to textures, and the time each
    /// frame should stay on screen.
    Video {
        frames: Vec<gdk::Texture>,
        step: Duration,
        detail: String,
    },
    /// A waveform image plus duration/codec description.
    Waveform {
        texture: Option<gdk::Texture>,
        detail: String,
    },
    /// Family and style resolved from the font file. The UI renders the
    /// specimen itself with Pango so it is always crisp and theme-coloured.
    Font {
        family: String,
        style: String,
        detail: String,
    },
    /// A plain-text snippet.
    Text {
        text: String,
        detail: String,
    },
    /// A specific reason why no preview is possible, shown in the panel.
    Unavailable(String),
}

/// How long a generated video clip lasts.
const CLIP: Duration = Duration::from_secs(5);
const VIDEO_FRAMES: usize = 12;
const MAX_FRAME_WIDTH: u32 = 960;
const PREVIEW_FORMAT_VERSION: &str = "3";

/// Generated media previews are much larger than thumbnails, so they get their
/// own fixed disk budget and are evicted oldest-first once it is exceeded.
const PREVIEW_DISK_BUDGET: u64 = 512 * 1024 * 1024;
const PREVIEW_DISK_TARGET: u64 = PREVIEW_DISK_BUDGET * 9 / 10;
static CACHE_WRITES: AtomicU64 = AtomicU64::new(0);

fn preview_dir() -> PathBuf {
    crate::paths::previews_dir()
}

fn identity(entry: &Entry, label: &str, extra: &str) -> String {
    let mtime = entry
        .modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    crate::util::hash_key(&[
        &entry.path.to_string_lossy(),
        &entry.size.to_string(),
        &mtime.to_string(),
        label,
        extra,
        PREVIEW_FORMAT_VERSION,
    ])
}

/// Prepare a preview. Safe to call from a worker thread; performs blocking I/O.
pub fn prepare(entry: &Entry, accent: &str, text_preview: bool) -> Prepared {
    match kind_for(entry) {
        PreviewKind::None => Prepared::Unavailable("No preview for this file type".into()),
        PreviewKind::Animated => prepare_animated(entry),
        PreviewKind::Image => prepare_image(entry),
        PreviewKind::Pdf => prepare_pdf(entry),
        PreviewKind::Video => prepare_video(entry),
        PreviewKind::Audio => prepare_audio(entry, accent),
        PreviewKind::Font => prepare_font(entry),
        PreviewKind::Text => {
            if !text_preview {
                Prepared::Unavailable("Text previews are disabled in Settings".into())
            } else {
                prepare_text(entry)
            }
        }
    }
}

// ---------------------------------------------------------------------
// Still images and PDFs
// ---------------------------------------------------------------------

fn prepare_image(entry: &Entry) -> Prepared {
    match crate::thumbnails::thumbnail_for(entry, 1400) {
        Some(path) => {
            let (w, h) = image_dimensions(&path).unwrap_or((0, 0));
            Prepared::Still(Some(path), dimensions_detail(w, h, entry.size), "IMAGE")
        }
        None => Prepared::Unavailable("This image could not be decoded".into()),
    }
}

fn prepare_pdf(entry: &Entry) -> Prepared {
    let Some(path) = crate::thumbnails::thumbnail_for(entry, 1400) else {
        return Prepared::Unavailable(
            "PDF previews need poppler (pdftoppm) or mutool installed".into(),
        );
    };
    let mut detail = format!("First page · {}", crate::fs::human_size(entry.size));
    if let Some(pages) = pdf_pages(&entry.path) {
        detail = format!(
            "{pages} page{} · {}",
            if pages == 1 { "" } else { "s" },
            crate::fs::human_size(entry.size)
        );
    }
    Prepared::Still(Some(path), detail, "PDF")
}

fn prepare_animated(entry: &Entry) -> Prepared {
    // The animation itself is created on the UI thread because
    // `PixbufAnimation` is not `Send`; here we only extract its dimensions and
    // validate that gdk-pixbuf can open it.
    match gdk_pixbuf::PixbufAnimation::from_file(&entry.path) {
        Ok(animation) => {
            let detail = format!(
                "{} × {} · {}",
                animation.width(),
                animation.height(),
                crate::fs::human_size(entry.size)
            );
            if animation.is_static_image() {
                // PNG and WebP are usually still images. Use the cached
                // thumbnail instead of keeping a full-resolution pixbuf in
                // memory and decoding it again on the UI thread.
                return match crate::thumbnails::thumbnail_for(entry, 1400) {
                    Some(path) => Prepared::Still(Some(path), detail, "IMAGE"),
                    None => Prepared::Unavailable("This image could not be decoded".into()),
                };
            }
            Prepared::Animated(entry.path.clone(), detail)
        }
        Err(_) => {
            // A malformed animation may still have a usable static thumbnail.
            match crate::thumbnails::thumbnail_for(entry, 1400) {
                Some(path) => {
                    let (w, h) = image_dimensions(&path).unwrap_or((0, 0));
                    Prepared::Still(Some(path), dimensions_detail(w, h, entry.size), "IMAGE")
                }
                None => Prepared::Unavailable("This image could not be decoded".into()),
            }
        }
    }
}

fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

fn dimensions_detail(w: u32, h: u32, size: u64) -> String {
    if w == 0 || h == 0 {
        crate::fs::human_size(size)
    } else {
        format!("{w} × {h} · {}", crate::fs::human_size(size))
    }
}

fn pdf_pages(path: &Path) -> Option<u32> {
    if crate::thumbnails::which("pdfinfo").is_none() {
        return None;
    }
    let out = Command::new("pdfinfo")
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|n| n.trim().parse().ok())
}

// ---------------------------------------------------------------------
// Video
// ---------------------------------------------------------------------

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct VideoCache {
    detail: String,
    frames: Vec<String>,
}

fn prepare_video(entry: &Entry) -> Prepared {
    let key = identity(entry, "video", "");
    let dir = preview_dir().join("video").join(&key);
    if let Some(cache) = read_video_cache(&dir) {
        let frames = cache
            .frames
            .iter()
            .filter_map(|name| {
                let path = dir.join(name);
                gdk::Texture::from_filename(&path).ok()
            })
            .collect::<Vec<_>>();
        if !frames.is_empty() && frames.len() == cache.frames.len() {
            let step = CLIP / frames.len() as u32;
            return Prepared::Video {
                frames,
                step,
                detail: cache.detail,
            };
        }
    }

    // No usable cache: try to render a clip. When ffmpeg is missing or the
    // file cannot be probed, fall back to the single thumbnail the grid uses.
    let info = probe_media(&entry.path);
    let frames = match &info {
        Some(info) if info.duration > 0.0 => render_video_frames(entry, info, &dir),
        _ => Vec::new(),
    };
    if !frames.is_empty() {
        let detail = info
            .as_ref()
            .map(|i| i.describe(entry.size))
            .unwrap_or_else(|| crate::fs::human_size(entry.size));
        write_video_cache(
            &dir,
            &VideoCache {
                detail: detail.clone(),
                frames: frames
                    .iter()
                    .map(|p| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default()
                    })
                    .collect(),
            },
        );
        let textures = frames
            .iter()
            .filter_map(|path| gdk::Texture::from_filename(path).ok())
            .collect::<Vec<_>>();
        if !textures.is_empty() {
            let step = CLIP / textures.len() as u32;
            return Prepared::Video {
                frames: textures,
                step,
                detail,
            };
        }
    }

    match crate::thumbnails::thumbnail_for(entry, 1400) {
        Some(path) => Prepared::Still(
            Some(path),
            format!(
                "{} · thumbnail only (install ffmpeg for a clip)",
                crate::fs::human_size(entry.size)
            ),
            "VIDEO",
        ),
        None => Prepared::Unavailable(
            "Video preview needs ffmpeg installed to sample frames".into(),
        ),
    }
}

fn read_video_cache(dir: &Path) -> Option<VideoCache> {
    let text = std::fs::read_to_string(dir.join("meta.json")).ok()?;
    let cache: VideoCache = serde_json::from_str(&text).ok()?;
    if cache.frames.is_empty() {
        return None;
    }
    if cache.frames.iter().all(|name| dir.join(name).is_file()) {
        Some(cache)
    } else {
        None
    }
}

fn write_video_cache(dir: &Path, cache: &VideoCache) {
    let Ok(text) = serde_json::to_string(cache) else {
        return;
    };
    let tmp = dir.join("meta.json.part");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("meta.json"));
    }
    trim_preview_cache();
}

/// Bound the on-disk preview cache. Runs once per 32 new assets instead of on
/// every hit, so browsing a folder of videos does not walk the cache tree
/// repeatedly.
fn trim_preview_cache() {
    if CACHE_WRITES.fetch_add(1, Ordering::Relaxed) % 32 != 0 {
        return;
    }
    let root = preview_dir();
    let mut total = 0u64;
    let mut entries: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for sub in ["video", "audio"] {
        let Ok(rd) = std::fs::read_dir(root.join(sub)) else {
            continue;
        };
        for item in rd.flatten() {
            let Ok(meta) = item.metadata() else { continue };
            if meta.is_dir() {
                let (bytes, newest) = directory_usage(&item.path());
                total += bytes;
                entries.push((newest, bytes, item.path()));
            } else if meta.is_file() {
                total += meta.len();
                entries.push((
                    meta.modified().unwrap_or(UNIX_EPOCH),
                    meta.len(),
                    item.path(),
                ));
            }
        }
    }
    if total <= PREVIEW_DISK_BUDGET {
        return;
    }
    entries.sort_by_key(|(modified, _, _)| *modified);
    for (modified, bytes, path) in entries {
        if total <= PREVIEW_DISK_TARGET {
            break;
        }
        // Never evict a cache entry another preview worker just produced.
        if modified.elapsed().map(|age| age.as_secs() < 120).unwrap_or(true) {
            continue;
        }
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(&path).is_ok()
        } else {
            std::fs::remove_file(&path).is_ok()
        };
        if removed {
            total = total.saturating_sub(bytes);
        }
    }
}

fn directory_usage(dir: &Path) -> (u64, SystemTime) {
    let mut total = 0u64;
    let mut newest = UNIX_EPOCH;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, newest);
    };
    for item in rd.flatten() {
        let Ok(meta) = item.metadata() else { continue };
        total += meta.len();
        if let Ok(modified) = meta.modified() {
            newest = newest.max(modified);
        }
    }
    (total, newest)
}

fn render_video_frames(entry: &Entry, info: &MediaInfo, dir: &Path) -> Vec<PathBuf> {
    if crate::thumbnails::which("ffmpeg").is_none() || std::fs::create_dir_all(dir).is_err() {
        return Vec::new();
    }
    let width = info.width.clamp(160, MAX_FRAME_WIDTH);
    // Short clips get fewer frames so each frame still reads as a scene; long
    // films sample the whole timeline evenly.
    let count = (info.duration.max(0.1) * 2.0).ceil() as usize;
    let count = count.clamp(4, VIDEO_FRAMES);
    let scale = format!("scale={width}:-2");
    let mut frames = Vec::with_capacity(count);
    for index in 0..count {
        let t = info.duration * (index as f64 + 0.5) / count as f64;
        let out = dir.join(format!("frame{index:02}.jpg"));
        if out.is_file() && std::fs::metadata(&out).map(|m| m.len() > 0).unwrap_or(false) {
            frames.push(out);
            continue;
        }
        let tmp = dir.join(format!("frame{index:02}.part.jpg"));
        let ok = Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-nostdin", "-ss"])
            .arg(format!("{t:.3}"))
            .arg("-i")
            .arg(&entry.path)
            .args(["-an", "-frames:v", "1", "-vf", &scale, "-q:v", "3"])
            .arg(&tmp)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            && tmp.is_file();
        if ok && std::fs::rename(&tmp, &out).is_ok() {
            frames.push(out);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    frames
}

#[derive(Clone, Debug, Default)]
struct MediaInfo {
    duration: f64,
    width: u32,
    height: u32,
    codec: String,
    audio_codec: Option<String>,
    bitrate: Option<u64>,
    sample_rate: Option<u64>,
    channels: Option<u64>,
}

impl MediaInfo {
    fn describe(&self, size: u64) -> String {
        let mut parts = Vec::new();
        if self.width > 0 && self.height > 0 {
            parts.push(format!("{} × {}", self.width, self.height));
        }
        if self.duration > 0.0 {
            parts.push(format_duration(self.duration));
        }
        if !self.codec.is_empty() {
            parts.push(self.codec.to_uppercase());
        }
        if self.audio_codec.is_some() {
            parts.push("with audio".into());
        }
        parts.push(crate::fs::human_size(size));
        parts.join(" · ")
    }

    fn describe_audio(&self, size: u64) -> String {
        let mut parts = Vec::new();
        if self.duration > 0.0 {
            parts.push(format_duration(self.duration));
        }
        if !self.codec.is_empty() {
            parts.push(self.codec.to_uppercase());
        }
        if let Some(rate) = self.sample_rate {
            parts.push(format!("{:.1} kHz", rate as f64 / 1000.0));
        }
        if let Some(channels) = self.channels {
            parts.push(match channels {
                1 => "mono".into(),
                2 => "stereo".into(),
                n => format!("{n} channels"),
            });
        }
        if let Some(bits) = self.bitrate {
            parts.push(format!("{} kb/s", bits / 1000));
        }
        parts.push(crate::fs::human_size(size));
        parts.join(" · ")
    }
}

fn probe_media(path: &Path) -> Option<MediaInfo> {
    if crate::thumbnails::which("ffprobe").is_none() {
        return None;
    }
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let mut info = MediaInfo::default();
    if let Some(format) = value.get("format") {
        info.duration = format
            .get("duration")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        info.bitrate = format
            .get("bit_rate")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            // Some containers report megabytes per second instead of bits.
            .map(|bits: u64| if bits < 100_000 { bits * 1000 } else { bits });
    }
    if let Some(streams) = value.get("streams").and_then(|v| v.as_array()) {
        for stream in streams {
            let kind = stream
                .get("codec_type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match kind {
                "video" if info.width == 0 => {
                    info.width = stream
                        .get("width")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as u32;
                    info.height = stream
                        .get("height")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as u32;
                    info.codec = stream
                        .get("codec_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                }
                "audio" => {
                    info.audio_codec = Some(
                        stream
                            .get("codec_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("audio")
                            .to_string(),
                    );
                    if info.codec.is_empty() {
                        info.codec = info.audio_codec.clone().unwrap_or_default();
                    }
                    info.sample_rate = stream
                        .get("sample_rate")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse().ok());
                    info.channels = stream.get("channels").and_then(|v| v.as_u64());
                }
                _ => {}
            }
        }
    }
    Some(info)
}

pub fn format_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0:00".into();
    }
    let total = seconds.round() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// ---------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------

fn prepare_audio(entry: &Entry, accent: &str) -> Prepared {
    let info = probe_media(&entry.path);
    let detail = info
        .as_ref()
        .map(|i| i.describe_audio(entry.size))
        .unwrap_or_else(|| crate::fs::human_size(entry.size));
    let color = sanitize_color(accent);
    let key = identity(entry, "waveform", &color);
    let dir = preview_dir().join("audio");
    let out = dir.join(format!("{key}.png"));
    if !out.is_file() {
        if let Some(texture) = render_waveform(entry, &out, &color) {
            return Prepared::Waveform {
                texture: Some(texture),
                detail,
            };
        }
    } else if let Ok(texture) = gdk::Texture::from_filename(&out) {
        return Prepared::Waveform {
            texture: Some(texture),
            detail,
        };
    }
    Prepared::Waveform {
        texture: None,
        detail,
    }
}

fn sanitize_color(color: &str) -> String {
    let trimmed = color.trim();
    if trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        trimmed.to_ascii_lowercase()
    } else {
        "#14b8a6".into()
    }
}

fn render_waveform(entry: &Entry, out: &Path, color: &str) -> Option<gdk::Texture> {
    if crate::thumbnails::which("ffmpeg").is_none() {
        return None;
    }
    let dir = out.parent()?;
    std::fs::create_dir_all(dir).ok()?;
    let tmp = out.with_extension("part.png");
    let filter = format!(
        "aformat=channel_layouts=mono,showwavespic=s=1200x260:colors={color}:scale=sqrt:draw=full"
    );
    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-nostdin", "-i"])
        .arg(&entry.path)
        .args(["-filter_complex", &filter, "-frames:v", "1"])
        .arg(&tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        && tmp.is_file();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    std::fs::rename(&tmp, out).ok()?;
    trim_preview_cache();
    gdk::Texture::from_filename(out).ok()
}

// ---------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct FontInfo {
    family: String,
    style: String,
    format: String,
}

fn prepare_font(entry: &Entry) -> Prepared {
    register_font_file(&entry.path);
    let info = scan_font(&entry.path);
    let family = info
        .as_ref()
        .map(|i| i.family.clone())
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| {
            entry
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Font".into())
        });
    let style = info
        .as_ref()
        .map(|i| i.style.clone())
        .unwrap_or_default();
    let mut parts = Vec::new();
    if !style.is_empty() {
        parts.push(style.clone());
    }
    if let Some(format) = info.map(|i| i.format).filter(|f| !f.is_empty()) {
        parts.push(format);
    }
    parts.push(crate::fs::human_size(entry.size));
    Prepared::Font {
        family,
        style,
        detail: parts.join(" · "),
    }
}

/// Make a font file visible to Pango for this process. Fontconfig is a hard
/// dependency of GTK, so this needs no extra crate or install step.
fn register_font_file(path: &Path) {
    use std::collections::HashSet;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::{Mutex, Once};
    static INIT: Once = Once::new();
    static ADDED: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
    #[link(name = "fontconfig")]
    extern "C" {
        fn FcInit();
        fn FcConfigGetCurrent() -> *mut std::ffi::c_void;
        fn FcConfigAppFontAddFile(
            config: *mut std::ffi::c_void,
            file: *const std::ffi::c_uchar,
        ) -> i32;
    }
    INIT.call_once(|| unsafe { FcInit() });
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    {
        let mut added = match ADDED.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let set = added.get_or_insert_with(HashSet::new);
        if !set.insert(canonical) {
            return;
        }
    }
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    unsafe {
        let config = FcConfigGetCurrent();
        if !config.is_null() {
            FcConfigAppFontAddFile(config, c_path.as_ptr() as *const std::ffi::c_uchar);
        }
    }
}

/// Pango caches the fontconfig family list. After `register_font_file` adds a
/// font, tell the process font map to re-read fontconfig — otherwise the
/// family stays unknown and the specimen silently falls back to the default
/// UI font. Must run on the main thread, before the specimen is rendered.
pub fn refresh_font_map(widget: &gtk4::Widget) {
    use gtk4::prelude::*;
    let Some(font_map) = widget.pango_context().font_map() else {
        return;
    };
    // Only Pango's fontconfig backend (the one GTK uses on Linux) has this
    // hook; calling it on another backend would be undefined behaviour.
    if !font_map.type_().name().contains("Fc") {
        return;
    }
    #[link(name = "pangoft2-1.0")]
    extern "C" {
        fn pango_fc_font_map_config_changed(font_map: *mut std::ffi::c_void);
    }
    unsafe {
        pango_fc_font_map_config_changed(font_map.as_ptr() as *mut std::ffi::c_void);
    }
}

fn scan_font(path: &Path) -> Option<FontInfo> {
    let tool = crate::thumbnails::which("fc-scan")?;
    let out = Command::new(tool)
        .args(["--format", "%{family}\n%{style}\n%{format}\n"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let family = lines
        .next()
        .unwrap_or_default()
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    let style = lines
        .next()
        .unwrap_or_default()
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    let format = lines.next().unwrap_or_default().trim().to_string();
    Some(FontInfo {
        family,
        style,
        format,
    })
}

// ---------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------

fn prepare_text(entry: &Entry) -> Prepared {
    let Some(text) = read_text(&entry.path, 64 * 1024) else {
        return Prepared::Unavailable("This file is not readable UTF-8 text".into());
    };
    let lines = text.lines().count();
    let detail = format!(
        "{lines} line{} · {}",
        if lines == 1 { "" } else { "s" },
        crate::fs::human_size(entry.size)
    );
    Prepared::Text { text, detail }
}

fn read_text(path: &Path, limit: u64) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; limit as usize];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    let text = String::from_utf8(buf).ok()?;
    if text.contains('\0') {
        return None;
    }
    let mut out = String::new();
    for (i, line) in text.lines().enumerate() {
        if i >= 400 {
            out.push_str("…\n");
            break;
        }
        let trimmed: String = line.chars().take(400).collect();
        out.push_str(&trimmed);
        out.push('\n');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_media_by_extension() {
        assert_eq!(classify("gif"), PreviewKind::Animated);
        assert_eq!(classify("apng"), PreviewKind::Animated);
        assert_eq!(classify("png"), PreviewKind::Animated);
        assert_eq!(classify("jpg"), PreviewKind::Image);
        assert_eq!(classify("svg"), PreviewKind::Image);
        assert_eq!(classify("mkv"), PreviewKind::Video);
        assert_eq!(classify("mp3"), PreviewKind::Audio);
        assert_eq!(classify("ttf"), PreviewKind::Font);
        assert_eq!(classify("otf"), PreviewKind::Font);
        assert_eq!(classify("pdf"), PreviewKind::Pdf);
        assert_eq!(classify("rs"), PreviewKind::None);
    }

    #[test]
    fn formats_durations_like_a_player() {
        assert_eq!(format_duration(0.0), "0:00");
        assert_eq!(format_duration(9.4), "0:09");
        assert_eq!(format_duration(65.0), "1:05");
        assert_eq!(format_duration(3725.0), "1:02:05");
    }

    #[test]
    fn sanitises_accent_colours() {
        assert_eq!(sanitize_color("#14B8A6"), "#14b8a6");
        assert_eq!(sanitize_color("red"), "#14b8a6");
        assert_eq!(sanitize_color("#ff8352"), "#ff8352");
    }
}
