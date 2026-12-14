use super::prelude::*;

use std::collections::VecDeque;
use std::path::Path;

#[derive(Debug)]
pub(crate) enum ImageFetchError {
    Missing,
    HttpStatus(reqwest::StatusCode),
    Request(&'static str),
    Io(std::io::Error),
}

impl fmt::Display for ImageFetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => formatter.write_str("image not found"),
            Self::HttpStatus(status) => write!(formatter, "HTTP status {status}"),
            Self::Request(message) => formatter.write_str(message),
            Self::Io(error) => write!(formatter, "io error: {error}"),
        }
    }
}

/// Covers decoded and resized on a worker thread. A texture decode blocks the
/// GTK frame, so this is the number a scroll has to keep down: the decode moved
/// off the main thread, and this counts the ones that really happened.
static ARTWORK_DECODE_COUNT: AtomicU64 = AtomicU64::new(0);
static ARTWORK_DECODE_NANOS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn artwork_decode_count() -> u64 {
    ARTWORK_DECODE_COUNT.load(AtomicOrdering::Relaxed)
}

pub(crate) fn artwork_decode_millis() -> f64 {
    ARTWORK_DECODE_NANOS.load(AtomicOrdering::Relaxed) as f64 / 1_000_000.0
}

/// Cover requests served straight out of the warm texture cache.
static COVER_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
/// Covers currently held in the texture cache.
static COVER_CACHE_ENTRIES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn artwork_cache_hits() -> u64 {
    COVER_CACHE_HITS.load(AtomicOrdering::Relaxed)
}

pub(crate) fn artwork_cache_entries() -> u64 {
    COVER_CACHE_ENTRIES.load(AtomicOrdering::Relaxed)
}

/// Covers served from the on-disk cache instead of a fresh decode.
static COVER_DISK_HITS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn artwork_disk_hits() -> u64 {
    COVER_DISK_HITS.load(AtomicOrdering::Relaxed)
}

/// How large a decoded cover is allowed to be. A tile's artwork frame is 168px
/// and an artist tile 148px, so anything bigger is wasted memory and wasted
/// resize work.
const TILE_ART_PX: u32 = 256;
const SELECTED_COVER_PX: u32 = 512;
const FULL_ART_PX: u32 = 1024;

/// Where covers already decoded at a given size are kept between launches.
///
/// The in-memory texture cache makes a revisit free, but it dies with the
/// process, so every launch re-decoded the whole library's artwork from JPEGs
/// up to several thousand pixels wide to arrive at the same 256px images. Each
/// cover is written here at its target size the first time it is decoded, so a
/// later launch reads a small local PNG instead of decoding the original again.
/// This is only ever a shortcut: a missing or unreadable entry falls back to
/// the real decode.
fn cover_disk_cache_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let base = directories::ProjectDirs::from("dev", "fivves", config::APP_NAME)
            .map(|dirs| dirs.cache_dir().to_path_buf())
            .or_else(|| {
                std::env::var_os("XDG_CACHE_HOME")
                    .map(PathBuf::from)
                    .map(|cache| cache.join(config::APP_NAME))
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(".cache").join(config::APP_NAME))
            })?;
        let dir = base.join("covers");
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    })
    .clone()
}

/// FNV-1a 64-bit, so a cover URL maps to a stable file name across launches
/// without keeping the (possibly very long) path in the name.
fn cover_disk_id(url: &str, target_px: u32) -> String {
    const FNV_OFFSET: u64 = 14695981039346656037;
    const FNV_PRIME: u64 = 1099511628211;
    let hash = format!("{url}@{target_px}")
        .bytes()
        .fold(FNV_OFFSET, |acc, byte| {
            (acc ^ byte as u64).wrapping_mul(FNV_PRIME)
        });
    format!("{hash:x}")
}

fn cover_disk_path(url: &str, target_px: u32) -> Option<PathBuf> {
    let dir = cover_disk_cache_dir()?;
    Some(dir.join(format!("{}.png", cover_disk_id(url, target_px))))
}

/// A cover already decoded at this size on a previous launch, if the cache file
/// is still newer than the cover it came from.
fn read_disk_cover(url: &str, target_px: u32, source: &Path) -> Option<DecodedCover> {
    let cache_path = cover_disk_path(url, target_px)?;
    let cache_modified = std::fs::metadata(&cache_path).ok()?.modified().ok()?;
    let source_modified = std::fs::metadata(source).ok()?.modified().ok()?;
    if source_modified > cache_modified {
        // The cover file changed since it was cached.
        return None;
    }
    let bytes = std::fs::read(&cache_path).ok()?;
    let decoded = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let (width, height) = decoded.dimensions();
    COVER_DISK_HITS.fetch_add(1, AtomicOrdering::Relaxed);
    Some(DecodedCover {
        url: url.to_string(),
        target_px,
        pixels: decoded.into_raw(),
        width: width as i32,
        height: height as i32,
    })
}

/// Remember a decoded cover for the next launch. Failure is not worth a line in
/// the log at warn level: the cache is an optimisation, never a requirement.
fn write_disk_cover(decoded: &DecodedCover) {
    let Some(path) = cover_disk_path(&decoded.url, decoded.target_px) else {
        return;
    };
    let temporary = path.with_extension("png.tmp");
    let saved = image::save_buffer_with_format(
        &temporary,
        &decoded.pixels,
        decoded.width as u32,
        decoded.height as u32,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    );
    if saved.is_err() || std::fs::rename(&temporary, &path).is_err() {
        tracing::debug!("could not cache a decoded cover on disk");
    }
}

/// Rough ceiling on cached textures (256x256 RGBA is ~256 KB each, so the cap
/// is about 130 MB of textures at worst).
const TEXTURE_CACHE_LIMIT: usize = 520;

/// Decoded covers keyed by `url@size`.
///
/// Eviction is insertion order, so filling the cache drops the oldest cover
/// instead of every warm cover at once.
struct CoverCache<T> {
    entries: HashMap<String, T>,
    order: VecDeque<String>,
}

impl<T> Default for CoverCache<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Clone> CoverCache<T> {
    fn get(&self, key: &str) -> Option<T> {
        self.entries.get(key).cloned()
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn insert(&mut self, key: String, value: T) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) =
            self.entries.entry(key.clone())
        {
            entry.insert(value);
            return;
        }
        while self.entries.len() >= TEXTURE_CACHE_LIMIT {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }
}

thread_local! {
    /// Decoded covers, keyed by url and size. Reading this before starting a
    /// decode is what makes a revisit free; see `cached_cover`.
    static TEXTURE_CACHE: RefCell<CoverCache<gtk::gdk::Texture>> =
        RefCell::new(CoverCache::default());
}

fn cache_key(url: &str, target_px: u32) -> String {
    format!("{url}@{target_px}")
}

/// An already-decoded cover, or `None` when this url+size still has to be read
/// off disk and decoded.
///
/// Every cover request used to spawn a decode FIRST and only look in this cache
/// once the pixels came back, so the cache could save the texture upload but
/// never the work: a revisit re-read and re-decoded every cover, then discovered
/// it already had all of them. Asking the cache first turns a warm revisit into
/// zero decodes, painted in the same frame the tile is bound.
fn cached_cover(url: &str, target_px: u32) -> Option<gtk::gdk::Texture> {
    let key = cache_key(url, target_px);
    let texture = TEXTURE_CACHE.with(|cache| cache.borrow().get(&key));
    if texture.is_some() {
        COVER_CACHE_HITS.fetch_add(1, AtomicOrdering::Relaxed);
    }
    texture
}

/// Paint a cached cover onto a widget and return `true`.
///
/// `pixel_size` is set when the caller's artwork sizing depends on it (the
/// artist tiles clamp to `ARTIST_ART_SIZE`); grid and queue art leave it alone.
/// `guard` drops the paint when the widget has been retargeted to another cover
/// since the request was made.
fn paint_cached_cover(
    url: &str,
    image: &gtk::Image,
    guard: Option<&Rc<RefCell<Option<String>>>>,
    pixel_size: Option<i32>,
) -> bool {
    if guard.is_some_and(|current_url| current_url.borrow().as_deref() != Some(url)) {
        return false;
    }
    let Some(texture) = cached_cover(url, TILE_ART_PX) else {
        return false;
    };
    image.remove_css_class("artist-placeholder");
    image.remove_css_class("artwork-loading");
    if let Some(pixel_size) = pixel_size {
        image.set_pixel_size(pixel_size);
    }
    image.set_paintable(Some(&texture));
    true
}

/// A cover decoded and downscaled on a worker thread.
///
/// Covers served by Jellyfin are far larger than a tile needs, and a full grid
/// asks for hundreds of them. Decoding each one to a texture on the UI thread
/// cost tens of milliseconds apiece, which is what made the Albums and Artists
/// pages stutter. The decode and the resize now happen off the main thread;
/// only the cheap texture upload stays on it.
pub(crate) struct DecodedCover {
    pub(crate) url: String,
    pub(crate) target_px: u32,
    pub(crate) pixels: Vec<u8>,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

fn decode_cover(url: &str, target_px: u32) -> Result<DecodedCover, ImageFetchError> {
    let path = fetch_cached_image_file(url)?;
    decode_cover_file(url, &path, target_px)
}

/// Decode one cover FILE at `target_px`, consulting the on-disk cache first.
///
/// Split from `decode_cover` so the decode, the downscale and the disk cache
/// can be exercised without a server.
fn decode_cover_file(
    url: &str,
    path: &Path,
    target_px: u32,
) -> Result<DecodedCover, ImageFetchError> {
    if let Some(decoded) = read_disk_cover(url, target_px, path) {
        return Ok(decoded);
    }
    let bytes = std::fs::read(path).map_err(ImageFetchError::Io)?;
    let started = Instant::now();
    let decoded = image::load_from_memory(&bytes)
        .map_err(|_| ImageFetchError::Request("could not decode the image"))?;
    let decoded = if decoded.width() > target_px || decoded.height() > target_px {
        decoded.thumbnail(target_px, target_px)
    } else {
        decoded
    };
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    ARTWORK_DECODE_COUNT.fetch_add(1, AtomicOrdering::Relaxed);
    ARTWORK_DECODE_NANOS.fetch_add(started.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
    let decoded = DecodedCover {
        url: url.to_string(),
        target_px,
        pixels: rgba.into_raw(),
        width: width as i32,
        height: height as i32,
    };
    write_disk_cover(&decoded);
    Ok(decoded)
}

/// Build (or reuse) the paintable for a decoded cover. Main thread only.
fn texture_for(decoded: &DecodedCover) -> gtk::gdk::Texture {
    let key = cache_key(&decoded.url, decoded.target_px);
    // Not counted as a hit: `cached_cover` already counted this request when it
    // missed, and a texture found here is a duplicate decode of the same cover.
    if let Some(texture) = TEXTURE_CACHE.with(|cache| cache.borrow().get(&key)) {
        return texture;
    }
    let bytes = gtk::glib::Bytes::from(&decoded.pixels);
    let texture: gtk::gdk::Texture = gtk::gdk::MemoryTexture::new(
        decoded.width,
        decoded.height,
        gtk::gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        (decoded.width * 4) as usize,
    )
    .upcast();
    TEXTURE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.insert(key, texture.clone());
        COVER_CACHE_ENTRIES.store(cache.len() as u64, AtomicOrdering::Relaxed);
    });
    texture
}

pub(crate) const COLLECTION_ARTWORK_INITIAL_DELAY_MS: u64 = 24;

pub(crate) const COLLECTION_ARTWORK_STAGGER_MS: u64 = 8;

pub(crate) const COLLECTION_ARTWORK_MAX_STAGGERED_ITEMS: usize = 160;

pub(crate) fn load_selected_cover_art(state: &Rc<RefCell<UiState>>) {
    let (url, cover) = {
        let ui = state.borrow();
        let url = current_display_track(&ui).and_then(|track| track.thumbnail_artwork_url.clone());
        let cover = ui.cover_art.clone();
        (url, cover)
    };

    let Some(url) = url else {
        if let Some(cover) = cover.as_ref() {
            cover.set_paintable(Option::<&gtk::gdk::Paintable>::None);
        }
        return;
    };
    let Some(cover) = cover else {
        return;
    };

    // Already decoded at this size: paint it now, no worker thread involved.
    if let Some(texture) = cached_cover(&url, SELECTED_COVER_PX) {
        let mut ui = state.borrow_mut();
        let still_displayed = current_display_track(&ui)
            .and_then(|track| track.thumbnail_artwork_url.as_deref())
            == Some(url.as_str());
        if still_displayed {
            sync_external_playback_metadata(&mut ui);
            cover.set_paintable(Some(&texture));
        }
        return;
    }

    let (sender, receiver) = mpsc::channel();
    let request_url = url.clone();
    std::thread::spawn(move || {
        let result = decode_cover(&request_url, SELECTED_COVER_PX);
        let _ = sender.send(result);
    });

    let state = state.clone();
    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        match receiver.try_recv() {
            Ok(Ok(decoded)) => {
                let displayed_url = {
                    let ui = state.borrow();
                    current_display_track(&ui)
                        .and_then(|track| track.thumbnail_artwork_url.as_deref())
                        .map(str::to_string)
                };

                if displayed_url.as_deref() == Some(decoded.url.as_str()) {
                    let mut ui = state.borrow_mut();
                    sync_external_playback_metadata(&mut ui);
                    let texture = texture_for(&decoded);
                    cover.set_paintable(Some(&texture));
                }
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "failed to fetch album artwork");
                gtk::glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => gtk::glib::ControlFlow::Break,
        }
    });
}

pub(crate) fn show_full_size_artwork(state: &Rc<RefCell<UiState>>) {
    let (title, full_url, paintable) = {
        let ui = state.borrow();
        let track = current_display_track(&ui);
        let title = track
            .map(|track| track.title.clone())
            .unwrap_or_else(|| config::APP_NAME.to_string());
        let full_url = track.and_then(|track| track.artwork_url.clone());
        let paintable = ui.cover_art.as_ref().and_then(gtk::Image::paintable);
        (title, full_url, paintable)
    };

    if paintable.is_none() && full_url.is_none() {
        return;
    }

    let picture = gtk::Picture::new();
    if let Some(paintable) = paintable.as_ref() {
        picture.set_paintable(Some(paintable));
    }
    picture.set_can_shrink(true);

    let window = gtk::Window::builder()
        .title(title)
        .decorated(false)
        .default_width(720)
        .default_height(720)
        .build();
    window.set_child(Some(&picture));
    window.present();

    if let Some(full_url) = full_url {
        load_full_size_artwork(full_url, picture);
    }
}

pub(crate) fn load_full_size_artwork(url: String, picture: gtk::Picture) {
    if let Some(texture) = cached_cover(&url, FULL_ART_PX) {
        picture.set_paintable(Some(&texture));
        return;
    }
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let result = decode_cover(&url, FULL_ART_PX);
        let _ = sender.send(result);
    });

    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        match receiver.try_recv() {
            Ok(Ok(decoded)) => {
                let texture = texture_for(&decoded);
                picture.set_paintable(Some(&texture));
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "failed to fetch full-size artwork");
                gtk::glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => gtk::glib::ControlFlow::Break,
        }
    });
}

pub(crate) fn image_http_client() -> Result<&'static reqwest::blocking::Client, ImageFetchError> {
    // Artwork loads happen in bursts (one per visible tile); share one client
    // so connections are pooled instead of paying TLS setup per image.
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .ok()
        })
        .as_ref()
        .ok_or(ImageFetchError::Request("request client failed"))
}

/// The local PNG to publish over MPRIS for a cover, if one is on disk. The
/// sidebar cover is decoded off-thread at `SELECTED_COVER_PX` from the
/// thumbnail URL and cached as a PNG, so it is there by the time metadata is
/// re-synced. Nothing is decoded or downloaded here: the metadata sync runs
/// on the GTK main loop, and publishing a path that does not exist yet is
/// worse than publishing nothing, because a consumer that fails to open it
/// tends to stop retrying that URL. Falls back to whichever of the track's
/// two URLs (full-size, thumbnail) has a cached PNG.
pub(crate) fn mpris_cover_url(thumbnail: &Option<String>, full: &Option<String>) -> Option<String> {
    for url in [thumbnail.as_deref(), full.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(path) = cover_disk_path(url, SELECTED_COVER_PX)
            && path.is_file()
        {
            return url::Url::from_file_path(&path).ok().map(|u| u.to_string());
        }
    }
    None
}

pub(crate) fn fetch_image_file(url: &str) -> Result<PathBuf, ImageFetchError> {
    let response = image_http_client()?
        .get(url)
        .send()
        .map_err(|_| ImageFetchError::Request("request failed"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(ImageFetchError::Missing);
    }
    if !status.is_success() {
        return Err(ImageFetchError::HttpStatus(status));
    }

    let bytes = response
        .bytes()
        .map_err(|_| ImageFetchError::Request("failed to read response body"))?;

    let path = artwork_cache_path(url);
    std::fs::write(&path, bytes).map_err(ImageFetchError::Io)?;
    Ok(path)
}

pub(crate) fn fetch_cached_image_file(url: &str) -> Result<PathBuf, ImageFetchError> {
    let path = artwork_cache_path(url);
    if path.exists() {
        Ok(path)
    } else {
        fetch_image_file(url)
    }
}

pub(crate) fn load_queue_art(
    url: Option<String>,
    image: gtk::Image,
    current_url: Rc<RefCell<Option<String>>>,
) {
    let Some(url) = url else {
        return;
    };

    if paint_cached_cover(&url, &image, Some(&current_url), None) {
        return;
    }

    let (sender, receiver) = mpsc::channel();
    let request_url = url.clone();
    std::thread::spawn(move || {
        let result = decode_cover(&request_url, TILE_ART_PX);
        let _ = sender.send(result);
    });

    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        match receiver.try_recv() {
            Ok(Ok(decoded)) => {
                if current_url.borrow().as_deref() != Some(url.as_str()) {
                    return gtk::glib::ControlFlow::Break;
                }
                let texture = texture_for(&decoded);
                image.set_paintable(Some(&texture));
                image.remove_css_class("artwork-loading");
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "failed to fetch queue artwork");
                image.remove_css_class("artwork-loading");
                gtk::glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => gtk::glib::ControlFlow::Break,
        }
    });
}

pub(crate) fn load_collection_queue_art(
    url: Option<String>,
    image: gtk::Image,
    current_url: Rc<RefCell<Option<String>>>,
    tile_index: usize,
) {
    // A warm cover paints now. The stagger below exists to spread the cost of
    // reading and decoding covers; a cache hit costs nothing, so making it wait
    // for its slot is what left visible gaps in a grid that should have been
    // complete on the first frame.
    if let Some(url) = url.as_ref()
        && paint_cached_cover(url, &image, Some(&current_url), None)
    {
        return;
    }
    gtk::glib::timeout_add_local_once(collection_artwork_delay(tile_index), move || {
        load_queue_art(url, image, current_url);
    });
}

pub(crate) fn load_collection_picture_art(url: String, image: gtk::Image, tile_index: usize) {
    if paint_cached_cover(&url, &image, None, Some(ARTIST_ART_SIZE)) {
        return;
    }
    gtk::glib::timeout_add_local_once(collection_artwork_delay(tile_index), move || {
        load_picture_art(url, image);
    });
}

pub(crate) fn collection_artwork_delay(tile_index: usize) -> Duration {
    let stagger_index = tile_index.min(COLLECTION_ARTWORK_MAX_STAGGERED_ITEMS) as u64;
    Duration::from_millis(
        COLLECTION_ARTWORK_INITIAL_DELAY_MS + (stagger_index * COLLECTION_ARTWORK_STAGGER_MS),
    )
}

pub(crate) fn load_picture_art(url: String, image: gtk::Image) {
    if paint_cached_cover(&url, &image, None, Some(ARTIST_ART_SIZE)) {
        return;
    }

    let (sender, receiver) = mpsc::channel();
    let request_url = url.clone();
    std::thread::spawn(move || {
        let result = decode_cover(&request_url, TILE_ART_PX);
        let _ = sender.send(result);
    });

    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        match receiver.try_recv() {
            Ok(Ok(decoded)) => {
                let texture = texture_for(&decoded);
                image.remove_css_class("artist-placeholder");
                image.remove_css_class("artwork-loading");
                image.set_pixel_size(ARTIST_ART_SIZE);
                image.set_paintable(Some(&texture));
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(ImageFetchError::Missing)) => {
                tracing::debug!("artist artwork is unavailable");
                image.remove_css_class("artwork-loading");
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "failed to fetch artist artwork");
                image.remove_css_class("artwork-loading");
                gtk::glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => gtk::glib::ControlFlow::Break,
        }
    });
}

#[cfg(test)]
mod cover_cache_tests {
    use super::{CoverCache, TEXTURE_CACHE_LIMIT, cache_key};

    /// The bug this file was fixed for: a warm cover must be answerable without
    /// decoding it again, i.e. the second request for one url+size is a hit.
    #[test]
    fn a_second_request_for_the_same_url_and_size_is_a_hit() {
        let mut cache: CoverCache<u32> = CoverCache::default();
        let key = cache_key("server/Items/abc/Images/Primary?maxHeight=256", 256);
        assert_eq!(cache.get(&key), None, "a cold cache must ask for a decode");
        cache.insert(key.clone(), 7);
        assert_eq!(
            cache.get(&key),
            Some(7),
            "a warm cache must answer without decoding"
        );
    }

    #[test]
    fn the_same_cover_at_different_sizes_is_two_entries() {
        let url = "server/Items/abc/Images/Primary";
        assert_ne!(cache_key(url, 256), cache_key(url, 512));
        let mut cache: CoverCache<u32> = CoverCache::default();
        cache.insert(cache_key(url, 256), 1);
        cache.insert(cache_key(url, 512), 2);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&cache_key(url, 256)), Some(1));
        assert_eq!(cache.get(&cache_key(url, 512)), Some(2));
    }

    #[test]
    fn the_key_is_the_cover_url_itself_so_it_survives_a_revisit() {
        let url = "https://jellyfin.example/Items/abc/Images/Primary?tag=deadbeef";
        assert_eq!(cache_key(url, 256), cache_key(url, 256));
        assert!(cache_key(url, 256).starts_with(url));
        assert!(cache_key(url, 256).ends_with("@256"));
    }

    #[test]
    fn filling_the_cache_drops_the_oldest_cover_instead_of_clearing_it() {
        let mut cache: CoverCache<u32> = CoverCache::default();
        for index in 0..TEXTURE_CACHE_LIMIT {
            cache.insert(cache_key(&format!("cover{index}"), 256), index as u32);
        }
        assert_eq!(cache.len(), TEXTURE_CACHE_LIMIT);

        cache.insert(cache_key("cover-new", 256), 99);

        assert_eq!(cache.len(), TEXTURE_CACHE_LIMIT, "the cache stays bounded");
        assert_eq!(cache.get(&cache_key("cover0", 256)), None, "oldest evicted");
        assert_eq!(cache.get(&cache_key("cover1", 256)), Some(1), "rest kept");
        assert_eq!(cache.get(&cache_key("cover-new", 256)), Some(99));
    }

    #[test]
    fn reinserting_the_same_key_keeps_one_entry() {
        let mut cache: CoverCache<u32> = CoverCache::default();
        cache.insert(cache_key("cover", 256), 1);
        cache.insert(cache_key("cover", 256), 2);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(&cache_key("cover", 256)), Some(2));
    }
}

#[cfg(test)]
mod cover_decode_tests {
    use super::{DecodedCover, TILE_ART_PX, decode_cover_file, read_disk_cover, write_disk_cover};
    use std::path::PathBuf;
    use std::time::Duration;

    fn scratch_cover(name: &str) -> (PathBuf, PathBuf) {
        let directory = std::env::temp_dir().join(format!("gtunes-cover-decode-{name}"));
        std::fs::create_dir_all(&directory).expect("scratch dir");
        let path = directory.join("cover.png");
        let mut image = image::RgbaImage::new(1200, 1200);
        for pixel in image.pixels_mut() {
            *pixel = image::Rgba([190, 30, 30, 255]);
        }
        image.save(&path).expect("write test cover");
        (directory, path)
    }

    #[test]
    fn decodes_and_downscales_a_cover() {
        let (directory, path) = scratch_cover("downscale");
        let url = format!("test://{}", path.display());

        let decoded = decode_cover_file(&url, &path, TILE_ART_PX).expect("decode");

        assert!(decoded.width > 0 && decoded.height > 0);
        assert!(
            decoded.width <= TILE_ART_PX as i32 && decoded.height <= TILE_ART_PX as i32,
            "expected a downscaled cover, got {}x{}",
            decoded.width,
            decoded.height
        );
        // RGBA, four bytes per pixel, matching what the memory texture expects.
        assert_eq!(
            decoded.pixels.len(),
            (decoded.width * decoded.height * 4) as usize
        );

        // The decode was remembered at this size, so the next launch reads it
        // back instead of decoding 1200px again.
        let cached = read_disk_cover(&url, TILE_ART_PX, &path).expect("disk cache hit");
        assert_eq!(cached.width, decoded.width);
        assert_eq!(cached.height, decoded.height);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_cached_cover_older_than_its_source_is_stale() {
        let (directory, path) = scratch_cover("stale");
        let url = format!("test://{}", path.display());
        let decoded = decode_cover_file(&url, &path, TILE_ART_PX).expect("decode");
        write_disk_cover(&decoded);

        // Touch the source so it is newer than the cached copy.
        let newer = std::time::SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(newer))
            .expect("touch cover");

        assert!(
            read_disk_cover(&url, TILE_ART_PX, &path).is_none(),
            "a changed cover must be decoded again"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn missing_cover_file_is_an_error_not_a_panic() {
        let url = "test://nonexistent";
        let path = std::path::Path::new("/nonexistent/gtunes/cover-that-is-not-there.jpg");
        assert!(decode_cover_file(url, path, TILE_ART_PX).is_err());
    }

    #[test]
    fn a_decoded_cover_keeps_the_url_and_size_it_was_asked_for() {
        let (directory, path) = scratch_cover("identity");
        let url = format!("test://{}", path.display());
        let decoded: DecodedCover = decode_cover_file(&url, &path, TILE_ART_PX).expect("decode");
        assert_eq!(decoded.url, url);
        assert_eq!(decoded.target_px, TILE_ART_PX);
        std::fs::remove_dir_all(&directory).ok();
    }
}

#[cfg(test)]
mod mpris_cover_tests {
    use super::{SELECTED_COVER_PX, cover_disk_path, mpris_cover_url};
    use crate::ui::models::UiTrack;

    fn track_with_art() -> UiTrack {
        UiTrack {
            item_id: Some("track-1".to_string()),
            date_last_saved: None,
            album_id: Some("album-1".to_string()),
            media_source_id: Some("track-1".to_string()),
            stream_url: None,
            fallback_stream_url: None,
            stream_http_headers: Vec::new(),
            artwork_url: Some(
                "https://jellyfin.example/Items/album-1/Images/Primary?api_key=test"
                    .to_string(),
            ),
            thumbnail_artwork_url: Some(
                "https://jellyfin.example/Items/album-1/Images/Primary?maxWidth=220&maxHeight=220&quality=80&api_key=test"
                    .to_string(),
            ),
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            album_artist: None,
            artist_images: Vec::new(),
            album: "Album".to_string(),
            disc_number: None,
            track_number: None,
            album_position: None,
            duration: "3:00".to_string(),
            quality: String::new(),
        }
    }

    #[test]
    fn a_track_with_no_cached_png_publishes_nothing() {
        // The exact bug: the old code published a temp path that had never
        // been written. No PNG on disk must mean no artUrl, not a dead path.
        let track = track_with_art();
        assert!(mpris_cover_url(&track.thumbnail_artwork_url, &track.artwork_url).is_none());
    }

    #[test]
    fn a_cached_png_is_published_as_a_file_url() {
        let track = track_with_art();
        let url = track.thumbnail_artwork_url.as_deref().expect("thumb url");
        let path = cover_disk_path(url, SELECTED_COVER_PX).expect("cache path");
        std::fs::create_dir_all(path.parent().expect("cache dir")).expect("create cache dir");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").expect("write png");
        let published = mpris_cover_url(&track.thumbnail_artwork_url, &track.artwork_url)
            .expect("published url");
        assert!(published.starts_with("file://"), "got {published}");
        assert!(published.ends_with(".png"), "got {published}");
        std::fs::remove_file(&path).ok();
    }
}
