use super::*;

impl PdfbullView {
    /// Map a window position to unrotated PDF points on `page_idx`, falling
    /// back to a zero page origin before the first paint frame records it.
    pub(super) fn window_to_overlay_or_zero(
        &self,
        page_idx: usize,
        pos: Point<Pixels>,
    ) -> (f32, f32) {
        if let Some(pt) = self.viewport.window_point_to_overlay(page_idx, pos) {
            return pt;
        }
        let zoom = if self.viewport.zoom.is_finite() && self.viewport.zoom > 0.01 {
            self.viewport.zoom
        } else {
            1.0
        };
        let bx = (pos.x / px(1.0)) / zoom;
        let by = (pos.y / px(1.0)) / zoom;
        let (unrotated_w, unrotated_h) = self.viewport.page_unrotated_size(page_idx);
        let rotation = self.viewport.effective_rotation(page_idx);
        super::canvas::rotated_point_to_overlay_space(bx, by, unrotated_w, unrotated_h, rotation)
    }

    pub fn extract_selected_text(
        &mut self,
        page_idx: usize,
        start: Point<Pixels>,
        end: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (sx, sy, ex, ey) = if self.viewport.selection_page == Some(page_idx)
            && let Some(((sx, sy), (ex, ey))) = self.viewport.selection_page_range
        {
            (sx, sy, ex, ey)
        } else {
            let (sx, sy) = self.window_to_overlay_or_zero(page_idx, start);
            let (ex, ey) = self.window_to_overlay_or_zero(page_idx, end);
            (sx, sy, ex, ey)
        };
        self.extract_selected_text_in_overlay(page_idx, sx, sy, ex, ey, cx);
    }

    pub(super) fn extract_selected_text_in_overlay(
        &mut self,
        page_idx: usize,
        sx: f32,
        sy: f32,
        ex: f32,
        ey: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(items) = self.viewport.text_cache.get(&page_idx).cloned() else {
            if let Some(doc_id) = self.active_doc_id {
                self.request_text_items(doc_id, page_idx, cx);
            }
            return;
        };

        let matched_items = super::canvas::select_text_items_in_range(&items, sx, sy, ex, ey);

        if !matched_items.is_empty() {
            let combined = crate::ui_gpui::canvas::join_selected_text_items(&matched_items);
            self.viewport.selected_text = Some(combined.clone());
            if self.ribbon.active_tool == super::ribbon::AnnotationTool::Pointer {
                cx.write_to_clipboard(ClipboardItem::new_string(combined.clone()));
            }
            let count = combined.chars().count();
            self.status_message = Some(format!(
                "Selected and copied {count} character{} to clipboard",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.viewport.selected_text = None;
            if !self.viewport.is_selecting
                && !items.is_empty()
                && self.ribbon.active_tool == super::ribbon::AnnotationTool::Pointer
            {
                self.viewport.clear_selection();
            }
        }
    }

    pub(super) fn commit_select_all_items(
        &mut self,
        page_idx: usize,
        items: &[crate::models::TextItem],
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let combined = crate::ui_gpui::canvas::join_selected_text_items(items);
        self.viewport.selected_text = Some(combined.clone());
        cx.write_to_clipboard(ClipboardItem::new_string(combined.clone()));
        self.viewport.selection_page = Some(page_idx);
        let (unrotated_w, unrotated_h) = self.viewport.page_unrotated_size(page_idx);
        self.viewport.selection_page_range = Some(((0.0, 0.0), (unrotated_w, unrotated_h)));
        let origin = self
            .viewport
            .page_origins
            .read()
            .ok()
            .and_then(|m| m.get(&page_idx).copied())
            .unwrap_or(Point::new(px(0.0), px(0.0)));
        let (card_w, card_h) = self.viewport.display_size(page_idx);
        let scaled_w = px(card_w * self.viewport.zoom);
        let scaled_h = px(card_h * self.viewport.zoom);
        self.viewport.selection_start = Some(origin);
        self.viewport.selection_end = Some(Point::new(origin.x + scaled_w, origin.y + scaled_h));
        self.status_message = Some(format!(
            "Selected all text ({} chars) on page {}",
            combined.chars().count(),
            page_idx + 1
        ));
    }

    /// Store both model-space range and window-space endpoints for a single-word
    /// or single-line selection result on `page_idx`.
    pub(super) fn set_selection_bounds_from_overlay_rect(
        &mut self,
        page_idx: usize,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
    ) {
        self.viewport.selection_page = Some(page_idx);
        self.viewport.selection_page_range = Some(((x0, y0), (x1, y1)));
        let zoom = if self.viewport.zoom.is_finite() && self.viewport.zoom > 0.01 {
            self.viewport.zoom
        } else {
            1.0
        };
        let origin = self
            .viewport
            .page_origins
            .read()
            .ok()
            .and_then(|m| m.get(&page_idx).copied())
            .unwrap_or_default();
        let (unrotated_w, unrotated_h) = self.viewport.page_unrotated_size(page_idx);
        let rotation = self.viewport.effective_rotation(page_idx);
        let (wx, wy, ww, wh) = super::canvas::overlay_rect_in_rotated_space(
            x0,
            y0,
            (x1 - x0).max(0.0),
            (y1 - y0).max(0.0),
            unrotated_w,
            unrotated_h,
            rotation,
        );
        self.viewport.selection_start = Some(Point::new(
            origin.x + px(wx * zoom),
            origin.y + px(wy * zoom),
        ));
        self.viewport.selection_end = Some(Point::new(
            origin.x + px((wx + ww) * zoom),
            origin.y + px((wy + wh) * zoom),
        ));
    }

    /// Double-click: select the single word under the cursor.
    pub fn select_word_at_point(
        &mut self,
        page_idx: usize,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (unrot_x, unrot_y) = self.window_to_overlay_or_zero(page_idx, pos);
        self.select_word_at_overlay_point(page_idx, unrot_x, unrot_y, cx);
    }

    pub(super) fn select_word_at_overlay_point(
        &mut self,
        page_idx: usize,
        unrot_x: f32,
        unrot_y: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(items) = self.viewport.text_cache.get(&page_idx).cloned() else {
            self.viewport.selection_page = Some(page_idx);
            self.viewport.selection_page_range = None;
            self.viewport.selection_start = None;
            self.viewport.selection_end = None;
            self.viewport.selected_text = None;
            self.viewport.pending_selection =
                Some(super::canvas::PendingSelectionAction::SelectWord {
                    page_idx,
                    x: unrot_x,
                    y: unrot_y,
                });
            if let Some(doc_id) = self.active_doc_id {
                self.request_text_items(doc_id, page_idx, cx);
            }
            return;
        };

        if let Some((word, (x0, y0, x1, y1))) =
            super::canvas::select_word_at_point_in_items(&items, unrot_x, unrot_y)
        {
            self.viewport.selected_text = Some(word.clone());
            self.set_selection_bounds_from_overlay_rect(page_idx, x0, y0, x1, y1);
            if self.ribbon.active_tool == super::ribbon::AnnotationTool::Pointer {
                cx.write_to_clipboard(ClipboardItem::new_string(word.clone()));
            }
            self.status_message = Some(format!("Selected word: \"{word}\""));
        }
    }

    /// Triple-click: select the entire line under the cursor.
    pub fn select_line_at_point(
        &mut self,
        page_idx: usize,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (unrot_x, unrot_y) = self.window_to_overlay_or_zero(page_idx, pos);
        self.select_line_at_overlay_point(page_idx, unrot_x, unrot_y, cx);
    }

    pub(super) fn select_line_at_overlay_point(
        &mut self,
        page_idx: usize,
        _unrot_x: f32,
        unrot_y: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(items) = self.viewport.text_cache.get(&page_idx).cloned() else {
            self.viewport.selection_page = Some(page_idx);
            self.viewport.selection_page_range = None;
            self.viewport.selection_start = None;
            self.viewport.selection_end = None;
            self.viewport.selected_text = None;
            self.viewport.pending_selection =
                Some(super::canvas::PendingSelectionAction::SelectLine {
                    page_idx,
                    x: _unrot_x,
                    y: unrot_y,
                });
            if let Some(doc_id) = self.active_doc_id {
                self.request_text_items(doc_id, page_idx, cx);
            }
            return;
        };

        let lines = super::canvas::cluster_text_lines(&items);
        let best_line = lines.into_iter().min_by(|a, b| {
            let line_dist = |line: &Vec<&crate::models::TextItem>| -> f32 {
                let top = line.iter().map(|it| it.y).fold(f32::INFINITY, f32::min);
                let bot = line
                    .iter()
                    .map(|it| it.y + it.height)
                    .fold(f32::NEG_INFINITY, f32::max);
                if unrot_y < top {
                    top - unrot_y
                } else if unrot_y > bot {
                    unrot_y - bot
                } else {
                    0.0
                }
            };
            line_dist(a)
                .partial_cmp(&line_dist(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        if let Some(line_items) = best_line
            && !line_items.is_empty()
        {
            let owned_line_items: Vec<crate::models::TextItem> =
                line_items.iter().map(|it| (*it).clone()).collect();
            let combined = super::canvas::join_selected_text_items(&owned_line_items);
            self.viewport.selected_text = Some(combined.clone());

            let first_x = line_items.first().map(|it| it.x).unwrap_or(0.0);
            let last_x = line_items
                .last()
                .map(|it| it.x + it.width)
                .unwrap_or(first_x);
            let top_y = line_items
                .iter()
                .map(|it| it.y)
                .fold(f32::INFINITY, f32::min);
            let bot_y = line_items
                .iter()
                .map(|it| it.y + it.height)
                .fold(f32::NEG_INFINITY, f32::max);

            self.set_selection_bounds_from_overlay_rect(page_idx, first_x, top_y, last_x, bot_y);
            if self.ribbon.active_tool == super::ribbon::AnnotationTool::Pointer {
                cx.write_to_clipboard(ClipboardItem::new_string(combined.clone()));
            }
            self.status_message = Some(format!(
                "Selected line ({} chars)",
                combined.chars().count()
            ));
        }
    }

    pub(super) fn start_drag_selection(
        &mut self,
        page_idx: usize,
        pos: Point<Pixels>,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Clicking the page hands the keyboard back to the reader shortcuts,
        // even if the search box had focus.
        self.focus_handle.focus(window, cx);
        self.viewport.pending_selection = None;
        self.viewport.selection_page = Some(page_idx);
        if click_count == 2 {
            self.viewport.is_selecting = false;
            self.select_word_at_point(page_idx, pos, cx);
        } else if click_count >= 3 {
            self.viewport.is_selecting = false;
            self.select_line_at_point(page_idx, pos, cx);
        } else {
            // Fetch the text layer eagerly so per-word highlights render while
            // the drag is still in progress instead of only after release.
            if let Some(doc_id) = self.active_doc_id {
                self.request_text_items(doc_id, page_idx, cx);
            }
            self.viewport.is_selecting = true;
            self.viewport.selection_start = Some(pos);
            self.viewport.selection_end = Some(pos);
            self.viewport.selection_page_range = self
                .viewport
                .window_point_to_overlay(page_idx, pos)
                .map(|p| (p, p));
            self.viewport.selected_text = None;
            if self.ribbon.active_tool == super::ribbon::AnnotationTool::Ink {
                self.viewport.ink_stroke = self
                    .viewport
                    .window_point_to_overlay(page_idx, pos)
                    .map(|p| (page_idx, vec![p], self.ribbon.active_color_hex()));
            } else {
                self.viewport.ink_stroke = None;
            }
        }
        cx.notify();
    }

    pub(super) fn update_drag_selection(
        &mut self,
        pos: Point<Pixels>,
        pressed_button: Option<gpui::MouseButton>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_current_page_from_scroll(cx);
        if !self.viewport.is_selecting {
            return;
        }
        if pressed_button != Some(gpui::MouseButton::Left) {
            Self::finish_drag_selection(self, pos, window, cx);
            return;
        }
        self.viewport.selection_end = Some(pos);
        if let Some(sel_page) = self.viewport.selection_page
            && let Some(end_ov) = self.viewport.window_point_to_overlay(sel_page, pos)
        {
            let start_ov = self
                .viewport
                .selection_page_range
                .map(|(s, _)| s)
                .or_else(|| {
                    self.viewport
                        .selection_start
                        .and_then(|s| self.viewport.window_point_to_overlay(sel_page, s))
                })
                .unwrap_or(end_ov);
            self.viewport.selection_page_range = Some((start_ov, end_ov));
            if self.ribbon.active_tool == super::ribbon::AnnotationTool::Ink
                && let Some((ink_page, pts, _)) = &mut self.viewport.ink_stroke
                && *ink_page == sel_page
            {
                let should_push = pts.last().is_none_or(|&(lx, ly)| {
                    let dx = end_ov.0 - lx;
                    let dy = end_ov.1 - ly;
                    dx * dx + dy * dy >= 2.25
                });
                if should_push {
                    pts.push(end_ov);
                }
            }
        }
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_drag_selection(
        this: &mut Self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !this.viewport.is_selecting {
            return;
        }
        this.viewport.selection_end = Some(pos);
        this.viewport.is_selecting = false;

        let commit_page = this
            .viewport
            .selection_page
            .unwrap_or(this.viewport.current_page);
        if let Some(end_ov) = this.viewport.window_point_to_overlay(commit_page, pos)
            && let Some((start_ov, _)) = this.viewport.selection_page_range
        {
            this.viewport.selection_page_range = Some((start_ov, end_ov));
        }

        let zoom = if this.viewport.zoom.is_finite() {
            this.viewport.zoom.clamp(0.01, 100.0)
        } else {
            1.0
        };

        let is_small_click = if let Some(((sx, sy), (ex, ey))) = this.viewport.selection_page_range
        {
            (sx - ex).abs() * zoom < 4.0 && (sy - ey).abs() * zoom < 4.0
        } else if let (Some(start), Some(end)) =
            (this.viewport.selection_start, this.viewport.selection_end)
        {
            (start.x - end.x).abs() < px(4.0) && (start.y - end.y).abs() < px(4.0)
        } else {
            true
        };

        if is_small_click {
            if this.viewport.selected_text.is_none() {
                this.viewport.clear_selection();
                this.viewport.current_page = commit_page;
                this.render_needed_pages(cx);
            }
            cx.notify();
            return;
        }

        let ann_coords = if let Some(((sx, sy), (ex, ey))) = this.viewport.selection_page_range {
            this.extract_selected_text_in_overlay(commit_page, sx, sy, ex, ey, cx);
            Some((
                sx.min(ex),
                sy.min(ey),
                (sx - ex).abs().max(10.0),
                (sy - ey).abs().max(10.0),
                sx,
                sy,
                ex - sx,
                ey - sy,
            ))
        } else if let (Some(start), Some(end)) =
            (this.viewport.selection_start, this.viewport.selection_end)
        {
            this.extract_selected_text(commit_page, start, end, cx);
            let origin = this
                .viewport
                .page_origins
                .read()
                .ok()
                .and_then(|m| m.get(&commit_page).copied())
                .unwrap_or_default();
            let bx1 = ((start.x - origin.x) / px(1.0)) / zoom;
            let by1 = ((start.y - origin.y) / px(1.0)) / zoom;
            let bx2 = ((end.x - origin.x) / px(1.0)) / zoom;
            let by2 = ((end.y - origin.y) / px(1.0)) / zoom;
            let rotation = this.viewport.effective_rotation(commit_page);
            let (page_w, page_h) = this.viewport.page_unrotated_size(commit_page);
            let (min_x, min_y, w, h) = super::canvas::rotated_rect_to_overlay_space(
                bx1.min(bx2),
                by1.min(by2),
                (bx1 - bx2).abs().max(10.0),
                (by1 - by2).abs().max(10.0),
                page_w,
                page_h,
                this.viewport.effective_rotation(commit_page),
            );
            let (line_x, line_y) =
                super::canvas::rotated_point_to_overlay_space(bx1, by1, page_w, page_h, rotation);
            let (line_ex, line_ey) =
                super::canvas::rotated_point_to_overlay_space(bx2, by2, page_w, page_h, rotation);
            Some((
                min_x,
                min_y,
                w,
                h,
                line_x,
                line_y,
                line_ex - line_x,
                line_ey - line_y,
            ))
        } else {
            None
        };

        if this.ribbon.active_tool == super::ribbon::AnnotationTool::Ink {
            if let Some((ink_page, pts, color)) = this.viewport.ink_stroke.take()
                && pts.len() >= 2
            {
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for &(px_pt, py_pt) in &pts {
                    min_x = min_x.min(px_pt);
                    min_y = min_y.min(py_pt);
                    max_x = max_x.max(px_pt);
                    max_y = max_y.max(py_pt);
                }
                let ann_id = crate::models::next_annotation_id();
                this.viewport.annotations.push(crate::models::Annotation {
                    id: ann_id,
                    page: ink_page,
                    style: crate::models::AnnotationStyle::Ink {
                        color,
                        thickness: 2.0,
                        strokes: vec![pts],
                    },
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x).max(2.0),
                    height: (max_y - min_y).max(2.0),
                });
                this.viewport.reindex_annotations();
                if let Some(tab) = this.tabs.tabs.get_mut(this.tabs.active_tab_index)
                    && let Some(last) = this.viewport.annotations.last().cloned()
                {
                    tab.undo_stack
                        .push(crate::models::UndoableAction::AddAnnotation(last));
                    tab.redo_stack.clear();
                    tab.is_modified = true;
                }
                this.status_message = Some("Added ink annotation".into());
            }
            this.viewport.clear_selection();
            cx.notify();
            return;
        }

        if this.ribbon.active_tool != super::ribbon::AnnotationTool::Pointer
            && let Some((min_x, min_y, w, h, line_x, line_y, line_w, line_h)) = ann_coords
        {
            let ann_id = crate::models::next_annotation_id();
            let color = this.ribbon.active_color_hex();
            let style = match this.ribbon.active_tool {
                super::ribbon::AnnotationTool::Highlight => {
                    crate::models::AnnotationStyle::Highlight { color }
                }
                super::ribbon::AnnotationTool::Underline => {
                    crate::models::AnnotationStyle::Underline { color }
                }
                super::ribbon::AnnotationTool::Strikeout => {
                    crate::models::AnnotationStyle::Strikeout { color }
                }
                super::ribbon::AnnotationTool::Rectangle => {
                    crate::models::AnnotationStyle::Rectangle {
                        color,
                        thickness: 2.0,
                        fill: false,
                    }
                }
                super::ribbon::AnnotationTool::Circle => crate::models::AnnotationStyle::Circle {
                    color,
                    thickness: 2.0,
                    fill: false,
                },
                super::ribbon::AnnotationTool::Line => crate::models::AnnotationStyle::Line {
                    color,
                    thickness: 2.0,
                },
                super::ribbon::AnnotationTool::Arrow => crate::models::AnnotationStyle::Arrow {
                    color,
                    thickness: 2.0,
                },
                super::ribbon::AnnotationTool::StickyNote => {
                    crate::models::AnnotationStyle::StickyNote {
                        comment: "Note".to_string(),
                        color: "#FEF08A".to_string(),
                    }
                }
                super::ribbon::AnnotationTool::Redact => crate::models::AnnotationStyle::Redact {
                    color: "#000000".to_string(),
                },
                super::ribbon::AnnotationTool::Text => crate::models::AnnotationStyle::Text {
                    text: String::new(),
                    color: "#111827".to_string(),
                    font_size: 12,
                },
                super::ribbon::AnnotationTool::Ink | super::ribbon::AnnotationTool::Pointer => {
                    return;
                }
            };

            let is_directional = matches!(
                style,
                crate::models::AnnotationStyle::Line { .. }
                    | crate::models::AnnotationStyle::Arrow { .. }
            );
            let (ann_x, ann_y, ann_w, ann_h) = if is_directional {
                (line_x, line_y, line_w, line_h)
            } else {
                (min_x, min_y, w, h)
            };

            this.viewport.annotations.push(crate::models::Annotation {
                id: ann_id,
                page: commit_page,
                style,
                x: ann_x,
                y: ann_y,
                width: ann_w,
                height: ann_h,
            });
            this.viewport.reindex_annotations();
            if let Some(tab) = this.tabs.tabs.get_mut(this.tabs.active_tab_index)
                && let Some(last) = this.viewport.annotations.last().cloned()
            {
                tab.undo_stack
                    .push(crate::models::UndoableAction::AddAnnotation(last));
                tab.redo_stack.clear();
            }
            if matches!(
                this.ribbon.active_tool,
                super::ribbon::AnnotationTool::Text | super::ribbon::AnnotationTool::StickyNote
            ) {
                this.dialogs.note_annotation_id = Some(ann_id);
                let initial = if matches!(
                    this.ribbon.active_tool,
                    super::ribbon::AnnotationTool::StickyNote
                ) {
                    "Note".to_string()
                } else {
                    String::new()
                };
                if let Some(input) = this.dialogs.note_input.clone() {
                    input.update(cx, |s, cx| s.set_value(initial, window, cx));
                }
                this.open_dialog(ActiveDialog::NoteContent, window, cx);
            }
            this.viewport.selection_start = None;
            this.viewport.selection_end = None;
            this.viewport.selection_page_range = None;
            this.viewport.selection_page = None;
            if let Some(tab) = this.tabs.tabs.get_mut(this.tabs.active_tab_index) {
                tab.is_modified = true;
            }
        }
        cx.notify();
    }

    /// Keep the active drag selection endpoint aligned when scrolling with the
    /// mouse wheel mid-drag before the next paint frame refreshes `page_origins`.
    pub(super) fn sync_drag_selection_for_scroll(&mut self, dx: Pixels, dy: Pixels) {
        if !self.viewport.is_selecting || (dx == px(0.0) && dy == px(0.0)) {
            return;
        }
        let Some(sel_page) = self.viewport.selection_page else {
            return;
        };
        if let Ok(mut origins) = self.viewport.page_origins.write()
            && let Some(orig) = origins.get_mut(&sel_page)
        {
            orig.x += dx;
            orig.y += dy;
        }
        if let Some(end_win) = self.viewport.selection_end
            && let Some(end_ov) = self.viewport.window_point_to_overlay(sel_page, end_win)
            && let Some((start_ov, _)) = self.viewport.selection_page_range
        {
            self.viewport.selection_page_range = Some((start_ov, end_ov));
            if self.ribbon.active_tool == super::ribbon::AnnotationTool::Ink
                && let Some((ink_page, pts, _)) = &mut self.viewport.ink_stroke
                && *ink_page == sel_page
            {
                let should_push = pts.last().is_none_or(|&(lx, ly)| {
                    let dx = end_ov.0 - lx;
                    let dy = end_ov.1 - ly;
                    dx * dx + dy * dy >= 2.25
                });
                if should_push {
                    pts.push(end_ov);
                }
            }
        }
    }

    pub fn execute_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            return;
        };
        if query.trim().is_empty() {
            self.sidebar.search_results.clear();
            self.viewport.search_highlights.clear();
            self.sidebar.is_searching = false;
            cx.notify();
            return;
        }

        self.sidebar.is_searching = true;
        self.sidebar.search_query = query.to_string();
        self.active_search_seq = self.active_search_seq.wrapping_add(1);
        let current_search_seq = self.active_search_seq;
        let cmd_tx = self.engine.cmd_tx.clone();
        let query_str = query.to_string();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::Search(doc_id, query_str, tx))
                .await
            {
                tracing::error!("Failed to send Search command: {e}");
            }
            let outcome = match rx.await {
                Ok(Ok(results)) => Some(results),
                Ok(Err(e)) => {
                    tracing::error!("Search failed: {e:?}");
                    None
                }
                Err(e) => {
                    tracing::error!("Search response dropped: {e}");
                    None
                }
            };
            let _ = this.update(cx, |view, cx| {
                // Guard on doc and search sequence: an older search completing
                // out-of-order must never overwrite newer search results.
                if view.active_doc_id != Some(doc_id)
                    || view.active_search_seq != current_search_seq
                {
                    return;
                }
                // Always clear the spinner. Previously it was only reset on
                // success, so any engine error left the panel stuck on
                // "Searching..." forever with no way out.
                view.sidebar.is_searching = false;
                let Some(results) = outcome else {
                    view.sidebar.search_results.clear();
                    view.viewport.search_highlights.clear();
                    view.status_message = Some("Search failed.".into());
                    cx.notify();
                    return;
                };
                // Bound the result set: the sidebar and the highlight overlay
                // both grow linearly with the hit count.
                let results: Vec<crate::models::SearchResultItem> =
                    results.into_iter().take(MAX_SEARCH_RESULTS).collect();
                view.sidebar.search_results = results.clone();
                view.viewport.search_highlights.clear();
                // Build the per-page rect lists first, then store each page's
                // list behind an `Arc` so paint closures share it instead of
                // copying on every frame.
                let mut by_page: std::collections::HashMap<usize, Vec<(f32, f32, f32, f32)>> =
                    std::collections::HashMap::new();
                for item in &results {
                    by_page.entry(item.page_index).or_default().push((
                        item.x,
                        item.y,
                        item.width,
                        item.height,
                    ));
                }
                view.viewport.search_highlights = by_page
                    .into_iter()
                    .map(|(page, rects)| (page, std::sync::Arc::new(rects)))
                    .collect();
                if let Some(first) = results.first() {
                    view.viewport.scroll_to_page(first.page_index);
                    view.render_needed_pages(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn extract_tables_active_page(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.push_log(
                "[WARN] No active document to extract tables from.",
                "warn",
                cx,
            );
            self.status_message = Some("Open a document first to extract tables.".into());
            cx.notify();
            return;
        };
        let page_idx = self.viewport.current_page;
        let cmd_tx = self.engine.cmd_tx.clone();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::DetectTables(
                    doc_id, page_idx, tx,
                ))
                .await
            {
                tracing::error!("Failed to send DetectTables command: {e}");
                return;
            }

            match rx.await {
                Ok(Ok(tables)) => {
                    let _ = this.update(cx, |view, cx| {
                        if tables.is_empty() {
                            view.push_log(
                                format!("[INFO] No tables detected on Page {}.", page_idx + 1),
                                "info",
                                cx,
                            );
                            view.status_message =
                                Some(format!("No tables found on Page {}.", page_idx + 1));
                        } else {
                            let mut combined_csv = String::new();
                            for (i, t) in tables.iter().enumerate() {
                                if i > 0 {
                                    combined_csv.push_str("\n\n");
                                }
                                if tables.len() > 1 {
                                    combined_csv.push_str(&format!("# Table {}\n", i + 1));
                                }
                                combined_csv.push_str(&t.csv);
                            }
                            cx.write_to_clipboard(ClipboardItem::new_string(combined_csv));
                            let msg = format!(
                                "Detected {} table(s) on Page {}. Copied CSV to clipboard!",
                                tables.len(),
                                page_idx + 1
                            );
                            view.push_log(format!("[SUCCESS] {msg}"), "info", cx);
                            view.status_message = Some(msg);
                        }
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.push_log(
                            format!(
                                "[ERROR] Failed to detect tables on Page {}: {e}",
                                page_idx + 1
                            ),
                            "error",
                            cx,
                        );
                        view.status_message = Some("Table extraction failed.".into());
                        cx.notify();
                    });
                }
                Err(e) => {
                    tracing::error!("DetectTables channel dropped: {e}");
                }
            }
        })
        .detach();
    }

    /// Follow a link resolved by the engine.
    ///
    /// Internal links honour the destination's declared view: `XYZ` scrolls to
    /// that point, while every `Fit*` variant — which means "show the whole
    /// page" — scrolls to the page top. External URLs are handed to the OS, and
    /// the status bar reports a failure rather than silently doing nothing.
    pub fn follow_link(
        &mut self,
        link: &crate::models::LinkDestinationInfo,
        cx: &mut Context<Self>,
    ) {
        use crate::models::LinkKind;

        match link.kind {
            LinkKind::External => {
                let Some(url) = link.url.clone() else {
                    self.status_message = Some("Link has no URL to open.".into());
                    cx.notify();
                    return;
                };
                // Only http(s) and mailto are safe to hand to the OS. A PDF
                // can carry file://, UNC paths or application schemes, which
                // `open` would otherwise pass straight to the shell.
                let lower = url.trim().to_ascii_lowercase();
                let allowed = lower.starts_with("http://")
                    || lower.starts_with("https://")
                    || lower.starts_with("mailto:");
                if !allowed {
                    self.status_message =
                        Some("Refused to open a link with an unsupported scheme.".into());
                    cx.notify();
                    return;
                }
                let url_for_prompt = url.clone();
                let wh = self.window_handle;
                cx.spawn(async move |this, cx| {
                    let answer = parent_msg_dialog(
                        rfd::AsyncMessageDialog::new()
                            .set_level(rfd::MessageLevel::Warning)
                            .set_title("Open external link")
                            .set_description(format!(
                                "Open this link in your default application?\n\n{url_for_prompt}"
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
                    let _ = this.update(cx, |view, cx| {
                        cx.open_url(&url_for_prompt);
                        view.status_message =
                            Some(format!("Opened {url_for_prompt} in your browser."));
                        cx.notify();
                    });
                })
                .detach();
            }
            LinkKind::Internal => {
                let Some(target) = link.target_page else {
                    self.status_message =
                        Some("This jump has no target page in the document.".into());
                    cx.notify();
                    return;
                };
                if target >= self.viewport.total_pages {
                    self.status_message = Some(format!(
                        "Link points to page {} but this document has {}.",
                        target + 1,
                        self.viewport.total_pages
                    ));
                    cx.notify();
                    return;
                }
                self.viewport.scroll_to_page(target);
                self.sidebar
                    .scroll_thumbnails_to(target, self.viewport.total_pages);
                self.render_needed_pages(cx);
                self.status_message = Some(match link.view.as_deref() {
                    Some("XYZ") => format!("Jumped to page {} at the link's point.", target + 1),
                    _ => format!("Jumped to page {}.", target + 1),
                });
                cx.notify();
            }
        }
    }

    /// Copy the current page's text in reading order to the clipboard.
    ///
    /// Reports which path produced the text: a document with a structure tree
    /// is reordered by `/MCID`, and an untagged one falls back to plain span
    /// order — the two are not equivalent and the status bar must say which
    /// was handed over.
    pub fn copy_accessible_text(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.status_message = Some("Open a document first to copy its text.".into());
            cx.notify();
            return;
        };
        let page_idx = self.viewport.current_page;
        let cmd_tx = self.engine.cmd_tx.clone();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::ExtractAccessibleText(
                    doc_id, page_idx, tx,
                ))
                .await
            {
                tracing::error!("Failed to send ExtractAccessibleText command: {e}");
                return;
            }

            match rx.await {
                Ok(Ok(result)) => {
                    let _ = this.update(cx, |view, cx| {
                        if result.char_count == 0 {
                            view.status_message =
                                Some(format!("Page {} has no selectable text.", page_idx + 1));
                            cx.notify();
                            return;
                        }
                        cx.write_to_clipboard(ClipboardItem::new_string(result.text));
                        let msg = if result.reading_order_applied {
                            format!(
                                "Copied {} chars from page {} in tagged-PDF reading order.",
                                result.char_count,
                                page_idx + 1
                            )
                        } else {
                            format!(
                                "Copied {} chars from page {} (untagged: visual order, \
                                 not verified reading order).",
                                result.char_count,
                                page_idx + 1
                            )
                        };
                        view.push_log(format!("[SUCCESS] {msg}"), "info", cx);
                        view.status_message = Some(msg);
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.status_message = Some(format!("Could not read page text: {e}"));
                        cx.notify();
                    });
                }
                Err(e) => {
                    tracing::error!("ExtractAccessibleText channel dropped: {e}");
                }
            }
        })
        .detach();
    }

    /// Same as [`Self::extract_tables_active_page`] but runs zpdf's text-only
    /// detector, for documents with no ruled lines to guide detection.
    pub fn extract_tables_plain_active_page(&mut self, cx: &mut Context<Self>) {
        let Some(doc_id) = self.active_doc_id else {
            self.push_log(
                "[WARN] No active document to extract tables from.",
                "warn",
                cx,
            );
            self.status_message = Some("Open a document first to extract tables.".into());
            cx.notify();
            return;
        };
        let page_idx = self.viewport.current_page;
        let cmd_tx = self.engine.cmd_tx.clone();

        cx.spawn(async move |this, cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if let Err(e) = cmd_tx
                .send(crate::commands::PdfCommand::DetectTablesPlain(
                    doc_id, page_idx, tx,
                ))
                .await
            {
                tracing::error!("Failed to send DetectTablesPlain command: {e}");
                return;
            }

            match rx.await {
                Ok(Ok(tables)) => {
                    let _ = this.update(cx, |view, cx| {
                        if tables.is_empty() {
                            view.push_log(
                                format!("[INFO] No tables detected on Page {}.", page_idx + 1),
                                "info",
                                cx,
                            );
                            view.status_message =
                                Some(format!("No tables found on Page {}.", page_idx + 1));
                        } else {
                            let mut combined_csv = String::new();
                            for (i, t) in tables.iter().enumerate() {
                                if i > 0 {
                                    combined_csv.push_str("\n\n");
                                }
                                if tables.len() > 1 {
                                    combined_csv.push_str(&format!("# Table {}\n", i + 1));
                                }
                                combined_csv.push_str(&t.csv);
                            }
                            cx.write_to_clipboard(ClipboardItem::new_string(combined_csv));
                            let msg = format!(
                                "Detected {} table(s) on Page {}. Copied CSV to clipboard!",
                                tables.len(),
                                page_idx + 1
                            );
                            view.push_log(format!("[SUCCESS] {msg}"), "info", cx);
                            view.status_message = Some(msg);
                        }
                        cx.notify();
                    });
                }
                Ok(Err(e)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.push_log(
                            format!(
                                "[ERROR] Failed to detect tables on Page {}: {e}",
                                page_idx + 1
                            ),
                            "error",
                            cx,
                        );
                        view.status_message = Some("Table extraction failed.".into());
                        cx.notify();
                    });
                }
                Err(e) => {
                    tracing::error!("DetectTablesPlain channel dropped: {e}");
                }
            }
        })
        .detach();
    }

    /// Copy the current selected text to the system clipboard (Ctrl+C).
    pub fn copy_selection_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(ref text) = self.viewport.selected_text {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            let count = text.chars().count();
            self.status_message = Some(format!(
                "Copied {count} character{} to clipboard",
                if count == 1 { "" } else { "s" }
            ));
            cx.notify();
        } else {
            self.status_message = Some("No text selected to copy".to_string());
            cx.notify();
        }
    }

    /// Select and copy every word on the current page (Ctrl+A).
    pub fn select_all_page_text(&mut self, cx: &mut Context<Self>) {
        let page_idx = self.viewport.current_page;
        if let Some(items) = self.viewport.text_cache.get(&page_idx).cloned() {
            if !items.is_empty() {
                self.commit_select_all_items(page_idx, &items, cx);
                cx.notify();
            }
        } else if let Some(doc_id) = self.active_doc_id {
            self.viewport.selection_page = Some(page_idx);
            self.viewport.pending_selection =
                Some(super::canvas::PendingSelectionAction::SelectAll { page_idx });
            self.request_text_items(doc_id, page_idx, cx);
        }
    }

    /// Create a Highlight, Underline, or Strikeout annotation from the active
    /// text selection on the current page (used by the floating selection toolbar).
    pub fn annotate_current_selection(&mut self, kind: &str, cx: &mut Context<Self>) {
        let Some(((x0, y0), (x1, y1))) = self.viewport.selection_page_range else {
            return;
        };
        let min_x = x0.min(x1);
        let min_y = y0.min(y1);
        let w = (x0 - x1).abs().max(4.0);
        let h = (y0 - y1).abs().max(12.0);
        let page = self
            .viewport
            .selection_page
            .unwrap_or(self.viewport.current_page);
        let color = self.ribbon.active_color_hex();
        let style = match kind {
            "underline" => crate::models::AnnotationStyle::Underline { color },
            "strikeout" => crate::models::AnnotationStyle::Strikeout { color },
            _ => crate::models::AnnotationStyle::Highlight { color },
        };
        let ann = crate::models::Annotation {
            id: crate::models::next_annotation_id(),
            page,
            style,
            x: min_x,
            y: min_y,
            width: w,
            height: h,
        };
        self.viewport.annotations.push(ann.clone());
        self.viewport.reindex_annotations();
        if let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active_tab_index) {
            tab.is_modified = true;
            tab.undo_stack
                .push(crate::models::UndoableAction::AddAnnotation(ann));
            tab.redo_stack.clear();
        }
        self.viewport.selection_start = None;
        self.viewport.selection_end = None;
        self.viewport.selection_page_range = None;
        self.viewport.selected_text = None;
        cx.notify();
    }
}
