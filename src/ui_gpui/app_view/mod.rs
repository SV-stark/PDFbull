mod document_ops;
mod navigation;
mod panels;
mod render;
mod rendering;
mod selection;

use gpui_kit::base::StyledExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::{ActiveTheme, Disableable as _, IconName, Selectable as _, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use panels::{CanvasView, LogConsoleView, RibbonStripView, SidebarView};

use super::{
    canvas::{self, DocumentViewport},
    dialogs::{ActiveDialog, DialogAction, DialogsState},
    log_console::LogConsoleState,
    reader::{self, ReaderCommand, ReaderState, SavedView, ZoomMode},
    ribbon::{self, PageLayoutMode, RibbonAction, RibbonState},
    sidebar::{self, SidebarAction, SidebarState},
    tabs::{DocumentTab, TabAction, TabsState},
    welcome::{WelcomeAction, WelcomeState},
};

pub struct PdfbullView {
    pub engine: crate::engine::EngineState,
    pub active_doc_id: Option<crate::models::DocumentId>,
    pub rendering_pages: std::collections::HashSet<usize>,
    pub ribbon: RibbonState,
    pub tabs: TabsState,
    pub sidebar: SidebarState,
    pub viewport: DocumentViewport,
    pub dialogs: DialogsState,
    pub welcome: WelcomeState,
    pub focus_handle: FocusHandle,
    pub status_message: Option<String>,
    /// Pending encrypted-file open waiting for a password.
    pub pending_password_path: Option<String>,
    pub pending_password_doc_id: Option<crate::models::DocumentId>,
    /// Information dictionary (title, author, subject, keywords, creator,
    /// producer) for every document loaded through `LoadDocumentMeta`.
    ///
    /// The dialog's editors are seeded from this so a user sees what is
    /// actually on the document before editing it. Blank fields mean "leave
    /// untouched", so a stale or missing entry costs the user their current
    /// values rather than corrupting them.
    pub doc_metadata:
        std::collections::HashMap<crate::models::DocumentId, crate::models::DocumentMetadata>,
    /// Annotations for every open document, keyed by `DocumentId`.
    ///
    /// The viewport holds only the *active* document's annotations, and
    /// switching tabs calls `reset_for_document`, which clears them. Nothing
    /// re-loaded them: `LoadAnnotations` was only ever sent from
    /// `open_pdf_path`. So highlight a page, switch to another tab, switch
    /// back, and the annotations were gone from the canvas — and pressing
    /// Ctrl+S then sent an *empty* list, which made the engine delete every
    /// `/PDFBULL:` annotation it had previously written and save nothing back.
    /// The user's saved highlights were erased from their file while the status
    /// bar reported success. Caching per document makes a tab switch lossless,
    /// and a document activated without a cached set is re-read from disk.
    pub annotations_by_doc:
        std::collections::HashMap<crate::models::DocumentId, Vec<crate::models::Annotation>>,
    /// Page count and page size for every open document.
    ///
    /// `reset_for_document` deliberately leaves `total_pages` alone (it is
    /// document data, not per-document *view* state), but that left the viewport
    /// reporting the geometry of whichever document was opened **last**. The
    /// "do we need to re-derive?" guard could never fire again, because
    /// `DocumentViewport::new` seeds `total_pages = 1` and `page_width = 595`.
    ///
    /// So switching from a 2-page tab to a 10-page tab left `total_pages = 2`:
    /// the Continuous strip laid out only two pages, the content fit the
    /// viewport, `max_offset` stayed 0 — and therefore no scrollbar was drawn
    /// and the wheel handler clamped the offset to 0. Continuous mode stopped
    /// scrolling entirely, and the thumbnail panel lost its scrollbar too.
    ///
    /// Geometry is expensive to derive (`inspect_pdf_geometry` parses the whole
    /// file, which froze the UI for seconds per switch), so it is cached per
    /// document rather than re-read on activation.
    pub doc_geometry: std::collections::HashMap<crate::models::DocumentId, DocGeometry>,
    pub active_search_seq: u64,
    /// Keyboard-first reading: fit modes, presentation, history, palette.
    pub reader: ReaderState,
    /// For tabs opened from a comic book or picture: the user's own file.
    /// The tab's `path` is the converted PDF copy the engine reads.
    pub tab_sources: std::collections::HashMap<crate::models::DocumentId, std::path::PathBuf>,
    /// Last page and zoom of every file opened, so a file reopens (and a tab
    /// comes back) where it was left. Persisted to `file_positions.json`.
    pub file_positions: crate::storage::FilePositions,
    /// Documents the engine has finished opening.
    opened_docs: std::collections::HashSet<crate::models::DocumentId>,
    /// Documents whose saved position has been applied to the viewport, so
    /// the viewport's page and zoom are really theirs and may be remembered.
    positioned_docs: std::collections::HashSet<crate::models::DocumentId>,
    /// Main window handle for creating `gpui-fast` dynamic GPU page textures.
    window_handle: Option<gpui_kit::AnyWindowHandle>,
    /// Last observed canvas scroll Y offset for detecting scrollbar thumb drags.
    last_canvas_scroll_y: f32,
    /// Last observed thumbnail sidebar scroll Y offset for lazy thumbnail loading.
    last_thumb_scroll_y: f32,
    /// Child `Entity` views for `gpui-fast` retained subtree caching across panels.
    ribbon_strip_view: gpui_kit::Entity<RibbonStripView>,
    sidebar_view: gpui_kit::Entity<SidebarView>,
    canvas_view: gpui_kit::Entity<CanvasView>,
    pub log_console_view: gpui_kit::Entity<LogConsoleView>,
    /// Keeps `sidebar.search_query` in sync with the sidebar's search editor.
    _search_sub: Option<Subscription>,
    /// Enter in the go-to-page box and the command palette.
    _reader_subs: Vec<Subscription>,
    /// Floating in-canvas Find bar (`Ctrl+F` / `/`).
    pub find_bar_open: bool,
    pub find_input: Option<Entity<gpui_kit::component::input::InputState>>,
    pub find_match_index: usize,
    _find_sub: Option<Subscription>,
    /// Optional side-by-side comparison tab index (`Ctrl+\`).
    pub split_tab_index: Option<usize>,
    /// Current 0-based page shown in the secondary comparison pane.
    pub split_page: usize,
    /// Optional Quick-Look preview page index (0-based) triggered from sidebar.
    pub quick_look_page: Option<usize>,
    /// Multi-PDF drop awaiting user choice (Open all vs Merge).
    pub pending_drop_paths: Vec<std::path::PathBuf>,
}

/// Upper bound on in-document search hits kept in memory and painted.
/// The engine returns every occurrence, which for a common word in a large
/// document is tens of thousands of entries feeding both the sidebar list and
/// the highlight overlay.
const MAX_SEARCH_RESULTS: usize = 5_000;

/// Page count and page size of a document, cached per `DocumentId`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DocGeometry {
    pub page_count: usize,
    pub page_width: f32,
    pub page_height: f32,
}

pub fn inspect_pdf_geometry(path: &std::path::Path) -> Option<(usize, f32, f32)> {
    let data = crate::pdf_engine::read_input_capped(&path.to_string_lossy()).ok()?;
    let doc = zpdf::PdfDocument::open(data).ok()?;
    let page_count = doc.page_count().max(1);
    let mut page_width = 595.0;
    let mut page_height = 842.0;

    if let Ok(first_page) = doc.page(0) {
        let eff_box = first_page.effective_box();
        let u = first_page.user_unit as f32;
        let w = (eff_box.width() as f32) * u;
        let h = (eff_box.height() as f32) * u;
        if w > 0.0 && h > 0.0 {
            page_width = w;
            page_height = h;
        }
    }

    Some((page_count, page_width, page_height))
}

fn page_size_name(width: f32, height: f32) -> String {
    let (w, h) = if width > height {
        (height, width)
    } else {
        (width, height)
    };
    let close = |a: f32, b: f32| (a - b).abs() <= 4.0;
    let name = if close(w, 595.0) && close(h, 842.0) {
        "A4"
    } else if close(w, 612.0) && close(h, 792.0) {
        "Letter"
    } else if close(w, 612.0) && close(h, 1008.0) {
        "Legal"
    } else if close(w, 842.0) && close(h, 1191.0) {
        "A3"
    } else if close(w, 420.0) && close(h, 595.0) {
        "A5"
    } else if close(w, 792.0) && close(h, 1224.0) {
        "Tabloid"
    } else {
        let w_int = width.max(0.0).round() as u32;
        let h_int = height.max(0.0).round() as u32;
        return format!("{w_int} × {h_int} pt");
    };

    let orientation = if width > height { " (Landscape)" } else { "" };
    format!("{name}{orientation}")
}

fn parent_file_dialog(
    dlg: rfd::AsyncFileDialog,
    wh: Option<gpui_kit::AnyWindowHandle>,
    cx: &mut gpui_kit::AsyncApp,
) -> rfd::AsyncFileDialog {
    let mut slot = Some(dlg);
    if let Some(wh) = wh {
        let _ = wh.update(cx, |_, window, _| {
            if let Some(d) = slot.take() {
                slot = Some(d.set_parent(window));
            }
        });
    }
    slot.unwrap_or_default()
}

fn parent_msg_dialog(
    dlg: rfd::AsyncMessageDialog,
    wh: Option<gpui_kit::AnyWindowHandle>,
    cx: &mut gpui_kit::AsyncApp,
) -> rfd::AsyncMessageDialog {
    let mut slot = Some(dlg);
    if let Some(wh) = wh {
        let _ = wh.update(cx, |_, window, _| {
            if let Some(d) = slot.take() {
                slot = Some(d.set_parent(window));
            }
        });
    }
    slot.unwrap_or_default()
}

impl PdfbullView {
    pub fn set_layout_mode(&mut self, mode: PageLayoutMode, cx: &mut Context<Self>) {
        self.ribbon.layout_mode = mode;
        self.viewport.layout_mode = mode;
        // A spread is twice as wide as a page, so a fit mode must re-fit.
        self.reader.last_fit_size = (0.0, 0.0);
        self.apply_zoom_mode(cx);
        self.render_needed_pages(cx);
        cx.notify();
    }

    pub fn new(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        let mut welcome = WelcomeState::new();
        welcome.load_recent_files();
        let focus_handle = _cx.focus_handle();
        let sidebar = SidebarState::new(_window, _cx);
        // Mirror the search editor's contents into `sidebar.search_query`.
        // `SidebarState` is plain data rather than an `Entity`, so the
        // subscription lives here on the view that owns it.
        let _search_sub = sidebar.search_input.as_ref().map(|input| {
            _cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.sidebar.on_search_input_changed(cx);
                    cx.notify();
                }
            })
        });

        let settings = crate::storage::load_settings();
        Self::apply_theme_and_scale(&settings.theme, settings.ui_font_size, Some(_window), _cx);

        let mut viewport = DocumentViewport::new();
        if settings.default_zoom >= 0.25 && settings.default_zoom <= 5.0 {
            viewport.zoom = settings.default_zoom;
        }

        let mut log_console = LogConsoleState::new();
        if settings.show_logs_on_start {
            log_console.is_open = true;
            log_console.sync_from_logging();
        }

        let mut ribbon = RibbonState::new_in(_window, _cx);
        if matches!(
            settings.default_filter,
            crate::pdf_engine::RenderFilter::Inverted
        ) {
            ribbon.midnight_mode = true;
        }

        // Auto-save periodic background timer: when auto_save is enabled in settings,
        // periodically flushes modifications of the active document to disk.
        _cx.spawn(async move |this, cx| {
            loop {
                // gpui's own timer: there is no Tokio runtime on the UI thread, and
                // Tokio's sleep panicked here a second after launch.
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.dialogs.settings.auto_save {
                        let active_idx = view.tabs.active_tab_index;
                        let needs_save = view
                            .tabs
                            .tabs
                            .get(active_idx)
                            .is_some_and(|t| t.is_modified && t.path.is_some());
                        if needs_save {
                            view.save_active_document(cx);
                        }
                    }
                });
            }
        })
        .detach();

        let reader = ReaderState::new_in(_window, _cx);
        let mut _reader_subs = Vec::new();
        if let Some(input) = reader.goto_input.as_ref() {
            _reader_subs.push(_cx.subscribe_in(
                input,
                _window,
                |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.commit_goto(window, cx);
                    }
                },
            ));
        }
        if let Some(input) = reader.palette_input.as_ref() {
            _reader_subs.push(_cx.subscribe_in(
                input,
                _window,
                |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.run_selected_palette_entry(window, cx),
                    InputEvent::Change => {
                        this.reader.palette_selected = 0;
                        cx.notify();
                    }
                    _ => {}
                },
            ));
        }
        if let Some(cp) = ribbon.color_picker.as_ref() {
            _reader_subs.push(_cx.subscribe_in(
                cp,
                _window,
                |this, _, ev: &gpui_kit::component::color_picker::ColorPickerEvent, _window, cx| {
                    if let gpui_kit::component::color_picker::ColorPickerEvent::Change(Some(
                        color,
                    )) = ev
                    {
                        let rgba: gpui_kit::Rgba = (*color).into();
                        this.ribbon.active_color = [rgba.r, rgba.g, rgba.b, rgba.a];
                        this.viewport.highlight_color = Some(*color);
                        cx.notify();
                    }
                },
            ));
        }
        _reader_subs.push(_cx.observe_window_bounds(_window, |this, _, cx| {
            if this.reader.zoom_mode != ZoomMode::Manual && !this.tabs.tabs.is_empty() {
                this.refit_if_needed(cx);
            }
        }));
        _reader_subs.push(_cx.observe_window_appearance(_window, |this, window, cx| {
            if this.dialogs.settings.theme == crate::models::AppTheme::System {
                gpui_kit::component::Theme::sync_system_appearance(Some(window), cx);
                cx.notify();
            }
        }));
        // Closing the window or quitting must not lose the page each open
        // file was on.
        _reader_subs.push(_cx.on_app_quit(|this, _| {
            this.save_reading_state();
            async {}
        }));
        _reader_subs.push(_cx.on_release(|this, _| this.save_reading_state()));

        let dialogs = DialogsState::new_in(_window, _cx);
        if let Some(cache_input) = dialogs.cache_memory_input.as_ref() {
            _reader_subs.push(_cx.subscribe_in(
                cache_input,
                _window,
                |this, input, ev: &gpui_kit::component::input::NumberInputEvent, window, cx| {
                    let gpui_kit::component::input::NumberInputEvent::Step(step) = ev;
                    let cur = this.dialogs.settings.max_cache_memory;
                    let next = match step {
                        gpui_kit::component::input::StepAction::Increment => (cur + 64).min(4096),
                        gpui_kit::component::input::StepAction::Decrement => {
                            cur.saturating_sub(64).max(64)
                        }
                    };
                    this.dialogs.settings.max_cache_memory = next;
                    crate::storage::save_settings(&this.dialogs.settings);
                    input.update(cx, |s, cx| s.set_value(next.to_string(), window, cx));
                    cx.notify();
                },
            ));
        }
        let parent_entity = _cx.entity().clone();
        let parent_weak = parent_entity.downgrade();
        let ribbon_strip_view = _cx.new(|cx| {
            cx.observe(&parent_entity, |_, _, cx| cx.notify()).detach();
            RibbonStripView {
                parent: parent_weak.clone(),
            }
        });
        let sidebar_view = _cx.new(|cx| {
            cx.observe(&parent_entity, |_, _, cx| cx.notify()).detach();
            SidebarView {
                parent: parent_weak.clone(),
            }
        });
        let canvas_view = _cx.new(|cx| {
            cx.observe(&parent_entity, |_, _, cx| cx.notify()).detach();
            CanvasView {
                parent: parent_weak.clone(),
            }
        });
        let log_console_view = _cx.new(|_| LogConsoleView::new(log_console, parent_weak));
        if let Some(pw_input) = dialogs.password_input_state.as_ref() {
            _reader_subs.push(_cx.subscribe_in(
                pw_input,
                _window,
                |this, input, ev: &InputEvent, _window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. })
                        && matches!(this.dialogs.active, Some(ActiveDialog::Password))
                    {
                        let pw = input.read(cx).value().to_string();
                        this.apply_password(&pw, cx);
                    }
                },
            ));
        }

        let find_input = _cx.new(|cx| {
            gpui_kit::component::input::InputState::new(_window, cx)
                .placeholder("Find in document…")
        });
        let _find_sub = Some(_cx.subscribe_in(
            &find_input,
            _window,
            |this, input, ev: &InputEvent, _window, cx| match ev {
                InputEvent::Change => {
                    let q = input.read(cx).value().to_string();
                    this.find_match_index = 0;
                    if q.trim().is_empty() {
                        this.sidebar.search_query.clear();
                        this.sidebar.search_results.clear();
                        this.viewport.search_highlights.clear();
                        this.active_search_seq += 1;
                        cx.notify();
                    } else {
                        this.execute_search(&q, cx);
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.step_find_match(1, cx);
                }
                _ => {}
            },
        ));

        // Focus the root view at startup so Ctrl+O, Ctrl+K, etc. work on the Welcome screen.
        _window.focus(&focus_handle, _cx);

        let mut this = Self {
            engine: crate::engine::spawn_engine_thread(64, settings.max_cache_memory as u64),
            active_doc_id: None,
            rendering_pages: std::collections::HashSet::new(),
            ribbon,
            tabs: TabsState::new(),
            sidebar,
            viewport,
            dialogs,
            doc_metadata: std::collections::HashMap::new(),
            welcome,
            focus_handle,
            status_message: None,
            pending_password_path: None,
            pending_password_doc_id: None,
            doc_geometry: std::collections::HashMap::new(),
            annotations_by_doc: std::collections::HashMap::new(),
            active_search_seq: 0,
            reader,
            tab_sources: std::collections::HashMap::new(),
            file_positions: crate::storage::load_file_positions(),
            opened_docs: std::collections::HashSet::new(),
            positioned_docs: std::collections::HashSet::new(),
            window_handle: Some(_window.window_handle()),
            last_canvas_scroll_y: 0.0,
            last_thumb_scroll_y: 0.0,
            ribbon_strip_view,
            sidebar_view,
            canvas_view,
            log_console_view,
            _search_sub,
            _reader_subs,
            find_bar_open: false,
            find_input: Some(find_input),
            find_match_index: 0,
            _find_sub,
            split_tab_index: None,
            split_page: 0,
            quick_look_page: None,
            pending_drop_paths: Vec::new(),
        };
        this.spawn_recent_page_count_scan(_cx);
        this
    }

    /// Scan recent PDFs' page counts off the UI thread so cold startup and
    /// welcome-screen refreshes never block on slow disks or network shares.
    pub fn spawn_recent_page_count_scan(&mut self, cx: &mut Context<Self>) {
        let candidates = self.welcome.recent_scan_candidates();
        if candidates.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let results: Vec<(std::path::PathBuf, usize)> = cx
                .background_executor()
                .spawn(async move {
                    candidates
                        .into_iter()
                        .filter_map(|p| inspect_pdf_geometry(&p).map(|(pages, _, _)| (p, pages)))
                        .collect()
                })
                .await;
            if !results.is_empty() {
                let _ = this.update(cx, |view, cx| {
                    view.welcome.apply_page_counts(&results);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The user's own file behind a document: the comic or picture it was
    /// converted from, otherwise the PDF itself.
    fn doc_source_path(&self, doc_id: crate::models::DocumentId) -> Option<std::path::PathBuf> {
        self.tab_sources.get(&doc_id).cloned().or_else(|| {
            self.tabs
                .tabs
                .iter()
                .find(|t| t.doc_id == Some(doc_id))
                .and_then(|t| t.path.clone())
        })
    }

    /// Note the active document's page and zoom in memory (no disk write).
    fn remember_active_position(&mut self) {
        let Some(doc_id) = self.active_doc_id else {
            return;
        };
        if !self.positioned_docs.contains(&doc_id) || self.viewport.total_pages == 0 {
            return;
        }
        let Some(path) = self.doc_source_path(doc_id) else {
            return;
        };
        let fit = match self.reader.zoom_mode {
            ZoomMode::FitWidth => "width",
            ZoomMode::FitPage => "page",
            ZoomMode::Manual => "manual",
        };
        self.file_positions.insert(
            crate::storage::position_key(&path),
            crate::storage::FilePosition {
                page: self
                    .viewport
                    .current_page
                    .min(self.viewport.total_pages.saturating_sub(1)),
                zoom: self.viewport.zoom,
                fit: fit.into(),
                last_used: crate::storage::now_unix(),
            },
        );
    }

    /// Remember where the active file is and write every position (and the
    /// session) to disk.
    pub fn save_reading_state(&mut self) {
        self.remember_active_position();
        crate::storage::prune_file_positions(&mut self.file_positions);
        crate::storage::save_file_positions(&self.file_positions);
        self.persist_session_if_enabled();
    }

    /// Put the active document back on the page and zoom it was left at.
    /// Does nothing until the engine has opened it (the page count would be
    /// a placeholder before then); a file seen for the first time starts at
    /// page 1 with the default zoom.
    fn restore_active_position(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            return;
        };
        if !self.opened_docs.contains(&doc_id) {
            return;
        }
        self.positioned_docs.insert(doc_id);
        let saved = self
            .doc_source_path(doc_id)
            .and_then(|p| self.file_positions.get(&crate::storage::position_key(&p)))
            .cloned();
        let Some(pos) = saved else {
            self.go_to_page(0, false, cx);
            return;
        };
        match pos.fit.as_str() {
            "width" => self.reader.zoom_mode = ZoomMode::FitWidth,
            "page" => self.reader.zoom_mode = ZoomMode::FitPage,
            _ => {
                self.reader.zoom_mode = ZoomMode::Manual;
                if pos.zoom.is_finite() {
                    self.viewport.zoom = pos.zoom.clamp(0.25, 5.0);
                }
            }
        }
        self.reader.last_fitted_zoom = 0.0;
        self.reader.last_fit_size = (0.0, 0.0);
        self.apply_zoom_mode(cx);
        self.go_to_page(pos.page, false, cx);
        if pos.page > 0 {
            self.status_message = Some(format!("Back on page {}.", pos.page + 1));
        }
    }

    /// Persist current open tabs and active tab index to session.json when session restore is enabled.
    pub fn persist_session_if_enabled(&mut self) {
        if !self.dialogs.settings.restore_session {
            // Clear any stale session file when session restore is disabled.
            crate::storage::save_session(&crate::models::SessionData {
                open_tabs: Vec::new(),
                active_tab: 0,
            });
            return;
        }
        self.remember_active_position();
        let open_tabs: Vec<crate::models::SessionTabEntry> = self
            .tabs
            .tabs
            .iter()
            .filter_map(|t| {
                t.doc_id
                    .and_then(|id| self.tab_sources.get(&id))
                    .or(t.path.as_ref())
                    .map(|p| {
                        // Each tab's own position; this used to write the
                        // active tab's page and zoom into every entry.
                        let pos = self.file_positions.get(&crate::storage::position_key(p));
                        crate::models::SessionTabEntry::Detailed(crate::models::TabSession {
                            path: p.to_string_lossy().to_string(),
                            current_page: pos.map_or(0, |p| p.page),
                            zoom: pos.map_or(self.viewport.zoom, |p| p.zoom),
                            viewport_y: self.viewport.scroll_handle.offset().y.into(),
                            rotation: self.viewport.rotation as i32,
                            auto_crop: false,
                        })
                    })
            })
            .collect();
        crate::storage::save_session(&crate::models::SessionData {
            open_tabs,
            active_tab: self.tabs.active_tab_index,
        });
    }

    /// Record the active document's current annotations so a tab switch can put
    /// them back. Call *before* `reset_for_document` clears the viewport.
    fn stash_active_annotations(&mut self) {
        if let Some(doc_id) = self.active_doc_id {
            self.annotations_by_doc
                .insert(doc_id, self.viewport.annotations.clone());
        }
    }

    /// Restore a previously stashed annotation set for `doc_id`.
    ///
    /// Returns `false` when nothing is cached, which is the caller's signal to
    /// re-read the annotations from the file.
    fn restore_annotations_for(&mut self, doc_id: crate::models::DocumentId) -> bool {
        match self.annotations_by_doc.get(&doc_id).cloned() {
            Some(annotations) => {
                self.viewport.annotations = annotations;
                self.viewport.reindex_annotations();
                true
            }
            None => false,
        }
    }

    /// Ask the engine for a document's saved annotations and adopt the result.
    ///
    /// Used both on open and on tab re-activation, so a document that has no
    /// cached set is never left silently annotation-free.
    fn request_annotations(
        &mut self,
        doc_id: crate::models::DocumentId,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let engine_tx = self.engine.cmd_tx.clone();
        let path_str = path.to_string_lossy().to_string();
        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if engine_tx
                .send(crate::commands::PdfCommand::LoadAnnotations(
                    doc_id, path_str, tx,
                ))
                .await
                .is_err()
            {
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Loading annotations", cx);
                });
                return;
            }
            let Ok(Ok(loaded)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                // Guard on doc: a response for a document the user has since
                // switched away from must not land in the viewport.
                if view.active_doc_id != Some(doc_id) {
                    // Still cache it, keyed by its own document.
                    view.annotations_by_doc.insert(doc_id, loaded);
                    return;
                }
                // Only replace when the document has nothing yet. An
                // unconditional assignment threw away a highlight drawn while
                // this request was in flight.
                if !view.viewport.annotations.is_empty() {
                    return;
                }
                view.annotations_by_doc.insert(doc_id, loaded.clone());
                view.viewport.annotations = loaded;
                view.viewport.reindex_annotations();
                cx.notify();
            });
        })
        .detach();
    }

    /// Record a command that never reached the engine.
    ///
    /// `cmd_tx` is a bounded 128-slot channel, and a `send` on a full channel
    /// fails. Every affected site used `let _ = cmd_tx.send(..)` followed by
    /// `if let Ok(Ok(..)) = rx.await`, so a dropped send fell straight through
    /// with no status message, no log entry and no dialog — the user clicked
    /// Apply, the modal closed, and the document was silently unchanged. A
    /// failed send has to be as visible as a failed command.
    pub(super) fn theme_mode_for(
        theme: &crate::models::AppTheme,
    ) -> gpui_kit::component::ThemeMode {
        match theme {
            crate::models::AppTheme::Light | crate::models::AppTheme::Sepia => {
                gpui_kit::component::ThemeMode::Light
            }
            crate::models::AppTheme::Dark | crate::models::AppTheme::Charcoal => {
                gpui_kit::component::ThemeMode::Dark
            }
            crate::models::AppTheme::System => {
                if crate::platform::is_system_dark_mode() {
                    gpui_kit::component::ThemeMode::Dark
                } else {
                    gpui_kit::component::ThemeMode::Light
                }
            }
        }
    }

    /// Apply both the selected theme preset (`Light`, `Dark`, `Sepia`, `Charcoal`,
    /// `System`) and the `rem`-anchoring base `font_size` via `Theme::update`.
    pub(super) fn apply_theme_and_scale(
        theme: &crate::models::AppTheme,
        ui_font_size: f32,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let mode = Self::theme_mode_for(theme);
        if matches!(theme, crate::models::AppTheme::System) {
            gpui_kit::component::Theme::sync_system_appearance(window, cx);
        } else {
            gpui_kit::component::Theme::change(mode, window, cx);
        }
        let clamped_px = ui_font_size.clamp(12.0, 20.0);
        gpui_kit::component::Theme::update(cx, |t| {
            t.font_size = px(clamped_px);
            match theme {
                crate::models::AppTheme::Sepia => {
                    t.colors.background = hsla(38.0 / 360.0, 0.36, 0.94, 1.0);
                    t.colors.muted = hsla(36.0 / 360.0, 0.28, 0.89, 1.0);
                    t.colors.group_box = hsla(38.0 / 360.0, 0.32, 0.91, 1.0);
                    t.colors.foreground = hsla(28.0 / 360.0, 0.28, 0.16, 1.0);
                    t.colors.border = hsla(34.0 / 360.0, 0.20, 0.78, 1.0);
                }
                crate::models::AppTheme::Charcoal => {
                    t.colors.background = hsla(220.0 / 360.0, 0.10, 0.14, 1.0);
                    t.colors.muted = hsla(220.0 / 360.0, 0.10, 0.18, 1.0);
                    t.colors.group_box = hsla(220.0 / 360.0, 0.10, 0.16, 1.0);
                    t.colors.border = hsla(220.0 / 360.0, 0.10, 0.25, 1.0);
                }
                _ => {}
            }
        });
    }

    pub(super) fn log_is_open(&self, cx: &App) -> bool {
        self.log_console_view.read(cx).state.is_open
    }

    pub(super) fn log_height(&self, cx: &App) -> f32 {
        self.log_console_view.read(cx).state.height
    }

    pub(super) fn set_log_open(&self, open: bool, cx: &mut App) {
        self.log_console_view.update(cx, |v, cx| {
            v.state.is_open = open;
            if open {
                v.state.sync_from_logging();
            }
            cx.notify();
        });
    }

    pub(super) fn push_log(&self, msg: impl Into<String>, level: &'static str, cx: &mut App) {
        let msg = msg.into();
        self.log_console_view.update(cx, |v, cx| {
            v.state.log(msg, level);
            cx.notify();
        });
    }

    fn report_engine_unavailable(&mut self, command: &str, cx: &mut Context<Self>) {
        tracing::error!("Could not queue {command}: the engine channel is full or closed");
        self.push_log(
            format!("[ERROR] {command} could not reach the engine."),
            "error",
            cx,
        );
        self.status_message = Some(format!("{command} failed: the engine is unavailable."));
        cx.notify();
    }

    /// Report an engine error that came back from a completed command.
    fn report_engine_error(
        &mut self,
        command: &str,
        error: &dyn std::fmt::Display,
        cx: &mut Context<Self>,
    ) {
        tracing::error!("{command} failed: {error}");
        self.push_log(format!("[ERROR] {command} failed: {error}"), "error", cx);
        self.status_message = Some(format!("{command} failed: {error}"));
        cx.notify();
    }
}
