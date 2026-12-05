use super::*;

impl DocumentStore {
    /// Load annotations previously saved with `save_annotations` from the PDF file.
    ///
    /// Returns an empty vec only when the document genuinely has none. A file
    /// that cannot be parsed is an error, not an empty list.
    pub fn load_annotations(&self, path: &str) -> PdfResult<Vec<Annotation>> {
        self.load_annotations_with_password(path, None)
    }

    #[allow(clippy::many_single_char_names, clippy::similar_names)]
    pub fn load_annotations_with_password(
        &self,
        path: &str,
        password: Option<&str>,
    ) -> PdfResult<Vec<Annotation>> {
        let data = read_input_capped(path)?;
        let doc = PdfDocument::open_with_password(data, password.unwrap_or("").as_bytes())
            .map_err(|e| PdfError::OpenFailed(format!("cannot read annotations: {e}")))?;
        let file = doc.file();

        let mut annotations = Vec::new();
        let to_f32 = |o: &zpdf::PdfObject| -> Option<f32> { o.as_f64().ok().map(|v| v as f32) };

        for page_idx in 0..doc.page_count() {
            let Ok(page) = doc.page(page_idx) else {
                continue;
            };
            let uu = if page.user_unit.is_finite() && page.user_unit > 0.0 {
                page.user_unit as f32
            } else {
                1.0_f32
            };
            let eff = scaled_effective_box(page.effective_box(), page.user_unit);
            let (page_x0, page_y1) = (eff.x0 as f32, eff.y1 as f32);

            for &annot_id in &page.annots {
                let Ok(annot_obj) = file.resolve(annot_id) else {
                    continue;
                };
                let Ok(dict) = annot_obj.as_dict() else {
                    continue;
                };

                let subtype = dict.get_name("Subtype").unwrap_or_default();
                if subtype == "Link" {
                    continue;
                }
                if !is_pdfbull_annotation(&annot_obj) {
                    continue;
                }

                let Some(rect_arr) = dict.get("Rect").and_then(|o| o.as_array().ok()) else {
                    continue;
                };
                let (pdf_x0, pdf_y0, pdf_x1, pdf_y1) = match rect_arr {
                    [a, b, c, d] => (
                        to_f32(a).unwrap_or(0.0),
                        to_f32(b).unwrap_or(0.0),
                        to_f32(c).unwrap_or(0.0),
                        to_f32(d).unwrap_or(0.0),
                    ),
                    _ => continue,
                };

                let x = pdf_x0 * uu - page_x0;
                let w = ((pdf_x1 - pdf_x0) * uu).abs();
                let h = ((pdf_y1 - pdf_y0) * uu).abs();
                let y = page_y1 - pdf_y1 * uu;

                let color_str = dict
                    .get("C")
                    .and_then(|o| o.as_array().ok())
                    .and_then(|arr| match arr {
                        [r, g, b] => Some(format!(
                            "#{:02X}{:02X}{:02X}",
                            (to_f32(r).unwrap_or(0.0) * 255.0) as u8,
                            (to_f32(g).unwrap_or(0.0) * 255.0) as u8,
                            (to_f32(b).unwrap_or(0.0) * 255.0) as u8,
                        )),
                        _ => None,
                    })
                    .unwrap_or_else(|| "#408cff".to_string());

                let has_fill = dict.get("IC").is_some();
                let thickness = dict
                    .get("BS")
                    .and_then(|o| o.as_dict().ok())
                    .and_then(|d| d.get("W"))
                    .and_then(to_f32)
                    .unwrap_or(2.0_f32);

                let style = match subtype {
                    "Highlight" => Some(AnnotationStyle::Highlight { color: color_str }),
                    "Underline" => Some(AnnotationStyle::Underline { color: color_str }),
                    "StrikeOut" => Some(AnnotationStyle::Strikeout { color: color_str }),
                    "Square" if has_fill => Some(AnnotationStyle::Rectangle {
                        color: color_str,
                        thickness,
                        fill: true,
                    }),
                    "Square" => Some(AnnotationStyle::Rectangle {
                        color: color_str,
                        thickness,
                        fill: false,
                    }),
                    "Circle" if has_fill => Some(AnnotationStyle::Circle {
                        color: color_str,
                        thickness,
                        fill: true,
                    }),
                    "Circle" => Some(AnnotationStyle::Circle {
                        color: color_str,
                        thickness,
                        fill: false,
                    }),
                    "FreeText" => {
                        let text = dict
                            .get("Contents")
                            .and_then(|o| o.as_str().ok())
                            .map(|s| String::from_utf8_lossy(&s.0).to_string())
                            .unwrap_or_default();
                        Some(AnnotationStyle::Text {
                            text,
                            color: color_str,
                            font_size: 12,
                        })
                    }
                    "Text" => {
                        let comment = dict
                            .get("Contents")
                            .and_then(|o| o.as_str().ok())
                            .map(|s| String::from_utf8_lossy(&s.0).to_string())
                            .unwrap_or_default();
                        Some(AnnotationStyle::StickyNote {
                            comment,
                            color: color_str,
                        })
                    }
                    "Line" => {
                        let is_arrow = dict
                            .get("LE")
                            .and_then(|o| o.as_array().ok())
                            .map(|a| {
                                a.iter()
                                    .any(|o| o.as_name().is_ok_and(|s| s.contains("Arrow")))
                            })
                            .unwrap_or(false);
                        if is_arrow {
                            Some(AnnotationStyle::Arrow {
                                color: color_str,
                                thickness,
                            })
                        } else {
                            Some(AnnotationStyle::Line {
                                color: color_str,
                                thickness,
                            })
                        }
                    }
                    "Ink" => {
                        let strokes = dict
                            .get("InkList")
                            .and_then(|o| o.as_array().ok())
                            .map(|list| {
                                list.iter()
                                    .filter_map(|stroke_obj| {
                                        let coords = stroke_obj.as_array().ok()?;
                                        let mut pts = Vec::with_capacity(coords.len() / 2);
                                        for [x_obj, y_obj] in coords.as_chunks::<2>().0 {
                                            let px = to_f32(x_obj)?;
                                            let py = to_f32(y_obj)?;
                                            pts.push((px - page_x0, page_y1 - py));
                                        }
                                        (pts.len() >= 2).then_some(pts)
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        Some(AnnotationStyle::Ink {
                            color: color_str,
                            thickness,
                            strokes,
                        })
                    }
                    _ => None,
                };

                if let Some(style) = style {
                    let is_line = matches!(
                        style,
                        AnnotationStyle::Line { .. } | AnnotationStyle::Arrow { .. }
                    );
                    let endpoints = is_line
                        .then(|| {
                            let arr = dict.get("L")?.as_array().ok()?;
                            match arr {
                                [a, b, c, d] => {
                                    let (x1, y1) = (to_f32(a)?, to_f32(b)?);
                                    let (x2, y2) = (to_f32(c)?, to_f32(d)?);
                                    Some((
                                        x1 - page_x0,
                                        page_y1 - y1,
                                        (x2 - page_x0) - (x1 - page_x0),
                                        (page_y1 - y2) - (page_y1 - y1),
                                    ))
                                }
                                _ => None,
                            }
                        })
                        .flatten();
                    let (ann_x, ann_y, ann_w, ann_h) = endpoints.unwrap_or((x, y, w, h));
                    annotations.push(Annotation {
                        id: crate::models::next_annotation_id(),
                        page: page_idx,
                        x: ann_x,
                        y: ann_y,
                        width: ann_w,
                        height: ann_h,
                        style,
                    });
                }
            }
        }

        Ok(annotations)
    }

    #[allow(clippy::suboptimal_flops)]
    pub fn save_annotations(
        &mut self,
        doc_id: DocumentId,
        annotations: &[Annotation],
        output_path: Option<String>,
    ) -> PdfResult<String> {
        let pdf_path = self
            .paths
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?
            .clone();

        let data = read_document_bytes_shared(&pdf_path)?;
        let pass = self
            .passwords
            .get(&doc_id)
            .map(|s| s.as_bytes())
            .unwrap_or(b"");
        let mut writer = IncrementalWriter::from_shared_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

        // Idempotency: drop every annotation a *previous* save wrote before
        // appending the current set. Without this, each Ctrl+S re-reads the
        // already-annotated file and appends the same annotations again, so
        // highlights silently multiply every time the user saves.
        let page_count = writer.document().page_count();
        let mut stale: Vec<(usize, zpdf::ObjectId)> = Vec::new();
        for page_idx in 0..page_count {
            let Ok(page) = writer.document().page(page_idx) else {
                continue;
            };
            for annot_id in &page.annots {
                match writer.resolve_current(*annot_id) {
                    Ok(obj) => {
                        if is_pdfbull_annotation(&obj) {
                            stale.push((page_idx, *annot_id));
                        }
                    }
                    // A `/Annots` entry that cannot be resolved is not evidence
                    // that the annotation is someone else's. Treating it as
                    // "not ours" classified it as foreign, so it was never
                    // deleted -- and the new set was appended on top. That is
                    // precisely the duplication the delete loop below exists to
                    // prevent, and it would be reported as a successful save.
                    //
                    // The delete path already refuses on failure; make the
                    // *detection* path equally strict rather than silently
                    // guessing.
                    Err(e) => {
                        return Err(PdfError::EngineError(EngineErrorKind::Generic(format!(
                            "page {} references an annotation ({}) that could not be \
                                 read, so the existing annotations cannot be replaced safely. \
                                 The file was not modified. ({e})",
                            page_idx + 1,
                            annot_id.0
                        ))));
                    }
                }
            }
        }
        // This loop exists precisely to stop annotations multiplying on every save. If
        // a delete fails, the old annotation survives *and* the new set is
        // appended — which is exactly the duplication this loop prevents — and
        // the save is then reported as successful. Refuse rather than write a
        // file whose annotation set we cannot vouch for.
        for (page_idx, annot_id) in stale {
            writer.delete_annotation(page_idx, annot_id).map_err(|e| {
                PdfError::EngineError(EngineErrorKind::Generic(format!(
                    "could not remove the previous annotation on page {} while saving: {e}",
                    page_idx + 1
                )))
            })?;
        }

        for ann in annotations {
            // Skip redact annotations — those are applied via apply_redactions().
            if matches!(&ann.style, AnnotationStyle::Redact { .. }) {
                continue;
            }

            // The viewport stores annotations in top-left-origin space
            // relative to the page box's own origin, so converting back means
            // using the box's `y1` and adding its `x0` — mirroring
            // `load_annotations` exactly. Using the box *height* here (rather
            // than y1) is what made positions drift by `y0` on every
            // open/save cycle for any page whose box does not start at y=0.
            // No Letter-size fallback: substituting 612x792 for a page whose
            // real box is unknown puts the annotation in the wrong place, and
            // for a redaction that means burning the wrong region. Refuse
            // instead of guessing.
            let (page_box, uu) = self
                .documents
                .get(&doc_id)
                .and_then(|d| d.page(ann.page).ok())
                .map(|p| {
                    let u = if p.user_unit.is_finite() && p.user_unit > 0.0 {
                        p.user_unit
                    } else {
                        1.0
                    };
                    (scaled_effective_box(p.effective_box(), p.user_unit), u)
                })
                .ok_or_else(|| {
                    PdfError::EngineError(EngineErrorKind::Generic(format!(
                        "cannot place annotation: page {} of the document is not loaded",
                        ann.page + 1
                    )))
                })?;

            let pdf_x = (ann.x as f64 + page_box.x0) / uu;
            let pdf_w = (ann.width as f64) / uu;
            let pdf_h = (ann.height as f64) / uu;
            // Convert from screen top-left to PDF bottom-left origin.
            let pdf_y = (page_box.y1 - ann.y as f64) / uu - pdf_h;

            let rect = ZpdfRect {
                x0: pdf_x,
                y0: pdf_y,
                x1: pdf_x + pdf_w,
                y1: pdf_y + pdf_h,
            };

            let is_arrow = matches!(&ann.style, AnnotationStyle::Arrow { .. });

            let spec: AnnotationSpec = match &ann.style {
                AnnotationStyle::Highlight { color } => {
                    let (r, g, b) = hex_to_rgb(color);
                    AnnotationSpec::markup_from_rects(
                        MarkupKind::Highlight,
                        &[rect],
                        (r as f64, g as f64, b as f64),
                        None,
                    )
                }
                AnnotationStyle::Underline { color } => {
                    let (r, g, b) = hex_to_rgb(color);
                    AnnotationSpec::markup_from_rects(
                        MarkupKind::Underline,
                        &[rect],
                        (r as f64, g as f64, b as f64),
                        None,
                    )
                }
                AnnotationStyle::Strikeout { color } => {
                    let (r, g, b) = hex_to_rgb(color);
                    AnnotationSpec::markup_from_rects(
                        MarkupKind::StrikeOut,
                        &[rect],
                        (r as f64, g as f64, b as f64),
                        None,
                    )
                }
                AnnotationStyle::Rectangle {
                    color,
                    fill,
                    thickness,
                } => {
                    let (r, g, b) = hex_to_rgb(color);
                    AnnotationSpec::Square {
                        rect,
                        color: (r as f64, g as f64, b as f64),
                        interior: if *fill {
                            Some((r as f64, g as f64, b as f64))
                        } else {
                            None
                        },
                        width: *thickness as f64,
                    }
                }
                AnnotationStyle::Circle {
                    color,
                    fill,
                    thickness,
                } => {
                    let (r, g, b) = hex_to_rgb(color);
                    AnnotationSpec::Circle {
                        rect,
                        color: (r as f64, g as f64, b as f64),
                        interior: if *fill {
                            Some((r as f64, g as f64, b as f64))
                        } else {
                            None
                        },
                        width: *thickness as f64,
                    }
                }
                AnnotationStyle::Text {
                    text,
                    color,
                    font_size,
                } => {
                    let (r, g, b) = hex_to_rgb(color);
                    AnnotationSpec::FreeText {
                        rect,
                        contents: text.clone(),
                        size: Some(*font_size as f64),
                        color: Some((r as f64, g as f64, b as f64)),
                    }
                }
                AnnotationStyle::StickyNote { comment, color } => {
                    let (r, g, b) = hex_to_rgb(color);
                    // Note anchor is the top-left of the annotation area (PDF bottom-left).
                    AnnotationSpec::Note {
                        x: pdf_x,
                        y: pdf_y,
                        contents: comment.clone(),
                        color: Some((r as f64, g as f64, b as f64)),
                        icon: None,
                    }
                }
                AnnotationStyle::Line { color, thickness }
                | AnnotationStyle::Arrow { color, thickness } => {
                    let (r, g, b) = hex_to_rgb(color);
                    // Preserve true start and end endpoints in PDF space regardless of draw direction
                    let x1 = ann.x as f64 + page_box.x0;
                    let y1 = page_box.y1 - ann.y as f64;
                    let x2 = (ann.x + ann.width) as f64 + page_box.x0;
                    let y2 = page_box.y1 - (ann.y + ann.height) as f64;
                    AnnotationSpec::Line {
                        x1,
                        y1,
                        x2,
                        y2,
                        color: (r as f64, g as f64, b as f64),
                        width: *thickness as f64,
                    }
                }
                AnnotationStyle::Ink {
                    color,
                    thickness,
                    strokes,
                } => {
                    let (r, g, b) = hex_to_rgb(color);
                    let mut builder = zpdf::InkAnnotationBuilder::new();
                    builder.set_color(r as f64, g as f64, b as f64);
                    builder.set_width(*thickness as f64);
                    for stroke in strokes {
                        let pdf_pts: Vec<(f64, f64)> = stroke
                            .iter()
                            .map(|&(sx, sy)| (sx as f64 + page_box.x0, page_box.y1 - sy as f64))
                            .collect();
                        builder.add_stroke(pdf_pts);
                    }
                    if let Some((dict, appearance)) = builder.build() {
                        writer
                            .add_ink_annotation_to_page(ann.page, &dict, &appearance)
                            .map_err(|e| PdfError::IoError(e.to_string()))?;
                        if let Ok(page_id) = writer.document().page_id(ann.page)
                            && let Ok(page_obj) = writer.resolve_current(page_id)
                            && let Ok(page_dict) = page_obj.as_dict()
                            && let Some(zpdf::PdfObject::Array(annots)) = page_dict.get("Annots")
                            && let Some(zpdf::PdfObject::Ref(annot_id)) = annots.last()
                            && let Ok(obj) = writer.resolve_current(*annot_id)
                            && let Ok(mut adict) = obj.as_dict().cloned()
                        {
                            adict.insert(
                                zpdf::PdfName::new("NM"),
                                zpdf::PdfObject::String(zpdf::PdfString::new(
                                    format!("{PDFBULL_ANNOT_MARKER}{}", ann.id).into_bytes(),
                                )),
                            );
                            writer.overwrite_object(*annot_id, zpdf::PdfObject::Dict(adict));
                        }
                    }
                    continue;
                }
                AnnotationStyle::Redact { .. } => continue, // filtered above
            };

            let annot_id = writer
                .add_annotation(ann.page, &spec)
                .map_err(|e| PdfError::IoError(e.to_string()))?;

            // Stamp the marker so the next save can replace this annotation
            // rather than duplicate it, and record the arrow head in /LE so
            // load_annotations can restore Arrow annotations (not plain Lines).
            if let Ok(obj) = writer.resolve_current(annot_id)
                && let Ok(mut dict) = obj.as_dict().cloned()
            {
                dict.insert(
                    zpdf::PdfName::new("NM"),
                    zpdf::PdfObject::String(zpdf::PdfString::new(
                        format!("{PDFBULL_ANNOT_MARKER}{}", ann.id).into_bytes(),
                    )),
                );
                if is_arrow {
                    dict.insert(
                        zpdf::PdfName::new("LE"),
                        zpdf::PdfObject::Array(vec![
                            zpdf::PdfObject::Name(zpdf::PdfName::new("None")),
                            zpdf::PdfObject::Name(zpdf::PdfName::new("Arrow")),
                        ]),
                    );
                }
                writer.overwrite_object(annot_id, zpdf::PdfObject::Dict(dict));
            }
        }

        let out_bytes = {
            let mut buf = std::io::Cursor::new(Vec::new());
            writer
                .write(&mut buf)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
            buf.into_inner()
        };

        // `None` means the caller could not resolve the document's own path
        // (it has been closed mid-session). Fall back to a sidecar file rather
        // than silently clobbering whatever `pdf_path` points at.
        let final_path = match output_path {
            Some(p) => p,
            None => {
                let mut p = std::path::Path::new(&pdf_path).to_path_buf();
                let stem = p
                    .file_stem()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default();
                p.set_file_name(format!("{stem}_annotated.pdf"));
                p.to_string_lossy().to_string()
            }
        };

        // Write via a temp file + rename so a failure part-way through never
        // leaves the user with a truncated (unopenable) PDF.
        crate::storage::atomic_write_bytes(std::path::Path::new(&final_path), &out_bytes)
            .map_err(|e| PdfError::IoError(e.to_string()))?;

        Ok(final_path)
    }

    /// Burn redaction annotations permanently into the PDF, making the
    /// redacted content irrecoverable. Goes through zpdf's destructive
    /// `redact_pdf` (0.17+): after removing the matching text/XObject/path
    /// operators from the page content, the whole document is rewritten so
    /// the superseded revisions — in particular the **original, unredacted
    /// content stream** — are absent from the bytes we write.
    /// `IncrementalWriter::redact_page` alone is not sufficient: it appends a
    /// new revision and leaves the original file prefix in the output, which
    /// is exactly what a redaction must not do.
    pub fn apply_redactions(
        &self,
        doc_id: DocumentId,
        annotations: &[Annotation],
        output_path: Option<String>,
    ) -> PdfResult<String> {
        let pdf_path = self
            .paths
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?;

        let data = read_input_capped(pdf_path)?;

        // `redact_pdf` redacts one page per call and rebuilds the whole file,
        // so feed each call the previous call's output. Pages are visited in
        // ascending order (BTreeMap) so the result does not depend on the
        // annotation collection's map iteration order.
        type PageRedactions = (Vec<ZpdfRect>, Option<(f64, f64, f64)>);
        let mut by_page: std::collections::BTreeMap<usize, PageRedactions> = Default::default();
        for ann in annotations {
            if let AnnotationStyle::Redact { color } = &ann.style {
                let (page_box, uu) = self
                    .documents
                    .get(&doc_id)
                    .and_then(|d| d.page(ann.page).ok())
                    .map(|p| {
                        let u = if p.user_unit.is_finite() && p.user_unit > 0.0 {
                            p.user_unit
                        } else {
                            1.0
                        };
                        (scaled_effective_box(p.effective_box(), p.user_unit), u)
                    })
                    .ok_or_else(|| {
                        PdfError::EngineError(EngineErrorKind::Generic(format!(
                            "cannot redact: page {} of the document is not loaded",
                            ann.page + 1
                        )))
                    })?;

                let pdf_x = (ann.x as f64 + page_box.x0) / uu;
                let pdf_w = (ann.width as f64) / uu;
                let pdf_h = (ann.height as f64) / uu;
                let pdf_y = (page_box.y1 - ann.y as f64) / uu - pdf_h;
                let rect = ZpdfRect {
                    x0: pdf_x,
                    y0: pdf_y,
                    x1: pdf_x + pdf_w,
                    y1: pdf_y + pdf_h,
                };
                let (r, g, b) = hex_to_rgb(color);
                let entry = by_page
                    .entry(ann.page)
                    .or_insert_with(|| (Vec::new(), Some((r as f64, g as f64, b as f64))));
                entry.0.push(rect);
            }
        }

        let pdf_path_buf = std::path::Path::new(pdf_path);
        let final_path = output_path.unwrap_or_else(|| {
            let stem = pdf_path_buf
                .file_stem()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let dir = pdf_path_buf
                .parent()
                .map(|p| p.to_string_lossy())
                .unwrap_or_default();
            if dir.is_empty() {
                format!("{}_redacted.pdf", stem)
            } else {
                format!("{}/{}_redacted.pdf", dir, stem)
            }
        });

        if by_page.is_empty() {
            write_pdf_output(&final_path, &data)?;
            return Ok(final_path);
        }

        let pass = self.password_for_doc(doc_id);
        let mut writer = IncrementalWriter::new_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        for (page_idx, (rects, fill)) in by_page {
            writer
                .redact_page(page_idx, &rects, &zpdf_writer::RedactOptions { fill })
                .map_err(|e| PdfError::IoError(e.to_string()))?;
        }
        let mut updated = std::io::Cursor::new(Vec::new());
        writer
            .write(&mut updated)
            .map_err(|e| PdfError::IoError(e.to_string()))?;

        // Re-open the update and serialize only the reachable object graph. The
        // original file prefix (and every superseded revision in it) is dropped.
        let doc = PdfDocument::open_with_password(updated.into_inner(), pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        let preserve_encrypt = (doc.file().is_encrypted() && !pass.is_empty())
            .then(|| std::str::from_utf8(pass).ok())
            .flatten()
            .map(|p| zpdf_writer::EncryptionConfig::aes256(p, p));
        let out_bytes = rewrite_pdf(
            doc.file(),
            &RewriteOptions {
                encrypt: preserve_encrypt,
                ..Default::default()
            },
        )
        .map_err(|e| PdfError::IoError(e.to_string()))?;

        write_pdf_output(&final_path, &out_bytes)?;

        Ok(final_path)
    }

    fn add_helvetica_font(writer: &mut IncrementalWriter) -> PdfResult<zpdf::ObjectId> {
        let mut font_dict = zpdf::PdfDict::new();
        font_dict.insert(
            zpdf::PdfName::new("Type"),
            zpdf::PdfObject::Name(zpdf::PdfName::new("Font")),
        );
        font_dict.insert(
            zpdf::PdfName::new("Subtype"),
            zpdf::PdfObject::Name(zpdf::PdfName::new("Type1")),
        );
        font_dict.insert(
            zpdf::PdfName::new("BaseFont"),
            zpdf::PdfObject::Name(zpdf::PdfName::new("Helvetica")),
        );
        let (obj_num, gen_num) = writer
            .try_add_object(&zpdf::PdfObject::Dict(font_dict))
            .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
        Ok(zpdf::ObjectId(obj_num, gen_num as u16))
    }

    fn push_pdf_literal_str(out: &mut Vec<u8>, bytes: &[u8]) {
        out.push(b'(');
        for &b in bytes {
            match b {
                b'\\' | b'(' | b')' => {
                    out.push(b'\\');
                    out.push(b);
                }
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\n' => out.extend_from_slice(b"\\n"),
                _ => out.push(b),
            }
        }
        out.push(b')');
    }

    fn append_overlay_stream(
        writer: &mut IncrementalWriter,
        page_id: zpdf::ObjectId,
        bbox: [f64; 4],
        stream_bytes: &[u8],
        font_ref_id: zpdf::ObjectId,
        gstate_ref_id: Option<zpdf::ObjectId>,
    ) -> PdfResult<()> {
        let page_obj = writer
            .resolve_current(page_id)
            .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
        let mut page_dict = page_obj
            .as_dict()
            .map_err(|_| PdfError::EngineError("Invalid page object".into()))?
            .clone();

        let orig_contents = match page_dict.get("Contents") {
            Some(zpdf::PdfObject::Ref(r)) => vec![zpdf::PdfObject::Ref(*r)],
            Some(zpdf::PdfObject::Array(arr)) => arr.clone(),
            _ => Vec::new(),
        };

        let deref_dict = |w: &IncrementalWriter, obj: &zpdf::PdfObject| -> Option<zpdf::PdfDict> {
            match obj {
                zpdf::PdfObject::Ref(r) => w
                    .resolve_current(*r)
                    .ok()
                    .and_then(|o| o.as_dict().ok().cloned()),
                zpdf::PdfObject::Dict(d) => Some(d.clone()),
                _ => None,
            }
        };

        // Merge only a collision-free Form XObject name into the page's
        // `/Resources /XObject` dictionary, keeping `/Font` (such as `/F1`)
        // and `/ExtGState` on the page untouched.
        let mut res_dict = match page_dict.get("Resources") {
            Some(res_obj) => {
                let Some(d) = deref_dict(writer, res_obj) else {
                    tracing::warn!(
                        "Overlay: page {page_id:?} has unresolvable /Resources; leaving it unchanged"
                    );
                    return Ok(());
                };
                d
            }
            None => zpdf::PdfDict::new(),
        };

        let mut xobj_dict = res_dict
            .get("XObject")
            .and_then(|x| deref_dict(writer, x))
            .unwrap_or_default();

        // Build an isolated Form XObject for the overlay with its own
        // `/Resources` so `/F1` and `/GS_WM` can never collide with page fonts.
        let mut form_font = zpdf::PdfDict::new();
        form_font.insert(zpdf::PdfName::new("F1"), zpdf::PdfObject::Ref(font_ref_id));
        let mut form_res = zpdf::PdfDict::new();
        form_res.insert(zpdf::PdfName::new("Font"), zpdf::PdfObject::Dict(form_font));
        if let Some(gs_id) = gstate_ref_id {
            let mut form_gs = zpdf::PdfDict::new();
            form_gs.insert(zpdf::PdfName::new("GS_WM"), zpdf::PdfObject::Ref(gs_id));
            form_res.insert(
                zpdf::PdfName::new("ExtGState"),
                zpdf::PdfObject::Dict(form_gs),
            );
        }

        let mut form_dict = zpdf::PdfDict::new();
        form_dict.insert(
            zpdf::PdfName::new("Type"),
            zpdf::PdfObject::Name(zpdf::PdfName::new("XObject")),
        );
        form_dict.insert(
            zpdf::PdfName::new("Subtype"),
            zpdf::PdfObject::Name(zpdf::PdfName::new("Form")),
        );
        form_dict.insert(zpdf::PdfName::new("FormType"), zpdf::PdfObject::Integer(1));
        form_dict.insert(
            zpdf::PdfName::new("BBox"),
            zpdf::PdfObject::Array(bbox.into_iter().map(zpdf::PdfObject::Real).collect()),
        );
        form_dict.insert(
            zpdf::PdfName::new("Resources"),
            zpdf::PdfObject::Dict(form_res),
        );

        let (form_obj, form_gen) = writer
            .try_add_flate_stream(&form_dict, stream_bytes)
            .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
        let form_id = zpdf::ObjectId(form_obj, form_gen as u16);

        let mut suffix = form_obj;
        let overlay_name = loop {
            let candidate = format!("PDFBullOverlay{suffix}");
            if !xobj_dict.0.contains_key(&zpdf::PdfName::new(&candidate)) {
                break candidate;
            }
            suffix += 1;
        };
        xobj_dict.insert(
            zpdf::PdfName::new(&overlay_name),
            zpdf::PdfObject::Ref(form_id),
        );
        res_dict.insert(
            zpdf::PdfName::new("XObject"),
            zpdf::PdfObject::Dict(xobj_dict),
        );

        let (res_obj_num, res_obj_gen) = writer
            .try_add_object(&zpdf::PdfObject::Dict(res_dict))
            .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
        let merged_res_id = zpdf::ObjectId(res_obj_num, res_obj_gen as u16);

        // Wrap existing streams in `q`...`Q` so unbalanced CTM/clip state
        // from the original page cannot distort the overlay Form XObject.
        let (q_obj, q_gen) = writer
            .try_add_flate_stream(&zpdf::PdfDict::new(), b"q\n")
            .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
        let tail = format!("\nQ\nq /{overlay_name} Do Q\n");
        let (tail_obj, tail_gen) = writer
            .try_add_flate_stream(&zpdf::PdfDict::new(), tail.as_bytes())
            .map_err(|e| PdfError::EngineError(e.to_string().into()))?;

        let mut all_contents = Vec::with_capacity(orig_contents.len() + 2);
        all_contents.push(zpdf::PdfObject::Ref(zpdf::ObjectId(q_obj, q_gen as u16)));
        all_contents.extend(orig_contents);
        all_contents.push(zpdf::PdfObject::Ref(zpdf::ObjectId(
            tail_obj,
            tail_gen as u16,
        )));

        page_dict.insert(
            zpdf::PdfName::new("Contents"),
            zpdf::PdfObject::Array(all_contents),
        );
        page_dict.insert(
            zpdf::PdfName::new("Resources"),
            zpdf::PdfObject::Ref(merged_res_id),
        );
        writer.overwrite_object(page_id, zpdf::PdfObject::Dict(page_dict));
        Ok(())
    }

    pub fn add_watermark(input_path: &str, text: &str, output_path: &str) -> PdfResult<String> {
        Self::add_watermark_with_password(input_path, text, output_path, None)
    }

    pub fn add_watermark_with_password(
        input_path: &str,
        text: &str,
        output_path: &str,
        password: Option<&str>,
    ) -> PdfResult<String> {
        let input = read_document_bytes_shared(input_path)?;
        let mut writer =
            IncrementalWriter::from_shared_with_password(input, password.unwrap_or("").as_bytes())
                .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

        let page_count = writer.page_count();
        let font_ref_id = Self::add_helvetica_font(&mut writer)?;

        let mut gstate = zpdf::PdfDict::new();
        gstate.insert(
            zpdf::PdfName::new("Type"),
            zpdf::PdfObject::Name(zpdf::PdfName::new("ExtGState")),
        );
        gstate.insert(zpdf::PdfName::new("ca"), zpdf::PdfObject::Real(0.35));
        gstate.insert(zpdf::PdfName::new("CA"), zpdf::PdfObject::Real(0.35));
        let (gs_obj, gs_gen) = writer
            .try_add_object(&zpdf::PdfObject::Dict(gstate))
            .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
        let gstate_id = zpdf::ObjectId(gs_obj, gs_gen as u16);

        let (text_bytes, unmappable) = encode_pdf_text(text);
        if unmappable > 0 {
            writer.set_font_provider(shared_font_provider());
        }

        for page_idx in 0..page_count {
            let (page_id, x0, y0, x1, y1, rot) = {
                let page = writer
                    .document()
                    .page(page_idx)
                    .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
                let eff = page.effective_box();
                let rot = ((page.rotate % 360) + 360) % 360;
                (
                    page.id,
                    eff.x0 as f32,
                    eff.y0 as f32,
                    eff.x1 as f32,
                    eff.y1 as f32,
                    rot,
                )
            };
            let (page_w, page_h) = (x1 - x0, y1 - y0);

            let font_size = 48.0_f32.min((page_w / 12.0).max(12.0));
            if unmappable > 0 {
                let estimated_w = (text.chars().count() as f32) * font_size * 0.6;
                let x = (x0 + (page_w - estimated_w) / 2.0).max(x0 + 10.0);
                let y = (y0 + page_h / 2.0).max(y0 + 10.0);
                let stamp = StampItem::Text {
                    text: text.to_string(),
                    x: x as f64,
                    y: y as f64,
                    font: "Helvetica".to_string(),
                    size: font_size as f64,
                    color: (0.5, 0.5, 0.5),
                };
                writer
                    .stamp_page(page_idx, &[stamp])
                    .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
                continue;
            }
            let estimated_w = (text_bytes.len() as f32) * font_size * 0.6;
            let [a, b, c, d, tx, ty] = match rot {
                90 => {
                    let x = (x0 + page_w / 2.0).max(x0 + 10.0);
                    let y = (y0 + (page_h - estimated_w) / 2.0).max(y0 + 10.0);
                    [0.0, 1.0, -1.0, 0.0, x, y]
                }
                180 => {
                    let x = (x0 + (page_w + estimated_w) / 2.0).min(x1 - 10.0);
                    let y = (y0 + page_h / 2.0).max(y0 + 10.0);
                    [-1.0, 0.0, 0.0, -1.0, x, y]
                }
                270 => {
                    let x = (x0 + page_w / 2.0).max(x0 + 10.0);
                    let y = (y0 + (page_h + estimated_w) / 2.0).min(y1 - 10.0);
                    [0.0, -1.0, 1.0, 0.0, x, y]
                }
                _ => {
                    let x = (x0 + (page_w - estimated_w) / 2.0).max(x0 + 10.0);
                    let y = (y0 + page_h / 2.0).max(y0 + 10.0);
                    [1.0, 0.0, 0.0, 1.0, x, y]
                }
            };

            let mut stream = Vec::with_capacity(128 + text_bytes.len());
            use std::io::Write as _;
            let _ = write!(
                stream,
                "q\n/GS_WM gs\nBT\n/F1 {font_size} Tf\n0.5 0.5 0.5 rg\n{a} {b} {c} {d} {tx} {ty} Tm\n"
            );
            Self::push_pdf_literal_str(&mut stream, &text_bytes);
            stream.extend_from_slice(b" Tj\nET\nQ\n");

            Self::append_overlay_stream(
                &mut writer,
                page_id,
                [x0 as f64, y0 as f64, x1 as f64, y1 as f64],
                &stream,
                font_ref_id,
                Some(gstate_id),
            )?;
        }

        let mut bytes = Vec::new();
        writer
            .write(std::io::Cursor::new(&mut bytes))
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &bytes)?;

        tracing::info!(
            "Watermark '{}' applied to {} pages -> {}",
            text,
            page_count,
            output_path
        );
        Ok(output_path.to_string())
    }

    /// Feature: Add Header & Footer Page Numbers ("Page X of Y")
    #[allow(clippy::literal_string_with_formatting_args)]
    pub fn add_header_footer(
        input_path: &str,
        header_text: &str,
        footer_format: &str,
        output_path: &str,
    ) -> PdfResult<String> {
        Self::add_header_footer_with_password(
            input_path,
            header_text,
            footer_format,
            output_path,
            None,
        )
    }

    #[allow(clippy::literal_string_with_formatting_args)]
    pub fn add_header_footer_with_password(
        input_path: &str,
        header_text: &str,
        footer_format: &str,
        output_path: &str,
        password: Option<&str>,
    ) -> PdfResult<String> {
        let input = read_document_bytes_shared(input_path)?;
        let mut writer =
            IncrementalWriter::from_shared_with_password(input, password.unwrap_or("").as_bytes())
                .map_err(|e| PdfError::OpenFailed(e.to_string()))?;

        let page_count = writer.page_count();
        let font_ref_id = Self::add_helvetica_font(&mut writer)?;
        let header_unicode = encode_pdf_text(header_text).1 > 0;
        let footer_unicode = encode_pdf_text(footer_format).1 > 0;
        if header_unicode || footer_unicode {
            writer.set_font_provider(shared_font_provider());
        }

        for page_idx in 0..page_count {
            let page_num = page_idx + 1;
            let formatted_footer = footer_format
                .replace("{page}", &page_num.to_string())
                .replace("{pages}", &page_count.to_string());

            let (page_id, x0, y0, x1, y1, rot) = {
                let page = writer
                    .document()
                    .page(page_idx)
                    .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
                let eff = page.effective_box();
                let rot = ((page.rotate % 360) + 360) % 360;
                (
                    page.id,
                    eff.x0 as f32,
                    eff.y0 as f32,
                    eff.x1 as f32,
                    eff.y1 as f32,
                    rot,
                )
            };
            let (page_w, page_h) = (x1 - x0, y1 - y0);
            let margin = 36.0_f32.min(page_w / 8.0);

            let (header_bytes, h_unmappable) = encode_pdf_text(header_text);
            let (footer_bytes, f_unmappable) = encode_pdf_text(&formatted_footer);
            if h_unmappable > 0 || f_unmappable > 0 {
                let mut stamps = Vec::new();
                if !header_text.is_empty() {
                    stamps.push(StampItem::Text {
                        text: header_text.to_string(),
                        x: (x0 + margin) as f64,
                        y: (y0 + page_h - margin - 10.0).max(y0 + 10.0) as f64,
                        font: "Helvetica".to_string(),
                        size: 10.0,
                        color: (0.2, 0.2, 0.2),
                    });
                }
                if !formatted_footer.is_empty() {
                    stamps.push(StampItem::Text {
                        text: formatted_footer,
                        x: (x0 + margin) as f64,
                        y: (y0 + margin).max(y0 + 10.0) as f64,
                        font: "Helvetica".to_string(),
                        size: 10.0,
                        color: (0.2, 0.2, 0.2),
                    });
                }
                writer
                    .stamp_page(page_idx, &stamps)
                    .map_err(|e| PdfError::EngineError(e.to_string().into()))?;
                continue;
            }

            let mut stream = Vec::with_capacity(256);
            use std::io::Write as _;
            stream.extend_from_slice(b"q\nBT\n/F1 10 Tf\n0.2 0.2 0.2 rg\n");

            if !header_text.is_empty() {
                let [a, b, c, d, tx, ty] = match rot {
                    90 => [
                        0.0,
                        1.0,
                        -1.0,
                        0.0,
                        (x1 - margin - 10.0).max(x0 + 10.0),
                        y0 + margin,
                    ],
                    180 => [
                        -1.0,
                        0.0,
                        0.0,
                        -1.0,
                        x1 - margin,
                        (y0 + margin + 10.0).min(y1 - 10.0),
                    ],
                    270 => [
                        0.0,
                        -1.0,
                        1.0,
                        0.0,
                        x0 + margin,
                        (y1 - margin - 10.0).max(y0 + 10.0),
                    ],
                    _ => [
                        1.0,
                        0.0,
                        0.0,
                        1.0,
                        x0 + margin,
                        (y0 + page_h - margin - 10.0).max(y0 + 10.0),
                    ],
                };
                if h_unmappable > 0 {
                    tracing::warn!(
                        "Header has {h_unmappable} character(s) outside WinAnsiEncoding \
                         on rotated page {}; substituted '?'",
                        page_num
                    );
                }
                let _ = writeln!(stream, "{a} {b} {c} {d} {tx} {ty} Tm");
                Self::push_pdf_literal_str(&mut stream, &header_bytes);
                stream.extend_from_slice(b" Tj\n");
            }

            if !formatted_footer.is_empty() {
                let [a, b, c, d, tx, ty] = match rot {
                    90 => [
                        0.0,
                        1.0,
                        -1.0,
                        0.0,
                        (x0 + margin).min(x1 - 10.0),
                        y0 + margin,
                    ],
                    180 => [
                        -1.0,
                        0.0,
                        0.0,
                        -1.0,
                        x1 - margin,
                        (y1 - margin - 10.0).max(y0 + 10.0),
                    ],
                    270 => [
                        0.0,
                        -1.0,
                        1.0,
                        0.0,
                        (x1 - margin).max(x0 + 10.0),
                        (y1 - margin - 10.0).max(y0 + 10.0),
                    ],
                    _ => [
                        1.0,
                        0.0,
                        0.0,
                        1.0,
                        x0 + margin,
                        (y0 + margin).max(y0 + 10.0),
                    ],
                };
                if f_unmappable > 0 {
                    tracing::warn!(
                        "Footer has {f_unmappable} character(s) outside WinAnsiEncoding \
                         on rotated page {}; substituted '?'",
                        page_num
                    );
                }
                let _ = writeln!(stream, "{a} {b} {c} {d} {tx} {ty} Tm");
                Self::push_pdf_literal_str(&mut stream, &footer_bytes);
                stream.extend_from_slice(b" Tj\n");
            }

            stream.extend_from_slice(b"ET\nQ\n");

            Self::append_overlay_stream(
                &mut writer,
                page_id,
                [x0 as f64, y0 as f64, x1 as f64, y1 as f64],
                &stream,
                font_ref_id,
                None,
            )?;
        }

        let mut bytes = Vec::new();
        writer
            .write(std::io::Cursor::new(&mut bytes))
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &bytes)?;

        tracing::info!(
            "Header/Footer applied to {} pages -> {}",
            page_count,
            output_path
        );
        Ok(output_path.to_string())
    }

    /// Incrementally update an existing annotation object's rect, color, and/or
    /// contents in-place with automatic `/AP` regeneration.
    pub fn update_annotation_in_place(
        &self,
        doc_id: DocumentId,
        annot_id: zpdf::ObjectId,
        rect: Option<[f64; 4]>,
        color: Option<(f64, f64, f64)>,
        contents: Option<&str>,
        output_path: &str,
    ) -> PdfResult<String> {
        let path = self
            .paths
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?;
        let doc_bytes = read_document_bytes_shared(path)?;
        let pass = self.password_for_doc(doc_id);
        let mut writer = IncrementalWriter::from_shared_with_password(doc_bytes, pass)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        if let Some([x0, y0, x1, y1]) = rect {
            writer
                .update_annotation_rect(annot_id, zpdf::Rect::new(x0, y0, x1, y1))
                .map_err(|e| PdfError::IoError(e.to_string()))?;
        }
        if let Some((r, g, b)) = color {
            writer
                .update_annotation_color(annot_id, (r, g, b))
                .map_err(|e| PdfError::IoError(e.to_string()))?;
        }
        if let Some(text) = contents {
            writer
                .update_annotation_contents(annot_id, text)
                .map_err(|e| PdfError::IoError(e.to_string()))?;
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        writer
            .write(&mut buf)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &buf.into_inner())?;
        Ok(output_path.to_string())
    }

    /// Overlay a named rubber stamp (e.g. "APPROVED", "DRAFT") on `page_num` (0-based) of the
    /// document identified by `doc_id`, writing the incremental update to `output_path`.
    pub fn apply_stamp(
        &self,
        doc_id: DocumentId,
        page_num: usize,
        label: &str,
        output_path: &str,
    ) -> PdfResult<String> {
        let path = self
            .paths
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?;
        let doc_bytes = read_document_bytes_shared(path)?;

        // Determine stamp colour by label (DeviceRGB, each in 0..1)
        let (r, g, b) = match label {
            "APPROVED" => (0.0, 0.5, 0.0),
            "REJECTED" => (0.8, 0.0, 0.0),
            "CONFIDENTIAL" => (0.6, 0.0, 0.6),
            "DRAFT" => (0.8, 0.4, 0.0),
            _ => (0.0, 0.0, 0.8), // FINAL / other
        };

        let stamp = StampItem::Text {
            text: label.to_string(),
            x: 50.0,
            y: 50.0,
            font: "Helvetica-Bold".to_string(),
            size: 36.0,
            color: (r, g, b),
        };
        let pass = self.password_for_doc(doc_id);
        let mut writer = IncrementalWriter::from_shared_with_password(doc_bytes, pass)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        writer
            .stamp_page(page_num, &[stamp])
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        // write() takes Write+Seek; use a Vec<u8> wrapped in Cursor
        let mut buf = std::io::Cursor::new(Vec::new());
        writer
            .write(&mut buf)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &buf.into_inner())?;
        tracing::info!(
            "Applied stamp '{}' on page {} -> {}",
            label,
            page_num,
            output_path
        );
        Ok(output_path.to_string())
    }

    /// Overlay an image stamp (JPEG passthrough or PNG/WebP/BMP with optional `/SMask`
    /// alpha) onto `page_num` (0-based) using [`zpdf_writer::StampImage`].
    #[allow(clippy::too_many_arguments)]
    pub fn apply_image_stamp(
        &self,
        doc_id: DocumentId,
        page_num: usize,
        image_path: &str,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        output_path: &str,
    ) -> PdfResult<String> {
        use zpdf_writer::stamp::{StampImage, jpeg_dimensions};

        let path = self
            .paths
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentPathNotFound))?;
        let doc_bytes = read_document_bytes_shared(path)?;
        let img_bytes = read_input_capped(image_path)?;

        let stamp_image = if let Some((w, h, components)) = jpeg_dimensions(&img_bytes) {
            StampImage::Jpeg {
                data: img_bytes,
                width: w,
                height: h,
                components,
            }
        } else {
            let dyn_img = image::load_from_memory(&img_bytes)
                .map_err(|e| PdfError::IoError(format!("Unsupported image '{image_path}': {e}")))?;
            let rgba = dyn_img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let raw = rgba.into_raw();
            let (pixels, _) = raw.as_chunks::<4>();
            let has_alpha = pixels.iter().any(|px| px[3] < 255);
            if has_alpha {
                StampImage::Rgba8 {
                    width: w,
                    height: h,
                    pixels: raw,
                }
            } else {
                let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
                for px in pixels {
                    rgb.extend_from_slice(&px[..3]);
                }
                StampImage::Rgb8 {
                    width: w,
                    height: h,
                    pixels: rgb,
                }
            }
        };

        let stamp = StampItem::Image {
            image: stamp_image,
            x,
            y,
            width,
            height,
        };
        let pass = self.password_for_doc(doc_id);
        let mut writer = IncrementalWriter::from_shared_with_password(doc_bytes, pass)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        writer
            .stamp_page(page_num, &[stamp])
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        let mut buf = std::io::Cursor::new(Vec::new());
        writer
            .write(&mut buf)
            .map_err(|e| PdfError::IoError(e.to_string()))?;
        write_pdf_output(output_path, &buf.into_inner())?;
        tracing::info!(
            "Applied image stamp '{}' on page {} -> {}",
            image_path,
            page_num,
            output_path
        );
        Ok(output_path.to_string())
    }
}
