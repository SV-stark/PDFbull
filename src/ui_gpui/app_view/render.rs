use super::*;

impl PdfbullView {
    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let muted = cx.theme().muted;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let total = self.viewport.total_pages;
        let current = self.viewport.current_page;
        let zoom_pct = (self.viewport.zoom * 100.0).round() as u32;
        let has_doc = self.active_doc_id.is_some();

        let prev_click = cx.listener(|this, _, _, cx| {
            if this.viewport.current_page > 0 {
                this.viewport.scroll_to_page(this.viewport.current_page - 1);
                this.render_needed_pages(cx);
                cx.notify();
            }
        });

        let next_click = cx.listener(|this, _, _, cx| {
            if this.viewport.current_page + 1 < this.viewport.total_pages {
                this.viewport.scroll_to_page(this.viewport.current_page + 1);
                this.render_needed_pages(cx);
                cx.notify();
            }
        });

        let zoom_in_click = cx.listener(|this, _, _, cx| {
            this.viewport.zoom = (this.viewport.zoom + 0.1).min(5.0);
            this.render_needed_pages(cx);
            cx.notify();
        });

        let zoom_out_click = cx.listener(|this, _, _, cx| {
            this.viewport.zoom = (this.viewport.zoom - 0.1).max(0.25);
            this.render_needed_pages(cx);
            cx.notify();
        });

        let zoom_reset_click = cx.listener(|this, _, _, cx| {
            this.viewport.zoom = 1.0;
            this.render_needed_pages(cx);
            cx.notify();
        });

        // Left group: document facts. Right group: page + zoom controls. The
        // transient status message sits in the middle and is allowed to take
        // the remaining space, so it never shifts the two anchored groups.
        //
        // `min_w_0()` on the status group is what lets it shrink instead of
        // pushing the page controls off the edge of a narrow window.
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .h_7()
            .px_3()
            .bg(muted)
            .border_t_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .flex_none()
                    .when(has_doc, |el| {
                        el.child(div().text_xs().text_color(muted_fg).child(page_size_name(
                            self.viewport.page_width,
                            self.viewport.page_height,
                        )))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(self.ribbon.layout_mode.label()),
                        )
                    })
                    .when(!has_doc, |el| {
                        el.child(div().text_xs().text_color(muted_fg).child("Ready"))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_xs()
                    .text_color(primary)
                    .font_medium()
                    .truncate()
                    .when_some(self.status_message.clone(), |el, msg| el.child(msg)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .flex_none()
                    .when(has_doc, |el| {
                        el.child(
                            Button::new("btn-status-prev")
                                .icon(IconName::ChevronLeft)
                                .ghost()
                                .small()
                                .disabled(current == 0)
                                .tooltip("Previous page")
                                .on_click(prev_click),
                        )
                        // Reserve a fixed lane so the readout does not shift as the
                        // page count grows from 9 to 10.
                        .child(
                            div()
                                .min_w(px(112.0))
                                .text_xs()
                                .font_medium()
                                .text_color(fg)
                                .child(format!("Page {} of {}", current + 1, total)),
                        )
                        .child(
                            Button::new("btn-status-next")
                                .icon(IconName::ChevronRight)
                                .ghost()
                                .small()
                                .disabled(current + 1 >= total)
                                .tooltip("Next page")
                                .on_click(next_click),
                        )
                        .child(div().w_px().h(px(12.0)).bg(border))
                        .child(
                            Button::new("btn-status-zoom-out")
                                .icon(IconName::Minus)
                                .ghost()
                                .small()
                                .tooltip("Zoom out")
                                .on_click(zoom_out_click),
                        )
                        .child(
                            Button::new("btn-status-zoom-pct")
                                .label(SharedString::from(format!("{zoom_pct}%")))
                                .ghost()
                                .small()
                                .tooltip("Reset zoom to 100%")
                                .on_click(zoom_reset_click),
                        )
                        .child(
                            Button::new("btn-status-zoom-in")
                                .icon(IconName::Plus)
                                .ghost()
                                .small()
                                .tooltip("Zoom in")
                                .on_click(zoom_in_click),
                        )
                        .child(
                            Button::new("btn-status-fit-width")
                                .icon(gpui_kit::assets::IconName::MoveHorizontal)
                                .ghost()
                                .small()
                                .selected(self.reader.zoom_mode == ZoomMode::FitWidth)
                                .tooltip("Fit width (Ctrl+2)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_zoom_mode(ZoomMode::FitWidth, cx);
                                })),
                        )
                        .child(
                            Button::new("btn-status-fit-page")
                                .icon(gpui_kit::assets::IconName::Maximize2)
                                .ghost()
                                .small()
                                .selected(self.reader.zoom_mode == ZoomMode::FitPage)
                                .tooltip("Fit page (Ctrl+3)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_zoom_mode(ZoomMode::FitPage, cx);
                                })),
                        )
                        // Layout switcher next to the zoom controls: page layout is
                        // a reading-control, and the only other place it lived was
                        // one ribbon tab deep (View). Ghost + selected state so the
                        // three icons read as one mutually-exclusive choice.
                        .child(div().w_px().h(px(12.0)).bg(border))
                        .child(
                            Button::new("btn-status-layout-continuous")
                                .icon(IconName::GalleryVerticalEnd)
                                .ghost()
                                .small()
                                .selected(self.ribbon.layout_mode == PageLayoutMode::Continuous)
                                .tooltip("Continuous scroll")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_layout_mode(PageLayoutMode::Continuous, cx);
                                })),
                        )
                        .child(
                            Button::new("btn-status-layout-single")
                                .icon(IconName::Square)
                                .ghost()
                                .small()
                                .selected(self.ribbon.layout_mode == PageLayoutMode::SinglePage)
                                .tooltip("Single page")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_layout_mode(PageLayoutMode::SinglePage, cx);
                                })),
                        )
                        .child(
                            Button::new("btn-status-layout-two-page")
                                .icon(IconName::BookOpen)
                                .ghost()
                                .small()
                                .selected(self.ribbon.layout_mode == PageLayoutMode::TwoPageSpread)
                                .tooltip("Two-page spread")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_layout_mode(PageLayoutMode::TwoPageSpread, cx);
                                })),
                        )
                        .child(div().w_px().h(px(12.0)).bg(border))
                        .child(
                            Button::new("btn-status-present")
                                .icon(gpui_kit::assets::IconName::Presentation)
                                .ghost()
                                .small()
                                .tooltip("Present full screen (F5)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_presentation(window, cx);
                                })),
                        )
                        .child(
                            Button::new("btn-status-fullscreen")
                                .icon(gpui_kit::assets::IconName::Expand)
                                .ghost()
                                .small()
                                .tooltip("Full screen reading (F11)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_fullscreen(window, cx);
                                })),
                        )
                        .child(div().w_px().h(px(12.0)).bg(border))
                    })
                    // Logs used to be a labelled header button; it is a
                    // diagnostic, not navigation, so it lives at the end of the
                    // status bar where diagnostics belong.
                    .child(
                        Button::new("btn-status-logs")
                            .icon(IconName::SquareTerminal)
                            .ghost()
                            .small()
                            .selected(self.log_console.is_open)
                            .tooltip("Logs")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.log_console.is_open = !this.log_console.is_open;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for PdfbullView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let border = cx.theme().border;
        let primary = cx.theme().primary;
        let has_tabs = !self.tabs.tabs.is_empty();
        // Presentation and full screen show nothing but the pages.
        let chrome = !(self.reader.chrome_hidden() && has_tabs);
        self.note_startup_milestones(window, cx);
        // A command-line `-presentation` / `-fullscreen` waits for the file.
        if self.reader.start_ready {
            self.reader.start_ready = false;
            if let Some(mode) = self.reader.start_mode.take() {
                cx.on_next_frame(window, move |this, window, cx| match mode {
                    super::reader::StartMode::Presentation => this.toggle_presentation(window, cx),
                    super::reader::StartMode::Fullscreen => this.toggle_fullscreen(window, cx),
                });
            }
        }

        let ribbon_tabs = self.ribbon.render_tabs(cx, |this, tab, _, cx| {
            this.ribbon.active_tab = tab;
            cx.notify();
        });

        // Top Header bar
        let header_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h_10()
            .px_3()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .text_color(primary)
                            .child("PDFbull"),
                    )
                    .when(has_tabs, |el| el.child(ribbon_tabs)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("btn-header-palette")
                            .ghost()
                            .small()
                            .icon(gpui_kit::assets::IconName::Command)
                            .label("Commands")
                            .tooltip("Search every command (Ctrl+K)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_palette(window, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-header-about")
                            .ghost()
                            .small()
                            .icon(IconName::Info)
                            .tooltip("About PDFbull (F1)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialogs.active = Some(ActiveDialog::About);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-header-settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .tooltip("Settings (Ctrl+,)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialogs.active = Some(ActiveDialog::Settings);
                                cx.notify();
                            })),
                    ),
            );

        // Ribbon Action Strip — rendered via child `Entity<RibbonStripView>`
        let action_strip = self.ribbon_strip_view.clone();

        // Tabs Bar
        let tabs_bar = if has_tabs {
            Some(self.tabs.render(cx, |this, action, _, cx| {
                match action {
                    TabAction::SelectTab(idx) => {
                        // Bounds-check: an out-of-range index here left
                        // `active_tab_index == tabs.len()`, which made every
                        // downstream `tabs.get(active_idx)` silently fail —
                        // the canvas kept showing the closed document, no tab
                        // rendered as active, and Save/Print/OCR no-opped.
                        if idx < this.tabs.tabs.len() {
                            let old_idx = this.tabs.active_tab_index;
                            if old_idx != idx && this.dialogs.settings.auto_save {
                                let needs_save = this
                                    .tabs
                                    .tabs
                                    .get(old_idx)
                                    .is_some_and(|t| t.is_modified && t.path.is_some());
                                if needs_save {
                                    this.save_active_document(cx);
                                }
                            }
                            this.tabs.active_tab_index = idx;
                            this.sync_viewport_to_active_tab(cx);
                            this.persist_session_if_enabled();
                        } else {
                            tracing::warn!("Ignoring SelectTab({idx}): out of range");
                        }
                    }
                    TabAction::CloseTab(idx) => {
                        this.close_tab_at(idx, cx);
                    }
                    TabAction::NewTab => {
                        this.prompt_open_file(cx);
                    }
                    TabAction::CloseOthers(keep_idx) => {
                        if keep_idx < this.tabs.tabs.len() {
                            let target_ids: Vec<u64> = this
                                .tabs
                                .tabs
                                .iter()
                                .enumerate()
                                .filter(|(i, _)| *i != keep_idx)
                                .map(|(_, t)| t.id)
                                .collect();
                            let dirty_count = this
                                .tabs
                                .tabs
                                .iter()
                                .enumerate()
                                .filter(|(i, t)| *i != keep_idx && t.is_modified)
                                .count();
                            this.close_tab_ids_with_prompt(target_ids, dirty_count, cx);
                        }
                    }
                    TabAction::CloseToRight(idx) => {
                        let keep = idx.saturating_add(1).min(this.tabs.tabs.len());
                        let target_ids: Vec<u64> =
                            this.tabs.tabs[keep..].iter().map(|t| t.id).collect();
                        let dirty_count = this.tabs.tabs[keep..]
                            .iter()
                            .filter(|t| t.is_modified)
                            .count();
                        this.close_tab_ids_with_prompt(target_ids, dirty_count, cx);
                    }
                }
                cx.notify();
            }))
        } else {
            None
        };

        // Main Center Area (Welcome vs Document Workspace)
        //
        // NOTE: `render` must stay side-effect free. It used to write
        // `viewport.current_page` and then call `render_needed_pages`, which
        // mutates `rendering_pages` and detaches engine tasks. A render pass
        // can be speculative and discarded, so that both mutated the model
        // outside the event loop and queued engine commands from inside the
        // frame. Page tracking is now driven by the scroll handler and
        // `sync_viewport_to_active_tab`; if the offset moved without an event
        // (e.g. a scrollbar drag), only an explicit `cx.notify()` is issued
        // and the follow-up `on_window_event` pass does the work.
        let canvas_scroll_y: f32 = self.viewport.scroll_handle.offset().y.into();
        let thumb_scroll_y: f32 = self.sidebar.thumb_scroll.offset().y.into();
        if (canvas_scroll_y - self.last_canvas_scroll_y).abs() > 2.0
            || (thumb_scroll_y - self.last_thumb_scroll_y).abs() > 2.0
        {
            cx.on_next_frame(window, |this, _, cx| {
                let cur_canvas_y: f32 = this.viewport.scroll_handle.offset().y.into();
                if (cur_canvas_y - this.last_canvas_scroll_y).abs() > 2.0 {
                    this.last_canvas_scroll_y = cur_canvas_y;
                    let vis = this.viewport.calculate_visible_page_continuous();
                    if vis != this.viewport.current_page {
                        this.viewport.current_page = vis;
                        this.render_needed_pages(cx);
                    }
                    cx.notify();
                }
                let cur_thumb_y: f32 = this.sidebar.thumb_scroll.offset().y.into();
                if (cur_thumb_y - this.last_thumb_scroll_y).abs() > 2.0 {
                    this.last_thumb_scroll_y = cur_thumb_y;
                    if this.sidebar.is_open
                        && this.sidebar.mode == super::sidebar::SidebarMode::Thumbnails
                        && let Some(doc_id) = this.active_doc_id
                    {
                        let (start, end) = this.sidebar.thumbnail_window(this.viewport.total_pages);
                        for p in start..end {
                            if !this.sidebar.thumbnails.contains_key(&p) {
                                this.request_thumbnail(doc_id, p, cx);
                            }
                        }
                    }
                    cx.notify();
                }
            });
        }
        let center_area: AnyElement = if has_tabs {
            let visible_page = self.viewport.calculate_visible_page_continuous();
            if visible_page != self.viewport.current_page {
                tracing::debug!(
                    "Visible page drifted: current={} visible={visible_page}",
                    self.viewport.current_page
                );
            }

            let sidebar = self.sidebar_view.clone();
            let canvas = self.canvas_view.clone();

            let canvas_pane = div()
                .flex()
                .flex_col()
                .flex_1()
                .h_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .w_full()
                        .min_h_0()
                        .overflow_hidden()
                        .child(canvas),
                );

            if chrome && self.sidebar.is_open {
                gpui_kit::component::h_resizable("workspace-split")
                    .child(
                        gpui_kit::component::resizable_panel()
                            .size(px(self.sidebar.width))
                            .size_range(px(180.0)..px(520.0))
                            .child(sidebar),
                    )
                    .child(gpui_kit::component::resizable_panel().child(canvas_pane))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .overflow_hidden()
                    .child(canvas_pane)
                    .into_any_element()
            }
        } else {
            self.welcome
                .render(cx, |this, action, _, cx| {
                    match action {
                        WelcomeAction::NewFile => {
                            this.prompt_create_blank_document(cx);
                        }
                        WelcomeAction::OpenFile => {
                            this.prompt_open_file(cx);
                        }
                        WelcomeAction::DropFiles(paths) => {
                            let mut opened = false;
                            for path in paths {
                                this.open_pdf_path(&path.to_string_lossy(), None, cx);
                                opened = true;
                            }
                            if opened {
                                cx.notify();
                            }
                        }
                        WelcomeAction::MergeFiles => {
                            this.prompt_merge_files(cx);
                        }
                        WelcomeAction::PageOrganizer => {
                            this.dialogs.active = Some(ActiveDialog::PageOrganizer);
                        }
                        WelcomeAction::DigitalSignatures => {
                            this.dialogs.active = Some(ActiveDialog::Signature);
                        }
                        WelcomeAction::Security => {
                            this.dialogs.active = Some(ActiveDialog::Security);
                        }
                        WelcomeAction::OpenRecent(idx) => {
                            if let Some(entry) = this.welcome.recent_files.get(idx).cloned() {
                                this.open_pdf_path(&entry.path.to_string_lossy(), None, cx);
                            }
                        }
                        WelcomeAction::Settings => {
                            this.dialogs.active = Some(ActiveDialog::Settings);
                        }
                        WelcomeAction::About => {
                            this.dialogs.active = Some(ActiveDialog::About);
                        }
                    }
                    cx.notify();
                })
                .into_any_element()
        };

        // Bottom Status Bar
        //
        // There used to be *two* stacked bars: the document one built by
        // `render_status_bar` (page navigation + zoom, pinned to the bottom of
        // the right-hand column) and this one (page count + zoom + the status
        // message), pinned to the bottom of the window. Both reported the page
        // and the zoom, so the same facts appeared twice on screen at once, and
        // `render_status_bar` only existed on the document workspace. There is
        // now a single bar, rendered once at the window level so the welcome
        // screen and the document workspace share it.
        let status_bar = self.render_status_bar(cx);

        // Log Console Drawer (if open) — rendered via child `Entity<LogConsoleView>`
        if self.log_console.is_open {
            self.log_console.sync_from_logging();
        }
        let log_drawer: Option<AnyElement> = if self.log_console.is_open {
            Some(self.log_console_view.clone().into_any_element())
        } else {
            None
        };

        // Dialog Overlay (if active)
        let dialog_overlay = self.dialogs.render_overlay(
            cx,
            |this, _, cx| {
                this.dialogs.active = None;
                cx.notify();
            },
            |this, action, _, cx| {
                // Only actions that commit the whole dialog close it. Pure selections
                // (a watermark preset chip), settings modifications, and repeatable page operations
                // (rotate, delete) must not: the Page Organizer is a
                // multi-operation modal, and dismissing it after the first
                // button press meant rotating page after page required
                // reopening it each time.
                if !matches!(
                    action,
                    DialogAction::SelectWatermark(_)
                        | DialogAction::RotatePages(_)
                        | DialogAction::SelectSecurityAlgorithm(_)
                        | DialogAction::ToggleSecurityPerm(_)
                        | DialogAction::ToggleSignatureVisible
                        | DialogAction::ToggleSignaturePades
                        | DialogAction::SetSettingsTheme(_)
                        | DialogAction::SetSettingsZoom(_)
                        | DialogAction::SetSettingsQuality(_)
                        | DialogAction::SetSettingsCacheMemory(_)
                        | DialogAction::ToggleRestoreSession
                        | DialogAction::ToggleRememberLastFile
                        | DialogAction::ToggleAutoSave
                        | DialogAction::ToggleShowLogsOnStart
                        | DialogAction::ResetSettings
                        | DialogAction::OpenGitHub
                ) {
                    this.dialogs.active = None;
                }
                match action {
                    DialogAction::SelectWatermark(text) => {
                        this.dialogs.selected_watermark = text;
                    }
                    DialogAction::SelectSecurityAlgorithm(algo) => {
                        // Selection only — the dialog stays open until Apply.
                        this.dialogs.security_algorithm = algo;
                    }
                    DialogAction::SetWatermark(text) => {
                        this.apply_watermark(&text, cx);
                    }
                    DialogAction::SetHeaderFooter(h, f) => {
                        // Read the editors when they exist; allow clearing either field to empty.
                        let h = this
                            .dialogs
                            .header_input
                            .as_ref()
                            .map(|i| i.read(cx).value().to_string())
                            .unwrap_or(h);
                        let f = this
                            .dialogs
                            .footer_input
                            .as_ref()
                            .map(|i| i.read(cx).value().to_string())
                            .unwrap_or(f);
                        this.apply_header_footer(&h, &f, cx);
                    }
                    DialogAction::SetPassword(pwd) => {
                        let pwd = if pwd.is_empty() {
                            this.dialogs.password_input.clone()
                        } else {
                            pwd
                        };
                        this.apply_password(&pwd, cx);
                    }
                    DialogAction::RotatePages(angle) => {
                        this.rotate_active_pages(Some(vec![this.viewport.current_page]), angle, cx);
                    }
                    DialogAction::RotateCurrentPage(angle) => {
                        this.rotate_active_pages(Some(vec![this.viewport.current_page]), angle, cx);
                    }
                    DialogAction::RotateAllPages(angle) => {
                        this.rotate_active_pages(None, angle, cx);
                    }
                    DialogAction::DeleteCurrentPage => {
                        this.delete_current_page(cx);
                    }
                    DialogAction::ApplySecurity(algo) => {
                        this.apply_security(&algo, cx);
                    }
                    DialogAction::ToggleSecurityPerm(perm) => {
                        let p = &mut this.dialogs.security_permissions;
                        match perm {
                            "print" => p.print = !p.print,
                            "modify" => p.modify = !p.modify,
                            "copy" => p.copy = !p.copy,
                            "annotate" => p.annotate = !p.annotate,
                            _ => {}
                        }
                    }
                    DialogAction::ToggleSignatureVisible => {
                        this.dialogs.sig_visible = !this.dialogs.sig_visible;
                    }
                    DialogAction::ToggleSignaturePades => {
                        this.dialogs.sig_pades = !this.dialogs.sig_pades;
                    }
                    DialogAction::SignDocument => {
                        this.prompt_sign_document(cx);
                    }
                    DialogAction::ApplyMetadata {
                        title,
                        author,
                        subject,
                        keywords,
                        creator,
                    } => {
                        // Remember the committed values so reopening the dialog
                        // shows what is actually on the document, not whatever
                        // the editors happened to hold last time.
                        let slots = [
                            title.as_deref().unwrap_or("").to_string(),
                            author.as_deref().unwrap_or("").to_string(),
                            subject.as_deref().unwrap_or("").to_string(),
                            keywords.as_deref().unwrap_or("").to_string(),
                            creator.as_deref().unwrap_or("").to_string(),
                        ];
                        // Seed the editors from the document before applying,
                        // so a partially-blank Apply does not silently drop the
                        // fields the user left alone.
                        for (slot, value) in this.dialogs.metadata_values.iter_mut().zip(slots) {
                            *slot = value;
                        }
                        this.apply_metadata_update(
                            title.as_deref(),
                            author.as_deref(),
                            subject.as_deref(),
                            keywords.as_deref(),
                            creator.as_deref(),
                            cx,
                        );
                    }
                    DialogAction::Close => {}
                    DialogAction::SetNoteContent(text) => {
                        let id = this.dialogs.note_annotation_id;
                        if let Some(id) = id {
                            for ann in this.viewport.annotations.iter_mut() {
                                if ann.id == id {
                                    match &mut ann.style {
                                        crate::models::AnnotationStyle::Text {
                                            text: t, ..
                                        } => {
                                            *t = text.clone();
                                        }
                                        crate::models::AnnotationStyle::StickyNote {
                                            comment,
                                            ..
                                        } => {
                                            *comment = text.clone();
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            this.viewport.reindex_annotations();
                        }
                        this.dialogs.note_annotation_id = None;
                    }
                    DialogAction::SetSettingsTheme(theme) => {
                        this.dialogs.settings.theme = theme.clone();
                        crate::storage::save_settings(&this.dialogs.settings);
                        let theme_mode = match theme {
                            crate::models::AppTheme::Light => gpui_kit::component::ThemeMode::Light,
                            crate::models::AppTheme::Dark => gpui_kit::component::ThemeMode::Dark,
                            crate::models::AppTheme::System => {
                                if crate::platform::is_system_dark_mode() {
                                    gpui_kit::component::ThemeMode::Dark
                                } else {
                                    gpui_kit::component::ThemeMode::Light
                                }
                            }
                        };
                        gpui_kit::component::Theme::change(theme_mode, None, cx);
                        this.status_message = Some("Theme preference saved.".into());
                    }
                    DialogAction::SetSettingsZoom(zoom_pct) => {
                        this.dialogs.settings.default_zoom = (zoom_pct as f32) / 100.0;
                        crate::storage::save_settings(&this.dialogs.settings);
                        this.status_message = Some(format!("Default zoom set to {zoom_pct}%."));
                    }
                    DialogAction::SetSettingsQuality(q) => {
                        this.dialogs.settings.render_quality = q;
                        crate::storage::save_settings(&this.dialogs.settings);
                        this.status_message = Some(format!("Render quality set to {q:?}."));
                    }
                    DialogAction::SetSettingsCacheMemory(mem) => {
                        this.dialogs.settings.max_cache_memory = mem;
                        crate::storage::save_settings(&this.dialogs.settings);
                        this.status_message = Some(format!("Cache limit set to {mem} MB."));
                    }
                    DialogAction::ToggleRestoreSession => {
                        this.dialogs.settings.restore_session =
                            !this.dialogs.settings.restore_session;
                        crate::storage::save_settings(&this.dialogs.settings);
                    }
                    DialogAction::ToggleRememberLastFile => {
                        this.dialogs.settings.remember_last_file =
                            !this.dialogs.settings.remember_last_file;
                        crate::storage::save_settings(&this.dialogs.settings);
                    }
                    DialogAction::ToggleAutoSave => {
                        this.dialogs.settings.auto_save = !this.dialogs.settings.auto_save;
                        crate::storage::save_settings(&this.dialogs.settings);
                    }
                    DialogAction::ToggleShowLogsOnStart => {
                        this.dialogs.settings.show_logs_on_start =
                            !this.dialogs.settings.show_logs_on_start;
                        crate::storage::save_settings(&this.dialogs.settings);
                    }
                    DialogAction::ResetSettings => {
                        let defaults = crate::models::AppSettings::default();
                        this.dialogs.settings = defaults.clone();
                        crate::storage::save_settings(&this.dialogs.settings);
                        let theme_mode = match defaults.theme {
                            crate::models::AppTheme::Light => gpui_kit::component::ThemeMode::Light,
                            crate::models::AppTheme::Dark => gpui_kit::component::ThemeMode::Dark,
                            crate::models::AppTheme::System => {
                                if crate::platform::is_system_dark_mode() {
                                    gpui_kit::component::ThemeMode::Dark
                                } else {
                                    gpui_kit::component::ThemeMode::Light
                                }
                            }
                        };
                        gpui_kit::component::Theme::change(theme_mode, None, cx);
                        this.status_message = Some("Settings reset to defaults.".into());
                    }
                    DialogAction::OpenGitHub => {
                        cx.open_url("https://github.com/SV-stark/PDFbull");
                    }
                }
                cx.notify();
            },
        );

        let goto_overlay = self.reader.render_goto(
            cx,
            self.viewport.current_page,
            self.viewport.total_pages,
            |this, window, cx| this.close_goto(window, cx),
        );
        let palette_overlay = self.reader.render_palette(
            cx,
            |this, command, window, cx| {
                this.close_palette(window, cx);
                this.run_reader_command(command, window, cx);
            },
            |this, window, cx| this.close_palette(window, cx),
        );

        // Assemble Top-level View
        let is_selecting = self.viewport.is_selecting;
        div()
            .track_focus(&self.focus_handle)
            .key_context("pdfbull_main")
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            .when(is_selecting, |el| {
                el.on_mouse_move(
                    cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                        this.update_drag_selection(
                            event.position,
                            event.pressed_button,
                            window,
                            cx,
                        );
                    }),
                )
                .capture_any_mouse_up(cx.listener(
                    |this, event: &gpui::MouseUpEvent, window, cx| {
                        if event.button == gpui::MouseButton::Left && this.viewport.is_selecting {
                            Self::finish_drag_selection(this, event.position, window, cx);
                        }
                    },
                ))
                .on_mouse_up_out(
                    gpui::MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                        if this.viewport.is_selecting {
                            Self::finish_drag_selection(this, event.position, window, cx);
                        }
                    }),
                )
            })
            .flex()
            .flex_col()
            .size_full()
            .relative()
            .bg(bg)
            .text_color(fg)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                // The old `|| path.is_file()` disjunct made the extension test
                // redundant, so dropping a PNG opened a permanent blank tab.
                let mut opened = false;
                for path in paths.paths() {
                    if !SidebarState::is_openable_pdf(path) {
                        tracing::warn!("Ignoring dropped non-PDF file: {}", path.display());
                        continue;
                    }
                    this.open_pdf_path(&path.to_string_lossy(), None, cx);
                    opened = true;
                }
                if opened {
                    cx.notify();
                }
            }))
            .when(chrome, |el| el.child(header_bar))
            .when(has_tabs && chrome, |el| el.child(action_strip))
            .when(chrome, |el| el.children(tabs_bar))
            .child(if let (true, Some(drawer)) = (chrome, log_drawer) {
                gpui_kit::component::v_resizable("main-log-split")
                    .child(
                        gpui_kit::component::resizable_panel().child(
                            div()
                                .flex_1()
                                .size_full()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(center_area),
                        ),
                    )
                    .child(
                        gpui_kit::component::resizable_panel()
                            .size(px(self.log_console.height))
                            .size_range(px(120.0)..px(480.0))
                            .child(drawer),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(center_area)
                    .into_any_element()
            })
            .when(chrome, |el| el.child(status_bar))
            .children(dialog_overlay)
            .children(goto_overlay)
            .children(palette_overlay)
    }
}
