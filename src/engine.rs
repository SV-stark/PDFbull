use crate::commands::PdfCommand;
use crate::pdf_engine::{DocumentStore, SharedRenderCache, create_render_cache};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct EngineState {
    pub cmd_tx: mpsc::Sender<PdfCommand>,
}

/// Where a document lives and which revision of it the workers should hold.
///
/// `generation` is the fix for the "Properties/Extract work from stale bytes"
/// bug: every operation that rewrites the file bumps it, and a worker reopens
/// the document whenever the generation it loaded no longer matches. Comparing
/// generations rather than broadcasting a "reload now" message keeps this
/// race-free — a worker cannot miss the memo, because the memo *is* the value
/// it checks before every command.
#[derive(Clone)]
pub struct DocPathEntry {
    pub path: String,
    pub password: Option<zeroize::Zeroizing<String>>,
    pub generation: u64,
}

pub type SharedPathMap = Arc<RwLock<HashMap<crate::models::DocumentId, DocPathEntry>>>;

/// The password this session already knows for `path`, if that file is open.
///
/// Page operations (`merge`, `reorder`, `rotate`, `delete`, `fill_form`, `split`)
/// are addressed by path rather than by document id, so they cannot ask the
/// worker for a document's password. Looking it up here means an encrypted
/// document that the user already unlocked stays usable for those operations
/// instead of failing with an opaque parse error.
fn password_for_path(paths: &SharedPathMap, path: &str) -> Option<zeroize::Zeroizing<String>> {
    let guard = paths.read().ok()?;
    guard
        .values()
        .find(|entry| crate::models::paths_equal(&entry.path, path))
        .and_then(|entry| entry.password.clone())
}

/// Re-open a document from its remembered path and password when this worker's
/// copy is missing or stale.
fn reload_if_needed(
    store: &mut DocumentStore,
    paths: &SharedPathMap,
    doc_id: crate::models::DocumentId,
) {
    // Copy the path and password out of the map, then *release* the lock before
    // opening. The previous version held the read guard across
    // `open_document`, which reads the whole file (up to 512 MB) and parses it.
    // `RwLock` is write-preferring on Windows, so a single reopen blocked every
    // `Open` and `Close` on all N workers for the entire parse.
    //
    // Releasing first does not reintroduce the race the old comment described.
    // That race was about `close_document` running *concurrently* with the
    // reopen on this same worker -- but a single worker processes commands
    // serially from its channel, so `Close` cannot interleave with the command
    // currently executing. What the shared lock actually guarded was the path
    // map itself, which a short copy is sufficient for.
    let (path, pass, generation) = {
        let Ok(guard) = paths.read() else {
            return;
        };
        let Some(entry) = guard.get(&doc_id) else {
            return;
        };
        (entry.path.clone(), entry.password.clone(), entry.generation)
    };

    if store.has_document(doc_id) && store.loaded_generation(doc_id) == Some(generation) {
        return;
    }

    // Drop the stale copy first: `open_document` replaces `documents[doc_id]`
    // but would otherwise leave the old render-cache keys and layer state in
    // place, which is exactly the stale view this reload exists to prevent.
    store.close_document(doc_id);

    // `open_document` parses an untrusted file and can panic on a malformed
    // document. Every command *around* this call is wrapped in
    // `catch_worker_panic`, but this pre-command reload was not, so a panic here
    // unwound the worker thread itself and it never returned to its command
    // loop. Every malformed document that panicked on reload therefore retired
    // one worker permanently, until the pool was empty and every UI command
    // awaited a channel whose receiver had died.
    let mut store_ref = std::panic::AssertUnwindSafe(&mut *store);
    let reload_path = path.clone();
    let res = catch_worker_panic("reload_if_needed", move || {
        store_ref.load_document(&reload_path, pass.as_ref().map(|s| s.as_str()), doc_id)
    });
    match res {
        Ok(()) => store.set_loaded_generation(doc_id, generation),
        Err(e) => {
            tracing::error!("Failed to reload document {doc_id:?} from path '{path}': {e:?}");
            store.clear_loaded_generation(doc_id);
        }
    }
}

fn catch_worker_panic<F, T>(cmd_name: &str, f: F) -> Result<T, crate::models::PdfError>
where
    F: FnOnce() -> Result<T, crate::models::PdfError> + std::panic::UnwindSafe,
{
    match std::panic::catch_unwind(f) {
        Ok(res) => res,
        Err(err) => {
            let panic_msg = if let Some(s) = err.downcast_ref::<&str>() {
                *s
            } else if let Some(s) = err.downcast_ref::<String>() {
                s.as_str()
            } else {
                "unknown panic"
            };
            tracing::error!("Engine worker panicked during {cmd_name}: {panic_msg}");
            Err(crate::models::PdfError::EngineError(
                crate::models::EngineErrorKind::Generic(format!(
                    "Worker panicked during {cmd_name}: {panic_msg}"
                )),
            ))
        }
    }
}

#[must_use]
pub fn spawn_engine_thread(cache_size: u64, max_memory_mb: u64) -> EngineState {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<PdfCommand>(128);

    let render_cache: SharedRenderCache = create_render_cache(cache_size, max_memory_mb);

    // Shared (path, password) mapping between all concurrent threads
    let shared_paths: SharedPathMap = Arc::new(RwLock::new(HashMap::new()));

    // MPMC channel for distributing general work-stealing tasks across the thread pool
    let (worker_tx, worker_rx) = crossbeam_channel::bounded::<PdfCommand>(256);

    let num_workers = std::thread::available_parallelism()
        .map(std::num::NonZero::get)
        .unwrap_or(4)
        .max(2);

    // Dedicated unicast-broadcast channels per worker so every worker receives Close/ToggleLayer
    let mut broadcast_senders = Vec::with_capacity(num_workers);
    let mut broadcast_receivers = Vec::with_capacity(num_workers);

    for _ in 0..num_workers {
        let (btx, brx) = crossbeam_channel::unbounded::<PdfCommand>();
        broadcast_senders.push(btx);
        broadcast_receivers.push(brx);
    }

    let forwarder = {
        let worker_tx = worker_tx.clone();
        let shared_paths = shared_paths.clone();
        async move {
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    PdfCommand::Close(doc_id) => {
                        for tx in &broadcast_senders {
                            if let Err(e) = tx.send(PdfCommand::Close(doc_id)) {
                                tracing::error!("Failed to broadcast Close to engine worker: {e}");
                            }
                        }
                        if let Ok(mut guard) = shared_paths.write() {
                            guard.remove(&doc_id);
                        }
                    }
                    // Bumping the shared generation is the whole command: each
                    // worker compares it against the revision it loaded before
                    // running its next command, so none of them can miss it.
                    PdfCommand::Reload(doc_id) => {
                        if let Ok(mut guard) = shared_paths.write()
                            && let Some(entry) = guard.get_mut(&doc_id)
                        {
                            entry.generation = entry.generation.wrapping_add(1);
                        }
                    }
                    PdfCommand::ToggleLayer(doc_id, obj_id, vis) => {
                        for tx in &broadcast_senders {
                            if let Err(e) = tx.send(PdfCommand::ToggleLayer(doc_id, obj_id, vis)) {
                                tracing::error!(
                                    "Failed to broadcast ToggleLayer to engine worker: {e}"
                                );
                            }
                        }
                    }
                    _ => {
                        // `worker_tx` is a *bounded* crossbeam channel, and
                        // `send` on a full bounded channel parks the calling
                        // thread. This runs inside the tokio forwarder task, so
                        // blocking here would stall a runtime worker thread and
                        // — because the forwarder is the only dispatcher — stop
                        // every command from reaching any engine worker while the
                        // window still accepts input. Use `try_send`, and hand a
                        // full queue to a short-lived blocking thread instead so
                        // the command is still delivered.
                        match worker_tx.try_send(cmd) {
                            Ok(()) => {}
                            Err(crossbeam_channel::TrySendError::Full(cmd)) => {
                                let tx = worker_tx.clone();
                                let spawned = std::thread::Builder::new()
                                    .name("pdf-engine-overflow".into())
                                    .spawn(move || {
                                        if let Err(e) = tx.send(cmd) {
                                            tracing::error!(
                                                "Engine overflow queue dropped a command: {e}"
                                            );
                                        }
                                    });
                                if spawned.is_err() {
                                    tracing::error!(
                                        "Engine queue is full and the overflow hand-off \
                                         could not be spawned; command dropped"
                                    );
                                }
                            }
                            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                                tracing::error!("Engine worker pool is gone; command dropped");
                            }
                        }
                    }
                }
            }
            tracing::debug!("Engine forwarder task exited (cmd_tx dropped)");
        }
    };

    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::spawn(forwarder);
    } else {
        std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(forwarder);
            }
        });
    }

    for (i, b_rx) in broadcast_receivers.into_iter().enumerate() {
        let rx = worker_rx.clone();
        let cache = render_cache.clone();
        let paths = shared_paths.clone();

        let _ = std::thread::Builder::new()
            .name(format!("pdf-worker-{i}"))
            .spawn(move || {
                let mut store = DocumentStore::new(cache);

                loop {
                    let cmd = crossbeam_channel::select! {
                        recv(b_rx) -> msg => match msg {
                            Ok(cmd) => cmd,
                            Err(_) => break,
                        },
                        recv(rx) -> msg => match msg {
                            Ok(cmd) => cmd,
                            Err(_) => {
                                if let Ok(cmd) = b_rx.try_recv() {
                                    cmd
                                } else {
                                    break;
                                }
                            }
                        },
                    };

                    match cmd {
                        PdfCommand::Open(path, password, doc_id, tx) => {
                            tracing::info!("Engine worker: opening {:?}", path);
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let path_clone = path.clone();
                            let pass_for_open = password.clone();
                            let res = catch_worker_panic("open", move || {
                                store_ref.open_document_for_view(
                                    &path_clone,
                                    pass_for_open.as_ref().map(|z| z.as_str()),
                                    doc_id,
                                )
                            });

                            if res.is_ok() {
                                let mut generation = 0;
                                if let Ok(mut guard) = paths.write() {
                                    // A reopen keeps its generation; a fresh
                                    // open starts one past whatever the map had
                                    // (normally nothing, so zero).
                                    generation = guard
                                        .get(&doc_id)
                                        .map(|e| e.generation.wrapping_add(1))
                                        .unwrap_or(0);
                                    guard.insert(
                                        doc_id,
                                        DocPathEntry {
                                            path,
                                            password,
                                            generation,
                                        },
                                    );
                                }
                                store.set_loaded_generation(doc_id, generation);
                            } else {
                                tracing::error!("Engine worker: open failed: {:?}", res);
                            }
                            let _ = tx.send(res);
                        }
                        PdfCommand::Render(doc_id, page_num, options, tx) => {
                            if tx.is_closed() {
                                tracing::debug!(
                                    "Engine worker: render cancelled (receiver dropped)"
                                );
                                continue;
                            }
                            tracing::debug!(
                                "Engine worker: render page {} for {:?}",
                                page_num,
                                doc_id
                            );
                            reload_if_needed(&mut store, &paths, doc_id);

                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("render", move || {
                                store_ref.render_page(doc_id, page_num, options)
                            });

                            if res.is_err() {
                                tracing::error!(
                                    "Engine worker: render page {} failed: {:?}",
                                    page_num,
                                    res
                                );
                            }
                            let _ = tx.send(res);
                        }
                        PdfCommand::RenderThumbnail(doc_id, page_num, scale, rotation, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let options = crate::pdf_engine::RenderOptions {
                                scale,
                                rotation,
                                filter: crate::pdf_engine::RenderFilter::None,
                                auto_crop: false,
                                quality: crate::pdf_engine::RenderQuality::Low,
                            };
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("render_thumbnail", move || {
                                store_ref.render_thumbnail(doc_id, page_num, options)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::Close(doc_id) => {
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let _ = std::panic::catch_unwind(move || {
                                store_ref.close_document(doc_id);
                            });
                            if let Ok(mut guard) = paths.write() {
                                guard.remove(&doc_id);
                            }
                        }
                        // The forwarder consumes this and bumps the shared
                        // generation; a worker never receives it. Ignoring it
                        // here keeps the match exhaustive.
                        PdfCommand::Reload(_) => {}
                        PdfCommand::GetPageGeometry(doc_id, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("page_geometry", move || {
                                store_ref.page_geometry(doc_id)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExtractText(doc_id, page_num, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("extract_text", move || {
                                store_ref.extract_text(doc_id, page_num)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExtractAccessibleText(doc_id, page_num, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("extract_accessible_text", move || {
                                store_ref.extract_accessible_text(doc_id, page_num)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::GetLinkDestinations(doc_id, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("link_destinations", move || {
                                store_ref.extract_link_destinations(doc_id)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::Search(doc_id, query, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            // `search` needs `&mut self` so it can share the
                            // document-lifetime image cache instead of
                            // re-decoding every embedded image on each query.
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("search", move || {
                                store_ref.search(doc_id, &query)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::GetTextItems(doc_id, page_num, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("get_text_items", move || {
                                store_ref.extract_text_items(doc_id, page_num)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::LoadDocumentMeta(doc_id, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("load_document_meta", move || {
                                store_ref.load_document_meta(doc_id)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::SaveAnnotations(doc_id, annotations, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            // Save in place. Passing `None` here used to make the
                            // engine write a `<name>_annotated.pdf` sidecar while the
                            // UI reported "Document saved successfully", so Ctrl+S
                            // never touched the file the user opened.
                            //
                            // If the path cannot be resolved the document was never
                            // successfully opened, or this worker has already dropped
                            // it. Falling back to a sidecar here would leave the
                            // user's file byte-for-byte unchanged while `Ctrl+S`
                            // cleared the tab's unsaved-changes marker — so fail
                            // loudly instead.
                            let out_path = paths
                                .read()
                                .ok()
                                .and_then(|g| g.get(&doc_id).map(|e| e.path.clone()));
                            let Some(out_path) = out_path else {
                                let _ = tx.send(Err(crate::models::PdfError::EngineError(
                                    crate::models::EngineErrorKind::DocumentPathNotFound,
                                )));
                                continue;
                            };
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("save_annotations", move || {
                                store_ref.save_annotations(doc_id, &annotations, Some(out_path))
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ApplyRedactions(doc_id, annotations, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let out_path = paths
                                .read()
                                .ok()
                                .and_then(|g| g.get(&doc_id).map(|e| e.path.clone()));
                            let Some(out_path) = out_path else {
                                let _ = tx.send(Err(crate::models::PdfError::EngineError(
                                    crate::models::EngineErrorKind::DocumentPathNotFound,
                                )));
                                continue;
                            };
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("apply_redactions", move || {
                                store_ref.apply_redactions(doc_id, &annotations, Some(out_path))
                            });
                            // The file on disk was rewritten destructively; the
                            // in-memory copy (and every other worker's) is now
                            // stale, so force a reopen before the next command.
                            if res.is_ok() {
                                store.clear_loaded_generation(doc_id);
                                if let Ok(mut guard) = paths.write()
                                    && let Some(entry) = guard.get_mut(&doc_id)
                                {
                                    entry.generation = entry.generation.wrapping_add(1);
                                }
                            }
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExportImage(doc_id, page_num, scale, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("export_image", move || {
                                store_ref.export_page_as_image(doc_id, page_num, scale)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExportImageWithOptions {
                            doc_id,
                            page_num,
                            scale,
                            use_zopfli,
                            tx,
                        } => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("export_image_with_options", move || {
                                store_ref.export_page_as_image_with_options(
                                    doc_id, page_num, scale, use_zopfli,
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExtractAllImages(doc_id, out_dir, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("extract_all_images", move || {
                                store_ref.extract_all_images(doc_id, &out_dir)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExportImages(doc_id, pages, scale, out_dir, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let out_path = std::path::Path::new(&out_dir);
                            if !out_path.is_dir() {
                                let _ = tx.send(Err(crate::models::PdfError::IoError(
                                    "Output directory does not exist".into(),
                                )));
                                continue;
                            }
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("export_images", move || {
                                let mut output_paths = Vec::new();
                                // Every per-page failure used to be dropped, so the
                                // command returned `Ok` — and a caller could not
                                // tell "all pages exported" from "none were"
                                // (an unwritable directory produced `Ok(vec![])`).
                                let mut failures: Vec<String> = Vec::new();
                                for page_num in pages {
                                    let safe_name = format!("page_{page_num}.png");
                                    let out_file = out_path.join(&safe_name);
                                    let buf = match store_ref
                                        .export_page_as_image(doc_id, page_num, scale)
                                    {
                                        Ok(buf) => buf,
                                        Err(e) => {
                                            failures.push(format!("page {page_num}: {e}"));
                                            continue;
                                        }
                                    };
                                    let mut opts = oxipng::Options::from_preset(2);
                                    opts.strip = oxipng::StripChunks::Safe;
                                    let optimized =
                                        oxipng::optimize_from_memory(&buf, &opts).unwrap_or(buf);
                                    if let Err(e) = std::fs::write(&out_file, optimized) {
                                        failures.push(format!("{}: {e}", safe_name));
                                    } else if let Some(path_str) = out_file.to_str() {
                                        output_paths.push(path_str.to_string());
                                    }
                                }
                                if output_paths.is_empty() && !failures.is_empty() {
                                    // Nothing at all was written — that is a
                                    // failure, not an empty success.
                                    return Err(crate::models::PdfError::IoError(format!(
                                        "exported no pages: {}",
                                        failures.join("; ")
                                    )));
                                }
                                if !failures.is_empty() {
                                    tracing::warn!(
                                        "export_images: {} of {} pages failed: {}",
                                        failures.len(),
                                        output_paths.len() + failures.len(),
                                        failures.join("; ")
                                    );
                                }
                                Ok(output_paths)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExportPdf(doc_id, path, annotations, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let new_path = path.clone();
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("export_pdf", move || {
                                store_ref.save_annotations(doc_id, &annotations, Some(new_path))
                            });
                            // A successful "Save As" makes the new file the
                            // document's own path. The UI repoints the tab at
                            // this path, so the engine must agree: previously
                            // `paths` was left pointing at the *original*, and
                            // the next Ctrl+S resolved its output path from this
                            // map -- silently overwriting the original file with
                            // the new annotation while the Save-As target never
                            // received it. `reload_if_needed` had the same
                            // problem, reloading the original rather than the
                            // file the user was now editing.
                            //
                            // Both maps have to move. `save_annotations` reads
                            // its *source* bytes from `DocumentStore::paths`
                            // while writing to an explicit output path, so
                            // updating only the shared map left the store
                            // reading the original file and writing it over the
                            // Save-As target on the next save.
                            if res.is_ok() {
                                store.set_document_path(doc_id, path.clone());
                                store.clear_loaded_generation(doc_id);
                                if let Ok(mut guard) = paths.write()
                                    && let Some(entry) = guard.get_mut(&doc_id)
                                {
                                    entry.path = path;
                                    entry.generation = entry.generation.wrapping_add(1);
                                }
                            }
                            let _ = tx.send(res);
                        }
                        PdfCommand::Merge(paths_list, out, tx) => {
                            // Each input carries its own password so an
                            // encrypted source can be merged rather than
                            // rejected by the writer's empty-password open.
                            let documents = paths_list
                                .into_iter()
                                .map(|path| {
                                    let password =
                                        password_for_path(&paths, &path).map(|p| p.to_string());
                                    (path, password)
                                })
                                .collect();
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("merge", move || {
                                store_ref.merge_documents(documents, out)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::Split(path, pages, out, tx) => {
                            let password = password_for_path(&paths, &path);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("split", move || {
                                store_ref.split_pdf(
                                    &path,
                                    pages,
                                    out,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::GetFormFields(path, tx) => {
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("get_form_fields", move || {
                                store_ref.get_form_fields(&path)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::FillForm(path, fields, out, tx) => {
                            let password = password_for_path(&paths, &path);
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("fill_form", move || {
                                store_ref.fill_form(
                                    &path,
                                    fields,
                                    out,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::PrintPdf(path, printer_name, tx) => {
                            let res = catch_worker_panic("print_pdf", move || {
                                crate::pdf_engine::DocumentStore::print_document(
                                    &path,
                                    printer_name.as_deref(),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ListPrinters(tx) => {
                            let res = catch_worker_panic("list_printers", move || {
                                crate::pdf_engine::DocumentStore::list_printers()
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::AddWatermark(input, text, output, tx) => {
                            let password = password_for_path(&paths, &input);
                            let res = catch_worker_panic("add_watermark", move || {
                                crate::pdf_engine::DocumentStore::add_watermark_with_password(
                                    &input,
                                    &text,
                                    &output,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::AddHeaderFooter(input, header, footer, output, tx) => {
                            let password = password_for_path(&paths, &input);
                            let res = catch_worker_panic("add_header_footer", move || {
                                crate::pdf_engine::DocumentStore::add_header_footer_with_password(
                                    &input,
                                    &header,
                                    &footer,
                                    &output,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::Optimize(input, output, tx) => {
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("optimize", move || {
                                store_ref.optimize_pdf(&input, &output)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ReorderPages(input, page_order, output, tx) => {
                            let password = password_for_path(&paths, &input);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("reorder_pages", move || {
                                store_ref.reorder_pages(
                                    &input,
                                    &page_order,
                                    &output,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::RotatePages(input, rotations, output, tx) => {
                            let password = password_for_path(&paths, &input);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("rotate_pages", move || {
                                store_ref.rotate_pages(
                                    &input,
                                    &rotations,
                                    &output,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::DeletePages(input, page_indices, output, tx) => {
                            let password = password_for_path(&paths, &input);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("delete_pages", move || {
                                store_ref.delete_pages(
                                    &input,
                                    &page_indices,
                                    &output,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExportSvg(doc_id, page_num, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("export_svg", move || {
                                store_ref.export_page_svg(doc_id, page_num)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::LoadAnnotations(doc_id, path, tx) => {
                            let pass = paths
                                .read()
                                .ok()
                                .and_then(|guard| {
                                    guard.get(&doc_id).and_then(|e| e.password.clone())
                                })
                                .or_else(|| password_for_path(&paths, &path));
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("load_annotations", move || {
                                store_ref.load_annotations_with_password(
                                    &path,
                                    pass.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ToggleLayer(doc_id, object_id, visible) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let _ = std::panic::catch_unwind(move || {
                                store_ref.toggle_layer(doc_id, object_id, visible);
                            });
                        }
                        PdfCommand::GetAttachmentBytes(doc_id, object_id, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("get_attachment_bytes", move || {
                                store_ref.get_attachment_bytes(doc_id, object_id)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::DetectTables(doc_id, page_num, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("detect_tables", move || {
                                store_ref.detect_tables_on_page(doc_id, page_num)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::DetectTablesPlain(doc_id, page_num, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("detect_tables_plain", move || {
                                store_ref.detect_tables_plain_on_page(doc_id, page_num)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::UpdateMetadata(
                            doc_id,
                            title,
                            author,
                            subject,
                            keywords,
                            creator,
                            producer,
                            tx,
                        ) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("update_metadata", move || {
                                store_ref.update_metadata(
                                    doc_id,
                                    title.as_deref(),
                                    author.as_deref(),
                                    subject.as_deref(),
                                    keywords.as_deref(),
                                    creator.as_deref(),
                                    producer.as_deref(),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ExtractPages(doc_id, page_indices, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("extract_pages", move || {
                                store_ref.extract_pages_to_new(doc_id, &page_indices)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::EncryptPdf(input, output, user, owner, algo, tx) => {
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("encrypt_pdf", move || {
                                store_ref.encrypt_pdf(&input, &output, &user, &owner, &algo)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::EncryptPdfWithPermissions {
                            input_path,
                            output_path,
                            user_pass,
                            owner_pass,
                            algorithm,
                            permissions,
                            tx,
                        } => {
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res =
                                catch_worker_panic("encrypt_pdf_with_permissions", move || {
                                    store_ref.encrypt_pdf_with_permissions(
                                        &input_path,
                                        &output_path,
                                        &user_pass,
                                        &owner_pass,
                                        &algorithm,
                                        permissions,
                                    )
                                });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ConvertToPdfa {
                            input_path,
                            output_path,
                            profile,
                            tx,
                        } => {
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("convert_to_pdfa", move || {
                                store_ref.convert_to_pdfa(&input_path, &output_path, &profile)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::DecryptPdf(input, output, tx) => {
                            let password = password_for_path(&paths, &input);
                            let res = catch_worker_panic("decrypt_pdf", move || {
                                crate::pdf_engine::DocumentStore::decrypt_pdf(
                                    &input,
                                    &output,
                                    password.as_deref().map(String::as_str),
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::LinearizePdf(input, output, tx) => {
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("linearize_pdf", move || {
                                store_ref.linearize_pdf(&input, &output)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ValidateConformance(path, profile, tx) => {
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("validate_conformance", move || {
                                store_ref.validate_conformance(&path, &profile)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::VerifySignatureTrust(doc_id, anchors, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("verify_signature_trust", move || {
                                store_ref.verify_signature_trust(doc_id, &anchors)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ConvertPdf(doc_id, mode, format, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("convert_pdf", move || {
                                store_ref.convert_pdf_doc_by_id(doc_id, &mode, &format)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::CreateBlankDocument(output_path, tx) => {
                            let res = catch_worker_panic("create_blank_document", move || {
                                crate::pdf_engine::DocumentStore::create_blank_document(
                                    &output_path,
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::SignDocumentWithCert(doc_id, cert_path, output_path, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("sign_with_certificate", move || {
                                store_ref.sign_with_certificate(doc_id, &cert_path, &output_path)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::SignDocumentWithOptions {
                            doc_id,
                            cert_path,
                            output_path,
                            visible,
                            pades,
                            reason,
                            location,
                            tsa_url,
                            tx,
                        } => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res =
                                catch_worker_panic("sign_with_certificate_options", move || {
                                    store_ref.sign_with_certificate_options(
                                        doc_id,
                                        &cert_path,
                                        &output_path,
                                        visible,
                                        pades,
                                        reason.as_deref(),
                                        location.as_deref(),
                                        tsa_url.as_deref(),
                                    )
                                });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ApplyStamp(doc_id, page_num, label, output_path, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("apply_stamp", move || {
                                store_ref.apply_stamp(doc_id, page_num, &label, &output_path)
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::ApplyImageStamp {
                            doc_id,
                            page_num,
                            image_path,
                            x,
                            y,
                            width,
                            height,
                            output_path,
                            tx,
                        } => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let store_ref = std::panic::AssertUnwindSafe(&store);
                            let res = catch_worker_panic("apply_image_stamp", move || {
                                store_ref.apply_image_stamp(
                                    doc_id,
                                    page_num,
                                    &image_path,
                                    x,
                                    y,
                                    width,
                                    height,
                                    &output_path,
                                )
                            });
                            let _ = tx.send(res);
                        }
                        PdfCommand::OcrPage(doc_id, page_num, script, tx) => {
                            reload_if_needed(&mut store, &paths, doc_id);
                            let mut store_ref = std::panic::AssertUnwindSafe(&mut store);
                            let res = catch_worker_panic("ocr_page", move || {
                                store_ref.ocr_page(doc_id, page_num, script)
                            });
                            let _ = tx.send(res);
                        }
                    }
                }
            });
    }

    EngineState { cmd_tx }
}
