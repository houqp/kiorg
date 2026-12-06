use bytecheck::CheckBytes;
use rkyv::{Archive, Deserialize, Serialize, bytecheck};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub mod metadata {
    // Video Metadata
    pub const VID_DURATION: &str = "Duration";
    pub const VID_DIMENSIONS: &str = "Dimensions";
    pub const VID_DISPLAY_DIMENSIONS: &str = "Display Dimensions";
    pub const VID_FORMAT: &str = "Format";
    pub const VID_PIXEL_ASPECT_RATIO: &str = "Pixel Aspect Ratio";

    // Image Metadata
    pub const IMG_COLOR_TYPE: &str = "Color Type";
    pub const IMG_BIT_DEPTH: &str = "Bit Depth";
    pub const IMG_DIMENSIONS: &str = "Dimensions";
    pub const IMG_FILE_SIZE: &str = "File Size";
    pub const IMG_FORMAT: &str = "Format";

    // PDF Ebook Metadata
    pub const PDF_PAGE_COUNT: &str = "Page Count";
    pub const PDF_VERSION: &str = "PDF Version";
    pub const PDF_TITLE: &str = "Title";
    pub const PDF_AUTHOR: &str = "Author";
    pub const PDF_SUBJECT: &str = "Subject";
    pub const PDF_KEYWORDS: &str = "Keywords";
    pub const PDF_CREATOR: &str = "Creator";
    pub const PDF_PRODUCER: &str = "Producer";
    pub const PDF_TRAPPED: &str = "Trapped";
    pub const PDF_CREATION_DATE: &str = "CreationDate";
    pub const PDF_MOD_DATE: &str = "ModDate";

    // Mesh metadata (STL, 3MF, STEP)
    pub const MESH_FORMAT: &str = "Format";
    pub const MESH_TRIANGLES: &str = "Triangles";
    pub const MESH_VERTICES: &str = "Vertices";
    pub const MESH_BOUNDING_BOX: &str = "Bounding Box";
}

/// Type alias for the async preview content receiver
pub type PreviewReceiver = Arc<Mutex<Receiver<Result<PreviewContent, String>>>>;

/// Metadata for PDF documents
#[derive(Clone)]
pub struct PdfMeta {
    /// Unique identifier for this PDF file (based on file path)
    pub file_id: String,
    /// Document title
    pub title: String,
    /// Document metadata (key-value pairs)
    pub metadata: HashMap<String, String>,
    /// Cover image or first page
    pub cover: egui::widgets::ImageSource<'static>,
    /// Keep the texture handle alive to prevent GPU texture from being freed
    pub _texture_handle: Option<egui::TextureHandle>,
    /// Current page number (0-indexed)
    pub current_page: isize,
    /// Total number of pages in the PDF
    pub page_count: isize,
}

impl std::fmt::Debug for PdfMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PdfMeta")
            .field("file_id", &self.file_id)
            .field("title", &self.title)
            .field("metadata", &self.metadata)
            .field("cover", &"<ImageSource>")
            .field(
                "_texture_handle",
                &self._texture_handle.as_ref().map(|_| "TextureHandle"),
            )
            .field("current_page", &self.current_page)
            .field("page_count", &self.page_count)
            .finish()
    }
}

impl PdfMeta {
    /// Creates a new PdfMeta with cached PDF file
    #[must_use]
    pub fn new(
        image: egui::widgets::ImageSource<'static>,
        texture_handle: Option<egui::TextureHandle>,
        metadata: HashMap<String, String>,
        title: Option<String>,
        page_count: isize,
        file_path: &std::path::Path,
    ) -> Self {
        // Generate unique file ID from path
        let file_id = file_path.to_string_lossy().to_string();
        // Use provided title or file name
        let title = title.unwrap_or_else(|| {
            let file_name = file_path
                .file_name()
                .map(|f| f.to_string_lossy().to_string());
            file_name.unwrap_or_else(|| file_id.clone())
        });
        Self {
            file_id,
            title,
            metadata,
            cover: image,
            _texture_handle: texture_handle,
            current_page: 0,
            page_count,
        }
    }

    #[inline]
    pub fn page_input_id(&self) -> egui::Id {
        egui::Id::new(format!("pdf_page_input_{}", self.file_id))
    }
}

/// Metadata for EPUB documents
#[derive(Clone)]
pub struct EbookMeta {
    /// Document title
    pub title: String,
    /// Document metadata (key-value pairs)
    pub metadata: HashMap<String, String>,
    /// Cover image or first page
    pub cover: egui::widgets::ImageSource<'static>,
    /// Keep the texture handle alive to prevent GPU texture from being freed
    pub _texture_handle: Option<egui::TextureHandle>,
    /// Total number of pages in the ebook
    pub page_count: isize,
}

impl std::fmt::Debug for EbookMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EbookMeta")
            .field("title", &self.title)
            .field("metadata", &self.metadata)
            .field("cover", &"<ImageSource>")
            .field(
                "_texture_handle",
                &self._texture_handle.as_ref().map(|_| "TextureHandle"),
            )
            .field("page_count", &self.page_count)
            .finish()
    }
}

impl EbookMeta {
    /// Creates a new EbookMeta with metadata and optional cover image
    #[must_use]
    pub fn new(
        mut metadata: HashMap<String, String>,
        cover_image: egui::widgets::ImageSource<'static>,
        texture_handle: Option<egui::TextureHandle>,
        page_count: isize,
        file_path: &std::path::Path,
    ) -> Self {
        fn pop_title(
            metadata: &mut HashMap<String, String>,
            file_path: &std::path::Path,
        ) -> String {
            let title_keys = ["title", "dc:title"];
            for key in title_keys {
                if let Some(v) = metadata.remove(key)
                    && !v.is_empty()
                {
                    return v;
                }
            }
            // no title key found, use file name/path as title
            let file_name = file_path.file_name().map(|f| f.to_string_lossy());
            file_name
                .unwrap_or_else(|| file_path.to_string_lossy())
                .to_string()
        }
        let title = pop_title(&mut metadata, file_path);
        Self {
            title,
            metadata,
            cover: cover_image,
            _texture_handle: texture_handle,
            page_count,
        }
    }
}

pub use ffmpeg_sidecar::event::{AudioStream, VideoStream};

/// Stream type specific metadata
#[derive(Clone, Debug, Default)]
pub enum StreamTypeMeta {
    Video(VideoStream),
    Audio(AudioStream),
    Subtitle,
    #[default]
    Unknown,
}

/// Metadata for a single stream
#[derive(Clone, Debug, Default)]
pub struct StreamMeta {
    pub index: usize,
    pub format: String,
    pub language: String,
    pub kind: StreamTypeMeta,
    pub is_attached_pic: bool,
}

/// Metadata for a single input
#[derive(Clone, Debug, Default)]
pub struct InputMeta {
    pub streams: Vec<StreamMeta>,
}

/// FFmpeg-extracted metadata for video files
#[derive(Clone, Debug, Default)]
pub struct FfmpegMeta {
    /// Video metadata (key-value pairs) for priority display
    pub key_metadata: HashMap<String, String>,
    /// Miscellaneous video metadata (key-value pairs)
    pub misc_metadata: HashMap<String, String>,
    /// List of inputs and their streams
    pub inputs: Vec<InputMeta>,
    /// Duration in seconds (if available)
    pub duration_secs: Option<f64>,
}

/// Metadata for video files
#[derive(Clone)]
pub struct VideoMeta {
    /// Video title (usually filename)
    pub title: String,
    /// FFmpeg-extracted metadata
    pub ffmpeg: FfmpegMeta,
    /// Video thumbnail as an Image widget
    pub thumbnail_image: egui::Image<'static>,
    /// Keep the texture handle alive to prevent GPU texture from being freed
    pub _texture_handle: egui::TextureHandle,
}

// Manual implementation of Debug for VideoMeta
impl std::fmt::Debug for VideoMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoMeta")
            .field("title", &self.title)
            .field("ffmpeg", &self.ffmpeg)
            .field("thumbnail_image", &"Image")
            .field("_texture_handle", &"TextureHandle")
            .finish()
    }
}

impl VideoMeta {
    /// Creates a new VideoMeta
    pub fn new(title: impl Into<String>, ffmpeg: FfmpegMeta, texture: egui::TextureHandle) -> Self {
        let thumbnail_image = egui::Image::new(&texture);
        Self {
            title: title.into(),
            ffmpeg,
            thumbnail_image,
            _texture_handle: texture,
        }
    }
}

/// Metadata for image files
#[derive(Clone)]
pub struct ImageMeta {
    /// Image title (usually filename)
    pub title: String,
    /// Image metadata (key-value pairs)
    pub metadata: HashMap<String, String>,
    /// EXIF metadata (key-value pairs), stored separately from regular metadata
    pub exif_data: Option<HashMap<String, String>>,
    /// Pre-constructed image widget ready for rendering
    pub image: egui::Image<'static>,
    /// Keep the texture handle alive to prevent GPU texture from being freed
    pub _texture_handle: Option<egui::TextureHandle>,
}

// Manual implementation of Debug for ImageMeta
impl std::fmt::Debug for ImageMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageMeta")
            .field("title", &self.title)
            .field("metadata", &self.metadata)
            .field("exif_data", &self.exif_data)
            .field("image", &"Image")
            .field(
                "_texture_handle",
                &self._texture_handle.as_ref().map(|_| "TextureHandle"),
            )
            .finish()
    }
}

impl ImageMeta {
    /// Creates a new ImageMeta with a texture handle
    pub fn new(
        title: impl Into<String>,
        metadata: HashMap<String, String>,
        texture: egui::TextureHandle,
        exif_data: Option<HashMap<String, String>>,
    ) -> Self {
        let image = egui::Image::new(&texture);
        Self {
            title: title.into(),
            metadata,
            exif_data,
            image,
            _texture_handle: Some(texture),
        }
    }

    /// Creates a new ImageMeta with a URI (for animated images like GIFs)
    pub fn from_uri(
        title: impl Into<String>,
        metadata: HashMap<String, String>,
        uri: String,
        exif_data: Option<HashMap<String, String>>,
    ) -> Self {
        let image = egui::Image::new(egui::widgets::ImageSource::Uri(uri.into()));
        Self {
            title: title.into(),
            metadata,
            exif_data,
            image,
            _texture_handle: None, // No texture handle for URI-based images
        }
    }

    /// Returns true if the loaded texture was downscaled below `available_width`
    /// while the original image had higher resolution.
    #[must_use]
    pub fn is_undersized_for_width(&self, available_width: f32) -> bool {
        let Some(tex) = &self._texture_handle else {
            return false;
        };
        let target_width = available_width as u32;
        if target_width == 0 {
            return false;
        }
        let current_width = tex.size()[0] as u32;
        if current_width.saturating_add(1) >= target_width {
            return false;
        }
        original_width_from_metadata(&self.metadata).is_some_and(|orig_w| orig_w > current_width)
    }
}

fn original_width_from_metadata(metadata: &HashMap<String, String>) -> Option<u32> {
    metadata
        .get(metadata::IMG_DIMENSIONS)
        .and_then(|s| s.split('x').next())
        .and_then(|w| w.parse::<u32>().ok())
}

/// Packed GPU vertex for the shared wgpu mesh preview (28 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct MeshVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    /// Normalized sRGB-like RGBA albedo (`Rgba8Unorm` in wgpu).
    pub color: [u8; 4],
}

/// Total triangle count of a loaded mesh file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriangleCount {
    /// Exact total number of triangles in the source file.
    Exact(usize),
    /// Lower bound when tessellation stopped early at the preview cap.
    AtLeast(usize),
}

/// Triangle mesh ready for the shared wgpu preview (STL, 3MF, STEP)
#[derive(Clone)]
pub struct MeshMeta {
    /// File name shown as the preview title
    pub title: String,
    /// Path + mtime; GPU vertex cache and camera temp data both use this
    pub file_id: std::sync::Arc<str>,
    /// Source format label, e.g. "STL (Binary)"
    pub format: String,
    /// Total triangles in the file (exact or lower bound when stopped early)
    pub triangle_count: TriangleCount,
    /// Original axis-aligned size before normalization
    pub extents: [f64; 3],
    /// Unit of `extents` when the format records one (3MF), e.g. "mm"
    pub unit: Option<&'static str>,
    /// Packed vertices uploaded to the GPU (3 per displayed triangle)
    pub vertices: std::sync::Arc<Vec<MeshVertex>>,
}

impl MeshMeta {
    #[must_use]
    pub fn displayed_triangles(&self) -> usize {
        self.vertices.len() / 3
    }

    #[must_use]
    pub fn is_truncated(&self) -> bool {
        match self.triangle_count {
            TriangleCount::Exact(total) => total > self.displayed_triangles(),
            TriangleCount::AtLeast(_) => true,
        }
    }
}

impl std::fmt::Debug for MeshMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeshMeta")
            .field("title", &self.title)
            .field("file_id", &self.file_id)
            .field("format", &self.format)
            .field("triangle_count", &self.triangle_count)
            .field("displayed_triangles", &self.displayed_triangles())
            .field("extents", &self.extents)
            .field("unit", &self.unit)
            .field("vertex_count", &self.vertices.len())
            .finish()
    }
}

struct CachedGalley {
    wrap_width: f32,
    pixels_per_point: f32,
    text_options: egui::epaint::text::TextOptions,
    atlas_size: [usize; 2],
    atlas_fill_ratio: f32,
    galley: Arc<egui::Galley>,
}

/// Pre-computed syntax highlighted code layout job with a width- and atlas-keyed
/// galley cache so `egui::Label` renders zero-copy on steady-state frames.
#[derive(Clone)]
pub struct HighlightedCode {
    pub layout_job: Arc<egui::text::LayoutJob>,
    cached_galley: Arc<Mutex<Option<CachedGalley>>>,
}

impl std::fmt::Debug for HighlightedCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HighlightedCode")
            .field("text_len", &self.layout_job.text.len())
            .field("sections", &self.layout_job.sections.len())
            .finish()
    }
}

impl HighlightedCode {
    #[must_use]
    pub fn new(layout_job: egui::text::LayoutJob) -> Self {
        Self {
            layout_job: Arc::new(layout_job),
            cached_galley: Arc::new(Mutex::new(None)),
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.layout_job.text
    }

    pub fn galley(&self, ui: &egui::Ui, wrap_width: f32) -> Arc<egui::Galley> {
        let pixels_per_point = ui.ctx().pixels_per_point();
        ui.fonts_mut(|f| {
            let atlas_size = f.font_image_size();
            let atlas_fill_ratio = f.font_atlas_fill_ratio();
            let text_options = f.options();

            if let Ok(guard) = self.cached_galley.lock()
                && let Some(cached) = guard.as_ref()
                && (cached.wrap_width - wrap_width).abs() < 0.5
                && (cached.pixels_per_point - pixels_per_point).abs() < f32::EPSILON
                && &cached.text_options == text_options
                && cached.atlas_size == atlas_size
                && atlas_fill_ratio >= cached.atlas_fill_ratio
            {
                return Arc::clone(&cached.galley);
            }

            let mut job = (*self.layout_job).clone();
            job.wrap.max_width = wrap_width;
            let galley = f.layout_job(job);
            if let Ok(mut guard) = self.cached_galley.lock() {
                *guard = Some(CachedGalley {
                    wrap_width,
                    pixels_per_point,
                    text_options: *f.options(),
                    atlas_size: f.font_image_size(),
                    atlas_fill_ratio: f.font_atlas_fill_ratio(),
                    galley: Arc::clone(&galley),
                });
            }
            galley
        })
    }
}

/// Represents different types of preview content that can be displayed in the right panel
#[derive(Clone, Debug)]
pub enum PreviewContent {
    /// Text content to be displayed
    Text(String),
    /// Pre-computed syntax highlighted code layout job
    HighlightedCode(HighlightedCode),
    /// Plugin-generated preview content
    PluginPreview { components: Vec<RenderedComponent> },
    /// Image content with metadata
    Image(ImageMeta),
    /// Video content with metadata and thumbnail
    Video(VideoMeta),
    /// Zip file content with a list of entries
    Zip(Vec<ZipEntry>),
    /// Tar file content with a list of entries (supports both compressed and uncompressed)
    Tar(Vec<TarEntry>),
    /// PDF document with page navigation support
    Pdf(PdfMeta),
    /// Ebook document without page navigation
    Ebook(EbookMeta),
    /// Directory content with a list of entries
    Directory(Vec<DirectoryEntry>),
    /// Triangle mesh rendered with wgpu (STL, 3MF, STEP)
    Mesh(MeshMeta),
    Loading {
        path: PathBuf,
        receiver: PreviewReceiver,
        cancel: std::sync::mpsc::Sender<()>,
    },
}

/// Represents an entry in a directory listing for preview
#[derive(Clone, Debug)]
pub struct DirectoryEntry {
    /// Name of the entry (file or directory)
    pub name: String,
    /// Whether the entry is a directory
    pub is_dir: bool,
}

/// Represents an entry in a zip file
#[derive(Clone, Debug, Archive, Deserialize, Serialize, CheckBytes)]
pub struct ZipEntry {
    /// Name of the entry (file or directory)
    pub name: String,
    /// Size of the entry in bytes
    pub size: u64,
    /// Whether the entry is a directory
    pub is_dir: bool,
}

/// Represents an entry in a tar file
#[derive(Clone, Debug, Archive, Deserialize, Serialize, CheckBytes)]
pub struct TarEntry {
    /// Name of the entry (file or directory)
    pub name: String,
    /// Size of the entry in bytes
    pub size: u64,
    /// Whether the entry is a directory
    pub is_dir: bool,
    /// Unix permissions in octal format (e.g., "755", "644")
    pub permissions: String,
}

fn load_into_texture(
    ctx: &egui::Context,
    dynamic_image: image::DynamicImage,
    name: String,
) -> (egui::widgets::ImageSource<'static>, egui::TextureHandle) {
    let rgba8 = dynamic_image.to_rgba8();
    let size = [rgba8.width() as usize, rgba8.height() as usize];
    let color_image =
        egui::ColorImage::from_rgba_unmultiplied(size, rgba8.as_flat_samples().as_slice());
    let texture = ctx.load_texture(name, color_image, Default::default());
    let source =
        egui::widgets::ImageSource::Texture(egui::load::SizedTexture::from_handle(&texture));
    (source, texture)
}

/// Rendered version of plugin components that can hold processed data like textures
#[derive(Clone, Debug)]
pub enum RenderedComponent {
    Title(kiorg_plugin::TitleComponent),
    Text(kiorg_plugin::TextComponent),
    Image(RenderedImageComponent),
    Table(kiorg_plugin::TableComponent),
}

#[derive(Clone)]
pub struct RenderedImageComponent {
    pub uid: String,
    pub image: egui::Image<'static>,
    pub interactive: bool,
    pub _texture_handle: egui::TextureHandle,
}

impl std::fmt::Debug for RenderedImageComponent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderedImageComponent")
            .field("uid", &self.uid)
            .field("interactive", &self.interactive)
            .finish()
    }
}

// --- Serializable counterparts for caching ---

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedPdfMeta {
    pub file_id: String,
    pub title: String,
    pub metadata: HashMap<String, String>,
    pub current_page: isize,
    pub page_count: isize,
    pub cache_bytes: Vec<u8>,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedEbookMeta {
    pub title: String,
    pub metadata: HashMap<String, String>,
    pub page_count: isize,
    pub cache_bytes: Vec<u8>,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedVideoStream {
    pub width: u32,
    pub height: u32,
    pub pix_fmt: String,
    pub fps: f32,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedAudioStream {
    pub sample_rate: u32,
    pub channels: String,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
#[repr(u8)]
pub enum CachedStreamTypeMeta {
    Video(CachedVideoStream),
    Audio(CachedAudioStream),
    Subtitle,
    Unknown,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedStreamMeta {
    pub index: usize,
    pub format: String,
    pub language: String,
    pub kind: CachedStreamTypeMeta,
    pub is_attached_pic: bool,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedInputMeta {
    pub streams: Vec<CachedStreamMeta>,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedFfmpegMeta {
    pub key_metadata: HashMap<String, String>,
    pub misc_metadata: HashMap<String, String>,
    pub inputs: Vec<CachedInputMeta>,
    pub duration_secs: Option<f64>,
}

impl From<VideoStream> for CachedVideoStream {
    fn from(v: VideoStream) -> Self {
        Self {
            width: v.width,
            height: v.height,
            pix_fmt: v.pix_fmt,
            fps: v.fps,
        }
    }
}

impl From<CachedVideoStream> for VideoStream {
    fn from(v: CachedVideoStream) -> Self {
        Self {
            width: v.width,
            height: v.height,
            pix_fmt: v.pix_fmt,
            fps: v.fps,
        }
    }
}

impl From<AudioStream> for CachedAudioStream {
    fn from(a: AudioStream) -> Self {
        Self {
            sample_rate: a.sample_rate,
            channels: a.channels,
        }
    }
}

impl From<CachedAudioStream> for AudioStream {
    fn from(a: CachedAudioStream) -> Self {
        Self {
            sample_rate: a.sample_rate,
            channels: a.channels,
        }
    }
}

impl From<StreamTypeMeta> for CachedStreamTypeMeta {
    fn from(m: StreamTypeMeta) -> Self {
        match m {
            StreamTypeMeta::Video(v) => Self::Video(v.into()),
            StreamTypeMeta::Audio(a) => Self::Audio(a.into()),
            StreamTypeMeta::Subtitle => Self::Subtitle,
            StreamTypeMeta::Unknown => Self::Unknown,
        }
    }
}

impl From<CachedStreamTypeMeta> for StreamTypeMeta {
    fn from(m: CachedStreamTypeMeta) -> Self {
        match m {
            CachedStreamTypeMeta::Video(v) => Self::Video(v.into()),
            CachedStreamTypeMeta::Audio(a) => Self::Audio(a.into()),
            CachedStreamTypeMeta::Subtitle => Self::Subtitle,
            CachedStreamTypeMeta::Unknown => Self::Unknown,
        }
    }
}

impl From<StreamMeta> for CachedStreamMeta {
    fn from(s: StreamMeta) -> Self {
        Self {
            index: s.index,
            format: s.format,
            language: s.language,
            kind: s.kind.into(),
            is_attached_pic: s.is_attached_pic,
        }
    }
}

impl From<CachedStreamMeta> for StreamMeta {
    fn from(s: CachedStreamMeta) -> Self {
        Self {
            index: s.index,
            format: s.format,
            language: s.language,
            kind: s.kind.into(),
            is_attached_pic: s.is_attached_pic,
        }
    }
}

impl From<InputMeta> for CachedInputMeta {
    fn from(i: InputMeta) -> Self {
        Self {
            streams: i.streams.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<CachedInputMeta> for InputMeta {
    fn from(i: CachedInputMeta) -> Self {
        Self {
            streams: i.streams.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<FfmpegMeta> for CachedFfmpegMeta {
    fn from(m: FfmpegMeta) -> Self {
        Self {
            key_metadata: m.key_metadata,
            misc_metadata: m.misc_metadata,
            inputs: m.inputs.into_iter().map(Into::into).collect(),
            duration_secs: m.duration_secs,
        }
    }
}

impl From<CachedFfmpegMeta> for FfmpegMeta {
    fn from(m: CachedFfmpegMeta) -> Self {
        Self {
            key_metadata: m.key_metadata,
            misc_metadata: m.misc_metadata,
            inputs: m.inputs.into_iter().map(Into::into).collect(),
            duration_secs: m.duration_secs,
        }
    }
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedVideoMeta {
    pub title: String,
    pub ffmpeg: CachedFfmpegMeta,
    pub cache_bytes: Vec<u8>,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedImageMeta {
    pub title: String,
    pub metadata: HashMap<String, String>,
    pub exif_data: Option<HashMap<String, String>>,
    pub cache_bytes: Option<Vec<u8>>,
    pub uri: Option<String>,
}

impl CachedImageMeta {
    /// Returns true if the cached image was downscaled below `available_width`
    /// while the original image had higher resolution.
    #[must_use]
    pub fn is_undersized_for_width(&self, available_width: f32) -> bool {
        let Some(bytes) = self.cache_bytes.as_deref() else {
            return false;
        };
        let target_width = available_width as u32;
        if target_width == 0 {
            return false;
        }
        let Ok(reader) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()
        else {
            return false;
        };
        let Ok((cached_width, _)) = reader.into_dimensions() else {
            return false;
        };
        if cached_width.saturating_add(1) >= target_width {
            return false;
        }
        original_width_from_metadata(&self.metadata).is_some_and(|orig_w| orig_w > cached_width)
    }
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
pub struct CachedRenderedImageComponent {
    pub uid: String,
    pub interactive: bool,
    pub cache_bytes: Vec<u8>,
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
#[repr(u8)]
pub enum CachedRenderedComponent {
    Title(kiorg_plugin::TitleComponent),
    Text(kiorg_plugin::TextComponent),
    Image(CachedRenderedImageComponent),
    Table(kiorg_plugin::TableComponent),
}

#[derive(Archive, Deserialize, Serialize, CheckBytes)]
#[repr(u8)]
pub enum CachedPreviewContent {
    PluginPreview {
        components: Vec<CachedRenderedComponent>,
    },
    Image(CachedImageMeta),
    Video(CachedVideoMeta),
    Zip(Vec<ZipEntry>),
    Tar(Vec<TarEntry>),
    Pdf(CachedPdfMeta),
    Ebook(CachedEbookMeta),
}

impl PreviewContent {
    /// Creates a new text preview content
    pub fn text(content: impl Into<String>) -> Self {
        Self::Text(content.into())
    }

    /// Creates a new plugin preview content by processing plugin components
    pub fn plugin_preview_from_components(
        components: Vec<kiorg_plugin::Component>,
        ctx: &egui::Context,
    ) -> Self {
        let mut rendered_components = Vec::with_capacity(components.len());

        for component in components {
            match component {
                kiorg_plugin::Component::Title(t) => {
                    rendered_components.push(RenderedComponent::Title(t))
                }
                kiorg_plugin::Component::Text(t) => {
                    rendered_components.push(RenderedComponent::Text(t))
                }
                kiorg_plugin::Component::Table(t) => {
                    rendered_components.push(RenderedComponent::Table(t))
                }
                kiorg_plugin::Component::Image(img) => match img.source {
                    kiorg_plugin::ImageSource::Path(path) => match image::open(&path) {
                        Ok(dynamic_image) => {
                            let uid = format!("plugin_preview_path_{}", path);
                            let (image, texture_handle) =
                                load_into_texture(ctx, dynamic_image, uid.clone());
                            rendered_components.push(RenderedComponent::Image(
                                RenderedImageComponent {
                                    uid,
                                    image: egui::Image::new(image),
                                    interactive: img.interactive,
                                    _texture_handle: texture_handle,
                                },
                            ));
                        }
                        Err(e) => {
                            rendered_components.push(RenderedComponent::Text(
                                kiorg_plugin::TextComponent {
                                    text: format!(
                                        "Failed to load image from path: {}\nError: {}",
                                        path, e
                                    ),
                                },
                            ));
                        }
                    },
                    kiorg_plugin::ImageSource::Bytes { format, data, uid } => {
                        match image::load_from_memory_with_format(&data, format) {
                            Ok(dynamic_image) => {
                                let (image, texture_handle) =
                                    load_into_texture(ctx, dynamic_image, uid.clone());
                                rendered_components.push(RenderedComponent::Image(
                                    RenderedImageComponent {
                                        uid,
                                        image: egui::Image::new(image),
                                        interactive: img.interactive,
                                        _texture_handle: texture_handle,
                                    },
                                ));
                            }
                            Err(e) => {
                                rendered_components.push(RenderedComponent::Text(
                                    kiorg_plugin::TextComponent {
                                        text: format!(
                                            "Failed to decode image (format: {:?}, uid: {}\nError: {}",
                                            format, uid, e
                                        ),
                                    },
                                ));
                            }
                        }
                    }
                },
            }
        }
        Self::PluginPreview {
            components: rendered_components,
        }
    }

    /// Creates a new zip preview content from a list of entries
    #[must_use]
    pub const fn zip(entries: Vec<ZipEntry>) -> Self {
        Self::Zip(entries)
    }

    /// Creates a new tar preview content from a list of entries
    #[must_use]
    pub const fn tar(entries: Vec<TarEntry>) -> Self {
        Self::Tar(entries)
    }

    /// Creates a new directory preview content from a list of entries
    #[must_use]
    pub const fn directory(entries: Vec<DirectoryEntry>) -> Self {
        Self::Directory(entries)
    }
}

impl CachedPreviewContent {
    pub fn try_into_preview_content(self, ctx: &egui::Context) -> Result<PreviewContent, String> {
        match self {
            Self::PluginPreview { components } => {
                let mut rendered_components = Vec::with_capacity(components.len());
                for comp in components {
                    match comp {
                        CachedRenderedComponent::Title(t) => {
                            rendered_components.push(RenderedComponent::Title(t))
                        }
                        CachedRenderedComponent::Text(t) => {
                            rendered_components.push(RenderedComponent::Text(t))
                        }
                        CachedRenderedComponent::Table(t) => {
                            rendered_components.push(RenderedComponent::Table(t))
                        }
                        CachedRenderedComponent::Image(img) => {
                            let dynamic_image = image::load_from_memory(&img.cache_bytes)
                                .map_err(|e| e.to_string())?;
                            let (image, texture_handle) =
                                load_into_texture(ctx, dynamic_image, img.uid.clone());
                            rendered_components.push(RenderedComponent::Image(
                                RenderedImageComponent {
                                    uid: img.uid,
                                    image: egui::Image::new(image),
                                    interactive: img.interactive,
                                    _texture_handle: texture_handle,
                                },
                            ));
                        }
                    }
                }
                Ok(PreviewContent::PluginPreview {
                    components: rendered_components,
                })
            }
            Self::Image(meta) => {
                let (image, _texture_handle) = if let Some(uri) = meta.uri {
                    (
                        egui::Image::new(egui::widgets::ImageSource::Uri(uri.into())),
                        None,
                    )
                } else if let Some(bytes) = meta.cache_bytes {
                    let dynamic_image =
                        image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
                    let id = if let Some(uri) = &meta.uri {
                        uri.clone()
                    } else {
                        Uuid::new_v4().to_string()
                    };
                    let (source, tex) = load_into_texture(ctx, dynamic_image, id);
                    (egui::Image::new(source), Some(tex))
                } else {
                    return Err("Missing cache bytes or URI for image".to_string());
                };

                let image_meta = ImageMeta {
                    title: meta.title,
                    metadata: meta.metadata,
                    exif_data: meta.exif_data,
                    image,
                    _texture_handle,
                };
                Ok(PreviewContent::Image(image_meta))
            }
            Self::Video(meta) => {
                let dynamic_image =
                    image::load_from_memory(&meta.cache_bytes).map_err(|e| e.to_string())?;
                let (source, _texture_handle) =
                    load_into_texture(ctx, dynamic_image, Uuid::new_v4().to_string());
                let thumbnail_image = egui::Image::new(source);
                let video_meta = VideoMeta {
                    title: meta.title,
                    ffmpeg: meta.ffmpeg.into(),
                    thumbnail_image,
                    _texture_handle,
                };
                Ok(PreviewContent::Video(video_meta))
            }
            Self::Zip(entries) => Ok(PreviewContent::Zip(entries)),
            Self::Tar(entries) => Ok(PreviewContent::Tar(entries)),
            Self::Pdf(meta) => {
                let dynamic_image =
                    image::load_from_memory(&meta.cache_bytes).map_err(|e| e.to_string())?;
                let (cover, _texture_handle) =
                    load_into_texture(ctx, dynamic_image, meta.file_id.clone());

                let pdf_meta = PdfMeta {
                    file_id: meta.file_id,
                    title: meta.title,
                    metadata: meta.metadata,
                    cover,
                    _texture_handle: Some(_texture_handle),
                    current_page: meta.current_page,
                    page_count: meta.page_count,
                };
                Ok(PreviewContent::Pdf(pdf_meta))
            }
            Self::Ebook(meta) => {
                let dynamic_image =
                    image::load_from_memory(&meta.cache_bytes).map_err(|e| e.to_string())?;
                let (source, texture_handle) =
                    load_into_texture(ctx, dynamic_image, Uuid::new_v4().to_string());
                let ebook_meta = EbookMeta {
                    title: meta.title,
                    metadata: meta.metadata,
                    cover: source,
                    _texture_handle: Some(texture_handle),
                    page_count: meta.page_count,
                };
                Ok(PreviewContent::Ebook(ebook_meta))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_cached_image(
        cached_w: u32,
        cached_h: u32,
        orig_w: u32,
        orig_h: u32,
    ) -> CachedImageMeta {
        let img = image::RgbaImage::new(cached_w, cached_h);
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();

        let mut meta = HashMap::new();
        meta.insert(
            metadata::IMG_DIMENSIONS.to_string(),
            format!("{orig_w}x{orig_h} pixels"),
        );

        CachedImageMeta {
            title: "test.png".to_string(),
            metadata: meta,
            exif_data: None,
            cache_bytes: Some(png_bytes),
            uri: None,
        }
    }

    #[test]
    fn test_cached_image_undersized_detection() {
        // Cached at 300px from a 1000px original: undersized for a 600px viewport, OK for 300px
        let downscaled = make_cached_image(300, 200, 1000, 667);
        assert!(downscaled.is_undersized_for_width(600.0));
        assert!(!downscaled.is_undersized_for_width(300.0));
        assert!(!downscaled.is_undersized_for_width(200.0));

        // 1px rounding difference (e.g., 599px cached for a 600px viewport) should still hit cache
        let rounded = make_cached_image(599, 337, 1920, 1080);
        assert!(!rounded.is_undersized_for_width(600.0));
        assert!(rounded.is_undersized_for_width(601.0));

        // Cached at original 200px: never undersized even for a 600px viewport
        let full_res_small = make_cached_image(200, 200, 200, 200);
        assert!(!full_res_small.is_undersized_for_width(600.0));
    }
}
