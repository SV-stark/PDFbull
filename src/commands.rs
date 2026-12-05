use crate::models::{
    Annotation, DetectedTable, DocumentId, DocumentMeta, FormField, OpenResult, PdfResult,
    RenderResult, SearchResultItem, TextItem,
};
use crate::pdf_engine::RenderOptions;
use tokio::sync::oneshot;

/// Engine work queue. `Open` carries the document password, so `Debug` is
/// implemented by hand (see below) rather than derived — a derived `Debug`
/// would print the secret into any `tracing::debug!("{:?}", cmd)` we ever add.
pub enum PdfCommand {
    Open(
        String,
        Option<zeroize::Zeroizing<String>>,
        DocumentId,
        oneshot::Sender<PdfResult<OpenResult>>,
    ),
    Render(
        DocumentId,
        usize,
        RenderOptions,
        oneshot::Sender<PdfResult<RenderResult>>,
    ),
    RenderThumbnail(
        DocumentId,
        usize,
        f32,
        i32,
        oneshot::Sender<PdfResult<RenderResult>>,
    ),
    Close(DocumentId),
    ExtractText(DocumentId, usize, oneshot::Sender<PdfResult<String>>),
    /// Reading-order text for a page, with a flag saying whether the
    /// document's structure tree actually drove the ordering.
    ExtractAccessibleText(
        DocumentId,
        usize,
        oneshot::Sender<PdfResult<crate::models::AccessibleTextResult>>,
    ),
    /// Every link annotation with its resolved destination and declared view.
    GetLinkDestinations(
        DocumentId,
        oneshot::Sender<PdfResult<Vec<crate::models::LinkDestinationInfo>>>,
    ),
    GetTextItems(DocumentId, usize, oneshot::Sender<PdfResult<Vec<TextItem>>>),
    LoadDocumentMeta(DocumentId, oneshot::Sender<PdfResult<DocumentMeta>>),
    Search(
        DocumentId,
        String,
        oneshot::Sender<PdfResult<Vec<SearchResultItem>>>,
    ),
    SaveAnnotations(
        DocumentId,
        Vec<Annotation>,
        oneshot::Sender<PdfResult<String>>,
    ),
    /// Permanently burn the `AnnotationStyle::Redact` boxes into the file.
    ///
    /// Destructive and irreversible: `apply_redactions` rewrites the document
    /// so the original content stream is not recoverable from the output.
    ApplyRedactions(
        DocumentId,
        Vec<Annotation>,
        oneshot::Sender<PdfResult<String>>,
    ),
    /// Tell the engine that the file behind `doc_id` changed on disk, so every
    /// worker drops its in-memory copy and reopens it on next use.
    ///
    /// Handled by the forwarder (it bumps a shared generation counter) rather
    /// than by a worker, which is what makes it race-free: a worker reloads
    /// whenever the generation it loaded no longer matches the shared one.
    Reload(DocumentId),
    /// Page count, per-page size and `/Rotate`, read after a reload.
    GetPageGeometry(
        DocumentId,
        oneshot::Sender<PdfResult<Vec<crate::models::PageInfo>>>,
    ),
    LoadAnnotations(
        DocumentId,
        String,
        oneshot::Sender<PdfResult<Vec<Annotation>>>,
    ),
    ExportImage(DocumentId, usize, f32, oneshot::Sender<PdfResult<Vec<u8>>>),
    ExportImageWithOptions {
        doc_id: DocumentId,
        page_num: usize,
        scale: f32,
        use_zopfli: bool,
        tx: oneshot::Sender<PdfResult<Vec<u8>>>,
    },
    ExportImages(
        DocumentId,
        Vec<usize>,
        f32,
        String,
        oneshot::Sender<PdfResult<Vec<String>>>,
    ),
    ExtractAllImages(DocumentId, String, oneshot::Sender<PdfResult<usize>>),
    ExportPdf(
        DocumentId,
        String,
        Vec<Annotation>,
        oneshot::Sender<PdfResult<String>>,
    ),
    // New features
    UpdateMetadata(
        DocumentId,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        oneshot::Sender<PdfResult<Vec<u8>>>,
    ),
    ExtractPages(DocumentId, Vec<usize>, oneshot::Sender<PdfResult<Vec<u8>>>),
    Merge(Vec<String>, String, oneshot::Sender<PdfResult<String>>),
    Split(
        String,
        Vec<usize>,
        String,
        oneshot::Sender<PdfResult<Vec<String>>>,
    ),
    GetFormFields(String, oneshot::Sender<PdfResult<Vec<FormField>>>),
    FillForm(
        String,
        Vec<FormField>,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    PrintPdf(String, Option<String>, oneshot::Sender<PdfResult<()>>),
    ListPrinters(oneshot::Sender<PdfResult<Vec<String>>>),
    AddWatermark(String, String, String, oneshot::Sender<PdfResult<String>>),
    AddHeaderFooter(
        String,
        String,
        String,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    Optimize(String, String, oneshot::Sender<PdfResult<String>>),
    ReorderPages(
        String,
        Vec<usize>,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    ToggleLayer(DocumentId, (u32, u16), bool),
    GetAttachmentBytes(DocumentId, (u32, u16), oneshot::Sender<PdfResult<Vec<u8>>>),
    DetectTables(
        DocumentId,
        usize,
        oneshot::Sender<PdfResult<Vec<DetectedTable>>>,
    ),
    DetectTablesPlain(
        DocumentId,
        usize,
        oneshot::Sender<PdfResult<Vec<DetectedTable>>>,
    ),
    EncryptPdf(
        String,
        String,
        zeroize::Zeroizing<String>,
        zeroize::Zeroizing<String>,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    EncryptPdfWithPermissions {
        input_path: String,
        output_path: String,
        user_pass: zeroize::Zeroizing<String>,
        owner_pass: zeroize::Zeroizing<String>,
        algorithm: String,
        permissions: crate::models::EncryptionPermissions,
        tx: oneshot::Sender<PdfResult<String>>,
    },
    ConvertToPdfa {
        input_path: String,
        output_path: String,
        profile: String,
        tx: oneshot::Sender<PdfResult<String>>,
    },
    DecryptPdf(String, String, oneshot::Sender<PdfResult<String>>),
    LinearizePdf(String, String, oneshot::Sender<PdfResult<String>>),
    ValidateConformance(
        String,
        String,
        oneshot::Sender<PdfResult<crate::models::ConformanceReport>>,
    ),
    VerifySignatureTrust(
        DocumentId,
        Vec<u8>,
        oneshot::Sender<PdfResult<Vec<crate::models::SigTrustResult>>>,
    ),
    ConvertPdf(
        DocumentId,
        String,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    /// Feature 1: Create a blank PDF from scratch using `DocumentBuilder`.
    /// args: `output_path`, tx
    CreateBlankDocument(String, oneshot::Sender<PdfResult<String>>),
    /// Feature 2: Apply a cryptographic PKCS#12 digital signature to a document.
    /// args: `doc_id`, `cert_path` (.p12/.pfx), `output_path`, tx
    SignDocumentWithCert(
        DocumentId,
        String,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    SignDocumentWithOptions {
        doc_id: DocumentId,
        cert_path: String,
        output_path: String,
        visible: bool,
        pades: bool,
        reason: Option<String>,
        location: Option<String>,
        tsa_url: Option<String>,
        tx: oneshot::Sender<PdfResult<String>>,
    },
    /// Feature 3: Overlay a rubber-stamp annotation onto a page.
    /// args: `doc_id`, `page_num` (0-based), `stamp_label`, `output_path`, tx
    ApplyStamp(
        DocumentId,
        usize,
        String,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    /// Overlay an image stamp (PNG/JPEG/WebP/BMP) onto a page using `zpdf_writer::StampImage`.
    ApplyImageStamp {
        doc_id: DocumentId,
        page_num: usize,
        image_path: String,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        output_path: String,
        tx: oneshot::Sender<PdfResult<String>>,
    },
    /// Feature 6: OCR text recognition for scanned pages.
    /// args: `doc_id`, `page_num` (0-based), `script`, tx
    OcrPage(
        DocumentId,
        usize,
        crate::ocr::OcrScript,
        oneshot::Sender<PdfResult<crate::ocr::OcrPageResult>>,
    ),
    RotatePages(
        String,
        Vec<(usize, i32)>,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    DeletePages(
        String,
        Vec<usize>,
        String,
        oneshot::Sender<PdfResult<String>>,
    ),
    ExportSvg(DocumentId, usize, oneshot::Sender<PdfResult<String>>),
}

impl std::fmt::Debug for PdfCommand {
    /// Renders the variant name only, and never the `Open` password.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Open(..) => "Open",
            Self::Render(..) => "Render",
            Self::RenderThumbnail(..) => "RenderThumbnail",
            Self::Close(_) => "Close",
            Self::ExtractText(..) => "ExtractText",
            Self::ExtractAccessibleText(..) => "ExtractAccessibleText",
            Self::GetLinkDestinations(..) => "GetLinkDestinations",
            Self::GetTextItems(..) => "GetTextItems",
            Self::LoadDocumentMeta(..) => "LoadDocumentMeta",
            Self::Search(..) => "Search",
            Self::SaveAnnotations(..) => "SaveAnnotations",
            Self::ApplyRedactions(..) => "ApplyRedactions",
            Self::Reload(_) => "Reload",
            Self::GetPageGeometry(..) => "GetPageGeometry",
            Self::LoadAnnotations(..) => "LoadAnnotations",
            Self::ExportImage(..) => "ExportImage",
            Self::ExportImageWithOptions { .. } => "ExportImageWithOptions",
            Self::ExportImages(..) => "ExportImages",
            Self::ExtractAllImages(..) => "ExtractAllImages",
            Self::ExportPdf(..) => "ExportPdf",
            Self::Merge(..) => "Merge",
            Self::Split(..) => "Split",
            Self::GetFormFields(..) => "GetFormFields",
            Self::FillForm(..) => "FillForm",
            Self::PrintPdf(..) => "PrintPdf",
            Self::ListPrinters(_) => "ListPrinters",
            Self::AddWatermark(..) => "AddWatermark",
            Self::AddHeaderFooter(..) => "AddHeaderFooter",
            Self::Optimize(..) => "Optimize",
            Self::ReorderPages(..) => "ReorderPages",
            Self::ToggleLayer(..) => "ToggleLayer",
            Self::GetAttachmentBytes(..) => "GetAttachmentBytes",
            Self::DetectTables(..) => "DetectTables",
            Self::DetectTablesPlain(..) => "DetectTablesPlain",
            Self::EncryptPdf(..) => "EncryptPdf",
            Self::EncryptPdfWithPermissions { .. } => "EncryptPdfWithPermissions",
            Self::ConvertToPdfa { .. } => "ConvertToPdfa",
            Self::DecryptPdf(..) => "DecryptPdf",
            Self::LinearizePdf(..) => "LinearizePdf",
            Self::ValidateConformance(..) => "ValidateConformance",
            Self::VerifySignatureTrust(..) => "VerifySignatureTrust",
            Self::ConvertPdf(..) => "ConvertPdf",
            Self::CreateBlankDocument(..) => "CreateBlankDocument",
            Self::SignDocumentWithCert(..) => "SignDocumentWithCert",
            Self::SignDocumentWithOptions { .. } => "SignDocumentWithOptions",
            Self::ApplyStamp(..) => "ApplyStamp",
            Self::ApplyImageStamp { .. } => "ApplyImageStamp",
            Self::OcrPage(..) => "OcrPage",
            Self::UpdateMetadata(..) => "UpdateMetadata",
            Self::ExtractPages(..) => "ExtractPages",
            Self::RotatePages(..) => "RotatePages",
            Self::DeletePages(..) => "DeletePages",
            Self::ExportSvg(..) => "ExportSvg",
        };
        f.write_str(name)
    }
}
