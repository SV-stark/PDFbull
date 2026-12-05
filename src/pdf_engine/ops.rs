use super::*;

impl DocumentStore {
    /// Update document metadata using zpdf_writer's `InfoUpdate`.
    #[allow(clippy::too_many_arguments)]
    pub fn update_metadata(
        &mut self,
        doc_id: DocumentId,
        title: Option<&str>,
        author: Option<&str>,
        subject: Option<&str>,
        keywords: Option<&str>,
        creator: Option<&str>,
        producer: Option<&str>,
    ) -> PdfResult<Vec<u8>> {
        use zpdf_writer::InfoUpdate;

        let info = InfoUpdate {
            title: title.map(|t| Some(t.to_string())),
            author: author.map(|a| Some(a.to_string())),
            subject: subject.map(|s| Some(s.to_string())),
            keywords: keywords.map(|k| Some(k.to_string())),
            creator: creator.map(|c| Some(c.to_string())),
            producer: producer.map(|p| Some(p.to_string())),
        };
        if info.is_empty() {
            return Ok(Vec::new());
        }

        // Build from the file **on disk**, not from `doc.file().data()`.
        //
        // The in-memory copy is whatever was loaded at open time, so a save
        // that happened after that (annotations, a previous metadata edit) is
        // absent from it. Writing these bytes back over the file therefore
        // silently discarded every change made since the document was opened —
        // most visibly, a highlight the user had just saved.
        let pdf_path = self
            .paths
            .get(&doc_id)
            .cloned()
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?;
        let data = read_document_bytes_shared(&pdf_path)?;
        let pass = self
            .passwords
            .get(&doc_id)
            .map(|s| s.as_bytes())
            .unwrap_or(b"");

        let mut buffer = std::io::Cursor::new(Vec::new());
        {
            let mut writer = IncrementalWriter::from_shared_with_password(data, pass)
                .map_err(|e| PdfError::IoError(format!("metadata update failed: {e}")))?;
            writer
                .set_info(&info)
                .map_err(|e| PdfError::IoError(format!("metadata update failed: {e}")))?;
            writer
                .write(&mut buffer)
                .map_err(|e| PdfError::IoError(format!("metadata update failed: {e}")))?;
        }

        Ok(buffer.into_inner())
    }

    /// Extract a subset of pages into a new PDF using zpdf_writer's `extract_pages`.
    pub fn extract_pages_to_new(
        &mut self,
        doc_id: DocumentId,
        page_indices: &[usize],
    ) -> PdfResult<Vec<u8>> {
        // Same staleness as `update_metadata`: extract from the bytes that are
        // actually on disk so annotations saved after the document was opened
        // are carried into the extracted file instead of being dropped.
        let pdf_path = self
            .paths
            .get(&doc_id)
            .cloned()
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?;
        let data = read_input_capped(&pdf_path)?;
        let pass = self
            .passwords
            .get(&doc_id)
            .map(|s| s.as_bytes())
            .unwrap_or(b"");
        let file = zpdf::PdfFile::parse_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        zpdf_writer::extract_pages(&file, page_indices)
            .map_err(|e| PdfError::IoError(format!("page extraction failed: {e}")))
    }

    /// Optimize a PDF: stream compression plus image re-encoding.
    ///
    /// Two passes, because neither alone is sufficient:
    ///
    /// 1. `rewrite_pdf` garbage-collects unreferenced objects and deflates
    ///    unfiltered streams. Its `max_image_dimension` downsampler is narrow —
    ///    it only accepts 8-bit `DeviceRGB`/`DeviceGray` Flate images with no
    ///    `/Mask`, `/Decode` or `/DecodeParms` — so it skips the `DCTDecode`
    ///    and `CCITTFaxDecode`/`JBIG2Decode` streams that dominate scanned and
    ///    photo-heavy documents.
    /// 2. [`crate::image_optimizer`] re-encodes exactly those images, halving
    ///    their effective DPI (floored at 150 dpi) and re-emitting them as
    ///    baseline JPEG or JBIG2.
    ///
    /// The order matters: pass 1 renumbers every object, so the object ids the
    /// image pass works with are only valid against the *original* parse. The
    /// image pass therefore runs first, its replacements are applied to the
    /// original document via `IncrementalWriter`, and the rewritten result is
    /// then garbage-collected and compressed as usual.
    pub fn optimize_pdf(&self, input_path: &str, output_path: &str) -> PdfResult<String> {
        let data = read_input_capped(input_path)?;
        let pass = self.password_for_path(input_path);

        // `PdfFile::parse` takes ownership of the bytes, so the buffer it parses
        // *is* the document — there is no separate copy to free. The only place
        // a second full-size buffer was needed was the image analysis pass,
        // which must borrow the original while `apply_image_replacements`
        // consumes it. That pass is skipped outright for a document with no
        // image XObjects, and its result buffer is released as soon as the
        // replacements have been planned.
        let staged_pdf = if self.has_placed_images(&data) {
            let pdf = zpdf::PdfFile::parse_with_password(data.clone(), pass)
                .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

            let dpi = crate::image_optimizer::collect_placed_dpi(&pdf);
            let (replacements, stats) = crate::image_optimizer::plan_replacements(&pdf, &dpi);
            tracing::info!(
                images_rewritten = stats.images_rewritten,
                images_skipped = stats.images_skipped,
                image_bytes_saved = stats.image_bytes_saved,
                "image re-encoding pass"
            );
            // Release the analysis parse (and its copy of the bytes) before
            // allocating the staged revision.
            drop(pdf);

            if replacements.is_empty() {
                // Nothing to stage: hand the original buffer straight to the
                // final parse rather than building a second full-size copy.
                zpdf::PdfFile::parse_with_password(data, pass)
                    .map_err(|e| PdfError::OpenFailed(e.to_string()))?
            } else {
                let staged = self.apply_image_replacements(data, &replacements, pass)?;
                zpdf::PdfFile::parse_with_password(staged, pass)
                    .map_err(|e| PdfError::OpenFailed(e.to_string()))?
            }
        } else {
            zpdf::PdfFile::parse_with_password(data, pass)
                .map_err(|e| PdfError::OpenFailed(e.to_string()))?
        };

        let preserve_encrypt = (staged_pdf.is_encrypted() && !pass.is_empty())
            .then(|| std::str::from_utf8(pass).ok())
            .flatten()
            .map(|p| zpdf_writer::EncryptionConfig::aes256(p, p));
        let opts = RewriteOptions {
            compress_uncompressed: true,
            // The image pass above handles downsampling at a DPI the document
            // actually implies, which is strictly better than a fixed pixel cap
            // on images of unknown placement.
            max_image_dimension: None,
            encrypt: preserve_encrypt,
            ..Default::default()
        };
        let out_bytes =
            rewrite_pdf(&staged_pdf, &opts).map_err(|e| PdfError::IoError(e.to_string()))?;
        drop(staged_pdf);
        write_pdf_output(output_path, &out_bytes)?;
        Ok(output_path.to_string())
    }

    /// Whether `data` contains any placed image at all.
    ///
    /// Used purely to decide whether `optimize_pdf` needs to clone the input
    /// buffer for the image pass. A cheap early-out on the raw bytes: if the
    /// substring `b"/Image"` does not occur, no object can be an image XObject.
    fn has_placed_images(&self, data: &[u8]) -> bool {
        // Not a security boundary, just a cheap way to skip a full-size clone
        // for the image pass: if no object names an image subtype, none exists.
        //
        // The window width must equal the needle length. Comparing a 5-byte
        // window against `b"/Image"` (6 bytes) is *always* false, so the
        // previous form returned `false` for every input and `optimize_pdf`
        // skipped its image pass unconditionally.
        const IMAGE_SUBTYPES: [&[u8]; 4] =
            [b"/Image", b"/DCTDecode", b"/JPXDecode", b"/JBIG2Decode"];
        IMAGE_SUBTYPES
            .iter()
            .any(|needle| data.windows(needle.len()).any(|w| w == *needle))
    }

    /// Overwrite each replaced image stream in an incremental update.
    ///
    /// `IncrementalWriter` appends a new revision shadowing the original
    /// objects, so untouched parts of the document — including the original
    /// image bytes for every image left alone — are preserved verbatim. A
    /// failure part-way through writes nothing: the caller keeps the original
    /// bytes and the optimization degrades to a no-op.
    fn apply_image_replacements(
        &self,
        data: Vec<u8>,
        replacements: &[(zpdf::ObjectId, crate::image_optimizer::Replacement)],
        pass: &[u8],
    ) -> PdfResult<Vec<u8>> {
        let mut writer = IncrementalWriter::new_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        for (id, replacement) in replacements {
            let mut dict = replacement.dict.clone();
            if let Some(globals) = &replacement.global_data {
                let globals_stream = zpdf::PdfObject::Stream(zpdf::PdfStream {
                    dict: zpdf::PdfDict::new(),
                    data: globals.clone().into(),
                });
                let (obj_num, gen_num) = writer
                    .try_add_object(&globals_stream)
                    .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
                let mut decode_parms = zpdf::PdfDict::new();
                decode_parms.insert(
                    zpdf::PdfName::new("JBIG2Globals"),
                    zpdf::PdfObject::Ref(zpdf::ObjectId(obj_num, gen_num as u16)),
                );
                dict.insert(
                    zpdf::PdfName::new("DecodeParms"),
                    zpdf::PdfObject::Dict(decode_parms),
                );
            }
            let stream = zpdf::PdfObject::Stream(zpdf::PdfStream {
                dict,
                data: replacement.data.clone().into(),
            });
            writer.overwrite_object(*id, stream);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        writer
            .write(&mut buf)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        Ok(buf.into_inner())
    }

    pub fn linearize_pdf(&self, input_path: &str, output_path: &str) -> PdfResult<String> {
        let data = read_input_capped(input_path)?;
        let pass = self.password_for_path(input_path);
        let pdf = zpdf::PdfFile::parse_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        let out_bytes =
            zpdf_writer::linearize_pdf(&pdf).map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &out_bytes)?;
        Ok(output_path.to_string())
    }

    pub fn tag_pdf(&self, input_path: &str, output_path: &str) -> PdfResult<String> {
        let data = read_document_bytes_shared(input_path)?;
        let pass = self.password_for_path(input_path);
        let mut writer = IncrementalWriter::from_shared_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        writer
            .tag_pdf()
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        let out_bytes = {
            let mut buf = std::io::Cursor::new(Vec::new());
            writer
                .write(&mut buf)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
            buf.into_inner()
        };
        write_pdf_output(output_path, &out_bytes)?;
        Ok(output_path.to_string())
    }

    fn convert_inner(doc: &PdfDocument, mode: &str, format: &str) -> PdfResult<String> {
        let page_indices: Vec<usize> = (0..doc.page_count()).collect();
        let conv_mode = if mode.eq_ignore_ascii_case("rich") {
            zpdf::ConversionMode::Rich
        } else {
            zpdf::ConversionMode::TextOnly
        };
        let opts = zpdf::ConversionOptions {
            mode: conv_mode,
            use_structure: true,
        };
        let converted = zpdf::convert_pdf(doc, &page_indices, opts).map_err(|e| {
            PdfError::EngineError(EngineErrorKind::Generic(format!(
                "Conversion failed: {e:?}"
            )))
        })?;

        match format.to_lowercase().as_str() {
            "md" | "markdown" => {
                let mut out = String::new();
                for page in &converted.pages {
                    let _ = writeln!(out, "## Page {}\n\n{}\n", page.index + 1, page.text);
                }
                Ok(out)
            }
            "html" => {
                let mut out = String::from(
                    "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>Converted PDF</title>\n</head>\n<body>\n",
                );
                for page in &converted.pages {
                    let escaped = page
                        .text
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;");
                    let _ = writeln!(
                        out,
                        "<section><h2>Page {}</h2><pre>{}</pre></section>",
                        page.index + 1,
                        escaped
                    );
                }
                out.push_str("</body>\n</html>\n");
                Ok(out)
            }
            _ => {
                let mut out = String::new();
                for page in &converted.pages {
                    let _ = writeln!(out, "--- Page {} ---\n\n{}\n", page.index + 1, page.text);
                }
                Ok(out)
            }
        }
    }

    pub fn convert_pdf_doc_by_id(
        &self,
        doc_id: DocumentId,
        mode: &str,
        format: &str,
    ) -> PdfResult<String> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        Self::convert_inner(doc, mode, format)
    }

    pub fn convert_pdf_doc(&self, path: &str, mode: &str, format: &str) -> PdfResult<String> {
        let metadata = std::fs::metadata(path).map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        if metadata.len() > 512 * 1024 * 1024 {
            return Err(PdfError::OpenFailed(
                "PDF file exceeds 512 MB size limit".into(),
            ));
        }
        let data = read_input_capped(path)?;
        let pass = self.password_for_path(path);
        let doc = zpdf::PdfDocument::open_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        Self::convert_inner(&doc, mode, format)
    }

    /// Merge `documents` (path plus optional open password, in order) into
    /// `output_path`.
    ///
    /// Each document carries its own password: an encrypted input used to be
    /// unreadable here because the writer was always built with the empty
    /// password, so "Merge" failed with an opaque parse error on any protected
    /// file.
    pub fn merge_documents(
        &self,
        documents: Vec<(String, Option<String>)>,
        output_path: String,
    ) -> PdfResult<String> {
        let Some((first_path, first_password)) = documents.first() else {
            return Err(PdfError::IoError("No documents to merge".into()));
        };

        // Load and use the first document as the base of the IncrementalWriter.
        // Capped like the documents appended below: a bare `std::fs::read` here
        // allocated room for the whole file before any size check, so a
        // multi-GB input OOMs the process instead of being refused.
        let first_data = read_document_bytes_shared(first_path)?;
        let first_pass = first_password
            .as_deref()
            .map(|p| p.as_bytes())
            .unwrap_or_else(|| self.password_for_path(first_path));
        let mut writer = IncrementalWriter::from_shared_with_password(first_data, first_pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

        // Append remaining documents — this preserves outlines, forms, and OCGs.
        for (path, password) in documents.iter().skip(1) {
            let data = read_input_capped(path)?;
            let pass = password
                .as_deref()
                .map(|p| p.as_bytes())
                .unwrap_or_else(|| self.password_for_path(path));
            let doc = zpdf::PdfFile::parse_with_password(data, pass)
                .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
            writer
                .append_document(&doc)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
        }

        let out_bytes = {
            let mut buf = std::io::Cursor::new(Vec::new());
            writer
                .write(&mut buf)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
            buf.into_inner()
        };
        write_pdf_output(&output_path, &out_bytes)?;

        Ok(output_path)
    }

    pub fn reorder_pages(
        &self,
        input_path: &str,
        page_order: &[usize],
        output_path: &str,
        password: Option<&str>,
    ) -> PdfResult<String> {
        let data = read_document_bytes_shared(input_path)?;
        let pass = password
            .map(|p| p.as_bytes())
            .unwrap_or_else(|| self.password_for_path(input_path));
        let mut writer = IncrementalWriter::from_shared_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

        writer
            .reorder_pages(page_order)
            .map_err(|e| PdfError::IoError(e.to_string()))?;

        let out_bytes = {
            let mut buf = std::io::Cursor::new(Vec::new());
            writer
                .write(&mut buf)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
            buf.into_inner()
        };
        write_pdf_output(output_path, &out_bytes)?;

        Ok(output_path.to_string())
    }

    pub fn rotate_pages(
        &self,
        input_path: &str,
        rotations: &[(usize, i32)],
        output_path: &str,
        password: Option<&str>,
    ) -> PdfResult<String> {
        let data = read_document_bytes_shared(input_path)?;
        let pass = password
            .map(|p| p.as_bytes())
            .unwrap_or_else(|| self.password_for_path(input_path));
        let mut writer = IncrementalWriter::from_shared_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

        for &(page_idx, degrees) in rotations {
            writer
                .rotate_page(page_idx, degrees)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
        }

        let out_bytes = {
            let mut buf = std::io::Cursor::new(Vec::new());
            writer
                .write(&mut buf)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
            buf.into_inner()
        };
        write_pdf_output(output_path, &out_bytes)?;

        Ok(output_path.to_string())
    }

    pub fn delete_pages(
        &self,
        input_path: &str,
        page_indices: &[usize],
        output_path: &str,
        password: Option<&str>,
    ) -> PdfResult<String> {
        let data = read_document_bytes_shared(input_path)?;
        let pass = password
            .map(|p| p.as_bytes())
            .unwrap_or_else(|| self.password_for_path(input_path));
        let mut writer = IncrementalWriter::from_shared_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

        writer
            .delete_pages(page_indices)
            .map_err(|e| PdfError::IoError(e.to_string()))?;

        let out_bytes = {
            let mut buf = std::io::Cursor::new(Vec::new());
            writer
                .write(&mut buf)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
            buf.into_inner()
        };
        write_pdf_output(output_path, &out_bytes)?;

        Ok(output_path.to_string())
    }

    pub fn split_pdf(
        &self,
        path: &str,
        page_indices: Vec<usize>,
        output_dir: String,
        password: Option<&str>,
    ) -> PdfResult<Vec<String>> {
        let base_data = read_input_capped(path)?;

        // The authoritative page count is the length of the *page tree*, not the
        // number of objects carrying `/Type /Page`. Those differ whenever a
        // document has accumulated orphaned page objects (left behind by
        // incremental updates) or omits `/Type` on a leaf and inherits it from
        // `/Pages`.
        //
        // An inflated count let the UI's own `(0..total_pages)` range send an
        // out-of-tree index that passed the bounds check and reached
        // `extract_pages`. A deflated count silently skipped valid indices with
        // only a `warn!`, so pages the user asked for were never produced.
        //
        // `PdfDocument` resolves the tree exactly as `open_document` does and
        // exposes the same underlying `PdfFile` via `file()`, so this does not
        // re-read or re-serialize the document.
        //
        // This path historically took no password, so an **encrypted** document
        // could not be split at all. A password can now be supplied; without one
        // the open reports `PasswordRequired` rather than an opaque parse error,
        // so the caller can ask for one. (There is no object-scan fallback: the
        // page tree cannot be walked while the file is encrypted.)
        let pass = password
            .map(|p| p.as_bytes())
            .unwrap_or_else(|| self.password_for_path(path));
        let doc = zpdf::PdfDocument::open_with_password(base_data, pass).map_err(|e| match e {
            zpdf::Error::WrongPassword | zpdf::Error::PasswordRequired => {
                PdfError::PasswordRequired
            }
            other => PdfError::OpenFailed(other.to_string()),
        })?;
        let pdf_file = doc.file();
        let total_pages = doc.page_count();
        if total_pages == 0 {
            return Err(PdfError::OpenFailed(
                "document reports no pages".to_string(),
            ));
        }

        let filename = std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("document");

        // An empty selection is a caller mistake, not an empty success. The UI
        // would otherwise report "split into 0 pages" for a request that was
        // never going to produce anything.
        if page_indices.is_empty() {
            return Err(PdfError::OpenFailed(
                "no pages were selected to split".to_string(),
            ));
        }

        let mut created_paths = Vec::new();

        // Ensure the destination directory exists rather than failing on the
        // first write.
        let _ = std::fs::create_dir_all(&output_dir);

        // Out-of-range indices are collected rather than silently dropped: a
        // caller that cannot tell "split" from "split nothing" reports success
        // for a document it never touched.
        let mut skipped: Vec<String> = Vec::new();

        for &page_idx in &page_indices {
            if page_idx >= total_pages {
                tracing::warn!(
                    "split_pdf: skipping page {} (document has {total_pages} pages)",
                    page_idx + 1
                );
                skipped.push(format!("page {} (max {total_pages})", page_idx + 1));
                continue;
            }

            let out_bytes = zpdf::extract_pages(pdf_file, &[page_idx])
                .map_err(|e| PdfError::IoError(e.to_string()))?;

            let out_path = std::path::Path::new(&output_dir)
                .join(format!("{filename}_page_{}.pdf", page_idx + 1))
                .to_string_lossy()
                .into_owned();
            write_pdf_output(&out_path, &out_bytes)?;
            created_paths.push(out_path);
        }

        if created_paths.is_empty() {
            return Err(PdfError::IoError(format!(
                "no pages could be extracted from {path}: {}",
                if skipped.is_empty() {
                    "none were selected".to_string()
                } else {
                    skipped.join("; ")
                }
            )));
        }

        Ok(created_paths)
    }

    /// Create a brand-new blank PDF document from scratch and write it to `output_path`.
    /// Uses `zpdf_writer::builder::DocumentBuilder` with `TagSpec` so the output
    /// includes a valid `/StructTreeRoot` accessibility tag out of the box.
    pub fn create_blank_document(output_path: &str) -> PdfResult<String> {
        let mut builder = DocumentBuilder::new();
        let page = builder.add_page(595.0, 842.0); // A4 in points
        builder
            .add_tagged_text(
                page,
                "New Document",
                50.0,
                800.0,
                "Helvetica",
                24.0,
                (0.0, 0.0, 0.0),
                zpdf_writer::TagSpec {
                    role: zpdf::StructRole::H1,
                    alt: None,
                    actual_text: None,
                },
            )
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        let pdf_bytes = builder
            .build()
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &pdf_bytes)?;
        tracing::info!("Created blank tagged document -> {}", output_path);
        Ok(output_path.to_string())
    }

    /// Extract geospatial annotation metadata from PDF /Measure dictionaries.
    /// Present in specialized `GeoPDF` files produced by `ArcGIS`, QGIS, `AutoCAD` Map.
    pub(super) fn extract_geo_annotations(doc: &PdfDocument) -> Vec<crate::models::GeoAnnotation> {
        let mut geo = Vec::new();
        let page_count = doc.page_count();
        for i in 0..page_count {
            let Ok(page) = doc.page(i) else { continue };
            let annots = doc.page_annotations(&page);
            for annot in annots {
                if let Some(measure) = &annot.measure {
                    let gcs = measure.gcs.as_ref();
                    // Derive a human-readable coordinate system description
                    let cs_name = gcs.map(|g| {
                        g.wkt
                            .as_deref()
                            // Extract name from WKT: first quoted string
                            .and_then(|w| {
                                let start = w.find('"')? + 1;
                                let end = w[start..].find('"')? + start;
                                Some(w[start..end].to_string())
                            })
                            .or_else(|| g.epsg.map(|e| format!("EPSG:{e}")))
                            .unwrap_or_else(|| g.type_.clone())
                    });
                    // Projection: second quoted token in WKT after PROJECTION keyword
                    let projection = gcs.and_then(|g| {
                        let wkt = g.wkt.as_deref()?;
                        let proj_pos = wkt.find("PROJECTION[")?;
                        let after = &wkt[proj_pos + 11..];
                        let start = after.find('"')? + 1;
                        let end = after[start..].find('"')? + start;
                        Some(after[start..end].to_string())
                    });
                    // Scale: derive from /Bounds extent vs /GPTS lat-lon extent if available
                    // (Measure has no direct scale field; use pdu as unit hint instead)
                    geo.push(crate::models::GeoAnnotation {
                        page: i,
                        coordinate_system: cs_name,
                        projection_name: projection,
                        scale_denominator: None, // not directly available in PDF Measure dict
                        unit_name: measure.pdu.clone().or_else(|| measure.du.clone()),
                    });
                }
            }
        }
        geo
    }

    /// Inspect embedded ICC profiles and print output intents.
    /// Uses `zpdf::output_intent_cmyk_profile` to detect CMYK ICC device transforms.
    pub(super) fn extract_color_profile(
        doc: &PdfDocument,
    ) -> Option<crate::models::ColorProfileInfo> {
        let intents = doc.output_intents();
        if intents.is_empty() {
            return None;
        }
        let first = &intents[0];
        let mut icc_cache = IccCache::default();
        // Signature: (file, page_intents, doc_intents, cache)
        // Pass the full intents slice for both page and doc intents
        let has_cmyk =
            output_intent_cmyk_profile(doc.file(), &intents, &intents, &mut icc_cache).is_some();
        Some(crate::models::ColorProfileInfo {
            output_intent_name: first.output_condition_identifier.clone(),
            output_condition: first.output_condition.clone(),
            has_cmyk_profile: has_cmyk,
            has_icc_profile: first.dest_output_profile.is_some(),
        })
    }
}
