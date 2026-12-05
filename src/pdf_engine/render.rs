use super::*;

impl DocumentStore {
    pub(super) fn render_page_internal(
        &mut self,
        doc_id: DocumentId,
        page_num: usize,
        options: RenderOptions,
        is_thumbnail: bool,
    ) -> PdfResult<crate::models::RenderResult> {
        let rounded_scale = (options.scale * 100.0).round() as u32;
        // `options.quality` is unused during rasterization, and `options.filter`
        // is applied as a fast post-process on the unfiltered base bitmap.
        // Canonicalizing both fields ensures thumbnails, quality levels, and
        // colour filters (e.g. toggling Midnight mode) share one cached base
        // bitmap instead of re-rasterizing and duplicating RAM.
        let cache_key = RenderKey {
            doc_id,
            page_num,
            scale: rounded_scale,
            rotation: options.rotation,
            auto_crop: if is_thumbnail {
                false
            } else {
                options.auto_crop
            },
            quality: RenderQuality::Low,
            filter: RenderFilter::None,
        };

        // Capture the cache generation *before* rendering. If the document is
        // invalidated while this render is in flight (another worker processing a
        // layer toggle, or this document being closed), `put_if_current` below
        // will decline to store the now-stale bitmap.
        let render_generation = self.render_cache.generation(doc_id);

        if let Some(base) = self.render_cache.get(&cache_key) {
            if options.filter == RenderFilter::None {
                return Ok(base);
            }
            let mut filtered = base.data.to_vec();
            Self::apply_filter(&mut filtered, options.filter);
            return Ok(crate::models::RenderResult {
                width: base.width,
                height: base.height,
                data: filtered.into(),
            });
        }

        let oc_hash = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            if let Some(overrides) = self.oc_visibility.get(&doc_id) {
                let mut pairs: Vec<(u32, u16, bool)> =
                    overrides.iter().map(|(id, &v)| (id.0, id.1, v)).collect();
                pairs.sort_unstable();
                pairs.hash(&mut hasher);
            }
            hasher.finish()
        };

        let page_img = if !is_thumbnail
            && let Some(cached_dl) = self.display_list_cache.iter().find(|e| {
                e.doc_id == doc_id
                    && e.page_num == page_num
                    && e.rotation == options.rotation
                    && e.oc_hash == oc_hash
                    && options.scale <= e.interpreted_scale * 1.05
            }) {
            let images = self.image_caches.entry(doc_id).or_default();
            CpuRenderer::new()
                .with_fonts(&cached_dl.fonts)
                .with_images(images)
                .with_stage_timing(tracing::enabled!(tracing::Level::DEBUG))
                .render_display_list(&cached_dl.display_list, options.scale)
                .map_err(|e| PdfError::RenderFailed(e.to_string()))?
        } else {
            let doc = self
                .documents
                .get(&doc_id)
                .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
            let page = doc
                .page(page_num)
                .map_err(|_| PdfError::PageNotFound(page_num))?;

            let mut fonts = doc.load_page_fonts(&page);
            let images = self.image_caches.entry(doc_id).or_default();
            let (content, _) = doc
                .page_content_with_diagnostics(&page)
                .map_err(|e| PdfError::RenderFailed(e.to_string()))?;
            let page_rect = page.effective_box();

            // Incorporate custom option rotation into the display list rotation.
            //
            // `with_image_cache_limit` is mandatory here: `ContentInterpreter::new`
            // inherits `ParseLimits::default()`, whose `max_image_cache_bytes` is
            // 1 GiB, and `images` below is the document-lifetime cache. Without
            // this line the store silently retains up to a gigabyte of decoded
            // pixels per open document.
            let pdfbull_rects: Vec<[f64; 4]> = page
                .annots
                .iter()
                .filter_map(|&id| {
                    let obj = doc.file().resolve(id).ok()?;
                    if !is_pdfbull_annotation(&obj) {
                        return None;
                    }
                    let arr = obj.as_dict().ok()?.get("Rect")?.as_array().ok()?;
                    match arr {
                        [a, b, c, d] => Some([
                            a.as_f64().ok()?,
                            b.as_f64().ok()?,
                            c.as_f64().ok()?,
                            d.as_f64().ok()?,
                        ]),
                        _ => None,
                    }
                })
                .collect();
            let external_annotations: Vec<zpdf::Annotation> = doc
                .page_annotations(&page)
                .into_iter()
                .filter(|a| {
                    !pdfbull_rects.iter().any(|r| {
                        (a.rect.x0 - r[0]).abs() < 0.01
                            && (a.rect.y0 - r[1]).abs() < 0.01
                            && (a.rect.x1 - r[2]).abs() < 0.01
                            && (a.rect.y1 - r[3]).abs() < 0.01
                    })
                })
                .collect();

            let output_intent = zpdf::output_intent_cmyk_profile(
                doc.file(),
                doc.page_output_intents(&page),
                &doc.output_intents(),
                &mut self.icc_cache,
            );

            let mut interp = ContentInterpreter::new(page_rect)
                .with_image_cache_limit(self.image_cache_bytes)
                .with_page_rotation(page.rotate + options.rotation)
                .with_page_user_unit(page.user_unit)
                .with_fonts(&mut fonts)
                .with_shared_fonts(doc)
                .with_document(doc.file(), &page.resources)
                .with_images(images)
                .with_colors(&mut self.icc_cache)
                .with_annotations(&external_annotations);

            if let Some(profile) = output_intent {
                interp = interp.with_output_intent_cmyk(profile);
            }

            if let Some(scale) = CpuRenderer::new().raster_scale(page_rect, options.scale) {
                interp = interp
                    .with_image_downscale(scale)
                    .with_clip_elision_scale(scale);
            }

            // Build optional-content config with user visibility overrides applied.
            let oc_for_render: Option<zpdf::OcConfig> =
                self.oc_configs.get(&doc_id).map(|base_oc| {
                    if let Some(overrides) = self.oc_visibility.get(&doc_id)
                        && !overrides.is_empty()
                    {
                        apply_oc_overrides(
                            base_oc,
                            overrides,
                            self.oc_groups
                                .get(&doc_id)
                                .map_or(&[][..], |v| v.as_slice()),
                        )
                    } else {
                        base_oc.clone()
                    }
                });

            if let Some(ref oc) = oc_for_render {
                interp = interp.with_optional_content(oc);
            }

            let debug_stats = tracing::enabled!(tracing::Level::DEBUG);
            interp = interp.with_work_timing(debug_stats);
            let (display_list, interp_stats) = interp.interpret_with_stats(&content);

            let mut renderer = CpuRenderer::new()
                .with_fonts(&fonts)
                .with_images(images)
                .with_stage_timing(true);
            let rendered = renderer
                .render_display_list(&display_list, options.scale)
                .map_err(|e| PdfError::RenderFailed(e.to_string()))?;
            let interp_ms = interp_stats.total_ns / 1_000_000;
            let raster_ms = renderer.stage_stats().map_or(0, |s| s.total_ns / 1_000_000);
            if debug_stats {
                tracing::debug!(
                    page = page_num,
                    interp_ms,
                    operators = interp_stats.operators_executed,
                    path_ms = interp_stats.path_ns / 1_000_000,
                    paint_ms = interp_stats.paint_ns / 1_000_000,
                    text_ms = interp_stats.text_ns / 1_000_000,
                    image_ms = interp_stats.image_ns / 1_000_000,
                    form_ms = interp_stats.form_ns / 1_000_000,
                    shading_ms = interp_stats.shading_ns / 1_000_000,
                    font_repairs = interp_stats.font_repairs,
                    "Page interpret stage diagnostics"
                );
            }
            if let Some(stats) = renderer.stage_stats() {
                if debug_stats {
                    tracing::debug!(
                        page = page_num,
                        total_ms = stats.total_ns / 1_000_000,
                        glyphs = stats.glyphs,
                        glyph_ms = stats.glyph_ns() / 1_000_000,
                        fills = stats.fills,
                        fill_ms = stats.fill_ns / 1_000_000,
                        strokes = stats.strokes,
                        stroke_ms = stats.stroke_ns / 1_000_000,
                        images = stats.images,
                        image_ms = stats.image_ns / 1_000_000,
                        masks = stats.soft_mask_planes,
                        mask_ms = stats.soft_mask_ns / 1_000_000,
                        "Page render stage diagnostics"
                    );
                }
                if !is_thumbnail && interp_ms + raster_ms > 100 {
                    tracing::info!(
                        "Slow page {} render ({} ms total: {} ms interpret / {} ops, {} ms raster: {} glyphs, {} fills, {} images)",
                        page_num + 1,
                        interp_ms + raster_ms,
                        interp_ms,
                        interp_stats.operators_executed,
                        raster_ms,
                        stats.glyphs,
                        stats.fills,
                        stats.images,
                    );
                }
            }
            if !is_thumbnail {
                self.display_list_cache.retain(|e| {
                    !(e.doc_id == doc_id
                        && e.page_num == page_num
                        && e.rotation == options.rotation)
                });
                if self.display_list_cache.len() >= 4 {
                    self.display_list_cache.remove(0);
                }
                self.display_list_cache.push(DisplayListCacheEntry {
                    doc_id,
                    page_num,
                    rotation: options.rotation,
                    oc_hash,
                    interpreted_scale: options.scale,
                    display_list,
                    fonts,
                });
            }
            rendered
        };
        let w = page_img.width;
        let h = page_img.height;

        let (final_w, final_h, final_data) = if !is_thumbnail && options.auto_crop {
            let result_data = page_img.data;

            if let Some((x1, y1, x2, y2)) = Self::detect_content_bbox_parallel(&result_data, w, h) {
                let crop_w = (x2 - x1) + 1;
                let crop_h = (y2 - y1) + 1;
                let mut cropped = Vec::with_capacity((crop_w * crop_h * 4) as usize);
                for y in y1..=y2 {
                    let start = ((y * w + x1) * 4) as usize;
                    let end = ((y * w + x2 + 1) * 4) as usize;
                    cropped.extend_from_slice(&result_data[start..end]);
                }
                (crop_w, crop_h, cropped)
            } else {
                (w, h, result_data)
            }
        } else {
            (w, h, page_img.data)
        };

        let base = crate::models::RenderResult {
            width: final_w,
            height: final_h,
            data: final_data.into(),
        };

        // Store only if the document has not changed since this render started.
        // The caller still gets its bitmap either way -- it is correct for the
        // state it rendered -- it just must not become the cached answer for
        // subsequent requests.
        self.render_cache
            .put_if_current(cache_key, base.clone(), render_generation);

        if options.filter == RenderFilter::None {
            Ok(base)
        } else {
            let mut filtered = base.data.to_vec();
            Self::apply_filter(&mut filtered, options.filter);
            Ok(crate::models::RenderResult {
                width: base.width,
                height: base.height,
                data: filtered.into(),
            })
        }
    }

    pub fn render_page(
        &mut self,
        doc_id: DocumentId,
        page_num: usize,
        options: RenderOptions,
    ) -> PdfResult<crate::models::RenderResult> {
        self.render_page_internal(doc_id, page_num, options, false)
    }

    pub fn render_thumbnail(
        &mut self,
        doc_id: DocumentId,
        page_num: usize,
        options: RenderOptions,
    ) -> PdfResult<crate::models::RenderResult> {
        self.render_page_internal(doc_id, page_num, options, true)
    }

    pub fn export_page_as_image(
        &self,
        doc_id: DocumentId,
        page_num: usize,
        scale: f32,
    ) -> PdfResult<Vec<u8>> {
        self.export_page_as_image_with_options(doc_id, page_num, scale, false)
    }

    pub fn export_page_as_image_with_options(
        &self,
        doc_id: DocumentId,
        page_num: usize,
        scale: f32,
        use_zopfli: bool,
    ) -> PdfResult<Vec<u8>> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let page = doc
            .page(page_num)
            .map_err(|_| PdfError::PageNotFound(page_num))?;

        let mut fonts = doc.load_page_fonts(&page);
        let mut images = ImageCache::new();
        let annotations = doc.page_annotations(&page);
        let (content, _) = doc
            .page_content_with_diagnostics(&page)
            .map_err(|e| PdfError::RenderFailed(e.to_string()))?;

        let display_list = ContentInterpreter::new(page.effective_box())
            .with_image_cache_limit(self.image_cache_bytes)
            .with_page_rotation(page.rotate)
            .with_page_user_unit(page.user_unit)
            .with_fonts(&mut fonts)
            .with_shared_fonts(doc)
            .with_document(doc.file(), &page.resources)
            .with_images(&mut images)
            .with_annotations(&annotations)
            .interpret(&content);

        let mut renderer = CpuRenderer::new()
            .with_fonts(&fonts)
            .with_images(&images)
            .with_stage_timing(tracing::enabled!(tracing::Level::DEBUG));
        let page_img = renderer
            .render_display_list(&display_list, scale)
            .map_err(|e| PdfError::RenderFailed(e.to_string()))?;
        if let Some(stats) = renderer.stage_stats() {
            tracing::debug!(
                page = page_num,
                total_ms = stats.total_ns / 1_000_000,
                glyphs = stats.glyphs,
                "PNG export render stage diagnostics"
            );
        }
        let width = page_img.width as usize;
        let height = page_img.height as usize;

        let image = Image::from_u8(
            &page_img.data,
            width,
            height,
            zune_core::colorspace::ColorSpace::RGBA,
        );
        let out_buf = image
            .write_to_vec(ImageFormat::PNG)
            .map_err(|e| PdfError::RenderFailed(format!("{e:?}")))?;

        if use_zopfli {
            return Self::optimize_png_lossless(&out_buf, true);
        }
        Ok(out_buf)
    }

    /// Extract all decoded raster images from `doc_id` using `ConversionMode::Rich`
    /// and save them as PNG files in `output_dir`. Returns the count of exported images.
    pub fn extract_all_images(&self, doc_id: DocumentId, output_dir: &str) -> PdfResult<usize> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let out_path = std::path::Path::new(output_dir);
        if !out_path.is_dir() {
            return Err(PdfError::IoError(
                "Output directory does not exist".to_string(),
            ));
        }
        let page_indices: Vec<usize> = (0..doc.page_count()).collect();
        let opts = zpdf::ConversionOptions {
            mode: zpdf::ConversionMode::Rich,
            use_structure: false,
        };
        let converted = zpdf::convert_pdf(doc, &page_indices, opts).map_err(|e| {
            PdfError::EngineError(EngineErrorKind::Generic(format!(
                "Image extraction failed: {e:?}"
            )))
        })?;
        let mut count = 0usize;
        for page in &converted.pages {
            for (img_idx, c_img) in page.images.iter().enumerate() {
                let decoded = &c_img.image;
                let image = Image::from_u8(
                    &decoded.data,
                    decoded.width as usize,
                    decoded.height as usize,
                    zune_core::colorspace::ColorSpace::RGBA,
                );
                if let Ok(png_bytes) = image.write_to_vec(ImageFormat::PNG) {
                    let file_path =
                        out_path.join(format!("page_{}_img_{}.png", page.index + 1, img_idx + 1));
                    std::fs::write(&file_path, &png_bytes)
                        .map_err(|e| PdfError::IoError(e.to_string()))?;
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// Losslessly optimize an exported PNG image using `oxipng` (with optional
    /// Zopfli maximum compression).
    pub fn optimize_png_lossless(png_bytes: &[u8], use_zopfli: bool) -> PdfResult<Vec<u8>> {
        let mut opts = oxipng::Options::from_preset(if use_zopfli { 6 } else { 2 });
        if use_zopfli {
            opts.deflater = oxipng::Deflater::Zopfli(oxipng::ZopfliOptions::default());
        }
        oxipng::optimize_from_memory(png_bytes, &opts)
            .map_err(|e| PdfError::RenderFailed(format!("PNG optimization failed: {e}")))
    }

    pub(super) fn detect_content_bbox_parallel(
        data: &[u8],
        width: u32,
        height: u32,
    ) -> Option<(u32, u32, u32, u32)> {
        if width == 0 || height == 0 {
            return None;
        }
        let bbox = if data.len() < 64 * 1024 {
            let mut acc: Option<(u32, u32, u32, u32)> = None;
            for (idx, pixel) in data.as_chunks::<4>().0.iter().enumerate() {
                if pixel[0] <= WHITE_THRESHOLD
                    || pixel[1] <= WHITE_THRESHOLD
                    || pixel[2] <= WHITE_THRESHOLD
                {
                    let x = (idx as u32) % width;
                    let y = (idx as u32) / width;
                    if let Some((min_x, min_y, max_x, max_y)) = acc {
                        acc = Some((min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y)));
                    } else {
                        acc = Some((x, y, x, y));
                    }
                }
            }
            acc
        } else {
            data.par_chunks_exact(4)
                .enumerate()
                .fold(
                    || None::<(u32, u32, u32, u32)>,
                    |acc, (idx, pixel)| {
                        if pixel[0] <= WHITE_THRESHOLD
                            || pixel[1] <= WHITE_THRESHOLD
                            || pixel[2] <= WHITE_THRESHOLD
                        {
                            let x = (idx as u32) % width;
                            let y = (idx as u32) / width;
                            if let Some((min_x, min_y, max_x, max_y)) = acc {
                                Some((min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y)))
                            } else {
                                Some((x, y, x, y))
                            }
                        } else {
                            acc
                        }
                    },
                )
                .reduce(
                    || None,
                    |a, b| match (a, b) {
                        (Some(a), Some(b)) => {
                            Some((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
                        }
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    },
                )
        };

        bbox.map(|(min_x, min_y, max_x, max_y)| {
            (
                min_x.saturating_sub(BBOX_MARGIN),
                min_y.saturating_sub(BBOX_MARGIN),
                (max_x + BBOX_MARGIN).min(width.saturating_sub(1)),
                (max_y + BBOX_MARGIN).min(height.saturating_sub(1)),
            )
        })
    }

    #[allow(clippy::suboptimal_flops)]
    pub fn apply_filter(data: &mut [u8], filter: RenderFilter) {
        match filter {
            RenderFilter::Inverted => {
                data.par_chunks_exact_mut(4).for_each(|pixel| {
                    pixel[0] = 255 - pixel[0];
                    pixel[1] = 255 - pixel[1];
                    pixel[2] = 255 - pixel[2];
                });
            }
            RenderFilter::Eco => {
                data.par_chunks_exact_mut(4).for_each(|pixel| {
                    let avg = (pixel[0] as u32 + pixel[1] as u32 + pixel[2] as u32) / 3;
                    if avg > 200 {
                        pixel[0] = 255;
                        pixel[1] = 255;
                        pixel[2] = 255;
                    }
                });
            }
            RenderFilter::BlackWhite => {
                data.par_chunks_exact_mut(4).for_each(|pixel| {
                    let avg = (pixel[0] as u32 + pixel[1] as u32 + pixel[2] as u32) / 3;
                    let val = if avg > 128 { 255 } else { 0 };
                    pixel[0] = val;
                    pixel[1] = val;
                    pixel[2] = val;
                });
            }
            RenderFilter::Lighten => {
                data.par_chunks_exact_mut(4).for_each(|pixel| {
                    pixel[0] = pixel[0].saturating_add(20);
                    pixel[1] = pixel[1].saturating_add(20);
                    pixel[2] = pixel[2].saturating_add(20);
                });
            }
            RenderFilter::NoShadow => {
                data.par_chunks_exact_mut(4).for_each(|pixel| {
                    if pixel[0] > NO_SHADOW_THRESHOLD
                        && pixel[1] > NO_SHADOW_THRESHOLD
                        && pixel[2] > NO_SHADOW_THRESHOLD
                    {
                        pixel[0] = 255;
                        pixel[1] = 255;
                        pixel[2] = 255;
                    }
                });
            }
            RenderFilter::Sepia => {
                data.par_chunks_exact_mut(4).for_each(|pixel| {
                    let r = pixel[0] as f32;
                    let g = pixel[1] as f32;
                    let b = pixel[2] as f32;
                    pixel[0] = (r * 0.393 + g * 0.769 + b * 0.189).min(255.0) as u8;
                    pixel[1] = (r * 0.349 + g * 0.686 + b * 0.168).min(255.0) as u8;
                    pixel[2] = (r * 0.272 + g * 0.534 + b * 0.131).min(255.0) as u8;
                });
            }
            RenderFilter::Grayscale => {
                data.par_chunks_exact_mut(4).for_each(|pixel| {
                    let luma =
                        (pixel[0] as u32 * 299 + pixel[1] as u32 * 587 + pixel[2] as u32 * 114)
                            / 1000;
                    pixel[0] = luma as u8;
                    pixel[1] = luma as u8;
                    pixel[2] = luma as u8;
                });
            }
            RenderFilter::None => {}
        }
    }

    pub fn export_page_svg(&self, doc_id: DocumentId, page_num: usize) -> PdfResult<String> {
        let doc = self
            .documents
            .get(&doc_id)
            .ok_or(PdfError::EngineError(EngineErrorKind::DocumentNotFound))?;
        let interpreted =
            zpdf::interpret_page(doc, page_num, zpdf::PageInterpretOptions::default())
                .map_err(|e| PdfError::RenderFailed(e.to_string()))?;

        let svg = zpdf_svg_export::display_list_to_svg(
            &interpreted.display_list,
            &interpreted.fonts,
            &interpreted.images,
            &zpdf_svg_export::SvgOptions::default(),
        );
        Ok(svg)
    }
}
