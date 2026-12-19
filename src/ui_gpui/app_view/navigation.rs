use super::*;

impl PdfbullView {
    pub fn undo_active_tab(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) else {
            return;
        };
        let Some(action) = tab.undo_stack.pop() else {
            self.status_message = Some("Nothing to undo.".into());
            cx.notify();
            return;
        };
        match action {
            crate::models::UndoableAction::AddAnnotation(ann) => {
                if let Some(pos) = self
                    .viewport
                    .annotations
                    .iter()
                    .position(|a| a.id == ann.id)
                {
                    let removed = self.viewport.annotations.remove(pos);
                    self.viewport.reindex_annotations();
                    if let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) {
                        tab.redo_stack
                            .push(crate::models::UndoableAction::AddAnnotation(removed));
                        tab.is_modified = true;
                    }
                    if let Some(doc_id) = self.active_doc_id {
                        self.annotations_by_doc
                            .insert(doc_id, self.viewport.annotations.clone());
                    }
                    self.status_message = Some("Undid added annotation.".into());
                }
            }
            crate::models::UndoableAction::DeleteAnnotation(pos, ann) => {
                let restored = ann.clone();
                let idx = pos.min(self.viewport.annotations.len());
                self.viewport.annotations.insert(idx, ann);
                self.viewport.reindex_annotations();
                if let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) {
                    tab.redo_stack
                        .push(crate::models::UndoableAction::DeleteAnnotation(
                            idx, restored,
                        ));
                    tab.is_modified = true;
                }
                if let Some(doc_id) = self.active_doc_id {
                    self.annotations_by_doc
                        .insert(doc_id, self.viewport.annotations.clone());
                }
                self.status_message = Some("Restored deleted annotation.".into());
            }
        }
        cx.notify();
    }

    pub fn redo_active_tab(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) else {
            return;
        };
        let Some(action) = tab.redo_stack.pop() else {
            self.status_message = Some("Nothing to redo.".into());
            cx.notify();
            return;
        };
        match action {
            crate::models::UndoableAction::AddAnnotation(ann) => {
                let restored = ann.clone();
                self.viewport.annotations.push(ann);
                self.viewport.reindex_annotations();
                if let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) {
                    tab.undo_stack
                        .push(crate::models::UndoableAction::AddAnnotation(restored));
                    tab.is_modified = true;
                }
                if let Some(doc_id) = self.active_doc_id {
                    self.annotations_by_doc
                        .insert(doc_id, self.viewport.annotations.clone());
                }
                self.status_message = Some("Redid added annotation.".into());
            }
            crate::models::UndoableAction::DeleteAnnotation(_, ann) => {
                if let Some(pos) = self
                    .viewport
                    .annotations
                    .iter()
                    .position(|a| a.id == ann.id)
                {
                    let removed = self.viewport.annotations.remove(pos);
                    self.viewport.reindex_annotations();
                    if let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) {
                        tab.undo_stack
                            .push(crate::models::UndoableAction::DeleteAnnotation(
                                pos, removed,
                            ));
                        tab.is_modified = true;
                    }
                    if let Some(doc_id) = self.active_doc_id {
                        self.annotations_by_doc
                            .insert(doc_id, self.viewport.annotations.clone());
                    }
                    self.status_message = Some("Redid deleted annotation.".into());
                }
            }
        }
        cx.notify();
    }

    /// Reconcile `viewport.current_page` with the scroll offset and request the
    /// pages that became visible.
    ///
    /// This is the single place the current page is derived from scroll
    /// position. It used to run inside `render`, which meant a speculative or
    /// discarded frame mutated the model and queued engine commands; it is now
    /// driven by the wheel handler and the canvas mouse-move handler instead.
    pub(super) fn sync_current_page_from_scroll(&mut self, cx: &mut Context<Self>) {
        if self.viewport.layout_mode != super::ribbon::PageLayoutMode::Continuous
            || self.viewport.total_pages == 0
        {
            return;
        }
        let visible_page = self.viewport.calculate_visible_page_continuous();
        if visible_page != self.viewport.current_page {
            self.viewport.current_page = visible_page;
            self.render_needed_pages(cx);
            cx.notify();
        }
    }

    pub fn handle_canvas_scroll_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let is_ctrl = event.modifiers.control || event.modifiers.platform;
        if is_ctrl {
            let delta = match event.delta {
                ScrollDelta::Pixels(p) => p.y / px(1.0),
                ScrollDelta::Lines(l) => l.y * 20.0,
            };
            let factor = if delta > 0.0 {
                1.1
            } else if delta < 0.0 {
                1.0 / 1.1
            } else {
                1.0
            };
            let new_zoom = (self.viewport.zoom * factor).clamp(0.25, 5.0);
            if (new_zoom - self.viewport.zoom).abs() > 0.001 {
                self.viewport.zoom = new_zoom;
                // Zoom changes the geometry under any banked edge scroll.
                self.viewport.wheel_residual_y = 0.0;
                // Don't block the UI thread on a re-render for every wheel
                // notch: keep showing the cached bitmap (scaled to the new size)
                // immediately and re-render once zooming settles, so the page
                // never falls back to the "Rendering page…" placeholder mid-gesture.
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(150))
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.render_needed_pages(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
        } else {
            let initial_offset = self.viewport.scroll_handle.offset();
            let (mut delta_x, delta_y) = match event.delta {
                ScrollDelta::Pixels(p) => (p.x, p.y),
                ScrollDelta::Lines(l) => (px(l.x * 60.0), px(l.y * 60.0)),
            };

            // Support Shift + wheel for horizontal scroll on platforms/mice where Shift does not map directly to delta_x
            if event.modifiers.shift && delta_x.abs() < px(0.01) && delta_y.abs() > px(0.01) {
                delta_x = delta_y;
            }

            // Handle horizontal scroll if content overflows horizontally
            let max_offset_x = self.viewport.scroll_handle.max_offset().x;
            if delta_x.abs() > px(0.1) && max_offset_x > px(0.0) {
                let mut offset = self.viewport.scroll_handle.offset();
                offset.x = (offset.x + delta_x).clamp(-max_offset_x, px(0.0));
                self.viewport.scroll_handle.set_offset(offset);
                cx.notify();
            }

            // If Shift was held for horizontal scrolling, do not also scroll vertically
            if event.modifiers.shift && delta_x.abs() > px(0.01) {
                let final_offset = self.viewport.scroll_handle.offset();
                self.sync_drag_selection_for_scroll(
                    final_offset.x - initial_offset.x,
                    final_offset.y - initial_offset.y,
                );
                return;
            }

            let mut flipped_page = false;
            match self.viewport.layout_mode {
                super::ribbon::PageLayoutMode::SinglePage => {
                    let max_offset_y = self.viewport.scroll_handle.max_offset().y;
                    let mut offset = self.viewport.scroll_handle.offset();
                    let dy_f = delta_y / px(1.0);

                    // Does this delta actually scroll *within* the page? At a
                    // page edge (or when the page fits the viewport) neither
                    // answer is yes, and the delta is banked instead of dropped.
                    let scrolls_within_page = (dy_f < 0.0 && offset.y > -max_offset_y + px(1.0))
                        || (dy_f > 0.0 && offset.y < px(-1.0));

                    if scrolls_within_page {
                        // A real scroll invalidates a part-banked turn.
                        self.viewport.wheel_residual_y = 0.0;
                        offset.y = (offset.y + delta_y).clamp(-max_offset_y, px(0.0));
                        self.viewport.scroll_handle.set_offset(offset);
                        cx.notify();
                    } else if dy_f != 0.0 {
                        let can_prev = self.viewport.current_page > 0;
                        let can_next = self.viewport.current_page + 1 < self.viewport.total_pages;
                        if let Some(dir) = self
                            .viewport
                            .bank_wheel_delta_at_edge(dy_f, can_prev, can_next)
                        {
                            let target = if dir > 0 {
                                self.viewport.current_page + 1
                            } else {
                                self.viewport.current_page - 1
                            };
                            self.viewport.scroll_to_page(target);
                            flipped_page = true;
                            self.render_needed_pages(cx);
                            cx.notify();
                        }
                    }
                }
                super::ribbon::PageLayoutMode::TwoPageSpread => {
                    let step = if self.viewport.standalone_cover && self.viewport.current_page == 0
                    {
                        1
                    } else {
                        2
                    };
                    let max_offset_y = self.viewport.scroll_handle.max_offset().y;
                    let mut offset = self.viewport.scroll_handle.offset();
                    let dy_f = delta_y / px(1.0);

                    let scrolls_within_page = (dy_f < 0.0 && offset.y > -max_offset_y + px(1.0))
                        || (dy_f > 0.0 && offset.y < px(-1.0));

                    if scrolls_within_page {
                        self.viewport.wheel_residual_y = 0.0;
                        offset.y = (offset.y + delta_y).clamp(-max_offset_y, px(0.0));
                        self.viewport.scroll_handle.set_offset(offset);
                        cx.notify();
                    } else if dy_f != 0.0 {
                        let can_prev = self.viewport.current_page > 0;
                        let can_next = self.viewport.current_page + 1 < self.viewport.total_pages;
                        if let Some(dir) = self
                            .viewport
                            .bank_wheel_delta_at_edge(dy_f, can_prev, can_next)
                        {
                            let target = if dir > 0 {
                                (self.viewport.current_page + step)
                                    .min(self.viewport.total_pages.saturating_sub(1))
                            } else {
                                self.viewport.current_page.saturating_sub(step)
                            };
                            self.viewport.scroll_to_page(target);
                            flipped_page = true;
                            self.render_needed_pages(cx);
                            cx.notify();
                        }
                    }
                }
                super::ribbon::PageLayoutMode::Continuous => {
                    let total = self.viewport.total_pages;
                    if total > 0 {
                        // Clamp against the handle's real `max_offset`, which GPUI
                        // recomputes from the actual laid-out content size on
                        // every frame. The previous hand-rolled bound ignored the
                        // container padding and inter-page gaps, so it let the
                        // content be dragged past its end.
                        let min_scroll_y = -self.viewport.scroll_handle.max_offset().y;
                        let mut offset = self.viewport.scroll_handle.offset();
                        offset.y = (offset.y + delta_y).clamp(min_scroll_y, px(0.0));
                        self.viewport.scroll_handle.set_offset(offset);

                        // Continuous scrolling consumes the delta directly, so
                        // nothing should stay banked for a later page-edge turn.
                        self.viewport.wheel_residual_y = 0.0;

                        self.sync_current_page_from_scroll(cx);
                        cx.notify();
                    }
                }
            }
            if !flipped_page {
                let final_offset = self.viewport.scroll_handle.offset();
                self.sync_drag_selection_for_scroll(
                    final_offset.x - initial_offset.x,
                    final_offset.y - initial_offset.y,
                );
            }
        }
    }

    /// Run one ribbon command. Shared by the ribbon, the command palette and
    /// the keyboard, so every entry point behaves the same.
    pub fn handle_ribbon_action(
        &mut self,
        action: RibbonAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            RibbonAction::NewFile => {
                self.prompt_create_blank_document(cx);
            }
            RibbonAction::OpenFile => {
                self.prompt_open_file(cx);
            }
            RibbonAction::SaveFile => {
                use gpui_kit::component::WindowExt as _;
                self.save_active_document(cx);
                window.push_notification(
                    gpui_kit::component::notification::Notification::success("Document saved."),
                    cx,
                );
            }
            RibbonAction::Print => {
                use gpui_kit::component::WindowExt as _;
                self.print_active_document(cx);
                window.push_notification(
                    gpui_kit::component::notification::Notification::info(
                        "Sent to printer spooler.",
                    ),
                    cx,
                );
            }
            RibbonAction::Undo => {
                self.undo_active_tab(cx);
            }
            RibbonAction::Redo => {
                self.redo_active_tab(cx);
            }
            RibbonAction::ZoomIn => {
                self.viewport.zoom = (self.viewport.zoom + 0.1).min(5.0);
                self.render_needed_pages(cx);
            }
            RibbonAction::ZoomOut => {
                self.viewport.zoom = (self.viewport.zoom - 0.1).max(0.25);
                self.render_needed_pages(cx);
            }
            RibbonAction::ZoomReset => {
                self.viewport.zoom = 1.0;
                self.render_needed_pages(cx);
            }
            RibbonAction::PrevPage => {
                if self.viewport.current_page > 0 {
                    self.viewport.scroll_to_page(self.viewport.current_page - 1);
                    self.render_needed_pages(cx);
                    cx.notify();
                }
            }
            RibbonAction::NextPage => {
                if self.viewport.current_page + 1 < self.viewport.total_pages {
                    self.viewport.scroll_to_page(self.viewport.current_page + 1);
                    self.render_needed_pages(cx);
                    cx.notify();
                }
            }
            RibbonAction::SetLayout(mode) => {
                self.set_layout_mode(mode, cx);
            }
            RibbonAction::ToggleCover => {
                self.ribbon.standalone_cover = !self.ribbon.standalone_cover;
                self.viewport.standalone_cover = self.ribbon.standalone_cover;
                // Turning the cover off on page 0 in Two-Page mode reveals
                // page 1, which was never requested.
                self.render_needed_pages(cx);
            }
            RibbonAction::ToggleMidnight => {
                self.ribbon.midnight_mode = !self.ribbon.midnight_mode;
                // The render filter is not part of the zoom map that gates
                // `request_render_page`, so the zoom map has to be cleared
                // alongside the images or the toggle would blank every page
                // permanently.
                self.drop_all_rendered_pages(cx);
                self.viewport.invalidate_rendered_pages();
                self.rendering_pages.clear();
                self.render_needed_pages(cx);
            }
            RibbonAction::ToggleSplitView => {
                self.toggle_split_view(cx);
            }
            RibbonAction::SelectTool(tool) => {
                self.ribbon.active_tool = tool;
                self.viewport.highlight_color = match tool {
                    super::ribbon::AnnotationTool::Highlight => {
                        Some(hsla(50.0 / 360.0, 1.0, 0.5, 0.45))
                    }
                    _ => None,
                };
            }
            RibbonAction::SelectColor(color) => {
                self.ribbon.active_color = color;
                let rgba = gpui_kit::Rgba {
                    r: color[0].clamp(0.0, 1.0),
                    g: color[1].clamp(0.0, 1.0),
                    b: color[2].clamp(0.0, 1.0),
                    a: color[3].clamp(0.0, 1.0),
                };
                self.viewport.highlight_color = Some(rgba.into());
            }
            RibbonAction::Watermark => {
                self.open_dialog(ActiveDialog::Watermark, window, cx);
            }
            RibbonAction::HeaderFooter => {
                self.open_dialog(ActiveDialog::HeaderFooter, window, cx);
            }
            RibbonAction::FormFields => {
                self.list_form_fields(cx);
            }
            RibbonAction::DigitalSignatures => {
                self.open_dialog(ActiveDialog::Signature, window, cx);
            }
            RibbonAction::Merge => {
                self.prompt_merge_files(cx);
            }
            RibbonAction::Split => {
                self.prompt_split_document(cx);
            }
            RibbonAction::Flatten => {
                self.save_as_active_document(cx);
            }
            RibbonAction::Encrypt => {
                self.open_dialog(ActiveDialog::Security, window, cx);
            }
            RibbonAction::ApplyRedactions => {
                self.apply_redactions(cx);
            }
            RibbonAction::Decrypt => {
                self.prompt_decrypt_document(cx);
            }
            RibbonAction::Compress => {
                self.prompt_compress_document(cx);
            }
            RibbonAction::Ocr => {
                self.prompt_ocr_page(cx);
            }
            RibbonAction::PageOrganizer => {
                self.open_dialog(ActiveDialog::PageOrganizer, window, cx);
            }
            RibbonAction::Properties => {
                self.open_properties_dialog(window, cx);
            }
            RibbonAction::ExtractPages => {
                self.prompt_extract_pages(cx);
            }
            RibbonAction::ExtractTablesPlain => {
                self.extract_tables_plain_active_page(cx);
            }
            RibbonAction::ConvertMarkdown => {
                self.convert_active_document("md", "Markdown", "Markdown files (*.md)", cx);
            }
            RibbonAction::ConvertHtml => {
                self.convert_active_document("html", "HTML", "HTML files (*.html)", cx);
            }
            RibbonAction::ConvertText => {
                self.convert_active_document("txt", "Text", "Text files (*.txt)", cx);
            }
            RibbonAction::CopyAccessibleText => {
                self.copy_accessible_text(cx);
            }
            RibbonAction::ExtractTables => {
                self.extract_tables_active_page(cx);
            }
            RibbonAction::Settings => {
                self.open_dialog(ActiveDialog::Settings, window, cx);
            }
            RibbonAction::About => {
                self.open_dialog(ActiveDialog::About, window, cx);
            }
            RibbonAction::ApplyImageStamp => {
                self.prompt_apply_image_stamp(cx);
            }
        }
        cx.notify();
    }

    /// True while the user is typing into any text input (including dialogs),
    /// so viewer shortcuts must not fire.
    pub(super) fn text_input_focused(&self, window: &mut Window, cx: &mut App) -> bool {
        use gpui_kit::component::WindowExt as _;
        if window.has_focused_input(cx) {
            return true;
        }
        let focused = |input: &Option<Entity<gpui_kit::component::input::InputState>>| {
            input
                .as_ref()
                .is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window))
        };
        focused(&self.sidebar.search_input)
            || focused(&self.reader.palette_input)
            || focused(&self.reader.goto_input)
    }

    /// Show page `idx`. `record` remembers the page we left, for Back.
    pub fn go_to_page(&mut self, idx: usize, record: bool, cx: &mut Context<Self>) {
        let total = self.viewport.total_pages;
        if total == 0 {
            return;
        }
        let target = idx.min(total - 1);
        if record {
            self.reader.record_jump(self.viewport.current_page, target);
        }
        self.viewport.scroll_to_page(target);
        self.sidebar.scroll_thumbnails_to(target, total);
        self.render_needed_pages(cx);
        cx.notify();
    }

    /// Next / previous page, or spread in two-page view.
    pub(super) fn step_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let total = self.viewport.total_pages;
        let cur = self.viewport.current_page;
        let step = if self.viewport.layout_mode == PageLayoutMode::TwoPageSpread {
            if self.viewport.standalone_cover && cur == 0 {
                1
            } else {
                2
            }
        } else {
            1
        };
        let target = if forward {
            (cur + step).min(total.saturating_sub(1))
        } else {
            cur.saturating_sub(step)
        };
        if target != cur {
            self.go_to_page(target, false, cx);
        }
    }

    /// Scroll the canvas as if the mouse wheel moved by `dy` pixels
    /// (negative is down). Turns pages at an edge in single/two-page view.
    pub(super) fn scroll_canvas_by(&mut self, dy: f32, cx: &mut Context<Self>) {
        let ev = ScrollEvent {
            delta: ScrollDelta::Pixels(Point::new(px(0.0), px(dy))),
            ..Default::default()
        };
        self.handle_canvas_scroll_wheel(&ev, cx);
    }

    pub(super) fn set_manual_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.reader.zoom_mode = ZoomMode::Manual;
        self.viewport.zoom = zoom.clamp(0.25, 5.0);
        self.render_needed_pages(cx);
        cx.notify();
    }

    /// Switch between fit width, fit page and a manual zoom.
    pub fn set_zoom_mode(&mut self, mode: ZoomMode, cx: &mut Context<Self>) {
        self.reader.zoom_mode = mode;
        self.reader.last_fitted_zoom = 0.0;
        self.reader.last_fit_size = (0.0, 0.0);
        if mode != ZoomMode::Manual {
            self.apply_zoom_mode(cx);
            self.status_message = Some(mode.label().into());
        }
        cx.notify();
    }

    /// Recompute the zoom for the active fit mode from the canvas size.
    pub fn apply_zoom_mode(&mut self, cx: &mut Context<Self>) {
        let mode = self.reader.zoom_mode;
        if mode == ZoomMode::Manual || self.active_doc_id.is_none() {
            return;
        }
        let size = self.viewport.scroll_handle.bounds().size;
        let (w, h) = (size.width / px(1.0), size.height / px(1.0));
        let presenting = self.reader.presentation;
        // Room taken by the canvas padding and the scrollbar.
        let (pad_x, pad_y) = if presenting { (0.0, 0.0) } else { (40.0, 64.0) };
        let total = self.viewport.total_pages;
        let cur = self.viewport.current_page.min(total.saturating_sub(1));
        let (across, page, gap) = if self.viewport.layout_mode == PageLayoutMode::TwoPageSpread
            && total > 1
        {
            let (l, r) =
                super::canvas::two_page_spread_pages(cur, total, self.viewport.standalone_cover);
            let (lw, lh) = self.viewport.display_size(l);
            let (rw, rh) = r.map_or((lw, lh), |r| self.viewport.display_size(r));
            (2, (lw.max(rw), lh.max(rh)), 24.0)
        } else {
            (1, self.viewport.display_size(cur), 0.0)
        };
        let avail = (w - pad_x - gap, h - pad_y);
        let Some(z) = super::reader::fit_zoom(mode, avail, page, across, 0.0) else {
            return;
        };
        self.reader.last_fit_size = (w, h);
        self.reader.last_fitted_zoom = z;
        if (self.viewport.zoom - z).abs() > 0.001 {
            self.viewport.zoom = z;
            if self.viewport.layout_mode == PageLayoutMode::Continuous {
                // Keep the same page on screen at the new scale.
                self.viewport.scroll_to_page(cur);
            }
            self.render_needed_pages(cx);
            cx.notify();
        }
    }

    /// Called after each frame while a fit mode is on: re-fit when the canvas
    /// changed size, and drop back to manual zoom if the user zoomed by hand.
    /// Record the first frame and the first frame showing a page for the
    /// startup stopwatch, and finish a `--startup-report` run once the first
    /// page has actually been presented.
    pub(super) fn note_startup_milestones(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::startup_report as sr;
        if sr::reached("first page shown") {
            return;
        }
        sr::mark("first frame drawn");
        let page_ready = !self.viewport.rendered_pages.is_empty();
        let nothing_to_open = self.tabs.tabs.is_empty() && self.welcome_only_start();
        let finished = (page_ready && sr::mark("first page shown")) || nothing_to_open;
        if finished && sr::requested() {
            // The callback runs once the frame built now has been put on
            // screen, so the report covers a page the person could see.
            cx.on_next_frame(window, |_, _, cx| {
                sr::mark("first page presented");
                sr::emit();
                cx.quit();
            });
        }
    }

    /// `true` when the launch has no document to open, so the start screen is
    /// the finished first view.
    pub(super) fn welcome_only_start(&self) -> bool {
        !std::env::args()
            .skip(1)
            .any(|a| !a.starts_with('-') && std::path::Path::new(&a).exists())
            && !self.dialogs.settings.restore_session
            && !self.dialogs.settings.remember_last_file
    }

    pub(super) fn refit_if_needed(&mut self, cx: &mut Context<Self>) {
        if self.reader.zoom_mode == ZoomMode::Manual {
            return;
        }
        if self.reader.last_fitted_zoom > 0.0
            && (self.viewport.zoom - self.reader.last_fitted_zoom).abs() > 0.001
        {
            self.reader.zoom_mode = ZoomMode::Manual;
            cx.notify();
            return;
        }
        let size = self.viewport.scroll_handle.bounds().size;
        let (w, h) = (size.width / px(1.0), size.height / px(1.0));
        let (lw, lh) = self.reader.last_fit_size;
        if (w - lw).abs() > 1.0 || (h - lh).abs() > 1.0 {
            self.apply_zoom_mode(cx);
        }
    }

    /// F5: full screen, black, one page at a time, fitted to the screen.
    pub fn toggle_presentation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reader.presentation {
            self.exit_reading_modes(window, cx);
            return;
        }
        if self.active_doc_id.is_none() {
            self.status_message = Some("Open a document to present it.".into());
            cx.notify();
            return;
        }
        if self.reader.fullscreen {
            self.reader.fullscreen = false;
        } else if !window.is_fullscreen() {
            window.toggle_fullscreen();
            self.reader.made_window_fullscreen = true;
        }
        self.reader.saved_view = Some(SavedView {
            layout: self.viewport.layout_mode,
            zoom: self.viewport.zoom,
            zoom_mode: self.reader.zoom_mode,
            sidebar_open: self.sidebar.is_open,
            log_open: self.log_is_open(cx),
        });
        self.reader.presentation = true;
        self.viewport.presentation = true;
        self.sidebar.is_open = false;
        self.set_log_open(false, cx);
        self.dialogs.active = None;
        self.set_layout_mode(PageLayoutMode::SinglePage, cx);
        self.set_zoom_mode(ZoomMode::FitPage, cx);
        self.status_message = Some("Presenting — arrows or space turn pages, Esc exits.".into());
        cx.notify();
    }

    /// F11: full screen with the toolbars hidden.
    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reader.chrome_hidden() {
            self.exit_reading_modes(window, cx);
            return;
        }
        self.reader.fullscreen = true;
        if !window.is_fullscreen() {
            window.toggle_fullscreen();
            self.reader.made_window_fullscreen = true;
        }
        self.reader.last_fit_size = (0.0, 0.0);
        self.status_message = Some("Full screen — press F11 or Esc to leave.".into());
        cx.notify();
    }

    /// Leave presentation / full screen and put the previous view back.
    pub fn exit_reading_modes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reader.presentation = false;
        self.reader.fullscreen = false;
        self.viewport.presentation = false;
        if self.reader.made_window_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        self.reader.made_window_fullscreen = false;
        if let Some(saved) = self.reader.saved_view.take() {
            self.sidebar.is_open = saved.sidebar_open;
            self.set_log_open(saved.log_open, cx);
            self.set_layout_mode(saved.layout, cx);
            if saved.zoom_mode == ZoomMode::Manual {
                self.set_manual_zoom(saved.zoom, cx);
            } else {
                self.set_zoom_mode(saved.zoom_mode, cx);
            }
        } else {
            self.reader.last_fit_size = (0.0, 0.0);
        }
        self.status_message = None;
        cx.notify();
    }

    pub fn open_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_bar_open = true;
        if let Some(input) = self.find_input.clone() {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    pub fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_bar_open = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub fn step_find_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.sidebar.search_results.len();
        if count == 0 {
            return;
        }
        let next = if delta >= 0 {
            (self.find_match_index + delta as usize) % count
        } else {
            let back = (-delta) as usize % count;
            (self.find_match_index + count - back) % count
        };
        self.find_match_index = next;
        if let Some(hit) = self.sidebar.search_results.get(next).cloned() {
            self.viewport.scroll_to_page(hit.page_index);
            self.render_needed_pages(cx);
        }
        cx.notify();
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reader.goto_open = false;
        self.reader.palette_open = true;
        self.reader.palette_selected = 0;
        if let Some(input) = self.reader.palette_input.clone() {
            input.update(cx, |s, cx| {
                s.set_value(String::new(), window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reader.palette_open = false;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub(super) fn run_selected_palette_entry(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.reader.palette_open {
            return;
        }
        let matches = self.reader.palette_matches(cx);
        let Some(&idx) = matches.get(
            self.reader
                .palette_selected
                .min(matches.len().saturating_sub(1)),
        ) else {
            return;
        };
        let command = self.reader.entries[idx].command;
        self.close_palette(window, cx);
        self.run_reader_command(command, window, cx);
    }

    pub fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_doc_id.is_none() {
            return;
        }
        self.reader.palette_open = false;
        self.reader.goto_open = true;
        if let Some(input) = self.reader.goto_input.clone() {
            input.update(cx, |s, cx| {
                s.set_value(String::new(), window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn close_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reader.goto_open = false;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Open a modal dialog and move keyboard focus into it so the dialog's
    /// focus trap owns Tab navigation from the first frame.
    pub(super) fn open_dialog(
        &mut self,
        dialog: ActiveDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary_input = match &dialog {
            ActiveDialog::Password => self.dialogs.password_input_state.clone(),
            ActiveDialog::HeaderFooter => self.dialogs.header_input.clone(),
            ActiveDialog::Properties => self.dialogs.metadata_inputs[0].clone(),
            ActiveDialog::NoteContent => self.dialogs.note_input.clone(),
            ActiveDialog::Security => self.dialogs.user_password_input.clone(),
            _ => None,
        };
        self.dialogs.active = Some(dialog);
        if let Some(input) = primary_input {
            input.update(cx, |s, cx| s.focus(window, cx));
        } else if let Some(fh) = self.dialogs.focus_handle.as_ref() {
            fh.focus(window, cx);
        }
        cx.notify();
    }

    /// Toggle side-by-side comparison pane against another open tab.
    pub(super) fn toggle_split_view(&mut self, cx: &mut Context<Self>) {
        if self.split_tab_index.is_some() {
            self.split_tab_index = None;
            self.reader.last_fit_size = (0.0, 0.0);
            cx.notify();
            return;
        }
        if self.tabs.tabs.len() < 2 {
            self.status_message = Some("Open at least two documents to use Split view.".into());
            cx.notify();
            return;
        }
        let next = (self.tabs.active_tab_index + 1) % self.tabs.tabs.len();
        self.split_tab_index = Some(next);
        self.split_page = 0;
        self.reader.last_fit_size = (0.0, 0.0);
        cx.notify();
    }

    /// Dismiss the active modal dialog and restore keyboard focus to the main
    /// document workspace.
    pub(super) fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialogs.active = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub(super) fn commit_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.reader.goto_open {
            return;
        }
        let text = self
            .reader
            .goto_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        let total = self.viewport.total_pages;
        match super::reader::parse_goto(&text, total) {
            Some(page) => {
                self.close_goto(window, cx);
                self.go_to_page(page, true, cx);
            }
            None => {
                self.status_message = Some(format!("Type a page number from 1 to {total}."));
                cx.notify();
            }
        }
    }

    pub(super) fn switch_tab_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.tabs.tabs.len();
        if n < 2 {
            return;
        }
        let idx = (self.tabs.active_tab_index as isize + delta).rem_euclid(n as isize) as usize;
        self.tabs.active_tab_index = idx;
        self.sync_viewport_to_active_tab(cx);
        self.persist_session_if_enabled();
        cx.notify();
    }

    pub(super) fn rotate_view(&mut self, degrees: i32, cx: &mut Context<Self>) {
        self.viewport.rotation = (self.viewport.rotation as i32 + degrees).rem_euclid(360) as u16;
        self.drop_all_rendered_pages(cx);
        self.viewport.invalidate_rendered_pages();
        self.rendering_pages.clear();
        self.reader.last_fit_size = (0.0, 0.0);
        self.apply_zoom_mode(cx);
        self.render_needed_pages(cx);
        cx.notify();
    }

    /// Run a reader command from the keyboard, the palette or a button.
    pub fn run_reader_command(
        &mut self,
        command: ReaderCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_doc = self.active_doc_id.is_some();
        match command {
            ReaderCommand::Ribbon(action) => self.handle_ribbon_action(action, window, cx),
            ReaderCommand::Presentation => self.toggle_presentation(window, cx),
            ReaderCommand::Fullscreen => self.toggle_fullscreen(window, cx),
            ReaderCommand::ToggleSidebar => {
                self.sidebar.is_open = !self.sidebar.is_open;
                self.reader.last_fit_size = (0.0, 0.0);
            }
            ReaderCommand::ShowThumbnails | ReaderCommand::ShowBookmarks => {
                self.sidebar.is_open = true;
                self.sidebar.mode = if command == ReaderCommand::ShowBookmarks {
                    super::sidebar::SidebarMode::Bookmarks
                } else {
                    super::sidebar::SidebarMode::Thumbnails
                };
                if let Some(doc_id) = self.active_doc_id {
                    let cur = self.viewport.current_page;
                    let last = (cur + 5).min(self.viewport.total_pages.saturating_sub(1));
                    for p in cur.saturating_sub(5)..=last {
                        self.request_thumbnail(doc_id, p, cx);
                    }
                }
                self.reader.last_fit_size = (0.0, 0.0);
            }
            ReaderCommand::Find => {
                self.open_find_bar(window, cx);
            }
            ReaderCommand::NextTab => self.switch_tab_by(1, cx),
            ReaderCommand::PrevTab => self.switch_tab_by(-1, cx),
            ReaderCommand::CloseTab => {
                let idx = self.tabs.active_tab_index;
                if idx < self.tabs.tabs.len() {
                    self.close_tab_at(idx, cx);
                }
            }
            ReaderCommand::ToggleLogs => {
                let next = !self.log_is_open(cx);
                self.set_log_open(next, cx);
            }
            _ if !has_doc => {
                self.status_message = Some("Open a document first.".into());
            }
            ReaderCommand::NextPage => self.step_page(true, cx),
            ReaderCommand::PrevPage => self.step_page(false, cx),
            ReaderCommand::FirstPage => self.go_to_page(0, true, cx),
            ReaderCommand::LastPage => {
                let last = self.viewport.total_pages.saturating_sub(1);
                self.go_to_page(last, true, cx);
            }
            ReaderCommand::GoToPage => self.open_goto(window, cx),
            ReaderCommand::Back => {
                if let Some(p) = self.reader.go_back(self.viewport.current_page) {
                    self.go_to_page(p, false, cx);
                }
            }
            ReaderCommand::Forward => {
                if let Some(p) = self.reader.go_forward(self.viewport.current_page) {
                    self.go_to_page(p, false, cx);
                }
            }
            ReaderCommand::ZoomIn => self.set_manual_zoom(self.viewport.zoom + 0.1, cx),
            ReaderCommand::ZoomOut => self.set_manual_zoom(self.viewport.zoom - 0.1, cx),
            ReaderCommand::ActualSize => self.set_manual_zoom(1.0, cx),
            ReaderCommand::FitWidth => self.set_zoom_mode(ZoomMode::FitWidth, cx),
            ReaderCommand::FitPage => self.set_zoom_mode(ZoomMode::FitPage, cx),
            ReaderCommand::CycleZoom => match self.reader.zoom_mode {
                ZoomMode::Manual => self.set_zoom_mode(ZoomMode::FitPage, cx),
                ZoomMode::FitPage => self.set_zoom_mode(ZoomMode::FitWidth, cx),
                ZoomMode::FitWidth => {
                    self.set_manual_zoom(1.0, cx);
                    self.status_message = Some("Actual size".into());
                }
            },
            ReaderCommand::Layout(mode) => self.set_layout_mode(mode, cx),
            ReaderCommand::ToggleContinuous => {
                let mode = if self.viewport.layout_mode == PageLayoutMode::Continuous {
                    PageLayoutMode::SinglePage
                } else {
                    PageLayoutMode::Continuous
                };
                self.set_layout_mode(mode, cx);
                self.status_message = Some(mode.label().into());
            }
            ReaderCommand::ToggleBookView => {
                let mode = if self.viewport.layout_mode == PageLayoutMode::TwoPageSpread {
                    PageLayoutMode::Continuous
                } else {
                    PageLayoutMode::TwoPageSpread
                };
                self.set_layout_mode(mode, cx);
                self.status_message = Some(mode.label().into());
            }
            ReaderCommand::RotateLeft => self.rotate_view(-90, cx),
            ReaderCommand::RotateRight => self.rotate_view(90, cx),
            ReaderCommand::Reload => {
                self.refresh_active_document(cx);
                self.status_message = Some("Reloaded from disk.".into());
            }
            ReaderCommand::CopyPageText => self.select_all_page_text(cx),
            ReaderCommand::CopyPageImage => self.copy_current_page_image(cx),
            ReaderCommand::ExportPngZopfli => self.export_current_page_png_zopfli(cx),
            ReaderCommand::ConvertToPdfa => self.prompt_convert_to_pdfa(cx),
            ReaderCommand::ExtractAllImages => self.prompt_extract_all_images(cx),
            ReaderCommand::Undo => self.undo_active_tab(cx),
            ReaderCommand::Redo => self.redo_active_tab(cx),
        }
        cx.notify();
    }

    /// Every keystroke on the main window. Reader shortcuts follow the
    /// conventions of keyboard-driven readers (j/k, n/p, space, g, c, b, z,
    /// F5, F11, Ctrl+K…); anything not handled here falls through to the
    /// original shortcuts.
    pub fn handle_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.to_lowercase();
        let mods = event.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        let shift = mods.shift;
        let alt = mods.alt;

        // Overlays own the keyboard while open. Enter is delivered by the
        // inputs themselves (see the subscriptions in `new`).
        if self.reader.palette_open {
            let n = self.reader.palette_matches(cx).len();
            match key.as_str() {
                "escape" => self.close_palette(window, cx),
                "down" if n > 0 => {
                    self.reader.palette_selected = (self.reader.palette_selected + 1).min(n - 1);
                    cx.notify();
                }
                "up" => {
                    self.reader.palette_selected = self.reader.palette_selected.saturating_sub(1);
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if self.reader.goto_open {
            if key == "escape" {
                self.close_goto(window, cx);
            }
            return;
        }
        if !self.pending_drop_paths.is_empty() {
            if key == "escape" {
                self.pending_drop_paths.clear();
                self.focus_handle.focus(window, cx);
                cx.notify();
            }
            return;
        }
        if self.quick_look_page.is_some() {
            if key == "escape" {
                self.quick_look_page = None;
                self.focus_handle.focus(window, cx);
                cx.notify();
            }
            return;
        }
        if self.dialogs.active.is_some() {
            if key == "escape" {
                self.close_dialog(window, cx);
            }
            return;
        }
        if self.find_bar_open && key == "escape" {
            self.close_find_bar(window, cx);
            return;
        }

        let command = if ctrl {
            match (key.as_str(), shift) {
                ("k", _) | ("p", true) => {
                    self.open_palette(window, cx);
                    return;
                }
                ("n", false) => Some(ReaderCommand::Ribbon(RibbonAction::NewFile)),
                ("o", false) => Some(ReaderCommand::Ribbon(RibbonAction::OpenFile)),
                ("s", false) => Some(ReaderCommand::Ribbon(RibbonAction::SaveFile)),
                ("p", false) => {
                    self.print_active_document(cx);
                    cx.notify();
                    return;
                }
                ("w", false) => Some(ReaderCommand::CloseTab),
                ("z", false) => Some(ReaderCommand::Undo),
                ("y", false) | ("z", true) => Some(ReaderCommand::Redo),
                ("g", false) => Some(ReaderCommand::GoToPage),
                ("f", false) => Some(ReaderCommand::Find),
                ("b", false) => Some(ReaderCommand::ToggleSidebar),
                ("c", false) => {
                    self.copy_selection_to_clipboard(cx);
                    return;
                }
                ("a", false) => Some(ReaderCommand::CopyPageText),
                ("tab", false) | ("pagedown", _) => Some(ReaderCommand::NextTab),
                ("tab", true) | ("pageup", _) => Some(ReaderCommand::PrevTab),
                ("0", _) | ("1", _) => Some(ReaderCommand::ActualSize),
                ("2", _) => Some(ReaderCommand::FitWidth),
                ("3", _) => Some(ReaderCommand::FitPage),
                ("=" | "+", true) => Some(ReaderCommand::RotateRight),
                ("-" | "_", true) => Some(ReaderCommand::RotateLeft),
                ("=" | "+", false) => Some(ReaderCommand::ZoomIn),
                ("-", false) => Some(ReaderCommand::ZoomOut),
                ("\\", false) => Some(ReaderCommand::Ribbon(RibbonAction::ToggleSplitView)),
                (",", _) => Some(ReaderCommand::Ribbon(RibbonAction::Settings)),
                _ => None,
            }
        } else if alt {
            match key.as_str() {
                "left" => Some(ReaderCommand::Back),
                "right" => Some(ReaderCommand::Forward),
                _ => None,
            }
        } else {
            match key.as_str() {
                "f5" => Some(ReaderCommand::Presentation),
                "f11" => Some(ReaderCommand::Fullscreen),
                "f12" => Some(ReaderCommand::ToggleSidebar),
                "f3" => {
                    self.step_find_match(if shift { -1 } else { 1 }, cx);
                    return;
                }
                "f1" => {
                    self.open_dialog(ActiveDialog::About, window, cx);
                    return;
                }
                _ => None,
            }
        };
        if let Some(command) = command {
            self.run_reader_command(command, window, cx);
            return;
        }

        if !ctrl
            && !alt
            && key == "escape"
            && self.dialogs.active.is_none()
            && self.reader.chrome_hidden()
        {
            self.exit_reading_modes(window, cx);
            return;
        }

        // Plain keys, only when a document is open and nothing is being typed.
        let typing = self.text_input_focused(window, cx);
        if !ctrl && !alt && !typing && self.dialogs.active.is_none() && self.active_doc_id.is_some()
        {
            use super::ribbon::AnnotationTool;
            let presenting = self.reader.presentation;
            let command = match key.as_str() {
                "j" => presenting.then_some(ReaderCommand::NextPage),
                "k" => presenting.then_some(ReaderCommand::PrevPage),
                "n" | "pagedown" | "right" if presenting => Some(ReaderCommand::NextPage),
                "p" | "pageup" | "left" if presenting => Some(ReaderCommand::PrevPage),
                "n" => Some(ReaderCommand::NextPage),
                "p" => Some(ReaderCommand::PrevPage),
                "space" if shift => Some(ReaderCommand::PrevPage),
                "space" => Some(ReaderCommand::NextPage),
                "down" | "up" if presenting => Some(if key == "down" {
                    ReaderCommand::NextPage
                } else {
                    ReaderCommand::PrevPage
                }),
                "home" => Some(ReaderCommand::FirstPage),
                "end" => Some(ReaderCommand::LastPage),
                "g" => Some(ReaderCommand::GoToPage),
                "backspace" => Some(ReaderCommand::Back),
                "c" => Some(ReaderCommand::ToggleContinuous),
                "b" => Some(ReaderCommand::ToggleBookView),
                "z" => Some(ReaderCommand::CycleZoom),
                "+" | "=" => Some(ReaderCommand::ZoomIn),
                "-" => Some(ReaderCommand::ZoomOut),
                "i" => Some(ReaderCommand::Ribbon(RibbonAction::ToggleMidnight)),
                "r" => Some(ReaderCommand::Reload),
                "/" => Some(ReaderCommand::Find),
                "h" => Some(ReaderCommand::Ribbon(RibbonAction::SelectTool(
                    AnnotationTool::Highlight,
                ))),
                "t" => Some(ReaderCommand::Ribbon(RibbonAction::SelectTool(
                    AnnotationTool::Text,
                ))),
                "?" => {
                    self.open_dialog(ActiveDialog::Shortcuts, window, cx);
                    return;
                }
                "[" | "]" => {
                    let cur = self.viewport.current_page;
                    let mut pages: Vec<usize> =
                        self.viewport.annotations.iter().map(|a| a.page).collect();
                    pages.sort_unstable();
                    pages.dedup();
                    let target = if key == "]" {
                        pages.iter().copied().find(|&p| p > cur)
                    } else {
                        pages.iter().rev().copied().find(|&p| p < cur)
                    };
                    if let Some(p) = target {
                        self.go_to_page(p, true, cx);
                    }
                    return;
                }
                _ => None,
            };
            if let Some(command) = command {
                self.run_reader_command(command, window, cx);
                return;
            }
            // j / k and the arrow keys scroll by a line, like a wheel notch.
            match key.as_str() {
                "j" | "down" => {
                    self.scroll_canvas_by(-60.0, cx);
                    return;
                }
                "k" | "up" => {
                    self.scroll_canvas_by(60.0, cx);
                    return;
                }
                _ => {}
            }
        }

        if !ctrl && !alt && !typing {
            match key.as_str() {
                "escape" => {
                    if self.log_is_open(cx) {
                        self.set_log_open(false, cx);
                        cx.notify();
                        return;
                    }
                    if self.viewport.is_selecting
                        || self.viewport.selection_page.is_some()
                        || self.viewport.selected_text.is_some()
                    {
                        self.viewport.clear_selection();
                        cx.notify();
                    }
                }
                "pageup" | "left" if self.viewport.current_page > 0 => {
                    self.viewport.scroll_to_page(self.viewport.current_page - 1);
                    self.render_needed_pages(cx);
                    cx.notify();
                }
                "pagedown" | "right"
                    if self.viewport.current_page + 1 < self.viewport.total_pages =>
                {
                    self.viewport.scroll_to_page(self.viewport.current_page + 1);
                    self.render_needed_pages(cx);
                    cx.notify();
                }
                _ => {}
            }
        }
    }

    pub fn handle_sidebar_action(
        &mut self,
        action: SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SidebarAction::ToggleOpen => {
                self.sidebar.is_open = !self.sidebar.is_open;
                self.reader.last_fit_size = (0.0, 0.0);
                if self.sidebar.is_open
                    && self.sidebar.mode == super::sidebar::SidebarMode::Thumbnails
                    && let Some(doc_id) = self.active_doc_id
                {
                    let cur = self.viewport.current_page;
                    let total = self.viewport.total_pages;
                    let start = cur.saturating_sub(5);
                    let end = (cur + 5).min(total.saturating_sub(1));
                    for p in start..=end {
                        self.request_thumbnail(doc_id, p, cx);
                    }
                }
            }
            SidebarAction::SelectMode(mode) => {
                self.sidebar.mode = mode;
            }
            SidebarAction::SelectPage(page_idx) => {
                self.viewport.scroll_to_page(page_idx);
                self.render_needed_pages(cx);
            }
            SidebarAction::QuickLookPage(page_idx) => {
                if let Some(doc_id) = self.active_doc_id
                    && !self.sidebar.thumbnails.contains_key(&page_idx)
                {
                    self.request_thumbnail(doc_id, page_idx, cx);
                }
                self.quick_look_page = Some(page_idx);
            }
            SidebarAction::SearchQuery(q) => {
                self.sidebar.search_query = q.clone();
                if let Some(input) = self.sidebar.search_input.clone() {
                    input.update(cx, |input, cx| input.set_value(q, window, cx));
                }
            }
            SidebarAction::ExecuteSearch => {
                let q = self.sidebar.search_query.clone();
                self.execute_search(&q, cx);
            }
            SidebarAction::ClearSearch => {
                self.sidebar.clear_search(window, cx);
                self.sidebar.search_results.clear();
                self.viewport.search_highlights.clear();
                self.sidebar.is_searching = false;
            }
            SidebarAction::SelectSearchResult(page, ..) => {
                self.reader.record_jump(self.viewport.current_page, page);
                self.viewport.scroll_to_page(page);
                self.sidebar
                    .scroll_thumbnails_to(page, self.viewport.total_pages);
                self.render_needed_pages(cx);
            }
            SidebarAction::DeleteAnnotation(id) => {
                if let Some(pos) = self.viewport.annotations.iter().position(|a| a.id == id) {
                    let removed = self.viewport.annotations.remove(pos);
                    self.viewport.reindex_annotations();
                    if let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) {
                        tab.undo_stack
                            .push(crate::models::UndoableAction::DeleteAnnotation(
                                pos, removed,
                            ));
                        tab.redo_stack.clear();
                        tab.is_modified = true;
                    }
                    self.status_message = Some("Annotation deleted. Press Ctrl+Z to undo.".into());
                }
            }
            SidebarAction::SelectBookmark(page) => {
                self.reader.record_jump(self.viewport.current_page, page);
                self.viewport.scroll_to_page(page);
                self.sidebar
                    .scroll_thumbnails_to(page, self.viewport.total_pages);
                self.render_needed_pages(cx);
            }
            SidebarAction::FollowLink(link) => {
                self.follow_link(&link, cx);
            }
            SidebarAction::ToggleLayer(idx, visible) => {
                self.set_layer_visibility(idx, visible, cx);
            }
        }
        cx.notify();
    }
}
