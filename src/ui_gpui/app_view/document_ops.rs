use super::*;

impl PdfbullView {
    pub fn open_pdf_path(
        &mut self,
        path_str: &str,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let path = std::path::PathBuf::from(path_str);
        // Reject anything that isn't a readable regular PDF. Previously this
        // only checked `exists()`, so dropping a PNG (or passing a directory
        // on the command line) created a tab that could never render and
        // reported nothing but a `tracing::error!` the user never sees.
        if !SidebarState::is_openable_pdf(&path) {
            self.status_message = Some(format!(
                "Skipped {}: not a PDF, comic book or picture.",
                path.display()
            ));
            tracing::warn!("Refusing to open unsupported path: {}", path.display());
            cx.notify();
            return;
        }
        if crate::comic::is_comic_or_image(&path) {
            self.open_comic_or_image(path, cx);
            return;
        }
        self.open_pdf_path_as(path_str, password, None, cx);
    }

    /// Open a comic book (`.cbz`) or a picture. The file is converted to an
    /// image-only PDF on a background thread (once; the copy is cached), and
    /// that copy is opened under the original file's name.
    pub fn open_comic_or_image(&mut self, source: std::path::PathBuf, cx: &mut Context<Self>) {
        if let Some(idx) = self.tabs.tabs.iter().position(|t| {
            t.doc_id
                .and_then(|id| self.tab_sources.get(&id))
                .is_some_and(|p| {
                    crate::models::paths_equal(&p.to_string_lossy(), &source.to_string_lossy())
                })
        }) {
            self.tabs.active_tab_index = idx;
            self.sync_viewport_to_active_tab(cx);
            cx.notify();
            return;
        }
        let name = source
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.status_message = Some(format!("Opening {name}…"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let src = source.clone();
            let result = cx
                .background_spawn(async move { crate::comic::ensure_converted(&src) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(pdf_path) => {
                        view.open_pdf_path_as(
                            &pdf_path.to_string_lossy(),
                            None,
                            Some(source.clone()),
                            cx,
                        );
                        view.status_message = Some(format!("Opened {name}."));
                    }
                    Err(e) => {
                        tracing::error!("Failed to open {}: {e}", source.display());
                        view.status_message = Some(format!("Could not open {name}: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Open the PDF at `path_str`. `source` is the comic or picture it was
    /// converted from, if any; the tab and recent-files list then show that.
    pub fn open_pdf_path_as(
        &mut self,
        path_str: &str,
        password: Option<String>,
        source: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let path = std::path::PathBuf::from(path_str);
        if path.is_file() {
            cx.add_recent_document(&path);
        }

        // If document is already open in a tab, reload it from disk instead of
        // silently switching to a stale in-memory copy.
        if let Some(existing_idx) = self.tabs.tabs.iter().position(|t| {
            t.path
                .as_ref()
                .map(|p| crate::models::paths_equal(&p.to_string_lossy(), path_str))
                .unwrap_or(false)
        }) {
            self.tabs.active_tab_index = existing_idx;
            self.sync_viewport_to_active_tab(cx);
            if password.is_none() {
                self.refresh_active_document(cx);
            }
            return;
        }

        let title = source
            .as_deref()
            .unwrap_or(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Document.pdf")
            .to_string();

        // Start with default layout bounds without blocking the UI thread on full-file
        // parsing; the background engine worker updates with exact dimensions upon Open.
        let (page_count, page_width, page_height) = (1, 595.0, 842.0);

        if self.dialogs.settings.remember_last_file {
            crate::storage::add_recent_file(source.as_deref().unwrap_or(&path));
            self.welcome.refresh_recent_files();
        }

        let doc_id = crate::models::next_doc_id();
        // Keep the outgoing document's annotations before `active_doc_id` is
        // repointed and `reset_for_document` below wipes the viewport.
        // `sync_viewport_to_active_tab` does this on every tab switch; the open
        // path did not, so opening a file while another document had unsaved
        // annotations discarded them.
        self.remember_active_position();
        self.stash_active_annotations();
        self.active_doc_id = Some(doc_id);
        self.doc_geometry.insert(
            doc_id,
            DocGeometry {
                page_count,
                page_width,
                page_height,
            },
        );

        let new_id = self.tabs.tabs.len();
        self.tabs.push(DocumentTab {
            id: 0,
            doc_id: Some(doc_id),
            title,
            path: Some(path.clone()),
            is_modified: false,
            page_rotations: std::collections::HashMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        });
        if let Some(source) = source {
            self.tab_sources.insert(doc_id, source);
        }
        self.tabs.active_tab_index = new_id;
        // `reset_for_document` drops every scrap of the *previous* document:
        // rendered pages, the zoom map, the text layer, search hits, cached
        // page origins, annotations, and the scroll offset. Previously only the
        // first three were cleared, so opening B after A showed A's highlights
        // and A's text — and Ctrl+S then wrote A's annotations into B's file.
        self.drop_all_rendered_pages(cx);
        self.viewport.reset_for_document();
        self.viewport.page_width = page_width;
        self.viewport.page_height = page_height;
        self.viewport.total_pages = page_count;
        self.viewport.current_page = 0;
        self.drop_all_thumbnails(cx);
        self.sidebar.clear_bookmarks(cx);
        self.sidebar.attachments.clear();
        self.sidebar.layers.clear();
        // The links panel is per-document too. The tab-switch path already
        // cleared it; leaving it out here kept the previous document's link
        // rows (and their hover state) visible after opening a new file.
        self.sidebar.links.clear();
        self.sidebar.reset_search(cx);
        self.rendering_pages.clear();
        self.dialogs.signatures.clear();

        let engine_tx = self.engine.cmd_tx.clone();
        let path_str_cloned = path.to_string_lossy().to_string();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = engine_tx
                .send(crate::commands::PdfCommand::Open(
                    path_str_cloned.clone(),
                    password.clone().map(zeroize::Zeroizing::new),
                    doc_id,
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send Open command: {e}");
                let _ = this.update(cx, |view, cx| {
                    if view.active_doc_id == Some(doc_id) {
                        view.status_message =
                            Some("Engine is unavailable — cannot open the document.".into());
                        cx.notify();
                    }
                });
                return;
            }
            match rx.await {
                Ok(Ok(open_res)) => {
                    crate::startup_report::mark("document opened");
                    let _ = this.update(cx, |view, cx| {
                        // The engine's numbers are authoritative and refine the
                        // initial geometry estimate, so record them in the per-document
                        // cache — otherwise switching away and back would restore
                        // the rougher estimate instead.
                        let page_height = open_res
                            .page_heights
                            .first()
                            .copied()
                            .filter(|h| *h > 0.0)
                            .unwrap_or(view.viewport.page_height);
                        let page_width = if open_res.max_width > 0.0 {
                            open_res.max_width
                        } else {
                            view.viewport.page_width
                        };
                        view.doc_geometry.insert(
                            doc_id,
                            DocGeometry {
                                page_count: open_res.page_count,
                                page_width,
                                page_height,
                            },
                        );
                        view.opened_docs.insert(doc_id);
                        if view.active_doc_id == Some(doc_id) {
                            view.viewport.total_pages = open_res.page_count;
                            if open_res.max_width > 0.0 {
                                view.viewport.page_width = open_res.max_width;
                            }
                            if let Some(&first_h) = open_res.page_heights.first()
                                && first_h > 0.0
                            {
                                view.viewport.page_height = first_h;
                            }
                            // `/Rotate` per page. Overlays (annotations, search hits,
                            // the text layer) are stored in unrotated space and
                            // painted onto a bitmap that already has the rotation
                            // baked in, so this is what makes the two line up on a
                            // rotated document. Pages with no `/Rotate` are omitted,
                            // so the "does any page turn?" check stays cheap.
                            let rotations: std::collections::HashMap<usize, i32> = open_res
                                .page_rotations
                                .iter()
                                .enumerate()
                                .filter(|(_, r)| **r != 0)
                                .map(|(i, r)| (i, *r))
                                .collect();
                            view.viewport.page_rotations = rotations.clone();
                            // Per-page sizes: a mixed-size document must not be
                            // laid out as if every page matched `max_width`.
                            let page_infos: Vec<crate::models::PageInfo> = (0..open_res.page_count)
                                .map(|i| crate::models::PageInfo {
                                    width: open_res
                                        .page_widths
                                        .get(i)
                                        .copied()
                                        .filter(|w| *w > 0.0)
                                        .unwrap_or(open_res.max_width),
                                    height: open_res
                                        .page_heights
                                        .get(i)
                                        .copied()
                                        .filter(|h| *h > 0.0)
                                        .unwrap_or(page_height),
                                    rotation: open_res.page_rotations.get(i).copied().unwrap_or(0),
                                })
                                .collect();
                            view.viewport.set_page_sizes(&page_infos);
                            if let Some(tab) =
                                view.tabs.tabs.iter_mut().find(|t| t.doc_id == Some(doc_id))
                            {
                                tab.page_rotations = rotations;
                            }
                            view.dialogs.signatures = open_res.signatures;
                            view.rendering_pages.clear();
                            view.render_needed_pages(cx);
                            // Command-line `-page N` / `-presentation`; otherwise
                            // the page and zoom this file was last read at.
                            if let Some(page) = view.reader.start_page.take() {
                                view.positioned_docs.insert(doc_id);
                                view.go_to_page(page, false, cx);
                            } else {
                                view.restore_active_position(cx);
                            }
                            if view.reader.start_mode.is_some() {
                                view.reader.start_ready = true;
                            }
                            // A fit mode must re-fit to the new page size.
                            view.reader.last_fit_size = (0.0, 0.0);
                            view.apply_zoom_mode(cx);
                            view.persist_session_if_enabled();
                            cx.notify();
                        }
                    });

                    // Load document metadata (outline bookmarks, attachments, layers)
                    let (meta_tx, meta_rx) = tokio::sync::oneshot::channel();
                    if let Ok(()) = engine_tx
                        .send(crate::commands::PdfCommand::LoadDocumentMeta(
                            doc_id, meta_tx,
                        ))
                        .await
                        && let Ok(Ok(meta)) = meta_rx.await
                    {
                        let _ = this.update(cx, |view, cx| {
                            // Guard: without this, a response for a document the
                            // user has since switched away from overwrites the
                            // sidebar of whatever is on screen now.
                            if view.active_doc_id != Some(doc_id) {
                                return;
                            }
                            view.sidebar.set_bookmarks(meta.outline, cx);
                            view.sidebar.attachments = meta.attachments;
                            view.sidebar.layers = meta.layers;
                            view.dialogs.signatures = meta.signatures;
                            view.doc_metadata.insert(doc_id, meta.metadata);
                            cx.notify();
                        });
                    }

                    // Resolve link annotations through zpdf's destination
                    // parser so the sidebar can honour a declared view (`XYZ`
                    // left/top/zoom) rather than only jumping to a page top.
                    let (link_tx, link_rx) = tokio::sync::oneshot::channel();
                    if let Ok(()) = engine_tx
                        .send(crate::commands::PdfCommand::GetLinkDestinations(
                            doc_id, link_tx,
                        ))
                        .await
                        && let Ok(Ok(links)) = link_rx.await
                    {
                        let _ = this.update(cx, |view, cx| {
                            // Same guard as above: a late response for a
                            // document the user has switched away from must not
                            // overwrite what is on screen now.
                            if view.active_doc_id != Some(doc_id) {
                                return;
                            }
                            view.sidebar.links = links;
                            cx.notify();
                        });
                    }

                    // Load previously saved annotations. This used to be inline
                    // here and nowhere else, which is why a *tab switch* never
                    // restored them; `request_annotations` is shared with the
                    // tab-activation path.
                    let ann_path = std::path::PathBuf::from(&path_str_cloned);
                    let _ = this.update(cx, |view, cx| {
                        view.request_annotations(doc_id, ann_path.clone(), cx);
                    });
                }
                Ok(Err(e)) => {
                    tracing::error!("Failed to open PDF in engine worker: {e:?}");
                    if crate::startup_report::requested() {
                        crate::startup_report::mark("document failed to open");
                        crate::startup_report::emit();
                        cx.update(|cx| cx.quit());
                    }
                    let _ = this.update(cx, |view, cx| {
                        if view.active_doc_id == Some(doc_id) {
                            if matches!(e, crate::models::PdfError::PasswordRequired) {
                                // Prompt for a password instead of leaving a
                                // dead tab.
                                view.pending_password_path = Some(path_str_cloned.clone());
                                view.pending_password_doc_id = Some(doc_id);
                                view.dialogs.password_input.clear();
                                view.dialogs.active = Some(ActiveDialog::Password);
                                view.status_message =
                                    Some("This document is encrypted. Enter its password.".into());
                            } else {
                                view.status_message = Some(format!("Failed to open PDF: {e}"));
                            }
                            cx.notify();
                        }
                    });
                }
                Err(e) => {
                    tracing::error!("Open response channel dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        if view.active_doc_id == Some(doc_id) {
                            view.status_message =
                                Some("The engine stopped responding while opening.".into());
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_open_file(&self, cx: &mut Context<Self>) {
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let mut all_exts = vec!["pdf"];
            all_exts.extend_from_slice(crate::comic::COMIC_EXTENSIONS);
            all_exts.extend_from_slice(crate::comic::IMAGE_EXTENSIONS);
            let files = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("All supported (PDF, comics, pictures)", &all_exts)
                    .add_filter("PDF Documents (*.pdf)", &["pdf"])
                    .add_filter("Comic books (*.cbz)", crate::comic::COMIC_EXTENSIONS)
                    .add_filter("Pictures", crate::comic::IMAGE_EXTENSIONS),
                wh,
                cx,
            )
            .pick_files()
            .await;

            if let Some(files) = files {
                let paths: Vec<std::path::PathBuf> =
                    files.into_iter().map(|f| f.path().to_path_buf()).collect();

                let _ = this.update(cx, |view, cx| {
                    let mut opened = false;
                    for path in paths {
                        view.open_pdf_path(&path.to_string_lossy(), None, cx);
                        opened = true;
                    }
                    if opened {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn prompt_create_blank_document(&mut self, cx: &mut Context<Self>) {
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF Documents (*.pdf)", &["pdf"])
                    .set_file_name("Untitled.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(file_handle) = save_file else {
                return;
            };
            let path = file_handle.path().to_path_buf();
            let path_str = path.to_string_lossy().to_string();
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::CreateBlankDocument(
                    path_str.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send CreateBlankDocument command: {e}");
                return;
            }
            match rx.await {
                Ok(Ok(created_path)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&created_path, None, cx);
                        view.status_message = Some("Created and opened new blank PDF.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    tracing::error!("CreateBlankDocument failed: {e:?}");
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some(format!("Failed to create document: {e:?}"));
                        cx.notify();
                    });
                }
                Err(e) => {
                    tracing::error!("CreateBlankDocument channel dropped: {e}");
                }
            }
        })
        .detach();
    }

    /// Re-read the active document from disk after an external write (rotate,
    /// watermark, compress, ...) and refresh geometry, annotations and renders.
    pub fn refresh_active_document(&mut self, cx: &mut Context<Self>) {
        let active_idx = self.tabs.active_tab_index;
        let Some(tab) = self.tabs.tabs.get(active_idx) else {
            return;
        };
        let Some(doc_id) = tab.doc_id else {
            return;
        };
        let path = tab.path.clone();
        let engine_tx = self.engine.cmd_tx.clone();
        cx.spawn(async move |this, cx| {
            // Bump the shared generation so workers reopen from disk.
            let _ = engine_tx
                .send(crate::commands::PdfCommand::Reload(doc_id))
                .await;

            let (tx, rx) = tokio::sync::oneshot::channel();
            if engine_tx
                .send(crate::commands::PdfCommand::GetPageGeometry(doc_id, tx))
                .await
                .is_err()
            {
                return;
            }
            let Ok(Ok(pages)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                if view.active_doc_id != Some(doc_id) {
                    return;
                }
                view.viewport.set_page_sizes(&pages);
                view.viewport.total_pages = pages.len().max(1);
                // Rebuild per-page /Rotate map from the authoritative geometry.
                let rotations: std::collections::HashMap<usize, i32> = pages
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.rotation != 0)
                    .map(|(i, p)| (i, p.rotation))
                    .collect();
                view.viewport.page_rotations = rotations.clone();
                if let Some(t) = view.tabs.tabs.iter_mut().find(|t| t.doc_id == Some(doc_id)) {
                    t.page_rotations = rotations;
                }
                view.viewport.annotations.clear();
                view.viewport.reindex_annotations();
                view.annotations_by_doc.remove(&doc_id);
                view.drop_all_rendered_pages(cx);
                view.viewport.invalidate_rendered_pages();
                view.rendering_pages.clear();
                view.render_needed_pages(cx);
                if let Some(path) = path {
                    view.request_annotations(doc_id, path, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn save_active_document(&mut self, cx: &mut Context<Self>) {
        let active_idx = self.tabs.active_tab_index;
        let Some(tab) = self.tabs.tabs.get(active_idx) else {
            return;
        };
        let Some(doc_id) = tab.doc_id else {
            return;
        };
        let Some(_path) = tab.path.clone() else {
            self.save_as_active_document(cx);
            return;
        };

        // A redaction mark is a promise that the content underneath is gone.
        // `SaveAnnotations` only writes an overlay, so saving here would keep
        // the covered text extractable and copyable — exactly what a redaction
        // must not do. Refuse and point at the destructive action instead.
        let pending_redactions = self
            .viewport
            .annotations
            .iter()
            .filter(|a| matches!(a.style, crate::models::AnnotationStyle::Redact { .. }))
            .count();
        if pending_redactions > 0 {
            self.status_message = Some(format!(
                "Not saved: {pending_redactions} redaction mark(s) are not applied. Use Security → Apply Redactions first."
            ));
            cx.notify();
            return;
        }

        let annotations = self.viewport.annotations.clone();
        let annotations_before_save = annotations.clone();
        let cmd_tx = self.engine.cmd_tx.clone();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::SaveAnnotations(
                    doc_id,
                    annotations,
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send SaveAnnotations command: {e}");
            }
            let outcome = match rx.await {
                Ok(res) => Some(res),
                Err(e) => {
                    tracing::error!("Save response dropped: {e}");
                    None
                }
            };
            let _ = this.update(cx, |view, cx| {
                // Match on `doc_id`, not the index captured before the await:
                // if a tab before it was closed meanwhile, that index now
                // addresses a different document and would clear the wrong
                // tab's unsaved-changes marker.
                let saved_path = match outcome {
                    Some(Ok(path)) => Some(path),
                    Some(Err(e)) => {
                        view.status_message = Some(format!("Save error: {e}"));
                        cx.notify();
                        return;
                    }
                    None => {
                        view.status_message = Some("Save failed: engine unavailable.".into());
                        cx.notify();
                        return;
                    }
                };
                let current_annotations = if view.active_doc_id == Some(doc_id) {
                    view.viewport.annotations.as_slice()
                } else {
                    view.annotations_by_doc
                        .get(&doc_id)
                        .map_or(&[][..], Vec::as_slice)
                };
                let edited_during_save = current_annotations != annotations_before_save.as_slice();
                if !edited_during_save {
                    for t in view.tabs.tabs.iter_mut() {
                        if t.doc_id == Some(doc_id) {
                            t.is_modified = false;
                            break;
                        }
                    }
                }
                // Report where it actually landed — the engine may have chosen a
                // sidecar path if the document's own path was unresolvable.
                let name = std::path::Path::new(saved_path.as_deref().unwrap_or_default())
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_default();
                view.status_message = Some(format!("Saved as {name}."));
                cx.notify();
            });
        })
        .detach();
    }

    /// Burn every `Redact` annotation into the file on disk.
    ///
    /// This is the only path that actually removes content: the other annotation
    /// styles are overlays, but a redaction has to rewrite the page stream so
    /// the covered text is no longer extractable. The file is rewritten in
    /// place, so the confirmation dialog is deliberately explicit.
    pub fn apply_redactions(&mut self, cx: &mut Context<Self>) {
        let active_idx = self.tabs.active_tab_index;
        let Some(tab) = self.tabs.tabs.get(active_idx) else {
            return;
        };
        let Some(doc_id) = tab.doc_id else {
            return;
        };
        let redactions: Vec<crate::models::Annotation> = self
            .viewport
            .annotations
            .iter()
            .filter(|a| matches!(a.style, crate::models::AnnotationStyle::Redact { .. }))
            .cloned()
            .collect();
        if redactions.is_empty() {
            self.status_message =
                Some("No redaction marks to apply — draw a redaction box first.".into());
            cx.notify();
            return;
        }

        let cmd_tx = self.engine.cmd_tx.clone();
        let count = redactions.len();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let answer = parent_msg_dialog(
                rfd::AsyncMessageDialog::new()
                    .set_level(rfd::MessageLevel::Warning)
                    .set_title("Apply Redactions")
                    .set_description(format!(
                        "Permanently remove the content under {count} redaction mark(s) in this file?\n\nThis rewrites the PDF and cannot be undone."
                    ))
                    .set_buttons(rfd::MessageButtons::OkCancel),
                wh,
                cx,
            )
            .show()
            .await;
            if !matches!(
                answer,
                rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes
            ) {
                return;
            }

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::ApplyRedactions(
                    doc_id, redactions, tx,
                ))
                .await
            {
                tracing::error!("Failed to send ApplyRedactions command: {e}");
                return;
            }
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                match outcome {
                    Ok(Ok(_path)) => {
                        // The engine rewrote the file and invalidated its
                        // in-memory copy, so the burned marks are no longer
                        // annotations and every cached render is stale.
                        if view.active_doc_id == Some(doc_id) {
                            view.viewport.annotations.retain(|a| {
                                !matches!(a.style, crate::models::AnnotationStyle::Redact { .. })
                            });
                            view.viewport.reindex_annotations();
                            view.annotations_by_doc
                                .insert(doc_id, view.viewport.annotations.clone());
                            view.drop_all_rendered_pages(cx);
                            view.viewport.invalidate_rendered_pages();
                            view.rendering_pages.clear();
                        } else if let Some(cached) = view.annotations_by_doc.get_mut(&doc_id) {
                            cached.retain(|a| {
                                !matches!(a.style, crate::models::AnnotationStyle::Redact { .. })
                            });
                        }
                        if let Some(t) =
                            view.tabs.tabs.iter_mut().find(|t| t.doc_id == Some(doc_id))
                        {
                            let is_redact = |act: &crate::models::UndoableAction| match act {
                                crate::models::UndoableAction::AddAnnotation(a)
                                | crate::models::UndoableAction::DeleteAnnotation(_, a) => {
                                    matches!(a.style, crate::models::AnnotationStyle::Redact { .. })
                                }
                            };
                            t.undo_stack.retain(|act| !is_redact(act));
                            t.redo_stack.retain(|act| !is_redact(act));
                            t.is_modified = false;
                        }
                        view.status_message = Some("Redactions applied permanently.".into());
                        if view.active_doc_id == Some(doc_id) {
                            view.render_needed_pages(cx);
                        }
                    }
                    Ok(Err(e)) => {
                        view.status_message = Some(format!("Redaction failed: {e}"));
                    }
                    Err(e) => {
                        tracing::error!("Redaction response dropped: {e}");
                        view.status_message =
                            Some("Redaction failed: engine unavailable.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn save_as_active_document(&mut self, cx: &mut Context<Self>) {
        let active_idx = self.tabs.active_tab_index;
        let Some(tab) = self.tabs.tabs.get(active_idx) else {
            return;
        };
        let Some(doc_id) = tab.doc_id else {
            return;
        };
        let default_name = tab.title.clone();
        let annotations = self.viewport.annotations.clone();
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .set_file_name(&default_name)
                    .add_filter("PDF files (*.pdf)", &["pdf"]),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(file) = file else {
                return;
            };
            let out_path = file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::ExportPdf(
                    doc_id,
                    out_path.clone(),
                    annotations,
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send ExportPdf command: {e}");
            }
            let outcome = match rx.await {
                Ok(res) => Some(res),
                Err(e) => {
                    tracing::error!("Export response dropped: {e}");
                    None
                }
            };
            let _ = this.update(cx, |view, cx| {
                match outcome {
                    Some(Ok(_)) => {
                        // Repoint the tab by `doc_id`: the captured index may no
                        // longer refer to this document after an await.
                        if let Some(t) =
                            view.tabs.tabs.iter_mut().find(|t| t.doc_id == Some(doc_id))
                        {
                            t.path = Some(std::path::PathBuf::from(&out_path));
                            t.title = std::path::Path::new(&out_path)
                                .file_name()
                                .map(|f| f.to_string_lossy().to_string())
                                .unwrap_or_else(|| "document.pdf".into());
                            t.is_modified = false;
                        }
                        view.status_message = Some("Exported PDF.".into());
                    }
                    Some(Err(e)) => {
                        view.status_message = Some(format!("Export error: {e}"));
                    }
                    None => {
                        view.status_message = Some("Export failed: engine unavailable.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn print_active_document(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            return;
        };
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        self.status_message = Some("Sending to printer spooler…".into());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            // The "Sending to printer spooler..." message is written before the
            // send. A dropped send used to leave it on screen forever, because
            // the send error was discarded and the closed receiver then fell
            // into an empty `Err(_)` arm.
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::PrintPdf(path_str, None, tx))
                .await
            {
                tracing::error!("Failed to send PrintPdf command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Printing", cx);
                });
                return;
            }
            match rx.await {
                Ok(Ok(())) => {
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some("Sent to the printer.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Printing", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("Print response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Printing", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn apply_watermark(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            return;
        };
        let text_str = text.to_string();
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("watermarked.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::AddWatermark(
                    path_str,
                    text_str,
                    out_path.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send AddWatermark command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Adding the watermark", cx);
                });
                return;
            }

            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&out_path, None, cx);
                        view.status_message = Some("Watermark applied.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Adding the watermark", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("AddWatermark response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Adding the watermark", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn apply_header_footer(&mut self, header: &str, footer: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            return;
        };
        let (h_str, f_str) = (header.to_string(), footer.to_string());
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("header_footer.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::AddHeaderFooter(
                    path_str,
                    h_str,
                    f_str,
                    out_path.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send AddHeaderFooter command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Adding the header and footer", cx);
                });
                return;
            }

            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&out_path, None, cx);
                        view.status_message = Some("Header and footer applied.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Adding the header and footer", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("AddHeaderFooter response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Adding the header and footer", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_decrypt_document(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            self.status_message = Some("Save or open a file on disk before decrypting.".into());
            cx.notify();
            return;
        };
        let path_str = path.to_string_lossy().to_string();
        let default_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| format!("{s}_decrypted.pdf"))
            .unwrap_or_else(|| "decrypted.pdf".to_string());
        let parent_dir = path.parent().map(|p| p.to_path_buf());
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        self.status_message = Some("Choose destination for decrypted PDF…".into());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let mut dialog = rfd::AsyncFileDialog::new()
                .add_filter("PDF Document", &["pdf"])
                .set_file_name(&default_name);
            if let Some(dir) = parent_dir {
                dialog = dialog.set_directory(dir);
            }
            let Some(handle) = parent_file_dialog(dialog, wh, cx).save_file().await else {
                return;
            };
            let out_path = handle.path().to_string_lossy().to_string();
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::DecryptPdf(
                    path_str,
                    out_path.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send DecryptPdf command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Decrypting the PDF", cx);
                });
                return;
            }
            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&out_path, None, cx);
                        view.status_message = Some("Saved decrypted copy.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Decrypting the PDF", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("DecryptPdf response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Decrypting the PDF", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn apply_security(&mut self, algo: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            return;
        };
        let algo_str = algo.to_string();
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        let user_pw = self
            .dialogs
            .user_password_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "user".to_string());
        let owner_pw = self
            .dialogs
            .owner_password_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "owner".to_string());

        let permissions = self.dialogs.security_permissions;
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let dlg = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("encrypted.pdf"),
                wh,
                cx,
            );
            let save_file = dlg.save_file().await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::EncryptPdfWithPermissions {
                    input_path: path_str,
                    output_path: out_path.clone(),
                    user_pass: zeroize::Zeroizing::new(user_pw),
                    owner_pass: zeroize::Zeroizing::new(owner_pw),
                    algorithm: algo_str,
                    permissions,
                    tx,
                })
                .await
            {
                tracing::error!("Failed to send EncryptPdf command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Encrypting", cx);
                });
                return;
            }

            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&out_path, None, cx);
                        view.status_message = Some("Document encrypted.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Encrypting", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("EncryptPdf response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Encrypting", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn copy_current_page_image(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a PDF first.".into());
            return;
        };
        let page = self.viewport.current_page;
        let opts = crate::pdf_engine::RenderOptions {
            scale: 2.0,
            rotation: self.viewport.rotation as i32,
            filter: crate::pdf_engine::RenderFilter::None,
            auto_crop: false,
            quality: self.dialogs.settings.render_quality,
        };
        let cmd_tx = self.engine.cmd_tx.clone();
        self.status_message = Some(format!("Rendering page {} for clipboard…", page + 1));
        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if cmd_tx
                .send(crate::commands::PdfCommand::Render(doc_id, page, opts, tx))
                .await
                .is_err()
            {
                let _ = this.update(cx, |v, cx| {
                    v.report_engine_unavailable("Copy page image", cx)
                });
                return;
            }
            match rx.await {
                Ok(Ok(res)) => {
                    let ok = arboard::Clipboard::new()
                        .and_then(|mut cb| {
                            cb.set_image(arboard::ImageData {
                                width: res.width as usize,
                                height: res.height as usize,
                                bytes: std::borrow::Cow::Borrowed(&res.data),
                            })
                        })
                        .is_ok();
                    let _ = this.update(cx, |v, cx| {
                        v.status_message = Some(if ok {
                            format!("Copied page {} image to clipboard.", page + 1)
                        } else {
                            "Failed to write image to clipboard.".into()
                        });
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |v, cx| {
                        v.report_engine_error("Copying page image", &e, cx);
                    });
                }
                Err(_) => {
                    let _ = this.update(cx, |v, cx| {
                        v.report_engine_unavailable("Copy page image", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn export_current_page_png_zopfli(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a PDF first.".into());
            return;
        };
        let page = self.viewport.current_page;
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let dlg = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PNG image (*.png)", &["png"])
                    .set_file_name(format!("page_{}.png", page + 1)),
                wh,
                cx,
            );
            let Some(save_file) = dlg.save_file().await else {
                return;
            };
            let out_path = save_file.path().to_path_buf();
            let (tx, rx) = tokio::sync::oneshot::channel();
            if cmd_tx
                .send(crate::commands::PdfCommand::ExportImageWithOptions {
                    doc_id,
                    page_num: page,
                    scale: 2.0,
                    use_zopfli: true,
                    tx,
                })
                .await
                .is_err()
            {
                let _ = this.update(cx, |v, cx| v.report_engine_unavailable("Export PNG", cx));
                return;
            }
            match rx.await {
                Ok(Ok(bytes)) => {
                    let write_res = std::fs::write(&out_path, &bytes);
                    let _ = this.update(cx, |v, cx| {
                        match write_res {
                            Ok(()) => {
                                v.status_message = Some(format!(
                                    "Saved lossless Zopfli PNG to {}.",
                                    out_path.display()
                                ));
                            }
                            Err(e) => {
                                v.status_message = Some(format!("Failed to write PNG: {e}"));
                            }
                        }
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |v, cx| v.report_engine_error("Exporting PNG", &e, cx));
                }
                Err(_) => {
                    let _ = this.update(cx, |v, cx| v.report_engine_unavailable("Export PNG", cx));
                }
            }
        })
        .detach();
    }

    pub fn prompt_convert_to_pdfa(&mut self, cx: &mut Context<Self>) {
        let Some(input_path) = self
            .tabs
            .tabs
            .get(self.tabs.active_tab_index)
            .and_then(|t| t.path.as_ref())
            .map(|p| p.to_string_lossy().to_string())
        else {
            self.status_message = Some("Open a PDF first.".into());
            return;
        };
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let dlg = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF/A files (*.pdf)", &["pdf"])
                    .set_file_name("archival_pdfa2b.pdf"),
                wh,
                cx,
            );
            let Some(save_file) = dlg.save_file().await else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();
            let (tx, rx) = tokio::sync::oneshot::channel();
            if cmd_tx
                .send(crate::commands::PdfCommand::ConvertToPdfa {
                    input_path,
                    output_path: out_path.clone(),
                    profile: "a2b".to_string(),
                    tx,
                })
                .await
                .is_err()
            {
                let _ = this.update(cx, |v, cx| {
                    v.report_engine_unavailable("PDF/A conversion", cx)
                });
                return;
            }
            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |v, cx| {
                        v.open_pdf_path(&out_path, None, cx);
                        v.status_message = Some("Converted to PDF/A-2b.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |v, cx| {
                        v.report_engine_error("PDF/A conversion", &e, cx)
                    });
                }
                Err(_) => {
                    let _ = this.update(cx, |v, cx| {
                        v.report_engine_unavailable("PDF/A conversion", cx)
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_extract_all_images(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a PDF first.".into());
            return;
        };
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let dlg = parent_file_dialog(rfd::AsyncFileDialog::new(), wh, cx);
            let Some(folder) = dlg.pick_folder().await else {
                return;
            };
            let out_dir = folder.path().to_string_lossy().to_string();
            let (tx, rx) = tokio::sync::oneshot::channel();
            if cmd_tx
                .send(crate::commands::PdfCommand::ExtractAllImages(
                    doc_id, out_dir, tx,
                ))
                .await
                .is_err()
            {
                let _ = this.update(cx, |v, cx| {
                    v.report_engine_unavailable("Extract images", cx)
                });
                return;
            }
            match rx.await {
                Ok(Ok(count)) => {
                    let _ = this.update(cx, |v, cx| {
                        v.status_message = Some(format!("Extracted {count} embedded image(s)."));
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |v, cx| {
                        v.report_engine_error("Extracting images", &e, cx)
                    });
                }
                Err(_) => {
                    let _ = this.update(cx, |v, cx| {
                        v.report_engine_unavailable("Extract images", cx)
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_sign_document(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a PDF first.".into());
            return;
        };
        let visible = self.dialogs.sig_visible;
        let pades = self.dialogs.sig_pades;
        let tsa_url = self
            .dialogs
            .sig_tsa_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_string())
            .filter(|s| !s.is_empty());
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let key_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PKCS#8 private key (*.der, *.key)", &["der", "key", "p8"]),
                wh,
                cx,
            )
            .pick_file()
            .await;
            let Some(key_file) = key_file else {
                return;
            };
            let cert_path = key_file.path().to_string_lossy().to_string();

            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("signed.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if cmd_tx
                .send(crate::commands::PdfCommand::SignDocumentWithOptions {
                    doc_id,
                    cert_path,
                    output_path: out_path.clone(),
                    visible,
                    pades,
                    reason: None,
                    location: None,
                    tsa_url,
                    tx,
                })
                .await
                .is_err()
            {
                let _ = this.update(cx, |v, cx| v.report_engine_unavailable("Signing", cx));
                return;
            }
            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |v, cx| {
                        v.open_pdf_path(&out_path, None, cx);
                        v.status_message = Some("Document digitally signed.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |v, cx| v.report_engine_error("Signing", &e, cx));
                }
                Err(_) => {
                    let _ = this.update(cx, |v, cx| v.report_engine_unavailable("Signing", cx));
                }
            }
        })
        .detach();
    }

    pub fn prompt_apply_image_stamp(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a PDF first.".into());
            return;
        };
        let page_num = self.viewport.current_page;
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let img_file = parent_file_dialog(
                rfd::AsyncFileDialog::new().add_filter(
                    "Image files (*.png, *.jpg, *.jpeg, *.webp, *.bmp)",
                    &["png", "jpg", "jpeg", "webp", "bmp"],
                ),
                wh,
                cx,
            )
            .pick_file()
            .await;
            let Some(img_file) = img_file else {
                return;
            };
            let image_path = img_file.path().to_string_lossy().to_string();
            let (width, height) = std::fs::read(img_file.path())
                .ok()
                .and_then(|bytes| image::load_from_memory(&bytes).ok())
                .map(|img| {
                    let (w, h) = (img.width().max(1) as f64, img.height().max(1) as f64);
                    let target_w = w.min(180.0);
                    let target_h = target_w * (h / w);
                    (target_w, target_h)
                })
                .unwrap_or((144.0, 72.0));

            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("stamped.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if cmd_tx
                .send(crate::commands::PdfCommand::ApplyImageStamp {
                    doc_id,
                    page_num,
                    image_path,
                    x: 48.0,
                    y: 48.0,
                    width,
                    height,
                    output_path: out_path.clone(),
                    tx,
                })
                .await
                .is_err()
            {
                let _ = this.update(cx, |v, cx| v.report_engine_unavailable("Image Stamp", cx));
                return;
            }
            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |v, cx| {
                        v.open_pdf_path(&out_path, None, cx);
                        v.status_message = Some("Applied image stamp.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |v, cx| v.report_engine_error("Image Stamp", &e, cx));
                }
                Err(_) => {
                    let _ = this.update(cx, |v, cx| v.report_engine_unavailable("Image Stamp", cx));
                }
            }
        })
        .detach();
    }

    pub fn rotate_active_pages(
        &mut self,
        pages: Option<Vec<usize>>,
        angle: i32,
        cx: &mut Context<Self>,
    ) {
        let active_idx = self.tabs.active_tab_index;
        let (Some(tab), Some(_doc_id)) = (
            self.tabs.tabs.get(active_idx),
            self.tabs.tabs.get(active_idx).and_then(|t| t.doc_id),
        ) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            // No file on disk: fall back to view-only rotation.
            self.viewport.rotation = (self.viewport.rotation as i32 + angle).rem_euclid(360) as u16;
            self.drop_all_rendered_pages(cx);
            self.viewport.invalidate_rendered_pages();
            self.drop_all_thumbnails(cx);
            self.rendering_pages.clear();
            self.render_needed_pages(cx);
            self.status_message = Some(format!("Rotated by {} degrees.", angle));
            cx.notify();
            return;
        };
        let total = self.viewport.total_pages;
        let rotations: Vec<(usize, i32)> = match pages {
            Some(indices) => indices
                .into_iter()
                .filter(|&p| p < total)
                .map(|p| (p, angle))
                .collect(),
            None => (0..total).map(|p| (p, angle)).collect(),
        };
        let is_all = rotations.len() == total;
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        // The rotation is now baked into the file; drop the view-only offset if rotating whole document.
        if is_all {
            self.viewport.rotation = 0;
        }
        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if cmd_tx
                .send(crate::commands::PdfCommand::RotatePages(
                    path_str.clone(),
                    rotations,
                    path_str.clone(),
                    tx,
                ))
                .await
                .is_err()
            {
                let _ = this.update(cx, |v, cx| {
                    v.status_message = Some("Rotate failed: engine unavailable.".into());
                    cx.notify();
                });
                return;
            }
            let ok = matches!(rx.await, Ok(Ok(_)));
            let _ = this.update(cx, |view, cx| {
                if ok {
                    view.status_message = Some(format!("Rotated by {} degrees.", angle));
                    view.refresh_active_document(cx);
                } else {
                    view.status_message = Some("Rotate failed.".into());
                    cx.notify();
                }
            });
        })
        .detach();
        self.status_message = Some(format!("Rotating by {} degrees…", angle));
        cx.notify();
    }

    pub fn delete_current_page(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            return;
        };
        let total = self.viewport.total_pages;
        if total <= 1 {
            self.status_message = Some("Cannot delete the only page in document.".into());
            cx.notify();
            return;
        }

        let cur = self.viewport.current_page;
        let remaining_pages: Vec<usize> = (0..total).filter(|&p| p != cur).collect();
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("reordered.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::ReorderPages(
                    path_str,
                    remaining_pages,
                    out_path.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send ReorderPages command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Deleting the page", cx);
                });
                return;
            }

            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&out_path, None, cx);
                        view.status_message = Some(format!("Page {} deleted.", cur + 1));
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Deleting the page", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("ReorderPages response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Deleting the page", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_merge_files(&mut self, cx: &mut Context<Self>) {
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let files = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_title("Select PDFs to Merge"),
                wh,
                cx,
            )
            .pick_files()
            .await;
            let Some(files) = files else {
                return;
            };
            let input_paths: Vec<String> = files
                .into_iter()
                .map(|f| f.path().to_string_lossy().to_string())
                .collect();
            let _ = this.update(cx, |view, cx| {
                view.merge_pdf_paths(input_paths, cx);
            });
        })
        .detach();
    }

    pub fn merge_pdf_paths(&mut self, input_paths: Vec<String>, cx: &mut Context<Self>) {
        if input_paths.len() < 2 {
            self.status_message = Some("Please select at least 2 PDF files to merge.".into());
            cx.notify();
            return;
        }
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_title("Save Merged PDF As")
                    .set_file_name("merged.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::Merge(
                    input_paths,
                    out_path.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send Merge command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Merging", cx);
                });
                return;
            }

            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&out_path, None, cx);
                        view.status_message = Some("Merged PDF opened.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Merging", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("Merge response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Merging", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_split_document(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            return;
        };
        let total_pages = self.viewport.total_pages;
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let folder = parent_file_dialog(
                rfd::AsyncFileDialog::new().set_title("Select Output Folder for Split Pages"),
                wh,
                cx,
            )
            .pick_folder()
            .await;
            let Some(folder) = folder else {
                return;
            };
            let out_dir = folder.path().to_string_lossy().to_string();
            let pages: Vec<usize> = (0..total_pages).collect();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::Split(
                    path_str, pages, out_dir, tx,
                ))
                .await
            {
                tracing::error!("Failed to send Split command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Splitting", cx);
                });
                return;
            }

            match rx.await {
                Ok(Ok(split_files)) => {
                    let count = split_files.len();
                    let _ = this.update(cx, |view, cx| {
                        // A split that produced nothing is a failure, not a
                        // success worth announcing.
                        view.status_message = Some(if count == 0 {
                            "Split wrote no files — check the output folder.".to_string()
                        } else {
                            format!("Split into {count} files.")
                        });
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Splitting", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("Split response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Splitting", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_compress_document(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs.get(self.tabs.active_tab_index) else {
            return;
        };
        let Some(path) = tab.path.clone() else {
            return;
        };
        let path_str = path.to_string_lossy().to_string();
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("compressed.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::Optimize(
                    path_str,
                    out_path.clone(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send Optimize command: {e}");
                let _ = this.update(cx, |view, cx| {
                    view.report_engine_unavailable("Compressing", cx);
                });
                return;
            }

            match rx.await {
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.open_pdf_path(&out_path, None, cx);
                        view.status_message = Some("Document compressed and opened.".into());
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_error("Compressing", &e, cx);
                    });
                }
                Err(e) => {
                    tracing::error!("Optimize response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.report_engine_unavailable("Compressing", cx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn prompt_ocr_page(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            return;
        };
        let cur_page = self.viewport.current_page;
        let cmd_tx = self.engine.cmd_tx.clone();
        self.status_message = Some(format!("Running OCR on page {}…", cur_page + 1));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = cmd_tx
                .send(crate::commands::PdfCommand::OcrPage(
                    doc_id,
                    cur_page,
                    crate::ocr::OcrScript::Multilingual,
                    tx,
                ))
                .await;

            // Always replace the pending "Running OCR..." message. Previously
            // only the success arm ran, so any engine error left the status bar
            // claiming OCR was running forever.
            let outcome = match rx.await {
                Ok(Ok(res)) => {
                    let line_count = res.lines.len();
                    let full_text: String = res
                        .lines
                        .iter()
                        .map(|l| l.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !full_text.is_empty() {
                        let _ = arboard::Clipboard::new().map(|mut c| c.set_text(full_text));
                    }
                    Some(line_count)
                }
                Ok(Err(e)) => {
                    tracing::error!("OCR failed: {e:?}");
                    None
                }
                Err(e) => {
                    tracing::error!("OCR response dropped: {e}");
                    None
                }
            };
            let _ = this.update(cx, |view, cx| {
                view.status_message = Some(match outcome {
                    Some(lines) => {
                        format!("OCR complete: extracted {lines} lines (copied to clipboard).")
                    }
                    None => "OCR failed.".into(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn convert_active_document(
        &mut self,
        ext: &'static str,
        format_name: &'static str,
        filter_name: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(doc_id) = self.active_doc_id else {
            return;
        };
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter(filter_name, &[ext])
                    .set_file_name(format!("document.{}", ext)),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::ConvertPdf(
                    doc_id,
                    "document".to_string(),
                    format_name.to_string(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send ConvertPdf command: {e}");
            }

            let content = match rx.await {
                Ok(Ok(content)) => content,
                Ok(Err(e)) => {
                    tracing::error!("Convert failed: {e:?}");
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some(format!("Convert failed: {e}"));
                        cx.notify();
                    });
                    return;
                }
                Err(e) => {
                    tracing::error!("Convert response dropped: {e}");
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some("Convert failed: engine unavailable.".into());
                        cx.notify();
                    });
                    return;
                }
            };

            // Write atomically, on a blocking thread, and only claim success
            // once the bytes are actually on disk. The old code discarded the
            // write error and then reported "Exported ... successfully." even
            // for a permission-denied or disk-full failure.
            let out_for_status = out_path.clone();
            // `background_spawn` already surfaces a panic as a task failure, so
            // the result is a plain `io::Result`.
            let result = cx
                .background_spawn(async move {
                    crate::storage::atomic_write_bytes(
                        std::path::Path::new(&out_path),
                        content.as_bytes(),
                    )
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(()) => {
                        view.status_message = Some(format!("Exported to {out_for_status}."));
                    }
                    Err(e) => {
                        tracing::error!("Failed writing {out_for_status}: {e}");
                        view.status_message = Some(format!("Export failed: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Seed the metadata editors from the active document's information
    /// dictionary and open the Properties dialog.
    pub fn open_properties_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a document first to edit its properties.".into());
            cx.notify();
            return;
        };
        let meta = self.doc_metadata.get(&doc_id).cloned().unwrap_or_default();
        // Order matches `DialogsState::metadata_inputs`.
        let values = [
            meta.title.unwrap_or_default(),
            meta.author.unwrap_or_default(),
            meta.subject.unwrap_or_default(),
            meta.keywords.unwrap_or_default(),
            meta.creator.unwrap_or_default(),
        ];
        for (slot, value) in self.dialogs.metadata_values.iter_mut().zip(values) {
            *slot = value;
        }
        // Push the seed into the editors too, so the fields show the document's
        // current values rather than an empty box with a stale placeholder.
        for (entity, value) in self
            .dialogs
            .metadata_inputs
            .iter()
            .zip(self.dialogs.metadata_values.clone())
        {
            if let Some(entity) = entity.clone() {
                entity.update(cx, |state, cx| {
                    state.set_value(value, window, cx);
                });
            }
        }
        self.dialogs.active = Some(ActiveDialog::Properties);
        cx.notify();
    }

    /// Commit an information-dictionary update to the engine. Blank fields are
    /// sent as `None` so the engine leaves those entries untouched.
    pub fn apply_metadata_update(
        &mut self,
        title: Option<&str>,
        author: Option<&str>,
        subject: Option<&str>,
        keywords: Option<&str>,
        creator: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a document first to edit its properties.".into());
            cx.notify();
            return;
        };
        let cmd_tx = self.engine.cmd_tx.clone();
        let owned: Vec<Option<String>> = [
            title, author, subject, keywords, creator,
            // `producer` is deliberately not user-editable: most readers ignore
            // or overwrite it, and the engine refuses to let a forged value
            // masquerade as another tool's output.
            None,
        ]
        .into_iter()
        .map(|v| v.map(str::to_string))
        .collect();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut it = owned.into_iter();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::UpdateMetadata(
                    doc_id,
                    it.next().flatten(),
                    it.next().flatten(),
                    it.next().flatten(),
                    it.next().flatten(),
                    it.next().flatten(),
                    it.next().flatten(),
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send UpdateMetadata command: {e}");
                return;
            }

            match rx.await {
                // An empty result means nothing was actually changed, so there
                // is nothing to write back to disk.
                Ok(Ok(bytes)) if bytes.is_empty() => {
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some("No metadata fields were changed.".into());
                        cx.notify();
                    });
                }
                Ok(Ok(bytes)) => {
                    let Some(path) = this
                        .update(cx, |view, _| {
                            view.tabs
                                .tabs
                                .get(view.tabs.active_tab_index)
                                .and_then(|t| t.path.clone())
                        })
                        .ok()
                        .flatten()
                    else {
                        return;
                    };
                    let path_str = path.to_string_lossy().to_string();
                    let path_for_write = path_str.clone();
                    let result = cx
                        .background_spawn(async move {
                            crate::storage::atomic_write_bytes(
                                std::path::Path::new(&path_for_write),
                                &bytes,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        match result {
                            Ok(()) => {
                                view.status_message = Some("Document properties updated.".into());
                                view.refresh_active_document(cx);
                            }
                            Err(e) => {
                                tracing::error!(
                                    "Failed writing metadata update to {path_str}: {e}"
                                );
                                view.status_message =
                                    Some(format!("Failed to save properties: {e}"));
                            }
                        }
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some(format!("Failed to update properties: {e}"));
                        cx.notify();
                    });
                }
                Err(e) => {
                    tracing::error!("UpdateMetadata channel dropped: {e}");
                }
            }
        })
        .detach();
    }

    /// Ask where to write the extracted pages and hand the selection to the
    /// engine. Defaults to the current page when the selection is empty.
    pub fn prompt_extract_pages(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a document first to extract pages.".into());
            cx.notify();
            return;
        };
        let page_idx = self.viewport.current_page;
        let cmd_tx = self.engine.cmd_tx.clone();
        let wh = self.window_handle;

        cx.spawn(async move |this, cx| {
            let save_file = parent_file_dialog(
                rfd::AsyncFileDialog::new()
                    .add_filter("PDF files (*.pdf)", &["pdf"])
                    .set_file_name("extracted.pdf"),
                wh,
                cx,
            )
            .save_file()
            .await;
            let Some(save_file) = save_file else {
                return;
            };
            let out_path = save_file.path().to_string_lossy().to_string();

            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::ExtractPages(
                    doc_id,
                    vec![page_idx],
                    tx,
                ))
                .await
            {
                tracing::error!("Failed to send ExtractPages command: {e}");
                return;
            }

            match rx.await {
                Ok(Ok(bytes)) => {
                    let out_for_status = out_path.clone();
                    let result = cx
                        .background_spawn(async move {
                            crate::storage::atomic_write_bytes(
                                std::path::Path::new(&out_path),
                                &bytes,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        match result {
                            Ok(()) => {
                                view.status_message =
                                    Some(format!("Extracted page to {out_for_status}."));
                            }
                            Err(e) => {
                                tracing::error!("Failed writing {out_for_status}: {e}");
                                view.status_message = Some(format!("Extraction failed: {e}"));
                            }
                        }
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some(format!("Page extraction failed: {e}"));
                        cx.notify();
                    });
                }
                Err(e) => {
                    tracing::error!("ExtractPages channel dropped: {e}");
                }
            }
        })
        .detach();
    }

    pub fn do_close_tab(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.tabs.tabs.len() {
            return;
        }
        if self.tabs.tabs[idx].doc_id == self.active_doc_id {
            self.remember_active_position();
        }
        let removed = self.tabs.tabs.remove(idx);
        if let Some(doc_id) = removed.doc_id {
            self.opened_docs.remove(&doc_id);
            self.positioned_docs.remove(&doc_id);
            self.annotations_by_doc.remove(&doc_id);
            self.doc_geometry.remove(&doc_id);
            self.doc_metadata.remove(&doc_id);
            if let Err(e) = self
                .engine
                .cmd_tx
                .try_send(crate::commands::PdfCommand::Close(doc_id))
            {
                tracing::error!("Failed to release document {doc_id:?} to the engine: {e}");
            }
        }
        if !self.tabs.tabs.is_empty() {
            if idx < self.tabs.active_tab_index {
                self.tabs.active_tab_index -= 1;
            }
            self.tabs.active_tab_index = self.tabs.active_tab_index.min(self.tabs.tabs.len() - 1);
        } else {
            self.tabs.active_tab_index = 0;
        }
        self.sync_viewport_to_active_tab(cx);
        self.save_reading_state();
        cx.notify();
    }

    pub fn close_tab_at(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.tabs.tabs.len() {
            return;
        }
        if self.tabs.tabs[idx].is_modified {
            let title = self.tabs.tabs[idx].title.clone();
            let tab_id = self.tabs.tabs[idx].id;
            let wh = self.window_handle;
            cx.spawn(async move |this, cx| {
                let answer = parent_msg_dialog(
                    rfd::AsyncMessageDialog::new()
                        .set_title("Unsaved changes")
                        .set_description(format!(
                            "Close '{}' without saving? Unsaved annotations will be lost.",
                            title
                        ))
                        .set_buttons(rfd::MessageButtons::OkCancel),
                    wh,
                    cx,
                )
                .show()
                .await;
                if matches!(
                    answer,
                    rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes
                ) {
                    let _ = this.update(cx, |view, cx| {
                        if let Some(cur_idx) = view.tabs.tabs.iter().position(|t| t.id == tab_id) {
                            view.do_close_tab(cur_idx, cx);
                        }
                    });
                }
            })
            .detach();
            return;
        }
        self.do_close_tab(idx, cx);
    }

    pub fn close_tab_ids_with_prompt(
        &mut self,
        target_ids: Vec<u64>,
        dirty_count: usize,
        cx: &mut Context<Self>,
    ) {
        if target_ids.is_empty() {
            return;
        }
        if dirty_count == 0 {
            for tab_id in target_ids {
                if let Some(cur_idx) = self.tabs.tabs.iter().position(|t| t.id == tab_id) {
                    self.do_close_tab(cur_idx, cx);
                }
            }
            return;
        }
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let answer = parent_msg_dialog(
                rfd::AsyncMessageDialog::new()
                    .set_title("Unsaved changes")
                    .set_description(format!(
                        "Close {dirty_count} unsaved tab(s) without saving? Unsaved annotations will be lost."
                    ))
                    .set_buttons(rfd::MessageButtons::OkCancel),
                wh,
                cx,
            )
            .show()
            .await;
            if matches!(
                answer,
                rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes
            ) {
                let _ = this.update(cx, |view, cx| {
                    for tab_id in target_ids {
                        if let Some(cur_idx) = view.tabs.tabs.iter().position(|t| t.id == tab_id) {
                            view.do_close_tab(cur_idx, cx);
                        }
                    }
                });
            }
        })
        .detach();
    }

    pub fn apply_password(&mut self, password: &str, cx: &mut Context<Self>) {
        let Some(path) = self.pending_password_path.take() else {
            self.status_message = Some("No pending encrypted document.".into());
            cx.notify();
            return;
        };
        let doc_id = self.pending_password_doc_id.take();
        // Remove the dead tab created by the failed open.
        if let Some(doc_id) = doc_id {
            if let Some(idx) = self.tabs.tabs.iter().position(|t| t.doc_id == Some(doc_id)) {
                self.tabs.tabs.remove(idx);
            }
            self.annotations_by_doc.remove(&doc_id);
            self.doc_geometry.remove(&doc_id);
            self.doc_metadata.remove(&doc_id);
        }
        self.dialogs.active = None;
        self.open_pdf_path(&path, Some(password.to_string()), cx);
    }
}
