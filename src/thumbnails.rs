//! Asynchronous thumbnail and preview generation with a rebuildable cache.
//!
//! Thumbnails are keyed by file identity (path, size, modification time) and
//! rendered at one of a few fixed pixel buckets, so changing the icon size
//! reuses the next larger bucket instead of re-decoding the whole folder.
//!
//! Rendering decodes at the target size (gdk-pixbuf asks the JPEG/PNG loader
//! for a scaled decode) instead of decoding the full image and shrinking it
//! afterwards. Textures are built on the worker threads and handed to the UI
//! thread ready to paint, and the queue is generation-tagged so leaving a
//! folder drops the work it had queued.

use crate::fs::Entry;
use gtk4::gdk;
use gtk4::prelude::{TextureExt as _};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Debug)]
pub enum Preview {
    Image { texture: gtk4::gdk::Texture },
    Text(String),
    None,
}

/// Fixed thumbnail sizes. A request is served by the smallest bucket that is at
/// least as large as the requested pixel size, so zooming inside a bucket costs
/// nothing and zooming past it decodes once at the next bucket.
pub const BUCKETS: [u32; 4] = [128, 256, 512, 1024];

/// Cache budget. Thumbnails are small, but a folder tree can contain hundreds
/// of thousands of images; evicting least-recently-used files keeps the cache
/// from growing without bound.
const CACHE_BUDGET: u64 = 512 * 1024 * 1024;
const CACHE_BUDGET_TARGET: u64 = CACHE_BUDGET * 9 / 10;

pub fn bucket_for(pixels: u32) -> u32 {
    BUCKETS
        .iter()
        .copied()
        .find(|bucket| *bucket >= pixels)
        .unwrap_or(*BUCKETS.last().unwrap())
}

/// Bumped when the renderers change shape, so cached successes and failure
/// markers written by an older build are not reused. Without this, a fixed
/// renderer would stay hidden behind a six-hour-old `.fail` marker.
const RENDER_VERSION: &str = "2";

fn cache_key(entry: &Entry, bucket: u32) -> String {
    let mtime = entry
        .modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    crate::util::hash_key(&[
        &entry.path.to_string_lossy(),
        &entry.size.to_string(),
        &mtime.to_string(),
        &bucket.to_string(),
        RENDER_VERSION,
    ])
}

fn final_path(key: &str, opaque: bool) -> PathBuf {
    crate::paths::thumbnails_dir().join(format!(
        "{key}.{}",
        if opaque { "jpg" } else { "png" }
    ))
}

fn part_path(key: &str) -> PathBuf {
    crate::paths::thumbnails_dir().join(format!("{key}.part"))
}

fn fail_path(key: &str) -> PathBuf {
    crate::paths::thumbnails_dir().join(format!("{key}.fail"))
}

/// A cached result, whichever encoding it landed in.
fn existing(key: &str) -> Option<PathBuf> {
    for candidate in [final_path(key, true), final_path(key, false)] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// True when this file already failed recently. A marker expires so installing
/// a missing decoder (librsvg, ffmpeg, poppler) starts working without a manual
/// cache reset.
fn recently_failed(key: &str) -> bool {
    let marker = fail_path(key);
    let Ok(meta) = std::fs::metadata(&marker) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return true;
    };
    match modified.elapsed() {
        Ok(age) => age < std::time::Duration::from_secs(6 * 60 * 60),
        Err(_) => true,
    }
}

fn mark_failed(key: &str) {
    let _ = std::fs::write(fail_path(key), b"");
}

// ---------------------------------------------------------------------
// Cache bookkeeping
// ---------------------------------------------------------------------

static CACHE_TOTAL: Mutex<u64> = Mutex::new(0);
static CACHE_SCANNED: AtomicBool = AtomicBool::new(false);

fn cache_add(bytes: u64) {
    let mut total = CACHE_TOTAL.lock().unwrap();
    if !CACHE_SCANNED.swap(true, Ordering::Relaxed) {
        *total = directory_usage();
    }
    *total = total.saturating_add(bytes);
    if *total > CACHE_BUDGET {
        evict(&mut total);
    }
}

fn directory_usage() -> u64 {
    let Ok(rd) = std::fs::read_dir(crate::paths::thumbnails_dir()) else {
        return 0;
    };
    rd.flatten()
        .filter_map(|item| item.metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

/// Drop the oldest cache files until the cache is comfortably under budget.
/// Thumbnails are regenerable, so a stale cache is never worth keeping at the
/// expense of disk space.
fn evict(total: &mut u64) {
    let dir = crate::paths::thumbnails_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|item| {
            let meta = item.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().ok()?;
            // Never evict a file another worker just produced; its texture is
            // about to be read.
            if modified.elapsed().map(|age| age.as_secs() < 60).unwrap_or(true) {
                return None;
            }
            Some((modified, meta.len(), item.path()))
        })
        .collect();
    files.sort_by_key(|(modified, _, _)| *modified);
    for (_, len, path) in files {
        if *total <= CACHE_BUDGET_TARGET {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            *total = total.saturating_sub(len);
        }
    }
    // Files that are too new to evict leave the cache over budget; avoid
    // rescanning the whole directory on every subsequent write.
    if *total > CACHE_BUDGET_TARGET {
        *total = CACHE_BUDGET_TARGET;
    }
}

// ---------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------

/// Build a thumbnail, or return an existing cached one. Returns `None` when the
/// file type has no available thumbnail backend.
///
/// `desired` is the pixel size the UI needs; the result may be larger because
/// renders snap to `BUCKETS`.
pub fn thumbnail_for(entry: &Entry, desired: u32) -> Option<PathBuf> {
    if entry.is_dir || !entry.is_image() && !entry.is_video() && !entry.is_pdf() {
        return None;
    }
    let bucket = bucket_for(desired.max(32));
    let key = cache_key(entry, bucket);
    if let Some(path) = existing(&key) {
        return Some(path);
    }
    if recently_failed(&key) {
        return None;
    }
    let _ = std::fs::create_dir_all(crate::paths::thumbnails_dir());

    let started = std::time::Instant::now();
    let rendered = if entry.is_image() {
        render_image(entry, bucket, &key)
    } else if entry.is_pdf() {
        render_pdf(&entry.path, bucket, &key)
    } else {
        render_video(&entry.path, bucket, &key)
    };

    if std::env::var_os("DELVE_DEBUG_THUMBS").is_some() {
        eprintln!(
            "thumbnail {:?} bucket={bucket} {} in {:?}",
            entry.name,
            if rendered.is_some() { "ok" } else { "failed" },
            started.elapsed()
        );
    }

    match rendered {
        Some(path) => {
            if let Ok(meta) = std::fs::metadata(&path) {
                cache_add(meta.len());
            }
            let _ = std::fs::remove_file(fail_path(&key));
            Some(path)
        }
        None => {
            mark_failed(&key);
            None
        }
    }
}

/// True when this file type renders through gdk-pixbuf's scaled loader.
fn pixbuf_handles(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tiff" | "tif" | "ico" | "svg" | "avif"
    )
}

fn render_image(entry: &Entry, bucket: u32, key: &str) -> Option<PathBuf> {
    let ext = entry.ext();
    if !pixbuf_handles(&ext) {
        return None;
    }
    // gdk-pixbuf decodes JPEG at the requested size (libjpeg scaled decoding)
    // instead of allocating the full-resolution bitmap; it also applies EXIF
    // orientation, which the `image` crate does not.
    let scaled = gdk_pixbuf::Pixbuf::from_file_at_scale(
        &entry.path,
        bucket as i32,
        bucket as i32,
        true,
    );
    let pixbuf = match scaled {
        Ok(pixbuf) => gdk_pixbuf::Pixbuf::apply_embedded_orientation(&pixbuf).unwrap_or(pixbuf),
        Err(_) if ext == "svg" => {
            // SVG only loads without librsvg's gdk-pixbuf loader; fall back to
            // the CLI so a stock system still gets vector previews.
            return render_svg(&entry.path, bucket, key);
        }
        Err(_) => return None,
    };

    if pixbuf.width() == 0 || pixbuf.height() == 0 {
        return None;
    }

    let opaque = !pixbuf.has_alpha();
    let out = final_path(key, opaque);
    let part = part_path(key);
    if !encode_pixbuf(&pixbuf, opaque, &part) {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    std::fs::rename(&part, &out).ok()?;
    Some(out)
}

/// Copy a pixbuf into tightly packed RGBA, then encode small thumbnails with
/// the cheapest format that keeps them looking right: JPEG for opaque photos,
/// PNG when transparency has to survive.
fn encode_pixbuf(pixbuf: &gdk_pixbuf::Pixbuf, opaque: bool, out: &Path) -> bool {
    use image::{ImageEncoder, ExtendedColorType};

    let width = pixbuf.width() as usize;
    let height = pixbuf.height() as usize;
    if width == 0 || height == 0 {
        return false;
    }
    let channels = pixbuf.n_channels() as usize;
    let stride = pixbuf.rowstride() as usize;
    let bytes = pixbuf.read_pixel_bytes();
    let src = bytes.as_ref();
    if channels == 0 || src.len() < stride.saturating_mul(height) {
        return false;
    }

    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        let row = &src[y * stride..y * stride + width * channels];
        for x in 0..width {
            let pixel = &row[x * channels..x * channels + channels];
            let at = (y * width + x) * 4;
            rgba[at] = pixel[0];
            rgba[at + 1] = *pixel.get(1).unwrap_or(&pixel[0]);
            rgba[at + 2] = *pixel.get(2).unwrap_or(&pixel[0]);
            rgba[at + 3] = if channels == 4 { pixel[3] } else { 255 };
        }
    }

    let Ok(file) = std::fs::File::create(out) else {
        return false;
    };
    let mut writer = std::io::BufWriter::new(file);
    let encoded = if opaque {
        let rgb: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 82)
            .write_image(&rgb, width as u32, height as u32, ExtendedColorType::Rgb8)
    } else {
        image::codecs::png::PngEncoder::new_with_quality(
            &mut writer,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(
            &rgba,
            width as u32,
            height as u32,
            ExtendedColorType::Rgba8,
        )
    };
    if encoded.is_err() {
        return false;
    }
    writer.flush().is_ok()
}

/// Rasterise a vector image with librsvg's CLI when gdk-pixbuf has no SVG
/// loader installed.
fn render_svg(input: &Path, bucket: u32, key: &str) -> Option<PathBuf> {
    let tool = which("rsvg-convert")?;
    let out = final_path(key, false);
    let part = part_path(key);
    let ok = Command::new(tool)
        .args(["-w", &bucket.to_string(), "-h", &bucket.to_string(), "-o"])
        .arg(&part)
        .arg(input)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok || !part.is_file() {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    std::fs::rename(&part, &out).ok()?;
    Some(out)
}

/// Render a video frame. `ffmpegthumbnailer` has its own CLI; plain `ffmpeg`
/// needs different flags, so each backend is invoked explicitly.
fn render_video(input: &Path, bucket: u32, key: &str) -> Option<PathBuf> {
    let out = final_path(key, false);
    // ffmpeg's image2 muxer needs a recognised image extension to pick an
    // encoder, so the temporary frame is written as a PNG and renamed.
    let tmp = crate::paths::thumbnails_dir().join(format!("{key}.frame.png"));
    let mut ok = false;
    if which("ffmpegthumbnailer").is_some() {
        ok = Command::new("ffmpegthumbnailer")
            .args(["-i"])
            .arg(input)
            .args(["-o"])
            .arg(&tmp)
            .args(["-s", &bucket.to_string(), "-t", "10%"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            && tmp.is_file();
    }
    if !ok {
        ok = false;
        if which("ffmpeg").is_some() {
            let scale = format!("scale={bucket}:-1");
            ok = Command::new("ffmpeg")
                .args(["-y", "-loglevel", "error", "-ss", "0.8", "-i"])
                .arg(input)
                .args(["-frames:v", "1", "-vf", &scale, "-f", "image2"])
                .arg(&tmp)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
                && tmp.is_file();
        }
    }
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

/// Render the first PDF page with whatever poppler/mutool renderer is around.
fn render_pdf(input: &Path, bucket: u32, key: &str) -> Option<PathBuf> {
    let out = final_path(key, false);
    let prefix = crate::paths::thumbnails_dir().join(format!("{key}.page"));
    if which("pdftoppm").is_some() {
        let ok = Command::new("pdftoppm")
            .args(["-png", "-f", "1", "-l", "1", "-singlefile", "-scale-to"])
            .arg(bucket.to_string())
            .arg(input)
            .arg(&prefix)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        // pdftoppm appends its own extension, so `prefix.page` becomes
        // `prefix.page.png`; `with_extension` would replace `.page` instead.
        let mut page = prefix.clone().into_os_string();
        page.push(".png");
        let page = PathBuf::from(page);
        if ok && page.is_file() {
            std::fs::rename(&page, &out).ok()?;
            return Some(out);
        }
        let _ = std::fs::remove_file(&page);
    }
    if which("mutool").is_some() {
        let ok = Command::new("mutool")
            .args(["draw", "-o"])
            .arg(&out)
            .args(["-w"])
            .arg(bucket.to_string())
            .arg(input)
            .arg("1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok && out.is_file() {
            return Some(out);
        }
    }
    None
}

// ---------------------------------------------------------------------
// Texture cache
// ---------------------------------------------------------------------

/// Live `GdkTexture` handles, bounded so a huge folder cannot keep thousands of
/// decoded bitmaps resident. The PNG/JPEG files on disk remain the real cache.
pub struct TextureCache {
    map: HashMap<(PathBuf, u32), gdk::Texture>,
    order: VecDeque<(PathBuf, u32)>,
    /// Byte budget rather than a count: a 1024px texture is sixteen times the
    /// memory of a 256px one, so a plain entry cap could still waste gigabytes.
    budget: usize,
    bytes: usize,
}

impl TextureCache {
    pub fn new(budget: usize) -> Self {
        TextureCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            budget,
            bytes: 0,
        }
    }

    pub fn get(&self, key: &(PathBuf, u32)) -> Option<gdk::Texture> {
        self.map.get(key).cloned()
    }

    pub fn insert(&mut self, key: (PathBuf, u32), texture: gdk::Texture) {
        if self.budget == 0 {
            return;
        }
        let cost = texture_size(&texture);
        if let Some(previous) = self.map.insert(key.clone(), texture) {
            self.bytes = self.bytes.saturating_sub(texture_size(&previous));
        } else {
            self.order.push_back(key);
        }
        self.bytes = self.bytes.saturating_add(cost);
        while self.bytes > self.budget {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(texture) = self.map.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(texture_size(&texture));
            }
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }

    /// Drop every texture decoded from a path inside `dir`.
    pub fn retain_outside(&mut self, dir: &Path) {
        let removed: Vec<(PathBuf, u32)> = self
            .map
            .keys()
            .filter(|(path, _)| path.parent() == Some(dir))
            .cloned()
            .collect();
        for key in removed {
            if let Some(texture) = self.map.remove(&key) {
                self.bytes = self.bytes.saturating_sub(texture_size(&texture));
            }
        }
        self.order
            .retain(|(path, _)| path.parent() != Some(dir));
    }
}

fn texture_size(texture: &gdk::Texture) -> usize {
    texture.width().max(1) as usize * texture.height().max(1) as usize * 4
}

// ---------------------------------------------------------------------
// Background queue
// ---------------------------------------------------------------------

/// One pending preview request.
struct ThumbJob {
    entry: Entry,
    bucket: u32,
    generation: u64,
}

struct QueueState {
    /// Items the user can currently see. Always drained before `later`.
    urgent: VecDeque<ThumbJob>,
    /// Items further down the folder, generated only when nothing visible is
    /// waiting.
    later: VecDeque<ThumbJob>,
    /// Requests already in the queue, so a repaint never duplicates work.
    waiting: HashSet<(PathBuf, u32)>,
    /// Bumped on navigation; queued work from an older folder is dropped
    /// instead of decoding for a view nobody is looking at.
    generation: u64,
}

/// A small pool of thumbnail workers sharing one two-level priority queue.
///
/// The previous implementation spawned one thread per folder sync, so a large
/// folder could queue hundreds of decodes that all raced the visible items;
/// nothing could be prioritised because every sync had its own thread.
pub struct ThumbQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

impl ThumbQueue {
    pub fn new() -> Arc<ThumbQueue> {
        Arc::new(ThumbQueue {
            state: Mutex::new(QueueState {
                urgent: VecDeque::new(),
                later: VecDeque::new(),
                waiting: HashSet::new(),
                generation: 0,
            }),
            ready: Condvar::new(),
        })
    }

    /// Cancel queued work from the folder that was open before this one.
    pub fn bump_generation(&self) {
        let mut state = self.state.lock().unwrap();
        state.generation += 1;
        let generation = state.generation;
        state.urgent.retain(|job| job.generation == generation);
        state.later.clear();
        let live: HashSet<(PathBuf, u32)> = state
            .urgent
            .iter()
            .map(|job| (job.entry.path.clone(), job.bucket))
            .collect();
        state.waiting = live;
    }

    /// Enqueue a job. Returns false when the path is already waiting.
    pub fn push(&self, entry: Entry, bucket: u32, urgent: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        let key = (entry.path.clone(), bucket);
        if !state.waiting.insert(key) {
            return false;
        }
        let job = ThumbJob {
            entry,
            bucket,
            generation: state.generation,
        };
        if urgent {
            state.urgent.push_back(job);
        } else {
            state.later.push_back(job);
        }
        drop(state);
        self.ready.notify_one();
        true
    }

    /// Clear a request's queued marker; call on the UI thread when it completes.
    pub fn finish(&self, path: &Path, bucket: u32) {
        self.state
            .lock()
            .unwrap()
            .waiting
            .remove(&(path.to_path_buf(), bucket));
    }

    /// Start the worker threads. Rendering happens off the main thread; results
    /// are published back through the dispatcher.
    pub fn spawn_workers(self: &Arc<ThumbQueue>) {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1).clamp(2, 4))
            .unwrap_or(3);
        for index in 0..workers {
            let queue = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name(format!("delve-thumbnails-{index}"))
                .spawn(move || {
                    // Decoding is CPU-bound: keep the UI thread and the rest of
                    // the desktop ahead of it.
                    unsafe {
                        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                    }
                    loop {
                        let job = {
                            let mut state = queue.state.lock().unwrap();
                            loop {
                                if let Some(job) = state.urgent.pop_front() {
                                    break job;
                                }
                                if let Some(job) = state.later.pop_front() {
                                    break job;
                                }
                                state = queue.ready.wait(state).unwrap();
                            }
                        };
                        {
                            let mut state = queue.state.lock().unwrap();
                            if job.generation != state.generation {
                                // The folder changed while this job was queued.
                                state
                                    .waiting
                                    .remove(&(job.entry.path.clone(), job.bucket));
                                continue;
                            }
                        }
                        let path = job.entry.path.clone();
                        let bucket = job.bucket;
                        let thumb = thumbnail_for(&job.entry, bucket);
                        let texture = thumb
                            .as_ref()
                            .and_then(|file| gdk::Texture::from_filename(file).ok());
                        crate::dispatch::post_simple(move |app| {
                            app.thumb_queue.finish(&path, bucket);
                            app.thumb_pending
                                .borrow_mut()
                                .remove(&(path.clone(), bucket));
                            app.thumbs
                                .borrow_mut()
                                .entry(path.clone())
                                .or_default()
                                .insert(bucket, thumb.clone());
                            if let Some(texture) = texture {
                                app.thumb_textures
                                    .borrow_mut()
                                    .insert((path.clone(), bucket), texture);
                                app.thumb_ready.borrow_mut().push_back((path, bucket));
                                app.schedule_thumb_refresh();
                            } else {
                                app.schedule_thumb_refresh();
                            }
                        });
                    }
                });
        }
    }
}

pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let p = PathBuf::from(program);
        return if p.is_file() { Some(p) } else { None };
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Load a preview for the inspector. Never executes or trusts file contents.
pub fn preview_for(entry: &Entry, settings: &crate::settings::Settings) -> Preview {
    if entry.is_dir || entry.broken_link {
        return Preview::None;
    }
    if entry.is_image() || entry.is_pdf() || entry.is_video() {
        if let Some(path) = thumbnail_for(entry, 1000) {
            if let Ok(texture) = gtk4::gdk::Texture::from_filename(&path) {
                return Preview::Image { texture };
            }
        }
    }
    if settings.text_preview && entry.is_text() {
        if let Some(text) = read_text_preview(&entry.path, 64 * 1024) {
            return Preview::Text(text);
        }
    }
    Preview::None
}

fn read_text_preview(path: &Path, limit: u64) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; limit as usize];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    // Only render valid UTF-8; binary content is never displayed.
    let text = String::from_utf8(buf).ok()?;
    if text.chars().any(|c| c == '\0') {
        return None;
    }
    let mut out = String::new();
    for (i, line) in text.lines().enumerate() {
        if i >= 160 {
            out.push_str("…\n");
            break;
        }
        let trimmed: String = line.chars().take(300).collect();
        out.push_str(&trimmed);
        out.push('\n');
    }
    Some(out)
}

/// Remove cached thumbnails. Returns the number of removed files.
pub fn clear_cache() -> usize {
    let dir = crate::paths::thumbnails_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else { return 0 };
    let mut removed = 0;
    for item in rd.flatten() {
        if std::fs::remove_file(item.path()).is_ok() {
            removed += 1;
        }
    }
    *CACHE_TOTAL.lock().unwrap() = 0;
    CACHE_SCANNED.store(true, Ordering::Relaxed);
    removed
}

pub fn cache_size() -> u64 {
    directory_usage()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_for(path: &Path) -> Entry {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        Entry::from_path(path.to_path_buf(), name)
    }

    #[test]
    fn renders_at_the_requested_bucket_and_reuses_it() {
        let root = std::env::temp_dir().join(format!("delve-thumbs-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        // Thumbnails live under the XDG cache directory, never in the source
        // tree, so the test points the cache at its temporary folder.
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));

        // Opaque source: thumbnails are encoded as JPEG and never upscale.
        let opaque = root.join("photo.jpg");
        image::RgbImage::from_fn(1400, 900, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 64])
        })
        .save(&opaque)
        .unwrap();
        let entry = entry_for(&opaque);
        let thumb = thumbnail_for(&entry, 200).expect("opaque thumbnail");
        assert_eq!(thumb.extension().unwrap(), "jpg");
        let (w, h) = image::image_dimensions(&thumb).unwrap();
        assert!(w <= 256 && h <= 256, "unexpected size {w}x{h}");
        // The same bucket is served from disk without re-rendering.
        assert_eq!(thumbnail_for(&entry, 200).unwrap(), thumb);
        // A larger request maps to the next bucket instead of a new pixel size.
        let large = thumbnail_for(&entry, 300).expect("large thumbnail");
        assert_ne!(large, thumb);
        assert_eq!(large.extension().unwrap(), "jpg");

        // PDFs render through pdftoppm, which appends its own `.png` suffix to
        // the output prefix; a regression here made every PDF preview fail.
        if which("pdftoppm").is_some() {
            let pdf = root.join("document.pdf");
            // A minimal one-page PDF with a red rectangle.
            let body = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 300]/Contents 4 0 R>>endobj\n\
4 0 obj<</Length 44>>stream\n\
1 0 0 RG 10 w 10 10 180 280 re S\n\
endstream\nendobj\n\
trailer<</Root 1 0 R>>\n%%EOF\n";
            std::fs::write(&pdf, body).unwrap();
            let thumb = thumbnail_for(&entry_for(&pdf), 200).expect("pdf thumbnail");
            assert_eq!(thumb.extension().unwrap(), "png");
            let (w, h) = image::image_dimensions(&thumb).unwrap();
            assert!(w > 0 && h > 0, "empty pdf thumbnail {w}x{h}");
        }

        // Transparency survives as PNG.
        let alpha = root.join("logo.png");
        let mut transparent = image::RgbaImage::new(300, 300);
        transparent.put_pixel(10, 10, image::Rgba([255, 0, 0, 0]));
        transparent.save(&alpha).unwrap();
        let alpha_entry = entry_for(&alpha);
        let alpha_thumb = thumbnail_for(&alpha_entry, 130).expect("alpha thumbnail");
        assert_eq!(alpha_thumb.extension().unwrap(), "png");

        std::fs::remove_dir_all(&root).ok();
    }
}
