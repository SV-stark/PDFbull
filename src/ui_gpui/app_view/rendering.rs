use super::*;

impl PdfbullView {
    pub(super) fn drop_all_rendered_pages(&mut self, cx: &mut Context<Self>) {
        for (_, img) in self.viewport.rendered_pages.drain() {
            cx.drop_image(img, None);
        }
    }

    pub(super) fn drop_all_thumbnails(&mut self, cx: &mut Context<Self>) {
        for (_, img) in self.sidebar.thumbnails.drain() {
            cx.drop_image(img, None);
        }
    }

    pub fn sync_viewport_to_active_tab(&mut self, cx: &mut Context<Self>) {
        // Detach from `self.tabs` up front: the work below mutates `self`, and
        // holding a borrow into the tab list across those calls will not
        // borrow-check.
        let Some((doc_id, path, tab_title)) = self
            .tabs
            .tabs
            .get(self.tabs.active_tab_index)
            .map(|t| (t.doc_id, t.path.clone(), t.title.clone()))
        else {
            self.active_doc_id = None;
            self.drop_all_rendered_pages(cx);
            self.viewport.reset_for_document();
            self.viewport.total_pages = 0;
            self.drop_all_thumbnails(cx);
            self.sidebar.clear_bookmarks(cx);
            self.sidebar.attachments.clear();
            self.sidebar.layers.clear();
            self.sidebar.links.clear();
            self.rendering_pages.clear();
            if let Some(wh) = self.window_handle {
                let _ = wh.update(cx, |_, window, _| {
                    window.set_window_title("PDFbull");
                });
            }
            return;
        };
        if let Some(wh) = self.window_handle {
            let window_title = format!("{tab_title} — PDFbull");
            let _ = wh.update(cx, |_, window, _| {
                window.set_window_title(&window_title);
            });
        }
        let switched = self.active_doc_id != doc_id;
        if switched {
            // Remember where the outgoing document was, so coming back to
            // this tab lands on the same page instead of page 1.
            self.remember_active_position();
            // Keep the outgoing document's annotations before the reset wipes
            // them. Without this, returning to a tab showed an empty canvas and
            // the next Ctrl+S sent an empty list, which deleted every
            // previously saved annotation from the file.
            self.stash_active_annotations();
            self.active_doc_id = doc_id;
            // Full per-document reset. The old code cleared only the render
            // caches, so switching tabs leaked the previous document's text
            // layer, search hits, page origins, scroll offset and — worst of
            // all — its annotations, which then got saved into the new
            // document's file.
            self.drop_all_rendered_pages(cx);
            self.viewport.reset_for_document();
            self.drop_all_thumbnails(cx);
            self.sidebar.clear_bookmarks(cx);
            self.sidebar.attachments.clear();
            self.sidebar.layers.clear();
            self.sidebar.links.clear();
            // `doc_metadata` is deliberately NOT cleared here. It is
            // per-document cache state, like `doc_geometry` below, not
            // transient view state like the sidebar panels: its entries are
            // dropped by the tab-close paths instead. Clearing the whole map
            // here means open A, switch to B, switch back to A and the
            // Properties dialog reopens with every field blanked, because
            // nothing re-requests `LoadDocumentMeta` on a tab switch — the
            // information dictionary is only fetched at `open_pdf_path`.
            self.sidebar.reset_search(cx);
            self.rendering_pages.clear();
            self.dialogs.signatures.clear();

            // Put this document's annotations back, or re-read them if it has
            // no cached set — a document must never be left silently
            // annotation-free.
            if let Some(doc_id) = doc_id
                && !self.restore_annotations_for(doc_id)
                && let Some(path) = path.clone()
            {
                self.request_annotations(doc_id, path, cx);
            }
        }
        // Restore *this* document's geometry. The previous guard
        // (`total_pages == 0 || page_width <= 0.0`) could never be true once a
        // document had been opened, so the viewport kept whichever document was
        // opened last — leaving the strip too short to scroll. Cached geometry
        // makes activation cheap; a document with no cached entry is derived
        // once and then remembered, so the expensive whole-file parse still
        // happens at most once per document rather than on every switch.
        if let Some(doc_id) = doc_id {
            let geometry = match self.doc_geometry.get(&doc_id).copied() {
                Some(g) => Some(g),
                None => Some(DocGeometry {
                    page_count: 1,
                    page_width: 595.0,
                    page_height: 842.0,
                }),
            };
            if let Some(g) = geometry {
                self.viewport.total_pages = g.page_count;
                self.viewport.page_width = g.page_width;
                self.viewport.page_height = g.page_height;
                // A document with fewer pages than the one we came from would
                // otherwise leave `current_page` past the end.
                if self.viewport.current_page >= self.viewport.total_pages {
                    self.viewport.current_page = self.viewport.total_pages.saturating_sub(1);
                }
            }
            // Per-page `/Rotate`, restored with the geometry. Without this,
            // switching tabs on a rotated document silently dropped the rotation
            // map and painted every overlay against an unrotated page.
            self.viewport.page_rotations = self
                .tabs
                .tabs
                .get(self.tabs.active_tab_index)
                .map(|t| t.page_rotations.clone())
                .unwrap_or_default();
        }
        self.render_needed_pages(cx);
        if switched {
            self.restore_active_position(cx);
        }
    }

    pub fn render_needed_pages(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            return;
        };
        let total = self.viewport.total_pages;
        if total == 0 {
            return;
        }

        let cur = self.viewport.current_page;
        let pages_to_render: Vec<usize> = match self.viewport.layout_mode {
            super::ribbon::PageLayoutMode::SinglePage => {
                vec![cur.min(total - 1)]
            }
            super::ribbon::PageLayoutMode::TwoPageSpread => {
                // Must agree with the painter, so both call the same helper.
                // Requesting `{cur, cur+1}` while the canvas painted
                // `{even, even+1}` left the left half of the spread permanently
                // unrendered whenever `cur` was odd.
                let (left, right) = super::canvas::two_page_spread_pages(
                    cur,
                    total,
                    self.viewport.standalone_cover,
                );
                match right {
                    Some(r) => vec![left, r],
                    None => vec![left],
                }
            }
            super::ribbon::PageLayoutMode::Continuous => {
                let start = cur.saturating_sub(3);
                let end = (cur + 3).min(total - 1);
                (start..=end).collect()
            }
        };

        // The engine's queue is first-come first-served, so the order requests
        // go out in is the order pages appear. Send the page being looked at
        // first, then its neighbours nearest-first, and only then the text
        // layers: text is needed for selection and search, not for the first
        // paint, and used to sit between the current page and its neighbours.
        let mut pages_to_render = pages_to_render;
        pages_to_render.sort_by_key(|&p| (p.abs_diff(cur), p));
        for &page_idx in &pages_to_render {
            self.request_render_page(doc_id, page_idx, cx);
        }
        for page_idx in pages_to_render {
            if !self.viewport.text_cache.contains_key(&page_idx) {
                self.request_text_items(doc_id, page_idx, cx);
            }
        }
    }

    pub fn request_render_page(
        &mut self,
        doc_id: crate::models::DocumentId,
        page_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(&rendered_z) = self.viewport.rendered_zoom.get(&page_idx)
            && (rendered_z - self.viewport.zoom).abs() < 0.01
        {
            return;
        }
        if self.rendering_pages.contains(&page_idx) {
            return;
        }

        self.rendering_pages.insert(page_idx);
        let engine_tx = self.engine.cmd_tx.clone();
        let zoom = self.viewport.zoom;
        let rotation = self.viewport.rotation as i32;
        let is_midnight = self.ribbon.midnight_mode;
        let quality = self.dialogs.settings.render_quality;
        let window_handle = self.window_handle;

        cx.spawn(async move |this, cx| {
            let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
            // Scale multiplier based on render quality setting ensures crisp rendering on HiDPI displays
            let scale_mult = match quality {
                crate::pdf_engine::RenderQuality::Low => 1.0,
                crate::pdf_engine::RenderQuality::Medium => 1.5,
                crate::pdf_engine::RenderQuality::High => 2.0,
            };
            let scale = (zoom * scale_mult).clamp(0.75, 8.0);
            let options = crate::pdf_engine::RenderOptions {
                scale,
                rotation,
                filter: if is_midnight {
                    crate::pdf_engine::RenderFilter::Inverted
                } else {
                    crate::pdf_engine::RenderFilter::None
                },
                auto_crop: false,
                quality,
            };

            if let Err(e) = engine_tx
                .send(crate::commands::PdfCommand::Render(
                    doc_id, page_idx, options, resp_tx,
                ))
                .await
            {
                tracing::error!("Failed to send Render command: {e}");
                let _ = this.update(cx, |view, _| {
                    view.rendering_pages.remove(&page_idx);
                });
                return;
            }

            match resp_rx.await {
                Ok(Ok(render_res)) => {
                    crate::startup_report::mark("first page rendered");
                    let (w, h, bgra) = cx
                        .background_executor()
                        .spawn(async move {
                            let mut raw_data = render_res.data.to_vec();
                            crate::ui_gpui::canvas::convert_rgba_to_bgra(&mut raw_data);
                            (render_res.width, render_res.height, raw_data)
                        })
                        .await;

                    let dyn_tex = if let Some(wh) = window_handle
                        && w > 0
                        && h > 0
                    {
                        wh.update(cx, |_, window, _| {
                            window
                                .create_dynamic_texture(
                                    gpui_kit::size(
                                        gpui_kit::DevicePixels(w as i32),
                                        gpui_kit::DevicePixels(h as i32),
                                    ),
                                    &bgra,
                                    w * 4,
                                )
                                .ok()
                        })
                        .ok()
                        .flatten()
                    } else {
                        None
                    };

                    if let Some(tex) = dyn_tex {
                        let page_tex =
                            std::sync::Arc::new(crate::ui_gpui::canvas::PageTexture { tex });
                        let _ = this.update(cx, |view, cx| {
                            if view.active_doc_id == Some(doc_id) {
                                if (view.viewport.zoom - zoom).abs() >= 0.01
                                    || view.viewport.rotation as i32 != rotation
                                    || view.ribbon.midnight_mode != is_midnight
                                {
                                    view.rendering_pages.remove(&page_idx);
                                    view.request_render_page(doc_id, page_idx, cx);
                                    cx.notify();
                                    return;
                                }
                                view.rendering_pages.remove(&page_idx);
                                view.viewport.failed_pages.remove(&page_idx);
                                if let Some(prev) = view.viewport.rendered_pages.remove(&page_idx) {
                                    cx.drop_image(prev, None);
                                }
                                view.viewport.dynamic_pages.insert(page_idx, page_tex);
                                view.viewport.rendered_zoom.insert(page_idx, zoom);

                                let cur = view.viewport.current_page;
                                let radius = (view.dialogs.settings.cache_size / 20).clamp(2, 12);
                                let keep_start = cur.saturating_sub(radius);
                                let keep_end = cur + radius;
                                view.viewport
                                    .dynamic_pages
                                    .retain(|&p, _| p >= keep_start && p <= keep_end);
                                view.viewport
                                    .rendered_zoom
                                    .retain(|&p, _| p >= keep_start && p <= keep_end);
                                cx.notify();
                            }
                        });
                        return;
                    }

                    let render_image = cx
                        .background_executor()
                        .spawn(async move {
                            image::RgbaImage::from_raw(w, h, bgra).map(|buf| {
                                let frame = image::Frame::new(buf);
                                std::sync::Arc::new(RenderImage::new(vec![frame]))
                            })
                        })
                        .await;

                    if let Some(render_image) = render_image {
                        let _ = this.update(cx, |view, cx| {
                            if view.active_doc_id == Some(doc_id) {
                                // Discard stale results whose zoom/rotation/filter
                                // no longer match what is on screen, rather than
                                // caching a bitmap that can never be corrected.
                                if (view.viewport.zoom - zoom).abs() >= 0.01
                                    || view.viewport.rotation as i32 != rotation
                                    || view.ribbon.midnight_mode != is_midnight
                                {
                                    cx.drop_image(render_image, None);
                                    view.rendering_pages.remove(&page_idx);
                                    view.request_render_page(doc_id, page_idx, cx);
                                    cx.notify();
                                    return;
                                }
                                view.rendering_pages.remove(&page_idx);
                                view.viewport.failed_pages.remove(&page_idx);
                                if let Some(prev) = view
                                    .viewport
                                    .rendered_pages
                                    .insert(page_idx, render_image.clone())
                                {
                                    cx.drop_image(prev, None);
                                }
                                view.viewport.rendered_zoom.insert(page_idx, zoom);

                                // Evict full-res page buffers outside the dynamic cache window
                                // driven by cache_size setting to bound memory usage.
                                let cur = view.viewport.current_page;
                                let radius = (view.dialogs.settings.cache_size / 20).clamp(2, 12);
                                let keep_start = cur.saturating_sub(radius);
                                let keep_end = cur + radius;
                                let evicted_keys: Vec<usize> = view
                                    .viewport
                                    .rendered_pages
                                    .keys()
                                    .copied()
                                    .filter(|&p| p < keep_start || p > keep_end)
                                    .collect();
                                for p in evicted_keys {
                                    if let Some(img) = view.viewport.rendered_pages.remove(&p) {
                                        cx.drop_image(img, None);
                                    }
                                }
                                view.viewport
                                    .rendered_zoom
                                    .retain(|&p, _| p >= keep_start && p <= keep_end);

                                // Evict text cache outside a wider ±10 window so that
                                // text selection on recently visited pages still works
                                // without a round-trip, while bounding peak RAM.
                                let tc_start = cur.saturating_sub(10);
                                let tc_end = cur + 10;
                                view.viewport
                                    .text_cache
                                    .retain(|&p, _| p >= tc_start && p <= tc_end);

                                // Request a dedicated low-res thumbnail instead of
                                // re-using the full-resolution canvas image.
                                if view.sidebar.is_open
                                    && !view.sidebar.thumbnails.contains_key(&page_idx)
                                {
                                    view.request_thumbnail(doc_id, page_idx, cx);
                                }

                                if !view.viewport.text_cache.contains_key(&page_idx) {
                                    view.request_text_items(doc_id, page_idx, cx);
                                }
                                if (view.viewport.zoom - zoom).abs() >= 0.01 {
                                    view.request_render_page(doc_id, page_idx, cx);
                                }
                                cx.notify();
                            }
                        });
                    } else {
                        tracing::error!("Failed to create RgbaImage for page {page_idx}");
                        let _ = this.update(cx, |view, _| {
                            if view.active_doc_id == Some(doc_id) {
                                view.rendering_pages.remove(&page_idx);
                            }
                        });
                    }
                }
                Ok(Err(e)) => {
                    tracing::error!("Render page {page_idx} error: {e:?}");
                    let _ = this.update(cx, |view, cx| {
                        if view.active_doc_id == Some(doc_id) {
                            view.rendering_pages.remove(&page_idx);
                            view.viewport.failed_pages.insert(page_idx);
                            cx.notify();
                        }
                    });
                }
                Err(e) => {
                    tracing::error!("Render response dropped: {e}");
                    let _ = this.update(cx, |view, _| {
                        if view.active_doc_id == Some(doc_id) {
                            view.rendering_pages.remove(&page_idx);
                        }
                    });
                }
            }
        })
        .detach();
    }

    pub fn request_text_items(
        &mut self,
        doc_id: crate::models::DocumentId,
        page_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if self.viewport.text_cache.contains_key(&page_idx) {
            return;
        }
        let engine_tx = self.engine.cmd_tx.clone();
        cx.spawn(async move |this, cx| {
            let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
            if engine_tx
                .send(crate::commands::PdfCommand::GetTextItems(
                    doc_id, page_idx, resp_tx,
                ))
                .await
                .is_ok()
                && let Ok(Ok(items)) = resp_rx.await
            {
                let _ = this.update(cx, |view, cx| {
                    // Guard on doc: `text_cache` is keyed by page index only, so
                    // an unguarded write let document A's text layer answer
                    // selection requests (and paint word highlights) for
                    // document B.
                    if view.active_doc_id == Some(doc_id) {
                        // Stored as an `Arc` so paint closures can share it
                        // instead of deep-copying the whole text layer per card
                        // per frame.
                        let arc_items = std::sync::Arc::new(items);
                        view.viewport.text_cache.insert(page_idx, arc_items.clone());
                        // Complete any deferred click/shortcut action that waited for
                        // this page's text layer, or re-run range extraction for an
                        // in-flight / completed drag selection.
                        if let Some(pending) = view.viewport.pending_selection.take() {
                            match pending {
                                super::canvas::PendingSelectionAction::SelectAll {
                                    page_idx: p,
                                } if p == page_idx => {
                                    view.commit_select_all_items(page_idx, &arc_items, cx);
                                }
                                super::canvas::PendingSelectionAction::SelectWord {
                                    page_idx: p,
                                    x,
                                    y,
                                } if p == page_idx => {
                                    view.select_word_at_overlay_point(page_idx, x, y, cx);
                                }
                                super::canvas::PendingSelectionAction::SelectLine {
                                    page_idx: p,
                                    x,
                                    y,
                                } if p == page_idx => {
                                    view.select_line_at_overlay_point(page_idx, x, y, cx);
                                }
                                other => {
                                    if view.viewport.selection_page != Some(page_idx) {
                                        view.viewport.pending_selection = Some(other);
                                    }
                                }
                            }
                        } else if view.viewport.selection_page == Some(page_idx) {
                            if let Some(((sx, sy), (ex, ey))) = view.viewport.selection_page_range {
                                view.extract_selected_text_in_overlay(page_idx, sx, sy, ex, ey, cx);
                            } else if let (Some(start), Some(end)) =
                                (view.viewport.selection_start, view.viewport.selection_end)
                            {
                                view.extract_selected_text(page_idx, start, end, cx);
                            }
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Requests a low-resolution thumbnail for the sidebar panel.
    /// Uses the dedicated `RenderThumbnail` engine command (0.25× scale,
    /// `RenderQuality::Low`) so the sidebar never holds full-resolution pixel
    /// data. This is the primary driver of the memory reduction.
    pub fn request_thumbnail(
        &mut self,
        doc_id: crate::models::DocumentId,
        page_idx: usize,
        cx: &mut Context<Self>,
    ) {
        // Already have a thumbnail for this page — nothing to do.
        if self.sidebar.thumbnails.contains_key(&page_idx) {
            return;
        }
        let engine_tx = self.engine.cmd_tx.clone();
        let rotation = self.viewport.rotation as i32;

        cx.spawn(async move |this, cx| {
            let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
            // 0.25× scale → A4 thumbnail ≈ 149×211 px → ~125 KB per page
            // vs. full-res at 1.5× ≈ 8.9 MB per page (72× reduction).
            if engine_tx
                .send(crate::commands::PdfCommand::RenderThumbnail(
                    doc_id, page_idx, 0.25, rotation, resp_tx,
                ))
                .await
                .is_err()
            {
                return;
            }

            if let Ok(Ok(render_res)) = resp_rx.await {
                let thumb = cx
                    .background_executor()
                    .spawn(async move {
                        let mut raw_data = render_res.data.to_vec();
                        crate::ui_gpui::canvas::convert_rgba_to_bgra(&mut raw_data);
                        image::RgbaImage::from_raw(render_res.width, render_res.height, raw_data)
                            .map(|buf| {
                                let frame = image::Frame::new(buf);
                                std::sync::Arc::new(RenderImage::new(vec![frame]))
                            })
                    })
                    .await;
                if let Some(thumb) = thumb {
                    let _ = this.update(cx, |view, cx| {
                        if view.active_doc_id == Some(doc_id) {
                            if let Some(prev) = view.sidebar.thumbnails.insert(page_idx, thumb) {
                                cx.drop_image(prev, None);
                            }
                            cx.notify();
                        } else {
                            cx.drop_image(thumb, None);
                        }
                    });
                }
            }
        })
        .detach();
    }

    /// Fetch the active document's AcroForm fields and report them.
    ///
    /// The "Form Fields" ribbon button was wired to an empty match arm, so it
    /// looked interactive but did nothing at all.
    pub(super) fn list_form_fields(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            self.status_message = Some("Open a document first to list form fields.".into());
            cx.notify();
            return;
        };
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::GetFormFields(
                    path_str.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send GetFormFields command: {e}");
            }
            let outcome = match rx.await {
                Ok(Ok(fields)) => Some(fields),
                Ok(Err(e)) => {
                    tracing::error!("GetFormFields failed: {e:?}");
                    None
                }
                Err(e) => {
                    tracing::error!("GetFormFields response dropped: {e}");
                    None
                }
            };
            let _ = this.update(cx, |view, cx| {
                match outcome {
                    Some(fields) if fields.is_empty() => {
                        view.status_message =
                            Some("This document has no interactive form fields.".into());
                        view.push_log("[INFO] No AcroForm fields found.", "info", cx);
                    }
                    Some(fields) => {
                        view.push_log(
                            format!("[INFO] {} form field(s) found:", fields.len()),
                            "info",
                            cx,
                        );
                        for f in &fields {
                            let kind = match &f.variant {
                                crate::models::FormFieldVariant::Text { .. } => "text",
                                crate::models::FormFieldVariant::Checkbox { .. } => "checkbox",
                                crate::models::FormFieldVariant::RadioButton { .. } => "radio",
                                crate::models::FormFieldVariant::ComboBox { .. } => "combo",
                            };
                            view.push_log(
                                format!("  - {} ({kind}, page {})", f.name, f.page + 1),
                                "info",
                                cx,
                            );
                        }
                        view.status_message =
                            Some(format!("Found {} form field(s).", fields.len()));
                    }
                    None => {
                        view.status_message = Some("Could not read form fields.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Show or hide an optional-content layer.
    ///
    /// The toggle used to only flip a local flag, so nothing ever re-rendered
    /// and the change was purely cosmetic. Send the command to the engine *and*
    /// drop this side's cached bitmaps — the engine invalidates its own cache
    /// entries, but the viewport holds separate `Arc<RenderImage>`s that would
    /// otherwise keep showing the old layer state.
    pub(super) fn set_layer_visibility(
        &mut self,
        idx: usize,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(doc_id) = self.active_doc_id else {
            return;
        };
        let Some(obj_id) = self.sidebar.layers.get(idx).map(|l| l.object_id) else {
            return;
        };
        if let Some(layer) = self.sidebar.layers.get_mut(idx) {
            layer.visible = visible;
        }

        let cmd_tx = self.engine.cmd_tx.clone();
        cx.spawn(async move |this, cx| {
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::ToggleLayer(
                    doc_id, obj_id, visible,
                ))
                .await
            {
                tracing::error!("Failed to send ToggleLayer command: {e}");
            }
            let _ = this.update(cx, |view, cx| {
                if view.active_doc_id == Some(doc_id) {
                    view.drop_all_rendered_pages(cx);
                    view.viewport.invalidate_rendered_pages();
                    view.rendering_pages.clear();
                    view.render_needed_pages(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
