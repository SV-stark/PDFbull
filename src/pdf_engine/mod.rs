mod annotations;
mod cache;
mod forms;
mod ops;
mod print;
mod render;
mod security;
mod text;

#[cfg(test)]
mod tests;

pub use cache::{
    RenderCache, RenderFilter, RenderKey, RenderOptions, RenderQuality, SharedRenderCache,
};
pub use print::{PrintJobOptions, PrinterCapabilitiesInfo};

use crate::models::{
    Annotation, AnnotationStyle, DocumentId, EngineErrorKind, FormField, FormFieldVariant,
    Hyperlink, PdfError, PdfResult, SearchResultItem,
};
use ocrs::TextItem;
use quick_cache::{Weighter, sync::Cache};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;
use zpdf::{
    AnnotationSpec, ContentInterpreter, FieldKind, FieldValue, FormFiller, IccCache, ImageCache,
    IncrementalWriter, MarkupKind, ParseLimits, PdfDocument, Rect as ZpdfRect, RenderBackend,
    RewriteOptions, cpu::CpuRenderer, detect_tables, detect_tables_with_rules,
    output_intent_cmyk_profile, rewrite_pdf, search_spans, spans_to_text, struct_ordered_text,
};
use zpdf_writer::{
    builder::DocumentBuilder,
    sign::{AppearanceSpec, SignatureOptions, SigningKey, UreqTimestampRequester},
    stamp::StampItem,
};
use zune_image::codecs::ImageFormat;
use zune_image::image::Image;

/// Distil zpdf's [`DestView`] into the view the app can actually act on.
///
/// zpdf exposes eight variants; a reader at this zoom range can honour two
/// shapes — "jump to a point" (`XYZ`) and "show the whole page" (every `Fit*`
/// and bounding-box variant). Collapsing the rest is deliberate: pretending to
/// support `FitR`'s exact quad would require a zoom-to-fit-rect path the
/// canvas does not have, and a `ScrollTo` with the rect's top-left is a better
/// lie than nothing.
impl crate::models::DestinationView {
    pub fn from_dest_view(view: &zpdf::DestView, has_page: bool) -> Self {
        if !has_page {
            // A `GoToR`/remote action has no page in this document; there is
            // nothing to scroll to.
            return Self::WholePage;
        }
        match view {
            zpdf::DestView::Xyz { left, top, zoom } => Self::ScrollTo {
                x: *left,
                y: *top,
                zoom: *zoom,
            },
            _ => Self::WholePage,
        }
    }

    /// Short label for the sidebar row.
    pub fn label(&self) -> &'static str {
        match self {
            Self::ScrollTo { .. } => "XYZ",
            Self::WholePage => "Fit",
        }
    }
}

/// Converts a hex color string like "#FF5500" into normalized RGB floats (0.0..=1.0).
pub fn hex_to_rgb(hex: &str) -> (f32, f32, f32) {
    let hex = hex.trim_start_matches('#');
    // `len()` is a *byte* count, but the slices below assume ASCII. A 6-byte
    // string such as "€€" passes a bare `len() == 6` test and then panics on
    // `&hex[0..2]` ("byte index 2 is not a char boundary"). Parse from bytes
    // with an explicit ASCII-hex-digit guard instead, which cannot panic and
    // simply treats any non-hex input as black.
    let bytes = hex.as_bytes();
    if bytes.len() != 6 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return (0.0, 0.0, 0.0);
    }
    let pair = |i: usize| -> f32 {
        let hi = (bytes[i] as char).to_digit(16).unwrap_or(0);
        let lo = (bytes[i + 1] as char).to_digit(16).unwrap_or(0);
        ((hi * 16 + lo) as f32) / 255.0
    };
    (pair(0), pair(2), pair(4))
}

/// Largest file any of the whole-file processing entry points will load.
///
/// `open_document` and `convert_pdf_doc` already enforced this; every other
/// path read the file with no bound at all, so a 4 GB pick in the Optimize (or
/// Encrypt, or Merge, or Split) dialog bypassed the guard entirely and the
/// process was OOM-killed. `optimize_pdf` was the worst case: it held the input,
/// a clone of the input, and the staged rewrite simultaneously.
pub const MAX_INPUT_BYTES: u64 = 512 * 1024 * 1024;

/// Read a whole input file, refusing anything over `MAX_INPUT_BYTES`.
///
/// The size is checked via metadata *before* the read, so an oversized file is
/// rejected without first allocating room for it.
pub fn read_input_capped(path: &str) -> PdfResult<Vec<u8>> {
    let meta = std::fs::metadata(path)
        .map_err(|e| PdfError::OpenFailed(format!("cannot stat {path}: {e}")))?;
    if meta.len() > MAX_INPUT_BYTES {
        return Err(PdfError::OpenFailed(format!(
            "{path} is {:.1} MB, above the {} MB limit for this operation",
            meta.len() as f64 / (1024.0 * 1024.0),
            MAX_INPUT_BYTES / (1024 * 1024)
        )));
    }
    std::fs::read(path).map_err(|e| PdfError::OpenFailed(e.to_string()))
}

/// One live copy of each open document's bytes, shared by every engine worker.
struct SharedBytesEntry {
    len: u64,
    modified: Option<std::time::SystemTime>,
    bytes: std::sync::Weak<[u8]>,
}

static SHARED_FILE_BYTES: std::sync::LazyLock<std::sync::Mutex<HashMap<String, SharedBytesEntry>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn shared_bytes_key(path: &str) -> String {
    let p = path.replace('\\', "/");
    if cfg!(windows) { p.to_lowercase() } else { p }
}

/// Read a document's bytes for viewing, sharing one copy between workers.
///
/// Each engine worker keeps its own parsed `PdfDocument`, and each used to
/// `std::fs::read` the file for it. With one worker per CPU core, a 100 MB PDF
/// scrolled for a while ended up resident once per core — on a 16-thread
/// machine well over a gigabyte for one tab. zpdf keeps the input as an
/// `Arc<[u8]>`, so the workers can all parse the same buffer instead.
///
/// The cache holds only a `Weak`: the bytes are freed as soon as the last
/// worker closes the document. An entry is reused only while the file's size
/// and modification time are unchanged, so a document rewritten on disk (save,
/// rotate, delete pages…) is read afresh.
pub fn read_document_bytes_shared(path: &str) -> PdfResult<Arc<[u8]>> {
    use std::io::Read;

    let mut file =
        std::fs::File::open(path).map_err(|e| PdfError::OpenFailed(format!("{path}: {e}")))?;
    let meta = file
        .metadata()
        .map_err(|e| PdfError::OpenFailed(format!("cannot stat {path}: {e}")))?;
    let len = meta.len();
    if len > MAX_INPUT_BYTES {
        return Err(PdfError::OpenFailed(format!(
            "{path} is {:.1} MB, above the {} MB limit for this operation",
            len as f64 / (1024.0 * 1024.0),
            MAX_INPUT_BYTES / (1024 * 1024)
        )));
    }
    let modified = meta.modified().ok();
    let key = shared_bytes_key(path);

    if let Ok(map) = SHARED_FILE_BYTES.lock()
        && let Some(entry) = map.get(&key)
        && entry.len == len
        && entry.modified == modified
        && let Some(bytes) = entry.bytes.upgrade()
    {
        return Ok(bytes);
    }

    // Read straight into the shared allocation. `Vec<u8>` → `Arc<[u8]>` would
    // copy, briefly holding the file twice — exactly the peak this avoids.
    let size = usize::try_from(len).map_err(|_| PdfError::OpenFailed("file too large".into()))?;
    let mut buf: Arc<[u8]> = Arc::from(vec![0u8; 0]);
    if size > 0 {
        let mut uninit = Arc::<[u8]>::new_uninit_slice(size);
        let slots = Arc::get_mut(&mut uninit).expect("freshly allocated Arc is unique");
        for slot in slots.iter_mut() {
            slot.write(0);
        }
        // SAFETY: every element was initialised by the loop above.
        buf = unsafe { uninit.assume_init() };
        let dst = Arc::get_mut(&mut buf).expect("freshly allocated Arc is unique");
        file.read_exact(dst)
            .map_err(|e| PdfError::OpenFailed(format!("{path}: {e}")))?;
    }

    if let Ok(mut map) = SHARED_FILE_BYTES.lock() {
        // Drop entries whose documents have all been closed.
        map.retain(|_, e| e.bytes.strong_count() > 0);
        map.insert(
            key,
            SharedBytesEntry {
                len,
                modified,
                bytes: Arc::downgrade(&buf),
            },
        );
    }
    Ok(buf)
}

/// Register a font pack file (`.ttf`, `.otf`, `.ttc`, or `.zlib` compressed
/// font pack) with the shared [`zpdf::FontProvider`].
pub fn register_font_pack_file(path: &std::path::Path, aliases: &[&str]) -> PdfResult<()> {
    register_font_pack_file_on(shared_font_provider().as_ref(), path, aliases)
}

fn register_font_pack_file_on(
    provider: &zpdf::FontProvider,
    path: &std::path::Path,
    aliases: &[&str],
) -> PdfResult<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let format = match ext.as_str() {
        "zlib" => zpdf::FontPackFormat::Zlib,
        "ttf" | "otf" | "ttc" => zpdf::FontPackFormat::Raw,
        _ => {
            return Err(PdfError::IoError(format!(
                "Unsupported font pack extension '.{ext}' for '{}'",
                path.display()
            )));
        }
    };
    let limits = zpdf::FontPackLimits::default();
    let meta = std::fs::metadata(path)
        .map_err(|e| PdfError::IoError(format!("Failed to stat '{}': {e}", path.display())))?;
    if meta.len() > limits.max_encoded_bytes {
        return Err(PdfError::IoError(format!(
            "Font pack '{}' ({} bytes) exceeds limit ({} bytes)",
            path.display(),
            meta.len(),
            limits.max_encoded_bytes
        )));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| PdfError::IoError(format!("Failed to read '{}': {e}", path.display())))?;
    let pack =
        Arc::new(zpdf::FontPack::new(bytes, format, limits).map_err(|e| {
            PdfError::IoError(format!("Invalid font pack '{}': {e}", path.display()))
        })?);
    provider
        .register_pack(pack, 0, aliases)
        .map_err(|e| PdfError::IoError(format!("Failed to register '{}': {e}", path.display())))?;
    Ok(())
}

fn load_user_font_packs(provider: &zpdf::FontProvider) {
    let mut dirs = vec![crate::storage::get_config_dir().join("fonts")];
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        dirs.push(parent.join("fonts"));
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "zlib") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let alias = stem.strip_suffix(".font").unwrap_or(stem);
            if alias.is_empty() {
                continue;
            }
            match register_font_pack_file_on(provider, &path, &[alias]) {
                Ok(()) => {
                    tracing::info!(
                        "Registered user font pack '{}' as '{alias}'",
                        path.display()
                    );
                }
                Err(e) => {
                    tracing::warn!("Skipping user font pack '{}': {e}", path.display());
                }
            }
        }
    }
}

/// The system-font provider every open document substitutes fonts from.
///
/// It used to be created per document *per worker*, so each worker loaded its
/// own copy of every substitute face it needed. It is internally synchronised
/// (`RwLock` registry), so one instance serves the whole process.
fn shared_font_provider() -> Arc<zpdf::FontProvider> {
    static PROVIDER: std::sync::LazyLock<Arc<zpdf::FontProvider>> =
        std::sync::LazyLock::new(|| {
            let provider = zpdf::FontProvider::new(true, zpdf::FontProviderLimits::default());
            load_user_font_packs(&provider);
            Arc::new(provider)
        });
    PROVIDER.clone()
}

/// Write generated PDF bytes to `path` without ever truncating the destination
/// before the new content exists.
///
/// Every PDF-producing path goes through here rather than `fs::write`. The
/// reason is concrete: several of these commands default to overwriting their
/// own input (the save dialog can hand back the path that was opened), and
/// `fs::write` truncates before it writes — so a failure part-way through left
/// the user with a zero-length file and no copy of the original.
fn write_pdf_output(path: &str, bytes: &[u8]) -> PdfResult<()> {
    crate::storage::atomic_write_bytes(std::path::Path::new(path), bytes)
        .map_err(|e| PdfError::IoError(e.to_string()))
}

/// Encode `text` for a PDF literal string shown with a standard Type1 font.
///
/// `pdf_writer::Str` writes its bytes verbatim as a PDFDocEncoding literal
/// string. Handing it `str::as_bytes()` therefore put raw UTF-8 into a field
/// readers interpret as single-byte codes, so `机密` became three unrelated
/// glyphs per character.
///
/// WinAnsiEncoding is the encoding every standard-14 font defaults to, and it
/// covers Latin-1, so accented Latin text maps almost one-to-one. Anything
/// outside it cannot be drawn with a non-embedded Helvetica; it is replaced with
/// `?` and reported, rather than silently rendering as mojibake.
fn encode_pdf_text(text: &str) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(text.len());
    let mut unmappable = 0usize;
    for ch in text.chars() {
        match ch {
            // Printable ASCII passes through unchanged.
            c if (0x20..0x7F).contains(&(c as u32)) => out.push(c as u8),
            // WinAnsiEncoding agrees with Latin-1 across 0xA0..=0xFF, except
            // for the handful of code points Windows remapped.
            '€' => out.push(0x80),
            '‚' => out.push(0x82),
            'ƒ' => out.push(0x83),
            '„' => out.push(0x84),
            '…' => out.push(0x85),
            '†' => out.push(0x86),
            '‡' => out.push(0x87),
            'ˆ' => out.push(0x88),
            '‰' => out.push(0x89),
            'Š' => out.push(0x8A),
            '‹' => out.push(0x8B),
            'Œ' => out.push(0x8C),
            c if (0xA0..=0xFF).contains(&(c as u32)) => out.push(c as u8),
            // A literal string needs these escaped or they break the syntax.
            _ => {
                unmappable += 1;
                out.push(b'?');
            }
        }
    }
    (out, unmappable)
}

/// Map every byte offset in `text.to_lowercase()` back to the corresponding byte
/// offset in `original`.
///
/// `str::to_lowercase` is not length-preserving. It applies full Unicode
/// special-casing, so some characters expand: `İ` (U+0130) becomes `i̇`
/// (U+0069 U+0307), one char into two, and the Greek final-sigma rule folds a
/// trailing `Σ` into `ς`. Any code that indexes the original string using an
/// offset computed against the lowercase string is wrong after such a
/// character — which is why a search for `x` in `"İx"` silently returned no
/// hit.
///
/// Both strings are produced by the *same* `to_lowercase` call per input char,
/// so walking the original char by char and lowercasing each one reproduces the
/// lowercase string exactly and yields an exact offset mapping.
///
/// The returned map always contains an entry for `original.len()` (the end
/// sentinel). Where a lowercase char boundary does not correspond to an original
/// char boundary, the mapping records the *start* of the original character that
/// the boundary falls inside, so a range lookup can never produce a reversed or
/// out-of-bounds slice.
///
/// Reduce an arbitrary angle to one of 0/90/180/270, the only values a PDF
/// `/Rotate` can meaningfully take.
///
/// A negative or out-of-range `/Rotate` (or a sum with the user's view rotation)
/// still has to select one of the four axis-aligned quadrants, otherwise the
/// overlay transform would fall through to the identity and misplace everything.
pub fn normalize_rotation(degrees: i32) -> i32 {
    degrees.rem_euclid(360) / 90 * 90
}

/// Normalize a page's effective box and scale it by `user_unit` to match
/// `ContentInterpreter::with_page_user_unit` and `PageInfo` dimensions.
fn scaled_effective_box(rect: zpdf::Rect, user_unit: f64) -> zpdf::Rect {
    let unit = if user_unit.is_finite() && user_unit > 0.0 && user_unit <= 75_000.0 {
        user_unit
    } else {
        1.0
    };
    let raw = rect.normalize();
    zpdf::Rect::new(raw.x0 * unit, raw.y0 * unit, raw.x1 * unit, raw.y1 * unit)
}

/// Map a rect measured on a *rendered* page bitmap back into the page's
/// user-space coordinates, `[x0, y0, x1, y1]` with `y0 < y1` (y up).
///
/// `render_page_internal` rasterizes the page's **effective** (crop) box with
/// the page's own `/Rotate` baked in, so the bitmap is not `box_w × box_h`:
/// for a quarter turn the axes swap. `ocr_page` used to scale OCR pixels by the
/// unrotated `media_box` on both axes, which misplaced every word on a rotated
/// page and used the wrong box entirely on a cropped one.
///
/// `rect` is the OCR pixel rect (top-left origin), `bitmap` is the rendered
/// bitmap's `(width, height)`, `box_rect` is the effective box as
/// `(x0, y0, x1, y1)`, and `rotation` is the page's `/Rotate`.
///
/// The rotation arms are the exact inverse of
/// [`crate::ui_gpui::canvas::overlay_rect_in_rotated_space`]; changing one
/// without the other desynchronises OCR from the text layer and every overlay.
pub fn rotated_bitmap_rect_to_page_space(
    rect: (f32, f32, f32, f32),
    bitmap: (u32, u32),
    box_rect: (f32, f32, f32, f32),
    rotation: i32,
) -> (f32, f32, f32, f32) {
    let (box_x0, box_y0, box_x1, box_y1) = box_rect;
    let box_w = (box_x1 - box_x0).abs();
    let box_h = (box_y1 - box_y0).abs();
    let rot = normalize_rotation(rotation);

    // The bitmap's axes are swapped for a quarter turn; its points-per-pixel
    // therefore follow the *display* size, not the unrotated box size.
    let (display_w, display_h) = if rot == 90 || rot == 270 {
        (box_h, box_w)
    } else {
        (box_w, box_h)
    };
    let sx = if bitmap.0 == 0 {
        0.0
    } else {
        display_w / bitmap.0 as f32
    };
    let sy = if bitmap.1 == 0 {
        0.0
    } else {
        display_h / bitmap.1 as f32
    };

    // Pixels -> display (rotated) space, in points.
    let dx = rect.0 * sx;
    let dy = rect.1 * sy;
    let dw = (rect.2 - rect.0) * sx;
    let dh = (rect.3 - rect.1) * sy;

    // Display space -> unrotated box space, top-left origin. Inverse of
    // `overlay_rect_in_rotated_space`.
    let (ux, uy, uw, uh) = match rot {
        90 => (dy, box_h - dx - dw, dh, dw),
        180 => (box_w - dx - dw, box_h - dy - dh, dw, dh),
        270 => (box_w - dy - dh, dx, dh, dw),
        _ => (dx, dy, dw, dh),
    };

    // Top-left box space -> PDF user space (y up).
    let x0 = box_x0 + ux;
    let x1 = box_x0 + ux + uw;
    let y1 = box_y1 - uy;
    let y0 = box_y1 - uy - uh;
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

/// Build a `zpdf::OcConfig` with the user's visibility overrides applied **on
/// top of** the document's own optional-content configuration.
///
/// The overrides must be layered over `base_oc`, not substituted for it. The
/// previous version rebuilt `/OCProperties /D` from `overrides` alone, with a
/// hard-coded `/BaseState /ON` — so `base_oc` (the config actually decoded from
/// the document at open time) was consulted only as an error fallback. A
/// document whose `/D` hid three layers by default opened correctly, and the
/// first toggle of any *other* layer produced a config that no longer listed
/// those three in `/OFF`; with `BaseState ON` they all became visible. One
/// toggle silently revealed every layer the author had hidden.
///
/// `zpdf::OcConfig` keeps its `/ON`, `/OFF` and `/BaseState` private, so the
/// base state cannot be read back field-by-field. Instead the *resolved*
/// visibility of every known group is probed through the one public accessor,
/// `group_visible`, and re-expressed as explicit `/ON` + `/OFF` entries — which
/// is what the synthesized config means anyway. `known_groups` must be the
/// document's full optional-content group set; a group missing from it cannot
/// be carried over.
///
/// Build a new `OcConfig` with the user's layer toggles applied on top of `base_oc`.
pub fn apply_oc_overrides(
    base_oc: &zpdf::OcConfig,
    overrides: &std::collections::HashMap<zpdf::ObjectId, bool>,
    known_groups: &[zpdf::ObjectId],
) -> zpdf::OcConfig {
    // With nothing to override, hand back the document's own config untouched.
    // This is also the only path that can preserve the base `/BaseState` value
    // exactly, so it must stay a true pass-through.
    if overrides.is_empty() {
        return base_oc.clone();
    }

    let mut on_ids: Vec<zpdf::ObjectId> = Vec::new();
    let mut off_ids: Vec<zpdf::ObjectId> = Vec::new();

    for &id in known_groups {
        let visible = match overrides.get(&id) {
            Some(&user_choice) => user_choice,
            None => base_oc.group_visible(id),
        };
        if visible {
            on_ids.push(id);
        } else {
            off_ids.push(id);
        }
    }

    on_ids.sort();
    off_ids.sort();

    let format_refs = |ids: &[zpdf::ObjectId]| -> String {
        let mut s = String::new();
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            let _ = write!(s, "{} {} R", id.0, id.1);
        }
        s
    };

    let mut pdf = Vec::with_capacity(512);
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let off1 = pdf.len();
    let obj1 = format!(
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R /OCProperties << /D << /BaseState /ON /ON [{}] /OFF [{}] >> >> >>\nendobj\n",
        format_refs(&on_ids),
        format_refs(&off_ids),
    );
    pdf.extend_from_slice(obj1.as_bytes());

    let off2 = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    let off3 = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>\nendobj\n",
    );

    let xref_pos = pdf.len();
    let trailer = format!(
        "xref\n0 4\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
    );
    pdf.extend_from_slice(trailer.as_bytes());

    if let Ok(pdf_doc) = zpdf::PdfDocument::open(pdf)
        && let Some(oc) = pdf_doc.oc_config()
    {
        oc
    } else {
        base_oc.clone()
    }
}

// PDF field-flags bit for "radio button" (ISO 32000-1 Table 221).
const FF_RADIO: i64 = 1 << 15;

const WHITE_THRESHOLD: u8 = 245;

const BBOX_MARGIN: u32 = 10;

const NO_SHADOW_THRESHOLD: u8 = 230;

/// `/NM` prefix stamped on every annotation this app writes. A re-save strips
/// all annotations carrying this marker before appending the current set, so
/// `Ctrl+S` is idempotent instead of appending a fresh copy on every press.
const PDFBULL_ANNOT_MARKER: &str = "PDFBULL:";

/// Returns true when `obj` is an annotation dictionary previously written by
/// this application (identified by its `/NM` marker).
fn is_pdfbull_annotation(obj: &zpdf::PdfObject) -> bool {
    let Ok(dict) = obj.as_dict() else {
        return false;
    };
    match dict.get("NM") {
        Some(zpdf::PdfObject::String(s)) => {
            String::from_utf8_lossy(&s.0).starts_with(PDFBULL_ANNOT_MARKER)
        }
        Some(zpdf::PdfObject::Name(n)) => n.as_str().starts_with(PDFBULL_ANNOT_MARKER),
        _ => false,
    }
}

/// Upper bound on render keys tracked per document.
///
/// Sized well above what a normal browsing session mints for one document, while
/// still capping the bookkeeping at a few hundred KB per open tab.
const MAX_TRACKED_KEYS_PER_DOC: usize = 512;

pub struct DocumentStore {
    documents: HashMap<DocumentId, PdfDocument>,
    paths: HashMap<DocumentId, String>,
    passwords: HashMap<DocumentId, zeroize::Zeroizing<String>>,
    render_cache: SharedRenderCache,
    /// Base `OcConfig` as decoded from the document (read-only after load).
    oc_configs: HashMap<DocumentId, zpdf::OcConfig>,
    /// Per-document user visibility overrides applied on top of `oc_configs`.
    /// true = force ON, false = force OFF.
    oc_visibility: HashMap<DocumentId, HashMap<zpdf::ObjectId, bool>>,
    /// Every optional-content group id declared by each document, in the order
    /// `/OCProperties /OCGs` lists them.
    ///
    /// `zpdf::OcConfig` keeps its `/ON`, `/OFF` and `/BaseState` private, so the
    /// only way to rebuild a config that preserves the document's own layer
    /// states is to enumerate the groups and probe each one's resolved
    /// visibility. Without this list a toggle would silently reset every layer
    /// the user had not explicitly touched — see [`apply_oc_overrides`].
    oc_groups: HashMap<DocumentId, Vec<zpdf::ObjectId>>,
    /// Persistent per-document image cache to avoid re-decoding streams on every render.
    ///
    /// Bounded by [`DocumentStore::image_cache_bytes`] — see
    /// [`DEFAULT_IMAGE_CACHE_BYTES`] for why an unbounded cache is not usable
    /// here.
    image_caches: HashMap<DocumentId, ImageCache>,
    /// Shared ICC color-transform cache across draws and pages.
    icc_cache: zpdf::IccCache,
    /// Aggregate decoded-image budget applied to every interpreter this store
    /// runs, in bytes.
    image_cache_bytes: u64,
    /// The on-disk revision each loaded document corresponds to. A worker
    /// reopens the file whenever the shared generation moves past this.
    loaded_generations: HashMap<DocumentId, u64>,
    /// Bounded cache of recent `DisplayList` + `FontCache` entries so smooth
    /// zoom re-rasterizes directly without re-interpreting content streams.
    display_list_cache: Vec<DisplayListCacheEntry>,
}

struct DisplayListCacheEntry {
    doc_id: DocumentId,
    page_num: usize,
    rotation: i32,
    oc_hash: u64,
    interpreted_scale: f32,
    display_list: zpdf::DisplayList,
    fonts: zpdf::FontCache,
}

/// Decoded-image budget per open document.
///
/// `zpdf`'s `ParseLimits::default()` sets `max_image_cache_bytes` to **1 GiB**,
/// and `ContentInterpreter::new` always starts from those defaults unless
/// `with_image_cache_limit` is called. Because this store hands the interpreter
/// a *document-lifetime* `ImageCache` (so scrolling does not re-decode the same
/// stream on every frame), the 1 GiB default is a hard ceiling on how much the
/// process will retain per open tab.
///
/// That is wildly disproportionate to the input: a 2 MB scanned PDF holds a
/// few hundred KB of JBIG2/JPEG, but each 300 DPI page decodes to roughly
/// 2480x3508x4 = **35 MB** of RGBA. Scrolling through ~30 pages therefore
/// filled a gigabyte of decoded pixels that was never released until the tab
/// closed — and with the 512 MB page-render cache on top, a 2 MB file cost
/// ~1.5 GB of live allocations.
///
/// 96 MB holds a few pages of high-DPI scans, which is all the re-render path
/// actually benefits from; beyond that, re-decoding is far cheaper than the
/// resident memory.
const DEFAULT_IMAGE_CACHE_BYTES: u64 = 96 * 1024 * 1024;

pub fn create_render_cache(cache_size: u64, max_memory_mb: u64) -> SharedRenderCache {
    let mb = (max_memory_mb * 1024 * 1024) as usize;
    Arc::new(RenderCache::new(
        cache_size as usize,
        if mb == 0 { 512 * 1024 * 1024 } else { mb },
    ))
}

#[derive(Clone, Debug)]
pub struct Bookmark {
    pub title: String,
    pub page_index: Option<usize>,
    pub uri: Option<String>,
    pub depth: usize,
}

impl DocumentStore {
    pub fn new(cache: SharedRenderCache) -> Self {
        Self {
            documents: HashMap::new(),
            paths: HashMap::new(),
            passwords: HashMap::new(),
            render_cache: cache,
            oc_configs: HashMap::new(),
            oc_groups: HashMap::new(),
            oc_visibility: HashMap::new(),
            image_caches: HashMap::new(),
            icc_cache: zpdf::IccCache::new(),
            image_cache_bytes: DEFAULT_IMAGE_CACHE_BYTES,
            loaded_generations: HashMap::new(),
            display_list_cache: Vec::new(),
        }
    }

    /// Which on-disk revision of `doc_id` this worker currently holds.
    pub fn loaded_generation(&self, doc_id: DocumentId) -> Option<u64> {
        self.loaded_generations.get(&doc_id).copied()
    }

    pub fn set_loaded_generation(&mut self, doc_id: DocumentId, generation: u64) {
        self.loaded_generations.insert(doc_id, generation);
    }

    pub fn clear_loaded_generation(&mut self, doc_id: DocumentId) {
        self.loaded_generations.remove(&doc_id);
    }

    /// The aggregate decoded-image budget applied to every interpreter this
    /// store runs. Exposed for tests and diagnostics.
    pub fn image_cache_bytes(&self) -> u64 {
        self.image_cache_bytes
    }

    /// Decoded-image bytes currently retained for `doc_id`.
    ///
    /// The whole point of `image_cache_bytes` is that this stays bounded for
    /// the life of the document rather than growing with every page scrolled
    /// past, so it is worth being able to assert on directly.
    pub fn image_cache_bytes_used(&self, doc_id: DocumentId) -> u64 {
        self.image_caches
            .get(&doc_id)
            .map_or(0, ImageCache::bytes_used)
    }

    pub fn has_document(&self, doc_id: DocumentId) -> bool {
        self.documents.contains_key(&doc_id)
    }

    pub fn doc_id_for_path(&self, path: &str) -> Option<DocumentId> {
        let norm_target = path.replace('\\', "/");
        self.paths.iter().find_map(|(id, p)| {
            let norm_p = p.replace('\\', "/");
            let matches = if cfg!(windows) {
                norm_p.eq_ignore_ascii_case(&norm_target)
            } else {
                norm_p == norm_target
            };
            if matches { Some(*id) } else { None }
        })
    }

    pub fn password_for_path<'a>(&'a self, path: &str) -> &'a [u8] {
        self.doc_id_for_path(path)
            .and_then(|id| self.passwords.get(&id))
            .map(|s| s.as_bytes())
            .unwrap_or(b"")
    }

    pub fn password_for_doc(&self, doc_id: DocumentId) -> &[u8] {
        self.passwords
            .get(&doc_id)
            .map(|s| s.as_bytes())
            .unwrap_or(b"")
    }

    /// Size and `/Rotate` of every page in an already-open document.
    ///
    /// Used after a reload so the view can resize its cards to the new file
    /// (a delete or rotate changes both the page count and the extents) without
    /// re-running the whole open pipeline.
    pub fn page_geometry(&self, doc_id: DocumentId) -> PdfResult<Vec<crate::models::PageInfo>> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let count = doc.page_count();
        let mut pages = Vec::with_capacity(count);
        for i in 0..count {
            match doc.page(i) {
                Ok(page) => {
                    let rect = page.effective_box();
                    let unit = page.user_unit as f32;
                    pages.push(crate::models::PageInfo {
                        width: rect.width() as f32 * unit,
                        height: rect.height() as f32 * unit,
                        rotation: normalize_rotation(page.rotate),
                    });
                }
                Err(_) => pages.push(crate::models::PageInfo {
                    width: 0.0,
                    height: 0.0,
                    rotation: 0,
                }),
            }
        }
        Ok(pages)
    }

    /// Parse `path` and make it available to this worker, without building the
    /// sidebar data (outline, links, signatures, layers…) an [`OpenResult`]
    /// carries.
    ///
    /// Every engine worker holds its own `PdfDocument` (zpdf's document type is
    /// not `Sync`), so a worker that receives its first command for a document
    /// has to load it. That used to run the whole of [`Self::open_document`] —
    /// a walk over every page's annotations for links, every signature against
    /// the OS certificate store, geo and colour-profile scans — only to throw
    /// the result away, and it did so on the path to the first page. This is
    /// the part a worker actually needs.
    ///
    /// The file's bytes come from [`read_document_bytes_shared`], so all
    /// workers parse the same single copy instead of reading the file again.
    ///
    /// [`OpenResult`]: crate::models::OpenResult
    pub fn load_document(
        &mut self,
        path: &str,
        password: Option<&str>,
        doc_id: DocumentId,
    ) -> PdfResult<()> {
        let data = read_document_bytes_shared(path)?;
        // Harden against malformed/malicious PDFs by capping stream and object counts.
        let limits = ParseLimits {
            max_stream_bytes: 256 * 1024 * 1024, // 256 MB per stream
            // `ParseLimits::default()` allows a 1 GiB decoded-image budget and
            // 256 MB of fonts. This document is kept open for the whole session,
            // so those defaults dominate resident memory for small inputs.
            max_image_cache_bytes: DEFAULT_IMAGE_CACHE_BYTES,
            max_font_cache_bytes: 32 * 1024 * 1024,
            ..ParseLimits::default()
        };
        let doc = match PdfDocument::open_with_password_and_limits(
            data,
            password.unwrap_or("").as_bytes(),
            limits,
        ) {
            Ok(mut doc) => {
                // Non-embedded fonts are substituted from the installed system
                // fonts. One provider is shared by every document and worker,
                // so a substitute face is loaded once per process.
                doc.set_font_provider(shared_font_provider());
                doc
            }
            Err(zpdf::Error::WrongPassword | zpdf::Error::PasswordRequired) => {
                return Err(PdfError::PasswordRequired);
            }
            Err(e) => {
                return Err(PdfError::OpenFailed(e.to_string()));
            }
        };

        let oc_config = doc.oc_config();
        if let Some(oc) = &oc_config {
            self.oc_configs.insert(doc_id, oc.clone());
            // Record the full group set so a later visibility toggle can be
            // layered over this document's real states instead of replacing
            // them. Derived from `layers`, which already walks `/OCGs`.
            let layers = Self::extract_layers_internal(&doc, oc_config.as_ref());
            self.oc_groups.insert(
                doc_id,
                layers
                    .iter()
                    .map(|l| zpdf::ObjectId(l.object_id.0, l.object_id.1))
                    .collect(),
            );
        }

        self.documents.insert(doc_id, doc);
        self.paths.insert(doc_id, path.to_string());
        if let Some(pw) = password {
            self.passwords
                .insert(doc_id, zeroize::Zeroizing::new(pw.to_string()));
        }
        self.image_caches.insert(doc_id, ImageCache::new());
        Ok(())
    }

    /// Size and `/Rotate` of every page of a loaded document, as
    /// `(widths, heights, rotations, max_width)`.
    fn page_extents(doc: &PdfDocument) -> (Vec<f32>, Vec<f32>, Vec<i32>, f32) {
        let page_count = doc.page_count();
        let mut heights = Vec::with_capacity(page_count);
        let mut widths = Vec::with_capacity(page_count);
        let mut rotations = Vec::with_capacity(page_count);
        let mut max_width = 0.0;
        for i in 0..page_count {
            if let Ok(page) = doc.page(i) {
                let rect = page.effective_box();
                let user_unit = page.user_unit as f32;
                let w = (rect.width() as f32) * user_unit;
                let h = (rect.height() as f32) * user_unit;
                // Unrotated extents plus the page's own `/Rotate`; see the
                // comment in `open_document`.
                rotations.push(normalize_rotation(page.rotate));
                heights.push(h);
                widths.push(w);
                if w > max_width {
                    max_width = w;
                }
            } else {
                heights.push(0.0);
                widths.push(0.0);
                rotations.push(0);
            }
        }
        (widths, heights, rotations, max_width)
    }

    /// Open a document for the viewer: load it and report only what the first
    /// paint needs — page count, page sizes and rotations.
    ///
    /// The outline, links, signatures, attachments, layers and metadata are
    /// left empty here. The viewer asks for them with `LoadDocumentMeta` and
    /// `GetLinkDestinations` straight after the open, and those run on another
    /// worker *while* the first page renders, rather than in front of it.
    /// [`Self::open_document`] still returns everything in one go for callers
    /// that want it.
    pub fn open_document_for_view(
        &mut self,
        path: &str,
        password: Option<&str>,
        doc_id: DocumentId,
    ) -> PdfResult<crate::models::OpenResult> {
        self.load_document(path, password, doc_id)?;
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let page_count = doc.page_count();
        let (widths, heights, rotations, max_width) = Self::page_extents(doc);
        Ok(crate::models::OpenResult {
            id: doc_id,
            page_count,
            page_heights: heights,
            page_widths: widths,
            max_width,
            page_rotations: rotations,
            outline: Vec::new(),
            links: Vec::new(),
            metadata: crate::models::DocumentMetadata::default(),
            page_labels: Vec::new(),
            is_encrypted: doc.is_encrypted(),
            signatures: Vec::new(),
            attachments: Vec::new(),
            layers: Vec::new(),
            oc_config: self.oc_configs.get(&doc_id).cloned(),
            geo_annotations: Vec::new(),
            color_profile: None,
        })
    }

    pub fn open_document(
        &mut self,
        path: &str,
        password: Option<&str>,
        doc_id: DocumentId,
    ) -> PdfResult<crate::models::OpenResult> {
        self.load_document(path, password, doc_id)?;
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;

        let page_count = doc.page_count();
        let mut heights = Vec::with_capacity(page_count);
        let mut widths = Vec::with_capacity(page_count);
        let mut rotations = Vec::with_capacity(page_count);
        let mut max_width = 0.0;

        for i in 0..page_count {
            if let Ok(page) = doc.page(i) {
                let rect = page.effective_box();
                let user_unit = page.user_unit as f32;
                let w = (rect.width() as f32) * user_unit;
                let h = (rect.height() as f32) * user_unit;
                // Report the **unrotated** extents, and the page's own `/Rotate`
                // alongside them. The canvas applies the rotation itself — it
                // needs `page_rotations` for that — and the overlay transform is
                // only correct when `page_width`/`page_height` are unrotated.
                // Reporting the *laid-out* extents here (as this used to) made
                // the canvas treat a rotated document as already turned, so
                // annotations, search hits and selections were all placed as if
                // the page were upright.
                let rotated = normalize_rotation(page.rotate);
                rotations.push(rotated);
                heights.push(h);
                widths.push(w);
                if w > max_width {
                    max_width = w;
                }
            } else {
                heights.push(0.0);
                widths.push(0.0);
                rotations.push(0);
            }
        }

        let outline = self.get_outline_internal(doc);
        let links = self.extract_links_internal(doc);
        let info = doc.info();
        let xmp = doc.xmp_metadata();
        let metadata = Self::doc_info_to_metadata(info.as_ref(), xmp.as_ref());

        let page_labels_obj = doc.page_labels();
        let page_labels: Vec<String> = (0..page_count)
            .map(|i| {
                page_labels_obj
                    .as_ref()
                    .and_then(|pl| pl.label(i))
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect();
        // Page label styles are not publicly exposed by zpdf's PageLabels API.
        // The label() method already returns the formatted string for each page.
        let is_encrypted = doc.is_encrypted();
        let signatures = Self::extract_signatures_internal(doc);

        let attachments = Self::collect_attachments(doc);

        let oc_config = doc.oc_config();
        let layers = Self::extract_layers_internal(doc, oc_config.as_ref());

        // Feature 4: Extract geospatial annotation metadata
        let geo_annotations = Self::extract_geo_annotations(doc);
        // Feature 5: Extract CMYK/ICC color profile info
        let color_profile = Self::extract_color_profile(doc);

        Ok(crate::models::OpenResult {
            id: doc_id,
            page_count,
            page_heights: heights,
            page_widths: widths,
            max_width,
            page_rotations: rotations,
            outline,
            links,
            metadata,
            page_labels,
            is_encrypted,
            signatures,
            attachments,
            layers,
            oc_config,
            geo_annotations,
            color_profile,
        })
    }

    /// Repoint a document at the file it should be read from and written to.
    ///
    /// [`Self::save_annotations`] and [`Self::apply_redactions`] take their
    /// *source* bytes from `paths` while writing to an explicit `output_path`.
    /// A successful Save-As must therefore move this map too, not only the
    /// worker's shared path map: otherwise the next Ctrl+S reads the original
    /// file and writes it over the Save-As target, silently discarding whatever
    /// that target held.
    pub fn set_document_path(&mut self, doc_id: DocumentId, path: String) {
        self.paths.insert(doc_id, path);
    }

    pub fn load_document_meta(
        &mut self,
        doc_id: DocumentId,
    ) -> PdfResult<crate::models::DocumentMeta> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;

        let outline = self.get_outline_internal(doc);
        let links = self.extract_links_internal(doc);

        let info = doc.info();
        let xmp = doc.xmp_metadata();
        let metadata = Self::doc_info_to_metadata(info.as_ref(), xmp.as_ref());

        let page_count = doc.page_count();
        let page_labels_obj = doc.page_labels();
        let page_labels: Vec<String> = (0..page_count)
            .map(|i| {
                page_labels_obj
                    .as_ref()
                    .and_then(|pl| pl.label(i))
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect();
        let is_encrypted = doc.is_encrypted();
        let signatures = Self::extract_signatures_internal(doc);

        let attachments = Self::collect_attachments(doc);

        let oc_config = doc.oc_config();
        let layers = Self::extract_layers_internal(doc, oc_config.as_ref());

        if let Some(oc) = &oc_config {
            self.oc_configs.insert(doc_id, oc.clone());
            self.oc_groups.insert(
                doc_id,
                layers
                    .iter()
                    .map(|l| zpdf::ObjectId(l.object_id.0, l.object_id.1))
                    .collect(),
            );
        }

        let geo_annotations = Self::extract_geo_annotations(doc);
        let color_profile = Self::extract_color_profile(doc);

        Ok(crate::models::DocumentMeta {
            outline,
            links,
            metadata,
            page_labels,
            is_encrypted,
            signatures,
            attachments,
            layers,
            oc_config,
            geo_annotations,
            color_profile,
        })
    }

    pub fn close_document(&mut self, doc_id: DocumentId) {
        self.documents.remove(&doc_id);
        self.loaded_generations.remove(&doc_id);
        self.paths.remove(&doc_id);
        self.passwords.remove(&doc_id);
        self.oc_configs.remove(&doc_id);
        self.oc_groups.remove(&doc_id);
        self.oc_visibility.remove(&doc_id);
        self.image_caches.remove(&doc_id);
        self.display_list_cache.retain(|e| e.doc_id != doc_id);
        self.render_cache.remove_document(doc_id);
    }

    /// Extract layer information from a document's `OCProperties` dictionary.
    /// Shared by `open_document` and `load_document_meta` to avoid duplication.
    fn extract_layers_internal(
        doc: &PdfDocument,
        oc: Option<&zpdf::OcConfig>,
    ) -> Vec<crate::models::LayerInfo> {
        let Some(oc) = oc else {
            return Vec::new();
        };
        let Ok(root_ref) = doc.file().trailer.get_ref("Root") else {
            return Vec::new();
        };
        let Ok(root) = doc.file().resolve(root_ref) else {
            return Vec::new();
        };
        let Ok(root_dict) = root.as_dict() else {
            return Vec::new();
        };
        let Some(ocp_obj) = root_dict.get("OCProperties") else {
            return Vec::new();
        };
        let resolved_ocp = match ocp_obj {
            zpdf::PdfObject::Ref(r) => doc.file().resolve(*r).ok(),
            other => Some(other.clone()),
        };
        let Some(zpdf::PdfObject::Dict(ocp_dict)) = &resolved_ocp else {
            return Vec::new();
        };
        let Some(ocgs_obj) = ocp_dict.get("OCGs") else {
            return Vec::new();
        };
        let resolved_ocgs = match ocgs_obj {
            zpdf::PdfObject::Ref(r) => doc.file().resolve(*r).ok(),
            other => Some(other.clone()),
        };
        let Some(zpdf::PdfObject::Array(ocgs_arr)) = &resolved_ocgs else {
            return Vec::new();
        };

        let mut layers = Vec::new();
        for item in ocgs_arr {
            if let zpdf::PdfObject::Ref(r) = item
                && let Ok(ocg_obj) = doc.file().resolve(*r)
                && let Ok(ocg_dict) = ocg_obj.as_dict()
            {
                let name_opt = ocg_dict.get("Name").and_then(|n| {
                    let resolved = match n {
                        zpdf::PdfObject::Ref(ref_id) => doc.file().resolve(*ref_id).ok()?,
                        other => other.clone(),
                    };
                    resolved
                        .as_name()
                        .map(ToString::to_string)
                        .or_else(|_| {
                            resolved
                                .as_str()
                                .map(|s| String::from_utf8_lossy(&s.0).to_string())
                        })
                        .ok()
                });
                if let Some(name) = name_opt {
                    let visible = oc.group_visible(*r);
                    layers.push(crate::models::LayerInfo {
                        name,
                        object_id: (r.0, r.1),
                        visible,
                    });
                }
            }
        }
        layers
    }

    pub fn toggle_layer(&mut self, doc_id: DocumentId, object_id: (u32, u16), visible: bool) {
        if self.oc_configs.contains_key(&doc_id) {
            let id = zpdf::ObjectId(object_id.0, object_id.1);
            self.oc_visibility
                .entry(doc_id)
                .or_default()
                .insert(id, visible);

            // Invalidate the render cache for this document across all workers.
            self.display_list_cache.retain(|e| e.doc_id != doc_id);
            self.render_cache.invalidate_document(doc_id);
        }
    }

    fn collect_attachments(doc: &PdfDocument) -> Vec<crate::models::AttachmentInfo> {
        let mut all = doc.embedded_files();
        all.extend(doc.associated_files());
        for p_idx in 0..doc.page_count() {
            if let Ok(page) = doc.page(p_idx) {
                all.extend(doc.page_associated_files(&page));
            }
        }
        let mut seen = std::collections::HashSet::new();
        all.into_iter()
            .filter(|ef| seen.insert((ef.stream.map(|id| (id.0, id.1)), ef.name.clone())))
            .map(|ef| crate::models::AttachmentInfo {
                name: ef.name,
                description: ef.description,
                size: ef.size,
                creation_date: ef.creation_date,
                mod_date: ef.mod_date,
                object_id: ef.stream.map(|id| (id.0, id.1)),
            })
            .collect()
    }

    pub fn get_attachment_bytes(
        &self,
        doc_id: DocumentId,
        object_id: (u32, u16),
    ) -> PdfResult<Vec<u8>> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;

        let mut efs = doc.embedded_files();
        efs.extend(doc.associated_files());
        for p_idx in 0..doc.page_count() {
            if let Ok(page) = doc.page(p_idx) {
                efs.extend(doc.page_associated_files(&page));
            }
        }
        let target_ef = efs
            .iter()
            .find(|ef| ef.stream.map(|id| (id.0, id.1)) == Some(object_id))
            .ok_or_else(|| {
                PdfError::EngineError(EngineErrorKind::Generic("Attachment not found".to_string()))
            })?;

        doc.embedded_file_bytes(target_ef)
            .map_err(|e| PdfError::EngineError(EngineErrorKind::Generic(e.to_string())))
    }

    fn flatten_outline(items: &[zpdf::OutlineItem], out: &mut Vec<Bookmark>, depth: usize) {
        if depth > 100 {
            return;
        }
        for item in items {
            let page_idx = item.dest.as_ref().and_then(|d| d.page);
            out.push(Bookmark {
                title: item.title.clone(),
                page_index: page_idx,
                uri: item.uri.clone(),
                depth,
            });
            Self::flatten_outline(&item.children, out, depth + 1);
        }
    }

    pub fn get_outline_internal(&self, doc: &PdfDocument) -> Vec<Bookmark> {
        let mut bookmarks = Vec::new();
        Self::flatten_outline(&doc.outline(), &mut bookmarks, 0);
        bookmarks
    }

    fn doc_info_to_metadata(
        info: Option<&zpdf::DocInfo>,
        xmp: Option<&zpdf::XmpMetadata>,
    ) -> crate::models::DocumentMetadata {
        let title = xmp
            .and_then(|x| x.title.clone())
            .or_else(|| info.and_then(|i| i.title.clone()));

        let author = xmp
            .and_then(|x| {
                if x.creators.is_empty() {
                    None
                } else {
                    Some(x.creators.join(", "))
                }
            })
            .or_else(|| info.and_then(|i| i.author.clone()));

        let subject = xmp
            .and_then(|x| {
                x.description.clone().or_else(|| {
                    if x.subjects.is_empty() {
                        None
                    } else {
                        Some(x.subjects.join(", "))
                    }
                })
            })
            .or_else(|| info.and_then(|i| i.subject.clone()));

        let keywords = xmp
            .and_then(|x| x.keywords.clone())
            .or_else(|| info.and_then(|i| i.keywords.clone()));

        let creator = xmp
            .and_then(|x| x.creator_tool.clone())
            .or_else(|| info.and_then(|i| i.creator.clone()));

        let producer = xmp
            .and_then(|x| x.producer.clone())
            .or_else(|| info.and_then(|i| i.producer.clone()));

        let creation_date = xmp
            .and_then(|x| x.create_date.clone())
            .or_else(|| info.and_then(|i| i.creation_date.clone()));

        let modification_date = xmp
            .and_then(|x| x.modify_date.clone())
            .or_else(|| info.and_then(|i| i.mod_date.clone()));

        crate::models::DocumentMetadata {
            title,
            author,
            subject,
            keywords,
            creator,
            producer,
            creation_date,
            modification_date,
        }
    }
}
