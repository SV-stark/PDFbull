use super::*;

type OcrEngineCache = std::sync::Mutex<Option<(crate::ocr::OcrScript, Arc<ocrs::OcrEngine>)>>;

static OCR_ENGINE_CACHE: std::sync::LazyLock<OcrEngineCache> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

fn get_or_load_ocr_engine(script: crate::ocr::OcrScript) -> PdfResult<Arc<ocrs::OcrEngine>> {
    if let Ok(guard) = OCR_ENGINE_CACHE.lock()
        && let Some((cached_script, engine)) = guard.as_ref()
        && *cached_script == script
    {
        return Ok(engine.clone());
    }

    let detection_model = crate::ocr::load_detection_model().map_err(|e| {
        PdfError::EngineError(EngineErrorKind::Generic(format!(
            "Failed to load OCR detection model: {e}"
        )))
    })?;
    let recognition_model = crate::ocr::load_recognition_model_for(script).map_err(|e| {
        PdfError::EngineError(EngineErrorKind::Generic(format!(
            "Failed to load OCR recognition model: {e}"
        )))
    })?;
    let alphabet = crate::ocr::load_alphabet();

    let engine = ocrs::OcrEngine::new(ocrs::OcrEngineParams {
        detection_model: Some(detection_model),
        recognition_model: Some(recognition_model),
        alphabet,
        ..Default::default()
    })
    .map_err(|e| {
        PdfError::EngineError(EngineErrorKind::Generic(format!(
            "Failed to initialize OCR engine: {e}"
        )))
    })?;

    let arc_engine = Arc::new(engine);
    if let Ok(mut guard) = OCR_ENGINE_CACHE.lock() {
        *guard = Some((script, arc_engine.clone()));
    }

    Ok(arc_engine)
}

impl DocumentStore {
    pub(super) fn extract_links_internal(&self, doc: &PdfDocument) -> Vec<Hyperlink> {
        let mut all_links = Vec::new();
        let page_count = doc.page_count();

        for i in 0..page_count {
            if let Ok(page) = doc.page(i) {
                let uu = if page.user_unit.is_finite() && page.user_unit > 0.0 {
                    page.user_unit
                } else {
                    1.0
                };
                let eff_box =
                    scaled_effective_box(page.effective_box(), page.user_unit).normalize();
                let annots = doc.page_annotations(&page);
                for annot in annots {
                    if annot.subtype == "Link" {
                        let rect = annot.rect.normalize();
                        let url = annot.uri.clone();
                        let dest = annot.dest.as_ref().and_then(|d| d.page);
                        if url.is_some() || dest.is_some() {
                            all_links.push(Hyperlink {
                                page: i,
                                bounds: (
                                    (rect.x0 * uu - eff_box.x0) as f32,
                                    (eff_box.y1 - rect.y1 * uu) as f32,
                                    (rect.width() * uu) as f32,
                                    (rect.height() * uu) as f32,
                                ),
                                url,
                                destination_page: dest,
                            });
                        }
                    }
                }
            }
        }
        all_links
    }

    /// Extract reading-order text using zpdf's `struct_ordered_text`, which
    /// follows the PDF tagged-structure tree. Falls back to plain
    /// `spans_to_text` for untagged documents.
    ///
    /// The returned flag says which path produced the text — a caller must not
    /// present the fallback as if the document were tagged.
    pub fn extract_accessible_text(
        &self,
        doc_id: DocumentId,
        page_num: usize,
    ) -> PdfResult<crate::models::AccessibleTextResult> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let page = doc
            .page(page_num)
            .map_err(|_| PdfError::PageNotFound(page_num))?;
        let mut fonts = doc.load_page_fonts(&page);
        let (content, _) = doc
            .page_content_with_diagnostics(&page)
            .map_err(|e| PdfError::SearchError(e.to_string()))?;

        let mut spans = Vec::new();
        {
            let mut interp = ContentInterpreter::new(page.effective_box())
                .with_page_user_unit(page.user_unit)
                .with_fonts(&mut fonts)
                .with_shared_fonts(doc)
                .with_document(doc.file(), &page.resources)
                .with_skip_images(true)
                .with_skip_type3_painting(true)
                .with_text_sink(&mut spans);
            if let Some(oc) = self.oc_configs.get(&doc_id) {
                interp = interp.with_optional_content(oc);
            }
            let _ = interp.interpret(&content);
        }

        // Try struct_ordered_text first (uses /MCID for tagged-PDF reading order).
        // Fall back to plain spans_to_text for untagged documents.
        let tree = doc.struct_tree();
        let reading_order_applied = tree.is_some();
        let text = if let Some(ref tree) = tree {
            struct_ordered_text(&spans, page_num, tree)
        } else {
            spans_to_text(spans, 2.0)
        };
        Ok(crate::models::AccessibleTextResult {
            page: page_num,
            char_count: text.chars().count(),
            text,
            reading_order_applied,
        })
    }

    /// Resolve every link annotation through zpdf's destination parser.
    ///
    /// Unlike [`Self::extract_links_internal`] — which drops everything except
    /// a bare page number — this keeps the declared view so a click can honour
    /// `XYZ left top zoom` instead of just landing at the top of the page.
    pub fn extract_link_destinations(
        &self,
        doc_id: DocumentId,
    ) -> PdfResult<Vec<crate::models::LinkDestinationInfo>> {
        let Some(doc) = self.documents.get(&doc_id) else {
            return Err(PdfError::EngineError(EngineErrorKind::DocumentNotFound));
        };
        let mut results = Vec::new();
        for page_idx in 0..doc.page_count() {
            let Ok(page) = doc.page(page_idx) else {
                continue;
            };
            let uu = if page.user_unit.is_finite() && page.user_unit > 0.0 {
                page.user_unit
            } else {
                1.0
            };
            let eff_box = scaled_effective_box(page.effective_box(), page.user_unit).normalize();
            let annots = doc.page_annotations(&page);
            for annot in annots {
                if annot.subtype != "Link" {
                    continue;
                }
                let rect = annot.rect.normalize();
                let bounds = (
                    (rect.x0 * uu - eff_box.x0) as f32,
                    (eff_box.y1 - rect.y1 * uu) as f32,
                    (rect.width() * uu) as f32,
                    (rect.height() * uu) as f32,
                );
                match annot.uri.clone() {
                    Some(url) => results.push(crate::models::LinkDestinationInfo {
                        page: page_idx,
                        kind: crate::models::LinkKind::External,
                        url: Some(url),
                        target_page: None,
                        view: None,
                        bounds,
                    }),
                    None => {
                        let (target_page, view) = annot.dest.as_ref().map_or((None, None), |d| {
                            (
                                d.page,
                                Some(crate::models::DestinationView::from_dest_view(
                                    &d.view,
                                    d.page.is_some(),
                                )),
                            )
                        });
                        results.push(crate::models::LinkDestinationInfo {
                            page: page_idx,
                            kind: crate::models::LinkKind::Internal,
                            url: None,
                            target_page,
                            view: view.map(|v| v.label().to_string()),
                            bounds,
                        });
                    }
                }
            }
        }
        Ok(results)
    }

    pub fn extract_text(&self, doc_id: DocumentId, page_num: usize) -> PdfResult<String> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let page = doc
            .page(page_num)
            .map_err(|_| PdfError::PageNotFound(page_num))?;
        let mut fonts = doc.load_page_fonts(&page);
        let (content, _) = doc
            .page_content_with_diagnostics(&page)
            .map_err(|e| PdfError::SearchError(e.to_string()))?;

        let mut spans = Vec::new();
        {
            let mut interp = ContentInterpreter::new(page.effective_box())
                .with_page_user_unit(page.user_unit)
                .with_fonts(&mut fonts)
                .with_shared_fonts(doc)
                .with_document(doc.file(), &page.resources)
                .with_skip_images(true)
                .with_skip_type3_painting(true)
                .with_text_sink(&mut spans);
            if let Some(oc) = self.oc_configs.get(&doc_id) {
                interp = interp.with_optional_content(oc);
            }
            let _ = interp.interpret(&content);
        }
        let text = if doc.is_tagged() {
            if let Some(tree) = doc.struct_tree() {
                struct_ordered_text(&spans, page_num, &tree)
            } else {
                spans_to_text(spans, 2.0)
            }
        } else {
            spans_to_text(spans, 2.0)
        };
        Ok(zpdf_content::text::dehyphenate(&text))
    }

    pub fn extract_text_items(
        &self,
        doc_id: DocumentId,
        page_num: usize,
    ) -> PdfResult<Vec<crate::models::TextItem>> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let page = doc
            .page(page_num)
            .map_err(|_| PdfError::PageNotFound(page_num))?;
        let mut fonts = doc.load_page_fonts(&page);
        let (content, _) = doc
            .page_content_with_diagnostics(&page)
            .map_err(|e| PdfError::SearchError(e.to_string()))?;

        let mut spans = Vec::new();
        {
            let mut interp = ContentInterpreter::new(page.effective_box())
                .with_page_user_unit(page.user_unit)
                .with_fonts(&mut fonts)
                .with_shared_fonts(doc)
                .with_document(doc.file(), &page.resources)
                .with_skip_images(true)
                .with_skip_type3_painting(true)
                .with_text_sink(&mut spans)
                .with_text_geometry(true);
            if let Some(oc) = self.oc_configs.get(&doc_id) {
                interp = interp.with_optional_content(oc);
            }
            let (_, stats) = interp.interpret_with_stats(&content);
            if stats.text_geometry_omitted {
                tracing::debug!(
                    page = page_num,
                    "zpdf glyph geometry budget reached; falling back to span advance for remaining runs"
                );
            }
        }

        // `search` already used the box's y1 here; the text layer used the box
        // *height*, which disagreed whenever the box does not start at y=0. The
        // `.max(0.0)` then clamped every span in the lower half of the page to
        // y=0, collapsing text selection onto the top edge.
        // Scale `effective_box` by `user_unit` to stay aligned with `spans`
        // (which `ContentInterpreter::with_page_user_unit` already scaled) and
        // with `PageInfo` dimensions.
        let eff_box = scaled_effective_box(page.effective_box(), page.user_unit);
        let mut text_items = Vec::new();
        for span in spans {
            if span.text.trim().is_empty()
                || !span.x.is_finite()
                || !span.y.is_finite()
                || !span.size.is_finite()
                || !span.advance.is_finite()
            {
                continue;
            }
            let char_count = span.text.chars().count();
            let total_adv = if span.advance.abs() > 0.01 {
                span.advance.abs() as f32
            } else {
                span.size * 0.5 * char_count.max(1) as f32
            };
            let char_step = if char_count > 0 {
                total_adv / char_count as f32
            } else {
                0.0
            };

            let is_neg_adv = span.advance < -0.01;
            let left_x = if is_neg_adv {
                span.x + span.advance
            } else {
                span.x
            };
            let base_x = (left_x - eff_box.x0) as f32;
            // Align with `zpdf` baseline bounds (`y - 0.2*size .. y + 0.8*size`):
            // top edge sits at 0.8*size above baseline, bottom edge covers descenders.
            let base_y = (eff_box.y1 - span.y - (span.size as f64) * 0.8) as f32;

            // Group positioned glyph cells into UTF-8 byte-range clusters so
            // multi-glyph clusters (e.g. /ActualText) and ligatures share one
            // exact page-space bounding box and 4-corner quad.
            let mut clusters: Vec<(std::ops::Range<usize>, zpdf::Rect, [zpdf::Point; 4])> =
                Vec::new();
            for glyph in &span.glyphs {
                let range = &glyph.text_range;
                if range.is_empty() || span.text.get(range.clone()).is_none() {
                    continue;
                }
                let b = glyph.bounds().normalize();
                if !b.x0.is_finite()
                    || !b.y0.is_finite()
                    || !b.x1.is_finite()
                    || !b.y1.is_finite()
                    || !glyph
                        .quad
                        .iter()
                        .all(|p| p.x.is_finite() && p.y.is_finite())
                {
                    continue;
                }
                if let Some((_, prev_b, prev_q)) =
                    clusters.last_mut().filter(|(r, _, _)| r == range)
                {
                    prev_b.x0 = prev_b.x0.min(b.x0);
                    prev_b.y0 = prev_b.y0.min(b.y0);
                    prev_b.x1 = prev_b.x1.max(b.x1);
                    prev_b.y1 = prev_b.y1.max(b.y1);
                    prev_q[1] = glyph.quad[1];
                    prev_q[2] = glyph.quad[2];
                } else {
                    clusters.push((range.clone(), b, glyph.quad));
                }
            }

            let push_word = |out: &mut Vec<crate::models::TextItem>,
                             word: String,
                             start_char_idx: usize,
                             byte_start: usize,
                             byte_end: usize| {
                let mut matching = clusters
                    .iter()
                    .filter(|(r, _, _)| r.start < byte_end && r.end > byte_start);
                let first_match = matching.next();
                let mut last_quad = first_match.map(|(_, _, q)| *q);
                let mut glyph_rect = first_match.map(|(_, b, _)| *b);
                for (_, b, q) in matching {
                    last_quad = Some(*q);
                    if let Some(acc) = &mut glyph_rect {
                        acc.x0 = acc.x0.min(b.x0);
                        acc.y0 = acc.y0.min(b.y0);
                        acc.x1 = acc.x1.max(b.x1);
                        acc.y1 = acc.y1.max(b.y1);
                    }
                }
                if let Some(r) = glyph_rect {
                    let width = (r.x1 - r.x0).max(0.0) as f32;
                    let height = (r.y1 - r.y0).max(0.0) as f32;
                    if width > 0.0 || height > 0.0 {
                        let quad = first_match.zip(last_quad).map(|((_, _, fq), lq)| {
                            let to_top_down = |p: zpdf::Point| {
                                ((p.x - eff_box.x0) as f32, (eff_box.y1 - p.y) as f32)
                            };
                            [
                                to_top_down(fq[0]),
                                to_top_down(lq[1]),
                                to_top_down(lq[2]),
                                to_top_down(fq[3]),
                            ]
                        });
                        out.push(crate::models::TextItem {
                            text: word,
                            x: (r.x0 - eff_box.x0) as f32,
                            y: (eff_box.y1 - r.y1) as f32,
                            width,
                            height,
                            quad,
                        });
                        return;
                    }
                }
                let word_chars = word.chars().count();
                let word_x = if is_neg_adv {
                    (span.x - eff_box.x0) as f32 - char_step * (start_char_idx + word_chars) as f32
                } else {
                    base_x + char_step * start_char_idx as f32
                };
                out.push(crate::models::TextItem {
                    text: word,
                    x: word_x,
                    y: base_y,
                    width: char_step * word_chars as f32,
                    height: span.size,
                    quad: None,
                });
            };

            if span.text.contains(char::is_whitespace) {
                let mut current_word = String::new();
                let mut word_start_char = 0;
                let mut word_start_byte = 0;
                for (idx, (byte_idx, ch)) in span.text.char_indices().enumerate() {
                    if ch.is_whitespace() {
                        if !current_word.is_empty() {
                            push_word(
                                &mut text_items,
                                std::mem::take(&mut current_word),
                                word_start_char,
                                word_start_byte,
                                byte_idx,
                            );
                        }
                    } else {
                        if current_word.is_empty() {
                            word_start_char = idx;
                            word_start_byte = byte_idx;
                        }
                        current_word.push(ch);
                    }
                }
                if !current_word.is_empty() {
                    push_word(
                        &mut text_items,
                        current_word,
                        word_start_char,
                        word_start_byte,
                        span.text.len(),
                    );
                }
            } else {
                let len = span.text.len();
                push_word(&mut text_items, span.text, 0, 0, len);
            }
        }
        Ok(text_items)
    }

    pub fn detect_tables_on_page(
        &self,
        doc_id: DocumentId,
        page_num: usize,
    ) -> PdfResult<Vec<crate::models::DetectedTable>> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let page = doc
            .page(page_num)
            .map_err(|_| PdfError::PageNotFound(page_num))?;
        let mut fonts = doc.load_page_fonts(&page);
        let (content, _) = doc
            .page_content_with_diagnostics(&page)
            .map_err(|e| PdfError::SearchError(e.to_string()))?;

        let mut spans = Vec::new();
        let mut rules = Vec::new();
        {
            let mut interp = ContentInterpreter::new(page.effective_box())
                .with_page_user_unit(page.user_unit)
                .with_fonts(&mut fonts)
                .with_shared_fonts(doc)
                .with_document(doc.file(), &page.resources)
                .with_skip_images(true)
                .with_skip_type3_painting(true)
                .with_text_sink(&mut spans)
                .with_rule_sink(&mut rules);
            if let Some(oc) = self.oc_configs.get(&doc_id) {
                interp = interp.with_optional_content(oc);
            }
            let _ = interp.interpret(&content);
        }

        let tables = detect_tables_with_rules(&spans, &rules);
        let eff_box = scaled_effective_box(page.effective_box(), page.user_unit);

        let detected = tables
            .into_iter()
            .map(|t| {
                let (x0, y0, x1, y1) = t.bbox();
                // Coordinate conversion to y-down layout space, relative to the
                // page box origin: x = x0 - box.x0, y = box.y1 - y1.
                let bbox = (
                    (x0 - eff_box.x0) as f32,
                    (eff_box.y1 - y1) as f32,
                    (x1 - x0) as f32,
                    (y1 - y0) as f32,
                );
                crate::models::DetectedTable {
                    bbox,
                    csv: t.to_csv(),
                    tsv: t.to_tsv(),
                    cells: t.cells,
                }
            })
            .collect();

        Ok(detected)
    }

    pub fn search(&mut self, doc_id: DocumentId, query: &str) -> PdfResult<Vec<SearchResultItem>> {
        // An empty needle matches at every position: `str::find("")` is always
        // `Some(0)`, so the scan loop would return one hit per character of the
        // page text. The UI filters empty queries, but this is a public API.
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let total_pages = doc.page_count();

        let mut results = Vec::new();

        // Cap the result set. The UI truncates to `MAX_SEARCH_RESULTS` after the
        // engine has already built and shipped the whole vector, so an unbounded
        // search for a common substring in a long document materialised millions
        // of `SearchResultItem`s -- each owning a `String` -- inside a worker
        // before the cap could apply. Searching `"e"` in a 10,000-page document
        // was the realistic trigger. Stop early and say so.
        const MAX_RESULTS: usize = 5_000;
        let mut truncated = false;

        'pages: for page_idx in 0..total_pages {
            let Ok(page) = doc.page(page_idx) else {
                continue;
            };
            let mut fonts = doc.load_page_fonts(&page);
            let Ok((content, _)) = doc.page_content_with_diagnostics(&page) else {
                continue;
            };

            let mut spans: Vec<zpdf::TextSpan> = Vec::new();
            let eff_box = scaled_effective_box(page.effective_box(), page.user_unit);
            {
                let mut interp = ContentInterpreter::new(page.effective_box())
                    .with_page_user_unit(page.user_unit)
                    .with_fonts(&mut fonts)
                    .with_shared_fonts(doc)
                    .with_document(doc.file(), &page.resources)
                    .with_skip_images(true)
                    .with_skip_type3_painting(true)
                    .with_text_sink(&mut spans)
                    .with_text_geometry(true);
                if let Some(oc) = self.oc_configs.get(&doc_id) {
                    interp = interp.with_optional_content(oc);
                }
                let _ = interp.interpret(&content);
            }

            // Use zpdf's built-in search_spans for accurate per-character
            // highlighting rects instead of the previous span-level approximation.
            let hits = search_spans(&spans, query, false);

            for hit in hits {
                if results.len() >= MAX_RESULTS {
                    truncated = true;
                    break 'pages;
                }

                // Transform the first rect from PDF user space (y-up) to the
                // app's top-down page coordinate system.
                let Some(bounds) = hit.bounds() else {
                    continue;
                };
                let x_left = (bounds.x0 - eff_box.x0) as f32;
                let y_top_down = (eff_box.y1 - bounds.y1) as f32;
                let width = (bounds.x1 - bounds.x0) as f32;
                let height = (bounds.y1 - bounds.y0) as f32;

                results.push(SearchResultItem {
                    page_index: page_idx,
                    text: hit.line,
                    x: x_left,
                    y: y_top_down,
                    width,
                    height,
                });
            }
        }

        if truncated {
            tracing::info!(
                "search results capped at {MAX_RESULTS}; more matches exist in this document"
            );
        }

        Ok(results)
    }

    /// Detect tables on a page using zpdf's plain `detect_tables` (without rules).
    pub fn detect_tables_plain_on_page(
        &self,
        doc_id: DocumentId,
        page_num: usize,
    ) -> PdfResult<Vec<crate::models::DetectedTable>> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let page = doc
            .page(page_num)
            .map_err(|_| PdfError::PageNotFound(page_num))?;
        let mut fonts = doc.load_page_fonts(&page);
        let (content, _) = doc
            .page_content_with_diagnostics(&page)
            .map_err(|e| PdfError::SearchError(e.to_string()))?;

        let mut spans = Vec::new();
        {
            let mut interp = ContentInterpreter::new(page.effective_box())
                .with_page_user_unit(page.user_unit)
                .with_fonts(&mut fonts)
                .with_shared_fonts(doc)
                .with_document(doc.file(), &page.resources)
                .with_skip_images(true)
                .with_skip_type3_painting(true)
                .with_text_sink(&mut spans);
            if let Some(oc) = self.oc_configs.get(&doc_id) {
                interp = interp.with_optional_content(oc);
            }
            let _ = interp.interpret(&content);
        }

        let tables = detect_tables(&spans);
        let eff_box = scaled_effective_box(page.effective_box(), page.user_unit);
        Ok(tables
            .into_iter()
            .map(|t| {
                let (x0, y0, x1, y1) = t.bbox();
                crate::models::DetectedTable {
                    bbox: (
                        (x0 - eff_box.x0) as f32,
                        (eff_box.y1 - y1) as f32,
                        (x1 - x0) as f32,
                        (y1 - y0) as f32,
                    ),
                    csv: t.to_csv(),
                    tsv: t.to_tsv(),
                    cells: t.cells,
                }
            })
            .collect())
    }

    /// Feature 6: Perform OCR text recognition and bounding box extraction for page `page_num`.
    /// Reconstructs line structures and word bounding boxes in PDF user space coordinates.
    pub fn ocr_page(
        &mut self,
        doc_id: DocumentId,
        page_num: usize,
        script: crate::ocr::OcrScript,
    ) -> PdfResult<crate::ocr::OcrPageResult> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;

        if page_num >= doc.page_count() {
            return Err(PdfError::EngineError(EngineErrorKind::Generic(
                "Invalid page number".into(),
            )));
        }

        let Ok(page) = doc.page(page_num) else {
            return Err(PdfError::EngineError(EngineErrorKind::Generic(
                "Failed to load page".into(),
            )));
        };

        let engine = get_or_load_ocr_engine(script)?;

        let render_opts = RenderOptions {
            scale: 2.0,
            rotation: 0,
            filter: RenderFilter::None,
            auto_crop: false,
            quality: RenderQuality::High,
        };
        let rendered = self.render_page_internal(doc_id, page_num, render_opts, false)?;

        let page_rect = page.effective_box();
        let page_box = (
            page_rect.x0 as f32,
            page_rect.y0 as f32,
            page_rect.x1 as f32,
            page_rect.y1 as f32,
        );

        let img_source =
            ocrs::ImageSource::from_bytes(&rendered.data, (rendered.width, rendered.height))
                .map_err(|e| {
                    PdfError::EngineError(EngineErrorKind::Generic(format!(
                        "Invalid image for OCR: {e:?}"
                    )))
                })?;
        let ocr_input = engine.prepare_input(img_source).map_err(|e| {
            PdfError::EngineError(EngineErrorKind::Generic(format!(
                "OCR prepare input failed: {e}"
            )))
        })?;
        let word_rects = engine.detect_words(&ocr_input).map_err(|e| {
            PdfError::EngineError(EngineErrorKind::Generic(format!(
                "OCR word detection failed: {e}"
            )))
        })?;
        let line_rects = engine.find_text_lines(&ocr_input, &word_rects);
        let line_texts = engine
            .recognize_text(&ocr_input, &line_rects)
            .map_err(|e| {
                PdfError::EngineError(EngineErrorKind::Generic(format!(
                    "OCR recognition failed: {e}"
                )))
            })?;

        let mut lines: Vec<crate::ocr::OcrLine> = Vec::new();
        for maybe_line in &line_texts {
            let Some(line) = maybe_line else { continue };
            let line_text = line.to_string();
            let trimmed = line_text.trim();
            if trimmed.is_empty() {
                continue;
            }

            let mut words = Vec::new();
            for word in line.words() {
                let w_text = word.to_string();
                let rect = word.bounding_rect();
                // The bitmap is the page's *effective* box with `/Rotate` baked
                // in, and its axes swap on a quarter turn, so the mapping is not
                // a plain two-axis scale of the unrotated box.
                let (x0, y0, x1, y1) = rotated_bitmap_rect_to_page_space(
                    (
                        rect.left() as f32,
                        rect.top() as f32,
                        rect.right() as f32,
                        rect.bottom() as f32,
                    ),
                    (rendered.width, rendered.height),
                    page_box,
                    page.rotate,
                );
                words.push(crate::ocr::OcrWord {
                    text: w_text,
                    bbox: [x0, y0, x1, y1],
                });
            }

            let (lx0, ly0, lx1, ly1) = if words.is_empty() {
                (50.0, 50.0, 500.0, 62.0)
            } else {
                let min_x = words
                    .iter()
                    .map(|w| w.bbox[0])
                    .fold(f32::INFINITY, f32::min);
                let min_y = words
                    .iter()
                    .map(|w| w.bbox[1])
                    .fold(f32::INFINITY, f32::min);
                let max_x = words
                    .iter()
                    .map(|w| w.bbox[2])
                    .fold(f32::NEG_INFINITY, f32::max);
                let max_y = words
                    .iter()
                    .map(|w| w.bbox[3])
                    .fold(f32::NEG_INFINITY, f32::max);
                (min_x, min_y, max_x, max_y)
            };

            lines.push(crate::ocr::OcrLine {
                text: trimmed.to_string(),
                words,
                bbox: [lx0, ly0, lx1, ly1],
            });
        }

        tracing::info!(
            "OCR completed for doc_id {:?}, page {} using script {}",
            doc_id,
            page_num,
            script.name()
        );
        Ok(crate::ocr::OcrPageResult::new(page_num, lines))
    }

    /// Perform multi-page OCR text recognition across all pages of a document.
    ///
    /// Despite the name this is sequential: the OCR engine is a single shared
    /// instance, so pages cannot be recognised concurrently. The name is kept
    /// for API compatibility.
    ///
    /// Fails loudly. This used to swallow every per-page error and return
    /// `Ok(vec![])` when *all* of them failed -- which is exactly what happens
    /// when the OCR models are not installed, since `get_or_load_ocr_engine`
    /// returns `Err` for every page. A caller could not distinguish "this
    /// document has no text" from "nothing ran", and a missing document yielded
    /// `Ok(vec![])` rather than `DocumentNotFound`.
    pub fn ocr_document_parallel(
        &mut self,
        doc_id: DocumentId,
        script: crate::ocr::OcrScript,
    ) -> PdfResult<Vec<crate::ocr::OcrPageResult>> {
        let page_count = self
            .documents
            .get(&doc_id)
            .map(zpdf::PdfDocument::page_count)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;

        let mut results = Vec::with_capacity(page_count);
        let mut failures: Vec<String> = Vec::new();
        for page_num in 0..page_count {
            match self.ocr_page(doc_id, page_num, script) {
                Ok(res) => results.push(res),
                Err(e) => failures.push(format!("page {}: {e}", page_num + 1)),
            }
        }

        if results.is_empty() {
            // Every page failed. The first error is almost always the real
            // cause (a missing model directory, a missing engine), and repeating
            // it once per page buries it.
            let detail = failures
                .first()
                .map(|f| f.split_once(": ").map_or(f.as_str(), |(_, rest)| rest))
                .unwrap_or("no reason reported")
                .to_string();
            return Err(PdfError::EngineError(EngineErrorKind::Generic(format!(
                "OCR failed on all {page_count} pages: {detail}"
            ))));
        }

        if !failures.is_empty() {
            // Partial success: report the pages that worked *and* say which did
            // not, rather than quietly returning a short list.
            tracing::warn!(
                "Document OCR for {doc_id:?}: {} of {page_count} pages failed: {}",
                failures.len(),
                failures.join("; ")
            );
        }

        tracing::info!(
            "Document OCR finished for doc_id {:?} across {} pages ({} failed)",
            doc_id,
            results.len(),
            failures.len()
        );
        Ok(results)
    }
}
