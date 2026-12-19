use super::*;

impl PdfbullView {
    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let muted = cx.theme().muted;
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
                        el.child(
                            Button::new("btn-status-sidebar")
                                .icon(IconName::PanelLeft)
                                .ghost()
                                .small()
                                .selected(self.sidebar.is_open)
                                .tooltip("Toggle sidebar (Ctrl+B)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sidebar.is_open = !this.sidebar.is_open;
                                    this.reader.last_fit_size = (0.0, 0.0);
                                    cx.notify();
                                })),
                        )
                        .child(div().w_px().h_3().bg(border))
                        .child(div().text_xs().text_color(muted_fg).child(page_size_name(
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
                        // page count grows from 9 to 10; clickable to jump to any page.
                        .child(
                            Button::new("btn-status-goto-page")
                                .min_w_24()
                                .label(SharedString::from(format!(
                                    "Page {} of {}",
                                    current + 1,
                                    total
                                )))
                                .ghost()
                                .small()
                                .tooltip("Go to page (G)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_goto(window, cx);
                                })),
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
                        .child(div().w_px().h_3().bg(border))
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
                                .min_w_12()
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
                        .child(div().w_px().h_3().bg(border))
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
                        .child(div().w_px().h_3().bg(border))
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
                        .child(div().w_px().h_3().bg(border))
                    })
                    // Logs used to be a labelled header button; it is a
                    // diagnostic, not navigation, so it lives at the end of the
                    // status bar where diagnostics belong.
                    .child({
                        let is_dark = matches!(
                            self.dialogs.settings.theme,
                            crate::models::AppTheme::Dark | crate::models::AppTheme::Charcoal
                        ) || (self.dialogs.settings.theme
                            == crate::models::AppTheme::System
                            && crate::platform::is_system_dark_mode());
                        Button::new("btn-status-theme")
                            .icon(if is_dark {
                                IconName::Sun
                            } else {
                                IconName::Moon
                            })
                            .ghost()
                            .small()
                            .tooltip("Toggle light / dark theme")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let currently_dark = matches!(
                                    this.dialogs.settings.theme,
                                    crate::models::AppTheme::Dark
                                        | crate::models::AppTheme::Charcoal
                                ) || (this.dialogs.settings.theme
                                    == crate::models::AppTheme::System
                                    && crate::platform::is_system_dark_mode());
                                let next = if currently_dark {
                                    crate::models::AppTheme::Light
                                } else {
                                    crate::models::AppTheme::Dark
                                };
                                this.dialogs.settings.theme = next.clone();
                                crate::storage::save_settings(&this.dialogs.settings);
                                Self::apply_theme_and_scale(
                                    &next,
                                    this.dialogs.settings.ui_font_size,
                                    Some(window),
                                    cx,
                                );
                                cx.notify();
                            }))
                    })
                    .child(
                        Button::new("btn-status-logs")
                            .icon(IconName::SquareTerminal)
                            .ghost()
                            .small()
                            .selected(self.log_is_open(cx))
                            .tooltip("Logs")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = !this.log_is_open(cx);
                                this.set_log_open(next, cx);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_header_bar(&self, has_tabs: bool, cx: &mut Context<Self>) -> AnyElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let primary = cx.theme().primary;

        let ribbon_tabs = self.ribbon.render_tabs(cx, |this, tab, _, cx| {
            this.ribbon.active_tab = tab;
            this.ribbon.is_collapsed = false;
            cx.notify();
        });

        let compact_toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .child(
                Button::new("btn-compact-open")
                    .icon(IconName::FolderOpen)
                    .ghost()
                    .small()
                    .tooltip("Open PDF (Ctrl+O)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.prompt_open_file(cx);
                    })),
            )
            .child(
                Button::new("btn-compact-save")
                    .icon(IconName::FileText)
                    .ghost()
                    .small()
                    .tooltip("Save PDF (Ctrl+S)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_active_document(cx);
                    })),
            )
            .child(
                Button::new("btn-compact-undo")
                    .icon(IconName::Undo)
                    .ghost()
                    .small()
                    .tooltip("Undo (Ctrl+Z)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.undo_active_tab(cx);
                    })),
            )
            .child(
                Button::new("btn-compact-redo")
                    .icon(IconName::Redo)
                    .ghost()
                    .small()
                    .tooltip("Redo (Ctrl+Y)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.redo_active_tab(cx);
                    })),
            );

        div()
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
                    .gap_2()
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .text_color(primary)
                            .child("PDFbull"),
                    )
                    .when(has_tabs && !self.ribbon.compact_mode, |el| {
                        el.child(ribbon_tabs).child(
                            Button::new("btn-header-ribbon-collapse")
                                .icon(if self.ribbon.is_collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .ghost()
                                .small()
                                .tooltip(if self.ribbon.is_collapsed {
                                    "Expand ribbon"
                                } else {
                                    "Collapse ribbon"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ribbon.is_collapsed = !this.ribbon.is_collapsed;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(has_tabs && self.ribbon.compact_mode, |el| {
                        el.child(compact_toolbar)
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .when(has_tabs, |el| {
                        el.child(
                            Button::new("btn-header-find")
                                .ghost()
                                .small()
                                .icon(IconName::Search)
                                .selected(self.find_bar_open)
                                .tooltip("Find in document (Ctrl+F)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.find_bar_open {
                                        this.close_find_bar(window, cx);
                                    } else {
                                        this.open_find_bar(window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("btn-header-compact-mode")
                                .ghost()
                                .small()
                                .selected(self.ribbon.compact_mode)
                                .label(if self.ribbon.compact_mode {
                                    "Ribbon"
                                } else {
                                    "Compact"
                                })
                                .tooltip("Switch between Compact Toolbar and Full Ribbon")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ribbon.compact_mode = !this.ribbon.compact_mode;
                                    this.reader.last_fit_size = (0.0, 0.0);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("btn-header-palette")
                            .ghost()
                            .small()
                            .icon(gpui_kit::assets::IconName::Command)
                            .label("Commands…")
                            .tooltip("Search every command (Ctrl+K)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_palette(window, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-header-shortcuts")
                            .ghost()
                            .small()
                            .label("?")
                            .tooltip("Keyboard shortcuts (?)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_dialog(ActiveDialog::Shortcuts, window, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-header-about")
                            .ghost()
                            .small()
                            .icon(IconName::Info)
                            .tooltip("About PDFbull (F1)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_dialog(ActiveDialog::About, window, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-header-settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .tooltip("Settings (Ctrl+,)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_dialog(ActiveDialog::Settings, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let muted_fg = cx.theme().muted_foreground;
        let match_count = self.sidebar.search_results.len();
        let query_non_empty = !self.sidebar.search_query.trim().is_empty();
        let counter_label = if match_count > 0 {
            format!(
                "{} / {}",
                (self.find_match_index % match_count) + 1,
                match_count
            )
        } else if query_non_empty {
            "0 / 0".to_string()
        } else {
            String::new()
        };
        let find_input_el = self.find_input.as_ref().map(|i| {
            gpui_kit::component::input::Input::new(i)
                .id("floating-find-input")
                .w(px(200.0))
        });

        div()
            .absolute()
            .top_3()
            .right_4()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .py_1p5()
            .rounded_lg()
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when_some(find_input_el, |el, i| el.child(i))
            .when(!counter_label.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .px_1()
                        .child(counter_label),
                )
            })
            .child(
                Button::new("btn-find-prev")
                    .icon(IconName::ChevronLeft)
                    .ghost()
                    .small()
                    .disabled(match_count == 0)
                    .tooltip("Previous match")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.step_find_match(-1, cx);
                    })),
            )
            .child(
                Button::new("btn-find-next")
                    .icon(IconName::ChevronRight)
                    .ghost()
                    .small()
                    .disabled(match_count == 0)
                    .tooltip("Next match (Enter)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.step_find_match(1, cx);
                    })),
            )
            .child(
                Button::new("btn-find-close")
                    .icon(IconName::Close)
                    .ghost()
                    .small()
                    .tooltip("Close (Esc)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_find_bar(window, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_selection_pill(&self, cx: &mut Context<Self>) -> AnyElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        div()
            .absolute()
            .top_3()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_full()
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("btn-sel-copy")
                            .label("Copy")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_selection_to_clipboard(cx);
                            })),
                    )
                    .child(
                        Button::new("btn-sel-highlight")
                            .label("Highlight")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.annotate_current_selection("highlight", cx);
                            })),
                    )
                    .child(
                        Button::new("btn-sel-underline")
                            .label("Underline")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.annotate_current_selection("underline", cx);
                            })),
                    )
                    .child(
                        Button::new("btn-sel-strikeout")
                            .label("Strikeout")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.annotate_current_selection("strikeout", cx);
                            })),
                    )
                    .child(
                        Button::new("btn-sel-clear")
                            .icon(IconName::Close)
                            .ghost()
                            .small()
                            .tooltip("Clear selection")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.viewport.selection_start = None;
                                this.viewport.selection_end = None;
                                this.viewport.selection_page_range = None;
                                this.viewport.selected_text = None;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn handle_tab_action(&mut self, action: TabAction, cx: &mut Context<Self>) {
        match action {
            TabAction::SelectTab(idx) => {
                if idx < self.tabs.tabs.len() {
                    let old_idx = self.tabs.active_tab_index;
                    if old_idx != idx && self.dialogs.settings.auto_save {
                        let needs_save = self
                            .tabs
                            .tabs
                            .get(old_idx)
                            .is_some_and(|t| t.is_modified && t.path.is_some());
                        if needs_save {
                            self.save_active_document(cx);
                        }
                    }
                    self.tabs.active_tab_index = idx;
                    self.sync_viewport_to_active_tab(cx);
                    self.persist_session_if_enabled();
                } else {
                    tracing::warn!("Ignoring SelectTab({idx}): out of range");
                }
            }
            TabAction::CloseTab(idx) => {
                self.close_tab_at(idx, cx);
            }
            TabAction::NewTab => {
                self.prompt_open_file(cx);
            }
            TabAction::CloseOthers(keep_idx) => {
                if keep_idx < self.tabs.tabs.len() {
                    let target_ids: Vec<u64> = self
                        .tabs
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(i, t)| *i != keep_idx && !self.tabs.is_pinned(t.id))
                        .map(|(_, t)| t.id)
                        .collect();
                    let dirty_count = self
                        .tabs
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(i, t)| {
                            *i != keep_idx && !self.tabs.is_pinned(t.id) && t.is_modified
                        })
                        .count();
                    self.close_tab_ids_with_prompt(target_ids, dirty_count, cx);
                }
            }
            TabAction::CloseToRight(idx) => {
                let keep = idx.saturating_add(1).min(self.tabs.tabs.len());
                let target_ids: Vec<u64> = self.tabs.tabs[keep..]
                    .iter()
                    .filter(|t| !self.tabs.is_pinned(t.id))
                    .map(|t| t.id)
                    .collect();
                let dirty_count = self.tabs.tabs[keep..]
                    .iter()
                    .filter(|t| !self.tabs.is_pinned(t.id) && t.is_modified)
                    .count();
                self.close_tab_ids_with_prompt(target_ids, dirty_count, cx);
            }
            TabAction::TogglePin(idx) => {
                self.tabs.toggle_pin(idx);
            }
        }
        cx.notify();
    }

    fn handle_welcome_action(
        &mut self,
        action: WelcomeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            WelcomeAction::NewFile => {
                self.prompt_create_blank_document(cx);
            }
            WelcomeAction::OpenFile => {
                self.prompt_open_file(cx);
            }
            WelcomeAction::DropFiles(paths) => {
                let mut opened = false;
                for path in paths {
                    self.open_pdf_path(&path.to_string_lossy(), None, cx);
                    opened = true;
                }
                if opened {
                    cx.notify();
                }
            }
            WelcomeAction::MergeFiles => {
                self.prompt_merge_files(cx);
            }
            WelcomeAction::PageOrganizer => {
                self.open_dialog(ActiveDialog::PageOrganizer, window, cx);
            }
            WelcomeAction::DigitalSignatures => {
                self.open_dialog(ActiveDialog::Signature, window, cx);
            }
            WelcomeAction::Security => {
                self.open_dialog(ActiveDialog::Security, window, cx);
            }
            WelcomeAction::OpenRecent(idx) => {
                if let Some(entry) = self.welcome.recent_files.get(idx).cloned() {
                    self.open_pdf_path(&entry.path.to_string_lossy(), None, cx);
                }
            }
            WelcomeAction::ClearRecent => {
                crate::storage::clear_recent_files();
                self.welcome.recent_files.clear();
                self.status_message = Some("Cleared recent documents.".into());
            }
            WelcomeAction::Shortcuts => {
                self.open_dialog(ActiveDialog::Shortcuts, window, cx);
            }
            WelcomeAction::Settings => {
                self.open_dialog(ActiveDialog::Settings, window, cx);
            }
            WelcomeAction::About => {
                self.open_dialog(ActiveDialog::About, window, cx);
            }
        }
        cx.notify();
    }

    fn handle_dialog_action(
        &mut self,
        action: DialogAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            action,
            DialogAction::SelectWatermark(_)
                | DialogAction::RotatePages(_)
                | DialogAction::SelectSecurityAlgorithm(_)
                | DialogAction::ToggleSecurityPerm(_)
                | DialogAction::ToggleSignatureVisible
                | DialogAction::ToggleSignaturePades
                | DialogAction::SetSettingsTheme(_)
                | DialogAction::SetSettingsUiScale(_)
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
            self.close_dialog(window, cx);
        }
        match action {
            DialogAction::SelectWatermark(text) => {
                self.dialogs.selected_watermark = text;
            }
            DialogAction::SelectSecurityAlgorithm(algo) => {
                self.dialogs.security_algorithm = algo;
            }
            DialogAction::SetWatermark(text) => {
                self.apply_watermark(&text, cx);
            }
            DialogAction::SetHeaderFooter(h, f) => {
                let h = self
                    .dialogs
                    .header_input
                    .as_ref()
                    .map(|i| i.read(cx).value().to_string())
                    .unwrap_or(h);
                let f = self
                    .dialogs
                    .footer_input
                    .as_ref()
                    .map(|i| i.read(cx).value().to_string())
                    .unwrap_or(f);
                self.apply_header_footer(&h, &f, cx);
            }
            DialogAction::SetPassword(pwd) => {
                let pwd = if pwd.is_empty() {
                    self.dialogs.password_input.clone()
                } else {
                    pwd
                };
                self.apply_password(&pwd, cx);
            }
            DialogAction::RotatePages(angle) | DialogAction::RotateCurrentPage(angle) => {
                self.rotate_active_pages(Some(vec![self.viewport.current_page]), angle, cx);
            }
            DialogAction::RotateAllPages(angle) => {
                self.rotate_active_pages(None, angle, cx);
            }
            DialogAction::DeleteCurrentPage => {
                self.delete_current_page(cx);
            }
            DialogAction::ApplySecurity(algo) => {
                self.apply_security(&algo, cx);
            }
            DialogAction::ToggleSecurityPerm(perm) => {
                let p = &mut self.dialogs.security_permissions;
                match perm {
                    "print" => p.print = !p.print,
                    "modify" => p.modify = !p.modify,
                    "copy" => p.copy = !p.copy,
                    "annotate" => p.annotate = !p.annotate,
                    _ => {}
                }
            }
            DialogAction::ToggleSignatureVisible => {
                self.dialogs.sig_visible = !self.dialogs.sig_visible;
            }
            DialogAction::ToggleSignaturePades => {
                self.dialogs.sig_pades = !self.dialogs.sig_pades;
            }
            DialogAction::SignDocument => {
                self.prompt_sign_document(cx);
            }
            DialogAction::ApplyMetadata {
                title,
                author,
                subject,
                keywords,
                creator,
            } => {
                let slots = [
                    title.as_deref().unwrap_or("").to_string(),
                    author.as_deref().unwrap_or("").to_string(),
                    subject.as_deref().unwrap_or("").to_string(),
                    keywords.as_deref().unwrap_or("").to_string(),
                    creator.as_deref().unwrap_or("").to_string(),
                ];
                for (slot, value) in self.dialogs.metadata_values.iter_mut().zip(slots) {
                    *slot = value;
                }
                self.apply_metadata_update(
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
                let id = self.dialogs.note_annotation_id;
                if let Some(id) = id {
                    for ann in self.viewport.annotations.iter_mut() {
                        if ann.id == id {
                            match &mut ann.style {
                                crate::models::AnnotationStyle::Text { text: t, .. } => {
                                    *t = text.clone();
                                }
                                crate::models::AnnotationStyle::StickyNote { comment, .. } => {
                                    *comment = text.clone();
                                }
                                _ => {}
                            }
                        }
                    }
                    self.viewport.reindex_annotations();
                }
                self.dialogs.note_annotation_id = None;
            }
            DialogAction::SetSettingsTheme(theme) => {
                self.dialogs.settings.theme = theme.clone();
                crate::storage::save_settings(&self.dialogs.settings);
                Self::apply_theme_and_scale(
                    &theme,
                    self.dialogs.settings.ui_font_size,
                    Some(window),
                    cx,
                );
                self.status_message = Some("Theme preference saved.".into());
            }
            DialogAction::SetSettingsUiScale(size_px) => {
                self.dialogs.settings.ui_font_size = size_px as f32;
                crate::storage::save_settings(&self.dialogs.settings);
                Self::apply_theme_and_scale(
                    &self.dialogs.settings.theme,
                    self.dialogs.settings.ui_font_size,
                    Some(window),
                    cx,
                );
                self.status_message = Some(format!("Interface scale set to {size_px}px."));
            }
            DialogAction::SetSettingsZoom(zoom_pct) => {
                self.dialogs.settings.default_zoom = (zoom_pct as f32) / 100.0;
                crate::storage::save_settings(&self.dialogs.settings);
                self.status_message = Some(format!("Default zoom set to {zoom_pct}%."));
            }
            DialogAction::SetSettingsQuality(q) => {
                self.dialogs.settings.render_quality = q;
                crate::storage::save_settings(&self.dialogs.settings);
                self.status_message = Some(format!("Render quality set to {q:?}."));
            }
            DialogAction::SetSettingsCacheMemory(mem) => {
                self.dialogs.settings.max_cache_memory = mem;
                crate::storage::save_settings(&self.dialogs.settings);
                self.status_message = Some(format!("Cache limit set to {mem} MB."));
            }
            DialogAction::ToggleRestoreSession => {
                self.dialogs.settings.restore_session = !self.dialogs.settings.restore_session;
                crate::storage::save_settings(&self.dialogs.settings);
            }
            DialogAction::ToggleRememberLastFile => {
                self.dialogs.settings.remember_last_file =
                    !self.dialogs.settings.remember_last_file;
                crate::storage::save_settings(&self.dialogs.settings);
            }
            DialogAction::ToggleAutoSave => {
                self.dialogs.settings.auto_save = !self.dialogs.settings.auto_save;
                crate::storage::save_settings(&self.dialogs.settings);
            }
            DialogAction::ToggleShowLogsOnStart => {
                self.dialogs.settings.show_logs_on_start =
                    !self.dialogs.settings.show_logs_on_start;
                crate::storage::save_settings(&self.dialogs.settings);
            }
            DialogAction::ResetSettings => {
                let defaults = crate::models::AppSettings::default();
                self.dialogs.settings = defaults.clone();
                crate::storage::save_settings(&self.dialogs.settings);
                gpui_kit::component::Theme::change(Self::theme_mode_for(&defaults.theme), None, cx);
                self.status_message = Some("Settings reset to defaults.".into());
            }
            DialogAction::OpenGitHub => {
                cx.open_url("https://github.com/SV-stark/PDFbull");
            }
        }
        cx.notify();
    }
}

impl Render for PdfbullView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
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

        let header_bar = self.render_header_bar(has_tabs, cx);

        // Ribbon Action Strip — rendered via child `Entity<RibbonStripView>`
        let action_strip = self.ribbon_strip_view.clone();

        // Tabs Bar
        let tabs_bar = if has_tabs {
            Some(
                self.tabs
                    .render(cx, |this, action, _, cx| this.handle_tab_action(action, cx)),
            )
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

            let has_selection = !self.find_bar_open
                && self
                    .viewport
                    .selected_text
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());

            let mut canvas_pane = div()
                .relative()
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

            if chrome && self.find_bar_open {
                canvas_pane = canvas_pane.child(self.render_find_bar(cx));
            } else if chrome && has_selection {
                canvas_pane = canvas_pane.child(self.render_selection_pill(cx));
            }

            let primary_or_split = if let Some(split_idx) = self
                .split_tab_index
                .filter(|&i| i < self.tabs.tabs.len() && self.tabs.tabs.len() > 1)
            {
                let split_pane = self.render_split_pane(split_idx, cx);
                gpui_kit::component::h_resizable("dual-pane-split")
                    .child(gpui_kit::component::resizable_panel().child(canvas_pane))
                    .child(gpui_kit::component::resizable_panel().child(split_pane))
                    .into_any_element()
            } else {
                canvas_pane.into_any_element()
            };

            if chrome && self.sidebar.is_open {
                gpui_kit::component::h_resizable("workspace-split")
                    .child(
                        gpui_kit::component::resizable_panel()
                            .size(px(self.sidebar.width))
                            .size_range(px(180.0)..px(520.0))
                            .child(sidebar),
                    )
                    .child(gpui_kit::component::resizable_panel().child(primary_or_split))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .overflow_hidden()
                    .child(primary_or_split)
                    .into_any_element()
            }
        } else {
            self.welcome
                .render(cx, |this, action, window, cx| {
                    this.handle_welcome_action(action, window, cx);
                })
                .into_any_element()
        };

        // Bottom Status Bar
        let status_bar = self.render_status_bar(cx);

        // Log Console Drawer (if open) — rendered via child `Entity<LogConsoleView>`
        let log_drawer: Option<AnyElement> = if self.log_is_open(cx) {
            Some(self.log_console_view.clone().into_any_element())
        } else {
            None
        };

        // Dialog Overlay (if active)
        let dialog_overlay = self.dialogs.render_overlay(
            cx,
            |this, window, cx| {
                this.close_dialog(window, cx);
            },
            |this, action, window, cx| {
                this.handle_dialog_action(action, window, cx);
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

        let quick_look_overlay = self.render_quick_look_overlay(cx);
        let drop_chooser_overlay = self.render_drop_chooser_overlay(cx);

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
                let mut valid_pdfs = Vec::new();
                for path in paths.paths() {
                    if !SidebarState::is_openable_pdf(path) {
                        tracing::warn!("Ignoring dropped non-PDF file: {}", path.display());
                        continue;
                    }
                    valid_pdfs.push(path.clone());
                }
                if valid_pdfs.len() == 1 {
                    this.open_pdf_path(&valid_pdfs[0].to_string_lossy(), None, cx);
                    cx.notify();
                } else if valid_pdfs.len() >= 2 {
                    this.pending_drop_paths = valid_pdfs;
                    cx.notify();
                }
            }))
            .when(chrome, |el| el.child(header_bar))
            .when(
                has_tabs && chrome && !self.ribbon.is_collapsed && !self.ribbon.compact_mode,
                |el| el.child(action_strip),
            )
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
                            .size(px(self.log_height(cx)))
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
            .children(quick_look_overlay)
            .children(drop_chooser_overlay)
    }
}

impl PdfbullView {
    fn render_drop_chooser_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.pending_drop_paths.len() < 2 {
            return None;
        }
        let count = self.pending_drop_paths.len();
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;

        let panel = div()
            .id("drop-chooser-panel")
            .w(rems(26.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_xl()
            .shadow_lg()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(fg)
                    .child(format!("Open {count} PDF files?")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted_fg)
                    .child("Open each file in its own tab, or merge them into a single PDF."),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("btn-drop-cancel")
                            .label("Cancel")
                            .outline()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pending_drop_paths.clear();
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-drop-merge")
                            .label("Merge into one PDF…")
                            .outline()
                            .on_click(cx.listener(|this, _, window, cx| {
                                let paths: Vec<String> = this
                                    .pending_drop_paths
                                    .drain(..)
                                    .map(|p| p.to_string_lossy().to_string())
                                    .collect();
                                this.focus_handle.focus(window, cx);
                                this.merge_pdf_paths(paths, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-drop-open-all")
                            .label(format!("Open all {count}"))
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| {
                                let paths: Vec<std::path::PathBuf> =
                                    std::mem::take(&mut this.pending_drop_paths);
                                for p in &paths {
                                    this.open_pdf_path(&p.to_string_lossy(), None, cx);
                                }
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            })),
                    ),
            );

        Some(
            div()
                .id("drop-chooser-backdrop")
                .absolute()
                .inset_0()
                .size_full()
                .bg(bg.opacity(0.75))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.pending_drop_paths.clear();
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }))
                .child(panel)
                .into_any_element(),
        )
    }

    fn render_split_pane(&self, split_idx: usize, cx: &mut Context<Self>) -> AnyElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let muted = cx.theme().muted;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let tab = &self.tabs.tabs[split_idx];
        let tab_title = tab.title.clone();
        let tab_doc_id = tab.doc_id;
        let total_pages = tab_doc_id
            .and_then(|id| self.doc_geometry.get(&id))
            .map(|g| g.page_count)
            .unwrap_or(1);
        let split_page = self.split_page.min(total_pages.saturating_sub(1));
        let tab_count = self.tabs.tabs.len();

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(bg)
            .border_l_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .bg(muted)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(
                                Button::new("btn-split-prev-tab")
                                    .icon(IconName::ChevronLeft)
                                    .ghost()
                                    .small()
                                    .tooltip("Previous tab in split pane")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if tab_count > 1 {
                                            this.split_tab_index = Some(
                                                (split_idx + tab_count - 1) % tab_count,
                                            );
                                            this.split_page = 0;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(fg)
                                    .truncate()
                                    .child(tab_title),
                            )
                            .child(
                                Button::new("btn-split-next-tab")
                                    .icon(IconName::ChevronRight)
                                    .ghost()
                                    .small()
                                    .tooltip("Next tab in split pane")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if tab_count > 1 {
                                            this.split_tab_index = Some((split_idx + 1) % tab_count);
                                            this.split_page = 0;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .flex_none()
                            .child(
                                Button::new("btn-split-prev-page")
                                    .icon(IconName::ChevronLeft)
                                    .ghost()
                                    .small()
                                    .disabled(split_page == 0)
                                    .tooltip("Previous page")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.split_page = this.split_page.saturating_sub(1);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(format!("{} / {}", split_page + 1, total_pages)),
                            )
                            .child(
                                Button::new("btn-split-next-page")
                                    .icon(IconName::ChevronRight)
                                    .ghost()
                                    .small()
                                    .disabled(split_page + 1 >= total_pages)
                                    .tooltip("Next page")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.split_page + 1 < total_pages {
                                            this.split_page += 1;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("btn-split-focus-tab")
                                    .label("Activate")
                                    .ghost()
                                    .small()
                                    .tooltip("Switch main pane to this tab")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.handle_tab_action(TabAction::SelectTab(split_idx), cx);
                                    })),
                            )
                            .child(
                                Button::new("btn-split-close")
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .tooltip("Close split view (Ctrl+\\)")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.split_tab_index = None;
                                        this.reader.last_fit_size = (0.0, 0.0);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(fg)
                            .child(format!("Comparison Pane — Page {} of {}", split_page + 1, total_pages)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("Click Activate above to edit or scroll this document in the main viewport."),
                    ),
            )
            .into_any_element()
    }

    fn render_quick_look_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page_idx = self.quick_look_page?;
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted;
        let muted_fg = cx.theme().muted_foreground;
        let total = self.viewport.total_pages.max(1);
        let thumb = self.sidebar.thumbnails.get(&page_idx).cloned();

        let panel = div()
            .id("quick-look-panel")
            .w(rems(32.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_xl()
            .shadow_lg()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(fg)
                            .child(format!("Quick Look — Page {} of {}", page_idx + 1, total)),
                    )
                    .child(
                        Button::new("btn-quick-look-close-x")
                            .icon(IconName::Close)
                            .ghost()
                            .small()
                            .tooltip("Close (Esc)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.quick_look_page = None;
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_h(rems(20.0))
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(muted)
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_3()
                    .child(if let Some(img_src) = thumb {
                        img(img_src)
                            .max_h(rems(26.0))
                            .max_w_full()
                            .into_any_element()
                    } else {
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("Rendering page preview…")
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("btn-quick-look-close")
                            .label("Close")
                            .outline()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.quick_look_page = None;
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-quick-look-jump")
                            .label("Jump to page")
                            .primary()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.quick_look_page = None;
                                this.viewport.scroll_to_page(page_idx);
                                this.render_needed_pages(cx);
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            })),
                    ),
            );

        Some(
            div()
                .id("quick-look-backdrop")
                .absolute()
                .inset_0()
                .size_full()
                .bg(bg.opacity(0.75))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.quick_look_page = None;
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }))
                .child(panel)
                .into_any_element(),
        )
    }
}
